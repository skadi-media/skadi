//! Library + activity endpoint tests (SKADI-T-0055).

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use skadi_api::{
    AppState, Config, DomainDescriptor, LibraryEditionDto, LibraryItemDto, LibraryProvider,
};
use skadi_core::{MediaKind, Result as SkadiResult};
use skadi_store::DomainStateRepo;
use skadi_testsupport::TestDb;

fn item(id: &str, title: &str, monitored: bool) -> LibraryItemDto {
    LibraryItemDto {
        kind: "movie".into(),
        id: id.into(),
        title: title.into(),
        year: Some(1999),
        monitored,
        editions: vec![LibraryEditionDto {
            id: format!("{id}-ed"),
            kind: "theatrical".into(),
            kind_name: None,
            status_kind: "missing".into(),
            monitored: true,
            quality: None,
            quality_name: None,
            media_info: None,
        }],
    }
}

struct FakeLib;

#[async_trait]
impl LibraryProvider for FakeLib {
    fn domain(&self) -> &str {
        "movies"
    }
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn items(&self, monitored: Option<bool>) -> SkadiResult<Vec<LibraryItemDto>> {
        let all = vec![
            item("m1", "The Matrix", true),
            item("m2", "Old Yeller", false),
        ];
        Ok(match monitored {
            Some(m) => all.into_iter().filter(|i| i.monitored == m).collect(),
            None => all,
        })
    }
}

async fn state(enabled: bool) -> (Arc<AppState>, TestDb) {
    state_with(enabled, vec![Arc::new(FakeLib)]).await
}

async fn state_with(
    enabled: bool,
    providers: Vec<Arc<dyn LibraryProvider>>,
) -> (Arc<AppState>, TestDb) {
    // Postgres-default isolated DB (SQLite fallback). Caller keeps the `TestDb`
    // guard alive for the test's duration (SKADI-T-0077).
    let db = TestDb::new_store_only().await;
    if enabled {
        db.store.set_enabled("movies", true).await.unwrap();
    }
    let config = Config {
        database_url: db.url().to_string(),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        bearer_token: None,
    };
    let state = AppState::new_full(
        config,
        Some(db.store.clone()),
        vec![DomainDescriptor {
            name: "movies".into(),
            kind: MediaKind::Movie,
        }],
        providers,
    );
    (state, db)
}

/// A library with editions in a spread of statuses, for the `/wanted` view.
struct WantedLib;

fn ed(status: &str) -> LibraryEditionDto {
    LibraryEditionDto {
        id: format!("ed-{status}"),
        kind: "theatrical".into(),
        kind_name: None,
        status_kind: status.into(),
        monitored: true,
        quality: None,
        quality_name: None,
        media_info: None,
    }
}

fn item_eds(id: &str, title: &str, monitored: bool, eds: Vec<LibraryEditionDto>) -> LibraryItemDto {
    LibraryItemDto {
        kind: "movie".into(),
        id: id.into(),
        title: title.into(),
        year: Some(2020),
        monitored,
        editions: eds,
    }
}

#[async_trait]
impl LibraryProvider for WantedLib {
    fn domain(&self) -> &str {
        "movies"
    }
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn items(&self, monitored: Option<bool>) -> SkadiResult<Vec<LibraryItemDto>> {
        let all = vec![
            // wanted: one missing edition (the imported one is dropped).
            item_eds(
                "m1",
                "The Matrix",
                true,
                vec![ed("missing"), ed("imported")],
            ),
            // satisfied: fully imported → not wanted.
            item_eds("m2", "Done Movie", true, vec![ed("imported")]),
            // wanted: a failed (retrying) edition.
            item_eds("m3", "Flaky Film", true, vec![ed("failed")]),
            // not wanted: unmonitored, even though it's missing.
            item_eds("m4", "Unwatched", false, vec![ed("missing")]),
            // satisfied: cutoff met.
            item_eds("m5", "Peak Film", true, vec![ed("cutoff")]),
        ];
        Ok(match monitored {
            Some(m) => all.into_iter().filter(|i| i.monitored == m).collect(),
            None => all,
        })
    }
}

async fn call(state: &Arc<AppState>, uri: &str) -> (StatusCode, serde_json::Value) {
    call_method(state, "GET", uri).await
}

/// Like [`call_method`] but also returns the response headers (for `X-Total-Count`).
async fn call_full(
    state: &Arc<AppState>,
    method: &str,
    uri: &str,
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    let res = skadi_api::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, json)
}

async fn call_method(
    state: &Arc<AppState>,
    method: &str,
    uri: &str,
) -> (StatusCode, serde_json::Value) {
    let res = skadi_api::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test]
async fn library_aggregates_enabled_domains() {
    let (state, _db) = state(true).await;
    let (s, body) = call(&state, "/api/v1/library").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 2);
    let first = &body[0];
    assert_eq!(first["kind"], "movie");
    assert_eq!(first["editions"][0]["status_kind"], "missing");
}

#[tokio::test]
async fn disabled_domain_contributes_nothing() {
    let (state, _db) = state(false).await;
    let (s, body) = call(&state, "/api/v1/library").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn library_filters_monitored_and_query_and_kind() {
    let (state, _db) = state(true).await;

    let (_, mon) = call(&state, "/api/v1/library?monitored=true").await;
    assert_eq!(mon.as_array().unwrap().len(), 1);
    assert_eq!(mon[0]["title"], "The Matrix");

    let (_, q) = call(&state, "/api/v1/library?q=yeller").await;
    assert_eq!(q.as_array().unwrap().len(), 1);
    assert_eq!(q[0]["title"], "Old Yeller");

    // Wrong kind → empty; right kind → all.
    let (_, none) = call(&state, "/api/v1/library?kind=series").await;
    assert_eq!(none.as_array().unwrap().len(), 0);
    let (_, all) = call(&state, "/api/v1/library?kind=movie").await;
    assert_eq!(all.as_array().unwrap().len(), 2);

    // Pagination.
    let (_, page) = call(&state, "/api/v1/library?limit=1&offset=1").await;
    assert_eq!(page.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn wanted_lists_only_unsatisfied_monitored_editions_with_a_summary() {
    let (state, _db) = state_with(true, vec![Arc::new(WantedLib)]).await;
    let (s, body) = call(&state, "/api/v1/wanted").await;
    assert_eq!(s, StatusCode::OK);

    // m1 (missing) and m3 (failed) are wanted; m2/m5 satisfied, m4 unmonitored.
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "two wanted items: {body}");
    let titles: Vec<&str> = items.iter().map(|i| i["title"].as_str().unwrap()).collect();
    // Title order with the article dropped (SKADI-T-0737): "The Matrix" files
    // under M, after "Flaky Film", though the provider lists it first.
    assert_eq!(titles, ["Flaky Film", "The Matrix"]);
    assert_eq!(items[1]["sort_title"], "matrix");

    // m1's imported edition is dropped — only the missing one remains.
    let m1 = items.iter().find(|i| i["title"] == "The Matrix").unwrap();
    assert_eq!(m1["editions"].as_array().unwrap().len(), 1);
    assert_eq!(m1["editions"][0]["status_kind"], "missing");

    // Summary tallies the whole wanted set.
    assert_eq!(body["summary"]["items"], 2);
    assert_eq!(body["summary"]["editions"], 2);
    assert_eq!(body["summary"]["by_status"]["missing"], 1);
    assert_eq!(body["summary"]["by_status"]["failed"], 1);
    assert!(body["summary"]["by_status"].get("imported").is_none());
}

#[tokio::test]
async fn wanted_honors_kind_query_and_pagination() {
    let (state, _db) = state_with(true, vec![Arc::new(WantedLib)]).await;

    // Wrong kind → no items (summary zero).
    let (_, none) = call(&state, "/api/v1/wanted?kind=series").await;
    assert_eq!(none["items"].as_array().unwrap().len(), 0);
    assert_eq!(none["summary"]["items"], 0);

    // q filters by title.
    let (_, q) = call(&state, "/api/v1/wanted?q=flaky").await;
    assert_eq!(q["items"].as_array().unwrap().len(), 1);
    assert_eq!(q["items"][0]["title"], "Flaky Film");
    // Summary reflects the post-q set.
    assert_eq!(q["summary"]["items"], 1);

    // Pagination over the wanted items; summary still counts the full set.
    let (_, page) = call(&state, "/api/v1/wanted?limit=1&offset=1").await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["summary"]["items"], 2);
}

#[tokio::test]
async fn wanted_is_empty_for_a_disabled_domain() {
    let (state, _db) = state_with(false, vec![Arc::new(WantedLib)]).await;
    let (s, body) = call(&state, "/api/v1/wanted").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);
    assert_eq!(body["summary"]["items"], 0);
}

#[tokio::test]
async fn search_all_accepts_and_pokes_the_sweep_trigger() {
    let (state, _db) = state(true).await;

    // A subscriber stands in for a running worker: it must observe the poke.
    let watcher = skadi_hunter::trigger::subscribe();
    assert!(
        !watcher.has_changed().unwrap(),
        "no request before the call"
    );

    let (s, body) = call_method(&state, "POST", "/api/v1/search-all").await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(body["status"], "sweep requested");

    // The endpoint bumped the trigger every worker watches.
    assert!(
        watcher.has_changed().unwrap(),
        "POST /search-all should poke the sweep trigger"
    );
}

#[tokio::test]
async fn history_endpoint_filters_paginates_reports_total_and_counts() {
    use skadi_store::{HistoryEntry, HistoryRepo};

    let (state, db) = state(true).await;
    let mk = |id: &str, secs: i64, kind: &str, ev: &str| HistoryEntry {
        id: id.into(),
        at: chrono::DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap(),
        kind: kind.into(),
        acquirable_ref: "ref-1".into(),
        label: id.into(),
        event: ev.into(),
        detail: None,
        reason_code: None,
        upgrade: false,
    };
    for e in [
        mk("g1", 0, "movie", "grabbed"),
        mk("i1", 10, "movie", "imported"),
        mk("f1", 20, "audiobook", "failed"),
    ] {
        db.store.record_history(&e).await.unwrap();
    }

    // Filter by event → one row, total header reflects the filtered count.
    let (s, hdrs, body) = call_full(&state, "GET", "/api/v1/history?event=imported").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["event"], "imported");
    assert_eq!(hdrs.get("x-total-count").unwrap(), "1");

    // Filter by kind.
    let (_, _, body) = call_full(&state, "GET", "/api/v1/history?kind=audiobook").await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["id"], "f1");

    // No filter → all three; total header = 3.
    let (_, hdrs, body) = call_full(&state, "GET", "/api/v1/history").await;
    assert_eq!(body.as_array().unwrap().len(), 3);
    assert_eq!(hdrs.get("x-total-count").unwrap(), "3");

    // Pagination caps the page but the total stays the full match count.
    let (_, hdrs, body) = call_full(&state, "GET", "/api/v1/history?limit=1").await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(hdrs.get("x-total-count").unwrap(), "3");
    assert_eq!(body[0]["id"], "f1", "newest first");

    // A malformed timestamp is a 400, not a silent ignore.
    let (s, _, _) = call_full(&state, "GET", "/api/v1/history?since=not-a-date").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Counts endpoint tallies by event.
    let (s, body) = call(&state, "/api/v1/history/counts").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["total"], 3);
    assert_eq!(body["grabbed"], 1);
    assert_eq!(body["imported"], 1);
    assert_eq!(body["failed"], 1);

    let _ = db; // hold the TestDb guard to the end
}

#[tokio::test]
async fn history_detail_and_blocklist_and_search() {
    use skadi_store::{
        BlocklistRepo, DecisionEntry, DecisionHistoryRepo, HistoryEntry, HistoryRepo,
    };

    let (state, db) = state(true).await;

    // A failed history row for an item, plus the decision that recorded the
    // grabbed release's stable key.
    db.store
        .record_history(&HistoryEntry {
            id: "h1".into(),
            at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            kind: "movie".into(),
            acquirable_ref: "ed-7".into(),
            label: "The Matrix".into(),
            event: "failed".into(),
            detail: Some("ImportFailed".into()),
            reason_code: Some("import_failed".into()),
            upgrade: false,
        })
        .await
        .unwrap();
    db.store
        .record_decision(&DecisionEntry {
            id: "d1".into(),
            at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            kind: "movie".into(),
            acquirable_ref: "ed-7".into(),
            title: "The Matrix 1080p".into(),
            quality: Some("Bluray-1080p".into()),
            decision: Some("Accept".into()),
            format_score: 0,
            explanation: "{}".into(),
            release_key: Some("btih:dead".into()),
        })
        .await
        .unwrap();

    // Detail: found, with the structured reason code.
    let (s, body) = call(&state, "/api/v1/history/h1").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["id"], "h1");
    assert_eq!(body["acquirable_ref"], "ed-7");
    assert_eq!(body["event"], "failed");
    assert_eq!(body["reason_code"], "import_failed");

    // The list filters on the structured reason code.
    let (_, _, filtered) =
        call_full(&state, "GET", "/api/v1/history?reason_code=import_failed").await;
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["id"], "h1");
    let (_, _, none) =
        call_full(&state, "GET", "/api/v1/history?reason_code=download_failed").await;
    assert_eq!(none.as_array().unwrap().len(), 0);

    // Detail: 404 for unknown id.
    let (s, _) = call(&state, "/api/v1/history/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Blocklist-and-search: blocklists the grabbed release_key + reports a sweep.
    let (s, body) = call_method(&state, "POST", "/api/v1/history/h1/blocklist-and-search").await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(body["blocklisted"], true);
    assert_eq!(body["release_key"], "btih:dead");
    assert_eq!(body["sweep_requested"], true);

    // The release is now actually on the blocklist.
    assert!(db.store.is_blocked("btih:dead").await.unwrap());

    // For an item with no decision on record, it still kicks the sweep but
    // blocklists nothing.
    db.store
        .record_history(&HistoryEntry {
            id: "h2".into(),
            at: chrono::DateTime::from_timestamp(1_700_000_100, 0).unwrap(),
            kind: "movie".into(),
            acquirable_ref: "ed-none".into(),
            label: "No Decision".into(),
            event: "failed".into(),
            detail: None,
            reason_code: None,
            upgrade: false,
        })
        .await
        .unwrap();
    let (s, body) = call_method(&state, "POST", "/api/v1/history/h2/blocklist-and-search").await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(body["blocklisted"], false);
    assert_eq!(body["sweep_requested"], true);

    let _ = db;
}

#[tokio::test]
async fn activity_reflects_the_in_flight_tracker() {
    let (state, _db) = state(true).await;

    let key = "ref-activity-test-0055";
    skadi_hunter::tracker().finish(key);

    let (s, before) = call(&state, "/api/v1/activity").await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        !before
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["acquirable_ref"] == key)
    );

    skadi_hunter::tracker().start("run-xyz", MediaKind::Movie, key);
    let (_, after) = call(&state, "/api/v1/activity").await;
    let entry = after
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["acquirable_ref"] == key)
        .expect("seeded run present");
    assert_eq!(entry["run_id"], "run-xyz");
    assert_eq!(entry["current_stage"], "running");
    assert!(entry["started_at"].is_string());

    skadi_hunter::tracker().finish(key);
}

/// `/activity` names the item, merges its transfer's size / progress / ETA
/// from the download row, and filters by kind and stage (SKADI-T-0690). The
/// old fields are untouched, so older clients keep working.
#[tokio::test]
async fn activity_carries_title_and_transfer_and_filters() {
    use skadi_store::{DownloadJobRepo, DownloadProgress, NewDownloadJob};
    let (state, db) = state(true).await;
    let movie = "ref-activity-0690-movie";
    let show = "ref-activity-0690-show";
    let t = skadi_hunter::tracker();
    t.finish(movie);
    t.finish(show);

    let job = db
        .store
        .enqueue(&NewDownloadJob {
            acquirable_ref: "Movie.0690.1080p".into(),
            source: "magnet:?xt=urn:btih:0690".into(),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    db.store
        .set_download_target(&job.id, "movie", movie)
        .await
        .unwrap();
    db.store
        .update_progress(
            &job.id,
            &DownloadProgress {
                progress_bytes: 250,
                total_bytes: 1000,
                info_hash: None,
                down_speed_bps: Some(4096),
                up_speed_bps: None,
                uploaded_bytes: None,
                peers: None,
                peers_seen: None,
                eta_seconds: Some(90),
                client_state: None,
            },
        )
        .await
        .unwrap();

    t.start("run-0690-m", MediaKind::Movie, movie);
    t.set_title(movie, Some("Movie 0690".into()));
    t.set_stage(movie, "downloading");
    t.start("run-0690-s", MediaKind::Series, show);
    t.set_stage(show, "searching");

    let (s, all) = call(&state, "/api/v1/activity").await;
    assert_eq!(s, StatusCode::OK);
    let m = all
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["acquirable_ref"] == movie)
        .expect("movie run listed");
    assert_eq!(m["run_id"], "run-0690-m");
    assert_eq!(m["kind"], "Movie");
    assert_eq!(m["current_stage"], "downloading");
    assert_eq!(m["title"], "Movie 0690");
    assert_eq!(m["download_id"], job.id.as_str());
    assert_eq!(m["size_bytes"], 1000);
    assert_eq!(m["downloaded_bytes"], 250);
    assert_eq!(m["eta_seconds"], 90);
    assert_eq!(m["down_speed_bps"], 4096);

    let refs = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["acquirable_ref"].as_str())
            .filter(|r| r.contains("0690"))
            .map(str::to_string)
            .collect()
    };
    let (_, movies) = call(&state, "/api/v1/activity?kind=movie").await;
    assert_eq!(refs(&movies), vec![movie.to_string()]);
    let (_, searching) = call(&state, "/api/v1/activity?stage=searching").await;
    assert_eq!(refs(&searching), vec![show.to_string()]);
    let (_, tv) = call(&state, "/api/v1/activity?kind=tv&stage=searching").await;
    assert_eq!(refs(&tv), vec![show.to_string()]);
    let (s, _) = call(&state, "/api/v1/activity?kind=film").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    t.finish(movie);
    t.finish(show);
}

/// Every list endpoint the UI renders carries the paging envelope
/// (SKADI-T-0494 / SKADI-T-0468).
///
/// The ticket recorded "only `/history` sends X-Total-Count", found by P6. That
/// is no longer true — all of them do — and this pins it, so a list endpoint
/// added without paging fails here rather than being discovered when a page
/// takes seconds on a prod-sized library.
///
/// `X-Total-Count` is the whole point: without it a client cannot render page
/// controls, so it pages blind and either shows no pager or a wrong one.
#[tokio::test]
async fn every_list_endpoint_sends_a_total_count() {
    let (state, _db) = state(true).await;
    for uri in [
        "/api/v1/library",
        "/api/v1/wanted",
        "/api/v1/history",
        "/api/v1/traces",
        "/api/v1/decisions",
        "/api/v1/downloads",
        "/api/v1/blocklist",
    ] {
        let (status, headers, _body) = call_full(&state, "GET", uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(
            headers.contains_key("x-total-count"),
            "{uri} has no X-Total-Count, so a client cannot page it"
        );
    }
}

/// The bound must reach the response, not just be accepted and ignored.
#[tokio::test]
async fn a_limit_actually_limits() {
    let (state, _db) = state(true).await;
    for uri in [
        "/api/v1/library?limit=1",
        "/api/v1/wanted?limit=1",
        "/api/v1/history?limit=1",
        "/api/v1/traces?limit=1",
        "/api/v1/decisions?limit=1",
        "/api/v1/downloads?limit=1",
    ] {
        let (status, _h, body) = call_full(&state, "GET", uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        // The shape differs per endpoint (bare array vs `{items: []}`), so count
        // whichever array the response actually carries.
        let n = body
            .as_array()
            .map(Vec::len)
            .or_else(|| body.get("items").and_then(|i| i.as_array()).map(Vec::len))
            .unwrap_or_else(|| panic!("{uri}: no array in {body}"));
        assert!(n <= 1, "{uri} returned {n} rows for limit=1");
    }
}

/// Each `/downloads` row says when it was enqueued, in a fixed-width UTC form
/// that sorts as a string — the web "Added" sort compares it lexically
/// (SKADI-T-0686).
#[tokio::test]
async fn each_download_row_carries_a_sortable_created_at() {
    use skadi_store::{DownloadJobRepo, NewDownloadJob};
    let (state, db) = state(true).await;
    let job = db
        .store
        .enqueue(&NewDownloadJob {
            acquirable_ref: "ref-added-0686".into(),
            source: "magnet:?xt=urn:btih:0686".into(),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();

    let (status, body) = call(&state, "/api/v1/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == job.id.as_str())
        .expect("the enqueued job is listed");
    let created = row["created_at"].as_str().expect("created_at is a string");
    assert_eq!(
        created,
        job.created_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    // `YYYY-MM-DDTHH:MM:SS.mmmZ`: always 24 characters, always UTC.
    assert_eq!(created.len(), 24, "{created}");
    assert!(created.ends_with('Z'), "{created}");
}

/// A finished transfer carries what a manual import of it needs (SKADI-T-0689):
/// the grab's kind (as the import endpoint takes it) and target, the path to
/// scan, and how the import went. A row without a known target, or still
/// downloading, carries none.
#[tokio::test]
async fn a_finished_download_carries_its_manual_import_facts() {
    use skadi_store::{DownloadJobRepo, ImportState, NewDownloadJob};
    let (state, db) = state(true).await;
    let enqueue = |name: &'static str| {
        let store = db.store.clone();
        async move {
            store
                .enqueue(&NewDownloadJob {
                    acquirable_ref: format!("{name}.Release.1080p"),
                    source: format!("magnet:?xt=urn:btih:{name}0689"),
                    category: None,
                    incomplete_dir: Some("/dl/incomplete".into()),
                    complete_dir: Some("/dl/complete".into()),
                })
                .await
                .unwrap()
        }
    };
    // Failed import of a season pack: files under one folder of its own.
    let failed = enqueue("failed").await;
    db.store
        .mark_complete(
            &failed.id,
            &[
                "/dl/complete/Show.S01/E01.mkv".into(),
                "/dl/complete/Show.S01/E02.mkv".into(),
            ],
        )
        .await
        .unwrap();
    db.store
        .set_download_target(&failed.id, "tv", "season-abc-1")
        .await
        .unwrap();
    db.store
        .set_download_import(&failed.id, ImportState::Failed, Some("no episode matched"))
        .await
        .unwrap();
    // Just finished, no outcome yet: the hunter's to import.
    let fresh = enqueue("fresh").await;
    db.store
        .mark_complete(&fresh.id, &["/dl/complete/Movie.mkv".into()])
        .await
        .unwrap();
    db.store
        .set_download_target(&fresh.id, "movie", "ed-fresh")
        .await
        .unwrap();
    // Finished but from before the target was recorded.
    let legacy = enqueue("legacy").await;
    db.store
        .mark_complete(&legacy.id, &["/dl/complete/Old.mkv".into()])
        .await
        .unwrap();
    // Still queued, with a target.
    let queued = enqueue("queued").await;
    db.store
        .set_download_target(&queued.id, "movie", "ed-q")
        .await
        .unwrap();

    let (status, body) = call(&state, "/api/v1/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let row = |id: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {body}"))
            .clone()
    };
    assert_eq!(
        row(&failed.id)["import"],
        serde_json::json!({
            "kind": "series",
            "acquirable_ref": "season-abc-1",
            "path": "/dl/complete/Show.S01",
            "state": "failed",
            "error": "no episode matched",
        })
    );
    let fresh_row = row(&fresh.id);
    assert_eq!(fresh_row["import"]["state"], "pending");
    assert_eq!(fresh_row["import"]["path"], "/dl/complete/Movie.mkv");
    assert_eq!(fresh_row["import"]["kind"], "movie");
    assert_eq!(fresh_row["import"]["error"], serde_json::Value::Null);
    assert_eq!(row(&legacy.id)["import"], serde_json::Value::Null);
    assert_eq!(row(&queued.id)["import"], serde_json::Value::Null);
}

/// `/downloads` lists recent failures next to the live transfers, with their
/// message, but bounded: at most 50, the most recently updated ones
/// (SKADI-T-0687). The 7-day age bound is pinned in skadi-store
/// (`recent_errored_downloads_are_bounded_by_age_and_count`).
#[tokio::test]
async fn downloads_lists_the_recent_failures_bounded_to_fifty() {
    use skadi_store::{DownloadJobRepo, NewDownloadJob};
    let (state, db) = state(true).await;
    let live = db
        .store
        .enqueue(&NewDownloadJob {
            acquirable_ref: "ref-live-0687".into(),
            source: "magnet:?xt=urn:btih:live0687".into(),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    let mut failed = Vec::new();
    for i in 0..55 {
        let job = db
            .store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("ref-err-0687-{i}"),
                source: format!("magnet:?xt=urn:btih:err0687{i}"),
                category: None,
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        db.store
            .mark_error(&job.id, &format!("tracker said no ({i})"))
            .await
            .unwrap();
        failed.push(db.store.get_download(&job.id).await.unwrap().unwrap());
    }
    // The store's order: newest update first, ties by id.
    failed.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
    let expected: std::collections::BTreeSet<String> =
        failed.iter().take(50).map(|j| j.id.clone()).collect();

    let (status, body) = call(&state, "/api/v1/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().unwrap();
    assert!(rows.iter().any(|r| r["id"] == live.id.as_str()));
    let errored: Vec<&serde_json::Value> = rows.iter().filter(|r| r["status"] == "error").collect();
    assert_eq!(errored.len(), 50, "at most 50 failures are served");
    let served: std::collections::BTreeSet<String> = errored
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(served, expected, "the 50 most recent failures");
    for r in &errored {
        let msg = r["error"].as_str().expect("an errored row has its message");
        assert!(msg.starts_with("tracker said no"), "{msg}");
    }
}

async fn call_json(
    state: &Arc<AppState>,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let res = skadi_api::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// A live run at `downloading` whose transfer is the download row returned
/// (written with its target, as the hunter does at snatch).
async fn downloading_run(db: &TestDb, aref: &str, release: &str) -> skadi_store::DownloadJob {
    use skadi_store::{DownloadJobRepo, NewDownloadJob};
    let job = db
        .store
        .enqueue(&NewDownloadJob {
            acquirable_ref: release.into(),
            source: format!("magnet:?xt=urn:btih:{aref}"),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    db.store
        .set_download_target(&job.id, "movie", aref)
        .await
        .unwrap();
    let t = skadi_hunter::tracker();
    t.finish(aref);
    t.start(format!("run-{aref}"), MediaKind::Movie, aref);
    t.set_chosen(aref, Some(release.into()), 2);
    t.set_stage(aref, "downloading");
    job
}

fn run_in<'a>(runs: &'a serde_json::Value, aref: &str) -> &'a serde_json::Value {
    runs.as_array()
        .unwrap()
        .iter()
        .find(|r| r["acquirable_ref"] == aref)
        .expect("run listed")
}

/// Pause and Resume on an Activity row go through `/downloads/{id}/…` with the
/// run's `download_id`, and `/activity` shows the transfer's status, so the row
/// can offer the other one on the next poll (SKADI-T-0691).
#[tokio::test]
async fn an_activity_row_pauses_and_resumes_its_transfer_by_download_id() {
    let (state, db) = state(true).await;
    let aref = "ref-0691-pause";
    let job = downloading_run(&db, aref, "Movie.0691.Pause.1080p").await;

    let (_, runs) = call(&state, "/api/v1/activity").await;
    let run = run_in(&runs, aref);
    assert_eq!(run["download_id"], job.id.as_str());
    assert_eq!(run["download_status"], "queued");

    let (s, _) = call_method(
        &state,
        "POST",
        &format!("/api/v1/downloads/{}/pause", job.id),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let (_, runs) = call(&state, "/api/v1/activity").await;
    assert_eq!(run_in(&runs, aref)["download_status"], "paused");

    let (s, _) = call_method(
        &state,
        "POST",
        &format!("/api/v1/downloads/{}/resume", job.id),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let (_, runs) = call(&state, "/api/v1/activity").await;
    assert_eq!(run_in(&runs, aref)["download_status"], "queued");

    skadi_hunter::tracker().finish(aref);
}

/// Remove and blocklist, as the Activity row does it with the endpoints that
/// exist (SKADI-T-0691): the run's release key from `/decisions?acquirable=`,
/// `POST /blocklist`, then `DELETE /downloads/{id}?delete_data=true`. The
/// release ends up blocked (so the next sweep cannot pick it: the hunter test
/// `remove_and_blocklist_from_activity_makes_the_next_sweep_take_another_release`
/// proves that half), and the transfer drops off the run on the next poll.
#[tokio::test]
async fn remove_and_blocklist_from_an_activity_row_blocks_the_release_and_drops_the_transfer() {
    use skadi_store::{BlocklistRepo, DecisionEntry, DecisionHistoryRepo, DownloadJobRepo};
    let (state, db) = state(true).await;
    let aref = "ref-0691-remove";
    let release = "Movie.0691.Remove.1080p";
    let job = downloading_run(&db, aref, release).await;
    db.store
        .record_decision(&DecisionEntry {
            id: "d-0691".into(),
            at: chrono::Utc::now(),
            kind: "movie".into(),
            acquirable_ref: aref.into(),
            title: release.into(),
            quality: Some("Bluray-1080p".into()),
            decision: Some("Accept".into()),
            format_score: 0,
            explanation: "{}".into(),
            release_key: Some("btih:0691remove".into()),
        })
        .await
        .unwrap();

    let (s, decisions) = call(&state, &format!("/api/v1/decisions?acquirable={aref}")).await;
    assert_eq!(s, StatusCode::OK);
    let key = decisions
        .as_array()
        .unwrap()
        .iter()
        .find_map(|d| d["release_key"].as_str())
        .expect("the run's release key")
        .to_string();
    let (s, _) = call_json(
        &state,
        "POST",
        "/api/v1/blocklist",
        serde_json::json!({
            "release_key": key,
            "title": release,
            "acquirable_ref": aref,
            "reason": "removed from the queue",
        }),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = call_method(
        &state,
        "DELETE",
        &format!("/api/v1/downloads/{}?delete_data=true", job.id),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);

    assert!(db.store.is_blocked("btih:0691remove").await.unwrap());
    let pending = db.store.list_remove_requested().await.unwrap();
    let row = pending
        .iter()
        .find(|j| j.id == job.id)
        .expect("remove requested");
    assert!(row.delete_data, "a queue removal drops the partial data");
    // Next poll: the run (still tracked until the hunter notices) has no
    // transfer, so the row offers no transfer actions any more.
    let (_, runs) = call(&state, "/api/v1/activity").await;
    assert!(run_in(&runs, aref).get("download_id").is_none());

    skadi_hunter::tracker().finish(aref);
}

/// `POST /activity/{ref}/retry` (SKADI-T-0691): flags the run for an immediate
/// fresh search and removes its transfer; 404 with no run, 409 with no
/// transfer yet.
#[tokio::test]
async fn retry_from_activity_flags_the_run_and_removes_its_transfer() {
    use skadi_store::DownloadJobRepo;
    let (state, db) = state(true).await;
    let aref = "ref-0691-retry";
    let job = downloading_run(&db, aref, "Movie.0691.Retry.1080p").await;

    let (s, body) = call_method(&state, "POST", &format!("/api/v1/activity/{aref}/retry")).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["download_id"], job.id.as_str());
    assert!(skadi_hunter::tracker().retry_requested(aref));
    let pending = db.store.list_remove_requested().await.unwrap();
    let row = pending
        .iter()
        .find(|j| j.id == job.id)
        .expect("remove requested");
    assert!(row.delete_data);
    let (_, runs) = call(&state, "/api/v1/activity").await;
    assert_eq!(run_in(&runs, aref)["retry_requested"], true);
    skadi_hunter::tracker().finish(aref);

    let (s, _) = call_method(&state, "POST", "/api/v1/activity/ref-0691-none/retry").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let searching = "ref-0691-searching";
    let t = skadi_hunter::tracker();
    t.finish(searching);
    t.start("run-0691-s", MediaKind::Movie, searching);
    t.set_stage(searching, "searching");
    let (s, body) = call_method(
        &state,
        "POST",
        &format!("/api/v1/activity/{searching}/retry"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(body["error"], "no_transfer");
    assert!(!t.retry_requested(searching));
    t.finish(searching);
}

/// `POST /downloads/{id}/priority` (SKADI-T-0692): a move reorders the queued
/// rows, `/downloads` lists them in claim order with their place, and the row
/// moved to the top is the one the worker claims next. A move of a row that is
/// not queued is a 409, a bad body a 400, an unknown id a 404.
#[tokio::test]
async fn a_queued_download_moves_to_the_top_and_is_claimed_next() {
    use skadi_store::{DownloadJobRepo, NewDownloadJob};
    let (state, db) = state(true).await;
    let mut ids = Vec::new();
    for n in ["a", "b", "c"] {
        let j = db
            .store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("ref-0692-{n}"),
                source: format!("magnet:?xt=urn:btih:0692{n}"),
                category: None,
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        ids.push(j.id);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let queue = |body: &serde_json::Value| -> Vec<(String, i64)> {
        body.as_array()
            .unwrap()
            .iter()
            .filter(|r| r["status"] == "queued")
            .map(|r| {
                (
                    r["acquirable_ref"].as_str().unwrap().to_string(),
                    r["queue_position"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    let (_, body) = call(&state, "/api/v1/downloads").await;
    assert_eq!(
        queue(&body),
        [
            ("ref-0692-a".to_string(), 1),
            ("ref-0692-b".to_string(), 2),
            ("ref-0692-c".to_string(), 3)
        ]
    );

    let uri = format!("/api/v1/downloads/{}/priority", ids[2]);
    let (s, got) = call_json(&state, "POST", &uri, serde_json::json!({"move": "top"})).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!(got["id"], ids[2].as_str());
    assert_eq!(got["status"], "queued");
    let (_, body) = call(&state, "/api/v1/downloads").await;
    let order: Vec<String> = queue(&body).into_iter().map(|(r, _)| r).collect();
    assert_eq!(order, ["ref-0692-c", "ref-0692-a", "ref-0692-b"]);
    let up = format!("/api/v1/downloads/{}/priority", ids[1]);
    let (s, _) = call_json(&state, "POST", &up, serde_json::json!({"move": "up"})).await;
    assert_eq!(s, StatusCode::OK);
    let (_, body) = call(&state, "/api/v1/downloads").await;
    let order: Vec<String> = queue(&body).into_iter().map(|(r, _)| r).collect();
    assert_eq!(order, ["ref-0692-c", "ref-0692-b", "ref-0692-a"]);

    // The worker's claim follows the same order.
    let next = db.store.claim_next("w").await.unwrap().unwrap();
    assert_eq!(next.id, ids[2]);

    // c is downloading now: it cannot be moved, but its priority can be set.
    let (s, got) = call_json(&state, "POST", &uri, serde_json::json!({"move": "down"})).await;
    assert_eq!(s, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["error"], "not_queued");
    let (s, got) = call_json(&state, "POST", &uri, serde_json::json!({"priority": 7})).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!(got["priority"], 7);

    for bad in [
        serde_json::json!({}),
        serde_json::json!({"priority": 1, "move": "top"}),
        serde_json::json!({"move": "sideways"}),
    ] {
        let (s, got) = call_json(&state, "POST", &up, bad.clone()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {got}");
    }
    let (s, _) = call_json(
        &state,
        "POST",
        "/api/v1/downloads/nope/priority",
        serde_json::json!({"move": "top"}),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call_json(
        &state,
        "POST",
        "/api/v1/downloads/nope/priority",
        serde_json::json!({"priority": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// SKADI-T-0709: an import that names its download row records the outcome
/// on the row (here a failure, since the test daemon has no importer wired),
/// and a request without `download_id` leaves the row as it was.
#[tokio::test]
async fn a_manual_import_with_a_download_id_records_its_outcome_on_the_row() {
    use skadi_store::{DownloadJobRepo, NewDownloadJob};
    let (state, db) = state(true).await;
    let enqueue = |name: &'static str| {
        let store = db.store.clone();
        async move {
            let job = store
                .enqueue(&NewDownloadJob {
                    acquirable_ref: format!("{name}.Release.1080p"),
                    source: format!("magnet:?xt=urn:btih:{name}0709"),
                    category: None,
                    incomplete_dir: Some("/dl/incomplete".into()),
                    complete_dir: Some("/dl/complete".into()),
                })
                .await
                .unwrap();
            store
                .mark_complete(&job.id, &["/dl/complete/Movie.mkv".into()])
                .await
                .unwrap();
            store
                .set_download_target(&job.id, "movie", "ed-0709")
                .await
                .unwrap();
            job
        }
    };
    let named = enqueue("named").await;
    let silent = enqueue("silent").await;
    let body = |download_id: Option<&str>| {
        let mut v = serde_json::json!({
            "path": "/nonexistent/skadi-0709",
            "kind": "movie",
            "acquirable_ref": "ed-0709",
        });
        if let Some(id) = download_id {
            v["download_id"] = serde_json::json!(id);
        }
        v
    };

    let (status, _) = call_json(
        &state,
        "POST",
        "/api/v1/downloads/import",
        body(Some(&named.id)),
    )
    .await;
    assert!(
        !status.is_success(),
        "the test daemon cannot import: {status}"
    );
    let (status, _) = call_json(&state, "POST", "/api/v1/downloads/import", body(None)).await;
    assert!(!status.is_success(), "{status}");

    let (status, rows) = call(&state, "/api/v1/downloads").await;
    assert_eq!(status, StatusCode::OK);
    let row = |id: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .cloned()
            .expect("row")
    };
    let named_row = row(&named.id);
    assert_eq!(named_row["import"]["state"], "failed", "{named_row}");
    assert!(
        !named_row["import"]["error"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "the reason is recorded: {named_row}"
    );
    let silent_row = row(&silent.id);
    assert_eq!(
        silent_row["import"]["state"], "pending",
        "unchanged: {silent_row}"
    );
}

/// A movies domain that resolves every ref it is asked about (SKADI-T-0744).
struct ImportsLib;

#[async_trait]
impl LibraryProvider for ImportsLib {
    fn domain(&self) -> &str {
        "movies"
    }
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn items(&self, _monitored: Option<bool>) -> SkadiResult<Vec<LibraryItemDto>> {
        Ok(Vec::new())
    }
    async fn resolve_imports(
        &self,
        _member: &skadi_api::household::Member,
        refs: &[String],
    ) -> SkadiResult<std::collections::HashMap<String, skadi_api::ImportedItemDto>> {
        Ok(refs
            .iter()
            .map(|r| {
                (
                    r.clone(),
                    skadi_api::ImportedItemDto {
                        item_id: format!("movie-{r}"),
                        title: format!("Film {r}"),
                        episode: None,
                        episode_title: None,
                        year: Some(1999),
                        poster_url: Some(format!("/p/{r}.jpg")),
                    },
                )
            })
            .collect())
    }
}

/// `GET /new-imports` pages with a cursor and `/new-imports/count` counts the
/// last week, through the real router (SKADI-T-0744).
#[tokio::test]
async fn new_imports_page_with_a_cursor_and_count_the_week() {
    use skadi_store::{HistoryEntry, HistoryRepo};
    let (state, db) = state_with(true, vec![Arc::new(ImportsLib)]).await;
    let now = chrono::Utc::now();
    for (id, hours, event, upgrade) in [
        ("a", 24 * 9, "imported", false),
        ("b", 3, "imported", false),
        ("c", 2, "grabbed", false),
        ("d", 1, "imported", true),
    ] {
        db.store
            .record_history(&HistoryEntry {
                id: id.into(),
                at: now - chrono::Duration::hours(hours),
                kind: "movie".into(),
                acquirable_ref: format!("ed-{id}"),
                label: id.into(),
                event: event.into(),
                detail: Some("Bluray-1080p".into()),
                reason_code: None,
                upgrade,
            })
            .await
            .unwrap();
    }

    let (s, page) = call(&state, "/api/v1/new-imports?limit=2").await;
    assert_eq!(s, StatusCode::OK, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], "d");
    assert_eq!(items[0]["kind"], "movie");
    assert_eq!(items[0]["upgrade"], true);
    assert_eq!(items[0]["item_id"], "movie-ed-d");
    assert_eq!(items[0]["title"], "Film ed-d");
    assert_eq!(items[0]["poster_url"], "/p/ed-d.jpg");
    assert_eq!(items[0]["quality"], "Bluray-1080p");
    assert_eq!(items[1]["id"], "b");
    let cursor = page["next_cursor"].as_str().unwrap().to_string();

    let (s, rest) = call(
        &state,
        &format!("/api/v1/new-imports?limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rest}");
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert_eq!(rest["items"][0]["id"], "a");
    assert!(rest["next_cursor"].is_null());

    let (s, count) = call(&state, "/api/v1/new-imports/count").await;
    assert_eq!(s, StatusCode::OK, "{count}");
    assert_eq!(
        count["count"], 2,
        "the 9-day-old import is outside the week"
    );

    let (_, tv) = call(&state, "/api/v1/new-imports?kind=series").await;
    assert!(
        tv["items"].as_array().unwrap().is_empty(),
        "no TV domain here"
    );
    let (s, _) = call(&state, "/api/v1/new-imports?kind=music").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(&state, "/api/v1/new-imports?cursor=garbage").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let _ = db;
}

/// `GET/PUT /downloads/settings` (SKADI-T-0787): the slots per media type with
/// their defaults (films 2, TV 4, audiobooks 2), and the total as their sum in
/// place of the single cap. A write sets each type; a slot field left out keeps
/// its stored value, and the total is never written.
#[tokio::test]
async fn download_settings_carry_slots_per_media_type_and_their_sum() {
    let (state, _db) = state(true).await;
    let (s, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["slots_movie"], 2);
    assert_eq!(body["slots_tv"], 4);
    assert_eq!(body["slots_audiobook"], 2);
    assert_eq!(body["slots_total"], 8);
    assert!(body.get("max_active").is_none(), "the single cap is gone");

    let mut write = body.clone();
    write["slots_movie"] = 1.into();
    write["slots_tv"] = 6.into();
    write["slots_total"] = 99.into();
    write.as_object_mut().unwrap().remove("slots_audiobook");
    let (s, got) = call_json(&state, "PUT", "/api/v1/downloads/settings", write).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{got}");

    let (_, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(body["slots_movie"], 1);
    assert_eq!(body["slots_tv"], 6);
    assert_eq!(body["slots_audiobook"], 2, "left out: kept");
    assert_eq!(body["slots_total"], 9);
}

/// `GET/PUT /downloads/settings` (SKADI-T-0788): the buffer share of each
/// media type in GB, defaults 30 / 50 / 20, and their sum. A share left out
/// keeps its value; a negative share is refused and changes nothing.
#[tokio::test]
async fn download_settings_carry_a_buffer_share_per_media_type() {
    let (state, _db) = state(true).await;
    let (_, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(body["buffer_share_movie_gb"], 30.0);
    assert_eq!(body["buffer_share_tv_gb"], 50.0);
    assert_eq!(body["buffer_share_audiobook_gb"], 20.0);
    assert_eq!(body["buffer_share_total_gb"], 100.0);

    let mut write = body.clone();
    write["buffer_share_tv_gb"] = 70.5.into();
    write
        .as_object_mut()
        .unwrap()
        .remove("buffer_share_movie_gb");
    let (s, got) = call_json(&state, "PUT", "/api/v1/downloads/settings", write).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{got}");
    let (_, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(body["buffer_share_movie_gb"], 30.0, "left out: kept");
    assert_eq!(body["buffer_share_tv_gb"], 70.5);
    assert_eq!(body["buffer_share_total_gb"], 120.5);

    let mut bad = body.clone();
    bad["buffer_share_audiobook_gb"] = (-1.0).into();
    bad["slots_movie"] = 9.into();
    let (s, _) = call_json(&state, "PUT", "/api/v1/downloads/settings", bad).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(body["buffer_share_audiobook_gb"], 20.0);
    assert_eq!(body["slots_movie"], 2, "a refused write changes nothing");
}

/// `GET /downloads` (SKADI-T-0791): each row names its media queue, a queued
/// row's place counts only rows of its type, and a set-aside row carries its
/// reason, its try count and when it comes back.
#[tokio::test]
async fn downloads_show_the_place_in_each_type_queue_and_the_set_aside_state() {
    use skadi_store::{DownloadJobRepo, NewDownloadJob, SetAsidePolicy};
    let (state, db) = state(true).await;
    let mut ids = std::collections::HashMap::new();
    for (name, cat) in [
        ("t-dead", "5000"),
        ("f-1", "2000"),
        ("t-2", "5000"),
        ("f-2", "2000"),
        ("t-3", "5000"),
    ] {
        let j = db
            .store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("ref-0791-{name}"),
                source: format!("magnet:?xt=urn:btih:0791{name}"),
                category: Some(cat.into()),
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        ids.insert(name, j.id);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    db.store
        .claim_next_in("w", skadi_store::MediaQueue::Tv)
        .await
        .unwrap()
        .unwrap();
    db.store
        .set_aside(
            &ids["t-dead"],
            "No peers.",
            false,
            &SetAsidePolicy::default(),
        )
        .await
        .unwrap();

    let (s, body) = call(&state, "/api/v1/downloads").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let row = |name: &str| {
        let r = format!("ref-0791-{name}");
        body.as_array()
            .unwrap()
            .iter()
            .find(|d| d["acquirable_ref"] == r.as_str())
            .unwrap_or_else(|| panic!("{name} in {body}"))
            .clone()
    };
    assert_eq!(row("f-1")["queue"], "movie");
    assert_eq!(row("f-1")["queue_position"], 1);
    assert_eq!(row("f-2")["queue_position"], 2);
    assert_eq!(row("t-2")["queue"], "tv");
    assert_eq!(row("t-2")["queue_position"], 1, "its place among TV rows");
    assert_eq!(row("t-3")["queue_position"], 2);
    let dead = row("t-dead");
    assert_eq!(dead["status"], "set_aside");
    assert_eq!(dead["error"], "No peers.");
    assert_eq!(dead["set_aside_count"], 1);
    assert!(dead["retry_after"].is_string(), "{dead}");
    assert!(dead["queue_position"].is_null());

    // Bring it back now: the resume route takes a set-aside row.
    let uri = format!("/api/v1/downloads/{}/resume", ids["t-dead"]);
    let (s, _) = call_method(&state, "POST", &uri).await;
    assert!(s.is_success(), "{s}");
    let (_, body) = call(&state, "/api/v1/downloads").await;
    let back = body
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["acquirable_ref"] == "ref-0791-t-dead")
        .unwrap()
        .clone();
    assert_eq!(back["status"], "queued");
    assert_eq!(back["set_aside_count"], 1, "the count stays");
}

/// `GET /downloads/settings` (SKADI-T-0791): where each buffer share is set.
#[tokio::test]
async fn download_settings_say_where_each_buffer_share_is_set() {
    use skadi_store::{ConfigRepo, ConfigSource};
    let (state, db) = state(true).await;
    db.store
        .set_config("worker.buffer_share_tv_gb", "70", ConfigSource::Env)
        .await
        .unwrap();
    db.store
        .set_config("worker.buffer_share_movie_gb", "25", ConfigSource::Runtime)
        .await
        .unwrap();
    let (_, body) = call(&state, "/api/v1/downloads/settings").await;
    assert_eq!(body["buffer_share_set_in"]["tv"], "env");
    assert_eq!(body["buffer_share_set_in"]["movie"], "runtime");
    assert_eq!(body["buffer_share_set_in"]["audiobook"], "default");
}
