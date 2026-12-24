//! A playable sound track for a video whose main track phones and TVs cannot
//! decode (SKADI-T-0835, SKADI-A-0007).
//!
//! A Blu-ray copy often has DTS or TrueHD as its main track, then commentaries
//! in AC3. A phone has no DTS decoder, so its player takes the first track it
//! can decode: a commentary. This job adds an AC3 copy of the main track to the
//! file, directly after the main track, so that first decodable track is the
//! film.
//!
//! **Which files.** The ones in `audio_track_jobs`: an import queues its file
//! when it has a track a phone cannot decode ([`queue_if_needed`]), and an
//! admin queues the files already in the library ([`http`], SKADI-T-0836). The job reads the file itself
//! before it decides ([`plan::decide`]).
//!
//! **No data loss.** `ffmpeg` writes a new file under a hidden name in the
//! same folder: every stream copied, one track added. The job reads the new
//! file back ([`plan::check`]) and only then renames it over the old one. The
//! old file is never written to, so a hard link that still seeds keeps its
//! data. A failure removes the new file and leaves the old one.
//!
//! **One file at a time** over the whole daemon, unless
//! `import.add_playable_audio_concurrency` says more: each run reads and
//! writes a whole film on the library volume.
//!
//! **Visible.** A running job shows in `/activity` at stage `adding audio`;
//! its start and its end go to the item's trace stream (`audio_track_started`,
//! `audio_track_added`, `audio_track_skipped`, `audio_track_failed`). A failed
//! file is tried again after a day, three times in all.

pub mod http;
pub mod plan;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures::StreamExt;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use skadi_core::module::BoxFuture;
use skadi_core::streaming::is_decodable_audio;
use skadi_core::{MediaInfo, MediaKind, Result, Worker};
use skadi_store::{
    AudioTrackJob, AudioTrackJobRepo, AudioTrackJobState, ConfigRepo, Store, TraceEvent, TraceRepo,
};

use crate::ffmpeg;
use plan::{Container, Plan, Streams};

/// The config key that turns the job on. On by default.
pub const ENABLED_KEY: &str = "import.add_playable_audio";
/// The config key for how many files are changed at the same time.
pub const CONCURRENCY_KEY: &str = "import.add_playable_audio_concurrency";
/// The most files changed at the same time, whatever the key says.
pub const MAX_CONCURRENCY: usize = 4;
/// How often a worker looks for queued files when nothing nudges it.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How long a worker waits after an import nudge, so the acquire run can
/// finish its own writes first.
pub const NUDGE_DELAY: Duration = Duration::from_secs(30);
/// A failed file is tried again after this long…
pub const RETRY_AFTER: chrono::Duration = chrono::Duration::hours(24);
/// …this many times in all.
pub const MAX_ATTEMPTS: i32 = 3;
/// Free space the volume keeps beyond the second copy of the file.
pub const SPACE_RESERVE: u64 = 1 << 30;

const STAGE: &str = "adding audio";
const TRACE_STAGE: &str = "audio_track";
const PROBE_TIMEOUT: Duration = Duration::from_secs(90);

/// Every run holds `GATE_PERMITS / concurrency` permits: with the default of
/// one file at a time a run holds them all, across the movie and the series
/// worker. 12 divides by 1, 2, 3 and 4.
const GATE_PERMITS: u32 = 12;
static GATE: Semaphore = Semaphore::const_new(GATE_PERMITS as usize);

static NUDGE: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Wake the workers: a file was queued.
pub fn nudge() {
    NUDGE.notify_waiters();
}

/// The word `audio_track_jobs.kind` holds: the one the storage rows use.
#[must_use]
pub fn job_kind(kind: MediaKind) -> &'static str {
    skadi_library_scan::storage::kind_name(kind)
}

/// The word a trace row holds for a kind (as the acquire run writes it).
fn trace_kind(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Series => "tv",
        other => job_kind(other),
    }
}

/// Does the probe of an imported file show a track a phone cannot decode?
/// The cheap first look: the job reads the file itself before it decides.
#[must_use]
pub fn may_need_track(info: &MediaInfo) -> bool {
    info.audio
        .iter()
        .chain(info.audio_tracks.iter())
        .filter_map(|a| a.codec.as_deref())
        .any(needs_other_track)
}

/// An import placed this film or episode: queue it when it may need the
/// track. Best-effort: an import never fails because of this. Returns whether
/// the file was queued.
pub async fn queue_if_needed(
    store: &dyn AudioTrackJobRepo,
    kind: MediaKind,
    acquirable_ref: &str,
    info: &MediaInfo,
) -> bool {
    if !matches!(kind, MediaKind::Movie | MediaKind::Series) || !may_need_track(info) {
        return false;
    }
    match store
        .queue_audio_track_job(job_kind(kind), acquirable_ref, Utc::now())
        .await
    {
        Ok(queued) => {
            nudge();
            queued
        }
        Err(e) => {
            tracing::warn!(acquirable_ref, error = %e, "audio track: could not queue the file");
            false
        }
    }
}

/// A file of the library, as its domain knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub path: PathBuf,
    /// What `/activity` shows: the film, or the show and the episode.
    pub title: String,
}

/// A file already in the library that may need the track (SKADI-T-0836).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub acquirable_ref: String,
    pub size_bytes: u64,
}

/// Does the stored media info of a library file say it may need the track?
/// Its first sound track is one a phone cannot decode, and the file is MKV or
/// MP4. The first look of an admin's pass: it reads no file. The job reads the
/// file before it decides, and skips one that has a stand-in.
#[must_use]
pub fn is_candidate(info: &MediaInfo, path: &Path) -> bool {
    // The track list first: its codec names are the normal ones. `audio` of a
    // Matroska file can hold the container's own name (`A_DTS`, `A_TRUEHD`).
    let first = info
        .audio_tracks
        .first()
        .or(info.audio.as_ref())
        .and_then(|a| a.codec.as_deref());
    Container::of(path).is_some() && first.is_some_and(needs_other_track)
}

/// A codec name of a stored record that a phone cannot decode. The record of
/// a Matroska file can hold the container's name for the codec.
fn needs_other_track(codec: &str) -> bool {
    let c = codec.to_ascii_lowercase();
    let c = c.strip_prefix("a_").unwrap_or(&c);
    !is_decodable_audio(c)
}

static SOURCES: LazyLock<std::sync::Mutex<Vec<Arc<dyn AudioTrackSource>>>> =
    LazyLock::new(Default::default);

/// The domains that run this job, in kind order: each worker registers its
/// source. For the admin API.
#[must_use]
pub fn sources() -> Vec<Arc<dyn AudioTrackSource>> {
    let mut list = SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    list.sort_by_key(|s| job_kind(s.kind()));
    list
}

fn register(source: Arc<dyn AudioTrackSource>) {
    let mut list = SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // One source per kind: a domain that restarts replaces its own.
    list.retain(|s| s.kind() != source.kind());
    list.push(source);
}

/// The films, or the episodes: what a domain gives this job.
#[async_trait]
pub trait AudioTrackSource: Send + Sync {
    fn kind(&self) -> MediaKind;

    /// The imported file of this edition or episode. `None` when the item is
    /// gone or holds no file.
    async fn locate(&self, acquirable_ref: &str) -> Result<Option<Located>>;

    /// The files already in the library that may need the track
    /// ([`is_candidate`]): all of them, or those of one film or one show
    /// (`parent`: the movie id or the series id).
    async fn candidates(&self, parent: Option<&str>) -> Result<Vec<Candidate>>;

    /// The file was replaced by one with the track added: store what the
    /// probe of the new file found.
    async fn store_media_info(&self, acquirable_ref: &str, info: MediaInfo) -> Result<()>;
}

/// What one run did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The track was added. `message` says which.
    Added(String),
    /// The file does not need the track, or cannot take it. Final.
    Skipped(String),
    /// Not tried now, and no failed try is counted: no room on the volume, or
    /// an acquire run holds the item.
    Waiting(String),
    Failed(String),
}

/// What one pass over the queue did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    /// The job is on.
    pub enabled: bool,
    /// The job is on but ffmpeg or ffprobe cannot be run.
    pub tools_missing: bool,
    pub due: usize,
    pub added: usize,
    pub skipped: usize,
    pub waiting: usize,
    pub failed: usize,
}

/// The job for one domain.
#[derive(Clone)]
pub struct AudioTrackJobRunner {
    store: Store,
    source: Arc<dyn AudioTrackSource>,
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl AudioTrackJobRunner {
    /// A job using `ffmpeg` and `ffprobe` from `PATH`.
    #[must_use]
    pub fn new(store: Store, source: Arc<dyn AudioTrackSource>) -> Self {
        Self::with_tools(store, source, "ffmpeg".into(), "ffprobe".into())
    }

    #[must_use]
    pub fn with_tools(
        store: Store,
        source: Arc<dyn AudioTrackSource>,
        ffmpeg: PathBuf,
        ffprobe: PathBuf,
    ) -> Self {
        Self {
            store,
            source,
            ffmpeg,
            ffprobe,
        }
    }

    async fn config(&self) -> skadi_config::ConfigView {
        match self.store.list_config().await {
            Ok(entries) => {
                skadi_config::ConfigView::from_pairs(entries.into_iter().map(|e| (e.key, e.value)))
            }
            Err(_) => skadi_config::ConfigView::from_pairs(std::iter::empty()),
        }
    }

    /// One pass: when the job is on, run every due file of this domain.
    /// Returns early when `cancel` fires.
    pub async fn run_pass(&self, cancel: &CancellationToken) -> PassReport {
        let mut report = PassReport::default();
        let view = self.config().await;
        // Unreadable reads as the default, and the default is on.
        report.enabled = view.get_bool(ENABLED_KEY).unwrap_or(true);
        if !report.enabled {
            return report;
        }
        let kind = job_kind(self.source.kind());
        let due = match self
            .store
            .due_audio_track_jobs(kind, Utc::now(), RETRY_AFTER, 500)
            .await
        {
            Ok(due) => due,
            Err(e) => {
                tracing::warn!(error = %e, "audio track: could not read the queue");
                return report;
            }
        };
        report.due = due.len();
        if due.is_empty() {
            return report;
        }
        if !ffmpeg::available(&self.ffmpeg).await || !ffmpeg::available(&self.ffprobe).await {
            tracing::warn!("audio track: ffmpeg or ffprobe cannot be run; the queue waits");
            report.tools_missing = true;
            return report;
        }
        let n = concurrency(view.get_u16(CONCURRENCY_KEY).ok());
        let permits = GATE_PERMITS / n as u32;
        let outcomes: Vec<Option<Outcome>> = futures::stream::iter(due)
            .map(|job| async move {
                let _turn = tokio::select! {
                    () = cancel.cancelled() => return None,
                    p = GATE.acquire_many(permits) => p.ok()?,
                };
                if cancel.is_cancelled() {
                    return None;
                }
                Some(self.run_tracked(&job, cancel).await)
            })
            .buffer_unordered(n)
            .collect()
            .await;
        for o in outcomes.into_iter().flatten() {
            match o {
                Outcome::Added(_) => report.added += 1,
                Outcome::Skipped(_) => report.skipped += 1,
                Outcome::Waiting(_) => report.waiting += 1,
                Outcome::Failed(_) => report.failed += 1,
            }
        }
        report
    }

    /// One job under an `/activity` entry, with its trace events and its row.
    async fn run_tracked(&self, job: &AudioTrackJob, cancel: &CancellationToken) -> Outcome {
        let aref = job.acquirable_ref.as_str();
        let located = match self.source.locate(aref).await {
            Ok(Some(l)) => l,
            Ok(None) => {
                let why = "the item holds no file now".to_string();
                self.finish(aref, AudioTrackJobState::Skipped, &why).await;
                return Outcome::Skipped(why);
            }
            Err(e) => return Outcome::Waiting(format!("the item could not be read: {e}")),
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let tracker = skadi_hunter::tracker();
        // An acquire run (an upgrade) owns this item; the next pass tries.
        if !tracker.try_start(run_id.clone(), self.source.kind(), aref.to_string()) {
            return Outcome::Waiting("an acquire run holds the item".into());
        }
        tracker.set_stage(aref, STAGE);
        tracker.set_title(aref, Some(located.title.clone()));
        let _done = FinishOnDrop(aref.to_string());

        let outcome = add_track(&self.ffmpeg, &self.ffprobe, &located.path, cancel, || {
            let (store, kind) = (self.store.clone(), self.source.kind());
            let (aref, run_id, title) = (aref.to_string(), run_id.clone(), located.title.clone());
            async move {
                let message = format!("adding a playable sound track to \"{title}\"");
                trace(
                    &store,
                    kind,
                    &aref,
                    &run_id,
                    "audio_track_started",
                    message,
                    None,
                )
                .await;
            }
        })
        .await;
        // A shutdown is not the file's fault: nothing is recorded, and the
        // row stays queued.
        if cancel.is_cancelled() {
            return outcome;
        }
        let (event, message, detail) = match &outcome {
            Outcome::Added(what) => {
                self.record_new_file(aref, &located.path).await;
                self.finish(aref, AudioTrackJobState::Done, what).await;
                ("audio_track_added", what.clone(), None)
            }
            Outcome::Skipped(why) => {
                self.finish(aref, AudioTrackJobState::Skipped, why).await;
                (
                    "audio_track_skipped",
                    format!("no sound track added: {why}"),
                    None,
                )
            }
            Outcome::Waiting(why) => {
                tracing::info!(title = %located.title, why, "audio track: waits");
                return outcome;
            }
            Outcome::Failed(why) => {
                let state = self
                    .store
                    .fail_audio_track_job(aref, why, MAX_ATTEMPTS, Utc::now())
                    .await;
                let again = match state {
                    Ok(AudioTrackJobState::Failed) => "it is not tried again",
                    _ => "it is tried again in a day",
                };
                tracing::warn!(title = %located.title, error = %why, "audio track: failed");
                (
                    "audio_track_failed",
                    format!("the sound track was not added and the file is unchanged; {again}"),
                    Some(why.clone()),
                )
            }
        };
        trace(
            &self.store,
            self.source.kind(),
            aref,
            &run_id,
            event,
            message,
            detail,
        )
        .await;
        outcome
    }

    /// The file at `path` is a new one: store its media info, and its size,
    /// links and identity. Best-effort: the scan and the storage sweep find a
    /// file whose facts are old.
    async fn record_new_file(&self, aref: &str, path: &Path) {
        use skadi_library_scan::Prober as _;
        let probe = path.to_path_buf();
        let info =
            tokio::task::spawn_blocking(move || skadi_library_scan::DefaultProber.probe(&probe))
                .await
                .unwrap_or(None);
        // A probe that read nothing keeps the old media info.
        if let Some(info) = info
            && let Err(e) = self.source.store_media_info(aref, info).await
        {
            tracing::warn!(aref, error = %e, "audio track: the new media info was not stored");
        }
        skadi_library_scan::storage::record_file(&self.store, self.source.kind(), aref, path).await;
    }

    async fn finish(&self, aref: &str, state: AudioTrackJobState, message: &str) {
        if let Err(e) = self
            .store
            .finish_audio_track_job(aref, state, message, Utc::now())
            .await
        {
            tracing::warn!(aref, error = %e, "audio track: the job row was not updated");
        }
    }
}

async fn trace(
    store: &Store,
    kind: MediaKind,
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
        kind: trace_kind(kind).into(),
        acquirable_ref: aref.to_string(),
        stage: TRACE_STAGE.into(),
        event: event.into(),
        message,
        detail,
    };
    if let Err(e) = store.record_trace(&entry).await {
        tracing::warn!(error = %e, event, "audio track: recording trace failed");
    }
}

/// Removes the `/activity` entry however the run ends.
struct FinishOnDrop(String);

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        skadi_hunter::tracker().finish(&self.0);
    }
}

/// How many files are changed at the same time: the key's value, 1 to
/// [`MAX_CONCURRENCY`]; 1 when it is unset or unreadable.
fn concurrency(key: Option<u16>) -> usize {
    key.map_or(1, usize::from).clamp(1, MAX_CONCURRENCY)
}

/// The streams of `file`, read with `ffprobe`.
pub async fn probe(ffprobe: &Path, file: &Path) -> std::result::Result<Streams, String> {
    let child = tokio::process::Command::new(ffprobe)
        .args(plan::PROBE_ARGS)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("ffprobe could not be started ({}): {e}", ffprobe.display()))?;
    let out = tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("ffprobe took longer than {}s", PROBE_TIMEOUT.as_secs()))?
        .map_err(|e| format!("ffprobe failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffprobe failed: {}", err.trim()));
    }
    plan::parse(&String::from_utf8_lossy(&out.stdout))
}

/// The hidden name the new file is written under, in the folder of `path`.
#[must_use]
pub fn work_path(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.skadi-audio"))
}

/// Size and modification time: enough to see that a file was replaced.
fn fingerprint(path: &Path) -> std::io::Result<(u64, Option<std::time::SystemTime>)> {
    let m = std::fs::metadata(path)?;
    Ok((m.len(), m.modified().ok()))
}

/// Add the track to the file at `path`, if it needs one. `on_start` runs once
/// the file is known to need it, before `ffmpeg` starts.
///
/// Never writes into the file at `path`: the new file replaces it by a rename,
/// after the check, or not at all.
pub async fn add_track<F, Fut>(
    ffmpeg_bin: &Path,
    ffprobe: &Path,
    path: &Path,
    cancel: &CancellationToken,
    on_start: F,
) -> Outcome
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    let before = match probe(ffprobe, path).await {
        Ok(s) => s,
        Err(e) => return Outcome::Failed(e),
    };
    let plan = match plan::decide(&before.audio) {
        Ok(plan) => plan,
        Err(skip) => return Outcome::Skipped(skip.message()),
    };
    let Some(container) = Container::of(path) else {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("none");
        return Outcome::Skipped(format!(
            "the file is {ext}; only MKV and MP4 files get the track"
        ));
    };
    let work = work_path(path);
    let (p, w) = (path.to_path_buf(), work.clone());
    let ready = tokio::task::spawn_blocking(move || {
        // What a run that a restart cut short left behind.
        let _ = std::fs::remove_file(&w);
        let seen = fingerprint(&p).map_err(|e| Outcome::Failed(format!("the file: {e}")))?;
        let free = skadi_importer::available_space(&p);
        match skadi_importer::space_check(seen.0, free, SPACE_RESERVE) {
            skadi_importer::SpaceVerdict::Fits => Ok(seen),
            skadi_importer::SpaceVerdict::Insufficient { need, available } => {
                Err(Outcome::Waiting(format!(
                    "the volume has room for {} MB and a second copy of the file needs {} MB",
                    available >> 20,
                    need >> 20
                )))
            }
        }
    })
    .await;
    let seen = match ready {
        Ok(Ok(seen)) => seen,
        Ok(Err(outcome)) => return outcome,
        Err(e) => return Outcome::Failed(format!("the space check stopped: {e}")),
    };

    on_start().await;
    let args = plan::ffmpeg_args(path, &work, before.audio.len(), &plan, container);
    let total = Duration::from_secs_f64(before.duration);
    let ran = ffmpeg::run(
        ffmpeg_bin,
        &args,
        Some(total),
        ffmpeg::timeout_for(Some(total)),
        cancel,
        |_| {},
    )
    .await;
    let checked = match ran {
        Err(e) => Err(e.to_string()),
        Ok(()) => match probe(ffprobe, &work).await {
            Err(e) => Err(format!("the new file could not be read: {e}")),
            Ok(after) => plan::check(&before, &after, &plan),
        },
    };
    let (p, w) = (path.to_path_buf(), work.clone());
    let swapped = tokio::task::spawn_blocking(move || {
        let swap = || -> std::result::Result<(), String> {
            checked?;
            // An upgrade or a person replaced the file while ffmpeg ran: the
            // new file is a copy of what is gone.
            let now = fingerprint(&p).map_err(|e| format!("the file: {e}"))?;
            if now != seen {
                return Err("the file changed while the track was added".into());
            }
            if let Ok(m) = std::fs::metadata(&p) {
                let _ = std::fs::set_permissions(&w, m.permissions());
            }
            std::fs::rename(&w, &p).map_err(|e| format!("replacing the file: {e}"))
        };
        let done = swap();
        if done.is_err() {
            let _ = std::fs::remove_file(&w);
        }
        done
    })
    .await
    .unwrap_or_else(|e| Err(format!("the swap stopped: {e}")));
    match swapped {
        Ok(()) => Outcome::Added(added_message(&before, &plan)),
        Err(why) => Outcome::Failed(why),
    }
}

fn added_message(before: &Streams, plan: &Plan) -> String {
    let main = &before.audio[plan.main];
    format!(
        "added sound track {}: {}, a copy of the {} main track",
        plan.position() + 1,
        plan.title,
        main.codec
    )
}

/// The worker of one domain: wakes on a timer and after an import.
pub struct AudioTrackWorker {
    job: AudioTrackJobRunner,
    interval: Duration,
    name: String,
}

impl AudioTrackWorker {
    #[must_use]
    pub fn new(job: AudioTrackJobRunner, interval: Duration) -> Self {
        let name = format!("{}-audio-track", job_kind(job.source.kind()));
        register(job.source.clone());
        Self {
            job,
            interval,
            name,
        }
    }
}

impl Worker for AudioTrackWorker {
    fn name(&self) -> &str {
        &self.name
    }

    fn run(self: Box<Self>, cancel: CancellationToken) -> BoxFuture<'static, ()> {
        Box::pin(async move {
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
                if report.due > 0 {
                    tracing::info!(worker = %self.name, ?report, "audio track pass");
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;
