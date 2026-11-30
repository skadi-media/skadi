//! Audiobooks as a source of the storage sweep (SKADI-T-0773).
//!
//! A book file records one path. For a folder of parts that is the first
//! part; [`crate::parts::book_parts`] finds the others. The sweep gets one
//! item per part, so a book of many files has one storage row per file.

use async_trait::async_trait;
use diesel::prelude::*;
use skadi_core::{MediaKind, Result};
use skadi_library_scan::storage::{ClearedItem, StorageItem, StorageSource};
use skadi_store::Store;

use crate::schema::{book_editions, books};

/// The files the book files hold.
pub struct BookStorageSource {
    store: Store,
}

impl BookStorageSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl StorageSource for BookStorageSource {
    fn name(&self) -> &'static str {
        "audiobooks"
    }

    fn kind(&self) -> MediaKind {
        MediaKind::Audiobook
    }

    async fn files(&self) -> Result<Vec<StorageItem>> {
        let rows: Vec<(String, Option<String>)> = self
            .store
            .with_conn(move |conn| {
                book_editions::table
                    .filter(book_editions::file_path.is_not_null())
                    .select((book_editions::id, book_editions::file_path))
                    .order(book_editions::id.asc())
                    .load(conn)
                    .map_err(crate::repo::db_err)
            })
            .await?;
        // One folder read per book, on the share: off the async runtime.
        tokio::task::spawn_blocking(move || {
            let mut items = Vec::new();
            for (id, path) in rows {
                let Some(path) = path else { continue };
                // `book_parts` gives the recorded file alone when the folder
                // cannot be read, so a book that is gone still has its item.
                for part in crate::parts::book_parts(std::path::Path::new(&path)) {
                    items.push(StorageItem {
                        acquirable_ref: id.clone(),
                        path: part,
                    });
                }
            }
            items
        })
        .await
        .map_err(|e| skadi_core::AppError::Internal(format!("listing book parts: {e}")))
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

/// The library check's clear of one audiobook edition (SKADI-T-0792): Missing,
/// and no file, quality, score or media info. Only while the row's recorded
/// file is one of `paths`; the check passes every part of the edition, and
/// only when none of them was found.
fn clear_gone_edition(
    conn: &mut skadi_store::DualConnection,
    id: &str,
    paths: &[String],
    unmonitor: bool,
) -> diesel::QueryResult<Option<ClearedItem>> {
    use diesel_dualdb::types::{Json, Timestamp};
    let row: Option<(String, Option<String>, bool, String, String)> = book_editions::table
        .inner_join(books::table)
        .filter(book_editions::id.eq(id))
        .select((
            book_editions::status_kind,
            book_editions::file_path,
            book_editions::monitored,
            books::title,
            book_editions::kind_slug,
        ))
        .first(conn)
        .optional()?;
    let Some((old_status, Some(old_path), monitored, title, kind)) = row else {
        return Ok(None);
    };
    if !paths.contains(&old_path) {
        return Ok(None);
    }
    let changed = diesel::update(
        book_editions::table
            .filter(book_editions::id.eq(id))
            .filter(book_editions::file_path.eq(&old_path)),
    )
    .set((
        book_editions::status_json.eq(Json(skadi_core::AcquisitionStatus::Missing)),
        book_editions::status_kind.eq("Missing"),
        book_editions::file_path.eq(None::<String>),
        book_editions::quality_id.eq(None::<String>),
        book_editions::format_score.eq(0),
        book_editions::media_info.eq(None::<String>),
        book_editions::updated_at.eq(Timestamp(chrono::Utc::now())),
    ))
    .execute(conn)?;
    if changed == 0 {
        return Ok(None);
    }
    let unmonitored = unmonitor && monitored;
    if unmonitored {
        diesel::update(book_editions::table.filter(book_editions::id.eq(id)))
            .set(book_editions::monitored.eq(false))
            .execute(conn)?;
    }
    Ok(Some(ClearedItem {
        label: format!("{title} ({kind})"),
        old_path,
        old_status,
        unmonitored,
    }))
}
