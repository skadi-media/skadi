//! Download job queue (SKADI-T-0085).
//!
//! The durable interface between the main daemon and the VPN-isolated download
//! worker (SKADI-I-0013). The daemon's `DbDownloader` `enqueue`s a `queued` row;
//! the worker `claim_next`s it, drives librqbit, and writes progress/completion
//! back. Neither side calls the other — both just reach this table — so the
//! queue is the crash-recoverable record of every in-flight transfer.
//!
//! `v1` claim is deliberately simple (single worker assumed): [`claim_next`]
//! flips the oldest `queued` row to `downloading`, guarded by a status check so
//! a re-claim can't double-grab. A claim **lease** (SKADI-T-0214) — refreshed by
//! the worker's per-tick [`heartbeat`] and swept by [`reclaim_expired_downloads`]
//! — recovers rows a crashed worker left `downloading`.
//!
//! [`heartbeat`]: DownloadJobRepo::heartbeat
//! [`reclaim_expired_downloads`]: DownloadJobRepo::reclaim_expired_downloads
//!
//! [`claim_next`]: DownloadJobRepo::claim_next

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_dualdb::DualConnection;
use diesel_dualdb::types::{Json, Timestamp};

use skadi_core::{AppError, Result};

use crate::schema::downloads;
use crate::{Store, db_err};

/// Rows the download list reads of this process have returned
/// (SKADI-T-0806): `list_downloads`, `list_downloads_with_status` and
/// `list_remove_requested`. A cheap gauge of how much of the table a loop
/// reads; tests use it to show a hot path reads no history.
static DOWNLOAD_ROWS_READ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The rows the download list reads of this process have returned so far
/// (SKADI-T-0806).
#[must_use]
pub fn download_rows_read() -> u64 {
    DOWNLOAD_ROWS_READ.load(std::sync::atomic::Ordering::Relaxed)
}

fn count_rows_read(n: usize) {
    DOWNLOAD_ROWS_READ.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Lifecycle state of a download job. Walks `Queued → Downloading →
/// Completed|Error`; teardown is `RemoveRequested → Removed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadJobStatus {
    Queued,
    Downloading,
    /// Operator-paused (SKADI-T-0168). The worker pauses librqbit; the row is not
    /// claimed again until `resume()` flips it back to `queued`.
    Paused,
    /// Downloading but **stuck**: no progress and no peers for the configured
    /// stall timeout (SKADI-T-0213). Still actively tracked — distinct from `Error`
    /// — and flips back to `Downloading` when transfer resumes.
    Stalled,
    /// Held by the worker because the download can never fit in its download
    /// buffer (SKADI-T-0784): bigger than the buffer's size cap, or than the
    /// buffer with every seed evicted. `error` says why, with the sizes and the
    /// limits. Like `Paused`, it is held and not failed: nothing is blocklisted,
    /// and [`resume`](DownloadJobRepo::resume) puts it back in the queue to be
    /// tried again under the limits of that time.
    BufferTooSmall,
    /// Set aside by the worker after a stretch with no progress (SKADI-T-0789):
    /// no metadata or no peers since the claim, or no byte fetched for a long
    /// time. Its slot goes to the next download of its type; at `retry_after`
    /// the worker puts it back at the end of its type's queue. `error` says
    /// why, `set_aside_count` how many times in a row. Held, not failed: the
    /// fetched data stays, and nothing is blocklisted.
    SetAside,
    Completed,
    /// Finished downloading and **stopped seeding** because a seed-ratio/seed-time
    /// limit was reached (SKADI-T-0210). Terminal: the data is kept but the worker
    /// no longer seeds or re-attaches it.
    Seeded,
    Error,
    RemoveRequested,
    Removed,
}

impl DownloadJobStatus {
    /// The on-disk string (the `status` column value).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadJobStatus::Queued => "queued",
            DownloadJobStatus::Downloading => "downloading",
            DownloadJobStatus::Paused => "paused",
            DownloadJobStatus::Stalled => "stalled",
            DownloadJobStatus::BufferTooSmall => "buffer_too_small",
            DownloadJobStatus::SetAside => "set_aside",
            DownloadJobStatus::Completed => "completed",
            DownloadJobStatus::Seeded => "seeded",
            DownloadJobStatus::Error => "error",
            DownloadJobStatus::RemoveRequested => "remove_requested",
            DownloadJobStatus::Removed => "removed",
        }
    }

    /// Whether a row in this status is still in flight for its item
    /// (SKADI-T-0795): waiting in the queue, in a slot, or held (paused, set
    /// aside, too big for the buffer). A finished, failed, given-up or removed
    /// row is not.
    #[must_use]
    pub fn is_live(self) -> bool {
        matches!(
            self,
            DownloadJobStatus::Queued
                | DownloadJobStatus::Downloading
                | DownloadJobStatus::Stalled
                | DownloadJobStatus::Paused
                | DownloadJobStatus::BufferTooSmall
                | DownloadJobStatus::SetAside
        )
    }

    /// Every status but `seeded` and `removed` (SKADI-T-0806): the rows whose
    /// torrent or files the worker may still hold. The two left out are
    /// finished history, which grows forever and which no worker path needs.
    pub const WORKER_HELD: [DownloadJobStatus; 9] = [
        DownloadJobStatus::Queued,
        DownloadJobStatus::Downloading,
        DownloadJobStatus::Paused,
        DownloadJobStatus::Stalled,
        DownloadJobStatus::BufferTooSmall,
        DownloadJobStatus::SetAside,
        DownloadJobStatus::Completed,
        DownloadJobStatus::Error,
        DownloadJobStatus::RemoveRequested,
    ];

    /// Every status, for tests that walk them.
    pub const ALL: [DownloadJobStatus; 11] = [
        DownloadJobStatus::Queued,
        DownloadJobStatus::Downloading,
        DownloadJobStatus::Paused,
        DownloadJobStatus::Stalled,
        DownloadJobStatus::BufferTooSmall,
        DownloadJobStatus::SetAside,
        DownloadJobStatus::Completed,
        DownloadJobStatus::Seeded,
        DownloadJobStatus::Error,
        DownloadJobStatus::RemoveRequested,
        DownloadJobStatus::Removed,
    ];

    /// Parse a stored `status` value.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "queued" => DownloadJobStatus::Queued,
            "downloading" => DownloadJobStatus::Downloading,
            "paused" => DownloadJobStatus::Paused,
            "stalled" => DownloadJobStatus::Stalled,
            "buffer_too_small" => DownloadJobStatus::BufferTooSmall,
            "set_aside" => DownloadJobStatus::SetAside,
            "completed" => DownloadJobStatus::Completed,
            "seeded" => DownloadJobStatus::Seeded,
            "error" => DownloadJobStatus::Error,
            "remove_requested" => DownloadJobStatus::RemoveRequested,
            "removed" => DownloadJobStatus::Removed,
            other => {
                return Err(AppError::Internal(format!(
                    "unknown download status {other:?}"
                )));
            }
        })
    }
}

/// A request to enqueue a new download. The repo generates the id + timestamps
/// and sets `status = queued`, `progress/total = 0`, `files = []`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDownloadJob {
    /// The acquirable this download is for (opaque ref the domain understands).
    pub acquirable_ref: String,
    /// A magnet URI or an http(s) URL to a `.torrent`.
    pub source: String,
    /// Optional category (the importer uses it to file the result).
    pub category: Option<String>,
    /// Where the worker downloads + seeds (librqbit output folder). `None` ⇒
    /// the worker uses its configured default download dir.
    pub incomplete_dir: Option<String>,
    /// Where finished files are hardlinked on completion (the clean "done"
    /// view). `None` ⇒ the worker reports the incomplete paths directly.
    pub complete_dir: Option<String>,
}

/// Live progress written by the worker while a job is `downloading`. The metric
/// fields are `Some` only while the torrent is live (SKADI-T-0166); `None` clears
/// stale values when it isn't (e.g. initializing / paused).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DownloadProgress {
    pub progress_bytes: i64,
    pub total_bytes: i64,
    /// The resolved torrent info-hash, once known.
    pub info_hash: Option<String>,
    /// Download / upload rate in bytes per second.
    pub down_speed_bps: Option<i64>,
    pub up_speed_bps: Option<i64>,
    /// Total bytes uploaded so far (for the seed ratio = uploaded / downloaded).
    pub uploaded_bytes: Option<i64>,
    /// Connected (live) peers, and total peers seen this session.
    pub peers: Option<i32>,
    pub peers_seen: Option<i32>,
    /// Estimated seconds remaining, when librqbit reports it.
    pub eta_seconds: Option<i64>,
    /// The client's own transfer state this tick (SKADI-T-0394): `initializing`,
    /// `live`, `paused`, `error`. Lets the hunter tell "the client has not started
    /// this yet" from "live but finding no peers" — only the latter can stall.
    pub client_state: Option<String>,
}

/// One row in the `downloads` queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadJob {
    pub id: String,
    pub acquirable_ref: String,
    pub source: String,
    pub category: Option<String>,
    pub status: DownloadJobStatus,
    pub info_hash: Option<String>,
    pub progress_bytes: i64,
    pub total_bytes: i64,
    /// Live torrent metrics (SKADI-T-0166); `None` until the worker reports them.
    pub down_speed_bps: Option<i64>,
    pub up_speed_bps: Option<i64>,
    pub uploaded_bytes: Option<i64>,
    pub peers: Option<i32>,
    pub peers_seen: Option<i32>,
    pub eta_seconds: Option<i64>,
    /// Absolute output file paths (populated on completion; the importer
    /// hardlinks these).
    pub files: Vec<String>,
    pub error: Option<String>,
    pub worker_id: Option<String>,
    /// Whether a removal should delete the downloaded data (vs keep it for
    /// seeding/import). Only meaningful once `status = remove_requested`.
    pub delete_data: bool,
    /// Where the worker downloads + seeds (librqbit output folder).
    pub incomplete_dir: Option<String>,
    /// Where finished files are hardlinked on completion.
    pub complete_dir: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// When the job finished downloading and began seeding (SKADI-T-0210); `None`
    /// until completion. Drives the seed-time limit (`seeded_secs = now - completed_at`).
    pub completed_at: Option<DateTime<Utc>>,
    /// When the worker's claim lease lapses (SKADI-T-0214); refreshed every tick
    /// while tracked. `None` until the first heartbeat after a claim. A lapsed lease
    /// means the worker died and the row can be reclaimed.
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// When the row went `stalled` (SKADI-T-0708); `None` while it is not. Set
    /// by [`set_download_stalled`] on the flip to `stalled` and cleared on the
    /// flip back, so the Downloads page can say how long a transfer has been
    /// stalled (`updated_at` moves on every progress tick and cannot).
    pub stalled_at: Option<DateTime<Utc>>,
    /// What the download **client** says the transfer is doing right now —
    /// `initializing` (queued behind the client's hash/init work, or fetching
    /// magnet metadata), `live`, `paused`, `error` (SKADI-T-0394). Distinct from
    /// `status`, which is skadi's own view: a row can be `downloading` with the
    /// client still `initializing`, which is exactly the case the stall watch used
    /// to mistake for a dead transfer. `None` when the client reports nothing.
    pub client_state: Option<String>,
    /// What the transfer was grabbed for (SKADI-T-0689): the domain kind string
    /// (`movie`, `tv`, `audiobook`, …) and the acquirable ref. The hunter writes
    /// them at hand-off ([`set_download_target`]); `None` on rows from before, and
    /// on transfers no hunter run grabbed. (`acquirable_ref` above is the release
    /// title, not the item.)
    ///
    /// [`set_download_target`]: DownloadJobRepo::set_download_target
    pub target_kind: Option<String>,
    pub target_ref: Option<String>,
    /// How the import of this transfer went (SKADI-T-0689): `imported` or
    /// `failed` ([`ImportState`]), with the reason in `import_error`. `None` until
    /// an import step ends.
    pub import_state: Option<ImportState>,
    pub import_error: Option<String>,
    /// Claim priority (SKADI-T-0692): the worker claims `queued` rows by
    /// `priority` descending, then oldest first. 0 on every new row, so the
    /// queue is FIFO until the operator moves a row
    /// ([`move_queued_download`](DownloadJobRepo::move_queued_download)) or sets
    /// it ([`set_download_priority`](DownloadJobRepo::set_download_priority)).
    pub priority: i32,
    /// Set-asides in a row without progress (SKADI-T-0789); starts again from
    /// 1 when a try made progress. 0 on a row never set aside.
    pub set_aside_count: i32,
    /// When a `set_aside` row goes back in the queue (SKADI-T-0789); `None`
    /// otherwise.
    pub retry_after: Option<DateTime<Utc>>,
    /// When the row last entered the queue (SKADI-T-0789): the claim order
    /// after `priority`. The creation time, until a set-aside puts it back.
    pub queued_at: Option<DateTime<Utc>>,
}

/// How the reason of a download stopped for good after its last set-aside
/// begins (SKADI-T-0789): "Stopped after 5 tries with no progress. …".
pub const NO_PROGRESS_STOP: &str = "Stopped after ";

impl DownloadJob {
    /// Whether the worker stopped this download for good after its last
    /// set-aside (SKADI-T-0790): `error`, set aside before, and the stop's
    /// reason. Any other `error` is a plain failure.
    #[must_use]
    pub fn stopped_for_no_progress(&self) -> bool {
        self.status == DownloadJobStatus::Error
            && self.set_aside_count > 0
            && self
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with(NO_PROGRESS_STOP))
    }
}

/// What [`set_aside`](DownloadJobRepo::set_aside) did to a row (SKADI-T-0789).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetAsideOutcome {
    /// The row is `set_aside` until `retry_after`; `count` set-asides in a row.
    SetAside {
        count: i32,
        retry_after: DateTime<Utc>,
    },
    /// The row reached the last try: it is `error`, for good, with the reason.
    Stopped { count: i32 },
    /// The row was not `downloading` or `stalled`: nothing changed.
    NotTracked,
}

/// When and how often a download with no progress is set aside
/// (SKADI-T-0789). Durations in seconds; `0` turns a window off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetAsidePolicy {
    /// No progress for this long since the claim, with nothing ever fetched
    /// (no metadata or no peers): set aside. Default 30 minutes.
    pub unstarted_secs: i64,
    /// No byte fetched for this long, after some data was: set aside. Default
    /// 2 hours.
    pub stalled_secs: i64,
    /// The wait after the first set-aside; it doubles for each one in a row
    /// without progress. Default 1 hour.
    pub wait_secs: i64,
    /// The set-aside that stops the download for good. Default 5.
    pub max_tries: i32,
}

impl Default for SetAsidePolicy {
    fn default() -> Self {
        Self {
            unstarted_secs: 30 * 60,
            stalled_secs: 2 * 60 * 60,
            wait_secs: 60 * 60,
            max_tries: 5,
        }
    }
}

impl SetAsidePolicy {
    /// The wait after the `count`th set-aside in a row: `wait`, then twice
    /// that, four times … (1 h, 2 h, 4 h, 8 h by default).
    #[must_use]
    pub fn wait_after(&self, count: i32) -> chrono::Duration {
        let doublings = u32::try_from(count.saturating_sub(1).clamp(0, 30)).unwrap_or(0);
        chrono::Duration::seconds(self.wait_secs.max(0).saturating_mul(1i64 << doublings))
    }

    /// The no-progress window of a try: `unstarted` while nothing of the
    /// download was ever fetched, `stalled` once some was. `None` when that
    /// window is off.
    #[must_use]
    pub fn window(&self, ever_fetched: bool) -> Option<std::time::Duration> {
        let secs = if ever_fetched {
            self.stalled_secs
        } else {
            self.unstarted_secs
        };
        (secs > 0).then(|| std::time::Duration::from_secs(secs as u64))
    }
}

/// The download queue a row belongs to (SKADI-T-0787): one per media type, each
/// with its own slots (`worker.slots_*`). The worker claims each queue on its
/// own, up to that queue's free slots, so one type cannot take another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MediaQueue {
    Movie,
    Tv,
    Audiobook,
}

impl MediaQueue {
    /// Every queue, in a fixed order (movie, tv, audiobook).
    pub const ALL: [MediaQueue; 3] = [MediaQueue::Movie, MediaQueue::Tv, MediaQueue::Audiobook];

    /// The domain kind string of the queue (`movie`, `tv`, `audiobook`), the
    /// same strings as `target_kind`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MediaQueue::Movie => "movie",
            MediaQueue::Tv => "tv",
            MediaQueue::Audiobook => "audiobook",
        }
    }

    /// The queue of a row, from what it was grabbed for.
    ///
    /// 1. `target_kind` (SKADI-T-0689) when it names a queue.
    /// 2. Else the Newznab `category` the row was enqueued with: `2xxx`
    ///    Movies, `5xxx` TV, `3xxx` Audio and `7xxx` Books are audiobooks.
    ///    The hunter writes `target_kind` just *after* the enqueue, and rows
    ///    from before SKADI-T-0689 have none; the category is on every row the
    ///    daemon enqueues, from the first moment, and gives the same queue
    ///    (movies grab with 2000, TV with 5000, audiobooks with 3030).
    /// 3. Else the film queue. A row with no type at all (no target, no
    ///    category, or a category of no queue) goes where the hunter's own
    ///    fallback sends a grab with no category: `Category(2000)`, movies.
    #[must_use]
    pub fn of(target_kind: Option<&str>, category: Option<&str>) -> MediaQueue {
        match target_kind {
            Some("movie") => return MediaQueue::Movie,
            Some("tv") => return MediaQueue::Tv,
            Some("audiobook") => return MediaQueue::Audiobook,
            _ => {}
        }
        let number = category.and_then(|c| c.trim().parse::<u32>().ok());
        match number.map(|n| n / 1000) {
            Some(5) => MediaQueue::Tv,
            Some(3 | 7) => MediaQueue::Audiobook,
            _ => MediaQueue::Movie,
        }
    }
}

impl DownloadJob {
    /// The download queue of this row ([`MediaQueue::of`]).
    #[must_use]
    pub fn queue(&self) -> MediaQueue {
        MediaQueue::of(self.target_kind.as_deref(), self.category.as_deref())
    }
}

/// A move of one queued row within the claim order (SKADI-T-0692).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueMove {
    /// One place earlier in the claim order.
    Up,
    /// One place later.
    Down,
    /// First in the claim order: the next row the worker claims.
    Top,
}

impl QueueMove {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            QueueMove::Up => "up",
            QueueMove::Down => "down",
            QueueMove::Top => "top",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "up" => Some(QueueMove::Up),
            "down" => Some(QueueMove::Down),
            "top" => Some(QueueMove::Top),
            _ => None,
        }
    }
}

/// The outcome of the import of a finished transfer (SKADI-T-0689).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportState {
    Imported,
    Failed,
}

impl ImportState {
    /// The stored `import_state` value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ImportState::Imported => "imported",
            ImportState::Failed => "failed",
        }
    }

    /// Parse a stored value; an unknown one reads as `None` (tolerant read).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "imported" => Some(ImportState::Imported),
            "failed" => Some(ImportState::Failed),
            _ => None,
        }
    }
}

/// The daemon enqueues + reads; the worker claims, writes progress, and tears
/// down. Both sides go through this one repo.
#[async_trait]
pub trait DownloadJobRepo: Send + Sync {
    /// Insert a new `queued` job; returns the stored row (with generated id).
    async fn enqueue(&self, req: &NewDownloadJob) -> Result<DownloadJob>;
    /// Fetch one job by id.
    async fn get_download(&self, id: &str) -> Result<Option<DownloadJob>>;
    /// Atomically claim the next `queued` job for `worker_id` — highest
    /// `priority` first, then the oldest (SKADI-T-0692) — flipping it to
    /// `downloading`. Returns `None` when nothing is queued. (Guarded by a
    /// status check so a concurrent claim can't double-grab.)
    async fn claim_next(&self, worker_id: &str) -> Result<Option<DownloadJob>>;
    /// [`claim_next`](Self::claim_next) within one media queue
    /// (SKADI-T-0787): the next `queued` row of `queue`, in the same order
    /// (highest `priority`, then the oldest). Rows of the other queues are
    /// not looked at. `None` when that queue has nothing queued.
    async fn claim_next_in(
        &self,
        worker_id: &str,
        queue: MediaQueue,
    ) -> Result<Option<DownloadJob>>;
    /// Count rows currently `downloading` or `stalled` — the active transfers
    /// (SKADI-T-0212).
    async fn count_active_downloads(&self) -> Result<i64>;
    /// The active transfers of one media queue (SKADI-T-0787), counted as
    /// [`count_active_downloads`](Self::count_active_downloads) counts: the
    /// slots of that queue in use.
    async fn count_active_in(&self, queue: MediaQueue) -> Result<i64>;
    /// Flip a download between `downloading` and `stalled` (SKADI-T-0213). Guarded
    /// (only the matching source status flips), so it never disturbs a row that has
    /// since completed/paused/errored.
    async fn set_download_stalled(&self, id: &str, stalled: bool) -> Result<()>;
    /// Extend a tracked (`downloading`/`stalled`) row's claim lease to `now +
    /// lease_secs` (SKADI-T-0214). The worker calls this on claim and every tick;
    /// `lease_secs` is normally `worker.lease_secs` (negative is allowed only to
    /// force an already-expired lease in tests).
    async fn heartbeat(&self, id: &str, lease_secs: i64) -> Result<()>;
    /// Return every tracked row whose lease has **lapsed** to `queued` so it gets
    /// re-claimed (SKADI-T-0214) — precise crash recovery that, unlike
    /// [`reclaim_orphaned_downloads`](Self::reclaim_orphaned_downloads), never
    /// touches a still-heartbeating row. Returns how many were reclaimed.
    async fn reclaim_expired_downloads(&self) -> Result<usize>;
    /// Update live progress (also records info_hash/total) while downloading.
    async fn update_progress(&self, id: &str, progress: &DownloadProgress) -> Result<()>;
    /// Mark a job `completed` with its absolute output file paths (also stamps
    /// `completed_at`, the seed-start time).
    async fn mark_complete(&self, id: &str, files: &[String]) -> Result<()>;
    /// Mark a seeding (`completed`) job `seeded` — a seed-ratio/seed-time limit was
    /// reached, so the worker stopped seeding it (SKADI-T-0210). Terminal.
    async fn mark_seeded(&self, id: &str) -> Result<()>;
    /// The live download row an item was grabbed for (SKADI-T-0795): the
    /// newest row with this `target_kind` and `target_ref` that is still in
    /// flight ([`DownloadJobStatus::is_live`]). A new search re-attaches to it
    /// instead of grabbing again. `None` when the item has none.
    async fn live_download_for(&self, kind: &str, target_ref: &str) -> Result<Option<DownloadJob>>;
    /// The finished downloads an item was grabbed for that no import has
    /// recorded (SKADI-T-0804): `completed` or `seeded`, with this
    /// `target_kind` and `target_ref`, and no `import_state`. Newest first.
    /// The run that watched one ended before it finished (the monitor's
    /// budget, a restart), so a new run re-attaches to it and imports it.
    async fn unimported_downloads_for(
        &self,
        kind: &str,
        target_ref: &str,
    ) -> Result<Vec<DownloadJob>>;
    /// Record what a transfer was grabbed for (SKADI-T-0689): the domain `kind`
    /// string and the acquirable ref. A missing row is not an error (no-op).
    async fn set_download_target(&self, id: &str, kind: &str, target_ref: &str) -> Result<()>;
    /// Record how the import of a transfer went (SKADI-T-0689): `Imported` clears
    /// any earlier error; `Failed` keeps `error` as the reason. Leaves `status`
    /// and `updated_at` alone. A missing row is not an error (no-op).
    async fn set_download_import(
        &self,
        id: &str,
        state: ImportState,
        error: Option<&str>,
    ) -> Result<()>;
    /// Mark a job `error` with a reason.
    async fn mark_error(&self, id: &str, reason: &str) -> Result<()>;
    /// Request removal (`remove_requested`); the worker actions it then calls
    /// [`mark_removed`](Self::mark_removed). `delete_data` removes the files too.
    async fn request_remove(&self, id: &str, delete_data: bool) -> Result<()>;
    /// Pause an active (`queued`/`downloading`) job → `paused` (SKADI-T-0168). The
    /// worker pauses librqbit and stops claiming it until resumed.
    async fn request_pause(&self, id: &str) -> Result<()>;
    /// Resume a `paused`, `buffer_too_small` or `set_aside` job → `queued` so
    /// the worker re-claims and re-tracks it. Clears `error`: a held job's
    /// reason is gone once a person retries it (SKADI-T-0784). A set-aside job
    /// comes back now, at the place it had, and keeps its count (SKADI-T-0789).
    async fn resume(&self, id: &str) -> Result<()>;
    /// Hold a claimed job as `buffer_too_small` with `reason` (SKADI-T-0784): the
    /// worker found it can never fit in its download buffer. Clears the claim.
    /// Only a `downloading` or `stalled` row moves; a missing row is a no-op.
    async fn mark_buffer_too_small(&self, id: &str, reason: &str) -> Result<()>;
    /// Set a claimed job aside after a stretch with no progress (SKADI-T-0789).
    /// Only a `downloading` or `stalled` row moves. The count goes up by one,
    /// or starts again at 1 when `made_progress` (the try fetched data). At
    /// `policy.max_tries` the row is `error` for good, with the reason and the
    /// count; else it is `set_aside` until now + [`SetAsidePolicy::wait_after`],
    /// with `reason` in `error`. Either way the claim and the lease are
    /// cleared; the fetched data is the worker's to keep.
    async fn set_aside(
        &self,
        id: &str,
        reason: &str,
        made_progress: bool,
        policy: &SetAsidePolicy,
    ) -> Result<SetAsideOutcome>;
    /// Put every `set_aside` row whose `retry_after` has passed back in the
    /// queue, at the end of its type's queue (SKADI-T-0789): `queued_at` now,
    /// and a `priority` no higher than any queued row of that type. Keeps the
    /// count. Returns the rows put back.
    async fn return_due_set_asides(&self) -> Result<Vec<DownloadJob>>;
    /// Reset every `downloading` row back to `queued` — called once at worker
    /// startup so jobs orphaned by a previous worker instance get re-claimed and
    /// re-tracked (SKADI-T-0168). Returns how many were reset.
    async fn reclaim_orphaned_downloads(&self) -> Result<usize>;
    /// Un-claim the active rows beyond `keep`, oldest-claimed first, returning the
    /// jobs released (SKADI-T-0489). Used to bring a session restore back under
    /// `worker.max_active`: librqbit restarts every persisted torrent regardless of
    /// the cap, so the worker can come up running far more transfers than it is
    /// configured for.
    ///
    /// Keeps the active rows that come first in the order `claim_next` uses
    /// (highest `priority`, then oldest; SKADI-T-0692), so the queue's
    /// discipline is unchanged and the jobs released are the ones that would
    /// have been claimed last anyway.
    async fn release_active_beyond(&self, keep: usize) -> Result<Vec<DownloadJob>>;
    /// [`release_active_beyond`](Self::release_active_beyond) within one media
    /// queue (SKADI-T-0787): un-claims that queue's active rows beyond `keep`,
    /// so each type is brought back under its own slots.
    async fn release_active_beyond_in(
        &self,
        queue: MediaQueue,
        keep: usize,
    ) -> Result<Vec<DownloadJob>>;
    /// Set a job's claim `priority` outright (SKADI-T-0692), whatever its
    /// status: a paused row keeps it for when it is resumed. Returns the updated
    /// row, `None` when there is no such row. Leaves `updated_at` alone.
    async fn set_download_priority(&self, id: &str, priority: i32) -> Result<Option<DownloadJob>>;
    /// Move a `queued` job within the claim order (SKADI-T-0692): one place up
    /// or down, or to the top, among the queued rows of its own media queue
    /// (SKADI-T-0787): the other queues are claimed on their own, so a place
    /// next to a row of another type would change nothing. Returns the updated row, or `None` when there is
    /// no such row or it is not `queued` (only queued rows are waiting for a
    /// claim). Moving the first row up / to the top, or the last row down, is a
    /// no-op that still returns the row.
    ///
    /// `Top` gives the row one more than the highest queued priority of its
    /// queue (unless it is already strictly ahead). `Up` / `Down` renumber the queued rows of its queue
    /// (`n-1 … 0` in their new order), because two rows with the same priority
    /// are ordered by age and no single value could put a row between them.
    /// Other statuses keep their priority. One transaction.
    async fn move_queued_download(&self, id: &str, mv: QueueMove) -> Result<Option<DownloadJob>>;
    /// Jobs awaiting worker teardown (`status = remove_requested`).
    async fn list_remove_requested(&self) -> Result<Vec<DownloadJob>>;
    /// All jobs, newest first (for a queue/activity view and tests).
    async fn list_downloads(&self) -> Result<Vec<DownloadJob>>;

    /// Downloads in any of `statuses`, filtered **in the query**
    /// (SKADI-T-0494).
    ///
    /// The downloads page wants the handful of live transfers, but the table is
    /// dominated by finished and removed rows that accumulate forever. Loading
    /// all of them to discard most in the handler is the scan this avoids.
    ///
    /// Deliberately a status filter and not a `LIMIT`: the handler collapses
    /// duplicate rows by `info_hash` across the *whole* set, so a row's duplicate
    /// may sit anywhere in the ordering. A `LIMIT` pushed down would hand the
    /// handler a page it cannot correctly deduplicate.
    async fn list_downloads_with_status(
        &self,
        statuses: &[DownloadJobStatus],
    ) -> Result<Vec<DownloadJob>>;
    /// The most recent failures: `error` rows last updated at or after `since`,
    /// newest `updated_at` first (ties by id), at most `limit` (SKADI-T-0687).
    ///
    /// The downloads page shows a failed transfer next to the live ones, but
    /// `error` rows accumulate forever, so this is bounded in time *and* count.
    /// Older failures stay in History / Activity.
    async fn list_recent_errored_downloads(
        &self,
        since: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<DownloadJob>>;
    /// Mark a job fully `removed` (the worker has torn it down).
    async fn mark_removed(&self, id: &str) -> Result<()>;
    /// Delete the `removed` rows last updated before `cutoff` (SKADI-T-0807),
    /// and return how many went. Only `removed` rows: the worker reads a
    /// deleted row as removed, and no other path needs that history.
    async fn purge_removed_downloads_before(&self, cutoff: DateTime<Utc>) -> Result<usize>;
}

/// Parse a stored `files` JSON array back into abs paths (tolerant: a malformed
/// value yields an empty list rather than failing a read).
fn files_from_value(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Serialize the abs-path file list for storage as a JSON array.
fn files_to_json(files: &[String]) -> serde_json::Value {
    serde_json::Value::Array(
        files
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect(),
    )
}

/// The stored row. `files` is the portable `Json` type; timestamps are portable
/// `Timestamp`.
#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = downloads)]
struct Row {
    id: String,
    acquirable_ref: String,
    source: String,
    category: Option<String>,
    status: String,
    info_hash: Option<String>,
    progress_bytes: i64,
    total_bytes: i64,
    down_speed_bps: Option<i64>,
    up_speed_bps: Option<i64>,
    uploaded_bytes: Option<i64>,
    peers: Option<i32>,
    peers_seen: Option<i32>,
    eta_seconds: Option<i64>,
    files: Json<serde_json::Value>,
    error: Option<String>,
    worker_id: Option<String>,
    delete_data: bool,
    incomplete_dir: Option<String>,
    complete_dir: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
    completed_at: Option<Timestamp>,
    lease_expires_at: Option<Timestamp>,
    stalled_at: Option<Timestamp>,
    client_state: Option<String>,
    target_kind: Option<String>,
    target_ref: Option<String>,
    import_state: Option<String>,
    import_error: Option<String>,
    priority: i32,
    set_aside_count: i32,
    retry_after: Option<Timestamp>,
    queued_at: Option<Timestamp>,
}

impl TryFrom<Row> for DownloadJob {
    type Error = AppError;
    fn try_from(r: Row) -> Result<Self> {
        Ok(DownloadJob {
            id: r.id,
            acquirable_ref: r.acquirable_ref,
            source: r.source,
            category: r.category,
            status: DownloadJobStatus::parse(&r.status)?,
            info_hash: r.info_hash,
            progress_bytes: r.progress_bytes,
            total_bytes: r.total_bytes,
            down_speed_bps: r.down_speed_bps,
            up_speed_bps: r.up_speed_bps,
            uploaded_bytes: r.uploaded_bytes,
            peers: r.peers,
            peers_seen: r.peers_seen,
            eta_seconds: r.eta_seconds,
            files: files_from_value(&r.files.0),
            error: r.error,
            worker_id: r.worker_id,
            delete_data: r.delete_data,
            incomplete_dir: r.incomplete_dir,
            complete_dir: r.complete_dir,
            created_at: r.created_at.0,
            updated_at: r.updated_at.0,
            completed_at: r.completed_at.map(|t| t.0),
            lease_expires_at: r.lease_expires_at.map(|t| t.0),
            stalled_at: r.stalled_at.map(|t| t.0),
            client_state: r.client_state,
            target_kind: r.target_kind,
            target_ref: r.target_ref,
            import_state: r.import_state.as_deref().and_then(ImportState::parse),
            import_error: r.import_error,
            priority: r.priority,
            set_aside_count: r.set_aside_count,
            retry_after: r.retry_after.map(|t| t.0),
            queued_at: r.queued_at.map(|t| t.0),
        })
    }
}

/// The order the worker claims queued rows in (SKADI-T-0692): highest priority
/// first, then the longest in the queue (`queued_at`, SKADI-T-0789), then the
/// oldest, then id so equal timestamps are still deterministic.
#[allow(clippy::type_complexity)]
fn claim_order() -> (
    diesel::dsl::Desc<downloads::priority>,
    diesel::dsl::Asc<downloads::queued_at>,
    diesel::dsl::Asc<downloads::created_at>,
    diesel::dsl::Asc<downloads::id>,
) {
    (
        downloads::priority.desc(),
        downloads::queued_at.asc(),
        downloads::created_at.asc(),
        downloads::id.asc(),
    )
}

/// Synchronous single-row load, shared by the methods that re-read after a write.
fn load_one(conn: &mut DualConnection, id: &str) -> Result<Option<DownloadJob>> {
    let row: Option<Row> = downloads::table
        .find(id)
        .select(Row::as_select())
        .first(conn)
        .optional()
        .map_err(db_err)?;
    row.map(DownloadJob::try_from).transpose()
}

/// The filter of the active transfers: `downloading` or `stalled`. A stalled
/// transfer is still loaded in the client and holds its slot (SKADI-T-0513).
#[allow(clippy::type_complexity)]
fn active_status() -> diesel::dsl::Or<
    diesel::dsl::Eq<downloads::status, &'static str>,
    diesel::dsl::Eq<downloads::status, &'static str>,
> {
    downloads::status
        .eq(DownloadJobStatus::Downloading.as_str())
        .or(downloads::status.eq(DownloadJobStatus::Stalled.as_str()))
}

/// The ids and priorities of the `queued` rows of one media queue, in claim
/// order (SKADI-T-0787).
fn queued_in(conn: &mut DualConnection, queue: MediaQueue) -> Result<Vec<(String, i32)>> {
    let rows: Vec<(String, i32, Option<String>, Option<String>)> = downloads::table
        .filter(downloads::status.eq(DownloadJobStatus::Queued.as_str()))
        .order(claim_order())
        .select((
            downloads::id,
            downloads::priority,
            downloads::target_kind,
            downloads::category,
        ))
        .load(conn)
        .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, k, c)| MediaQueue::of(k.as_deref(), c.as_deref()) == queue)
        .map(|(id, p, ..)| (id, p))
        .collect())
}

/// Flip the `queued` row `id` to `downloading` for `worker_id`, guarded by its
/// status so a raced claim cannot take it twice. `None` when it was no longer
/// queued.
fn claim_row(conn: &mut DualConnection, id: &str, worker_id: &str) -> Result<Option<DownloadJob>> {
    let n = diesel::update(
        downloads::table
            .find(id)
            .filter(downloads::status.eq(DownloadJobStatus::Queued.as_str())),
    )
    .set((
        downloads::status.eq(DownloadJobStatus::Downloading.as_str()),
        downloads::worker_id.eq(worker_id),
        // The worker is about to add the torrent: until its first
        // progress write the client has nothing live. A re-claimed row
        // would otherwise keep the `live` of its last run through an
        // add that can take an hour on a busy store, and the hunter's
        // stall clock would run on it (SKADI-T-0767).
        downloads::client_state.eq(Some("initializing")),
        downloads::updated_at.eq(Timestamp(Utc::now())),
    ))
    .execute(conn)
    .map_err(db_err)?;
    if n == 0 {
        return Ok(None);
    }
    load_one(conn, id)
}

/// Return an active row to `queued`, with no claim and no lease. Guarded by
/// its status (SKADI-T-0804): a row that finished, or was paused or removed,
/// after the caller read it as active keeps its status. Without the guard, a
/// row the worker marked `completed` between the read and this write went
/// back to `queued` with its `completed_at` set, and was never imported.
/// Returns whether the row moved.
fn requeue_row(conn: &mut DualConnection, id: &str) -> Result<bool> {
    let n = diesel::update(downloads::table.find(id).filter(active_status()))
        .set((
            downloads::status.eq(DownloadJobStatus::Queued.as_str()),
            downloads::worker_id.eq(None::<String>),
            downloads::lease_expires_at.eq(None::<Timestamp>),
            downloads::updated_at.eq(Timestamp(Utc::now())),
        ))
        .execute(conn)
        .map_err(db_err)?;
    Ok(n > 0)
}

#[async_trait]
impl DownloadJobRepo for Store {
    async fn enqueue(&self, req: &NewDownloadJob) -> Result<DownloadJob> {
        let now = Utc::now();
        let row = Row {
            id: uuid::Uuid::new_v4().to_string(),
            acquirable_ref: req.acquirable_ref.clone(),
            source: req.source.clone(),
            category: req.category.clone(),
            status: DownloadJobStatus::Queued.as_str().to_string(),
            info_hash: None,
            progress_bytes: 0,
            total_bytes: 0,
            down_speed_bps: None,
            up_speed_bps: None,
            uploaded_bytes: None,
            peers: None,
            peers_seen: None,
            eta_seconds: None,
            files: Json(serde_json::Value::Array(Vec::new())),
            error: None,
            worker_id: None,
            delete_data: false,
            incomplete_dir: req.incomplete_dir.clone(),
            complete_dir: req.complete_dir.clone(),
            created_at: Timestamp(now),
            updated_at: Timestamp(now),
            completed_at: None,
            lease_expires_at: None,
            stalled_at: None,
            client_state: None,
            target_kind: None,
            target_ref: None,
            import_state: None,
            import_error: None,
            priority: 0,
            set_aside_count: 0,
            retry_after: None,
            queued_at: Some(Timestamp(now)),
        };
        let id = row.id.clone();
        let acquirable_ref = req.acquirable_ref.clone();
        self.with_conn(move |conn| {
            // Dedup (SKADI-T-0167): if a non-terminal job already exists for this
            // acquirable, return it instead of enqueuing a second concurrent
            // download. A sweep that re-acquires a still-in-flight item (its status
            // hasn't caught up yet) thus becomes an idempotent no-op rather than a
            // duplicate of the same torrent. The single-worker queue makes the
            // check-then-insert race-free enough; a UNIQUE-ish guard can come later.
            let active: Option<String> = downloads::table
                .filter(downloads::acquirable_ref.eq(&acquirable_ref))
                .filter(downloads::status.eq_any([
                    DownloadJobStatus::Queued.as_str(),
                    DownloadJobStatus::Downloading.as_str(),
                    DownloadJobStatus::Paused.as_str(),
                    DownloadJobStatus::BufferTooSmall.as_str(),
                    DownloadJobStatus::SetAside.as_str(),
                ]))
                .order(downloads::created_at.asc())
                .select(downloads::id)
                .first(conn)
                .optional()
                .map_err(db_err)?;
            if let Some(existing) = active {
                return load_one(conn, &existing)?
                    .ok_or_else(|| AppError::Internal("dedup: active download vanished".into()));
            }
            diesel::insert_into(downloads::table)
                .values(&row)
                .execute(conn)
                .map_err(db_err)?;
            load_one(conn, &id)?
                .ok_or_else(|| AppError::Internal("download row vanished after insert".into()))
        })
        .await
    }

    async fn get_download(&self, id: &str) -> Result<Option<DownloadJob>> {
        let id = id.to_string();
        self.with_conn(move |conn| load_one(conn, &id)).await
    }

    async fn claim_next(&self, worker_id: &str) -> Result<Option<DownloadJob>> {
        let worker_id = worker_id.to_string();
        self.with_conn(move |conn| {
            // Next queued id in claim order (highest priority, then oldest,
            // SKADI-T-0692), then a status-guarded flip — portable + safe enough
            // for the single-worker v1 (the guard prevents a double-grab if
            // raced). All on one connection.
            let next: Option<String> = downloads::table
                .filter(downloads::status.eq(DownloadJobStatus::Queued.as_str()))
                .order(claim_order())
                .select(downloads::id)
                .first(conn)
                .optional()
                .map_err(db_err)?;
            let Some(id) = next else { return Ok(None) };
            claim_row(conn, &id, &worker_id)
        })
        .await
    }

    async fn claim_next_in(
        &self,
        worker_id: &str,
        queue: MediaQueue,
    ) -> Result<Option<DownloadJob>> {
        let worker_id = worker_id.to_string();
        self.with_conn(move |conn| {
            // The queue of a row is worked out in Rust ([`MediaQueue::of`]),
            // the same rule everywhere, so only the three small columns it
            // needs are read for the queued rows.
            let next = queued_in(conn, queue)?.into_iter().next();
            let Some((id, _)) = next else { return Ok(None) };
            claim_row(conn, &id, &worker_id)
        })
        .await
    }

    async fn count_active_downloads(&self) -> Result<i64> {
        self.with_conn(|conn| {
            downloads::table
                // `Stalled` counts too (SKADI-T-0513). A stalled transfer is still
                // loaded in the client — the status only means "no progress and no
                // peers right now", and it flips back to `Downloading` on its own
                // when transfer resumes. Counting only `Downloading` meant every
                // stalled torrent freed a slot it was still occupying, so the
                // worker ran `max_active + <stalled>` transfers: on a box sized for
                // its configured limit, the stalled ones are exactly the torrents
                // most likely to be sitting there for hours.
                //
                // `Paused` deliberately does not count: the operator asked for it
                // to stop, and it is not claimed again until `resume()`.
                .filter(
                    downloads::status
                        .eq(DownloadJobStatus::Downloading.as_str())
                        .or(downloads::status.eq(DownloadJobStatus::Stalled.as_str())),
                )
                .count()
                .get_result(conn)
                .map_err(db_err)
        })
        .await
    }

    async fn count_active_in(&self, queue: MediaQueue) -> Result<i64> {
        self.with_conn(move |conn| {
            let kinds: Vec<(Option<String>, Option<String>)> = downloads::table
                .filter(active_status())
                .select((downloads::target_kind, downloads::category))
                .load(conn)
                .map_err(db_err)?;
            let n = kinds
                .iter()
                .filter(|(k, c)| MediaQueue::of(k.as_deref(), c.as_deref()) == queue)
                .count();
            Ok(i64::try_from(n).unwrap_or(i64::MAX))
        })
        .await
    }

    async fn set_download_stalled(&self, id: &str, stalled: bool) -> Result<()> {
        let id = id.to_string();
        let (from, to) = if stalled {
            (DownloadJobStatus::Downloading, DownloadJobStatus::Stalled)
        } else {
            (DownloadJobStatus::Stalled, DownloadJobStatus::Downloading)
        };
        self.with_conn(move |conn| {
            let now = Timestamp(Utc::now());
            // `stalled_at` marks the flip (SKADI-T-0708). The status filter
            // above makes a repeat call a no-op, so the time of the first flip
            // stays while the row is stalled.
            let stalled_at = stalled.then_some(now);
            diesel::update(
                downloads::table
                    .find(&id)
                    .filter(downloads::status.eq(from.as_str())),
            )
            .set((
                downloads::status.eq(to.as_str()),
                downloads::stalled_at.eq(stalled_at),
                downloads::updated_at.eq(now),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn heartbeat(&self, id: &str, lease_secs: i64) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let until = Timestamp(Utc::now() + chrono::Duration::seconds(lease_secs));
            diesel::update(
                downloads::table.find(&id).filter(
                    downloads::status
                        .eq(DownloadJobStatus::Downloading.as_str())
                        .or(downloads::status.eq(DownloadJobStatus::Stalled.as_str())),
                ),
            )
            .set(downloads::lease_expires_at.eq(until))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn reclaim_expired_downloads(&self) -> Result<usize> {
        self.with_conn(|conn| {
            // Only rows with a *set* lease that's now in the past — a freshly-claimed
            // row whose first heartbeat hasn't landed (lease still NULL) is left alone.
            let now = Timestamp(Utc::now());
            diesel::update(
                downloads::table
                    .filter(
                        downloads::status
                            .eq(DownloadJobStatus::Downloading.as_str())
                            .or(downloads::status.eq(DownloadJobStatus::Stalled.as_str())),
                    )
                    .filter(downloads::lease_expires_at.is_not_null())
                    .filter(downloads::lease_expires_at.lt(now)),
            )
            .set((
                downloads::status.eq(DownloadJobStatus::Queued.as_str()),
                downloads::worker_id.eq(None::<String>),
                downloads::lease_expires_at.eq(None::<Timestamp>),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)
        })
        .await
    }

    async fn update_progress(&self, id: &str, progress: &DownloadProgress) -> Result<()> {
        let id = id.to_string();
        let progress = progress.clone();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::progress_bytes.eq(progress.progress_bytes),
                    downloads::total_bytes.eq(progress.total_bytes),
                    downloads::info_hash.eq(progress.info_hash),
                    downloads::down_speed_bps.eq(progress.down_speed_bps),
                    downloads::up_speed_bps.eq(progress.up_speed_bps),
                    downloads::uploaded_bytes.eq(progress.uploaded_bytes),
                    downloads::peers.eq(progress.peers),
                    downloads::peers_seen.eq(progress.peers_seen),
                    downloads::client_state.eq(progress.client_state),
                    downloads::eta_seconds.eq(progress.eta_seconds),
                    downloads::updated_at.eq(Timestamp(Utc::now())),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn mark_complete(&self, id: &str, files: &[String]) -> Result<()> {
        let id = id.to_string();
        let files = Json(files_to_json(files));
        self.with_conn(move |conn| {
            let now = Timestamp(Utc::now());
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::status.eq(DownloadJobStatus::Completed.as_str()),
                    downloads::files.eq(files),
                    downloads::updated_at.eq(now),
                    // Stamp the seed start so the worker can enforce seed-time limits
                    // (SKADI-T-0210).
                    downloads::completed_at.eq(now),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn mark_seeded(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            // Only a Completed (seeding) row becomes Seeded — guards against racing a
            // concurrent remove/pause.
            diesel::update(
                downloads::table
                    .find(&id)
                    .filter(downloads::status.eq(DownloadJobStatus::Completed.as_str())),
            )
            .set((
                downloads::status.eq(DownloadJobStatus::Seeded.as_str()),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn live_download_for(&self, kind: &str, target_ref: &str) -> Result<Option<DownloadJob>> {
        let kind = kind.to_string();
        let target_ref = target_ref.to_string();
        let live: Vec<&'static str> = DownloadJobStatus::ALL
            .into_iter()
            .filter(|s| s.is_live())
            .map(DownloadJobStatus::as_str)
            .collect();
        self.with_conn(move |conn| {
            let row: Option<Row> = downloads::table
                .filter(downloads::target_kind.eq(&kind))
                .filter(downloads::target_ref.eq(&target_ref))
                .filter(downloads::status.eq_any(live))
                .order((downloads::created_at.desc(), downloads::id.asc()))
                .select(Row::as_select())
                .first(conn)
                .optional()
                .map_err(db_err)?;
            row.map(DownloadJob::try_from).transpose()
        })
        .await
    }

    async fn unimported_downloads_for(
        &self,
        kind: &str,
        target_ref: &str,
    ) -> Result<Vec<DownloadJob>> {
        let kind = kind.to_string();
        let target_ref = target_ref.to_string();
        self.with_conn(move |conn| {
            let rows: Vec<Row> = downloads::table
                .filter(downloads::target_kind.eq(&kind))
                .filter(downloads::target_ref.eq(&target_ref))
                .filter(downloads::status.eq_any([
                    DownloadJobStatus::Completed.as_str(),
                    DownloadJobStatus::Seeded.as_str(),
                ]))
                .filter(downloads::import_state.is_null())
                .order((downloads::created_at.desc(), downloads::id.asc()))
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            rows.into_iter().map(DownloadJob::try_from).collect()
        })
        .await
    }

    async fn set_download_target(&self, id: &str, kind: &str, target_ref: &str) -> Result<()> {
        let (id, kind, target_ref) = (id.to_string(), kind.to_string(), target_ref.to_string());
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::target_kind.eq(Some(kind)),
                    downloads::target_ref.eq(Some(target_ref)),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn set_download_import(
        &self,
        id: &str,
        state: ImportState,
        error: Option<&str>,
    ) -> Result<()> {
        let id = id.to_string();
        let error = match state {
            ImportState::Imported => None,
            ImportState::Failed => error.map(str::to_owned),
        };
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::import_state.eq(Some(state.as_str())),
                    downloads::import_error.eq(error),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn mark_error(&self, id: &str, reason: &str) -> Result<()> {
        let id = id.to_string();
        let reason = reason.to_string();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::status.eq(DownloadJobStatus::Error.as_str()),
                    downloads::error.eq(reason),
                    downloads::updated_at.eq(Timestamp(Utc::now())),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn request_remove(&self, id: &str, delete_data: bool) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            // The list view collapses duplicate rows sharing an info_hash (legacy
            // re-acquires before enqueue-dedup), so the single id the UI sends can
            // have managed siblings. Sweep them all to RemoveRequested — otherwise
            // a surviving sibling re-collapses into the same visible row and Remove
            // looks like a no-op (SKADI-T-0171).
            let hash: Option<String> = downloads::table
                .find(&id)
                .select(downloads::info_hash)
                .first::<Option<String>>(conn)
                .optional()
                .map_err(db_err)?
                .flatten();
            let managed = [
                DownloadJobStatus::Queued.as_str(),
                DownloadJobStatus::Downloading.as_str(),
                DownloadJobStatus::Paused.as_str(),
                DownloadJobStatus::BufferTooSmall.as_str(),
                DownloadJobStatus::Completed.as_str(),
            ];
            match hash {
                Some(h) => diesel::update(
                    downloads::table
                        .filter(downloads::info_hash.eq(h))
                        .filter(downloads::status.eq_any(managed)),
                )
                .set((
                    downloads::status.eq(DownloadJobStatus::RemoveRequested.as_str()),
                    downloads::delete_data.eq(delete_data),
                    downloads::updated_at.eq(Timestamp(Utc::now())),
                ))
                .execute(conn)
                .map_err(db_err)?,
                None => diesel::update(downloads::table.find(&id))
                    .set((
                        downloads::status.eq(DownloadJobStatus::RemoveRequested.as_str()),
                        downloads::delete_data.eq(delete_data),
                        downloads::updated_at.eq(Timestamp(Utc::now())),
                    ))
                    .execute(conn)
                    .map_err(db_err)?,
            };
            Ok(())
        })
        .await
    }

    async fn request_pause(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            // Only an active job can be paused (guarded so we never resurrect a
            // terminal/removed row). A stalled row is active: it is the one an
            // operator most wants to hold (SKADI-T-0735). Pausing ends the
            // stall, so its time goes too.
            diesel::update(downloads::table.find(&id).filter(downloads::status.eq_any([
                DownloadJobStatus::Queued.as_str(),
                DownloadJobStatus::Downloading.as_str(),
                DownloadJobStatus::Stalled.as_str(),
            ])))
            .set((
                downloads::status.eq(DownloadJobStatus::Paused.as_str()),
                downloads::stalled_at.eq(None::<Timestamp>),
                downloads::down_speed_bps.eq(None::<i64>),
                downloads::up_speed_bps.eq(None::<i64>),
                downloads::eta_seconds.eq(None::<i64>),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn resume(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id).filter(downloads::status.eq_any([
                DownloadJobStatus::Paused.as_str(),
                DownloadJobStatus::BufferTooSmall.as_str(),
                DownloadJobStatus::SetAside.as_str(),
            ])))
            .set((
                downloads::status.eq(DownloadJobStatus::Queued.as_str()),
                downloads::worker_id.eq(None::<String>),
                downloads::error.eq(None::<String>),
                downloads::retry_after.eq(None::<Timestamp>),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn mark_buffer_too_small(&self, id: &str, reason: &str) -> Result<()> {
        let id = id.to_string();
        let reason = reason.to_string();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id).filter(downloads::status.eq_any([
                DownloadJobStatus::Downloading.as_str(),
                DownloadJobStatus::Stalled.as_str(),
            ])))
            .set((
                downloads::status.eq(DownloadJobStatus::BufferTooSmall.as_str()),
                downloads::error.eq(Some(reason)),
                downloads::worker_id.eq(None::<String>),
                downloads::lease_expires_at.eq(None::<Timestamp>),
                downloads::stalled_at.eq(None::<Timestamp>),
                downloads::client_state.eq(None::<String>),
                downloads::down_speed_bps.eq(None::<i64>),
                downloads::up_speed_bps.eq(None::<i64>),
                downloads::eta_seconds.eq(None::<i64>),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn set_aside(
        &self,
        id: &str,
        reason: &str,
        made_progress: bool,
        policy: &SetAsidePolicy,
    ) -> Result<SetAsideOutcome> {
        let id = id.to_string();
        let reason = reason.to_string();
        let policy = *policy;
        self.with_conn(move |conn| {
            let tracked = [
                DownloadJobStatus::Downloading.as_str(),
                DownloadJobStatus::Stalled.as_str(),
            ];
            let count: Option<i32> = downloads::table
                .find(&id)
                .filter(downloads::status.eq_any(tracked))
                .select(downloads::set_aside_count)
                .first(conn)
                .optional()
                .map_err(db_err)?;
            let Some(count) = count else {
                return Ok(SetAsideOutcome::NotTracked);
            };
            let count = if made_progress {
                1
            } else {
                count.saturating_add(1)
            };
            let now = Utc::now();
            let stop = count >= policy.max_tries.max(1);
            let (status, error, retry_after) = if stop {
                (
                    DownloadJobStatus::Error,
                    format!("{NO_PROGRESS_STOP}{count} tries with no progress. Last try: {reason}"),
                    None,
                )
            } else {
                (
                    DownloadJobStatus::SetAside,
                    reason.clone(),
                    Some(now + policy.wait_after(count)),
                )
            };
            let n = diesel::update(
                downloads::table
                    .find(&id)
                    .filter(downloads::status.eq_any(tracked)),
            )
            .set((
                downloads::status.eq(status.as_str()),
                downloads::error.eq(Some(error)),
                downloads::set_aside_count.eq(count),
                downloads::retry_after.eq(retry_after.map(Timestamp)),
                downloads::worker_id.eq(None::<String>),
                downloads::lease_expires_at.eq(None::<Timestamp>),
                downloads::stalled_at.eq(None::<Timestamp>),
                downloads::client_state.eq(None::<String>),
                downloads::down_speed_bps.eq(None::<i64>),
                downloads::up_speed_bps.eq(None::<i64>),
                downloads::eta_seconds.eq(None::<i64>),
                downloads::updated_at.eq(Timestamp(now)),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(match (n, retry_after) {
                (0, _) => SetAsideOutcome::NotTracked,
                (_, Some(at)) => SetAsideOutcome::SetAside {
                    count,
                    retry_after: at,
                },
                (_, None) => SetAsideOutcome::Stopped { count },
            })
        })
        .await
    }

    async fn return_due_set_asides(&self) -> Result<Vec<DownloadJob>> {
        self.with_conn(move |conn| {
            let now = Utc::now();
            let due: Vec<Row> = downloads::table
                .filter(downloads::status.eq(DownloadJobStatus::SetAside.as_str()))
                .filter(downloads::retry_after.le(Timestamp(now)))
                .order((downloads::retry_after.asc(), downloads::id.asc()))
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            let mut back = Vec::with_capacity(due.len());
            for row in due {
                let job = DownloadJob::try_from(row)?;
                // The end of its type's queue: no higher priority than any
                // queued row of that type, and the latest `queued_at`.
                let lowest = queued_in(conn, job.queue())?
                    .into_iter()
                    .map(|(_, p)| p)
                    .min()
                    .unwrap_or(0)
                    .min(0);
                diesel::update(
                    downloads::table
                        .find(&job.id)
                        .filter(downloads::status.eq(DownloadJobStatus::SetAside.as_str())),
                )
                .set((
                    downloads::status.eq(DownloadJobStatus::Queued.as_str()),
                    downloads::priority.eq(lowest),
                    downloads::queued_at.eq(Timestamp(Utc::now())),
                    downloads::retry_after.eq(None::<Timestamp>),
                    downloads::error.eq(None::<String>),
                    downloads::updated_at.eq(Timestamp(Utc::now())),
                ))
                .execute(conn)
                .map_err(db_err)?;
                if let Some(j) = load_one(conn, &job.id)? {
                    back.push(j);
                }
            }
            Ok(back)
        })
        .await
    }

    async fn reclaim_orphaned_downloads(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let n = diesel::update(
                downloads::table
                    .filter(downloads::status.eq(DownloadJobStatus::Downloading.as_str())),
            )
            .set((
                downloads::status.eq(DownloadJobStatus::Queued.as_str()),
                downloads::worker_id.eq(None::<String>),
                downloads::updated_at.eq(Timestamp(Utc::now())),
            ))
            .execute(conn)
            .map_err(db_err)?;
            Ok(n)
        })
        .await
    }

    async fn release_active_beyond(&self, keep: usize) -> Result<Vec<DownloadJob>> {
        self.with_conn(move |conn| {
            let rows: Vec<Row> = downloads::table
                .filter(
                    downloads::status
                        .eq(DownloadJobStatus::Downloading.as_str())
                        .or(downloads::status.eq(DownloadJobStatus::Stalled.as_str())),
                )
                // Same ordering as `claim_next`, so "beyond the cap" means the same
                // thing here as it does there.
                .order(claim_order())
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            let jobs: Vec<DownloadJob> = rows
                .into_iter()
                .skip(keep)
                .map(DownloadJob::try_from)
                .collect::<Result<_>>()?;
            let mut released = Vec::with_capacity(jobs.len());
            for job in jobs {
                if requeue_row(conn, &job.id)? {
                    released.push(job);
                }
            }
            Ok(released)
        })
        .await
    }

    async fn release_active_beyond_in(
        &self,
        queue: MediaQueue,
        keep: usize,
    ) -> Result<Vec<DownloadJob>> {
        self.with_conn(move |conn| {
            let rows: Vec<Row> = downloads::table
                .filter(active_status())
                .order(claim_order())
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            let jobs: Vec<DownloadJob> = rows
                .into_iter()
                .map(DownloadJob::try_from)
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .filter(|j| j.queue() == queue)
                .skip(keep)
                .collect();
            let mut released = Vec::with_capacity(jobs.len());
            for job in jobs {
                if requeue_row(conn, &job.id)? {
                    released.push(job);
                }
            }
            Ok(released)
        })
        .await
    }

    async fn set_download_priority(&self, id: &str, priority: i32) -> Result<Option<DownloadJob>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set(downloads::priority.eq(priority))
                .execute(conn)
                .map_err(db_err)?;
            load_one(conn, &id)
        })
        .await
    }

    async fn move_queued_download(&self, id: &str, mv: QueueMove) -> Result<Option<DownloadJob>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let moved = conn
                .transaction(|conn| {
                    // Only the queued rows of the row's own media queue
                    // (SKADI-T-0787).
                    let all: Vec<(String, i32, Option<String>, Option<String>)> = downloads::table
                        .filter(downloads::status.eq(DownloadJobStatus::Queued.as_str()))
                        .order(claim_order())
                        .select((
                            downloads::id,
                            downloads::priority,
                            downloads::target_kind,
                            downloads::category,
                        ))
                        .load(conn)?;
                    let Some(own) = all
                        .iter()
                        .find(|(qid, ..)| *qid == id)
                        .map(|(_, _, k, c)| MediaQueue::of(k.as_deref(), c.as_deref()))
                    else {
                        return diesel::result::QueryResult::Ok(false);
                    };
                    let queue: Vec<(String, i32)> = all
                        .into_iter()
                        .filter(|(_, _, k, c)| MediaQueue::of(k.as_deref(), c.as_deref()) == own)
                        .map(|(qid, p, ..)| (qid, p))
                        .collect();
                    let Some(at) = queue.iter().position(|(qid, _)| *qid == id) else {
                        return diesel::result::QueryResult::Ok(false);
                    };
                    match mv {
                        QueueMove::Top => {
                            let best_other = queue
                                .iter()
                                .filter(|(qid, _)| *qid != id)
                                .map(|(_, p)| *p)
                                .max();
                            if let Some(best) = best_other
                                && queue[at].1 <= best
                            {
                                diesel::update(downloads::table.find(&id))
                                    .set(downloads::priority.eq(best.saturating_add(1)))
                                    .execute(conn)?;
                            }
                        }
                        QueueMove::Up | QueueMove::Down => {
                            let to = match mv {
                                QueueMove::Up => at.checked_sub(1),
                                _ => (at + 1 < queue.len()).then_some(at + 1),
                            };
                            if let Some(to) = to {
                                let mut order: Vec<&str> =
                                    queue.iter().map(|(qid, _)| qid.as_str()).collect();
                                order.swap(at, to);
                                let n = order.len();
                                for (i, (qid, (old_id, old_p))) in
                                    order.iter().zip(queue.iter()).enumerate()
                                {
                                    let p = i32::try_from(n - 1 - i).unwrap_or(i32::MAX);
                                    // Skip the rows whose priority already holds.
                                    if *qid == old_id.as_str() && *old_p == p {
                                        continue;
                                    }
                                    diesel::update(downloads::table.find(*qid))
                                        .set(downloads::priority.eq(p))
                                        .execute(conn)?;
                                }
                            }
                        }
                    }
                    Ok(true)
                })
                .map_err(db_err)?;
            if moved { load_one(conn, &id) } else { Ok(None) }
        })
        .await
    }

    async fn list_remove_requested(&self) -> Result<Vec<DownloadJob>> {
        self.with_conn(|conn| {
            let rows: Vec<Row> = downloads::table
                .filter(downloads::status.eq(DownloadJobStatus::RemoveRequested.as_str()))
                .order(downloads::created_at.asc())
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            count_rows_read(rows.len());
            rows.into_iter().map(DownloadJob::try_from).collect()
        })
        .await
    }

    async fn list_downloads(&self) -> Result<Vec<DownloadJob>> {
        self.with_conn(|conn| {
            // Tiebreak on the unique id (SKADI-T-0290): rows enqueued in the same
            // instant share `created_at`, and `ORDER BY created_at` alone returns
            // ties in an arbitrary, query-to-query-unstable order — which makes the
            // fast-polling downloads UI visibly reorder ("bounce") every refresh.
            let rows: Vec<Row> = downloads::table
                .order((downloads::created_at.desc(), downloads::id.asc()))
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            count_rows_read(rows.len());
            rows.into_iter().map(DownloadJob::try_from).collect()
        })
        .await
    }

    async fn list_downloads_with_status(
        &self,
        statuses: &[DownloadJobStatus],
    ) -> Result<Vec<DownloadJob>> {
        let wanted: Vec<String> = statuses.iter().map(|s| s.as_str().to_string()).collect();
        self.with_conn(move |conn| {
            // Same order and tiebreak as `list_downloads` (SKADI-T-0290): a
            // filtered list that ordered differently would make the fast-polling
            // downloads UI bounce.
            let rows: Vec<Row> = downloads::table
                .filter(downloads::status.eq_any(&wanted))
                .order((downloads::created_at.desc(), downloads::id.asc()))
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            count_rows_read(rows.len());
            rows.into_iter().map(DownloadJob::try_from).collect()
        })
        .await
    }

    async fn list_recent_errored_downloads(
        &self,
        since: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<DownloadJob>> {
        self.with_conn(move |conn| {
            let rows: Vec<Row> = downloads::table
                .filter(downloads::status.eq(DownloadJobStatus::Error.as_str()))
                .filter(downloads::updated_at.ge(Timestamp(since)))
                .order((downloads::updated_at.desc(), downloads::id.asc()))
                .limit(limit.max(0))
                .select(Row::as_select())
                .load(conn)
                .map_err(db_err)?;
            rows.into_iter().map(DownloadJob::try_from).collect()
        })
        .await
    }

    async fn mark_removed(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            diesel::update(downloads::table.find(&id))
                .set((
                    downloads::status.eq(DownloadJobStatus::Removed.as_str()),
                    downloads::updated_at.eq(Timestamp(Utc::now())),
                ))
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
    }

    async fn purge_removed_downloads_before(&self, cutoff: DateTime<Utc>) -> Result<usize> {
        self.with_conn(move |conn| {
            diesel::delete(
                downloads::table
                    .filter(downloads::status.eq(DownloadJobStatus::Removed.as_str()))
                    .filter(downloads::updated_at.lt(Timestamp(cutoff))),
            )
            .execute(conn)
            .map_err(db_err)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn temp_store() -> Store {
        // A UUID (not a timestamp) guarantees a distinct DB per test even when
        // parallel tests start within the same clock tick — otherwise two tests
        // share a DB and `claim_next`'s "oldest queued" grabs a foreign row.
        let path = skadi_core::unique_temp_path("downloads").with_extension("db");
        let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
        store.run_migrations().await.unwrap();
        store
    }

    fn req(refr: &str, source: &str) -> NewDownloadJob {
        NewDownloadJob {
            acquirable_ref: refr.into(),
            source: source.into(),
            category: Some("movies".into()),
            incomplete_dir: Some("/mnt/storage/skadi-torrent/incomplete".into()),
            complete_dir: Some("/mnt/storage/skadi-torrent/complete".into()),
        }
    }

    #[tokio::test]
    async fn enqueue_then_get_round_trips() {
        let store = temp_store().await;
        let job = store.enqueue(&req("ref-1", "magnet:?x")).await.unwrap();
        assert_eq!(job.status, DownloadJobStatus::Queued);
        assert_eq!(job.acquirable_ref, "ref-1");
        assert_eq!(job.category.as_deref(), Some("movies"));
        assert_eq!(job.progress_bytes, 0);
        assert!(job.files.is_empty());
        assert!(job.worker_id.is_none());
        assert_eq!(
            job.incomplete_dir.as_deref(),
            Some("/mnt/storage/skadi-torrent/incomplete")
        );
        assert_eq!(
            job.complete_dir.as_deref(),
            Some("/mnt/storage/skadi-torrent/complete")
        );

        let fetched = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(fetched, job);
        assert!(store.get_download("nope").await.unwrap().is_none());
    }

    /// The grab target and the import outcome round-trip on the row
    /// (SKADI-T-0689), and neither write moves `status` or `updated_at` (the
    /// errored-list window and the dedup read `updated_at`).
    #[tokio::test]
    async fn the_import_target_and_outcome_round_trip() {
        let store = temp_store().await;
        let job = store
            .enqueue(&req("Some.Release.1080p", "magnet:?t"))
            .await
            .unwrap();
        assert_eq!(job.target_kind, None);
        assert_eq!(job.import_state, None);

        store
            .set_download_target(&job.id, "movie", "edition-1")
            .await
            .unwrap();
        store
            .set_download_import(&job.id, ImportState::Failed, Some("no match"))
            .await
            .unwrap();
        let got = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(got.target_kind.as_deref(), Some("movie"));
        assert_eq!(got.target_ref.as_deref(), Some("edition-1"));
        assert_eq!(got.import_state, Some(ImportState::Failed));
        assert_eq!(got.import_error.as_deref(), Some("no match"));
        assert_eq!(got.status, job.status);
        assert_eq!(got.updated_at, job.updated_at);

        // A later success clears the reason.
        store
            .set_download_import(&job.id, ImportState::Imported, Some("ignored"))
            .await
            .unwrap();
        let got = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(got.import_state, Some(ImportState::Imported));
        assert_eq!(got.import_error, None);

        // A missing row is a no-op.
        store
            .set_download_target("nope", "movie", "x")
            .await
            .unwrap();
        store
            .set_download_import("nope", ImportState::Imported, None)
            .await
            .unwrap();
    }

    /// The downloads page's status filter runs in SQL now (SKADI-T-0494). It has
    /// to select exactly what the handler's `matches!` used to, or the page
    /// silently gains or loses transfers.
    #[tokio::test]
    async fn the_status_filter_selects_the_same_rows_the_handler_used_to() {
        let store = temp_store().await;
        let queued = store.enqueue(&req("q", "magnet:?a")).await.unwrap();
        let downloading = store.enqueue(&req("d", "magnet:?b")).await.unwrap();
        let done = store.enqueue(&req("c", "magnet:?c")).await.unwrap();
        let gone = store.enqueue(&req("r", "magnet:?d")).await.unwrap();

        // downloading, completed, removed; `queued` is left as enqueued.
        store.claim_next("w").await.unwrap().unwrap(); // queued -> downloading
        store.claim_next("w").await.unwrap().unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store.mark_complete(&done.id, &["/x".into()]).await.unwrap();
        store.mark_removed(&gone.id).await.unwrap();

        let wanted = [
            DownloadJobStatus::Queued,
            DownloadJobStatus::Downloading,
            DownloadJobStatus::Paused,
            DownloadJobStatus::Stalled,
            DownloadJobStatus::Completed,
        ];
        let page = store.list_downloads_with_status(&wanted).await.unwrap();

        // Exactly the rows the old in-handler filter kept.
        let expected: Vec<String> = store
            .list_downloads()
            .await
            .unwrap()
            .into_iter()
            .filter(|j| wanted.contains(&j.status))
            .map(|j| j.id)
            .collect();
        assert_eq!(
            page.iter().map(|j| j.id.clone()).collect::<Vec<_>>(),
            expected
        );

        // And the removed row is genuinely excluded — the point of the filter.
        assert!(!page.iter().any(|j| j.id == gone.id));
        assert!(page.iter().any(|j| j.id == queued.id));
        assert!(page.iter().any(|j| j.id == downloading.id));
        assert!(page.iter().any(|j| j.id == done.id));
    }

    /// Errored rows for the downloads page are bounded by age and by count, and
    /// come newest first (SKADI-T-0687).
    #[tokio::test]
    async fn recent_errored_downloads_are_bounded_by_age_and_count() {
        let store = temp_store().await;
        let now = Utc::now();
        // Five failures, one minute apart (index 0 newest), plus one old one.
        let mut ids = Vec::new();
        for i in 0..5 {
            let job = store
                .enqueue(&req(&format!("e{i}"), &format!("magnet:?e{i}")))
                .await
                .unwrap();
            store.mark_error(&job.id, "boom").await.unwrap();
            ids.push(job.id);
        }
        let old = store.enqueue(&req("old", "magnet:?old")).await.unwrap();
        store.mark_error(&old.id, "ancient").await.unwrap();
        let live = store.enqueue(&req("live", "magnet:?live")).await.unwrap();
        let backdate = |id: String, at: DateTime<Utc>| {
            store.with_conn(move |conn| {
                diesel::update(downloads::table.find(&id))
                    .set(downloads::updated_at.eq(Timestamp(at)))
                    .execute(conn)
                    .map_err(db_err)?;
                Ok(())
            })
        };
        for (i, id) in ids.iter().enumerate() {
            backdate(id.clone(), now - chrono::Duration::minutes(i as i64))
                .await
                .unwrap();
        }
        backdate(old.id.clone(), now - chrono::Duration::days(8))
            .await
            .unwrap();

        let since = now - chrono::Duration::days(7);
        let all = store
            .list_recent_errored_downloads(since, 50)
            .await
            .unwrap();
        assert_eq!(
            all.iter().map(|j| j.id.clone()).collect::<Vec<_>>(),
            ids,
            "newest first; the 8-day-old failure and the queued row are left out"
        );
        assert!(!all.iter().any(|j| j.id == old.id || j.id == live.id));

        let capped = store.list_recent_errored_downloads(since, 3).await.unwrap();
        assert_eq!(
            capped.iter().map(|j| j.id.clone()).collect::<Vec<_>>(),
            ids[..3].to_vec()
        );
    }

    /// SKADI-T-0735: a stalled row pauses (its stalled time cleared) and
    /// resumes to queued, like any active row.
    #[tokio::test]
    async fn a_stalled_row_pauses_and_resumes_to_queued() {
        let store = temp_store().await;
        let job = store.enqueue(&req("st3", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store.set_download_stalled(&job.id, true).await.unwrap();
        store.request_pause(&job.id).await.unwrap();
        let paused = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(paused.status, DownloadJobStatus::Paused);
        assert_eq!(paused.stalled_at, None, "a pause ends the stall");
        store.resume(&job.id).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Queued
        );
    }

    /// SKADI-T-0784: a job too big for the buffer is held with its reason, is
    /// still the active job of its item, can be removed, and a resume clears the
    /// hold and the reason.
    #[tokio::test]
    async fn a_job_too_big_for_the_buffer_is_held_and_a_resume_clears_it() {
        let store = temp_store().await;
        let job = store.enqueue(&req("big", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store
            .mark_buffer_too_small(&job.id, "150 GB, the cap is 100 GB")
            .await
            .unwrap();
        let held = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(held.status, DownloadJobStatus::BufferTooSmall);
        assert_eq!(held.error.as_deref(), Some("150 GB, the cap is 100 GB"));
        assert_eq!(held.worker_id, None);
        assert_eq!(
            DownloadJobStatus::parse(held.status.as_str()).unwrap(),
            DownloadJobStatus::BufferTooSmall
        );
        // Not claimed again while held.
        assert!(store.claim_next("w").await.unwrap().is_none());
        // A second enqueue for the item returns the held job, not a duplicate.
        let again = store.enqueue(&req("big", "magnet:?x")).await.unwrap();
        assert_eq!(again.id, job.id);

        store.resume(&job.id).await.unwrap();
        let back = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(back.status, DownloadJobStatus::Queued);
        assert_eq!(back.error, None, "a retry clears the reason");

        // Only a claimed row is held; a queued one is left alone.
        store.mark_buffer_too_small(&job.id, "x").await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Queued
        );

        // A held job can be removed.
        store.claim_next("w").await.unwrap().unwrap();
        store.mark_buffer_too_small(&job.id, "x").await.unwrap();
        store.request_remove(&job.id, false).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::RemoveRequested
        );
    }

    /// SKADI-T-0708: `stalled_at` is set on the flip to stalled, kept while the
    /// row stays stalled (a repeat call is a no-op), and cleared on the flip back.
    #[tokio::test]
    async fn stalled_at_marks_the_flip_and_clears_on_recovery() {
        let store = temp_store().await;
        let job = store.enqueue(&req("st2", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap(); // -> downloading
        assert_eq!(
            store
                .get_download(&job.id)
                .await
                .unwrap()
                .unwrap()
                .stalled_at,
            None
        );

        let before = Utc::now();
        store.set_download_stalled(&job.id, true).await.unwrap();
        let first = store
            .get_download(&job.id)
            .await
            .unwrap()
            .unwrap()
            .stalled_at
            .expect("set on entering stalled");
        assert!(first >= before - chrono::Duration::seconds(1));

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        store.set_download_stalled(&job.id, true).await.unwrap();
        assert_eq!(
            store
                .get_download(&job.id)
                .await
                .unwrap()
                .unwrap()
                .stalled_at,
            Some(first),
            "unchanged while stalled"
        );

        store.set_download_stalled(&job.id, false).await.unwrap();
        let back = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(back.status, DownloadJobStatus::Downloading);
        assert_eq!(back.stalled_at, None, "cleared on leaving stalled");
    }

    #[tokio::test]
    async fn set_download_stalled_flips_downloading_and_back() {
        let store = temp_store().await;
        let job = store.enqueue(&req("st", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap(); // -> downloading

        store.set_download_stalled(&job.id, true).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Stalled
        );
        // A stalled row IS counted as active (SKADI-T-0513): the torrent is still
        // loaded in the client, so it occupies the slot `max_active` bounds. This
        // asserted 0 before, which is what let the worker exceed its cap by one per
        // stalled transfer.
        assert_eq!(store.count_active_downloads().await.unwrap(), 1);

        store.set_download_stalled(&job.id, false).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Downloading
        );

        // Guarded: stalling a non-downloading row is a no-op (e.g. after complete).
        store.mark_complete(&job.id, &["/x".into()]).await.unwrap();
        store.set_download_stalled(&job.id, true).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Completed
        );
    }

    #[tokio::test]
    async fn heartbeat_and_reclaim_expired_only_touch_lapsed_leases() {
        let store = temp_store().await;
        let fresh = store.enqueue(&req("fresh", "magnet:?a")).await.unwrap();
        let dead = store.enqueue(&req("dead", "magnet:?b")).await.unwrap();
        let pending = store.enqueue(&req("pending", "magnet:?c")).await.unwrap();
        // Claim all three → downloading (claim order = oldest first).
        for _ in 0..3 {
            store.claim_next("w").await.unwrap().unwrap();
        }
        // fresh: live lease; dead: already-expired lease (negative); pending: never
        // heartbeated (NULL lease).
        store.heartbeat(&fresh.id, 120).await.unwrap();
        store.heartbeat(&dead.id, -10).await.unwrap();

        let n = store.reclaim_expired_downloads().await.unwrap();
        assert_eq!(n, 1, "only the lapsed-lease row is reclaimed");

        let d = store.get_download(&dead.id).await.unwrap().unwrap();
        assert_eq!(d.status, DownloadJobStatus::Queued, "lapsed → requeued");
        assert_eq!(d.worker_id, None, "claim released");
        assert!(d.lease_expires_at.is_none(), "lease cleared");
        // A live lease and a not-yet-heartbeated (NULL) claim are both left alone.
        assert_eq!(
            store.get_download(&fresh.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Downloading
        );
        assert_eq!(
            store
                .get_download(&pending.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DownloadJobStatus::Downloading
        );
    }

    #[tokio::test]
    async fn count_active_downloads_counts_only_downloading() {
        let store = temp_store().await;
        assert_eq!(store.count_active_downloads().await.unwrap(), 0);

        // Two queued; nothing active yet.
        let a = store.enqueue(&req("a", "magnet:?a")).await.unwrap();
        let _b = store.enqueue(&req("b", "magnet:?b")).await.unwrap();
        assert_eq!(store.count_active_downloads().await.unwrap(), 0);

        // Claim both → both downloading.
        store.claim_next("w").await.unwrap().unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        assert_eq!(store.count_active_downloads().await.unwrap(), 2);

        // Completing one drops the active count (Completed/seeding isn't "active").
        store.mark_complete(&a.id, &["/x".into()]).await.unwrap();
        assert_eq!(store.count_active_downloads().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn complete_stamps_completed_at_then_mark_seeded_is_terminal() {
        let store = temp_store().await;
        let job = store.enqueue(&req("s", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap(); // -> downloading
        assert!(job.completed_at.is_none(), "not completed yet");

        // Completion stamps completed_at (the seed-start time, SKADI-T-0210).
        store
            .mark_complete(&job.id, &["/x/a.mkv".into()])
            .await
            .unwrap();
        let c = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(c.status, DownloadJobStatus::Completed);
        assert!(
            c.completed_at.is_some(),
            "completed_at stamped on completion"
        );

        // Reaching a seed limit → Seeded (terminal), round-trips through the status
        // column.
        store.mark_seeded(&job.id).await.unwrap();
        let s = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(s.status, DownloadJobStatus::Seeded);
        assert!(s.completed_at.is_some(), "completed_at preserved");

        // mark_seeded only acts on a Completed row — a second call (now Seeded) is a
        // no-op, not an error.
        store.mark_seeded(&job.id).await.unwrap();
        assert_eq!(
            store.get_download(&job.id).await.unwrap().unwrap().status,
            DownloadJobStatus::Seeded
        );
    }

    #[tokio::test]
    async fn pause_resume_and_reclaim_orphans() {
        let store = temp_store().await;
        let job = store.enqueue(&req("p", "magnet:?x")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap(); // queued -> downloading

        // Pause: downloading -> paused, and it's no longer claimable.
        store.request_pause(&job.id).await.unwrap();
        let st = |s: &Store, id: &str| {
            let id = id.to_string();
            let s = s.clone();
            async move { s.get_download(&id).await.unwrap().unwrap().status }
        };
        assert_eq!(st(&store, &job.id).await, DownloadJobStatus::Paused);
        assert!(store.claim_next("w").await.unwrap().is_none());

        // Resume: paused -> queued, claimable again.
        store.resume(&job.id).await.unwrap();
        assert_eq!(st(&store, &job.id).await, DownloadJobStatus::Queued);
        assert_eq!(store.claim_next("w").await.unwrap().unwrap().id, job.id);

        // Reclaim resets the now-downloading row back to queued (worker restart).
        assert_eq!(store.reclaim_orphaned_downloads().await.unwrap(), 1);
        assert_eq!(st(&store, &job.id).await, DownloadJobStatus::Queued);
    }

    #[tokio::test]
    async fn enqueue_dedups_active_jobs_for_the_same_acquirable() {
        let store = temp_store().await;
        // Two enqueues for the same acquirable while the first is still queued →
        // the second returns the SAME job, not a duplicate (SKADI-T-0167).
        let a = store.enqueue(&req("dup", "magnet:?1")).await.unwrap();
        let b = store.enqueue(&req("dup", "magnet:?2")).await.unwrap();
        assert_eq!(a.id, b.id, "second enqueue coalesced onto the active job");
        assert_eq!(store.list_downloads().await.unwrap().len(), 1);

        // A different acquirable is independent.
        store.enqueue(&req("other", "magnet:?3")).await.unwrap();
        assert_eq!(store.list_downloads().await.unwrap().len(), 2);

        // Once the first reaches a terminal state, the acquirable can be re-queued
        // (e.g. a genuine re-grab / upgrade) — dedup only guards *active* jobs.
        store.mark_complete(&a.id, &[]).await.unwrap();
        let c = store.enqueue(&req("dup", "magnet:?4")).await.unwrap();
        assert_ne!(c.id, a.id, "completed job no longer blocks a fresh enqueue");
        assert_eq!(store.list_downloads().await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn claim_is_fifo_and_single_grab() {
        let store = temp_store().await;
        let a = store.enqueue(&req("a", "magnet:?a")).await.unwrap();
        let _b = store.enqueue(&req("b", "magnet:?b")).await.unwrap();

        let claimed = store.claim_next("w1").await.unwrap().unwrap();
        assert_eq!(claimed.id, a.id);
        assert_eq!(claimed.status, DownloadJobStatus::Downloading);
        assert_eq!(claimed.worker_id.as_deref(), Some("w1"));

        let second = store.claim_next("w1").await.unwrap().unwrap();
        assert_eq!(second.acquirable_ref, "b");

        assert!(store.claim_next("w1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn progress_complete_error_and_remove_lifecycle() {
        let store = temp_store().await;
        let job = store.enqueue(&req("ref-1", "magnet:?x")).await.unwrap();
        store.claim_next("w1").await.unwrap().unwrap();

        store
            .update_progress(
                &job.id,
                &DownloadProgress {
                    progress_bytes: 500,
                    total_bytes: 1000,
                    info_hash: Some("abc123".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let p = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(p.progress_bytes, 500);
        assert_eq!(p.total_bytes, 1000);
        assert_eq!(p.info_hash.as_deref(), Some("abc123"));
        assert_eq!(p.status, DownloadJobStatus::Downloading);

        store
            .mark_complete(&job.id, &["/data/downloads/x/movie.mkv".into()])
            .await
            .unwrap();
        let c = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(c.status, DownloadJobStatus::Completed);
        assert_eq!(c.files, vec!["/data/downloads/x/movie.mkv".to_string()]);

        store.request_remove(&job.id, true).await.unwrap();
        let pending = store.list_remove_requested().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, job.id);
        assert!(pending[0].delete_data);

        store.mark_removed(&job.id).await.unwrap();
        assert!(store.list_remove_requested().await.unwrap().is_empty());
        let r = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(r.status, DownloadJobStatus::Removed);

        let job2 = store.enqueue(&req("ref-2", "magnet:?y")).await.unwrap();
        store.mark_error(&job2.id, "no peers").await.unwrap();
        let e = store.get_download(&job2.id).await.unwrap().unwrap();
        assert_eq!(e.status, DownloadJobStatus::Error);
        assert_eq!(e.error.as_deref(), Some("no peers"));
    }

    #[tokio::test]
    async fn request_remove_sweeps_duplicate_rows_sharing_info_hash() {
        // Legacy re-acquires can leave several managed rows for one real torrent
        // (same info_hash). The list view collapses them into one visible row, so
        // removing the single displayed id must take its siblings with it — else
        // the row re-collapses into view and Remove looks like a no-op (T-0171).
        let store = temp_store().await;
        let hash = "deadbeefcafef00d";
        let a = store.enqueue(&req("dup-a", "magnet:?a")).await.unwrap();
        let b = store.enqueue(&req("dup-b", "magnet:?b")).await.unwrap();
        for j in [&a, &b] {
            store
                .update_progress(
                    &j.id,
                    &DownloadProgress {
                        progress_bytes: 1000,
                        total_bytes: 1000,
                        info_hash: Some(hash.into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            store.mark_complete(&j.id, &[]).await.unwrap();
        }

        // Removing just one id sweeps every managed row with the same info_hash.
        store.request_remove(&a.id, false).await.unwrap();
        let pending = store.list_remove_requested().await.unwrap();
        let ids: std::collections::HashSet<_> = pending.iter().map(|j| j.id.clone()).collect();
        assert_eq!(
            ids.len(),
            2,
            "both duplicate rows are removed, not just one"
        );
        assert!(ids.contains(&a.id) && ids.contains(&b.id));
    }

    /// Enqueue `names` in order, a few ms apart so `created_at` orders them.
    async fn enqueue_all(store: &Store, names: &[&str]) -> Vec<DownloadJob> {
        let mut out = Vec::new();
        for n in names {
            out.push(store.enqueue(&req(n, "magnet:?q")).await.unwrap());
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        out
    }

    /// The queued rows in claim order, by `acquirable_ref` (SKADI-T-0692): what
    /// `claim_next` would hand out one after the other.
    async fn claim_sequence(store: &Store) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(j) = store.claim_next("w").await.unwrap() {
            out.push(j.acquirable_ref);
        }
        out
    }

    /// Queued rows are claimed by priority first, then oldest first
    /// (SKADI-T-0692); new rows start at 0, so the queue stays FIFO by default.
    #[tokio::test]
    async fn claims_go_by_priority_then_age() {
        let store = temp_store().await;
        let jobs = enqueue_all(&store, &["a", "b", "c", "d"]).await;
        assert!(jobs.iter().all(|j| j.priority == 0));
        let c = store
            .set_download_priority(&jobs[2].id, 5)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.priority, 5);
        assert_eq!(
            c.updated_at, jobs[2].updated_at,
            "priority leaves updated_at"
        );
        store.set_download_priority(&jobs[3].id, -1).await.unwrap();
        assert!(
            store
                .set_download_priority("nope", 1)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(claim_sequence(&store).await, ["c", "a", "b", "d"]);
    }

    /// Up / down swap a row with its neighbour in claim order, top puts it
    /// first; only `queued` rows move (SKADI-T-0692).
    #[tokio::test]
    async fn queued_rows_move_up_down_and_to_the_top() {
        let store = temp_store().await;
        let jobs = enqueue_all(&store, &["a", "b", "c", "d", "e"]).await;
        let id = |i: usize| jobs[i].id.clone();
        let order = |store: &Store| {
            let store = store.clone();
            async move {
                let mut q = store
                    .list_downloads_with_status(&[DownloadJobStatus::Queued])
                    .await
                    .unwrap();
                q.sort_by(|a, b| {
                    b.priority
                        .cmp(&a.priority)
                        .then(a.created_at.cmp(&b.created_at))
                        .then(a.id.cmp(&b.id))
                });
                q.into_iter().map(|j| j.acquirable_ref).collect::<Vec<_>>()
            }
        };
        // Equal priorities: "up" still moves one place (needs a renumber).
        store
            .move_queued_download(&id(2), QueueMove::Up)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order(&store).await, ["a", "c", "b", "d", "e"]);
        store
            .move_queued_download(&id(2), QueueMove::Down)
            .await
            .unwrap();
        assert_eq!(order(&store).await, ["a", "b", "c", "d", "e"]);
        let top = store
            .move_queued_download(&id(4), QueueMove::Top)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(top.status, DownloadJobStatus::Queued);
        assert_eq!(order(&store).await, ["e", "a", "b", "c", "d"]);
        // Already first: top and up are no-ops that still return the row.
        let before = order(&store).await;
        assert!(
            store
                .move_queued_download(&id(4), QueueMove::Top)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .move_queued_download(&id(4), QueueMove::Up)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .move_queued_download(&id(3), QueueMove::Down)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(order(&store).await, before);
        // A row that is not queued does not move, and leaves the queue alone.
        store.request_pause(&id(0)).await.unwrap();
        assert!(
            store
                .move_queued_download(&id(0), QueueMove::Top)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .move_queued_download("nope", QueueMove::Top)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(order(&store).await, ["e", "b", "c", "d"]);
        // The claim order is the same order.
        assert_eq!(claim_sequence(&store).await, ["e", "b", "c", "d"]);
    }

    /// With the slots full, the row moved to the top is the next one claimed
    /// once a slot frees (SKADI-T-0692), and the cap enforcement keeps the
    /// rows that come first in claim order.
    #[tokio::test]
    async fn a_row_moved_to_the_top_is_claimed_next_when_a_slot_frees() {
        let store = temp_store().await;
        let jobs = enqueue_all(&store, &["a", "b", "c", "d"]).await;
        let running = store.claim_next("w").await.unwrap().unwrap();
        assert_eq!(running.acquirable_ref, "a");
        store
            .move_queued_download(&jobs[3].id, QueueMove::Top)
            .await
            .unwrap();
        store.mark_complete(&running.id, &[]).await.unwrap();
        let next = store.claim_next("w").await.unwrap().unwrap();
        assert_eq!(next.acquirable_ref, "d");
        // b and c running too: enforcing a cap of 2 keeps d (priority) and b.
        store.claim_next("w").await.unwrap();
        store.claim_next("w").await.unwrap();
        let released = store.release_active_beyond(2).await.unwrap();
        let names: Vec<_> = released.iter().map(|j| j.acquirable_ref.as_str()).collect();
        assert_eq!(names, ["c"]);
    }

    // --- download queue per media type (SKADI-T-0787) ---------------------------

    /// Enqueue `name` with the Newznab `category`, waiting a moment so the
    /// creation times order the rows.
    async fn enqueue_cat(store: &Store, name: &str, category: Option<&str>) -> DownloadJob {
        let job = store
            .enqueue(&NewDownloadJob {
                category: category.map(str::to_string),
                ..req(name, &format!("magnet:?{name}"))
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        job
    }

    #[test]
    fn a_row_queue_comes_from_its_target_then_its_category_then_films() {
        use MediaQueue::*;
        assert_eq!(MediaQueue::of(Some("movie"), Some("5000")), Movie);
        assert_eq!(MediaQueue::of(Some("tv"), None), Tv);
        assert_eq!(MediaQueue::of(Some("audiobook"), Some("2000")), Audiobook);
        // No target (before SKADI-T-0689, or before the hunter writes it).
        assert_eq!(MediaQueue::of(None, Some("2000")), Movie);
        assert_eq!(MediaQueue::of(None, Some("2040")), Movie);
        assert_eq!(MediaQueue::of(None, Some("5000")), Tv);
        assert_eq!(MediaQueue::of(None, Some("5040")), Tv);
        assert_eq!(MediaQueue::of(None, Some("3030")), Audiobook);
        assert_eq!(MediaQueue::of(None, Some("7020")), Audiobook);
        // A kind with no queue falls to the category.
        assert_eq!(MediaQueue::of(Some("book"), Some("5000")), Tv);
        // No type at all: the film queue.
        assert_eq!(MediaQueue::of(None, None), Movie);
        assert_eq!(MediaQueue::of(None, Some("movies")), Movie);
        assert_eq!(MediaQueue::of(None, Some("8000")), Movie);
        assert_eq!(MediaQueue::of(Some(""), Some("")), Movie);
    }

    /// Each queue is claimed on its own: a full TV queue does not stop a film,
    /// an empty audiobook queue yields nothing, and within a queue the order is
    /// priority then age, as before.
    #[tokio::test]
    async fn claims_take_one_media_queue_in_priority_then_age_order() {
        let store = temp_store().await;
        let t1 = enqueue_cat(&store, "t1", Some("5000")).await;
        let _m1 = enqueue_cat(&store, "m1", Some("2000")).await;
        let t2 = enqueue_cat(&store, "t2", Some("5000")).await;
        let _m2 = enqueue_cat(&store, "m2", Some("2000")).await;
        let _t3 = enqueue_cat(&store, "t3", Some("5000")).await;
        // The target wins over the category.
        let m3 = enqueue_cat(&store, "m3", Some("5000")).await;
        store
            .set_download_target(&m3.id, "movie", "movie:1")
            .await
            .unwrap();
        store.set_download_priority(&t2.id, 3).await.unwrap();

        let claim = |q| {
            let store = store.clone();
            async move {
                store
                    .claim_next_in("w", q)
                    .await
                    .unwrap()
                    .map(|j| j.acquirable_ref)
            }
        };
        assert_eq!(claim(MediaQueue::Audiobook).await, None);
        assert_eq!(claim(MediaQueue::Tv).await.as_deref(), Some("t2"));
        assert_eq!(claim(MediaQueue::Tv).await.as_deref(), Some("t1"));
        assert_eq!(claim(MediaQueue::Movie).await.as_deref(), Some("m1"));
        assert_eq!(store.count_active_in(MediaQueue::Tv).await.unwrap(), 2);
        assert_eq!(store.count_active_in(MediaQueue::Movie).await.unwrap(), 1);
        assert_eq!(
            store.count_active_in(MediaQueue::Audiobook).await.unwrap(),
            0
        );
        assert_eq!(claim(MediaQueue::Movie).await.as_deref(), Some("m2"));
        assert_eq!(claim(MediaQueue::Movie).await.as_deref(), Some("m3"));
        assert_eq!(claim(MediaQueue::Movie).await, None);
        assert_eq!(claim(MediaQueue::Tv).await.as_deref(), Some("t3"));
        assert_eq!(claim(MediaQueue::Tv).await, None);
        // A stalled row still holds its slot.
        store.set_download_stalled(&t1.id, true).await.unwrap();
        assert_eq!(store.count_active_in(MediaQueue::Tv).await.unwrap(), 3);
        assert_eq!(store.count_active_downloads().await.unwrap(), 6);
    }

    /// A row with no media type at all is claimed from the film queue.
    #[tokio::test]
    async fn a_row_with_no_media_type_is_in_the_film_queue() {
        let store = temp_store().await;
        enqueue_cat(&store, "none", None).await;
        assert!(
            store
                .claim_next_in("w", MediaQueue::Tv)
                .await
                .unwrap()
                .is_none()
        );
        let j = store
            .claim_next_in("w", MediaQueue::Movie)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(j.acquirable_ref, "none");
        assert_eq!(j.queue(), MediaQueue::Movie);
    }

    /// Bringing one queue back under its slots re-queues only that queue's
    /// rows, the ones claimed last in its order.
    #[tokio::test]
    async fn releasing_the_excess_of_one_queue_leaves_the_others() {
        let store = temp_store().await;
        for n in ["t1", "t2", "t3"] {
            enqueue_cat(&store, n, Some("5000")).await;
        }
        enqueue_cat(&store, "m1", Some("2000")).await;
        while store.claim_next("w").await.unwrap().is_some() {}
        let released = store
            .release_active_beyond_in(MediaQueue::Tv, 1)
            .await
            .unwrap();
        let names: Vec<_> = released.iter().map(|j| j.acquirable_ref.as_str()).collect();
        assert_eq!(names, ["t2", "t3"]);
        assert_eq!(store.count_active_in(MediaQueue::Tv).await.unwrap(), 1);
        assert_eq!(store.count_active_in(MediaQueue::Movie).await.unwrap(), 1);
        assert!(
            store
                .release_active_beyond_in(MediaQueue::Movie, 1)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Up, down and top move a row among the queued rows of its own queue.
    #[tokio::test]
    async fn moves_stay_within_the_media_queue() {
        let store = temp_store().await;
        enqueue_cat(&store, "m1", Some("2000")).await;
        enqueue_cat(&store, "t1", Some("5000")).await;
        let m2 = enqueue_cat(&store, "m2", Some("2000")).await;
        let t2 = enqueue_cat(&store, "t2", Some("5000")).await;
        // m2 up: it passes m1, not t1 (the row before it in the whole table).
        store
            .move_queued_download(&m2.id, QueueMove::Up)
            .await
            .unwrap()
            .unwrap();
        // t2 to the top of TV.
        store
            .move_queued_download(&t2.id, QueueMove::Top)
            .await
            .unwrap()
            .unwrap();
        let mut films = Vec::new();
        while let Some(j) = store.claim_next_in("w", MediaQueue::Movie).await.unwrap() {
            films.push(j.acquirable_ref);
        }
        let mut tv = Vec::new();
        while let Some(j) = store.claim_next_in("w", MediaQueue::Tv).await.unwrap() {
            tv.push(j.acquirable_ref);
        }
        assert_eq!(films, ["m2", "m1"]);
        assert_eq!(tv, ["t2", "t1"]);
    }

    // --- set-aside (SKADI-T-0789) -------------------------------------------------

    fn policy(wait_secs: i64) -> SetAsidePolicy {
        SetAsidePolicy {
            wait_secs,
            ..SetAsidePolicy::default()
        }
    }

    #[test]
    fn the_wait_doubles_and_the_window_depends_on_data_fetched() {
        let p = SetAsidePolicy::default();
        let h = |n| chrono::Duration::hours(n);
        assert_eq!(p.wait_after(1), h(1));
        assert_eq!(p.wait_after(2), h(2));
        assert_eq!(p.wait_after(3), h(4));
        assert_eq!(p.wait_after(4), h(8));
        assert_eq!(
            p.window(false),
            Some(std::time::Duration::from_secs(30 * 60))
        );
        assert_eq!(
            p.window(true),
            Some(std::time::Duration::from_secs(2 * 60 * 60))
        );
        let off = SetAsidePolicy {
            unstarted_secs: 0,
            ..p
        };
        assert_eq!(off.window(false), None);
    }

    /// A set-aside frees the slot at once, is not claimed while it waits, and
    /// counts up with a doubling wait; the 5th stops it for good with a reason.
    #[tokio::test]
    async fn set_asides_count_up_wait_longer_and_stop_at_the_last_try() {
        let store = temp_store().await;
        let job = enqueue_cat(&store, "dead", Some("3030")).await;
        let p = SetAsidePolicy::default();
        for want in 1..=4 {
            let claimed = store
                .claim_next_in("w", MediaQueue::Audiobook)
                .await
                .unwrap();
            assert_eq!(claimed.map(|j| j.id), Some(job.id.clone()), "try {want}");
            let before = Utc::now();
            let out = store
                .set_aside(&job.id, "No peers.", false, &p)
                .await
                .unwrap();
            let SetAsideOutcome::SetAside { count, retry_after } = out else {
                panic!("{out:?}")
            };
            assert_eq!(count, want);
            let wait = retry_after - before;
            assert!(
                wait >= p.wait_after(want) - chrono::Duration::seconds(1)
                    && wait <= p.wait_after(want) + chrono::Duration::seconds(1),
                "{wait:?}"
            );
            let row = store.get_download(&job.id).await.unwrap().unwrap();
            assert_eq!(row.status, DownloadJobStatus::SetAside);
            assert_eq!(row.error.as_deref(), Some("No peers."));
            assert_eq!(row.worker_id, None);
            assert_eq!(
                store.count_active_in(MediaQueue::Audiobook).await.unwrap(),
                0
            );
            // Not due: not claimed, not returned.
            assert!(
                store
                    .claim_next_in("w", MediaQueue::Audiobook)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(store.return_due_set_asides().await.unwrap().is_empty());
            // Bring it back for the next try, as the wait passing would.
            store.resume(&job.id).await.unwrap();
            let back = store.get_download(&job.id).await.unwrap().unwrap();
            assert_eq!(back.set_aside_count, want, "a resume keeps the count");
            assert_eq!(back.retry_after, None);
        }
        store
            .claim_next_in("w", MediaQueue::Audiobook)
            .await
            .unwrap()
            .unwrap();
        let out = store
            .set_aside(&job.id, "No peers.", false, &p)
            .await
            .unwrap();
        assert_eq!(out, SetAsideOutcome::Stopped { count: 5 });
        let row = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(row.status, DownloadJobStatus::Error);
        let reason = row.error.unwrap();
        assert!(reason.contains("Stopped after 5 tries"), "{reason}");
        assert!(reason.contains("No peers."), "{reason}");
        // Only a tracked row is set aside.
        assert_eq!(
            store.set_aside(&job.id, "x", false, &p).await.unwrap(),
            SetAsideOutcome::NotTracked
        );
    }

    /// A try that made progress starts the count again.
    #[tokio::test]
    async fn progress_since_the_last_set_aside_resets_the_count() {
        let store = temp_store().await;
        let job = enqueue_cat(&store, "slow", Some("5000")).await;
        let p = SetAsidePolicy::default();
        for _ in 0..3 {
            store
                .claim_next_in("w", MediaQueue::Tv)
                .await
                .unwrap()
                .unwrap();
            store
                .set_aside(&job.id, "No data.", false, &p)
                .await
                .unwrap();
            store.resume(&job.id).await.unwrap();
        }
        assert_eq!(
            store
                .get_download(&job.id)
                .await
                .unwrap()
                .unwrap()
                .set_aside_count,
            3
        );
        store
            .claim_next_in("w", MediaQueue::Tv)
            .await
            .unwrap()
            .unwrap();
        let out = store
            .set_aside(&job.id, "No data.", true, &p)
            .await
            .unwrap();
        assert!(
            matches!(out, SetAsideOutcome::SetAside { count: 1, .. }),
            "{out:?}"
        );
    }

    /// A set-aside whose wait is over goes back to the end of its own type's
    /// queue: behind the rows already queued, and the other types untouched.
    #[tokio::test]
    async fn a_due_set_aside_goes_back_to_the_end_of_its_type_queue() {
        let store = temp_store().await;
        let dead = enqueue_cat(&store, "dead", Some("5000")).await;
        store
            .claim_next_in("w", MediaQueue::Tv)
            .await
            .unwrap()
            .unwrap();
        let t2 = enqueue_cat(&store, "t2", Some("5000")).await;
        enqueue_cat(&store, "t3", Some("5000")).await;
        enqueue_cat(&store, "f1", Some("2000")).await;
        store.set_download_priority(&t2.id, 2).await.unwrap();
        // A wait of 0: due at once.
        store
            .set_aside(&dead.id, "No peers.", false, &policy(0))
            .await
            .unwrap();
        let back = store.return_due_set_asides().await.unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].status, DownloadJobStatus::Queued);
        assert_eq!(back[0].set_aside_count, 1, "the count stays");
        assert_eq!(back[0].error, None);
        let mut tv = Vec::new();
        while let Some(j) = store.claim_next_in("w", MediaQueue::Tv).await.unwrap() {
            tv.push(j.acquirable_ref);
        }
        assert_eq!(tv, ["t2", "t3", "dead"]);
        let film = store
            .claim_next_in("w", MediaQueue::Movie)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(film.acquirable_ref, "f1");
    }

    /// A re-grab of a set-aside item returns the set-aside row, not a second.
    #[tokio::test]
    async fn a_set_aside_row_dedups_a_re_enqueue() {
        let store = temp_store().await;
        let job = enqueue_cat(&store, "dup", Some("2000")).await;
        store.claim_next("w").await.unwrap().unwrap();
        store
            .set_aside(&job.id, "No peers.", false, &SetAsidePolicy::default())
            .await
            .unwrap();
        let again = enqueue_cat(&store, "dup", Some("2000")).await;
        assert_eq!(again.id, job.id);
    }

    // --- re-attach (SKADI-T-0795) --------------------------------------------------

    /// Only a row still in flight for its item counts as live; each status is
    /// checked, and a row with another target or none is never found.
    #[tokio::test]
    async fn the_live_download_of_an_item_is_found_by_its_target_in_every_live_status() {
        use DownloadJobStatus as S;
        let live = [
            S::Queued,
            S::Downloading,
            S::Stalled,
            S::Paused,
            S::BufferTooSmall,
            S::SetAside,
        ];
        for status in S::ALL {
            assert_eq!(status.is_live(), live.contains(&status), "{status:?}");
        }
        let store = temp_store().await;
        assert!(
            store
                .live_download_for("tv", "ep-1")
                .await
                .unwrap()
                .is_none()
        );
        let job = enqueue_cat(&store, "Show.S01E01", Some("5000")).await;
        // Before the hunter writes the target, nothing is found.
        assert!(
            store
                .live_download_for("tv", "ep-1")
                .await
                .unwrap()
                .is_none()
        );
        store
            .set_download_target(&job.id, "tv", "ep-1")
            .await
            .unwrap();
        let found = |store: &Store| {
            let store = store.clone();
            async move {
                store
                    .live_download_for("tv", "ep-1")
                    .await
                    .unwrap()
                    .map(|j| j.id)
            }
        };
        assert_eq!(found(&store).await, Some(job.id.clone()), "queued");
        assert!(
            store
                .live_download_for("movie", "ep-1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .live_download_for("tv", "ep-2")
                .await
                .unwrap()
                .is_none()
        );
        store.claim_next("w").await.unwrap().unwrap();
        assert_eq!(found(&store).await, Some(job.id.clone()), "downloading");
        store
            .set_aside(&job.id, "No peers.", false, &SetAsidePolicy::default())
            .await
            .unwrap();
        assert_eq!(found(&store).await, Some(job.id.clone()), "set aside");
        // Given up: not live.
        let policy = SetAsidePolicy {
            max_tries: 1,
            ..SetAsidePolicy::default()
        };
        store.resume(&job.id).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store
            .set_aside(&job.id, "No peers.", false, &policy)
            .await
            .unwrap();
        assert_eq!(found(&store).await, None, "gave up");

        // Completed and removed rows are not live either.
        let done = enqueue_cat(&store, "Show.S01E01.v2", Some("5000")).await;
        store
            .set_download_target(&done.id, "tv", "ep-1")
            .await
            .unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store.mark_complete(&done.id, &[]).await.unwrap();
        assert_eq!(found(&store).await, None, "completed");
        let gone = enqueue_cat(&store, "Show.S01E01.v3", Some("5000")).await;
        store
            .set_download_target(&gone.id, "tv", "ep-1")
            .await
            .unwrap();
        store.request_remove(&gone.id, false).await.unwrap();
        assert_eq!(found(&store).await, None, "removal requested");
    }

    // --- finished, not imported (SKADI-T-0804) ---------------------------------

    /// A finished row of the item with no import recorded is found, newest
    /// first; a live row, an imported or failed import, and another item's
    /// row are not.
    #[tokio::test]
    async fn the_unimported_finished_downloads_of_an_item_are_found_by_their_target() {
        let store = temp_store().await;
        let ids = |store: &Store| {
            let store = store.clone();
            async move {
                store
                    .unimported_downloads_for("tv", "ep-1")
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|j| j.id)
                    .collect::<Vec<_>>()
            }
        };
        assert!(ids(&store).await.is_empty());
        let finished = |name: &'static str, target: &'static str| {
            let store = store.clone();
            async move {
                let job = enqueue_cat(&store, name, Some("5000")).await;
                store
                    .set_download_target(&job.id, "tv", target)
                    .await
                    .unwrap();
                store.claim_next("w").await.unwrap().unwrap();
                store
                    .mark_complete(&job.id, &["/dl/a.mkv".to_string()])
                    .await
                    .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                job
            }
        };
        let old = finished("Show.S01E01.a", "ep-1").await;
        let new = finished("Show.S01E01.b", "ep-1").await;
        let _other = finished("Show.S01E02", "ep-2").await;
        // A live row is not finished.
        let live = enqueue_cat(&store, "Show.S01E01.c", Some("5000")).await;
        store
            .set_download_target(&live.id, "tv", "ep-1")
            .await
            .unwrap();
        assert_eq!(ids(&store).await, vec![new.id.clone(), old.id.clone()]);
        // Seeded is finished too.
        store.mark_seeded(&old.id).await.unwrap();
        assert_eq!(ids(&store).await, vec![new.id.clone(), old.id.clone()]);
        // Any import outcome takes a row out.
        store
            .set_download_import(&new.id, ImportState::Imported, None)
            .await
            .unwrap();
        assert_eq!(ids(&store).await, vec![old.id.clone()]);
        store
            .set_download_import(&old.id, ImportState::Failed, Some("not media"))
            .await
            .unwrap();
        assert!(ids(&store).await.is_empty());
        assert!(
            store
                .unimported_downloads_for("movie", "ep-1")
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A row that finished after the cap check read it as active stays
    /// `completed` (SKADI-T-0804): returning it to the queue would leave a
    /// finished download `queued`, with its `completed_at`, and never imported.
    #[tokio::test]
    async fn requeueing_never_moves_a_row_that_left_the_active_states() {
        let store = temp_store().await;
        let job = store.enqueue(&req("Movie.A", "magnet:?a")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        store
            .mark_complete(&job.id, &["/dl/a.mkv".to_string()])
            .await
            .unwrap();
        let id = job.id.clone();
        let moved = store
            .with_conn(move |conn| requeue_row(conn, &id))
            .await
            .unwrap();
        assert!(!moved);
        let row = store.get_download(&job.id).await.unwrap().unwrap();
        assert_eq!(row.status, DownloadJobStatus::Completed);
        // An active row still moves.
        let other = store.enqueue(&req("Movie.B", "magnet:?b")).await.unwrap();
        store.claim_next("w").await.unwrap().unwrap();
        let id = other.id.clone();
        assert!(
            store
                .with_conn(move |conn| requeue_row(conn, &id))
                .await
                .unwrap()
        );
        let row = store.get_download(&other.id).await.unwrap().unwrap();
        assert_eq!(row.status, DownloadJobStatus::Queued);
    }
}
