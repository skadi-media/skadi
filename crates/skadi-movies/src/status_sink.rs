//! `MovieStatusSink` — `StatusSink` impl for the movies domain (SKADI-T-0048).
//!
//! Decodes the `AcquirableRef` carried by the hunter back to a
//! `MovieEditionId` and persists the [`AcquisitionStatus`] via `MoviesRepo`.
//! Closes the v0 deferral from T-0030 (which shipped only `InMemoryStatusSink`).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use skadi_core::{AcquisitionStatus, AppError, MovieEditionId, Result};
use skadi_hunter::StatusSink;
use skadi_importer::AcquirableRef;
use skadi_quality::default_definitions;
use skadi_store::{HistoryEntry, HistoryRepo, LibraryFileRepo};

use crate::repo::MoviesRepo;

pub struct MovieStatusSink {
    repo: Arc<dyn MoviesRepo>,
    history: Arc<dyn HistoryRepo>,
    /// Where an imported file's storage facts go (SKADI-T-0773). `None` = not
    /// recorded here; the storage sweep finds the file later.
    storage: Option<Arc<dyn LibraryFileRepo>>,
    /// Where an imported file is queued for a playable sound track
    /// (SKADI-T-0835). `None` = not queued here.
    audio_jobs: Option<Arc<dyn skadi_store::AudioTrackJobRepo>>,
}

impl MovieStatusSink {
    #[must_use]
    pub fn new(repo: Arc<dyn MoviesRepo>, history: Arc<dyn HistoryRepo>) -> Self {
        Self {
            repo,
            history,
            storage: None,
            audio_jobs: None,
        }
    }

    /// Write the storage facts of each imported file (size, links, identity)
    /// when the import is recorded (SKADI-T-0773).
    #[must_use]
    pub fn with_storage(mut self, storage: Arc<dyn LibraryFileRepo>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Queue each imported file whose probe shows a sound track a phone
    /// cannot decode, for the job that adds a playable one (SKADI-T-0835).
    #[must_use]
    pub fn with_audio_track_jobs(mut self, jobs: Arc<dyn skadi_store::AudioTrackJobRepo>) -> Self {
        self.audio_jobs = Some(jobs);
        self
    }

    /// Resolve a movie title for the history label, best-effort.
    async fn title_for(&self, id: MovieEditionId) -> Option<String> {
        let edition = self.repo.get_edition(id).await.ok().flatten()?;
        let movie = self.repo.get_movie(edition.movie_id).await.ok().flatten()?;
        Some(movie.title)
    }
}

/// `(event, detail, reason_code, at)` of one history row.
type HistoryEvent = (&'static str, Option<String>, Option<String>, DateTime<Utc>);

/// Map an acquisition status to a history event, or `None` for the transient
/// states we don't log (Missing/Searching/Downloading/Cutoff). Returns
/// `(event, detail, reason_code, at)` — `reason_code` is the structured failure
/// code for `failed` events (SKADI-T-0200), `None` otherwise.
fn history_event(status: &AcquisitionStatus) -> Option<HistoryEvent> {
    match status {
        AcquisitionStatus::Snatched { at, .. } => Some(("grabbed", None, None, *at)),
        AcquisitionStatus::Imported { quality, at, .. } => {
            let name = default_definitions()
                .into_iter()
                .find(|d| d.id == *quality)
                .map(|d| d.name);
            Some(("imported", name, None, *at))
        }
        AcquisitionStatus::Failed { reason, .. } => Some((
            "failed",
            Some(format!("{reason:?}")),
            Some(reason.code().to_string()),
            Utc::now(),
        )),
        _ => None,
    }
}

impl MovieStatusSink {
    /// Persist `status`, then append its history row. `upgrade` says the
    /// import replaced a held file (SKADI-T-0743).
    async fn write(
        &self,
        acquirable: &AcquirableRef,
        status: AcquisitionStatus,
        upgrade: bool,
    ) -> Result<()> {
        let id = decode(acquirable)?;
        // Compute the history event before `status` is moved into the repo.
        let event = history_event(&status);
        // A resumed run writes the same import again (the trait asks for
        // idempotence): one file gives one row in the new-imports list. An
        // upgrade to the same path and quality is still a new file.
        let replay = !upgrade
            && matches!(status, AcquisitionStatus::Imported { .. })
            && self
                .repo
                .get_edition(id)
                .await?
                .is_some_and(|e| e.status.is_same_import(&status));
        // Repo's `set_edition_status` already does the right thing for both
        // backends: writes status_json + status_kind + updated_at, plus
        // file/quality/format_score on `Imported`. We don't need a second
        // round-trip here.
        let placed = match &status {
            AcquisitionStatus::Imported { file, .. } => Some(file.path.clone()),
            _ => None,
        };
        self.repo.set_edition_status(id, status).await?;
        if let (Some(storage), Some(file)) = (&self.storage, &placed) {
            skadi_library_scan::storage::record_file(
                storage.as_ref(),
                skadi_core::MediaKind::Movie,
                &acquirable.0,
                file,
            )
            .await;
        }

        if let Some(event) = event
            && !replay
        {
            self.record(id, acquirable, event, upgrade).await;
        }
        Ok(())
    }

    /// Append to the persistent acquisition history (best-effort — never fail
    /// the acquire workflow because history recording failed). SKADI-T-0082.
    async fn record(
        &self,
        id: MovieEditionId,
        acquirable: &AcquirableRef,
        (event, detail, reason_code, at): HistoryEvent,
        upgrade: bool,
    ) {
        let label = self
            .title_for(id)
            .await
            .unwrap_or_else(|| "(unknown)".into());
        let entry = HistoryEntry {
            id: Uuid::new_v4().to_string(),
            at,
            kind: "movie".into(),
            acquirable_ref: acquirable.0.clone(),
            label,
            event: event.into(),
            detail,
            reason_code,
            upgrade: upgrade && event == "imported",
        };
        if let Err(e) = self.history.record_history(&entry).await {
            tracing::warn!(error = %e, "failed to record acquisition history");
        }
    }

    /// Append the `imported` row for an edition that library import placed
    /// from an upload (SKADI-T-0743). The status is already persisted by the
    /// commit, so this writes history only.
    pub async fn record_upload(&self, edition: MovieEditionId, status: &AcquisitionStatus) {
        if let Some(event) = history_event(status) {
            let acquirable = AcquirableRef(edition.to_string());
            self.record(edition, &acquirable, event, false).await;
        }
    }
}

#[async_trait]
impl StatusSink for MovieStatusSink {
    async fn set_status(
        &self,
        acquirable: &AcquirableRef,
        status: AcquisitionStatus,
    ) -> Result<()> {
        self.write(acquirable, status, false).await
    }

    async fn set_imported(
        &self,
        acquirable: &AcquirableRef,
        status: AcquisitionStatus,
        upgrade: bool,
    ) -> Result<()> {
        self.write(acquirable, status, upgrade).await
    }

    async fn get_status(&self, acquirable: &AcquirableRef) -> Result<Option<AcquisitionStatus>> {
        let id = decode(acquirable)?;
        Ok(self.repo.get_edition(id).await?.map(|e| e.status))
    }

    async fn set_media_info(
        &self,
        acquirable: &AcquirableRef,
        media_info: skadi_core::MediaInfo,
    ) -> Result<()> {
        let id = decode(acquirable)?;
        if let Some(mut edition) = self.repo.get_edition(id).await? {
            edition.media_info = Some(media_info.clone());
            self.repo.upsert_edition(&edition).await?;
            if let Some(jobs) = &self.audio_jobs {
                skadi_api::audio_track::queue_if_needed(
                    jobs.as_ref(),
                    skadi_core::MediaKind::Movie,
                    &acquirable.0,
                    &media_info,
                )
                .await;
            }
        }
        Ok(())
    }
}

fn decode(r: &AcquirableRef) -> Result<MovieEditionId> {
    Uuid::parse_str(&r.0)
        .map(MovieEditionId::from)
        .map_err(|e| AppError::Validation(format!("invalid movie AcquirableRef: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use diesel::connection::Connection;
    use diesel::sqlite::SqliteConnection;
    use diesel_migrations::MigrationHarness;
    use skadi_core::{
        AcquisitionStatus, EditionKindId, ExternalIds, FailureReason, FileRef, ProfileId,
        QualityId, RootFolder, TmdbId,
    };
    use skadi_store::{HistoryRepo, Store};

    use crate::edition::MovieEdition;
    use crate::movie::Movie;
    use crate::repo::MoviesRepo;
    use crate::{SQLITE_MIGRATIONS, THEATRICAL_KIND_ID};

    async fn fresh_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skadi.db");
        let url = format!("sqlite://{}", path.display());
        let s = Store::connect(&url).unwrap();
        s.run_migrations().await.unwrap();
        drop(s);
        let mut conn = SqliteConnection::establish(&path.display().to_string()).unwrap();
        conn.run_pending_migrations(SQLITE_MIGRATIONS).unwrap();
        (dir, Store::connect(&url).unwrap())
    }

    async fn seed_movie_with_edition(store: &Store) -> MovieEdition {
        let movie = Movie {
            content_rating: None,
            original_language: None,
            genres: Vec::new(),
            id: skadi_core::MovieId::new(),
            external_ids: ExternalIds {
                tmdb: Some(TmdbId(603)),
                ..Default::default()
            },
            title: "The Matrix".into(),
            original_title: None,
            year: Some(1999),
            overview: None,
            runtime_minutes: None,
            poster_url: None,
            backdrop_url: None,
            collection: None,
            monitored: true,
            profile: ProfileId::new(),
            root_folder: RootFolder::new("/movies"),
            added_at: Utc::now(),
            last_metadata_refresh: None,
            editions: Vec::new(),
        };
        store.upsert_movie(&movie).await.unwrap();
        let edition = MovieEdition::missing(movie.id, EditionKindId::from(THEATRICAL_KIND_ID));
        store.upsert_edition(&edition).await.unwrap();
        edition
    }

    #[tokio::test]
    async fn set_then_get_round_trips_every_variant() {
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let s = Arc::new(store);
        let sink = MovieStatusSink::new(s.clone(), s);
        let aref = edition.acquirable_ref();

        for status in [
            AcquisitionStatus::Searching {
                since: Utc::now(),
                attempts: 1,
            },
            AcquisitionStatus::Cutoff,
            AcquisitionStatus::Failed {
                reason: FailureReason::NoSuitableRelease,
                retry_at: None,
                attempts: 0,
                searched_for: None,
            },
        ] {
            sink.set_status(&aref, status.clone()).await.unwrap();
            let got = sink.get_status(&aref).await.unwrap().unwrap();
            assert_eq!(
                std::mem::discriminant(&got),
                std::mem::discriminant(&status),
                "variant round-trip for {status:?}"
            );
        }
    }

    #[tokio::test]
    async fn imported_status_writes_file_quality_and_score_columns() {
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let store_arc = Arc::new(store);
        let sink = MovieStatusSink::new(store_arc.clone(), store_arc.clone());

        let qid = QualityId::new();
        sink.set_status(
            &edition.acquirable_ref(),
            AcquisitionStatus::Imported {
                file: FileRef {
                    path: "/movies/The Matrix (1999)/The Matrix (1999).mkv".into(),
                },
                quality: qid,
                score: 17,
                at: Utc::now(),
            },
        )
        .await
        .unwrap();

        let row = store_arc.get_edition(edition.id).await.unwrap().unwrap();
        assert!(matches!(row.status, AcquisitionStatus::Imported { .. }));
        assert!(row.file.is_some());
        assert_eq!(row.quality, Some(qid));
        assert_eq!(row.format_score, 17);
    }

    /// An import writes the file's storage row at once, and the sweep's
    /// source lists the same file under the same ref (SKADI-T-0773).
    #[tokio::test]
    async fn an_import_writes_the_storage_row_of_its_file() {
        use skadi_library_scan::storage::StorageSource as _;
        use skadi_store::LibraryFileRepo as _;

        let (dir, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let path = dir.path().join("The Matrix (1999).mkv");
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let store_arc = Arc::new(store.clone());
        let sink = MovieStatusSink::new(store_arc.clone(), store_arc.clone())
            .with_storage(store_arc.clone());

        sink.set_status(
            &edition.acquirable_ref(),
            AcquisitionStatus::Imported {
                file: FileRef { path: path.clone() },
                quality: QualityId::new(),
                score: 0,
                at: Utc::now(),
            },
        )
        .await
        .unwrap();

        let row = store
            .library_file_by_path(&path.to_string_lossy())
            .await
            .unwrap()
            .expect("the storage row");
        assert_eq!(row.kind, "movie");
        assert_eq!(row.acquirable_ref, edition.acquirable_ref().0);
        assert_eq!(row.size_bytes, 4096);

        let items = crate::scan::MovieStorageSource::new(store)
            .files()
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, path);
        assert_eq!(items[0].acquirable_ref, row.acquirable_ref);
    }

    /// An import whose probe shows DTS is queued for the playable sound
    /// track; one that every phone plays is not (SKADI-T-0835).
    #[tokio::test]
    async fn an_import_with_a_dts_track_is_queued_for_a_playable_one() {
        use skadi_store::{AudioTrackJobRepo, AudioTrackJobState};
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let store_arc = Arc::new(store);
        let sink = MovieStatusSink::new(store_arc.clone(), store_arc.clone())
            .with_audio_track_jobs(store_arc.clone());
        let info = |codec: &str| skadi_core::MediaInfo {
            audio: Some(skadi_core::AudioInfo {
                codec: Some(codec.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let aref = edition.acquirable_ref();

        sink.set_media_info(&aref, info("ac3")).await.unwrap();
        assert!(store_arc.audio_track_job(&aref.0).await.unwrap().is_none());

        sink.set_media_info(&aref, info("dts")).await.unwrap();
        let job = store_arc.audio_track_job(&aref.0).await.unwrap().unwrap();
        assert_eq!(
            (job.kind.as_str(), job.state),
            ("movie", AudioTrackJobState::Queued)
        );

        // The source the worker uses finds that edition's file, or none.
        use skadi_api::audio_track::AudioTrackSource as _;
        let source = crate::audio_track::MovieAudioTrackSource::new((*store_arc).clone());
        let located = source.locate(&aref.0).await.unwrap();
        assert_eq!(
            located.map(|l| l.path),
            edition.file.clone().map(|f| f.path)
        );
        source
            .store_media_info(&aref.0, info("eac3"))
            .await
            .unwrap();
        let row = store_arc.get_edition(edition.id).await.unwrap().unwrap();
        assert_eq!(row.media_info, Some(info("eac3")));
        assert!(
            source
                .locate("00000000-0000-0000-0000-000000000000")
                .await
                .unwrap()
                .is_none()
        );

        // The admin's pass (SKADI-T-0836) offers an imported MKV whose first
        // sound track a phone cannot decode, and no other file.
        let movie = edition.movie_id.to_string();
        let offered = async || {
            let all = source.candidates(None).await.unwrap();
            let own = source.candidates(Some(&movie)).await.unwrap();
            assert_eq!(all, own);
            assert!(source.candidates(Some("another")).await.unwrap().is_empty());
            all
        };
        assert!(offered().await.is_empty(), "no file, and eac3");
        let place = |path: &str, codec: &str| {
            let mut e = edition.clone();
            e.file = Some(FileRef { path: path.into() });
            let mut i = info(codec);
            i.size_bytes = Some(18 << 30);
            e.media_info = Some(i);
            e
        };
        store_arc
            .upsert_edition(&place("/lib/film/film.MKV", "dts"))
            .await
            .unwrap();
        let list = offered().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].acquirable_ref, aref.0);
        assert_eq!(list[0].size_bytes, 18 << 30);
        store_arc
            .upsert_edition(&place("/lib/film/film.mkv", "ac3"))
            .await
            .unwrap();
        assert!(offered().await.is_empty(), "a phone decodes ac3");
        store_arc
            .upsert_edition(&place("/lib/film/film.m2ts", "dts"))
            .await
            .unwrap();
        assert!(offered().await.is_empty(), "not MKV or MP4");
    }

    #[tokio::test]
    async fn set_media_info_persists_probed_streams_on_the_edition() {
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let store_arc = Arc::new(store);
        let sink = MovieStatusSink::new(store_arc.clone(), store_arc.clone());

        let info = skadi_core::MediaInfo {
            duration_secs: Some(8160),
            video: Some(skadi_core::VideoInfo {
                width: 1920,
                height: 1080,
                codec: Some("h264".into()),
                profile: None,
                dynamic_range: None,
            }),
            audio: Some(skadi_core::AudioInfo {
                codec: Some("aac".into()),
                channels: Some(2),
                bitrate_kbps: None,
                sample_rate_hz: Some(48000),
                ..Default::default()
            }),
            ..Default::default()
        };
        sink.set_media_info(&edition.acquirable_ref(), info.clone())
            .await
            .unwrap();

        let row = store_arc.get_edition(edition.id).await.unwrap().unwrap();
        assert_eq!(
            row.media_info.as_ref(),
            Some(&info),
            "round-trips via JSON column"
        );
        assert_eq!(
            row.media_info.unwrap().video.unwrap().resolution_tier(),
            "1080p"
        );
    }

    #[tokio::test]
    async fn idempotent_overwrite_is_a_noop_at_the_data_level() {
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let s = Arc::new(store);
        let sink = MovieStatusSink::new(s.clone(), s);
        let aref = edition.acquirable_ref();
        let status = AcquisitionStatus::Cutoff;
        sink.set_status(&aref, status.clone()).await.unwrap();
        sink.set_status(&aref, status.clone()).await.unwrap();
        let again = sink.get_status(&aref).await.unwrap().unwrap();
        assert!(matches!(again, AcquisitionStatus::Cutoff));
    }

    #[tokio::test]
    async fn records_history_on_meaningful_transitions_only() {
        let (_d, store) = fresh_store().await;
        let edition = seed_movie_with_edition(&store).await;
        let s = Arc::new(store);
        let sink = MovieStatusSink::new(s.clone(), s.clone());
        let aref = edition.acquirable_ref();

        // Searching is transient — recorded as nothing.
        sink.set_status(
            &aref,
            AcquisitionStatus::Searching {
                since: Utc::now(),
                attempts: 1,
            },
        )
        .await
        .unwrap();
        assert!(s.list_history(10, 0).await.unwrap().is_empty());

        // Imported records one row, labelled with the movie title.
        sink.set_status(
            &aref,
            AcquisitionStatus::Imported {
                file: FileRef {
                    path: "/movies/x.mkv".into(),
                },
                quality: QualityId::new(),
                score: 0,
                at: Utc::now(),
            },
        )
        .await
        .unwrap();
        let hist = s.list_history(10, 0).await.unwrap();
        assert_eq!(hist.len(), 1, "only the Imported transition recorded");
        assert_eq!(hist[0].event, "imported");
        assert_eq!(hist[0].kind, "movie");
        assert!(
            !hist[0].label.is_empty() && hist[0].label != "(unknown)",
            "label resolved to the movie title, got {:?}",
            hist[0].label
        );
    }

    #[tokio::test]
    async fn malformed_acquirable_ref_returns_validation_error() {
        let (_d, store) = fresh_store().await;
        let s = Arc::new(store);
        let sink = MovieStatusSink::new(s.clone(), s);
        let bad = AcquirableRef("not-a-uuid".into());
        let err = sink
            .set_status(&bad, AcquisitionStatus::Cutoff)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
        let err2 = sink.get_status(&bad).await.unwrap_err();
        assert!(matches!(err2, AppError::Validation(_)));
    }

    /// A store with the movies schema for the library check tests: SQLite, or
    /// Postgres when `SKADI_TEST_DATABASE_URL` is set.
    async fn check_db() -> (skadi_testsupport::TestDb, tempfile::TempDir) {
        let db =
            skadi_testsupport::TestDb::new(crate::SQLITE_MIGRATIONS, crate::POSTGRES_MIGRATIONS)
                .await;
        (db, tempfile::tempdir().unwrap())
    }

    async fn imported(store: &Store, edition: &MovieEdition, path: &std::path::Path) {
        let s = Arc::new(store.clone());
        let sink = MovieStatusSink::new(s.clone(), s);
        let aref = edition.acquirable_ref();
        sink.set_status(
            &aref,
            AcquisitionStatus::Imported {
                file: FileRef {
                    path: path.to_path_buf(),
                },
                quality: QualityId::new(),
                score: 12,
                at: Utc::now(),
            },
        )
        .await
        .unwrap();
        sink.set_media_info(&aref, skadi_core::MediaInfo::default())
            .await
            .unwrap();
    }

    /// The library check's clear of a film edition (SKADI-T-0792): Missing,
    /// with file, quality, score and media info cleared, and the film
    /// unmonitored when it has no other edition with a file. A row that names
    /// another file is not touched.
    #[tokio::test]
    async fn the_library_check_clears_a_gone_edition_and_unmonitors_the_film() {
        use skadi_library_scan::storage::StorageSource as _;

        let (db, dir) = check_db().await;
        let store = db.store.clone();
        let edition = seed_movie_with_edition(&store).await;
        let path = dir.path().join("The Matrix (1999).mkv");
        imported(&store, &edition, &path).await;
        let aref = edition.acquirable_ref();
        let source = crate::scan::MovieStorageSource::new(store.clone());

        // Another path: the row names a new file now, so nothing changes.
        let other = dir.path().join("old.mkv");
        assert_eq!(
            source.clear_gone(&aref.0, &[other], true).await.unwrap(),
            None
        );
        let row = store.get_edition(edition.id).await.unwrap().unwrap();
        assert!(matches!(row.status, AcquisitionStatus::Imported { .. }));

        let cleared = source
            .clear_gone(&aref.0, std::slice::from_ref(&path), true)
            .await
            .unwrap()
            .expect("cleared");
        assert_eq!(cleared.old_path, path.to_string_lossy());
        assert_eq!(cleared.old_status, "Imported");
        assert!(cleared.unmonitored);
        assert!(
            cleared.label.starts_with("The Matrix (1999), "),
            "{}",
            cleared.label
        );

        let row = store.get_edition(edition.id).await.unwrap().unwrap();
        assert!(matches!(row.status, AcquisitionStatus::Missing));
        assert_eq!(row.file, None);
        assert_eq!(row.quality, None);
        assert_eq!(row.format_score, 0);
        assert_eq!(row.media_info, None);
        let movie = store.get_movie(edition.movie_id).await.unwrap().unwrap();
        assert!(!movie.monitored);
        // The files of the sweep no longer hold it.
        assert!(source.files().await.unwrap().is_empty());
        // A second clear finds nothing to do.
        assert_eq!(
            source.clear_gone(&aref.0, &[path], true).await.unwrap(),
            None
        );
    }

    /// Dylan, 2026-11-29 (note n-1 on COLLIERY-I-0693): a film stays monitored
    /// while any of its editions still has a file.
    #[tokio::test]
    async fn a_film_stays_monitored_until_no_edition_has_a_file() {
        use skadi_library_scan::storage::StorageSource as _;

        let (db, dir) = check_db().await;
        let store = db.store.clone();
        let theatrical = seed_movie_with_edition(&store).await;
        let extended = MovieEdition::missing(
            theatrical.movie_id,
            EditionKindId::from(uuid::uuid!("00000000-0000-0000-0000-000000000002")),
        );
        store.upsert_edition(&extended).await.unwrap();
        let a = dir.path().join("theatrical.mkv");
        let b = dir.path().join("extended.mkv");
        imported(&store, &theatrical, &a).await;
        imported(&store, &extended, &b).await;
        let source = crate::scan::MovieStorageSource::new(store.clone());

        let first = source
            .clear_gone(&theatrical.acquirable_ref().0, &[a], true)
            .await
            .unwrap()
            .expect("cleared");
        assert!(!first.unmonitored, "the other edition still has a file");
        let movie = store.get_movie(theatrical.movie_id).await.unwrap().unwrap();
        assert!(movie.monitored);

        let second = source
            .clear_gone(&extended.acquirable_ref().0, &[b], true)
            .await
            .unwrap()
            .expect("cleared");
        assert!(second.unmonitored, "no edition has a file left");
        let movie = store.get_movie(theatrical.movie_id).await.unwrap().unwrap();
        assert!(!movie.monitored);
    }

    #[tokio::test]
    async fn the_library_check_keeps_the_film_monitored_when_asked() {
        use skadi_library_scan::storage::StorageSource as _;

        let (db, dir) = check_db().await;
        let store = db.store.clone();
        let edition = seed_movie_with_edition(&store).await;
        let path = dir.path().join("a.mkv");
        imported(&store, &edition, &path).await;
        let cleared = crate::scan::MovieStorageSource::new(store.clone())
            .clear_gone(&edition.acquirable_ref().0, &[path], false)
            .await
            .unwrap()
            .unwrap();
        assert!(!cleared.unmonitored);
        let movie = store.get_movie(edition.movie_id).await.unwrap().unwrap();
        assert!(movie.monitored);
    }
}
