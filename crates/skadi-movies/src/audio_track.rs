//! Films as a source of the playable sound track job (SKADI-T-0835,
//! SKADI-A-0007). See [`skadi_api::audio_track`] for what the job does.

use async_trait::async_trait;
use diesel::prelude::*;
use skadi_api::audio_track::{AudioTrackSource, Candidate, Located, is_candidate};
use skadi_core::{MediaInfo, MediaKind, Result};
use skadi_importer::AcquirableRef;
use skadi_store::Store;

use crate::repo::MoviesRepo;
use crate::schema::movie_editions;

/// Finds the file of an edition, and stores its media info.
pub struct MovieAudioTrackSource {
    store: Store,
}

impl MovieAudioTrackSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl AudioTrackSource for MovieAudioTrackSource {
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }

    async fn locate(&self, acquirable_ref: &str) -> Result<Option<Located>> {
        let aref = AcquirableRef(acquirable_ref.to_string());
        let Some(edition) = self.store.get_edition_by_ref(&aref).await? else {
            return Ok(None);
        };
        let Some(file) = edition.file else {
            return Ok(None);
        };
        let title = match self.store.get_movie(edition.movie_id).await? {
            Some(m) => match m.year {
                Some(y) => format!("{} ({y})", m.title),
                None => m.title,
            },
            None => "a film".to_string(),
        };
        Ok(Some(Located {
            path: file.path,
            title,
        }))
    }

    async fn candidates(&self, parent: Option<&str>) -> Result<Vec<Candidate>> {
        let parent = parent.map(String::from);
        self.store
            .with_conn(move |conn| {
                let mut q = movie_editions::table
                    .filter(movie_editions::file_path.is_not_null())
                    .filter(movie_editions::media_info.is_not_null())
                    .select((
                        movie_editions::id,
                        movie_editions::file_path,
                        movie_editions::media_info,
                    ))
                    .order(movie_editions::id.asc())
                    .into_boxed();
                if let Some(movie) = parent {
                    q = q.filter(movie_editions::movie_id.eq(movie));
                }
                let rows: Vec<(String, Option<String>, Option<String>)> =
                    q.load(conn).map_err(crate::repo::db_err)?;
                Ok(rows
                    .into_iter()
                    .filter_map(|(id, path, info)| candidate(id, path?, &info?))
                    .collect())
            })
            .await
    }

    async fn store_media_info(&self, acquirable_ref: &str, info: MediaInfo) -> Result<()> {
        let aref = AcquirableRef(acquirable_ref.to_string());
        if let Some(mut edition) = self.store.get_edition_by_ref(&aref).await? {
            edition.media_info = Some(info);
            self.store.upsert_edition(&edition).await?;
        }
        Ok(())
    }
}

/// A row as a candidate, when its stored media info says it may need the
/// track. A row whose media info does not parse is not one.
fn candidate(id: String, path: String, info: &str) -> Option<Candidate> {
    let info: MediaInfo = serde_json::from_str(info).ok()?;
    is_candidate(&info, std::path::Path::new(&path)).then(|| Candidate {
        acquirable_ref: id,
        size_bytes: info.size_bytes.unwrap_or(0),
    })
}
