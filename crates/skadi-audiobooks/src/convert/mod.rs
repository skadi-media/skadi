//! Optional MP3-to-M4B conversion after an audiobook import (SKADI-T-0139).
//!
//! Off by default. When `import.audiobook_convert_to_m4b` is on, a background
//! worker finds audiobooks that the **acquire** path imported as something
//! other than M4B, and turns each into one chapterized `.m4b` with `ffmpeg`.
//! It is not part of the acquire workflow: the import finishes as before, and
//! the worker picks the book up afterwards, one book at a time.
//!
//! **Which books.** An edition whose file is `Imported`, not `.m4b`, and has an
//! `imported` row in the acquisition history (the acquire path writes one; the
//! library import does not). A library import's source is the operator's own
//! collection, which skadi never moves or deletes (SKADI-T-0424), so it is left
//! alone.
//!
//! **Chapters.** A `.cue` sheet that fits the files, else one chapter per file
//! (named from the file, or its title tag when the name is only a number), else
//! the single file's own chapters. A book that ends up with none gets one
//! chapter rather than failing.
//!
//! **No data loss.** The output is written under a hidden name in the book's
//! folder, checked (length, chapters), and only then linked to its canonical
//! name. The edition is re-pointed at the M4B before any original is touched.
//! A failure at any step removes the partial output and leaves the import as it
//! was.
//!
//! **Seeding stops on conversion** (Dylan, 2026-10-17). Once the edition points
//! at the M4B, the book's downloads are asked to stop with their data deleted
//! (`request_remove(id, true)`, which the worker carries out), and every
//! original in the library goes, to the recycle bin when one is set. The
//! operator seeds the M4B some other way, if at all.
//!
//! **Visible.** A running conversion shows in `/activity` at stage
//! `converting`; its start, result or failure go to the item's trace stream
//! (`convert_started`, `converted`, `convert_failed`, `convert_skipped`). A
//! failed book is tried again after a day, at most three times; a skipped book
//! (one the conversion cannot apply to) is not tried again.

/// The `ffmpeg` runner, shared with the video sound track job.
pub use skadi_api::ffmpeg;
pub mod plan;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use skadi_core::module::BoxFuture;
use skadi_core::{AcquisitionStatus, FileRef, MediaKind, QualityId, Worker};
use skadi_media_probe::MediaProber;
use skadi_quality::audiobook::{
    AudioBitrate, AudioFormat, default_audiobook_definitions, unknown_audiobook_id,
};
use skadi_store::{ConfigRepo, HistoryQuery, HistoryRepo, Store, TraceEvent, TraceRepo};

use crate::book::Book;
use crate::book_file::BookFile;
use crate::repo::{AudiobooksRepo, BookFilter};

/// The config key that turns the conversion on.
pub const CONVERT_KEY: &str = "import.audiobook_convert_to_m4b";
/// The config key for how many books convert at the same time.
pub const CONCURRENCY_KEY: &str = "import.audiobook_convert_concurrency";
/// The most books that convert at the same time, whatever the key says.
pub const MAX_CONCURRENCY: usize = 8;
/// How often the worker looks for books to convert when nothing nudges it.
pub const DEFAULT_CONVERT_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How long the worker waits after an import nudge, so the acquire run can
/// finish its own writes (media info, the move-mode transfer drop) first.
pub const NUDGE_DELAY: Duration = Duration::from_secs(30);
/// A failed book is tried again after this long…
pub const RETRY_AFTER: chrono::Duration = chrono::Duration::hours(24);
/// …this many times in all.
pub const MAX_ATTEMPTS: usize = 3;

const STAGE: &str = "converting";
const JOIN_STAGE: &str = "joining";

static NUDGE: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Wake the worker: an audiobook import just landed. Cheap, and a no-op in
/// effect when the conversion is off.
pub fn nudge() {
    NUDGE.notify_one();
}

/// The editions an import just placed, waiting for the worker to join their
/// parts (SKADI-T-0796). In memory: an edition queued before a restart is left
/// for the one-off run ([`ConvertJob::join_library`]).
static JOIN_QUEUE: LazyLock<std::sync::Mutex<Vec<skadi_core::BookFileId>>> =
    LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// An audiobook import placed this edition: join its parts into one M4B if it
/// has several (SKADI-T-0796). Wakes the worker.
pub fn queue_join(file: skadi_core::BookFileId) {
    #[cfg(test)]
    if let Ok(mut seen) = QUEUED_EVER.lock() {
        seen.push(file);
    }
    if let Ok(mut q) = JOIN_QUEUE.lock()
        && !q.contains(&file)
    {
        q.push(file);
    }
    nudge();
}

/// Every edition [`queue_join`] was given, for tests: the worker of another
/// test may take the queue itself at any time.
#[cfg(test)]
static QUEUED_EVER: std::sync::Mutex<Vec<skadi_core::BookFileId>> =
    std::sync::Mutex::new(Vec::new());

/// How many times `file` was queued for the join. Tests only.
#[cfg(test)]
pub(crate) fn times_queued(file: skadi_core::BookFileId) -> usize {
    QUEUED_EVER
        .lock()
        .map(|seen| seen.iter().filter(|f| **f == file).count())
        .unwrap_or(0)
}

/// Put `file` back in the import queue without waking the worker: it is tried
/// at the next pass (SKADI-T-0797).
fn requeue_join(file: skadi_core::BookFileId) {
    if let Ok(mut q) = JOIN_QUEUE.lock()
        && !q.contains(&file)
    {
        q.push(file);
    }
}

fn take_join_queue() -> Vec<skadi_core::BookFileId> {
    JOIN_QUEUE
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

/// How one edition is turned into one M4B.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The optional MP3-to-M4B conversion (SKADI-T-0139): originals go, and
    /// seeding stops.
    Convert,
    /// The join of a multi-file book (SKADI-T-0796): only a book of several
    /// parts, AAC parts copied, the length checked within 1%, and the parts
    /// moved to `holding`; seeding is left alone.
    Join { holding: PathBuf },
}

/// How close the length of a joined M4B must be to the sum of its parts.
pub const JOIN_TOLERANCE: f64 = 0.01;

/// The holding folder for joined parts: `import.audiobook_parts_holding`,
/// else the recycle bin; `None` when neither is set.
#[must_use]
pub fn holding_folder(view: &skadi_config::ConfigView) -> Option<PathBuf> {
    view.get_path("import.audiobook_parts_holding")
        .ok()
        .flatten()
        .or_else(|| view.get_path("import.recycle_bin").ok().flatten())
}

/// One book the join would take (SKADI-T-0796), for a dry run.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct JoinCandidate {
    pub book: String,
    pub title: String,
    pub edition: String,
    pub folder: PathBuf,
    pub parts: usize,
    /// `copy` (AAC parts) or `encode` (MP3 or other parts).
    pub audio: &'static str,
}

/// What a join run did, or in a dry run would do.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct JoinReport {
    pub dry_run: bool,
    pub holding: Option<PathBuf>,
    pub candidates: Vec<JoinCandidate>,
    pub joined: usize,
    pub failed: usize,
    pub skipped: usize,
    /// Not started for want of room in the buffer (SKADI-T-0797); an import's
    /// join is tried again at the worker's next pass.
    pub waiting: usize,
    /// Stopped before every candidate was tried.
    pub stopped: bool,
    /// One line per book tried: `title: what happened`.
    pub results: Vec<String>,
}

/// What one conversion did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Converted {
        path: PathBuf,
        chapters: usize,
        source: plan::ChapterSource,
        removed: usize,
        kept: usize,
    },
    /// The folder already held an M4B of the same length as the other audio:
    /// the edition now points at it, as after a conversion (SKADI-T-0139).
    Adopted {
        path: PathBuf,
        removed: usize,
        kept: usize,
    },
    /// The parts of a multi-file book were joined into one M4B (SKADI-T-0796)
    /// and moved to the holding folder.
    Joined {
        path: PathBuf,
        chapters: usize,
        parts: usize,
        held: usize,
        kept: usize,
        holding: PathBuf,
    },
    /// The join cannot start now (the buffer is at its free-space floor); it
    /// is tried again later (SKADI-T-0797).
    Waiting(String),
    /// The conversion does not apply to this book; not tried again.
    Skipped(String),
    /// The conversion failed; the import is unchanged. Tried again later.
    Failed(String),
}

/// What one pass did, for logs and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub enabled: bool,
    pub candidates: usize,
    pub converted: usize,
    /// Editions moved onto an M4B that was already in their folder.
    pub adopted: usize,
    pub failed: usize,
    pub skipped: usize,
    /// The conversion is on but ffmpeg cannot be run.
    pub ffmpeg_missing: bool,
}

/// The conversion job: finds books and converts them, one at a time.
#[derive(Clone)]
pub struct ConvertJob {
    store: Store,
    ffmpeg: PathBuf,
    /// Where a join works, when the download buffer is set (SKADI-T-0797).
    buffer: Option<JoinBuffer>,
}

/// The download buffer as a join uses it (SKADI-T-0797): ffmpeg writes and
/// the length check runs in [`JOIN_DIR`] under `root`, and the checked M4B is
/// then copied to the book's folder. Only the buffer's free-space floor
/// applies, not the per-type shares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinBuffer {
    pub root: PathBuf,
    /// Free space to keep on the buffer's filesystem; `0` is no floor.
    pub floor_bytes: u64,
}

/// The folder under the buffer a join works in (SKADI-T-0797). Separate from
/// the worker's folders; it alone is cleared at start.
pub const JOIN_DIR: &str = ".skadi-join";

/// The default free-space floor of the buffer, as the worker's (20 GB).
pub const DEFAULT_BUFFER_FLOOR_GB: f64 = 20.0;

impl JoinBuffer {
    /// From the worker's settings, read from this process's environment:
    /// `SKADI_WORKER_BUFFER_DIR` (unset or empty: no buffer) and
    /// `SKADI_WORKER_BUFFER_MIN_FREE_GB` (unset, empty or unreadable: 20;
    /// `0`: no floor). Compose passes both to the daemon too.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        Self::from_settings(
            std::env::var("SKADI_WORKER_BUFFER_DIR").ok().as_deref(),
            std::env::var("SKADI_WORKER_BUFFER_MIN_FREE_GB")
                .ok()
                .as_deref(),
        )
    }

    /// [`from_env`](Self::from_env) over the two raw values. Pure.
    #[must_use]
    pub fn from_settings(dir: Option<&str>, floor_gb: Option<&str>) -> Option<Self> {
        let root = dir.map(str::trim).filter(|d| !d.is_empty())?;
        let gb = floor_gb
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(DEFAULT_BUFFER_FLOOR_GB);
        Some(Self {
            root: PathBuf::from(root),
            floor_bytes: (gb * 1_000_000_000.0) as u64,
        })
    }

    /// The join folder under the buffer.
    #[must_use]
    pub fn join_dir(&self) -> PathBuf {
        self.root.join(JOIN_DIR)
    }

    /// Clear what joins left in the buffer (a crash, a restart). Only the
    /// join folder is touched.
    pub fn clear_leftovers(&self) {
        let dir = self.join_dir();
        if dir.exists() {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {
                    tracing::info!(dir = %dir.display(), "cleared leftover audiobook joins from the buffer")
                }
                Err(e) => {
                    tracing::warn!(dir = %dir.display(), error = %e, "could not clear leftover joins from the buffer")
                }
            }
        }
    }
}

impl ConvertJob {
    /// A job using `ffmpeg` from `PATH`, with the download buffer of this
    /// process's environment for joins (SKADI-T-0797).
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self::with_ffmpeg(store, PathBuf::from("ffmpeg")).with_buffer(JoinBuffer::from_env())
    }

    /// A job using the ffmpeg binary at `ffmpeg`, with no buffer.
    #[must_use]
    pub fn with_ffmpeg(store: Store, ffmpeg: PathBuf) -> Self {
        Self {
            store,
            ffmpeg,
            buffer: None,
        }
    }

    /// The same job with joins working in `buffer` (`None`: beside the book).
    #[must_use]
    pub fn with_buffer(mut self, buffer: Option<JoinBuffer>) -> Self {
        self.buffer = buffer;
        self
    }

    async fn config(&self) -> skadi_config::ConfigView {
        match self.store.list_config().await {
            Ok(entries) => {
                skadi_config::ConfigView::from_pairs(entries.into_iter().map(|e| (e.key, e.value)))
            }
            // Unreadable config reads as all defaults, and the default is off.
            Err(_) => skadi_config::ConfigView::from_pairs(std::iter::empty()),
        }
    }

    /// One pass: when the conversion is on, convert every eligible book in
    /// turn. Returns early when `cancel` fires.
    pub async fn run_pass(&self, cancel: &CancellationToken) -> PassReport {
        let view = self.config().await;
        let mut report = PassReport {
            enabled: view.get_bool(CONVERT_KEY).unwrap_or(false),
            ..PassReport::default()
        };
        if !report.enabled {
            return report;
        }
        let candidates = self.candidates().await;
        report.candidates = candidates.len();
        if candidates.is_empty() {
            return report;
        }
        if !ffmpeg::available(&self.ffmpeg).await {
            // Not a failure of any one book: nothing is marked, and the books
            // convert once ffmpeg is there.
            tracing::warn!(
                ffmpeg = %self.ffmpeg.display(),
                "{CONVERT_KEY} is on, but ffmpeg cannot be run; no audiobook was converted"
            );
            report.ffmpeg_missing = true;
            return report;
        }
        // Each conversion is one ffmpeg on about one core, so several books at a
        // time is what makes a large backlog finish in hours, not days.
        let width = concurrency(view.get_u16(CONCURRENCY_KEY).ok());
        let view = &view;
        let mut outcomes = futures::stream::iter(candidates)
            .map(|(book, file)| async move {
                if cancel.is_cancelled() {
                    return None;
                }
                self.convert_tracked(&book, &file, view, cancel, &Mode::Convert)
                    .await
            })
            .buffer_unordered(width);
        while let Some(outcome) = outcomes.next().await {
            match outcome {
                Some(Outcome::Converted { .. } | Outcome::Joined { .. }) => report.converted += 1,
                Some(Outcome::Adopted { .. }) => report.adopted += 1,
                Some(Outcome::Failed(_)) => report.failed += 1,
                Some(Outcome::Skipped(_) | Outcome::Waiting(_)) => report.skipped += 1,
                None => {}
            }
        }
        report
    }

    /// The one-off join (SKADI-T-0796): every imported edition of the
    /// library whose folder holds several audio parts. A dry run lists them
    /// and changes nothing; a run joins them one book at a time and stops
    /// between books when `cancel` fires.
    pub async fn join_library(&self, dry_run: bool, cancel: &CancellationToken) -> JoinReport {
        let books = match self
            .store
            .list_books(BookFilter {
                monitored: None,
                limit: None,
                offset: None,
            })
            .await
        {
            Ok(b) => b,
            Err(e) => {
                return JoinReport {
                    dry_run,
                    results: vec![format!("listing the books failed: {e}")],
                    ..JoinReport::default()
                };
            }
        };
        let editions = books
            .iter()
            .flat_map(|b| b.files.iter().map(move |f| (b.clone(), f.clone())))
            .collect();
        self.join_these(editions, dry_run, false, cancel).await
    }

    /// The import-time join (SKADI-T-0796): the editions imports queued with
    /// [`queue_join`]. A single-file edition is passed over quietly.
    pub async fn join_queued(&self, cancel: &CancellationToken) -> JoinReport {
        let mut editions = Vec::new();
        for id in take_join_queue() {
            let Ok(Some(file)) = self.store.get_book_file(id).await else {
                continue;
            };
            let Ok(Some(book)) = self.store.get_book(file.book_id).await else {
                continue;
            };
            editions.push((book, file));
        }
        self.join_these(editions, false, true, cancel).await
    }

    /// Join `editions`. `requeue`: an edition that waits for buffer room goes
    /// back in the import queue, for the worker's next pass.
    async fn join_these(
        &self,
        editions: Vec<(Book, BookFile)>,
        dry_run: bool,
        requeue: bool,
        cancel: &CancellationToken,
    ) -> JoinReport {
        let view = self.config().await;
        let holding = holding_folder(&view);
        let mut report = JoinReport {
            dry_run,
            holding: holding.clone(),
            ..JoinReport::default()
        };
        let mut todo = Vec::new();
        for (book, file) in editions {
            let Some((primary, _)) = imported_path(&file) else {
                continue;
            };
            let parts = tokio::task::spawn_blocking(move || crate::parts::book_parts(&primary))
                .await
                .unwrap_or_default();
            let m4bs = parts.iter().filter(|p| is_m4b(p)).count();
            // Only a book of several parts; one M4B beside other audio is a
            // whole book with extras, left for a person.
            if parts.len() < 2 || (m4bs > 0 && m4bs < parts.len()) {
                continue;
            }
            report.candidates.push(JoinCandidate {
                book: book.id.to_string(),
                title: book.title.clone(),
                edition: file.id.to_string(),
                folder: parts[0].parent().map(Path::to_path_buf).unwrap_or_default(),
                parts: parts.len(),
                audio: if plan::can_copy(&parts) {
                    "copy"
                } else {
                    "encode"
                },
            });
            todo.push((book, file));
        }
        if dry_run || todo.is_empty() {
            return report;
        }
        let Some(holding) = holding else {
            report.results.push(
                "no holding folder is set (import.audiobook_parts_holding or import.recycle_bin): nothing was joined"
                    .into(),
            );
            report.skipped = todo.len();
            return report;
        };
        if !ffmpeg::available(&self.ffmpeg).await {
            report.results.push(format!(
                "ffmpeg cannot be run ({}): nothing was joined",
                self.ffmpeg.display()
            ));
            report.skipped = todo.len();
            return report;
        }
        let mode = Mode::Join { holding };
        for (book, file) in todo {
            if cancel.is_cancelled() {
                report.stopped = true;
                break;
            }
            let Some(outcome) = self
                .convert_tracked(&book, &file, &view, cancel, &mode)
                .await
            else {
                report.skipped += 1;
                report.results.push(format!(
                    "{}: an acquire run holds it; not joined",
                    book.title
                ));
                continue;
            };
            let line = match &outcome {
                Outcome::Joined { parts, held, .. } => {
                    report.joined += 1;
                    format!("{}: joined {parts} parts, {held} moved", book.title)
                }
                Outcome::Failed(why) => {
                    report.failed += 1;
                    format!("{}: failed, unchanged: {why}", book.title)
                }
                Outcome::Skipped(why) => {
                    report.skipped += 1;
                    format!("{}: skipped: {why}", book.title)
                }
                Outcome::Waiting(why) => {
                    report.waiting += 1;
                    if requeue {
                        requeue_join(file.id);
                    }
                    format!("{}: waits, tried again later: {why}", book.title)
                }
                other => format!("{}: {other:?}", book.title),
            };
            report.results.push(line);
        }
        report
    }

    /// Imported, non-M4B editions the acquire path imported, that are not
    /// skipped or out of attempts.
    async fn candidates(&self) -> Vec<(Book, BookFile)> {
        let books = match self
            .store
            .list_books(BookFilter {
                monitored: None,
                limit: None,
                offset: None,
            })
            .await
        {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(error = %e, "m4b conversion: listing books failed");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for book in books {
            for file in &book.files {
                let Some((path, imported_at)) = imported_path(file) else {
                    continue;
                };
                if is_m4b(&path) {
                    continue;
                }
                let aref = file.acquirable_ref().0;
                if !self.acquired(&aref).await {
                    continue;
                }
                if !self.attempt_allowed(&aref, imported_at).await {
                    continue;
                }
                out.push((book.clone(), file.clone()));
            }
        }
        out
    }

    /// The acquire path recorded an import for this edition.
    async fn acquired(&self, aref: &str) -> bool {
        let q = HistoryQuery {
            event: Some("imported".into()),
            kind: Some("audiobook".into()),
            acquirable_ref: Some(aref.to_string()),
            ..HistoryQuery::default()
        };
        self.store
            .list_history_filtered(&q, 1, 0)
            .await
            .is_ok_and(|rows| !rows.is_empty())
    }

    /// Not skipped, fewer than [`MAX_ATTEMPTS`] failures, and the last one at
    /// least [`RETRY_AFTER`] ago — all counted since the current import.
    async fn attempt_allowed(&self, aref: &str, imported_at: DateTime<Utc>) -> bool {
        let Ok(traces) = self.store.traces_for(aref).await else {
            return false;
        };
        attempt_allowed(&traces, imported_at, Utc::now())
    }

    /// [`convert_one`](Self::convert_one) under an `/activity` entry, with
    /// the trace events. `None` when an acquire run holds the edition.
    async fn convert_tracked(
        &self,
        book: &Book,
        file: &BookFile,
        view: &skadi_config::ConfigView,
        cancel: &CancellationToken,
        mode: &Mode,
    ) -> Option<Outcome> {
        let join = matches!(mode, Mode::Join { .. });
        let aref = file.acquirable_ref().0;
        let run_id = uuid::Uuid::new_v4().to_string();
        let tracker = skadi_hunter::tracker();
        // An acquire run (an upgrade) owns this edition; try next pass.
        if !tracker.try_start(run_id.clone(), MediaKind::Audiobook, aref.clone()) {
            return None;
        }
        tracker.set_stage(&aref, if join { JOIN_STAGE } else { STAGE });
        tracker.set_title(&aref, Some(book.title.clone()));
        let _done = FinishOnDrop(aref.clone());

        let (started, message) = if join {
            (
                "join_started",
                format!("joining the parts of \"{}\" into one M4B", book.title),
            )
        } else {
            (
                "convert_started",
                format!("converting \"{}\" to M4B", book.title),
            )
        };
        self.trace(&aref, &run_id, started, message, None).await;
        let outcome = self.convert_one_as(book, file, view, cancel, mode).await;
        let (event, message, detail) = match &outcome {
            Outcome::Joined {
                path,
                chapters,
                parts,
                held,
                kept,
                holding,
            } => (
                "joined",
                format!(
                    "joined {parts} parts into {} with {chapters} chapters; {held} parts moved to {}, {kept} kept",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("m4b"),
                    holding.display()
                ),
                None,
            ),
            Outcome::Skipped(why) if join => ("join_skipped", format!("not joined: {why}"), None),
            Outcome::Waiting(why) => (
                "join_waiting",
                format!("not joined yet, tried again later: {why}"),
                None,
            ),
            Outcome::Failed(why) if join => (
                "join_failed",
                "the join failed; the parts and the edition are unchanged".to_string(),
                Some(why.clone()),
            ),
            Outcome::Converted {
                path,
                chapters,
                source,
                removed,
                kept,
            } => (
                "converted",
                format!(
                    "converted to {} with {chapters} chapters (from {}); {removed} originals removed, {kept} kept",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("m4b"),
                    source.label()
                ),
                None,
            ),
            Outcome::Adopted {
                path,
                removed,
                kept,
            } => (
                "converted",
                format!(
                    "now points at {}, the M4B already in the folder; {removed} originals removed, {kept} kept",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("m4b"),
                ),
                None,
            ),
            Outcome::Skipped(why) => ("convert_skipped", format!("not converted: {why}"), None),
            Outcome::Failed(why) => (
                "convert_failed",
                "conversion failed; the imported files are unchanged".to_string(),
                Some(why.clone()),
            ),
        };
        match &outcome {
            Outcome::Failed(why) => {
                tracing::warn!(book = %book.title, error = %why, "m4b conversion failed");
            }
            other => tracing::info!(book = %book.title, outcome = ?other, "m4b conversion"),
        }
        // A shutdown is not the book's fault: no failure is recorded.
        if !cancel.is_cancelled() {
            self.trace(&aref, &run_id, event, message, detail).await;
        }
        Some(outcome)
    }

    async fn trace(
        &self,
        aref: &str,
        run_id: &str,
        event: &str,
        message: String,
        detail: Option<String>,
    ) {
        let entry = TraceEvent {
            id: uuid::Uuid::new_v4().to_string(),
            at: Utc::now(),
            run_id: Some(run_id.to_string()),
            kind: "audiobook".into(),
            acquirable_ref: aref.to_string(),
            stage: STAGE.into(),
            event: event.into(),
            message,
            detail,
        };
        if let Err(e) = self.store.record_trace(&entry).await {
            tracing::warn!(error = %e, event, "m4b conversion: recording trace failed");
        }
    }

    /// Convert one edition. Never leaves a partial file, and never touches the
    /// originals unless the edition already points at the new M4B.
    pub async fn convert_one(
        &self,
        book: &Book,
        file: &BookFile,
        view: &skadi_config::ConfigView,
        cancel: &CancellationToken,
    ) -> Outcome {
        self.convert_one_as(book, file, view, cancel, &Mode::Convert)
            .await
    }

    /// [`convert_one`](Self::convert_one) in `mode`.
    pub async fn convert_one_as(
        &self,
        book: &Book,
        file: &BookFile,
        view: &skadi_config::ConfigView,
        cancel: &CancellationToken,
        mode: &Mode,
    ) -> Outcome {
        let Some((primary, _)) = imported_path(file) else {
            return Outcome::Skipped("the edition is not imported".into());
        };
        let naming = crate::naming::AudiobookNaming::from_view(view);
        let guards = skadi_config::import_guards(view);

        let job = {
            let (book, file, primary) = (book.clone(), file.clone(), primary.clone());
            let reserve = guards.min_free_bytes;
            let join = matches!(mode, Mode::Join { .. });
            match tokio::task::spawn_blocking(move || {
                prepare(&book, &file, &primary, &naming, reserve, join)
            })
            .await
            {
                Ok(Ok(job)) => job,
                Ok(Err(o)) => return o,
                Err(e) => return Outcome::Failed(format!("prepare task panicked: {e}")),
            }
        };
        let mut prep = match job {
            Job::Convert(p) => p,
            Job::Adopt(a) => return self.adopt(file, &primary, a, &guards).await,
        };

        // A join works in the download buffer when one is set (SKADI-T-0797):
        // ffmpeg writes and the length check runs there, and only the checked
        // M4B is copied to the book's folder, under the hidden name `partial`.
        let in_buffer = match (mode, &self.buffer) {
            (Mode::Join { .. }, Some(b)) => {
                let need = prep.need_bytes;
                let verdict = skadi_importer::space_check(
                    need,
                    skadi_importer::available_space(&b.root),
                    b.floor_bytes,
                );
                if let skadi_importer::SpaceVerdict::Insufficient { need, available } = verdict {
                    return Outcome::Waiting(format!(
                        "the download buffer is at its free-space floor: the join needs {need} bytes, {available} are free above the floor"
                    ));
                }
                let folder = b.join_dir().join(uuid::Uuid::new_v4().to_string());
                if let Err(e) = std::fs::create_dir_all(&folder) {
                    return Outcome::Failed(format!(
                        "creating the join folder {} in the buffer: {e}",
                        folder.display()
                    ));
                }
                let name = prep
                    .final_path
                    .file_name()
                    .map_or_else(|| "book.m4b".into(), |n| n.to_os_string());
                let library_partial = std::mem::replace(&mut prep.partial, folder.join(name));
                Some((folder, library_partial))
            }
            _ => None,
        };

        let work = std::env::temp_dir().join(format!("skadi-m4b-{}", uuid::Uuid::new_v4()));
        let result = self.encode(book, &prep, &work, cancel).await;
        let _ = std::fs::remove_dir_all(&work);
        let (chapters, kbps) = match result {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&prep.partial);
                if let Some((folder, _)) = &in_buffer {
                    let _ = std::fs::remove_dir_all(folder);
                }
                return Outcome::Failed(e);
            }
        };

        // The checked buffer copy goes to the book's folder in one sequential
        // write: a temporary name, a size check, then the hidden name the
        // rest of this works from. The buffer copy goes either way.
        if let Some((folder, library_partial)) = in_buffer {
            let (from, to) = (prep.partial.clone(), library_partial.clone());
            let copied = tokio::task::spawn_blocking(move || copy_checked(&from, &to))
                .await
                .unwrap_or_else(|e| Err(format!("copy task panicked: {e}")));
            let _ = std::fs::remove_dir_all(&folder);
            if let Err(e) = copied {
                let _ = std::fs::remove_file(&library_partial);
                return Outcome::Failed(e);
            }
            prep.partial = library_partial;
        }

        // The edition must still be what we converted: an upgrade that landed
        // meanwhile wins, and our output is discarded.
        match self.store.get_book_file(file.id).await {
            Ok(Some(now)) if imported_path(&now).is_some_and(|(p, _)| p == primary) => {}
            Ok(_) => {
                let _ = std::fs::remove_file(&prep.partial);
                return Outcome::Skipped("the edition changed during the conversion".into());
            }
            Err(e) => {
                let _ = std::fs::remove_file(&prep.partial);
                return Outcome::Failed(format!("re-reading the edition: {e}"));
            }
        }

        // A hard link refuses to replace anything at the canonical name, which
        // a rename would silently do.
        if let Err(e) = std::fs::hard_link(&prep.partial, &prep.final_path) {
            let _ = std::fs::remove_file(&prep.partial);
            return Outcome::Failed(format!("placing {}: {e}", prep.final_path.display()));
        }
        let _ = std::fs::remove_file(&prep.partial);

        let final_path = prep.final_path.clone();
        let media_info = tokio::task::spawn_blocking(move || {
            skadi_media_probe::DefaultProber.probe(&final_path)
        })
        .await
        .ok()
        .flatten();

        let mut updated = file.clone();
        if let Ok(Some(now)) = self.store.get_book_file(file.id).await {
            updated = now;
        }
        let quality = m4b_quality(kbps);
        if let AcquisitionStatus::Imported { score, at, .. } = updated.status.clone() {
            updated.status = AcquisitionStatus::Imported {
                file: FileRef {
                    path: prep.final_path.clone(),
                },
                quality,
                score,
                at,
            };
        }
        updated.file = Some(FileRef {
            path: prep.final_path.clone(),
        });
        updated.quality = Some(quality);
        if media_info.is_some() {
            updated.media_info = media_info;
        }
        if let Err(e) = self.store.upsert_book_file(&updated).await {
            let _ = std::fs::remove_file(&prep.final_path);
            return Outcome::Failed(format!("recording the M4B: {e}"));
        }

        let sources: Vec<PathBuf> = prep.sources.iter().map(|s| s.path.clone()).collect();
        if let Mode::Join { holding } = mode {
            // The parts go to the holding folder, under the book's folder
            // path, now that the edition points at the checked M4B. A part
            // that is a hard link of a seeding download keeps seeding there.
            let held_in = holding.join(
                prep.final_path
                    .parent()
                    .and_then(|d| d.strip_prefix(&book.root_folder.path).ok())
                    .unwrap_or_else(|| Path::new("book")),
            );
            let dest = held_in.clone();
            let n = sources.len();
            let (held, kept) = tokio::task::spawn_blocking(move || hold_parts(&sources, &dest))
                .await
                .unwrap_or((0, n));
            return Outcome::Joined {
                path: prep.final_path,
                chapters,
                parts: n,
                held,
                kept,
                holding: held_in,
            };
        }

        // Stop seeding the MP3 release: its torrent and its data go.
        self.stop_seeding(&file.acquirable_ref().0).await;

        let bin = guards.recycle_bin.clone();
        let (removed, kept) =
            tokio::task::spawn_blocking(move || retire_originals(&sources, bin.as_deref()))
                .await
                .unwrap_or((0, prep.sources.len()));

        Outcome::Converted {
            path: prep.final_path,
            chapters,
            source: prep.chapter_source,
            removed,
            kept,
        }
    }

    /// Point the edition at the M4B already in its folder, then do what a
    /// conversion does after it records the M4B: stop seeding, retire the
    /// originals. Nothing is encoded.
    async fn adopt(
        &self,
        file: &BookFile,
        primary: &Path,
        a: Adopt,
        guards: &skadi_config::ImportGuards,
    ) -> Outcome {
        match self.store.get_book_file(file.id).await {
            Ok(Some(now)) if imported_path(&now).is_some_and(|(p, _)| p == *primary) => {}
            Ok(_) => return Outcome::Skipped("the edition changed before the M4B was used".into()),
            Err(e) => return Outcome::Failed(format!("re-reading the edition: {e}")),
        }
        let m4b = a.m4b.clone();
        let media_info =
            tokio::task::spawn_blocking(move || skadi_media_probe::DefaultProber.probe(&m4b))
                .await
                .ok()
                .flatten();
        let mut updated = file.clone();
        if let Ok(Some(now)) = self.store.get_book_file(file.id).await {
            updated = now;
        }
        let quality = m4b_quality(a.kbps);
        if let AcquisitionStatus::Imported { score, at, .. } = updated.status.clone() {
            updated.status = AcquisitionStatus::Imported {
                file: FileRef {
                    path: a.m4b.clone(),
                },
                quality,
                score,
                at,
            };
        }
        updated.file = Some(FileRef {
            path: a.m4b.clone(),
        });
        updated.quality = Some(quality);
        if media_info.is_some() {
            updated.media_info = media_info;
        }
        if let Err(e) = self.store.upsert_book_file(&updated).await {
            return Outcome::Failed(format!("recording the M4B: {e}"));
        }
        self.stop_seeding(&file.acquirable_ref().0).await;
        let sources = a.sources.clone();
        let bin = guards.recycle_bin.clone();
        let (removed, kept) =
            tokio::task::spawn_blocking(move || retire_originals(&sources, bin.as_deref()))
                .await
                .unwrap_or((0, a.sources.len()));
        Outcome::Adopted {
            path: a.m4b,
            removed,
            kept,
        }
    }

    /// Ask the worker to stop every download of this edition and delete its
    /// data. Best-effort: a failure is logged and the conversion stands.
    async fn stop_seeding(&self, aref: &str) {
        use skadi_store::DownloadJobRepo;
        let jobs = match self.store.list_downloads().await {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(error = %e, aref, "m4b: listing downloads to stop seeding failed");
                return;
            }
        };
        for job in jobs.iter().filter(|j| {
            j.target_ref.as_deref() == Some(aref) && j.target_kind.as_deref() == Some("audiobook")
        }) {
            match self.store.request_remove(&job.id, true).await {
                Ok(()) => {
                    tracing::info!(download = %job.id, aref, "m4b: stopped seeding the source")
                }
                Err(e) => {
                    tracing::warn!(error = %e, download = %job.id, "m4b: stop seeding failed")
                }
            }
        }
    }

    /// Write the inputs ffmpeg reads into `work`, run it into `prep.partial`,
    /// and check the result. Returns the chapter count and the audio kbps.
    async fn encode(
        &self,
        book: &Book,
        prep: &Prepared,
        work: &Path,
        cancel: &CancellationToken,
    ) -> Result<(usize, u32), String> {
        std::fs::create_dir_all(work).map_err(|e| format!("temp dir: {e}"))?;
        let tags = plan::Tags {
            title: book.title.clone(),
            author: book.authors.first().cloned(),
        };
        let meta = work.join("metadata.txt");
        std::fs::write(&meta, plan::ffmetadata(&tags, &prep.chapters))
            .map_err(|e| format!("writing metadata: {e}"))?;
        let paths: Vec<PathBuf> = prep.sources.iter().map(|s| s.path.clone()).collect();
        let (input, concat) = if paths.len() == 1 {
            (paths[0].clone(), false)
        } else {
            let list = work.join("files.txt");
            std::fs::write(&list, plan::concat_list(&paths))
                .map_err(|e| format!("writing file list: {e}"))?;
            (list, true)
        };
        let audio = if plan::can_copy(&paths) {
            plan::Audio::Copy
        } else {
            plan::Audio::Encode(plan::target_kbps(prep.source_kbps))
        };
        let inv = plan::Invocation {
            input,
            concat,
            metadata: meta,
            chapters_from_metadata: !prep.chapters.is_empty(),
            audio,
            output: prep.partial.clone(),
        };
        let title = book.title.clone();
        let aref_progress = prep.aref.clone();
        let mut last_logged = 0u8;
        ffmpeg::run(
            &self.ffmpeg,
            &plan::ffmpeg_args(&inv),
            prep.total,
            ffmpeg::timeout_for(prep.total),
            cancel,
            move |pct| {
                skadi_hunter::tracker().touch(&aref_progress);
                if pct >= last_logged.saturating_add(10) {
                    last_logged = pct - pct % 10;
                    tracing::info!(book = %title, percent = pct, "m4b conversion progress");
                }
            },
        )
        .await
        .map_err(|e| e.to_string())?;

        // Check the output, and give it one chapter if it has none.
        let partial = prep.partial.clone();
        let total = prep.total;
        let strict = prep.strict;
        let checked =
            tokio::task::spawn_blocking(move || check_output(&partial, total, strict)).await;
        let (out_dur, mut chapters, out_kbps) = match checked {
            Ok(r) => r?,
            Err(e) => return Err(format!("check task panicked: {e}")),
        };
        if chapters == 0 {
            self.add_single_chapter(&tags, prep, work, out_dur, cancel)
                .await?;
            let partial = prep.partial.clone();
            chapters = tokio::task::spawn_blocking(move || {
                skadi_media_probe::chapters::chapters(&partial).map_or(0, |c| c.len())
            })
            .await
            .unwrap_or(0);
            if chapters == 0 {
                return Err("the M4B has no chapters, even after adding one".into());
            }
        }
        let kbps = match audio {
            plan::Audio::Encode(k) => k,
            plan::Audio::Copy => out_kbps.or(prep.source_kbps).unwrap_or(64),
        };
        Ok((chapters, kbps))
    }

    /// Remux `prep.partial` with one chapter over the whole book (stream copy,
    /// so it is quick and lossless).
    async fn add_single_chapter(
        &self,
        tags: &plan::Tags,
        prep: &Prepared,
        work: &Path,
        duration: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let meta = work.join("one-chapter.txt");
        let one = [plan::Chapter {
            title: tags.title.clone(),
            start: Duration::ZERO,
            end: duration,
        }];
        std::fs::write(&meta, plan::ffmetadata(tags, &one))
            .map_err(|e| format!("writing metadata: {e}"))?;
        let second = prep.partial.with_file_name(format!(
            "{}.chapter.m4b",
            prep.partial
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(".partial")
        ));
        let inv = plan::Invocation {
            input: prep.partial.clone(),
            concat: false,
            metadata: meta,
            chapters_from_metadata: true,
            audio: plan::Audio::Copy,
            output: second.clone(),
        };
        let r = ffmpeg::run(
            &self.ffmpeg,
            &plan::ffmpeg_args(&inv),
            Some(duration),
            ffmpeg::timeout_for(Some(duration)),
            cancel,
            |_| {},
        )
        .await;
        if let Err(e) = r {
            let _ = std::fs::remove_file(&second);
            return Err(format!("adding a chapter: {e}"));
        }
        std::fs::rename(&second, &prep.partial).map_err(|e| {
            let _ = std::fs::remove_file(&second);
            format!("adding a chapter: {e}")
        })
    }
}

/// Removes the `/activity` entry however the conversion ends.
struct FinishOnDrop(String);

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        skadi_hunter::tracker().finish(&self.0);
    }
}

/// The imported path and import time of an `Imported` edition.
fn imported_path(file: &BookFile) -> Option<(PathBuf, DateTime<Utc>)> {
    match &file.status {
        AcquisitionStatus::Imported { file: f, at, .. } => Some((f.path.clone(), *at)),
        _ => None,
    }
}

pub(crate) fn is_m4b(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m4b"))
}

/// The retry rule over an edition's trace events since its import.
fn attempt_allowed(traces: &[TraceEvent], imported_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let ours = || {
        traces
            .iter()
            .filter(move |t| t.stage == STAGE && t.at >= imported_at)
    };
    // A skip is final, except the old "already holds an M4B" one: that folder
    // is now adopted when its M4B matches (SKADI-T-0139).
    if ours().any(|t| t.event == "convert_skipped" && t.message != LEGACY_M4B_SKIP) {
        return false;
    }
    let failures: Vec<DateTime<Utc>> = ours()
        .filter(|t| t.event == "convert_failed")
        .map(|t| t.at)
        .collect();
    if failures.len() >= MAX_ATTEMPTS {
        return false;
    }
    failures
        .iter()
        .max()
        .is_none_or(|last| now - *last >= RETRY_AFTER)
}

/// The skip message before a matching M4B was adopted; such a skip is tried
/// again.
const LEGACY_M4B_SKIP: &str = "not converted: the folder already holds an M4B";

/// How far an M4B's length may differ from the other audio and still be the
/// same book.
const ADOPT_TOLERANCE: f64 = 0.03;

/// Whether an M4B of `m4b` and audio of `others` total length are one book.
pub(crate) fn same_length(m4b: Duration, others: Duration) -> bool {
    let (a, b) = (m4b.as_secs_f64(), others.as_secs_f64());
    b > 0.0 && ((a - b).abs() / b) <= ADOPT_TOLERANCE
}

/// The M4B tier for an AAC stream at `kbps`: the highest M4B tier at or below
/// it, else the lowest M4B tier.
#[must_use]
pub fn m4b_quality(kbps: u32) -> QualityId {
    let tier = AudioBitrate::from_kbps(kbps);
    let unknown = unknown_audiobook_id();
    let defs = default_audiobook_definitions();
    let m4b: Vec<_> = defs
        .iter()
        .filter(|d| d.id != unknown && d.format == AudioFormat::M4b)
        .collect();
    m4b.iter()
        .rfind(|d| d.bitrate <= tier)
        .or_else(|| m4b.first())
        .map_or(unknown, |d| d.id)
}

/// What `prepare` decided for one edition.
enum Job {
    Convert(Prepared),
    Adopt(Adopt),
}

/// An M4B already in the folder, of the same length as the other audio.
struct Adopt {
    m4b: PathBuf,
    /// The other audio: the originals the M4B replaces.
    sources: Vec<PathBuf>,
    kbps: u32,
}

/// Everything the conversion of one edition reads, decided before ffmpeg runs.
struct Prepared {
    /// Check the output within [`JOIN_TOLERANCE`] of the sources (a join).
    strict: bool,
    /// The sum of the sources' sizes: the most the output can take.
    need_bytes: u64,
    aref: String,
    sources: Vec<plan::Source>,
    source_kbps: Option<u32>,
    chapter_source: plan::ChapterSource,
    chapters: Vec<plan::Chapter>,
    /// Sum of the source durations, when every one is known.
    total: Option<Duration>,
    final_path: PathBuf,
    partial: PathBuf,
}

/// Gather the sources and decide the output. Blocking. `Err` carries the
/// outcome to report when the conversion cannot go ahead.
fn prepare(
    book: &Book,
    file: &BookFile,
    primary: &Path,
    naming: &crate::naming::AudiobookNaming,
    reserve: u64,
    join: bool,
) -> Result<Job, Outcome> {
    let skip = |s: &str| Err(Outcome::Skipped(s.to_string()));
    let Some(dir) = primary.parent().map(Path::to_path_buf) else {
        return skip("the imported file has no folder");
    };
    let root = &book.root_folder.path;
    if !root.as_os_str().is_empty() && (!dir.starts_with(root) || dir == *root) {
        return skip("the imported file is not in a book folder under the root folder");
    }
    // Two editions in one folder: joining "all the audio here" would merge them.
    if book.files.iter().any(|f| {
        f.id != file.id && imported_path(f).is_some_and(|(p, _)| p.parent() == Some(dir.as_path()))
    }) {
        return skip("the folder holds another edition of the book");
    }

    let mut audio = Vec::new();
    let mut cues = Vec::new();
    let entries = std::fs::read_dir(&dir)
        .map_err(|e| Outcome::Failed(format!("reading {}: {e}", dir.display())))?;
    for entry in entries.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with('.') || !p.is_file() {
            continue;
        }
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
        {
            cues.push(p);
        } else if crate::import::is_audio(&p) && !crate::import::is_excerpt(name) {
            audio.push(p);
        }
    }
    let m4bs: Vec<PathBuf> = audio.iter().filter(|p| is_m4b(p)).cloned().collect();
    if join {
        // Only a book of several parts is joined (SKADI-T-0796). A folder of
        // M4B parts is joined like any other; one M4B beside other audio is
        // a whole book with extras, left for a person.
        if audio.len() < 2 {
            return skip("a single-file book");
        }
        if !m4bs.is_empty() && m4bs.len() < audio.len() {
            return skip("the folder holds an M4B beside other audio");
        }
    } else if !m4bs.is_empty() {
        // One M4B of the same length as the rest is this book already
        // converted, often shipped in the same release: use it.
        let [m4b] = m4bs.as_slice() else {
            return skip("the folder holds more than one M4B");
        };
        let others: Vec<PathBuf> = audio.iter().filter(|p| !is_m4b(p)).cloned().collect();
        if !others.iter().any(|p| p == primary) {
            return Err(Outcome::Failed(format!(
                "the imported file {} is missing",
                primary.display()
            )));
        }
        let facts = skadi_media_probe::audio_facts(m4b);
        let total = others
            .iter()
            .map(|p| {
                skadi_media_probe::audio_facts(p)
                    .map(|f| f.duration)
                    .filter(|d| !d.is_zero())
            })
            .sum::<Option<Duration>>();
        return match (facts.as_ref().map(|f| f.duration), total) {
            (Some(len), Some(total)) if same_length(len, total) => Ok(Job::Adopt(Adopt {
                m4b: m4b.clone(),
                sources: others,
                kbps: facts.and_then(|f| f.bitrate_kbps).unwrap_or(64),
            })),
            _ => skip("the M4B in the folder is not the same length as the other audio"),
        };
    }
    if !audio.iter().any(|p| p == primary) {
        return Err(Outcome::Failed(format!(
            "the imported file {} is missing",
            primary.display()
        )));
    }
    plan::sort_natural(&mut audio);

    let mut sources = Vec::with_capacity(audio.len());
    let mut source_kbps = None;
    let mut need: u64 = 0;
    for p in audio {
        need = need.saturating_add(std::fs::metadata(&p).map_or(0, |m| m.len()));
        let facts = skadi_media_probe::audio_facts(&p);
        if source_kbps.is_none() {
            source_kbps = facts.as_ref().and_then(|f| f.bitrate_kbps);
        }
        sources.push(plan::Source {
            path: p,
            duration: facts.as_ref().map(|f| f.duration).filter(|d| !d.is_zero()),
            title: facts.and_then(|f| f.title),
        });
    }
    let total = sources.iter().map(|s| s.duration).sum::<Option<Duration>>();

    // One cue sheet is a chapter list; two are a puzzle, so neither is used.
    let cue = match cues.as_slice() {
        [one] => std::fs::read(one)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned()),
        _ => None,
    };
    let (chapter_source, chapters) = plan::plan_chapters(cue.as_deref(), &sources);

    let name = naming
        .path(
            root,
            book.authors.first().map(String::as_str),
            book.series.as_ref().map(|s| s.name.as_str()),
            book.series.as_ref().and_then(|s| s.position.as_deref()),
            &book.title,
            book.external_ids.asin.as_ref().map(|a| a.0.as_str()),
            Path::new("book.m4b"),
            true,
        )
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "book.m4b".into());
    let final_path = dir.join(&name);
    if final_path.exists() {
        return skip(&format!("{} already exists", final_path.display()));
    }
    let stem = Path::new(&name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("book")
        .to_string();
    let partial = dir.join(format!(".{stem}.partial.m4b"));
    // Ours by name: a leftover from a run the daemon did not finish.
    let _ = std::fs::remove_file(&partial);

    // The output is at most the size of the sources (AAC at or below their
    // rate), and both exist until the originals are retired.
    if let skadi_importer::SpaceVerdict::Insufficient { need, available } =
        skadi_importer::space_check(need, skadi_importer::available_space(&dir), reserve)
    {
        return Err(Outcome::Failed(format!(
            "not enough free space: needs {need} bytes, {available} free"
        )));
    }

    if join && total.is_none() {
        // The join is checked against the parts' length; unknown, it cannot be.
        return Err(Outcome::Failed(
            "the length of a part cannot be read, so the join cannot be checked".into(),
        ));
    }

    Ok(Job::Convert(Prepared {
        need_bytes: need,
        strict: join,
        aref: file.acquirable_ref().0,
        sources,
        source_kbps,
        chapter_source,
        chapters,
        total,
        final_path,
        partial,
    }))
}

/// Check ffmpeg's output: it reads as audio, is about as long as the sources,
/// and how many chapters it has. Returns `(duration, chapters, kbps)`.
fn check_output(
    partial: &Path,
    total: Option<Duration>,
    strict: bool,
) -> Result<(Duration, usize, Option<u32>), String> {
    let facts = skadi_media_probe::audio_facts(partial)
        .ok_or_else(|| "the output does not read as audio".to_string())?;
    if facts.duration.is_zero() {
        return Err("the output has no audio".into());
    }
    // A join is checked within 1% of the parts, both ways (SKADI-T-0796).
    if strict {
        let Some(total) = total else {
            return Err("the length of the parts is unknown".into());
        };
        if !within(facts.duration, total, JOIN_TOLERANCE) {
            return Err(format!(
                "the joined M4B is {:.1}s long, the parts {:.1}s: more than 1% apart",
                facts.duration.as_secs_f64(),
                total.as_secs_f64()
            ));
        }
    }
    // Probed lengths of VBR MP3s are estimates, so allow some slack; a
    // truncated encode is far shorter than this.
    if let Some(total) = total
        && facts.duration < total.mul_f64(0.9)
    {
        return Err(format!(
            "the output is {}s long, the sources {}s",
            facts.duration.as_secs(),
            total.as_secs()
        ));
    }
    let chapters = skadi_media_probe::chapters::chapters(partial).map_or(0, |c| c.len());
    Ok((facts.duration, chapters, facts.bitrate_kbps))
}

/// Whether `a` is within `tolerance` (a fraction) of `b`.
#[must_use]
pub fn within(a: Duration, b: Duration, tolerance: f64) -> bool {
    let (a, b) = (a.as_secs_f64(), b.as_secs_f64());
    b > 0.0 && ((a - b).abs() / b) <= tolerance
}

/// Copy `src` to `dest` as the worker copies a finished download to the
/// library (SKADI-T-0784, SKADI-T-0797): a temporary name beside `dest`, a
/// size check, then a rename. `dest` is replaced only by a whole copy; a
/// failure removes the temporary file. Blocking.
pub fn copy_checked(src: &Path, dest: &Path) -> Result<(), String> {
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("no file name in {}", dest.display()))?;
    let temp = dest.with_file_name(format!("{name}.skadi-copy"));
    let fail = |e: String| {
        let _ = std::fs::remove_file(&temp);
        Err(e)
    };
    let want = match std::fs::metadata(src) {
        Ok(m) => m.len(),
        Err(e) => return fail(format!("reading {}: {e}", src.display())),
    };
    if let Err(e) = std::fs::copy(src, &temp) {
        return fail(format!("copying the joined M4B to {}: {e}", temp.display()));
    }
    let got = std::fs::metadata(&temp).map_or(0, |m| m.len());
    if got != want {
        return fail(format!(
            "the copy of the joined M4B is {got} bytes, the buffer copy {want}"
        ));
    }
    if let Err(e) = std::fs::rename(&temp, dest) {
        return fail(format!("placing {}: {e}", dest.display()));
    }
    Ok(())
}

/// Move the joined parts into `dest`, a folder under the holding folder
/// (SKADI-T-0796). Returns `(held, kept)`; a part is kept in place only when
/// it cannot be moved. Never deletes. Blocking, best-effort.
fn hold_parts(parts: &[PathBuf], dest: &Path) -> (usize, usize) {
    let mut held = 0;
    let mut kept = 0;
    for p in parts {
        if skadi_importer::recycle(p, dest).is_some() {
            held += 1;
        } else {
            tracing::warn!(part = %p.display(), holding = %dest.display(), "join: a part could not be moved to the holding folder");
            kept += 1;
        }
    }
    (held, kept)
}

/// Retire the originals after the edition points at the M4B. Returns
/// `(removed, kept)`; a file is kept only when it cannot be removed. Blocking,
/// best-effort.
///
/// A file with another hard link is a second name for bytes the seeding
/// download also holds; that download is stopped with its data in the same
/// step, so the name is simply removed. A file that is the only copy goes to
/// the recycle bin when one is set, else it is deleted.
fn retire_originals(sources: &[PathBuf], bin: Option<&Path>) -> (usize, usize) {
    let mut removed = 0;
    let mut kept = 0;
    for p in sources {
        let gone = match bin {
            Some(bin) if link_count(p) <= 1 => skadi_importer::recycle(p, bin).is_some(),
            _ => std::fs::remove_file(p).is_ok(),
        };
        if gone {
            removed += 1;
        } else {
            kept += 1;
        }
    }
    (removed, kept)
}

#[cfg(unix)]
fn link_count(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).map_or(1, |m| m.nlink())
}

#[cfg(not(unix))]
fn link_count(_: &Path) -> u64 {
    1
}

/// The daemon-side worker: a pass on an interval, and soon after each import.
pub struct AudiobookConvertWorker {
    job: ConvertJob,
    interval: Duration,
}

impl AudiobookConvertWorker {
    #[must_use]
    pub fn new(job: ConvertJob, interval: Duration) -> Self {
        Self { job, interval }
    }
}

impl Worker for AudiobookConvertWorker {
    fn name(&self) -> &str {
        "audiobooks-m4b-convert"
    }

    fn run(self: Box<Self>, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            // Joins a restart cut short leave files in the buffer's join
            // folder; nothing else is in it (SKADI-T-0797).
            if let Some(b) = self.job.buffer.clone() {
                let _ = tokio::task::spawn_blocking(move || b.clear_leftovers()).await;
            }
            let mut ticker = tokio::time::interval(self.interval);
            ticker.tick().await; // skip the immediate first tick
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                    () = NUDGE.notified() => {
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            () = tokio::time::sleep(NUDGE_DELAY) => {}
                        }
                    }
                }
                let report = self.job.run_pass(&cancel).await;
                if report.candidates > 0 {
                    tracing::info!(?report, "m4b conversion pass");
                }
                // The parts of what imports just placed (SKADI-T-0796).
                let joined = self.job.join_queued(&cancel).await;
                if !joined.candidates.is_empty() {
                    tracing::info!(report = ?joined, "audiobook parts join");
                }
            }
        })
    }
}

/// How many books convert at the same time: the key's value, 1 to
/// [`MAX_CONCURRENCY`]; 3 when it is unset or unreadable.
fn concurrency(key: Option<u16>) -> usize {
    key.map_or(3, usize::from).clamp(1, MAX_CONCURRENCY)
}

#[cfg(test)]
pub(crate) mod tests;
