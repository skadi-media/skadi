//! Mock providers for the E2E harness — a deterministic, offline acquire path.
//! Lifted from `crates/skadi-movies/tests/e2e_http.rs` so the Playwright E2E
//! drives the same pipeline a unit e2e does, but through a real browser.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use skadi_audiobooks::{AudiobookMatcher, AudiobooksRepo};
use skadi_core::{
    DownloaderId, ExternalIds, ImdbId, IndexerId, MediaKind, NotifierId, Protocol,
    Result as SkadiResult, TmdbId, TvdbId,
};
use skadi_downloaders::{DownloadHandle, DownloadStatus, Downloader};
use skadi_importer::{
    AcquirableMatch, AcquirableMatcher, AcquirableRef, CompletedDownload, DefaultImporter, Importer,
};
use skadi_indexers::{Category, IndexerCaps, Release, SearchQuery, TextSearch};
use skadi_metadata::{
    EpisodeMeta, ExternalId, ImageKind, ImageRef, MetadataMatch, MetadataProvider, MetadataQuery,
    MetadataRecord, SeasonMeta, SeriesMetadata, SeriesMetadataProvider,
};

use crate::catalog;
use skadi_movies::{MovieMatcher, MoviesRepo};
use skadi_notify::{NotificationEvent, NotificationKind, Notifier};
use skadi_quality::ParsedRelease;

/// An indexer that returns one fixed release for any query, for one media kind.
pub struct OneShotIndexer {
    pub id: IndexerId,
    pub kind: MediaKind,
    pub release: Release,
}

#[async_trait]
impl skadi_indexers::Indexer for OneShotIndexer {
    fn id(&self) -> IndexerId {
        self.id
    }
    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }
    fn supports(&self, kind: MediaKind) -> bool {
        kind == self.kind
    }
    async fn test(&self) -> SkadiResult<()> {
        Ok(())
    }
    async fn capabilities(&self) -> SkadiResult<IndexerCaps> {
        Ok(IndexerCaps {
            supports_rss: true,
            supports_search: true,
            id_params: std::collections::BTreeSet::new(),
            supports_aggregate_ids: false,
            text_search: TextSearch::Raw,
            categories: vec![],
        })
    }
    async fn search(&self, _query: &dyn SearchQuery) -> SkadiResult<Vec<Release>> {
        Ok(vec![self.release.clone()])
    }
}

/// A downloader that reports the transfer already complete with fixed files.
pub struct ImmediateDownloader {
    pub id: DownloaderId,
    pub completed: Vec<PathBuf>,
}

#[async_trait]
impl Downloader for ImmediateDownloader {
    fn id(&self) -> DownloaderId {
        self.id
    }
    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }
    async fn test(&self) -> SkadiResult<()> {
        Ok(())
    }
    async fn add(&self, _r: &Release, c: &Category) -> SkadiResult<DownloadHandle> {
        Ok(DownloadHandle {
            native_id: "test-handle".into(),
            category: format!("{}", c.0),
        })
    }
    async fn status(&self, _h: &DownloadHandle) -> SkadiResult<DownloadStatus> {
        Ok(DownloadStatus::Completed {
            files: self.completed.clone(),
        })
    }
    async fn remove(&self, _: &DownloadHandle, _: bool) -> SkadiResult<()> {
        Ok(())
    }
}

/// A notifier that swallows events (the E2E asserts via the UI, not notifications).
pub struct NoopNotifier {
    pub id: NotifierId,
}

#[async_trait]
impl Notifier for NoopNotifier {
    fn id(&self) -> NotifierId {
        self.id
    }
    fn channels(&self) -> &[NotificationKind] {
        &[NotificationKind::Imported]
    }
    async fn test(&self) -> SkadiResult<()> {
        Ok(())
    }
    async fn notify(&self, _event: &NotificationEvent) -> SkadiResult<()> {
        Ok(())
    }
}

/// Builds a per-acquirable [`MovieMatcher`]-backed importer (the movies domain's
/// real matching path), so a grabbed release imports into the library.
pub struct MovieImporterFactoryForTest {
    pub repo: Arc<dyn MoviesRepo>,
}

#[async_trait]
impl skadi_hunter::ImporterFactory for MovieImporterFactoryForTest {
    async fn for_acquirable(&self, acquirable: &AcquirableRef) -> SkadiResult<Arc<dyn Importer>> {
        let edition_id = uuid::Uuid::parse_str(&acquirable.0)
            .map(skadi_core::MovieEditionId::from)
            .map_err(|e| skadi_core::AppError::Validation(format!("bad ref: {e}")))?;
        let edition = self.repo.get_edition(edition_id).await?.unwrap();
        let movie = self.repo.get_movie(edition.movie_id).await?.unwrap();
        let kinds = self.repo.list_edition_kinds().await?;
        let matcher = MovieMatcher::new(movie.clone(), movie.editions.clone(), kinds);
        Ok(Arc::new(DefaultImporter::new(matcher)))
    }
}

/// Fallback matcher (unused once the factory above is installed).
pub struct NoopMatcher;
impl AcquirableMatcher for NoopMatcher {
    fn match_file(
        &self,
        _p: &ParsedRelease,
        _s: &std::path::Path,
        _c: &CompletedDownload,
    ) -> Vec<AcquirableMatch> {
        Vec::new()
    }
}

/// A TMDB provider stub over the harness catalog (SKADI-T-0829). A search
/// with no match, and a lookup of an id the catalog does not have, answer
/// with The Matrix: the specs older than the catalog rely on that.
pub struct FakeTmdb;

fn film_ids(f: &catalog::Film) -> ExternalIds {
    ExternalIds {
        tmdb: Some(TmdbId(f.tmdb)),
        imdb: (f.tmdb == catalog::MATRIX_TMDB).then(|| ImdbId("tt0133093".into())),
        ..Default::default()
    }
}

fn film_overview(f: &catalog::Film) -> String {
    if f.tmdb == catalog::MATRIX_TMDB {
        "A hacker learns the truth about his reality.".into()
    } else {
        format!(
            "{} ({}) is a film of the harness catalog. It is long enough to wrap on a narrow \
             screen, so a page that cuts its synopsis off shows the fault in a test.",
            f.title, f.year
        )
    }
}

#[async_trait]
impl MetadataProvider for FakeTmdb {
    fn name(&self) -> &str {
        "fake-tmdb"
    }
    fn supports(&self, kind: MediaKind) -> bool {
        kind == MediaKind::Movie
    }
    /// The catalog films whose title holds the query; The Matrix when none
    /// does, so the Add page can be driven end to end (the a11y keyboard
    /// pass, SKADI-T-0700).
    async fn search(&self, q: &MetadataQuery) -> SkadiResult<Vec<MetadataMatch>> {
        let needle = q.title.to_lowercase();
        let mut hits: Vec<&catalog::Film> = catalog::FILMS
            .iter()
            .filter(|f| f.title.to_lowercase().contains(&needle))
            .take(10)
            .collect();
        if hits.is_empty() {
            hits.extend(catalog::film(catalog::MATRIX_TMDB));
        }
        Ok(hits
            .into_iter()
            .map(|f| MetadataMatch {
                external_ids: film_ids(f),
                title: f.title.into(),
                year: Some(f.year),
                score: 1.0,
                poster_url: (f.tmdb != catalog::MATRIX_TMDB).then(|| catalog::poster_url(f.title)),
                overview: Some(film_overview(f)),
            })
            .collect())
    }
    async fn lookup(&self, id: &ExternalId) -> SkadiResult<MetadataRecord> {
        let f = match id {
            ExternalId::Tmdb(TmdbId(n)) => catalog::film(*n),
            _ => None,
        }
        .or_else(|| catalog::film(catalog::MATRIX_TMDB))
        .expect("the catalog has The Matrix");
        // The Matrix keeps the record the older specs were written against:
        // no images, no genres.
        let plain = f.tmdb == catalog::MATRIX_TMDB;
        Ok(MetadataRecord {
            external_ids: film_ids(f),
            title: f.title.into(),
            original_title: Some(f.title.into()),
            overview: Some(film_overview(f)),
            runtime_minutes: Some(f.runtime),
            release_date: if plain {
                chrono::NaiveDate::from_ymd_opt(1999, 3, 31)
            } else {
                catalog::first_of(f.year)
            },
            images: if plain {
                vec![]
            } else {
                vec![
                    ImageRef {
                        kind: ImageKind::Poster,
                        path: catalog::poster_url(f.title),
                    },
                    ImageRef {
                        kind: ImageKind::Backdrop,
                        path: catalog::poster_url(f.title),
                    },
                ]
            },
            genres: if plain {
                vec![]
            } else {
                f.genres.iter().map(|g| (*g).to_string()).collect()
            },
            content_rating: (!plain).then(|| f.rating.to_string()),
            collection_id: f.collection.map(|(id, _)| id),
            collection_name: f.collection.map(|(_, name)| name.to_string()),
            original_language: (!plain).then(|| "en".to_string()),
            ..Default::default()
        })
    }
}

/// A series provider stub over the harness catalog (SKADI-T-0829).
pub struct FakeSeries;

#[async_trait]
impl SeriesMetadataProvider for FakeSeries {
    async fn search_series(&self, q: &MetadataQuery) -> SkadiResult<Vec<MetadataMatch>> {
        let needle = q.title.to_lowercase();
        Ok(catalog::SHOWS
            .iter()
            .filter(|s| s.title.to_lowercase().contains(&needle))
            .take(10)
            .map(|s| MetadataMatch {
                external_ids: ExternalIds {
                    tvdb: Some(TvdbId(s.tvdb)),
                    ..Default::default()
                },
                title: s.title.into(),
                year: Some(s.year),
                score: 1.0,
                poster_url: Some(catalog::poster_url(s.title)),
                overview: Some(format!("{} is a show of the harness catalog.", s.title)),
            })
            .collect())
    }
    async fn lookup_series(&self, tvdb: TvdbId) -> SkadiResult<SeriesMetadata> {
        let s = catalog::show(tvdb.0).ok_or_else(|| {
            skadi_core::AppError::NotFound(format!("series tvdb {} is not in the catalog", tvdb.0))
        })?;
        let first = catalog::first_of(s.year);
        let mut seasons = Vec::new();
        let mut episodes = Vec::new();
        let mut season = |number: u16, count: u16| {
            seasons.push(SeasonMeta {
                number,
                name: Some(if number == 0 {
                    "Specials".into()
                } else {
                    format!("Season {number}")
                }),
                episode_count: count,
                air_date: first,
            });
            for n in 1..=count {
                episodes.push(EpisodeMeta {
                    season: number,
                    number: n,
                    absolute: None,
                    title: Some(if number == 0 {
                        format!("Special {n}")
                    } else {
                        format!(
                            "Chapter {}",
                            (number - 1) * catalog::EPISODES_PER_SEASON + n
                        )
                    }),
                    // In the past, so an episode counts as aired.
                    air_date: first
                        .and_then(|d| d.checked_add_days(chrono::Days::new(u64::from(n) * 7))),
                    overview: Some(format!("Episode {n} of {}.", s.title)),
                });
            }
        };
        if s.specials > 0 {
            season(0, s.specials);
        }
        for number in 1..=s.seasons {
            season(number, catalog::EPISODES_PER_SEASON);
        }
        Ok(SeriesMetadata {
            record: MetadataRecord {
                external_ids: ExternalIds {
                    tvdb: Some(tvdb),
                    ..Default::default()
                },
                title: s.title.into(),
                original_title: Some(s.title.into()),
                overview: Some(format!(
                    "{} is a show of the harness catalog, on {}. Its synopsis is long enough to \
                     wrap on a narrow screen.",
                    s.title, s.network
                )),
                runtime_minutes: Some(44),
                release_date: first,
                images: vec![ImageRef {
                    kind: ImageKind::Poster,
                    path: catalog::poster_url(s.title),
                }],
                genres: s.genres.iter().map(|g| (*g).to_string()).collect(),
                content_rating: Some(s.rating.to_string()),
                original_language: Some("en".into()),
                ..Default::default()
            },
            status: Some(if s.ended { "Ended" } else { "Returning Series" }.into()),
            network: Some(s.network.into()),
            is_anime: false,
            seasons,
            episodes,
        })
    }
}

pub fn default_importer_noop() -> Arc<dyn Importer> {
    Arc::new(DefaultImporter::new(NoopMatcher))
}

/// Builds a per-acquirable [`AudiobookMatcher`]-backed importer (the audiobooks
/// domain's real matching path), mirroring the production `AudiobookImporterFactory`
/// in `skadi-audiobooks/src/module.rs`. So a grabbed audiobook release imports.
pub struct AudiobookImporterFactoryForTest {
    pub repo: Arc<dyn AudiobooksRepo>,
}

#[async_trait]
impl skadi_hunter::ImporterFactory for AudiobookImporterFactoryForTest {
    async fn for_acquirable(&self, acquirable: &AcquirableRef) -> SkadiResult<Arc<dyn Importer>> {
        let file_id = uuid::Uuid::parse_str(&acquirable.0)
            .map(skadi_core::BookFileId::from)
            .map_err(|e| skadi_core::AppError::Validation(format!("bad ref: {e}")))?;
        let file = self.repo.get_book_file(file_id).await?.unwrap();
        let book = self.repo.get_book(file.book_id).await?.unwrap();
        let matcher = AudiobookMatcher::new(book, file);
        Ok(Arc::new(DefaultImporter::new(matcher)))
    }
}

/// A tiny in-process HTTP mock of the Audnexus API: any `GET /books/{asin}`
/// returns a canned "Project Hail Mary" record (camelCase wire shape). The
/// audiobooks add-by-ASIN flow (`add_book` → `refresh_book` → `provider.lookup`)
/// needs `AudiobooksHttp` to hold a **concrete** `Arc<AudnexusProvider>`, so the
/// harness points a real provider at this stub via `with_base_url` — entirely
/// offline. Returns the bound base URL the provider is constructed against.
pub async fn spawn_fake_audnexus() -> String {
    use axum::extract::Path as AxPath;
    use axum::routing::get;
    use axum::{Json, Router};

    async fn book(AxPath(asin): AxPath<String>) -> Json<serde_json::Value> {
        // A catalog book by its ASIN (SKADI-T-0829); any other ASIN is
        // Project Hail Mary, as it was before the catalog.
        if let Some(b) = catalog::book(&asin) {
            let (author_asin, author) = catalog::AUTHORS[b.author];
            return Json(serde_json::json!({
                "asin": b.asin,
                "title": b.title,
                "authors": [{ "asin": author_asin, "name": author }],
                "narrators": [{ "name": b.narrator }],
                "seriesPrimary": b.series.map(|(name, position)| {
                    serde_json::json!({ "name": name, "position": position })
                }),
                "runtimeLengthMin": b.minutes,
                "image": catalog::poster_url(b.title),
                "releaseDate": format!("{}-03-01T00:00:00.000Z", b.year),
                "formatType": "unabridged",
                "summary": format!(
                    "{} by {author} is a book of the harness catalog. Its summary is long \
                     enough to wrap on a narrow screen.",
                    b.title
                ),
                "language": "english"
            }));
        }
        Json(serde_json::json!({
            "asin": asin,
            "title": "Project Hail Mary",
            "subtitle": "A Novel",
            "authors": [{ "asin": "A1", "name": "Andy Weir" }],
            "narrators": [{ "name": "Ray Porter" }],
            "runtimeLengthMin": 970,
            "image": "https://example.invalid/phm.jpg",
            "releaseDate": "2021-05-04T00:00:00.000Z",
            "formatType": "unabridged",
            "summary": "Ryland Grace wakes up alone, and the fate of humanity rests on him.",
            "language": "english"
        }))
    }
    async fn author(AxPath(asin): AxPath<String>) -> Json<serde_json::Value> {
        if let Some((_, name)) = catalog::AUTHORS.iter().find(|(a, _)| *a == asin) {
            return Json(serde_json::json!({
                "asin": asin,
                "name": name,
                "description": format!("{name} is an author of the harness catalog."),
                "image": catalog::poster_url(name)
            }));
        }
        Json(serde_json::json!({
            "asin": asin,
            "name": "Andy Weir",
            "description": "Author of The Martian.",
            "image": "https://example.invalid/aw.jpg"
        }))
    }

    let app = Router::new()
        .route("/books/{asin}", get(book))
        .route("/authors/{asin}", get(author));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake audnexus");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve fake audnexus");
    });
    format!("http://{addr}")
}

/// A tiny in-process image server for the catalog's posters (SKADI-T-0829):
/// `GET /poster/{label}` answers an SVG drawn from the label. It is its own
/// listener, as a provider's image host is: an `<img>` sends no bearer token,
/// so a poster under the API would be refused for a signed-in member.
/// Returns the base URL.
pub async fn spawn_posters() -> String {
    use axum::extract::Path as AxPath;
    use axum::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_TYPE};
    use axum::routing::get;

    async fn poster(AxPath(label): AxPath<String>) -> impl axum::response::IntoResponse {
        (
            [
                (CONTENT_TYPE, "image/svg+xml"),
                (CACHE_CONTROL, "public, max-age=86400"),
                (ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            ],
            catalog::poster_svg(&label),
        )
    }

    let app = axum::Router::new().route("/poster/{label}", get(poster));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind poster server");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve posters");
    });
    format!("http://{addr}")
}
