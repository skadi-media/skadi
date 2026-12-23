//! HTTP-level tests for television's manual acquire surface (SKADI-T-0558).
//!
//! Mirrors the movies harness. Before this ticket the TV crate had no HTTP tests
//! at all, because it had no manual endpoints to test.

use std::sync::Arc;
use std::sync::LazyLock;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::Mutex;
use tower::ServiceExt;

use skadi_api::HttpModule;
use skadi_core::{AcquisitionStatus, Result as SkadiResult, SeriesId, TvdbId};
use skadi_metadata::{MetadataMatch, MetadataQuery, SeriesMetadata, SeriesMetadataProvider};
use skadi_store::{DomainState, DomainStateRepo, Store};
use skadi_testsupport::TestDb;
use skadi_tv::{POSTGRES_MIGRATIONS, SQLITE_MIGRATIONS, TelevisionHttp, TvRepo};

struct FakeProvider;

#[async_trait]
impl SeriesMetadataProvider for FakeProvider {
    async fn search_series(&self, _q: &MetadataQuery) -> SkadiResult<Vec<MetadataMatch>> {
        Ok(vec![])
    }
    async fn lookup_series(&self, _tvdb: TvdbId) -> SkadiResult<SeriesMetadata> {
        Err(skadi_core::AppError::NotFound(
            "no metadata in tests".into(),
        ))
    }
}

struct Harness {
    http: TelevisionHttp,
    store: Store,
    _db: TestDb,
}

/// Same reason as the movies harness: on Postgres the Cloacina runner creates a
/// shared schema, and concurrent first-time `CREATE SCHEMA` calls race.
static RUNNER_SETUP: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

async fn harness() -> Harness {
    let db = TestDb::new(SQLITE_MIGRATIONS, POSTGRES_MIGRATIONS).await;
    let store = db.store.clone();
    let runner = {
        let _guard = RUNNER_SETUP.lock().await;
        Arc::new(skadi_hunter::build_runner(db.url()).await.unwrap())
    };
    let provider: Arc<dyn SeriesMetadataProvider> = Arc::new(FakeProvider);
    Harness {
        http: TelevisionHttp::new(store.clone(), provider, runner),
        store,
        _db: db,
    }
}

async fn call(
    router: Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let builder = Request::builder().method(method).uri(uri);
    let request = match body {
        Some(b) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let res = router.oneshot(request).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, json)
}

/// SKADI-T-0799: non-admins reach an episode's subtitles and markers, and the
/// household policy still hides them for a series over the member's ceiling:
/// the hidden series answers "not found", where a visible one gets as far as
/// the episode (here: not imported).
#[tokio::test]
async fn subtitles_and_markers_follow_the_member_policy() {
    use skadi_api::household::{MaxRating, Member, Policy, Role};
    let h = harness().await;
    set_domain(&h.store, true).await;
    let mut series = skadi_tv::Series::new(
        skadi_core::ExternalIds {
            tvdb: Some(TvdbId(4321)),
            ..Default::default()
        },
        "Severance",
        skadi_core::ProfileId::new(),
        skadi_core::RootFolder::new("/library/television"),
    );
    series.content_rating = Some("TV-MA".into());
    h.store.upsert_series(&series).await.unwrap();
    let ep = skadi_tv::Episode::missing(series.id, 1, 1);
    h.store.upsert_episode(&ep).await.unwrap();

    let as_kid = |ceiling: &str| {
        let member = Member {
            role: Role::Kid,
            policy: Policy {
                max_rating: MaxRating {
                    movie: None,
                    series: Some(ceiling.to_string()),
                },
                ..Policy::default()
            },
            ..Member::open_mode_admin()
        };
        h.http.routes().layer(axum::Extension(member))
    };
    // The browser audio stream too (SKADI-T-0811): playlist, segment, end.
    let sid = uuid::Uuid::new_v4();
    let seg = format!("stream/{sid}/0.ts");
    let end = format!("stream/{sid}/end");
    for (method, tail) in [
        ("GET", "subtitles"),
        ("GET", "subtitles/0"),
        ("GET", "markers"),
        ("GET", "stream.m3u8"),
        ("GET", "audio-tracks"),
        ("GET", seg.as_str()),
        ("POST", end.as_str()),
    ] {
        let uri = format!("/series/{}/episodes/{}/{tail}", series.id, ep.id);
        let (s, body) = call(as_kid("TV-PG"), method, &uri, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{tail}: {body}");
        assert!(
            body.to_string().contains("not found"),
            "{tail}: hidden by the policy, not by a missing file: {body}"
        );
        let (s, body) = call(as_kid("TV-MA"), method, &uri, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{tail}: {body}");
        assert!(
            body.to_string().contains("not imported"),
            "{tail}: visible, so it reaches the episode: {body}"
        );
    }
}

/// Enable or disable the television domain.
async fn set_domain(store: &Store, enabled: bool) {
    store
        .upsert(&DomainState {
            name: "television".into(),
            enabled,
            enabled_at: enabled.then(chrono::Utc::now),
            settings: serde_json::json!({}),
        })
        .await
        .unwrap();
}

/// A series with one episode, and the television domain enabled.
async fn seed(store: &Store) -> (SeriesId, skadi_core::EpisodeId) {
    set_domain(store, true).await;
    let mut series = skadi_tv::Series::new(
        skadi_core::ExternalIds {
            tvdb: Some(TvdbId(1234)),
            ..Default::default()
        },
        "Severance",
        skadi_core::ProfileId::new(),
        skadi_core::RootFolder::new("/library/television"),
    );
    series.year = Some(2022);
    store.upsert_series(&series).await.unwrap();
    let ep = skadi_tv::Episode::missing(series.id, 1, 1);
    store.upsert_episode(&ep).await.unwrap();
    (series.id, ep.id)
}

#[tokio::test]
async fn an_episode_of_another_series_is_not_found() {
    // Episode ids are opaque, so without the ownership check
    // `/series/{a}/episodes/{b}` would act on an episode of a different series
    // and the operator would see the effect on a page they were not looking at.
    let h = harness().await;
    let (_series, episode) = seed(&h.store).await;
    let other = SeriesId::new();
    let (s, body) = call(
        h.http.routes(),
        "POST",
        &format!("/series/{other}/episodes/{episode}/reset"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn reset_clears_a_wedged_episode_and_reports_what_it_was() {
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    // Wedge it, the way a lost acquire run leaves an episode.
    h.store
        .set_episode_status(
            episode,
            AcquisitionStatus::Searching {
                since: chrono::Utc::now(),
                attempts: 1,
            },
        )
        .await
        .unwrap();

    let (s, body) = call(
        h.http.routes(),
        "POST",
        &format!("/series/{series}/episodes/{episode}/reset"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["reset"], true);
    assert!(
        body["previous"].as_str().unwrap().contains("Searching"),
        "the response says what was cleared, so the operator can tell a real \
         recovery from a no-op: {body}"
    );

    let after = h.store.get_episode(episode).await.unwrap().unwrap();
    assert!(matches!(after.status, AcquisitionStatus::Missing));
}

#[tokio::test]
async fn reset_is_idempotent() {
    // Resetting an already-Missing episode is the operator double-clicking a
    // recovery button; it must not error.
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    for _ in 0..2 {
        let (s, _) = call(
            h.http.routes(),
            "POST",
            &format!("/series/{series}/episodes/{episode}/reset"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }
}

#[tokio::test]
async fn acquire_is_refused_while_a_fresh_run_is_in_flight() {
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    h.store
        .set_episode_status(
            episode,
            AcquisitionStatus::Downloading {
                release: skadi_core::ReleaseId::new(),
                progress: 0.5,
            },
        )
        .await
        .unwrap();

    let (s, body) = call(
        h.http.routes(),
        "POST",
        &format!("/series/{series}/episodes/{episode}/acquire"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "already_in_flight");
}

#[tokio::test]
async fn acquire_is_refused_while_the_domain_is_disabled() {
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    set_domain(&h.store, false).await;

    let (s, body) = call(
        h.http.routes(),
        "POST",
        &format!("/series/{series}/episodes/{episode}/acquire"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "domain_disabled");
}

#[tokio::test]
async fn grab_link_rejects_something_that_is_not_a_link() {
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    let (s, body) = call(
        h.http.routes(),
        "POST",
        &format!("/series/{series}/episodes/{episode}/grab-link"),
        Some(serde_json::json!({ "link": "not a magnet" })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
}

/// `?view=summary` must ship less **without changing what the library wall
/// reads** (SKADI-T-0494).
///
/// `/series` was the API's worst payload — 17.5 MB on a prod-sized library —
/// because every episode carried its title, air date, scene numbers, file path,
/// media info and quality so the TV page could render a status badge from two of
/// those fields.
#[tokio::test]
async fn the_summary_view_keeps_what_the_wall_reads_and_drops_the_rest() {
    let h = harness().await;
    let (_series, episode) = seed(&h.store).await;
    // A **data-carrying** status on purpose. With a unit variant (`Missing`) the
    // full and slim forms serialise identically, so the status assertion below
    // would pass without exercising anything — which is exactly what it did
    // before this line existed.
    h.store
        .set_episode_status(
            episode,
            skadi_core::AcquisitionStatus::Failed {
                attempts: 3,
                reason: skadi_core::FailureReason::NoSuitableRelease,
                retry_at: Some(chrono::Utc::now()),
                searched_for: None,
            },
        )
        .await
        .unwrap();

    let (s_full, full) = call(h.http.routes(), "GET", "/series", None).await;
    let (s_slim, slim) = call(h.http.routes(), "GET", "/series?view=summary", None).await;
    assert_eq!(s_full, StatusCode::OK);
    assert_eq!(s_slim, StatusCode::OK);
    // Both views carry the sort key (SKADI-T-0737).
    let key = skadi_core::sorting::title_sort_key(full[0]["title"].as_str().unwrap());
    assert_eq!(full[0]["sort_title"], key.as_str());
    assert_eq!(slim[0]["sort_title"], key.as_str());

    let fe = full[0]["episodes"][0].as_object().expect("full episode");
    let se = slim[0]["episodes"][0].as_object().expect("slim episode");

    // `series_lib_status` in skadi-web reads exactly these two per episode.
    // If either disappears the badge silently changes meaning, which is the
    // failure this projection must not cause.
    // `id` too: clients type an episode as having one, so dropping it would make
    // this a different type rather than a smaller one.
    for key in ["season", "id", "number"] {
        assert_eq!(
            se.get(key),
            fe.get(key),
            "`{key}` must survive the projection"
        );
    }

    // `status` survives as its variant *name* — all `status_label` reads, and a
    // shape that helper already accepts. The nested payload (attempts, retry_at,
    // file, quality) is ~110 bytes an episode that no library list renders.
    let slim_status = se
        .get("status")
        .and_then(|v| v.as_str())
        .expect("the slim status is a bare label");
    let full_status = fe.get("status").expect("full status");
    assert!(
        full_status.is_object(),
        "the fixture must carry a data-bearing status or this proves nothing: {full_status}"
    );
    let full_label = full_status
        .as_object()
        .and_then(|m| m.keys().next().cloned())
        .unwrap_or_default();
    assert_eq!(
        slim_status, full_label,
        "the label must be the real variant name"
    );
    // `monitored` is read by the season toggles on the same page.
    assert!(se.contains_key("monitored"));

    // The weight is gone.
    for key in ["file", "media_info", "title", "air_date"] {
        assert!(
            !se.contains_key(key),
            "`{key}` is never read by a library list and must not be shipped"
        );
    }
    assert!(
        se.len() < fe.len(),
        "the projection must be smaller: slim={} full={}",
        se.len(),
        fe.len()
    );

    // Series-level fields are untouched — the page renders title, poster, year
    // and the monitored flag from them.
    assert_eq!(slim[0]["title"], full[0]["title"]);
    assert_eq!(slim[0]["id"], full[0]["id"]);
    assert_eq!(slim[0]["monitored"], full[0]["monitored"]);

    // Seasons stay whole: tens of them, not thousands.
    assert_eq!(slim[0]["seasons"], full[0]["seasons"]);
}

/// An unknown or absent `view` returns the full shape, so an old client that
/// knows nothing about this parameter is unaffected.
#[tokio::test]
async fn an_unknown_view_returns_the_full_shape() {
    let h = harness().await;
    let (_series, _episode) = seed(&h.store).await;
    let (_, full) = call(h.http.routes(), "GET", "/series", None).await;
    let (_, odd) = call(h.http.routes(), "GET", "/series?view=nonsense", None).await;
    assert_eq!(odd, full, "an unrecognised view must not silently trim");
}

// --- bulk (SKADI-T-0696) ---

/// A series named `title` under `root`, with episodes from `eps`
/// `(number, aired, monitored, status)` in season 1.
async fn seed_series(
    store: &Store,
    tvdb: u64,
    title: &str,
    root: &str,
    eps: &[(u16, bool, bool, AcquisitionStatus)],
) -> SeriesId {
    let series = skadi_tv::Series::new(
        skadi_core::ExternalIds {
            tvdb: Some(TvdbId(tvdb)),
            ..Default::default()
        },
        title,
        skadi_core::ProfileId::new(),
        skadi_core::RootFolder::new(root),
    );
    store.upsert_series(&series).await.unwrap();
    let today = chrono::Utc::now().date_naive();
    for (n, aired, monitored, status) in eps {
        let mut ep = skadi_tv::Episode::missing(series.id, 1, *n);
        ep.air_date = Some(if *aired {
            today - chrono::Duration::days(30)
        } else {
            today + chrono::Duration::days(30)
        });
        ep.monitored = *monitored;
        ep.status = status.clone();
        store.upsert_episode(&ep).await.unwrap();
    }
    series.id
}

fn imported_at(path: std::path::PathBuf) -> AcquisitionStatus {
    AcquisitionStatus::Imported {
        file: skadi_core::FileRef { path },
        quality: skadi_core::QualityId::new(),
        score: 0,
        at: chrono::Utc::now(),
    }
}

async fn bulk(h: &Harness, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    call(h.http.routes(), "POST", "/series/bulk", Some(body)).await
}

#[tokio::test]
async fn bulk_unmonitors_and_monitors_many_series_in_one_request() {
    let h = harness().await;
    let mut ids = Vec::new();
    for n in 0..20u64 {
        let id = seed_series(
            &h.store,
            100 + n,
            &format!("Show {n}"),
            "/library/television",
            &[],
        )
        .await;
        ids.push(id.to_string());
    }
    let (s, report) = bulk(&h, serde_json::json!({ "ids": ids, "action": "unmonitor" })).await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["done"].as_array().unwrap().len(), 20);
    let (_, unmon) = call(h.http.routes(), "GET", "/series?monitored=false", None).await;
    assert_eq!(unmon.as_array().unwrap().len(), 20);

    let ghost = SeriesId::new().to_string();
    let (s, report) = bulk(
        &h,
        serde_json::json!({ "ids": [ids[0], ghost], "action": "monitor" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["done"], serde_json::json!([ids[0]]));
    assert_eq!(report["not_found"], serde_json::json!([ghost]));
    let (_, mon) = call(h.http.routes(), "GET", "/series?monitored=true", None).await;
    assert_eq!(mon.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn bulk_refuses_a_malformed_request() {
    let h = harness().await;
    for body in [
        serde_json::json!({ "ids": [], "action": "monitor" }),
        serde_json::json!({ "ids": ["x"], "action": "monitor" }),
        serde_json::json!({ "ids": [SeriesId::new().to_string()], "action": "nuke" }),
    ] {
        let (s, got) = bulk(&h, body.clone()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body} → {got}");
    }
}

/// Search starts the manual acquire for each monitored, aired episode that is
/// not imported and not in flight; the domain must be enabled.
#[tokio::test]
async fn bulk_search_starts_runs_for_wanted_episodes_only() {
    let h = harness().await;
    let busy = AcquisitionStatus::Searching {
        since: chrono::Utc::now(),
        attempts: 1,
    };
    let wanted = seed_series(
        &h.store,
        1,
        "Wanted",
        "/library/television",
        &[
            (1, true, true, AcquisitionStatus::Missing),
            (2, true, true, AcquisitionStatus::Missing),
            (3, false, true, AcquisitionStatus::Missing), // not aired
            (4, true, false, AcquisitionStatus::Missing), // unmonitored
            (
                5,
                true,
                true,
                imported_at("/library/television/x.mkv".into()),
            ),
            (6, true, true, busy.clone()),
        ],
    )
    .await;
    let done = seed_series(
        &h.store,
        2,
        "Done",
        "/library/television",
        &[(
            1,
            true,
            true,
            imported_at("/library/television/y.mkv".into()),
        )],
    )
    .await;
    let body =
        serde_json::json!({ "ids": [wanted.to_string(), done.to_string()], "action": "search" });

    let (s, got) = bulk(&h, body.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["error"], "domain_disabled");

    set_domain(&h.store, true).await;
    let (s, report) = bulk(&h, body).await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert_eq!(report["searches_started"], 2);
    assert_eq!(report["done"], serde_json::json!([wanted.to_string()]));
    assert_eq!(report["skipped"][0]["id"], done.to_string());
}

#[tokio::test]
async fn bulk_delete_removes_rows_and_only_asked_for_files() {
    let h = harness().await;
    let root = std::env::temp_dir().join(format!("skadi-tv-bulk-{}", uuid::Uuid::new_v4()));
    let mut files = Vec::new();
    let mut ids = Vec::new();
    for (n, name) in [(1u64, "One"), (2, "Two")] {
        let dir = root.join(name).join("Season 01");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("e01.mkv");
        std::fs::write(&f, b"video").unwrap();
        let id = seed_series(
            &h.store,
            n,
            name,
            root.to_str().unwrap(),
            &[(1, true, true, imported_at(f.clone()))],
        )
        .await;
        files.push(f);
        ids.push(id.to_string());
    }
    let (s, report) = bulk(
        &h,
        serde_json::json!({ "ids": [ids[0]], "action": "delete", "delete_files": true }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert!(!files[0].exists(), "the episode file went");
    assert!(!root.join("One").exists(), "the emptied folders are pruned");
    assert!(root.exists(), "the root stays");

    let (s, report) = bulk(
        &h,
        serde_json::json!({ "ids": [ids[1]], "action": "delete" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{report}");
    assert!(files[1].exists(), "no delete_files → the file stays");
    let (_, left) = call(h.http.routes(), "GET", "/series", None).await;
    assert_eq!(left.as_array().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// SKADI-T-0744: the new-imports resolver names an episode's series and
/// `SxxEyy`, and hides it by the household policy — tested with throwaway
/// non-admin members, since an admin passes every rule.
#[tokio::test]
async fn new_imports_resolve_episodes_by_the_member_policy() {
    use skadi_api::LibraryProvider;
    use skadi_api::household::{MaxRating, Member, Policy, Role};
    let h = harness().await;
    set_domain(&h.store, true).await;
    let mut series = skadi_tv::Series::new(
        skadi_core::ExternalIds {
            tvdb: Some(TvdbId(1234)),
            ..Default::default()
        },
        "Severance",
        skadi_core::ProfileId::new(),
        skadi_core::RootFolder::new("/library/television"),
    );
    series.year = Some(2022);
    series.content_rating = Some("TV-MA".into());
    series.genres = vec!["Drama".into()];
    h.store.upsert_series(&series).await.unwrap();
    let mut e1 = skadi_tv::Episode::missing(series.id, 1, 1);
    e1.title = Some("Good News About Hell".into());
    let e2 = skadi_tv::Episode::missing(series.id, 1, 2);
    h.store.upsert_episode(&e1).await.unwrap();
    h.store.upsert_episode(&e2).await.unwrap();

    let lib = skadi_tv::TelevisionLibrary::new(h.store.clone());
    let refs = vec![
        e1.id.to_string(),
        e2.id.to_string(),
        uuid::Uuid::new_v4().to_string(),
    ];
    let who = |role: Role, ceiling: Option<&str>, blocked_genres: &[&str]| Member {
        role,
        policy: Policy {
            max_rating: MaxRating {
                movie: None,
                series: ceiling.map(str::to_string),
            },
            blocked_genres: blocked_genres.iter().map(|g| (*g).to_string()).collect(),
            ..Policy::default()
        },
        ..Member::open_mode_admin()
    };

    let got = lib
        .resolve_imports(&Member::open_mode_admin(), &refs)
        .await
        .unwrap();
    assert_eq!(got.len(), 2, "both real episodes resolve: {got:?}");
    let first = &got[&e1.id.to_string()];
    assert_eq!(first.item_id, series.id.to_string());
    assert_eq!(first.title, "Severance");
    assert_eq!(first.episode.as_deref(), Some("S01E01"));
    assert_eq!(first.episode_title.as_deref(), Some("Good News About Hell"));
    assert_eq!(got[&e2.id.to_string()].episode.as_deref(), Some("S01E02"));

    let kid = lib
        .resolve_imports(&who(Role::Kid, Some("TV-PG"), &[]), &refs)
        .await
        .unwrap();
    assert!(kid.is_empty(), "a TV-MA series is hidden from a TV-PG kid");
    let kid_ma = lib
        .resolve_imports(&who(Role::Kid, Some("TV-MA"), &[]), &refs)
        .await
        .unwrap();
    assert_eq!(kid_ma.len(), 2);
    let no_drama = lib
        .resolve_imports(&who(Role::Member, None, &["drama"]), &refs)
        .await
        .unwrap();
    assert!(no_drama.is_empty(), "a blocked genre hides the series");
}

// --- ETag / 304 (SKADI-T-0808) ---

/// GET `uri` with an optional `If-None-Match`: the status and the `ETag`.
async fn get_tagged(
    router: Router,
    uri: &str,
    if_none_match: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(t) = if_none_match {
        builder = builder.header("if-none-match", t);
    }
    let res = router
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let tag = res
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (res.status(), tag)
}

/// The summary list answers 304 to its own tag, a new tag when the list
/// changes, and never shares a tag between members.
#[tokio::test]
async fn the_summary_list_is_revalidated_by_etag_per_member() {
    use skadi_api::household::{Member, Role};
    let h = harness().await;
    let (_series, episode) = seed(&h.store).await;
    let uri = "/series?view=summary";

    let (s, tag) = get_tagged(h.http.routes(), uri, None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!tag.is_empty(), "the list carries an ETag");
    let (s, again) = get_tagged(h.http.routes(), uri, Some(&tag)).await;
    assert_eq!(s, StatusCode::NOT_MODIFIED, "unchanged: 304");
    assert_eq!(again, tag);

    // Another member with the same view of the library still gets a 200 and
    // a tag of their own.
    let other = Member {
        id: "member-2".into(),
        role: Role::Member,
        ..Member::open_mode_admin()
    };
    let routes = h.http.routes().layer(axum::Extension(other));
    let (s, theirs) = get_tagged(routes, uri, Some(&tag)).await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(theirs, tag);

    // An episode status the list shows changes: a new tag, and a 200.
    h.store
        .set_episode_status(
            episode,
            AcquisitionStatus::Failed {
                attempts: 1,
                reason: skadi_core::FailureReason::NoSuitableRelease,
                retry_at: None,
                searched_for: None,
            },
        )
        .await
        .unwrap();
    let (s, changed) = get_tagged(h.http.routes(), uri, Some(&tag)).await;
    assert_eq!(s, StatusCode::OK, "changed: the full list");
    assert_ne!(changed, tag);
}

// --- posters served by Skadi (SKADI-T-0809) ---

/// The summary list gives a same-origin `poster_src`, and the route serves
/// the poster, fetched once (stub fetcher, no network).
#[tokio::test]
async fn the_series_poster_is_listed_and_served_by_skadi() {
    use skadi_api::posters::{FixedFetch, IMMUTABLE, PosterCache};
    let h = harness().await;
    let (series_id, _) = seed(&h.store).await;
    let mut series = h.store.get_series(series_id).await.unwrap().unwrap();
    series.poster_url = Some("https://artworks.example.org/banners/v4/series/1/poster.jpg".into());
    h.store.upsert_series(&series).await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let fetch = Arc::new(FixedFetch::png(680, 1000));
    let cache = Arc::new(PosterCache::new(dir.path(), 1 << 30, fetch.clone()));
    let http = h.http.clone().with_posters(cache);

    for uri in ["/series?view=summary", "/series"] {
        let (_, list) = call(http.routes(), "GET", uri, None).await;
        let src = list[0]["poster_src"].as_str().expect("poster_src");
        assert!(
            src.starts_with(&format!("/api/v1/series/{series_id}/poster/")),
            "{uri}: {src}"
        );
    }
    let (_, list) = call(http.routes(), "GET", "/series?view=summary", None).await;
    let route = list[0]["poster_src"]
        .as_str()
        .unwrap()
        .trim_start_matches("/api/v1")
        .to_string();
    for _ in 0..2 {
        let res = http
            .routes()
            .oneshot(Request::builder().uri(&route).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["cache-control"], IMMUTABLE);
    }
    assert_eq!(fetch.calls(), 1);
}

/// SKADI-T-0834: setting an episode, or its series, to monitored again ends
/// the wait of a failed episode and keeps its attempt count. Unmonitoring
/// does not.
#[tokio::test]
async fn monitoring_an_episode_or_its_series_again_ends_a_failed_wait() {
    let h = harness().await;
    let (series, episode) = seed(&h.store).await;
    let ahead = chrono::Utc::now() + chrono::Duration::hours(24);
    let failed = AcquisitionStatus::Failed {
        reason: skadi_core::FailureReason::NoSuitableRelease,
        retry_at: Some(ahead),
        attempts: 3,
        searched_for: Some("0123456789abcdef".into()),
    };
    let status = || async { h.store.get_episode(episode).await.unwrap().unwrap().status };
    let due = |s: AcquisitionStatus| {
        matches!(s, AcquisitionStatus::Failed { retry_at: Some(t), attempts: 3, .. }
            if t <= chrono::Utc::now())
    };
    let ep_path = format!("/series/{series}/episodes/{episode}/monitor");
    let series_path = format!("/series/{series}");
    let monitor_ep = |m: bool| {
        call(
            h.http.routes(),
            "POST",
            &ep_path,
            Some(serde_json::json!({ "monitored": m })),
        )
    };
    let patch_series = |m: bool| {
        call(
            h.http.routes(),
            "PATCH",
            &series_path,
            Some(serde_json::json!({ "monitored": m })),
        )
    };

    // The episode: unmonitor leaves the wait, monitor again ends it.
    h.store
        .set_episode_status(episode, failed.clone())
        .await
        .unwrap();
    assert_eq!(monitor_ep(true).await.0, StatusCode::NO_CONTENT);
    assert_eq!(status().await, failed, "already monitored: no change");
    assert_eq!(monitor_ep(false).await.0, StatusCode::NO_CONTENT);
    assert_eq!(status().await, failed);
    assert_eq!(monitor_ep(true).await.0, StatusCode::NO_CONTENT);
    assert!(due(status().await));

    // The series: the same.
    h.store
        .set_episode_status(episode, failed.clone())
        .await
        .unwrap();
    assert_eq!(patch_series(true).await.0, StatusCode::OK);
    assert_eq!(status().await, failed, "already monitored: no change");
    assert_eq!(patch_series(false).await.0, StatusCode::OK);
    assert_eq!(status().await, failed);
    assert_eq!(patch_series(true).await.0, StatusCode::OK);
    assert!(due(status().await));
}
