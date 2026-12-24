//! Test-only daemon for the Playwright web E2E (SKADI-T-0120).
//!
//! Boots `skadi-api` exactly as the real daemon does, but installs MOCK hunter
//! services (a one-shot indexer + an immediate downloader + a fake TMDB) so the
//! whole add → search → grab → import flow runs deterministically offline. With
//! `--features embed-ui` it serves the real built UI at `/`, which Playwright
//! drives in a headless browser. Env:
//! - `SKADI_E2E_PORT`    (default 8191)
//! - `SKADI_E2E_WORKDIR` (default /tmp/skadi-e2e) — DB + library + the fixture
//!   `.mkv` the immediate-downloader "completes"; the spec points a root folder
//!   at `<workdir>/library`.

mod catalog;
mod mocks;

use std::path::PathBuf;
use std::sync::Arc;

use diesel::connection::Connection;
use diesel::sqlite::SqliteConnection;
use diesel_migrations::MigrationHarness;

use std::time::Duration;

use skadi_api::{AppState, Config, DomainDescriptor, HttpModule, LibraryProvider};
use skadi_audiobooks::{
    AudiobookStatusSink, AudiobooksHttp, AudiobooksModule, AudiobooksRepo,
    default_audiobook_profile,
};
use skadi_core::{DownloaderId, IndexerId, MediaKind, NotifierId, ProfileId};
use skadi_http::HttpClient;
use skadi_hunter::services::{AudiobookScoring, ScoringConfig};
use skadi_hunter::{
    HunterServices, ImporterFactory, build_runner_for, cloacina_target_for, set_services,
};
use skadi_indexers::{Release, ReleaseFetch};
use skadi_metadata::{AudnexusProvider, MetadataProvider};
use skadi_movies::{
    MovieStatusSink, MoviesHttp, MoviesLibrary, MoviesModule, MoviesRepo, SQLITE_MIGRATIONS,
    SharedHunterDeps,
};
use skadi_quality::audiobook::default_audiobook_definitions;
use skadi_quality::{QualityProfile, default_definitions, parse, parse_audiobook};
use skadi_store::Store;

use mocks::{
    AudiobookImporterFactoryForTest, FakeSeries, FakeTmdb, ImmediateDownloader,
    MovieImporterFactoryForTest, NoopNotifier, OneShotIndexer, default_importer_noop,
    spawn_fake_audnexus,
};

#[tokio::main]
async fn main() {
    let _ = tracing_subscriber::fmt().try_init();

    let port: u16 = std::env::var("SKADI_E2E_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8191);
    let workdir = PathBuf::from(
        std::env::var("SKADI_E2E_WORKDIR").unwrap_or_else(|_| "/tmp/skadi-e2e".into()),
    );
    std::fs::create_dir_all(&workdir).expect("create workdir");
    // The catalog's posters come from an image server of the harness's own
    // (SKADI-T-0829).
    let _ = catalog::POSTER_BASE.set(mocks::spawn_posters().await);

    // Fixture file the immediate-downloader reports complete. Padded past the
    // matcher's ~50 MB "is this a sample?" threshold so it imports.
    let title = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    let src = workdir.join(format!("{title}.mkv"));
    std::fs::write(&src, vec![0u8; 52 * 1024 * 1024]).expect("write fixture mkv");
    let library = workdir.join("library");
    std::fs::create_dir_all(&library).expect("create library");

    // Audiobook fixture: a small `.m4b` the immediate-downloader "completes". The
    // audiobook matcher has no sample-size threshold, so a tiny file imports.
    let ab_title = "Andy Weir - Project Hail Mary (2021) [M4B 128kbps]";
    let ab_src = workdir.join("Andy Weir - Project Hail Mary.m4b");
    std::fs::write(&ab_src, vec![0u8; 4 * 1024 * 1024]).expect("write fixture m4b");

    let db_path = workdir.join("skadi.db");
    let skadi_url = format!("sqlite://{}", db_path.display());

    // Migrations: skadi-store, then the movies + audiobooks domains' embedded sets.
    let store = Store::connect(&skadi_url).expect("connect store");
    store.run_migrations().await.expect("store migrations");
    drop(store);
    {
        let mut conn =
            SqliteConnection::establish(&db_path.display().to_string()).expect("sqlite connect");
        conn.run_pending_migrations(SQLITE_MIGRATIONS)
            .expect("movies migrations");
        conn.run_pending_migrations(skadi_audiobooks::SQLITE_MIGRATIONS)
            .expect("audiobooks migrations");
        conn.run_pending_migrations(skadi_tv::SQLITE_MIGRATIONS)
            .expect("television migrations");
    }
    let store = Store::connect(&skadi_url).expect("reconnect store");

    // Permissive scoring profile (Bluray-720p + Bluray-1080p, cutoff 1080p).
    let defs = default_definitions();
    let hi = defs.iter().find(|q| q.name == "Bluray-1080p").unwrap().id;
    let lo = defs.iter().find(|q| q.name == "Bluray-720p").unwrap().id;
    let scoring_profile = QualityProfile {
        id: ProfileId::new(),
        name: "e2e".into(),
        allowed: vec![lo, hi],
        cutoff: hi,
        upgrade_allowed: false,
        formats: vec![],
        min_format_score: 0,
    };

    // One SHARED Cloacina runner handed to BOTH domain modules (SKADI-T-0136), so
    // movies (kind=Movie) and audiobooks (kind=Audiobook) dispatch through one
    // runner / `hunter.db` instead of each module building its own (which would
    // collide on the same sibling file).
    let target = cloacina_target_for(&skadi_url).expect("cloacina target");
    let runner = Arc::new(
        build_runner_for(&target)
            .await
            .expect("build shared runner"),
    );

    // Movies module against the shared runner.
    let module = Arc::new(
        MoviesModule::with_runner(
            store.clone(),
            runner.clone(),
            SharedHunterDeps {
                indexers: vec![],
                downloaders: vec![],
                notifiers: vec![],
                scoring: ScoringConfig {
                    definitions: defs.clone(),
                    profile: scoring_profile.clone(),
                    formats: vec![],
                    min_seeders: 0,
                    audiobook: None,
                },
            },
        )
        .await
        .expect("build movies module"),
    );

    // Audiobooks module against the SAME shared runner. The audiobook scoring axis
    // (`audiobook: Some(..)`) + the permissive default audiobook profile.
    let ab_profile = default_audiobook_profile();
    let ab_scoring = ScoringConfig {
        definitions: vec![],
        profile: ab_profile.clone(),
        formats: vec![],
        min_seeders: 0,
        audiobook: Some(AudiobookScoring {
            definitions: default_audiobook_definitions(),
            allow_abridged: false,
        }),
    };
    let ab_module = Arc::new(
        AudiobooksModule::with_runner(
            store.clone(),
            runner.clone(),
            skadi_audiobooks::SharedHunterDeps {
                indexers: vec![],
                downloaders: vec![],
                notifiers: vec![],
                scoring: ab_scoring.clone(),
            },
        )
        .await
        .expect("build audiobooks module"),
    );

    // The playable sound track (SKADI-T-0836): the domains register for the
    // admin's pass as their workers do in the daemon. No worker runs here, so
    // a file that a spec queues stays queued.
    {
        use skadi_api::audio_track::{AudioTrackJobRunner, AudioTrackSource, AudioTrackWorker};
        let sources: [Arc<dyn AudioTrackSource>; 2] = [
            Arc::new(skadi_movies::audio_track::MovieAudioTrackSource::new(
                store.clone(),
            )),
            Arc::new(skadi_tv::audio_track::EpisodeAudioTrackSource::new(
                store.clone(),
            )),
        ];
        for source in sources {
            let _ = AudioTrackWorker::new(
                AudioTrackJobRunner::new(store.clone(), source),
                skadi_api::audio_track::DEFAULT_INTERVAL,
            );
        }
    }

    // Install mock services into the process-global. No supervisor here — it
    // would clobber these with the module's empty-provider services.
    let repo_arc: Arc<dyn MoviesRepo> = Arc::new(store.clone());
    let factory: Arc<dyn ImporterFactory> = Arc::new(MovieImporterFactoryForTest {
        repo: repo_arc.clone(),
    });
    let svc = Arc::new(HunterServices {
        kind: skadi_core::MediaKind::Movie,
        store: store.clone(),
        status: Arc::new(MovieStatusSink::new(
            repo_arc.clone(),
            Arc::new(store.clone()),
        )),
        indexers: vec![Arc::new(OneShotIndexer {
            id: IndexerId::new(),
            kind: MediaKind::Movie,
            release: Release {
                indexer: IndexerId::new(),
                title: title.into(),
                fetch: ReleaseFetch::Magnet("magnet:?xt=urn:btih:abc".into()),
                size: 8_000_000_000,
                published: chrono::Utc::now(),
                seeders: Some(42),
                categories: Vec::new(),
                parsed: parse(title),
            },
        })],
        downloaders: vec![Arc::new(ImmediateDownloader {
            id: DownloaderId::new(),
            completed: vec![src.clone()],
        })],
        importer: default_importer_noop(),
        importer_factory: Some(factory),
        notifiers: vec![Arc::new(NoopNotifier {
            id: NotifierId::new(),
        })],
        scoring: ScoringConfig {
            definitions: defs,
            profile: scoring_profile,
            formats: vec![],
            min_seeders: 0,
            audiobook: None,
        },
    });
    // Mock audiobook services (kind=Audiobook) — coexist with movies in the
    // per-kind registry (SKADI-T-0136): `set_services` keys by `services.kind`.
    let ab_repo: Arc<dyn AudiobooksRepo> = Arc::new(store.clone());
    let ab_factory: Arc<dyn ImporterFactory> = Arc::new(AudiobookImporterFactoryForTest {
        repo: ab_repo.clone(),
    });
    let ab_svc = Arc::new(HunterServices {
        kind: MediaKind::Audiobook,
        store: store.clone(),
        status: Arc::new(AudiobookStatusSink::new(
            ab_repo.clone(),
            Arc::new(store.clone()),
        )),
        indexers: vec![Arc::new(OneShotIndexer {
            id: IndexerId::new(),
            kind: MediaKind::Audiobook,
            release: Release {
                indexer: IndexerId::new(),
                title: ab_title.into(),
                fetch: ReleaseFetch::Magnet("magnet:?xt=urn:btih:def".into()),
                size: 350_000_000,
                published: chrono::Utc::now(),
                seeders: Some(42),
                categories: Vec::new(),
                parsed: parse_audiobook(ab_title),
            },
        })],
        downloaders: vec![Arc::new(ImmediateDownloader {
            id: DownloaderId::new(),
            completed: vec![ab_src.clone()],
        })],
        importer: default_importer_noop(),
        importer_factory: Some(ab_factory),
        notifiers: vec![Arc::new(NoopNotifier {
            id: NotifierId::new(),
        })],
        scoring: ab_scoring,
    });

    // Reset once, then install BOTH kinds' services (keyed by kind, they coexist).
    skadi_hunter::services::reset_services();
    set_services(svc);
    set_services(ab_svc);

    // HTTP surface, exactly as the daemon builds it.
    let provider: Arc<dyn MetadataProvider> = Arc::new(FakeTmdb);
    let movies_http = MoviesHttp::new(module.store(), provider, module.runner());
    let movies_library: Arc<dyn LibraryProvider> = Arc::new(MoviesLibrary::new(module.store()));

    // Audiobooks HTTP: a real `AudnexusProvider` pointed at an in-process mock of
    // the Audnexus API. `AudiobooksHttp` requires the concrete provider type (its
    // author routes call inherent methods), and the add-by-ASIN flow only needs a
    // working `lookup`, so a scripted stub server is the simplest offline answer.
    let audnexus_url = spawn_fake_audnexus().await;
    let audnexus = Arc::new(
        AudnexusProvider::new(HttpClient::new(Duration::from_secs(5)).expect("http client"))
            .with_base_url(audnexus_url),
    );
    // No live Audible catalog in the mock-provider harness → title search 503s.
    let audiobooks_http =
        AudiobooksHttp::new(ab_module.store(), audnexus, None, ab_module.runner());

    // Television (SKADI-T-0829): the library and its pages, over the catalog's
    // shows. No hunter services: a search, a grab and an import of an episode
    // are not wired in the harness.
    let tv_provider: Arc<dyn skadi_metadata::SeriesMetadataProvider> = Arc::new(FakeSeries);
    let television_http =
        skadi_tv::TelevisionHttp::new(store.clone(), tv_provider.clone(), runner.clone());
    let television_library: Arc<dyn LibraryProvider> =
        Arc::new(skadi_tv::TelevisionLibrary::new(store.clone()).with_provider(tv_provider));

    let config = Config {
        database_url: skadi_url.clone(),
        bind_addr: format!("127.0.0.1:{port}").parse().unwrap(),
        bearer_token: None,
    };
    let mut state = AppState::new_full(
        config,
        Some(store.clone()),
        vec![
            DomainDescriptor {
                name: "movies".into(),
                kind: MediaKind::Movie,
            },
            DomainDescriptor {
                name: "audiobooks".into(),
                kind: MediaKind::Audiobook,
            },
            DomainDescriptor {
                name: "television".into(),
                kind: MediaKind::Series,
            },
        ],
        // Both domains contribute, as in the daemon: the new-imports views
        // resolve each domain's rows through its provider (SKADI-T-0745).
        vec![
            movies_library,
            Arc::new(skadi_audiobooks::AudiobooksLibrary::new(ab_module.store())),
            television_library,
        ],
    );
    // The domain sets applied above, so the `database` health check expects
    // them (SKADI-T-0682).
    let mut domain_migrations = store
        .migration_versions(SQLITE_MIGRATIONS, skadi_movies::POSTGRES_MIGRATIONS)
        .expect("movies migration versions");
    domain_migrations.extend(
        store
            .migration_versions(
                skadi_audiobooks::SQLITE_MIGRATIONS,
                skadi_audiobooks::POSTGRES_MIGRATIONS,
            )
            .expect("audiobooks migration versions"),
    );
    domain_migrations.extend(
        store
            .migration_versions(skadi_tv::SQLITE_MIGRATIONS, skadi_tv::POSTGRES_MIGRATIONS)
            .expect("television migration versions"),
    );
    Arc::get_mut(&mut state)
        .expect("AppState not yet shared")
        .domain_migrations = domain_migrations.into();
    let state = state;
    // The daemon's supervisor re-reads `api_token` each tick (SKADI-T-0466);
    // the harness has no supervisor, so it does that here. A spec can then set
    // a token, act as a household member that is not the admin, and clear the
    // token again (SKADI-T-0723). With no token set this is open mode, as
    // before.
    let token_state = state.clone();
    tokio::spawn(async move {
        loop {
            token_state.refresh_api_token().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let routes = HttpModule::routes(&movies_http);
    let ab_routes = HttpModule::routes(&audiobooks_http);
    let tv_routes = HttpModule::routes(&television_http);
    let seed_routes = seed::routes(store.clone());

    // The library check reaches each domain through its storage sweep
    // (SKADI-T-0794). The harness runs no sweeps, so it registers the two
    // domains it has; their folders come from `library.root` when asked.
    for source in [
        Arc::new(skadi_movies::scan::MovieStorageSource::new(store.clone()))
            as Arc<dyn skadi_library_scan::storage::StorageSource>,
        Arc::new(skadi_audiobooks::storage::BookStorageSource::new(
            store.clone(),
        )),
    ] {
        skadi_library_scan::check::register(&skadi_library_scan::storage::StorageSweepWorker::new(
            source,
            store.clone(),
        ));
    }

    eprintln!(
        "skadi-e2e-harness: http://127.0.0.1:{port}  library={}",
        library.display()
    );
    skadi_api::serve(state, vec![routes, ab_routes, tv_routes, seed_routes])
        .await
        .expect("serve");
}

/// Harness-only seeding (SKADI-T-0713). The harness's downloader is a mock
/// that writes no download rows, so the Downloads page would never have
/// anything on it. `POST /e2e/downloads` writes rows in the named states
/// straight to the store the page reads, and `POST /e2e/gate` answers the
/// per-role sweep (SKADI-T-0639). Nothing like this exists in the daemon.
mod seed {
    use axum::{Json, Router, extract::State, routing::post};
    use skadi_store::{DownloadJobRepo, NewDownloadJob, Store};

    #[derive(serde::Deserialize)]
    struct Row {
        name: String,
        /// `queued`, `downloading`, `stalled`, `error`, `seeding`, `set_aside`
        /// (set aside once, SKADI-T-0791) or `gave_up` (stopped after its
        /// last set-aside).
        state: String,
        /// The Newznab category it was grabbed with, which names its media
        /// queue (`2000` films, `5000` TV, `3030` audiobooks).
        #[serde(default)]
        category: Option<String>,
        /// The item it was grabbed for: `(kind, acquirable_ref)`.
        #[serde(default)]
        target: Option<(String, String)>,
        /// Record a failed import with this reason, so the row offers a retry.
        #[serde(default)]
        import_failed: Option<String>,
        /// Put a hunter run in flight for the target (a movie edition), so the
        /// Activity page lists it with its row actions.
        #[serde(default)]
        run: bool,
    }

    #[derive(serde::Deserialize)]
    struct Body {
        rows: Vec<Row>,
    }

    pub fn routes(store: Store) -> Router {
        Router::new()
            .route("/e2e/downloads", post(seed))
            .route("/e2e/history", post(seed_history))
            .route("/e2e/gate", post(gate))
            .route("/e2e/orphans", post(seed_orphans))
            .route("/e2e/catalog", axum::routing::get(catalog_ids))
            .route("/e2e/owned", post(seed_owned))
            .route("/e2e/sound-tracks", post(seed_sound_tracks))
            .with_state(store)
    }

    /// `GET /e2e/catalog`: the ids a spec can add (SKADI-T-0829): TMDB ids of
    /// the films, TVDB ids of the shows, ASINs of the books. The Matrix and
    /// Project Hail Mary are not listed: older specs add those themselves.
    async fn catalog_ids() -> Json<serde_json::Value> {
        use crate::catalog;
        Json(serde_json::json!({
            "movies": catalog::FILMS.iter().map(|f| f.tmdb)
                .filter(|id| *id != catalog::MATRIX_TMDB).collect::<Vec<_>>(),
            "series": catalog::SHOWS.iter().map(|s| s.tvdb).collect::<Vec<_>>(),
            "books": catalog::BOOKS.iter().map(|b| b.asin).collect::<Vec<_>>(),
        }))
    }

    /// One film edition whose record gets a file and its main sound track.
    #[derive(serde::Deserialize)]
    struct SoundTrackRow {
        /// An edition id.
        acquirable_ref: String,
        /// The codec of the main sound track (`dts`, `ac3`). `null` takes the
        /// file and its media info off the record again.
        codec: Option<String>,
        #[serde(default)]
        size_bytes: u64,
    }

    /// `POST /e2e/sound-tracks`: give each edition a file on record (an MKV
    /// under `/e2e-library`) with this main sound track and size, or take it
    /// off (SKADI-T-0836). No file is written: the admin's pass counts and
    /// queues from the record, and no worker runs here.
    async fn seed_sound_tracks(
        State(store): State<Store>,
        Json(rows): Json<Vec<SoundTrackRow>>,
    ) -> Json<usize> {
        use skadi_importer::AcquirableRef;
        use skadi_movies::repo::MoviesRepo;
        let mut done = 0;
        for r in rows {
            let aref = AcquirableRef(r.acquirable_ref);
            let mut edition = store
                .get_edition_by_ref(&aref)
                .await
                .expect("read edition")
                .unwrap_or_else(|| panic!("no edition {}", aref.0));
            match r.codec {
                Some(codec) => {
                    edition.file = Some(skadi_core::FileRef {
                        path: format!("/e2e-library/{}/film.mkv", aref.0).into(),
                    });
                    edition.media_info = Some(skadi_core::MediaInfo {
                        audio: Some(skadi_core::AudioInfo {
                            codec: Some(codec),
                            channels: Some(6),
                            ..Default::default()
                        }),
                        size_bytes: Some(r.size_bytes),
                        ..Default::default()
                    });
                }
                None => {
                    edition.file = None;
                    edition.media_info = None;
                }
            }
            store.upsert_edition(&edition).await.expect("write edition");
            done += 1;
        }
        Json(done)
    }

    /// One item to mark as on disk.
    #[derive(serde::Deserialize)]
    struct OwnedRow {
        /// `movie` (an edition id), `episode` (an episode id) or `audiobook`
        /// (a book-file id).
        kind: String,
        acquirable_ref: String,
    }

    /// `POST /e2e/owned`: set each item's status to "at the cutoff", through
    /// its domain's status sink (SKADI-T-0829). The walls then show it as
    /// owned. No file is written: a page that reads the file from disk does
    /// not find one.
    async fn seed_owned(
        State(store): State<Store>,
        Json(rows): Json<Vec<OwnedRow>>,
    ) -> Json<usize> {
        use skadi_core::AcquisitionStatus;
        use skadi_hunter::StatusSink;
        use skadi_importer::AcquirableRef;
        use std::sync::Arc;
        let history: Arc<dyn skadi_store::HistoryRepo> = Arc::new(store.clone());
        let movies = skadi_movies::MovieStatusSink::new(Arc::new(store.clone()), history.clone());
        let episodes = skadi_tv::EpisodeStatusSink::new(Arc::new(store.clone()), history.clone());
        let books = skadi_audiobooks::AudiobookStatusSink::new(Arc::new(store.clone()), history);
        let mut done = 0;
        for r in rows {
            let item = AcquirableRef(r.acquirable_ref);
            let sink: &dyn StatusSink = match r.kind.as_str() {
                "movie" => &movies,
                "episode" => &episodes,
                "audiobook" => &books,
                other => panic!("unknown kind {other}"),
            };
            sink.set_status(&item, AcquisitionStatus::Cutoff)
                .await
                .expect("set status");
            done += 1;
        }
        Json(done)
    }

    #[derive(serde::Deserialize)]
    struct GateQuery {
        role: skadi_api::household::Role,
        method: String,
        /// The nested API path: no `/api/v1`, no query.
        path: String,
    }

    /// One acquisition history row to write (SKADI-T-0745).
    #[derive(serde::Deserialize)]
    struct HistoryRow {
        /// `movie`, `episode` or `audiobook`: the kind the domain sinks write.
        kind: String,
        /// An edition, episode or book-file id.
        acquirable_ref: String,
        label: String,
        #[serde(default = "imported")]
        event: String,
        #[serde(default)]
        upgrade: bool,
        /// How long ago it landed.
        #[serde(default)]
        minutes_ago: i64,
    }

    fn imported() -> String {
        "imported".into()
    }

    /// `POST /e2e/history`: write history rows as the domain sinks would
    /// (SKADI-T-0745). The harness's mock downloader never completes an
    /// import, so the new-imports views would have nothing to show.
    async fn seed_history(
        State(store): State<Store>,
        Json(rows): Json<Vec<HistoryRow>>,
    ) -> Json<Vec<String>> {
        use skadi_store::{HistoryEntry, HistoryRepo};
        let mut ids = Vec::new();
        for r in rows {
            let id = uuid::Uuid::new_v4().to_string();
            store
                .record_history(&HistoryEntry {
                    id: id.clone(),
                    at: chrono::Utc::now() - chrono::Duration::minutes(r.minutes_ago),
                    kind: r.kind,
                    acquirable_ref: r.acquirable_ref,
                    label: r.label,
                    event: r.event,
                    detail: Some("Bluray-1080p".into()),
                    reason_code: None,
                    upgrade: r.upgrade,
                })
                .await
                .expect("record history");
            ids.push(id);
        }
        Json(ids)
    }

    /// A file in the library with no row (SKADI-T-0794): written under
    /// `library.root` and recorded as the storage pass would.
    #[derive(serde::Deserialize)]
    struct OrphanRow {
        /// Under `library.root`, e.g. `movie/Some_Film/a.mkv`.
        path: String,
        #[serde(default = "one_mib")]
        bytes: u64,
    }

    fn one_mib() -> u64 {
        1024 * 1024
    }

    async fn seed_orphans(
        State(store): State<Store>,
        Json(rows): Json<Vec<OrphanRow>>,
    ) -> Json<Vec<String>> {
        use skadi_store::{ConfigRepo, LibraryFileRepo};
        let root = store
            .get_config("library.root")
            .await
            .ok()
            .flatten()
            .map(|e| e.value)
            .unwrap_or_else(|| "/data".into());
        let mut out = Vec::new();
        for r in rows {
            let path = std::path::Path::new(&root).join(&r.path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::File::create(&path)
                .and_then(|f| f.set_len(r.bytes))
                .expect("write the file");
            let at = chrono::Utc::now();
            store
                .record_library_orphan(
                    &path.to_string_lossy(),
                    i64::try_from(r.bytes).unwrap_or(i64::MAX),
                    at,
                    at,
                )
                .await
                .expect("record the orphan");
            out.push(path.to_string_lossy().into_owned());
        }
        Json(out)
    }

    /// What the server's gate decides for `role` calling `method path`
    /// (SKADI-T-0639). The per-role sweep answers every write in the browser,
    /// so pressing Delete deletes nothing, and asks this whether the daemon
    /// would have refused it. It runs `household::path_allowed` itself, the
    /// one authority, not a copy.
    async fn gate(Json(q): Json<GateQuery>) -> Json<serde_json::Value> {
        let allowed = axum::http::Method::from_bytes(q.method.as_bytes())
            .is_ok_and(|m| skadi_api::household::path_allowed(q.role, &m, &q.path));
        Json(serde_json::json!({ "allowed": allowed }))
    }

    /// Rows not left queued are enqueued and claimed first, so the claim takes
    /// the row just enqueued; the queued rows come last, in the order given.
    async fn seed(State(store): State<Store>, Json(body): Json<Body>) -> Json<Vec<String>> {
        let (queued, others): (Vec<Row>, Vec<Row>) =
            body.rows.into_iter().partition(|r| r.state == "queued");
        let mut ids = Vec::new();
        for r in others.into_iter().chain(queued) {
            let job = store
                .enqueue(&NewDownloadJob {
                    acquirable_ref: r.name.clone(),
                    source: format!("magnet:?xt=urn:btih:{:0>40}", ids.len()),
                    category: r.category.clone(),
                    incomplete_dir: Some("/dl/incomplete".into()),
                    complete_dir: Some("/dl/complete".into()),
                })
                .await
                .expect("enqueue");
            // Claimed within its own media queue, so a row an earlier test
            // left queued in another type is not the one taken.
            if r.state != "queued" {
                store
                    .claim_next_in("e2e", job.queue())
                    .await
                    .expect("claim");
            }
            match r.state.as_str() {
                "stalled" => store
                    .set_download_stalled(&job.id, true)
                    .await
                    .expect("stall"),
                "error" => store
                    .mark_error(&job.id, "tracker said no")
                    .await
                    .expect("error"),
                "seeding" => store
                    .mark_complete(&job.id, &[format!("/dl/complete/{}.mkv", r.name)])
                    .await
                    .expect("complete"),
                "set_aside" => {
                    store
                        .set_aside(
                            &job.id,
                            "No metadata or no peers for 30 minutes since the claim.",
                            false,
                            &skadi_store::SetAsidePolicy::default(),
                        )
                        .await
                        .expect("set aside");
                }
                "gave_up" => {
                    let policy = skadi_store::SetAsidePolicy::default();
                    for _ in 1..policy.max_tries {
                        store
                            .set_aside(&job.id, "No peers.", false, &policy)
                            .await
                            .expect("set aside");
                        store.resume(&job.id).await.expect("resume");
                        store
                            .claim_next_in("e2e", job.queue())
                            .await
                            .expect("claim");
                    }
                    store
                        .set_aside(&job.id, "No peers.", false, &policy)
                        .await
                        .expect("stop");
                }
                _ => {}
            }
            if let Some((kind, target)) = r.target {
                store
                    .set_download_target(&job.id, &kind, &target)
                    .await
                    .expect("target");
                if r.run {
                    let _ = skadi_hunter::tracker::tracker().adopt(
                        skadi_core::MediaKind::Movie,
                        &target,
                        "downloading",
                        None,
                    );
                }
            }
            if let Some(reason) = r.import_failed {
                store
                    .set_download_import(&job.id, skadi_store::ImportState::Failed, Some(&reason))
                    .await
                    .expect("import state");
            }
            ids.push(job.id);
        }
        Json(ids)
    }
}
