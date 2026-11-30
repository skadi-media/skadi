//! `skadi-downloaders` — the downloader abstraction.
//!
//! Defines the [`Downloader`] trait and its common [`DownloadHandle`] /
//! [`DownloadStatus`] types and the built-in [`db::DbDownloader`] that drives
//! the `downloads` queue (SKADI-I-0013), which is the only client: the
//! VPN-isolated `skadi-downloader-worker` performs every transfer.
//! Torrent-only for v0; a SABnzbd (Usenet) client is the deferred sibling
//! behind the same trait.

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use skadi_core::{DownloaderId, Protocol, Result};
use skadi_indexers::{Category, Release};

pub mod config;
pub mod db;
pub use config::{DownloaderConfig, SkadiConfig};
pub use db::DbDownloader;

/// A handle to a transfer in progress, as known to a specific downloader.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct DownloadHandle {
    /// The downloader-native id (e.g. a torrent infohash).
    pub native_id: String,
    /// The category the transfer was filed under (lets the importer find it).
    pub category: String,
}

/// Backend-agnostic transfer state.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum DownloadStatus {
    /// The client has the transfer but has not made it live: it is behind the
    /// client's own hash/init work, or still fetching magnet metadata.
    Queued,
    /// No worker has taken the transfer yet (SKADI-T-0761): it waits in
    /// skadi's own queue for a slot under the worker's active cap, or for a
    /// worker to be running at all. In flight, not live, and nothing the
    /// release did: the hunter's clocks do not run on it, however long the
    /// wait, so no blocklist can come of it.
    Waiting,
    Downloading {
        progress: f32,
    },
    /// The transfer is held: paused by the operator, or by the worker to stay
    /// under its active cap (SKADI-T-0710). Still in flight, but not live, so
    /// the hunter's stall clock does not run and no blocklist can come of it.
    Paused {
        progress: f32,
    },
    Completed {
        files: Vec<PathBuf>,
    },
    Failed {
        reason: String,
    },
    /// The client gave up on the transfer after tries with no progress
    /// (SKADI-T-0789, SKADI-T-0790): the worker set it aside its last time.
    /// The release is at fault, as when the hunter's stall clock gives up: the
    /// hunter drops the transfer, blocklists the release and searches again.
    GaveUp {
        reason: String,
    },
    /// The transfer was taken down on request (the operator removed it from
    /// the Downloads page or an Activity row) rather than failing on its own
    /// (SKADI-T-0691). Terminal like [`Failed`](Self::Failed), but the release
    /// is not at fault, so the hunter must not auto-blocklist it.
    Removed,
}

/// A configured download client.
#[async_trait]
pub trait Downloader: Send + Sync {
    fn id(&self) -> DownloaderId;
    fn protocol(&self) -> Protocol;
    /// Hand a located release to the client, filed under `category`.
    async fn add(&self, release: &Release, category: &Category) -> Result<DownloadHandle>;
    /// Current state of a transfer.
    async fn status(&self, handle: &DownloadHandle) -> Result<DownloadStatus>;
    /// Remove a transfer, optionally deleting its data.
    async fn remove(&self, handle: &DownloadHandle, delete_data: bool) -> Result<()>;
    /// Verify reachability + credentials (SKADI-T-0061).
    ///
    /// **Required, no default** — every implementor (mocks included) declares
    /// its own. Real clients make a cheap authenticated call (e.g. login).
    async fn test(&self) -> Result<()>;
}
