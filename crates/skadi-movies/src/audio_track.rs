//! Films as a source of the playable sound track job (SKADI-T-0835,
//! SKADI-A-0007). See [`skadi_api::audio_track`] for what the job does.

use async_trait::async_trait;
use skadi_api::audio_track::{AudioTrackSource, Located};
use skadi_core::{MediaInfo, MediaKind, Result};
use skadi_importer::AcquirableRef;
use skadi_store::Store;

use crate::repo::MoviesRepo;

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

    async fn store_media_info(&self, acquirable_ref: &str, info: MediaInfo) -> Result<()> {
        let aref = AcquirableRef(acquirable_ref.to_string());
        if let Some(mut edition) = self.store.get_edition_by_ref(&aref).await? {
            edition.media_info = Some(info);
            self.store.upsert_edition(&edition).await?;
        }
        Ok(())
    }
}
