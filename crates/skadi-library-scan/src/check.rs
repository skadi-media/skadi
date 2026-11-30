//! The library check, part 1 (SKADI-T-0792, initiative COLLIERY-I-0693): a
//! row whose file is gone stops claiming it.
//!
//! An episode, a film edition or an audiobook edition whose row names a file
//! that is not on disk is set to Missing, with its file path, quality, score
//! and media info cleared ([`StorageSource::clear_gone`]). The setting
//! [`UNMONITOR_KEY`] decides whether it is unmonitored too.
//!
//! It runs at the end of each storage pass, on what the pass's `stat`s said,
//! and on demand through [`check_all`] (the API's "check now"), which reads
//! the files again.
//!
//! The guards, because a library that is not there looks like one where every
//! file was deleted:
//!
//! * a file is gone only when its `stat` says it does not exist. A `stat` that
//!   fails for any other reason, or does not answer, changes nothing;
//! * the library folder (and the root marker, when one is asked for) must
//!   answer before the files are read and again before anything is changed;
//! * when more than [`MAX_GONE_PERCENT_KEY`] of the files read in one run are
//!   not found, nothing is changed and the run says why;
//! * an audiobook edition of many files is gone only when none of its files
//!   is found.
//!
//! Each change is logged and written to `library_check_changes`; each run to
//! `library_check_runs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use skadi_store::{LibraryCheckChange, LibraryCheckOutcome, LibraryCheckRepo, LibraryCheckRun};

use crate::storage::{StatOutcome, StorageItem, StorageSweepWorker, kind_name, stat_bounded};

/// The config key: unmonitor an item whose file is gone. Default on.
pub const UNMONITOR_KEY: &str = "library.check.unmonitor_gone";

/// The config key: the largest share, in percent, of the files read in one
/// run that may be gone before the check refuses to change anything.
pub const MAX_GONE_PERCENT_KEY: &str = "library.check.max_gone_percent";

/// The reason written with each change.
pub const GONE_REASON: &str = "file not found on disk";

/// A pause after this many files of a "check now", as in the sweep.
const PAUSE_EVERY: usize = 64;

/// What one `stat` said about one file, as the check needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub acquirable_ref: String,
    pub path: PathBuf,
    pub state: SeenState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeenState {
    /// The file is there.
    Present,
    /// The `stat` said the file does not exist.
    Missing,
    /// The `stat` failed for another reason, or did not answer.
    Unreadable,
}

impl Seen {
    pub(crate) fn of(item: &StorageItem, outcome: &StatOutcome) -> Self {
        Self {
            acquirable_ref: item.acquirable_ref.clone(),
            path: item.path.clone(),
            state: match outcome {
                StatOutcome::Facts(_) => SeenState::Present,
                StatOutcome::Missing => SeenState::Missing,
                StatOutcome::Unreadable(_) => SeenState::Unreadable,
            },
        }
    }
}

/// One item a run set to Missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckChange {
    pub acquirable_ref: String,
    pub label: String,
    pub old_path: String,
    pub old_status: String,
    pub unmonitored: bool,
}

/// What one run of the check did for one kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// `movie`, `series` or `audiobook`.
    pub kind: String,
    /// `sweep` or `manual`.
    pub started_by: String,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Why nothing was changed. `None` = the check ran.
    pub refused: Option<String>,
    /// Files read (found or not found), files not found, files not read.
    pub checked: usize,
    pub gone: usize,
    pub unreadable: usize,
    /// The items set to Missing.
    pub changes: Vec<CheckChange>,
}

/// The items to clear, each with the paths found gone; or why none may be.
///
/// Pure, so the guard can be tested on its own. `max_percent` above 100 is
/// read as 100.
pub fn plan(
    seen: &[Seen],
    max_percent: u16,
) -> std::result::Result<Vec<(String, Vec<PathBuf>)>, String> {
    let gone = seen
        .iter()
        .filter(|s| s.state == SeenState::Missing)
        .count();
    let checked = seen
        .iter()
        .filter(|s| s.state != SeenState::Unreadable)
        .count();
    if gone == 0 {
        return Ok(Vec::new());
    }
    let max = u64::from(max_percent.min(100));
    if (gone as u64) * 100 > max * (checked as u64) {
        let share = (gone as u64 * 100).div_ceil(checked.max(1) as u64);
        return Err(format!(
            "{gone} of the {checked} files read were not found (about {share}%), more than \
             the limit of {max}%. Nothing was changed: a library that is not mounted looks \
             like this. If the files were removed on purpose, raise {MAX_GONE_PERCENT_KEY} \
             and check again."
        ));
    }
    // An item is gone when every file it holds is not found: one file found,
    // or one not read, keeps it.
    let mut by_ref: BTreeMap<&str, (bool, Vec<PathBuf>)> = BTreeMap::new();
    for s in seen {
        let entry = by_ref
            .entry(s.acquirable_ref.as_str())
            .or_insert((true, Vec::new()));
        if s.state == SeenState::Missing {
            entry.1.push(s.path.clone());
        } else {
            entry.0 = false;
        }
    }
    Ok(by_ref
        .into_iter()
        .filter(|(_, (all_gone, _))| *all_gone)
        .map(|(r, (_, paths))| (r.to_string(), paths))
        .collect())
}

/// The domains a "check now" can reach, by worker name: each storage sweep
/// registers itself when it starts.
static TARGETS: std::sync::LazyLock<std::sync::Mutex<BTreeMap<String, Arc<StorageSweepWorker>>>> =
    std::sync::LazyLock::new(Default::default);

/// One check at a time per domain: the end of a pass and a "check now" do not
/// run over each other.
static LOCKS: std::sync::LazyLock<std::sync::Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(Default::default);

fn targets() -> std::sync::MutexGuard<'static, BTreeMap<String, Arc<StorageSweepWorker>>> {
    TARGETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_for(name: &str) -> Arc<tokio::sync::Mutex<()>> {
    LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(name.to_string())
        .or_default()
        .clone()
}

/// Make a domain reachable by [`check_all`]. The storage sweep does this when
/// it starts; a test does it by hand.
pub fn register(worker: &StorageSweepWorker) {
    targets().insert(worker.name.clone(), Arc::new(worker.clone()));
}

/// Run the check now for every registered domain, in name order, reading
/// each file again. For the admin API's "check now".
pub async fn check_all(started_by: &str) -> Vec<CheckReport> {
    let list: Vec<Arc<StorageSweepWorker>> = targets().values().cloned().collect();
    run_each(list, started_by).await
}

/// The registered domains, in name order.
pub(crate) fn registered() -> Vec<Arc<StorageSweepWorker>> {
    targets().values().cloned().collect()
}

/// Run the check now for the one registered domain of this worker name, e.g.
/// `movies-storage-sweep`. `None` = no such domain.
pub async fn check_named(name: &str, started_by: &str) -> Option<CheckReport> {
    let worker = targets().get(name).cloned()?;
    Some(worker.check_now(started_by).await)
}

async fn run_each(list: Vec<Arc<StorageSweepWorker>>, started_by: &str) -> Vec<CheckReport> {
    let mut out = Vec::with_capacity(list.len());
    for worker in list {
        out.push(worker.check_now(started_by).await);
    }
    out
}

impl StorageSweepWorker {
    /// Run the check for this domain now: read every file its rows name, then
    /// clear the items whose files are gone.
    pub async fn check_now(&self, started_by: &str) -> CheckReport {
        let started = Utc::now();
        let (folder, marker) = self.folder().await;
        if let Err(why) = self.ready(&folder, marker.as_deref()).await {
            return self
                .check_refused(
                    started_by,
                    started,
                    format!("the library did not answer: {why}"),
                )
                .await;
        }
        let items = match self.source.files().await {
            Ok(items) => items,
            Err(e) => {
                return self
                    .check_refused(
                        started_by,
                        started,
                        format!("could not list the records: {e}"),
                    )
                    .await;
            }
        };
        let mut seen = Vec::with_capacity(items.len());
        for (n, item) in items.iter().enumerate() {
            if n > 0 && n % PAUSE_EVERY == 0 {
                tokio::time::sleep(self.pause).await;
            }
            let outcome = stat_bounded(item.path.clone(), self.stat_timeout).await;
            seen.push(Seen::of(item, &outcome));
        }
        self.check_seen(seen, started_by, started).await
    }

    /// Record a run that changed nothing, and log why.
    pub(crate) async fn check_refused(
        &self,
        started_by: &str,
        started: DateTime<Utc>,
        why: String,
    ) -> CheckReport {
        let report = CheckReport {
            kind: kind_name(self.source.kind()).to_string(),
            started_by: started_by.to_string(),
            started_at: Some(started),
            finished_at: Some(Utc::now()),
            refused: Some(why),
            ..CheckReport::default()
        };
        tracing::warn!(kind = %report.kind, why = report.refused.as_deref().unwrap_or(""),
            "library check: nothing changed");
        self.record_run(&report, uuid::Uuid::new_v4().to_string())
            .await;
        report
    }

    /// The check on what the `stat`s said.
    pub(crate) async fn check_seen(
        &self,
        seen: Vec<Seen>,
        started_by: &str,
        started: DateTime<Utc>,
    ) -> CheckReport {
        let lock = lock_for(&self.name);
        let _held = lock.lock().await;
        let kind = kind_name(self.source.kind());
        let run_id = uuid::Uuid::new_v4().to_string();
        let mut report = CheckReport {
            kind: kind.to_string(),
            started_by: started_by.to_string(),
            started_at: Some(started),
            checked: seen
                .iter()
                .filter(|s| s.state != SeenState::Unreadable)
                .count(),
            gone: seen
                .iter()
                .filter(|s| s.state == SeenState::Missing)
                .count(),
            unreadable: seen
                .iter()
                .filter(|s| s.state == SeenState::Unreadable)
                .count(),
            ..CheckReport::default()
        };
        let max_percent = self
            .config(MAX_GONE_PERCENT_KEY)
            .await
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(10);
        let unmonitor = self
            .config(UNMONITOR_KEY)
            .await
            .is_none_or(|v| !v.trim().eq_ignore_ascii_case("false"));

        let todo = match plan(&seen, max_percent) {
            Ok(todo) => todo,
            Err(why) => {
                report.refused = Some(why);
                return self.finish(report, run_id).await;
            }
        };
        if !todo.is_empty() {
            // The library must still be there at the moment of the change.
            let (folder, marker) = self.folder().await;
            if let Err(why) = self.ready(&folder, marker.as_deref()).await {
                report.refused = Some(format!(
                    "the library did not answer before the changes: {why}"
                ));
                return self.finish(report, run_id).await;
            }
        }
        for (acquirable_ref, paths) in todo {
            match self
                .source
                .clear_gone(&acquirable_ref, &paths, unmonitor)
                .await
            {
                Ok(Some(cleared)) => {
                    tracing::info!(
                        kind,
                        item = %cleared.label,
                        acquirable_ref = %acquirable_ref,
                        old_path = %cleared.old_path,
                        old_status = %cleared.old_status,
                        unmonitored = cleared.unmonitored,
                        reason = GONE_REASON,
                        "library check: set to Missing"
                    );
                    let change = LibraryCheckChange {
                        id: uuid::Uuid::new_v4().to_string(),
                        run_id: run_id.clone(),
                        at: Utc::now(),
                        kind: kind.to_string(),
                        acquirable_ref: acquirable_ref.clone(),
                        label: cleared.label.clone(),
                        old_path: cleared.old_path.clone(),
                        old_status: cleared.old_status.clone(),
                        reason: GONE_REASON.to_string(),
                        unmonitored: cleared.unmonitored,
                    };
                    if let Err(e) = self.store.record_library_check_change(&change).await {
                        tracing::warn!(error = %e, "library check: change not recorded");
                    }
                    report.changes.push(CheckChange {
                        acquirable_ref,
                        label: cleared.label,
                        old_path: cleared.old_path,
                        old_status: cleared.old_status,
                        unmonitored: cleared.unmonitored,
                    });
                }
                // The row names another file now, or is gone: nothing to do.
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(kind, acquirable_ref, error = %e,
                        "library check: could not clear");
                }
            }
        }
        self.finish(report, run_id).await
    }

    async fn finish(&self, mut report: CheckReport, run_id: String) -> CheckReport {
        report.finished_at = Some(Utc::now());
        match &report.refused {
            Some(why) => tracing::warn!(kind = %report.kind, why, "library check: nothing changed"),
            None => tracing::info!(
                kind = %report.kind,
                checked = report.checked,
                gone = report.gone,
                unreadable = report.unreadable,
                cleared = report.changes.len(),
                "library check: done"
            ),
        }
        self.record_run(&report, run_id).await;
        report
    }

    async fn record_run(&self, report: &CheckReport, id: String) {
        let n = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
        let now = Utc::now();
        let run = LibraryCheckRun {
            id,
            kind: report.kind.clone(),
            started_by: report.started_by.clone(),
            started_at: report.started_at.unwrap_or(now),
            finished_at: report.finished_at.unwrap_or(now),
            outcome: if report.refused.is_some() {
                LibraryCheckOutcome::Refused
            } else {
                LibraryCheckOutcome::Done
            },
            reason: report.refused.clone(),
            checked: n(report.checked),
            gone: n(report.gone),
            unreadable: n(report.unreadable),
            cleared: n(report.changes.len()),
        };
        if let Err(e) = self.store.record_library_check_run(&run).await {
            tracing::warn!(error = %e, "library check: run not recorded");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{ClearedItem, StorageSource};
    use async_trait::async_trait;
    use skadi_core::{MediaKind, Result};
    use skadi_store::{ConfigRepo, ConfigSource, Store};
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};
    use tokio_util::sync::CancellationToken;

    fn seen(r: &str, p: &str, state: SeenState) -> Seen {
        Seen {
            acquirable_ref: r.into(),
            path: p.into(),
            state,
        }
    }

    #[test]
    fn nothing_gone_is_nothing_to_do() {
        let s = vec![seen("a", "/l/a", SeenState::Present)];
        assert_eq!(plan(&s, 10), Ok(vec![]));
        assert_eq!(plan(&[], 10), Ok(vec![]));
    }

    #[test]
    fn a_gone_file_is_cleared_while_the_share_is_under_the_limit() {
        let mut s: Vec<Seen> = (0..10)
            .map(|i| seen(&format!("r{i}"), &format!("/l/{i}"), SeenState::Present))
            .collect();
        s[3].state = SeenState::Missing;
        // 1 of 10 is 10%: at the limit, not over it.
        assert_eq!(plan(&s, 10), Ok(vec![("r3".into(), vec!["/l/3".into()])]));
    }

    #[test]
    fn more_gone_than_the_limit_changes_nothing_and_says_why() {
        let mut s: Vec<Seen> = (0..10)
            .map(|i| seen(&format!("r{i}"), &format!("/l/{i}"), SeenState::Present))
            .collect();
        s[1].state = SeenState::Missing;
        s[2].state = SeenState::Missing;
        let why = plan(&s, 10).unwrap_err();
        assert!(why.contains("2 of the 10 files"), "{why}");
        assert!(why.contains(MAX_GONE_PERCENT_KEY), "{why}");
        // Raised on purpose: it goes through.
        assert_eq!(plan(&s, 20).unwrap().len(), 2);
        // Every file gone: what an unmounted library looks like.
        let all: Vec<Seen> = (0..3)
            .map(|i| seen("r", &format!("/l/{i}"), SeenState::Missing))
            .collect();
        assert!(plan(&all, 10).is_err());
        assert_eq!(plan(&all, 500).unwrap().len(), 1, "above 100 reads as 100");
    }

    #[test]
    fn a_file_that_could_not_be_read_is_not_gone() {
        let mut s: Vec<Seen> = (0..20)
            .map(|i| seen(&format!("r{i}"), &format!("/l/{i}"), SeenState::Present))
            .collect();
        s[0] = seen("r0", "/l/0", SeenState::Unreadable);
        s[1] = seen("r1", "/l/1", SeenState::Missing);
        assert_eq!(plan(&s, 10), Ok(vec![("r1".into(), vec!["/l/1".into()])]));
    }

    #[test]
    fn an_item_of_many_files_is_gone_only_when_none_is_found() {
        let s = vec![
            seen("book", "/l/b/1.mp3", SeenState::Missing),
            seen("book", "/l/b/2.mp3", SeenState::Present),
            seen("other", "/l/o/1.mp3", SeenState::Missing),
            seen("other", "/l/o/2.mp3", SeenState::Missing),
        ];
        assert_eq!(
            plan(&s, 100),
            Ok(vec![(
                "other".into(),
                vec!["/l/o/1.mp3".into(), "/l/o/2.mp3".into()]
            )])
        );
    }

    /// A domain in memory: rows that name a file, and what was cleared.
    struct Fake {
        name: &'static str,
        rows: Mutex<Vec<StorageItem>>,
        cleared: Mutex<Vec<(String, bool)>>,
    }

    #[async_trait]
    impl StorageSource for Fake {
        fn name(&self) -> &'static str {
            self.name
        }
        fn kind(&self) -> MediaKind {
            MediaKind::Series
        }
        async fn files(&self) -> Result<Vec<StorageItem>> {
            Ok(self.rows.lock().unwrap().clone())
        }
        async fn clear_gone(
            &self,
            acquirable_ref: &str,
            paths: &[PathBuf],
            unmonitor: bool,
        ) -> Result<Option<ClearedItem>> {
            let mut rows = self.rows.lock().unwrap();
            let Some(row) = rows
                .iter()
                .find(|i| i.acquirable_ref == acquirable_ref && paths.contains(&i.path))
                .cloned()
            else {
                return Ok(None);
            };
            rows.retain(|i| i.acquirable_ref != acquirable_ref);
            self.cleared
                .lock()
                .unwrap()
                .push((acquirable_ref.to_string(), unmonitor));
            Ok(Some(ClearedItem {
                label: format!("Show {acquirable_ref}"),
                old_path: row.path.to_string_lossy().into_owned(),
                old_status: "Imported".into(),
                unmonitored: unmonitor,
            }))
        }
    }

    struct Lib {
        root: PathBuf,
        store: Store,
        fake: Arc<Fake>,
    }

    impl Lib {
        async fn new() -> Self {
            Self::named("check-fake").await
        }

        async fn named(name: &'static str) -> Self {
            let base = skadi_core::unique_temp_path("library-check");
            let root = base.join("tv");
            std::fs::create_dir_all(&root).unwrap();
            let store =
                Store::connect(&format!("sqlite://{}", base.join("t.db").display())).unwrap();
            store.run_migrations().await.unwrap();
            Self {
                root,
                store,
                fake: Arc::new(Fake {
                    name,
                    rows: Mutex::new(Vec::new()),
                    cleared: Mutex::new(Vec::new()),
                }),
            }
        }

        /// `n` rows, each with its file on disk.
        fn files(&self, n: usize) -> Vec<PathBuf> {
            (0..n)
                .map(|i| {
                    let path = self.root.join(format!("Show/S01E{i:02}.mkv"));
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, b"x").unwrap();
                    let old = SystemTime::now() - Duration::from_secs(2 * 3600);
                    std::fs::File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(old)
                        .unwrap();
                    self.fake.rows.lock().unwrap().push(StorageItem {
                        acquirable_ref: format!("ep{i}"),
                        path: path.clone(),
                    });
                    path
                })
                .collect()
        }

        fn worker(&self) -> StorageSweepWorker {
            StorageSweepWorker::new(self.fake.clone(), self.store.clone())
                .with_root(&self.root)
                .with_pauses(Duration::ZERO, Duration::ZERO)
        }

        fn cleared(&self) -> Vec<(String, bool)> {
            self.fake.cleared.lock().unwrap().clone()
        }

        async fn set(&self, key: &str, value: &str) {
            self.store
                .set_config(key, value, ConfigSource::Runtime)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn the_end_of_a_storage_pass_clears_an_item_whose_file_is_gone() {
        let lib = Lib::new().await;
        let paths = lib.files(20);
        std::fs::remove_file(&paths[4]).unwrap();

        let report = lib.worker().sweep_once(&CancellationToken::new()).await;
        let check = report.check.expect("the check ran");
        assert_eq!(check.refused, None);
        assert_eq!(check.started_by, "sweep");
        assert_eq!((check.checked, check.gone), (20, 1));
        assert_eq!(check.changes.len(), 1);
        assert_eq!(check.changes[0].acquirable_ref, "ep4");
        assert_eq!(
            check.changes[0].old_path,
            paths[4].to_string_lossy().into_owned()
        );
        // Unmonitor is the default.
        assert_eq!(lib.cleared(), vec![("ep4".to_string(), true)]);

        // Written down: the run and the change, with item, old path and reason.
        let runs = lib.store.last_library_check_runs().await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, LibraryCheckOutcome::Done);
        assert_eq!((runs[0].checked, runs[0].cleared), (20, 1));
        let (changes, total) = lib.store.list_library_check_changes(10, 0).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(changes[0].label, "Show ep4");
        assert_eq!(changes[0].reason, GONE_REASON);
        assert_eq!(changes[0].old_path, paths[4].to_string_lossy());

        // A second pass: nothing more to do.
        let again = lib.worker().sweep_once(&CancellationToken::new()).await;
        assert!(again.check.unwrap().changes.is_empty());
    }

    #[tokio::test]
    async fn a_row_whose_file_is_on_disk_is_not_changed() {
        let lib = Lib::new().await;
        lib.files(5);
        let report = lib.worker().check_now("manual").await;
        assert_eq!(report.refused, None);
        assert_eq!((report.checked, report.gone), (5, 0));
        assert!(lib.cleared().is_empty());
        assert_eq!(lib.fake.rows.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn the_unmonitor_setting_is_followed() {
        let lib = Lib::new().await;
        let paths = lib.files(20);
        lib.set(UNMONITOR_KEY, "false").await;
        std::fs::remove_file(&paths[0]).unwrap();
        let report = lib.worker().check_now("manual").await;
        assert_eq!(report.changes.len(), 1);
        assert!(!report.changes[0].unmonitored);
        assert_eq!(lib.cleared(), vec![("ep0".to_string(), false)]);
    }

    #[tokio::test]
    async fn too_many_gone_files_change_nothing_and_the_run_says_why() {
        let lib = Lib::new().await;
        let paths = lib.files(10);
        for p in &paths[..3] {
            std::fs::remove_file(p).unwrap();
        }
        let report = lib.worker().check_now("manual").await;
        let why = report.refused.expect("refused");
        assert!(why.contains("3 of the 10 files"), "{why}");
        assert!(lib.cleared().is_empty());
        let runs = lib.store.last_library_check_runs().await.unwrap();
        assert_eq!(runs[0].outcome, LibraryCheckOutcome::Refused);
        assert_eq!(runs[0].reason.as_deref(), Some(why.as_str()));
        assert_eq!(runs[0].cleared, 0);

        // The operator says the files were removed on purpose.
        lib.set(MAX_GONE_PERCENT_KEY, "50").await;
        let report = lib.worker().check_now("manual").await;
        assert_eq!(report.refused, None);
        assert_eq!(report.changes.len(), 3);
    }

    /// The guard that matters most: an unmounted library looks like one where
    /// every file was deleted.
    #[tokio::test]
    async fn a_library_that_does_not_answer_changes_nothing_and_says_why() {
        let lib = Lib::new().await;
        lib.files(3);
        lib.set(MAX_GONE_PERCENT_KEY, "100").await;
        // Empty: what an unmounted share leaves behind.
        std::fs::remove_dir_all(&lib.root).unwrap();
        std::fs::create_dir_all(&lib.root).unwrap();

        let report = lib.worker().check_now("manual").await;
        let why = report.refused.expect("refused");
        assert!(why.contains("did not answer"), "{why}");
        assert!(lib.cleared().is_empty());

        let sweep = lib.worker().sweep_once(&CancellationToken::new()).await;
        let check = sweep.check.unwrap();
        assert!(
            check
                .refused
                .as_deref()
                .is_some_and(|w| w.contains("did not answer")),
            "{check:?}"
        );
        assert!(lib.cleared().is_empty());
        let runs = lib.store.last_library_check_runs().await.unwrap();
        assert_eq!(runs[0].outcome, LibraryCheckOutcome::Refused);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_whose_stat_fails_for_another_reason_is_not_gone() {
        use std::os::unix::fs::PermissionsExt;
        let lib = Lib::new().await;
        lib.files(20);
        // A folder that cannot be searched: the stat fails, but not with
        // "not found".
        let locked = lib.root.join("Locked");
        std::fs::create_dir_all(&locked).unwrap();
        let hidden = locked.join("a.mkv");
        std::fs::write(&hidden, b"x").unwrap();
        lib.fake.rows.lock().unwrap().push(StorageItem {
            acquirable_ref: "locked".into(),
            path: hidden.clone(),
        });
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let report = lib.worker().check_now("manual").await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if report.unreadable == 0 {
            // Running as root: every folder can be searched. Nothing to test.
            return;
        }
        assert_eq!(report.gone, 0);
        assert!(lib.cleared().is_empty());
    }

    #[tokio::test]
    async fn a_registered_domain_can_be_checked_by_name() {
        // A name of its own, and only that domain is run: other tests register
        // theirs at the same time, and `check_all` would run those too.
        let lib = Lib::named("check-all-fake").await;
        let paths = lib.files(20);
        std::fs::remove_file(&paths[7]).unwrap();
        register(&lib.worker());
        let mine = check_named("check-all-fake-storage-sweep", "manual")
            .await
            .expect("the registered domain ran");
        assert!(check_named("no-such-sweep", "manual").await.is_none());
        assert_eq!(mine.started_by, "manual");
        assert!(Path::new(&mine.changes[0].old_path).ends_with("Show/S01E07.mkv"));
    }
}
