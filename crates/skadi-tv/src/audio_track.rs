//! Episodes as a source of the playable sound track job (SKADI-T-0835,
//! SKADI-A-0007). See [`skadi_api::audio_track`] for what the job does.

use async_trait::async_trait;
use diesel::prelude::*;
use skadi_api::audio_track::{AudioTrackSource, Candidate, Located, is_candidate};
use skadi_core::{MediaInfo, MediaKind, Result};
use skadi_importer::AcquirableRef;
use skadi_store::Store;

use crate::repo::TvRepo;
use crate::schema::episodes;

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

    async fn candidates(&self, parent: Option<&str>) -> Result<Vec<Candidate>> {
        let parent = parent.map(String::from);
        self.store
            .with_conn(move |conn| {
                let mut q = episodes::table
                    .filter(episodes::file_path.is_not_null())
                    .filter(episodes::media_info.is_not_null())
                    .select((episodes::id, episodes::file_path, episodes::media_info))
                    .order(episodes::id.asc())
                    .into_boxed();
                if let Some(series) = parent {
                    q = q.filter(episodes::series_id.eq(series));
                }
                let rows: Vec<(String, Option<String>, Option<String>)> =
                    q.load(conn).map_err(crate::repo::db_err)?;
                // A file that holds two episodes is one file: the first
                // episode stands for it.
                let mut seen = std::collections::HashSet::new();
                Ok(rows
                    .into_iter()
                    .filter_map(|(id, path, info)| {
                        let path = path?;
                        let c = candidate(id, &path, &info?)?;
                        seen.insert(path).then_some(c)
                    })
                    .collect())
            })
            .await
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

/// A row as a candidate, when its stored media info says it may need the
/// track. A row whose media info does not parse is not one.
fn candidate(id: String, path: &str, info: &str) -> Option<Candidate> {
    let info: MediaInfo = serde_json::from_str(info).ok()?;
    is_candidate(&info, std::path::Path::new(path)).then(|| Candidate {
        acquirable_ref: id,
        size_bytes: info.size_bytes.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::episode::Episode;
    use crate::series::Series;
    use chrono::Utc;
    use skadi_core::{
        AcquisitionStatus, AudioInfo, ExternalIds, FileRef, ProfileId, QualityId, RootFolder,
        TvdbId,
    };
    use skadi_hunter::StatusSink as _;
    use skadi_store::{AudioTrackJobRepo, AudioTrackJobState};
    use skadi_testsupport::TestDb;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn info(codec: &str) -> MediaInfo {
        MediaInfo {
            audio: Some(AudioInfo {
                codec: Some(codec.into()),
                ..Default::default()
            }),
            size_bytes: Some(4 << 30),
            ..Default::default()
        }
    }

    /// An imported episode with a DTS track is queued, found by the worker's
    /// source, and offered to the admin's pass: one time for a file that
    /// holds two episodes (SKADI-T-0835, SKADI-T-0836).
    #[tokio::test]
    async fn a_dts_episode_is_queued_located_and_offered_one_time_per_file() {
        let db = TestDb::new(crate::SQLITE_MIGRATIONS, crate::POSTGRES_MIGRATIONS).await;
        let store: Store = db.store.clone();
        let series = Series::new(
            ExternalIds {
                tvdb: Some(TvdbId(121_361)),
                ..Default::default()
            },
            "Robin's Show",
            ProfileId::new(),
            RootFolder::new("/tv"),
        );
        store.upsert_series(&series).await.unwrap();
        let sink = crate::EpisodeStatusSink::new(Arc::new(store.clone()), Arc::new(store.clone()))
            .with_audio_track_jobs(Arc::new(store.clone()));
        let source = EpisodeAudioTrackSource::new(store.clone());

        // Episodes 1 and 2 are one file; episode 3 plays on a phone.
        let mut refs = Vec::new();
        for (number, path, codec) in [
            (1, "/tv/show/s01e01-e02.mkv", "dts"),
            (2, "/tv/show/s01e01-e02.mkv", "dts"),
            (3, "/tv/show/s01e03.mkv", "eac3"),
        ] {
            let episode = Episode::missing(series.id, 1, number);
            store.upsert_episode(&episode).await.unwrap();
            let r = episode.acquirable_ref();
            sink.set_status(
                &r,
                AcquisitionStatus::Imported {
                    file: FileRef {
                        path: PathBuf::from(path),
                    },
                    quality: QualityId::new(),
                    score: 0,
                    at: Utc::now(),
                },
            )
            .await
            .unwrap();
            sink.set_media_info(&r, info(codec)).await.unwrap();
            refs.push(r.0);
        }

        let job = store.audio_track_job(&refs[0]).await.unwrap().unwrap();
        assert_eq!(
            (job.kind.as_str(), job.state),
            ("series", AudioTrackJobState::Queued)
        );
        assert!(store.audio_track_job(&refs[2]).await.unwrap().is_none());

        let located = source.locate(&refs[0]).await.unwrap().unwrap();
        assert_eq!(located.path, PathBuf::from("/tv/show/s01e01-e02.mkv"));
        assert_eq!(located.title, "Robin's Show S01E01");
        assert!(source.locate(&refs[2]).await.unwrap().is_some());

        let offered = source.candidates(None).await.unwrap();
        assert_eq!(offered.len(), 1, "{offered:?}");
        assert!(refs[..2].contains(&offered[0].acquirable_ref));
        assert_eq!(offered[0].size_bytes, 4 << 30);
        let own = source
            .candidates(Some(&series.id.to_string()))
            .await
            .unwrap();
        assert_eq!(own, offered);
        assert!(source.candidates(Some("another")).await.unwrap().is_empty());

        source
            .store_media_info(&refs[0], info("ac3"))
            .await
            .unwrap();
        let after = source.candidates(None).await.unwrap();
        assert_eq!(
            after.len(),
            1,
            "the second episode of the file still says dts"
        );
        assert_eq!(after[0].acquirable_ref, refs[1]);
    }
}
