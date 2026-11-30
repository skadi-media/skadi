//! The library check API (SKADI-T-0792): run it now, read what it did, and the
//! admin gate, tested with real non-admin accounts.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use skadi_api::{AppState, Config};
use skadi_core::{MediaKind, Result};
use skadi_library_scan::storage::{ClearedItem, StorageItem, StorageSource, StorageSweepWorker};
use skadi_testsupport::TestDb;

fn config() -> Config {
    Config {
        database_url: "sqlite://:memory:".into(),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        bearer_token: Some("operator-token".into()),
    }
}

async fn call(
    state: &Arc<AppState>,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    let res = skadi_api::router(state.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// A domain in memory whose rows name files in a temp folder.
struct Fake {
    rows: Mutex<Vec<StorageItem>>,
}

#[async_trait]
impl StorageSource for Fake {
    fn name(&self) -> &'static str {
        "api-check-fake"
    }
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn files(&self) -> Result<Vec<StorageItem>> {
        Ok(self.rows.lock().unwrap().clone())
    }
    async fn clear_gone(
        &self,
        acquirable_ref: &str,
        paths: &[PathBuf],
        unmonitor: bool,
    ) -> Result<Option<ClearedItem>> {
        let mut rows = self.rows.lock().unwrap();
        let Some(row) = rows
            .iter()
            .find(|r| r.acquirable_ref == acquirable_ref && paths.contains(&r.path))
            .cloned()
        else {
            return Ok(None);
        };
        rows.retain(|r| r.acquirable_ref != acquirable_ref);
        Ok(Some(ClearedItem {
            label: format!("Film {acquirable_ref}"),
            old_path: row.path.to_string_lossy().into_owned(),
            old_status: "Imported".into(),
            unmonitored: unmonitor,
        }))
    }
}

/// Twenty films on disk in a temp library, registered for "check now".
async fn seeded() -> (Arc<AppState>, TestDb, tempfile::TempDir, Arc<Fake>) {
    let db = TestDb::new_store_only().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("movie");
    let fake = Arc::new(Fake {
        rows: Mutex::new(Vec::new()),
    });
    for n in 0..20 {
        let path = root.join(format!("Film {n} (2001)/film.mkv"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"x").unwrap();
        fake.rows.lock().unwrap().push(StorageItem {
            acquirable_ref: format!("ed{n}"),
            path,
        });
    }
    let worker = StorageSweepWorker::new(fake.clone(), db.store.clone())
        .with_root(&root)
        .with_pauses(Duration::ZERO, Duration::ZERO);
    skadi_library_scan::check::register(&worker);
    let state = AppState::new_full(config(), Some(db.store.clone()), vec![], vec![]);
    state.refresh_members().await;
    (state, db, dir, fake)
}

fn report_of<'a>(answer: &'a serde_json::Value, kind: &str) -> &'a serde_json::Value {
    answer["reports"]
        .as_array()
        .expect("reports")
        .iter()
        .find(|r| r["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} report in {answer}"))
}

/// One test, not several: the domains a "check now" reaches are one list in
/// the process, so tests in this binary that run it would see each other's.
#[tokio::test]
async fn check_now_clears_a_gone_file_and_a_non_admin_cannot_run_or_read_it() {
    let (state, _db, dir, fake) = seeded().await;
    let gone = dir.path().join("movie/Film 3 (2001)/film.mkv");
    std::fs::remove_file(&gone).unwrap();

    // Non-admin accounts first: refused, and nothing happens.
    let mut tokens = Vec::new();
    for (name, role) in [
        ("Robin", "member"),
        ("Sam", "contributor"),
        ("Jamie", "kid"),
    ] {
        let (st, created) = call(
            &state,
            "POST",
            "/api/v1/members",
            "operator-token",
            Some(serde_json::json!({"name": name, "role": role})),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{created}");
        tokens.push((role, created["token"].as_str().unwrap().to_string()));
    }
    for (role, token) in &tokens {
        for (method, path) in [
            ("POST", "/api/v1/library/check/run"),
            ("GET", "/api/v1/library/check"),
        ] {
            let (st, body) = call(&state, method, path, token, None).await;
            assert_eq!(
                st,
                StatusCode::FORBIDDEN,
                "{method} {path} as {role}: {body}"
            );
            assert!(
                body.get("reports").is_none() && body.get("runs").is_none(),
                "{method} {path} as {role} must carry no data: {body}"
            );
        }
    }
    assert_eq!(fake.rows.lock().unwrap().len(), 20, "nothing was cleared");

    // Nothing has run yet.
    let (st, body) = call(
        &state,
        "GET",
        "/api/v1/library/check",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["runs"], serde_json::json!([]));
    assert_eq!(body["totalChanges"], 0);

    // The admin runs it: the answer says what changed.
    let (st, answer) = call(
        &state,
        "POST",
        "/api/v1/library/check/run",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    let movie = report_of(&answer, "movie");
    assert_eq!(movie["outcome"], "done", "{movie}");
    assert_eq!(movie["checked"], 20);
    assert_eq!(movie["gone"], 1);
    let changes = movie["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["acquirableRef"], "ed3");
    assert_eq!(changes[0]["label"], "Film ed3");
    assert_eq!(changes[0]["oldPath"], gone.to_string_lossy().as_ref());
    assert_eq!(changes[0]["unmonitored"], true);
    assert_eq!(fake.rows.lock().unwrap().len(), 19);

    // And it is on record.
    let (_, body) = call(
        &state,
        "GET",
        "/api/v1/library/check",
        "operator-token",
        None,
    )
    .await;
    let runs = body["runs"].as_array().unwrap();
    let run = runs.iter().find(|r| r["kind"] == "movie").unwrap();
    assert_eq!(run["startedBy"], "manual");
    assert_eq!(run["outcome"], "done");
    assert_eq!(run["cleared"], 1);
    assert!(run["reason"].is_null());
    assert_eq!(body["totalChanges"], 1);
    assert_eq!(
        body["changes"][0]["oldPath"],
        gone.to_string_lossy().as_ref()
    );
    assert_eq!(body["changes"][0]["reason"], "file not found on disk");

    // The library goes away (an empty mount point): the run changes nothing
    // and says why.
    let root = dir.path().join("movie");
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let (st, answer) = call(
        &state,
        "POST",
        "/api/v1/library/check/run",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    let movie = report_of(&answer, "movie");
    assert_eq!(movie["outcome"], "refused", "{movie}");
    assert!(
        movie["reason"]
            .as_str()
            .is_some_and(|r| r.contains("did not answer")),
        "{movie}"
    );
    assert_eq!(movie["changes"], serde_json::json!([]));
    assert_eq!(fake.rows.lock().unwrap().len(), 19);
    let (_, body) = call(
        &state,
        "GET",
        "/api/v1/library/check",
        "operator-token",
        None,
    )
    .await;
    let run = body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "movie")
        .unwrap()
        .clone();
    assert_eq!(run["outcome"], "refused");
    assert!(run["reason"].as_str().unwrap().contains("did not answer"));
}
