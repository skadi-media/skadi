//! Television as a library-scan source (SKADI-T-0583).
//!
//! Supplies imported episodes that carry a file but no media info, and records
//! what the prober found. See [`skadi_library_scan`] for why this exists.

use async_trait::async_trait;
use diesel::prelude::*;
use skadi_core::{MediaInfo, Result};
use skadi_library_scan::storage::{ClearedItem, StorageItem, StorageSource};
use skadi_library_scan::{ScanItem, ScanProgress, ScanSource};
use skadi_store::Store;

use crate::schema::{episodes, series};

/// Reads and writes `episodes.media_info`.
pub struct EpisodeScanSource {
    store: Store,
}

impl EpisodeScanSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl ScanSource for EpisodeScanSource {
    fn name(&self) -> &'static str {
        "television"
    }

    async fn unscanned(&self, limit: i64) -> Result<Vec<ScanItem>> {
        self.store
            .with_conn(move |conn| {
                let rows: Vec<(String, Option<String>)> = episodes::table
                    .filter(episodes::file_path.is_not_null())
                    .filter(episodes::media_info.is_null())
                    .select((episodes::id, episodes::file_path))
                    // Stable order so successive batches walk forward rather
                    // than re-reading whatever the planner happened to return.
                    .order(episodes::id.asc())
                    .limit(limit)
                    .load(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(rows
                    .into_iter()
                    .filter_map(|(id, path)| path.map(|p| ScanItem { id, path: p.into() }))
                    .collect())
            })
            .await
    }

    async fn store(&self, id: &str, info: Option<MediaInfo>) -> Result<()> {
        // A failed probe is stored as an EMPTY MediaInfo, not left NULL.
        //
        // This is the livelock guard: `unscanned` selects on `media_info IS
        // NULL`, so leaving a file we cannot read as NULL brings it back in
        // every batch forever and the scan never reaches the rest of the
        // library. An empty struct reads as "asked, learned nothing", which
        // `assess` correctly treats as no issue rather than as a fault.
        let info = info.unwrap_or_default();
        let json = serde_json::to_string(&info)
            .map_err(|e| skadi_core::AppError::Internal(format!("encoding media_info: {e}")))?;
        let id = id.to_string();
        self.store
            .with_conn(move |conn| {
                diesel::update(episodes::table.filter(episodes::id.eq(&id)))
                    .set(episodes::media_info.eq(Some(json)))
                    .execute(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(())
            })
            .await
    }

    async fn progress(&self) -> Result<ScanProgress> {
        self.store
            .with_conn(move |conn| {
                // Only files that exist are scannable: an unaired or un-acquired
                // episode has nothing to probe, and counting it would leave the
                // progress bar permanently short of 100%.
                let total: i64 = episodes::table
                    .filter(episodes::file_path.is_not_null())
                    .count()
                    .get_result(conn)
                    .map_err(crate::repo::db_err)?;
                let scanned: i64 = episodes::table
                    .filter(episodes::file_path.is_not_null())
                    .filter(episodes::media_info.is_not_null())
                    .count()
                    .get_result(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(ScanProgress { scanned, total })
            })
            .await
    }
}
/// The files the episodes hold, for the storage sweep (SKADI-T-0773).
pub struct EpisodeStorageSource {
    store: Store,
}

impl EpisodeStorageSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl StorageSource for EpisodeStorageSource {
    fn name(&self) -> &'static str {
        "television"
    }

    fn kind(&self) -> skadi_core::MediaKind {
        skadi_core::MediaKind::Series
    }

    async fn files(&self) -> Result<Vec<StorageItem>> {
        self.store
            .with_conn(move |conn| {
                let rows: Vec<(String, Option<String>)> = episodes::table
                    .filter(episodes::file_path.is_not_null())
                    .select((episodes::id, episodes::file_path))
                    .order(episodes::id.asc())
                    .load(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(rows
                    .into_iter()
                    .filter_map(|(id, path)| {
                        path.map(|p| StorageItem {
                            acquirable_ref: id,
                            path: p.into(),
                        })
                    })
                    .collect())
            })
            .await
    }

    async fn clear_gone(
        &self,
        acquirable_ref: &str,
        paths: &[std::path::PathBuf],
        unmonitor: bool,
    ) -> Result<Option<ClearedItem>> {
        let id = acquirable_ref.to_string();
        let paths: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        self.store
            .with_conn(move |conn| {
                conn.transaction::<_, diesel::result::Error, _>(|conn| {
                    clear_gone_episode(conn, &id, &paths, unmonitor)
                })
                .map_err(crate::repo::db_err)
            })
            .await
    }

    async fn match_orphans(
        &self,
        folder: &std::path::Path,
        paths: &[std::path::PathBuf],
    ) -> Result<Vec<skadi_library_scan::storage::OrphanMatch>> {
        crate::orphans::match_orphans(&self.store, folder, paths).await
    }

    async fn import_orphan(
        &self,
        folder: &std::path::Path,
        path: &std::path::Path,
    ) -> Result<skadi_library_scan::storage::ImportedOrphan> {
        crate::orphans::import_orphan(&self.store, folder, path).await
    }
}

/// The library check's clear of one episode (SKADI-T-0792): Missing, and no
/// file, quality, score or media info. Only while the row names one of `paths`.
fn clear_gone_episode(
    conn: &mut skadi_store::DualConnection,
    id: &str,
    paths: &[String],
    unmonitor: bool,
) -> diesel::QueryResult<Option<ClearedItem>> {
    use diesel_dualdb::types::{Json, Timestamp};
    let row: Option<(String, Option<String>, bool, String, i32, i32)> = episodes::table
        .inner_join(series::table)
        .filter(episodes::id.eq(id))
        .select((
            episodes::status_kind,
            episodes::file_path,
            episodes::monitored,
            series::title,
            episodes::season,
            episodes::number,
        ))
        .first(conn)
        .optional()?;
    let Some((old_status, Some(old_path), monitored, title, season, number)) = row else {
        return Ok(None);
    };
    if !paths.contains(&old_path) {
        return Ok(None);
    }
    let changed = diesel::update(
        episodes::table
            .filter(episodes::id.eq(id))
            .filter(episodes::file_path.eq(&old_path)),
    )
    .set((
        episodes::status_json.eq(Json(skadi_core::AcquisitionStatus::Missing)),
        episodes::status_kind.eq("Missing"),
        episodes::file_path.eq(None::<String>),
        episodes::quality_id.eq(None::<String>),
        episodes::format_score.eq(0),
        episodes::media_info.eq(None::<String>),
        episodes::updated_at.eq(Timestamp(chrono::Utc::now())),
    ))
    .execute(conn)?;
    if changed == 0 {
        return Ok(None);
    }
    let unmonitored = unmonitor && monitored;
    if unmonitored {
        diesel::update(episodes::table.filter(episodes::id.eq(id)))
            .set(episodes::monitored.eq(false))
            .execute(conn)?;
    }
    Ok(Some(ClearedItem {
        label: format!("{title} S{season:02}E{number:02}"),
        old_path,
        old_status,
        unmonitored,
    }))
}
