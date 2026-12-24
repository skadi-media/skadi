//! Episodes as a source of the playable sound track job (SKADI-T-0835,
//! SKADI-A-0007). See [`skadi_api::audio_track`] for what the job does.

use async_trait::async_trait;
use skadi_api::audio_track::{AudioTrackSource, Located};
use skadi_core::{MediaInfo, MediaKind, Result};
use skadi_importer::AcquirableRef;
use skadi_store::Store;

use crate::repo::TvRepo;

/// Finds the file of an episode, and stores its media info.
pub struct EpisodeAudioTrackSource {
    store: Store,
}

impl EpisodeAudioTrackSource {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl AudioTrackSource for EpisodeAudioTrackSource {
    fn kind(&self) -> MediaKind {
        MediaKind::Series
    }

    async fn locate(&self, acquirable_ref: &str) -> Result<Option<Located>> {
        let aref = AcquirableRef(acquirable_ref.to_string());
        let Some(episode) = self.store.get_episode_by_ref(&aref).await? else {
            return Ok(None);
        };
        let Some(file) = episode.file else {
            return Ok(None);
        };
        let show = self
            .store
            .get_series(episode.series_id)
            .await?
            .map_or_else(|| "an episode".to_string(), |s| s.title);
        Ok(Some(Located {
            path: file.path,
            title: format!("{show} S{:02}E{:02}", episode.season, episode.number),
        }))
    }

    async fn store_media_info(&self, acquirable_ref: &str, info: MediaInfo) -> Result<()> {
        let aref = AcquirableRef(acquirable_ref.to_string());
        if let Some(mut episode) = self.store.get_episode_by_ref(&aref).await? {
            episode.media_info = Some(info);
            self.store.upsert_episode(&episode).await?;
        }
        Ok(())
    }
}
