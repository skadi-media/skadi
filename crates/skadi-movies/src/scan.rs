//! Movies as a library-scan source (SKADI-T-0583).
//!
//! Supplies imported editions that carry a file but no media info, and records
//! what the prober found. See [`skadi_library_scan`] for why this exists.

use async_trait::async_trait;
use diesel::prelude::*;
use skadi_core::{MediaInfo, Result};
use skadi_library_scan::storage::{ClearedItem, StorageItem, StorageSource};
use skadi_library_scan::{ScanItem, ScanProgress, ScanSource};
use skadi_store::Store;

use crate::schema::{edition_kinds, movie_editions, movies};

/// Reads and writes `movie_editions.media_info`.
pub struct MovieScanSource {
    store: Store,
}

impl MovieScanSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl ScanSource for MovieScanSource {
    fn name(&self) -> &'static str {
        "movies"
    }

    async fn unscanned(&self, limit: i64) -> Result<Vec<ScanItem>> {
        self.store
            .with_conn(move |conn| {
                let rows: Vec<(String, Option<String>)> = movie_editions::table
                    .filter(movie_editions::file_path.is_not_null())
                    .filter(movie_editions::media_info.is_null())
                    .select((movie_editions::id, movie_editions::file_path))
                    // Stable order so successive batches walk forward rather
                    // than re-reading whatever the planner happened to return.
                    .order(movie_editions::id.asc())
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
                diesel::update(movie_editions::table.filter(movie_editions::id.eq(&id)))
                    .set(movie_editions::media_info.eq(Some(json)))
                    .execute(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(())
            })
            .await
    }

    async fn progress(&self) -> Result<ScanProgress> {
        self.store
            .with_conn(move |conn| {
                // Only files that exist are scannable: a wanted-but-missing
                // edition has nothing to probe, and counting it would leave the
                // progress bar permanently short of 100%.
                let total: i64 = movie_editions::table
                    .filter(movie_editions::file_path.is_not_null())
                    .count()
                    .get_result(conn)
                    .map_err(crate::repo::db_err)?;
                let scanned: i64 = movie_editions::table
                    .filter(movie_editions::file_path.is_not_null())
                    .filter(movie_editions::media_info.is_not_null())
                    .count()
                    .get_result(conn)
                    .map_err(crate::repo::db_err)?;
                Ok(ScanProgress { scanned, total })
            })
            .await
    }
}
/// The files the editions hold, for the storage sweep (SKADI-T-0773).
pub struct MovieStorageSource {
    store: Store,
}

impl MovieStorageSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl StorageSource for MovieStorageSource {
    fn name(&self) -> &'static str {
        "movies"
    }

    fn kind(&self) -> skadi_core::MediaKind {
        skadi_core::MediaKind::Movie
    }

    async fn files(&self) -> Result<Vec<StorageItem>> {
        self.store
            .with_conn(move |conn| {
                let rows: Vec<(String, Option<String>)> = movie_editions::table
                    .filter(movie_editions::file_path.is_not_null())
                    .select((movie_editions::id, movie_editions::file_path))
                    .order(movie_editions::id.asc())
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
                    clear_gone_edition(conn, &id, &paths, unmonitor)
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

/// Status, file, film id, film monitored, title, year and edition name.
type EditionFacts = (
    String,
    Option<String>,
    String,
    bool,
    String,
    Option<i32>,
    String,
);

/// The library check's clear of one film edition (SKADI-T-0792): Missing, and
/// no file, quality, score or media info. Only while the row names one of
/// `paths`. A film is monitored as a whole: with `unmonitor`, the film is
/// unmonitored only when no edition of it has a file left.
fn clear_gone_edition(
    conn: &mut skadi_store::DualConnection,
    id: &str,
    paths: &[String],
    unmonitor: bool,
) -> diesel::QueryResult<Option<ClearedItem>> {
    use diesel_dualdb::types::{Json, Timestamp};
    let row: Option<EditionFacts> = movie_editions::table
        .inner_join(movies::table)
        .inner_join(edition_kinds::table)
        .filter(movie_editions::id.eq(id))
        .select((
            movie_editions::status_kind,
            movie_editions::file_path,
            movies::id,
            movies::monitored,
            movies::title,
            movies::year,
            edition_kinds::name,
        ))
        .first(conn)
        .optional()?;
    let Some((old_status, Some(old_path), movie_id, monitored, title, year, edition)) = row else {
        return Ok(None);
    };
    if !paths.contains(&old_path) {
        return Ok(None);
    }
    let changed = diesel::update(
        movie_editions::table
            .filter(movie_editions::id.eq(id))
            .filter(movie_editions::file_path.eq(&old_path)),
    )
    .set((
        movie_editions::status_json.eq(Json(skadi_core::AcquisitionStatus::Missing)),
        movie_editions::status_kind.eq("Missing"),
        movie_editions::file_path.eq(None::<String>),
        movie_editions::quality_id.eq(None::<String>),
        movie_editions::format_score.eq(0),
        movie_editions::media_info.eq(None::<String>),
        movie_editions::updated_at.eq(Timestamp(chrono::Utc::now())),
    ))
    .execute(conn)?;
    if changed == 0 {
        return Ok(None);
    }
    // The film stays monitored while another of its editions still has a
    // file; it is unmonitored only when none is left.
    let others_with_file: i64 = movie_editions::table
        .filter(movie_editions::movie_id.eq(&movie_id))
        .filter(movie_editions::file_path.is_not_null())
        .count()
        .get_result(conn)?;
    let unmonitored = unmonitor && monitored && others_with_file == 0;
    if unmonitored {
        diesel::update(movies::table.filter(movies::id.eq(&movie_id)))
            .set(movies::monitored.eq(false))
            .execute(conn)?;
    }
    let year = year.map(|y| format!(" ({y})")).unwrap_or_default();
    Ok(Some(ClearedItem {
        label: format!("{title}{year}, {edition}"),
        old_path,
        old_status,
        unmonitored,
    }))
}
