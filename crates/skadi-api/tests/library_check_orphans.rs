//! The library check's files with no row (SKADI-T-0793): list them, confirm
//! one or all, and the admin gate, tested with real non-admin accounts.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use http_body_util::BodyExt;
use tower::ServiceExt;

use skadi_api::{AppState, Config};
use skadi_core::{MediaKind, Result};
use skadi_library_scan::storage::{
    ClearedItem, ImportedOrphan, MatchedItem, OrphanMatch, StorageItem, StorageSource,
    StorageSweepWorker,
};
use skadi_store::LibraryFileRepo;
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

/// A film domain in memory: a file named `film-N.mkv` matches edition `edN`;
/// anything else matches nothing.
struct Fake {
    rows: Mutex<Vec<StorageItem>>,
}

fn edition_of(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    stem.strip_prefix("film-").map(|n| format!("ed{n}"))
}

#[async_trait]
impl StorageSource for Fake {
    fn name(&self) -> &'static str {
        "api-orphan-fake"
    }
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn files(&self) -> Result<Vec<StorageItem>> {
        Ok(self.rows.lock().unwrap().clone())
    }
    async fn clear_gone(&self, _: &str, _: &[PathBuf], _: bool) -> Result<Option<ClearedItem>> {
        Ok(None)
    }
    async fn match_orphans(&self, _folder: &Path, paths: &[PathBuf]) -> Result<Vec<OrphanMatch>> {
        Ok(paths
            .iter()
            .map(|p| match edition_of(p) {
                Some(ed) => OrphanMatch::found(MatchedItem {
                    acquirable_refs: vec![ed.clone()],
                    label: format!("Film {ed}"),
                    naming_path: p.with_file_name("canonical.mkv"),
                    detail: None,
                }),
                None => OrphanMatch::none("no film is named like this"),
            })
            .collect())
    }
    async fn import_orphan(&self, _folder: &Path, path: &Path) -> Result<ImportedOrphan> {
        let ed = edition_of(path).expect("only matched files are imported");
        self.rows.lock().unwrap().push(StorageItem {
            acquirable_ref: ed.clone(),
            path: path.to_path_buf(),
        });
        Ok(ImportedOrphan {
            label: format!("Film {ed}"),
            files: vec![path.to_path_buf()],
        })
    }
}

/// One test, not several: the domains the check reaches are one list in the
/// process.
#[tokio::test]
async fn files_with_no_row_are_listed_and_imported_only_on_an_admin_confirm() {
    let db = TestDb::new_store_only().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("movie");
    let mut paths = Vec::new();
    for name in ["film-1.mkv", "film-2.mkv", "stray.mkv"] {
        let p = root.join("Some Film (2001)").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
        db.store
            .record_library_orphan(&p.to_string_lossy(), 1, Utc::now(), Utc::now())
            .await
            .unwrap();
        paths.push(p.to_string_lossy().into_owned());
    }
    let fake = Arc::new(Fake {
        rows: Mutex::new(Vec::new()),
    });
    let worker = StorageSweepWorker::new(fake.clone(), db.store.clone())
        .with_root(&root)
        .with_pauses(Duration::ZERO, Duration::ZERO);
    skadi_library_scan::check::register(&worker);
    let state = AppState::new_full(config(), Some(db.store.clone()), vec![], vec![]);
    state.refresh_members().await;

    // Non-admin accounts: refused, and nothing is imported.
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
        let (st, body) = call(&state, "GET", "/api/v1/library/check/orphans", token, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "list as {role}: {body}");
        assert!(body.get("findings").is_none(), "{body}");
        let (st, body) = call(
            &state,
            "POST",
            "/api/v1/library/check/orphans/confirm",
            token,
            Some(serde_json::json!({"all": true})),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "confirm as {role}: {body}");
    }
    assert!(fake.rows.lock().unwrap().is_empty(), "nothing imported");

    // The list: two matched, one with no match, and where the naming would
    // put each.
    let (st, body) = call(
        &state,
        "GET",
        "/api/v1/library/check/orphans",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let findings = body["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 3, "{body}");
    let by_path = |p: &str| findings.iter().find(|f| f["path"] == p).unwrap().clone();
    let one = by_path(&paths[0]);
    assert_eq!(one["kind"], "movie");
    assert_eq!(one["matched"]["label"], "Film ed1");
    assert_eq!(one["matched"]["namingDiffers"], true);
    assert!(
        one["matched"]["namingPath"]
            .as_str()
            .unwrap()
            .ends_with("canonical.mkv")
    );
    let stray = by_path(&paths[2]);
    assert!(stray["matched"].is_null());
    assert_eq!(stray["why"], "no film is named like this");
    // Listing imports nothing.
    assert!(fake.rows.lock().unwrap().is_empty());

    // A confirm must name something.
    let (st, _) = call(
        &state,
        "POST",
        "/api/v1/library/check/orphans/confirm",
        "operator-token",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // One, by path; the stray and an unknown path are refused with a reason.
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/check/orphans/confirm",
        "operator-token",
        Some(serde_json::json!({"paths": [paths[0], paths[2], "/elsewhere/x.mkv"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 3, "{body}");
    let r = |p: &str| results.iter().find(|r| r["path"] == p).unwrap().clone();
    assert_eq!(r(&paths[0])["imported"], true);
    assert_eq!(r(&paths[2])["imported"], false);
    assert!(
        r(&paths[2])["reason"]
            .as_str()
            .unwrap()
            .starts_with("no match")
    );
    assert_eq!(r("/elsewhere/x.mkv")["imported"], false);
    assert_eq!(fake.rows.lock().unwrap().len(), 1);
    // The imported file has its storage row, so it left the list.
    assert!(
        db.store
            .library_file_by_path(&paths[0])
            .await
            .unwrap()
            .is_some()
    );

    // All: the other matched one, not the stray.
    let (_, body) = call(
        &state,
        "POST",
        "/api/v1/library/check/orphans/confirm",
        "operator-token",
        Some(serde_json::json!({"all": true})),
    )
    .await;
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{body}");
    assert_eq!(results[0]["path"], paths[1].as_str());
    assert_eq!(results[0]["imported"], true);
    let (_, body) = call(
        &state,
        "GET",
        "/api/v1/library/check/orphans",
        "operator-token",
        None,
    )
    .await;
    let left: Vec<&str> = body["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(left, [paths[2].as_str()]);
}
