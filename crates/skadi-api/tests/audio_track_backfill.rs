//! The admin's pass that adds the playable sound track to the files already
//! in the library (SKADI-T-0836): count, start, stop, and the admin gate,
//! tested with real non-admin accounts.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use skadi_api::audio_track::{
    AudioTrackJobRunner, AudioTrackSource, AudioTrackWorker, Candidate, Located,
};
use skadi_api::{AppState, Config};
use skadi_core::{MediaInfo, MediaKind, Result};
use skadi_store::{AudioTrackJobRepo, AudioTrackJobState};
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

/// Films in memory: `(edition, film, size)`. Every one may need the track.
struct Films {
    rows: Mutex<Vec<(String, String, u64)>>,
}

#[async_trait]
impl AudioTrackSource for Films {
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }
    async fn locate(&self, acquirable_ref: &str) -> Result<Option<Located>> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|(edition, _, _)| edition == acquirable_ref)
            .map(|(edition, film, _)| Located {
                path: Path::new("/nonexistent").join(format!("{edition}.mkv")),
                title: format!("Film {film}"),
            }))
    }
    async fn candidates(&self, parent: Option<&str>) -> Result<Vec<Candidate>> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, film, _)| parent.is_none_or(|p| p == film))
            .map(|(edition, _, size)| Candidate {
                acquirable_ref: edition.clone(),
                size_bytes: *size,
            })
            .collect())
    }
    async fn store_media_info(&self, _: &str, _: MediaInfo) -> Result<()> {
        Ok(())
    }
}

fn need<'a>(overview: &'a serde_json::Value, kind: &str) -> &'a serde_json::Value {
    overview["needs"]
        .as_array()
        .expect("needs")
        .iter()
        .find(|n| n["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} in {overview}"))
}

/// One test, not several: the domains the pass reaches are one list in the
/// process.
#[tokio::test]
async fn an_admin_counts_starts_and_stops_the_pass_and_a_non_admin_cannot() {
    let db = TestDb::new_store_only().await;
    let store = db.store.clone();
    let films = Arc::new(Films {
        rows: Mutex::new(vec![
            ("ed-a1".into(), "a".into(), 10 << 30),
            ("ed-a2".into(), "a".into(), 5 << 30),
            ("ed-b1".into(), "b".into(), 3 << 30),
        ]),
    });
    // The worker registers its domain. It is not run: the queue stays as the
    // API leaves it.
    let _worker = AudioTrackWorker::new(
        AudioTrackJobRunner::new(store.clone(), films.clone()),
        Duration::from_secs(3600),
    );
    let state = AppState::new_full(config(), Some(store.clone()), vec![], vec![]);
    state.refresh_members().await;

    // Non-admin accounts first: refused, and nothing is queued.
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
            ("GET", "/api/v1/library/audio-tracks"),
            ("POST", "/api/v1/library/audio-tracks/run"),
            ("POST", "/api/v1/library/audio-tracks/stop"),
        ] {
            let (st, body) = call(&state, method, path, token, None).await;
            assert_eq!(
                st,
                StatusCode::FORBIDDEN,
                "{method} {path} as {role}: {body}"
            );
            assert!(
                body.get("needs").is_none() && body.get("queued").is_none(),
                "{method} {path} as {role} must carry no data: {body}"
            );
        }
    }
    assert!(store.audio_track_job_states().await.unwrap().is_empty());

    // Before the pass: three files, 18 GB, nothing queued.
    let (st, before) = call(
        &state,
        "GET",
        "/api/v1/library/audio-tracks",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert_eq!(before["enabled"], true);
    assert_eq!(need(&before, "movie")["files"], 3);
    assert_eq!(need(&before, "movie")["bytes"], 18_i64 << 30);
    assert_eq!(
        (before["queued"].as_i64(), before["done"].as_i64()),
        (Some(0), Some(0))
    );

    // One film.
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/run",
        "operator-token",
        Some(serde_json::json!({"parent": "a"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a parent needs a kind: {body}");
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/run",
        "operator-token",
        Some(serde_json::json!({"kind": "movie", "parent": "a"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        (body["queued"].as_i64(), body["bytes"].as_i64()),
        (Some(2), Some(15 << 30))
    );
    let job = store.audio_track_job("ed-a1").await.unwrap().unwrap();
    assert_eq!(
        (job.kind.as_str(), job.state),
        ("movie", AudioTrackJobState::Queued)
    );
    assert_eq!(job.origin, "backfill");
    assert!(store.audio_track_job("ed-b1").await.unwrap().is_none());

    // One of them ends; one fails for good.
    store
        .finish_audio_track_job(
            "ed-a1",
            AudioTrackJobState::Done,
            "added",
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    store
        .fail_audio_track_job("ed-a2", "ffmpeg failed: no room", 1, chrono::Utc::now())
        .await
        .unwrap();
    let (_, mid) = call(
        &state,
        "GET",
        "/api/v1/library/audio-tracks",
        "operator-token",
        None,
    )
    .await;
    // The failed file is offered again, with the one never queued.
    assert_eq!(need(&mid, "movie")["files"], 2);
    assert_eq!(
        (
            mid["queued"].as_i64(),
            mid["done"].as_i64(),
            mid["failed"].as_i64()
        ),
        (Some(0), Some(1), Some(1))
    );
    assert_eq!(mid["failures"][0]["title"], "Film a");
    assert_eq!(mid["failures"][0]["message"], "ffmpeg failed: no room");
    assert_eq!(mid["failures"][0]["acquirableRef"], "ed-a2");

    // The whole library: the failed one and the last one. Not the done one.
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/run",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["queued"], 2);
    // A second start has nothing to add.
    let (_, again) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/run",
        "operator-token",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(again["queued"], 0);
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/run",
        "operator-token",
        Some(serde_json::json!({"kind": "audiobook"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Stop: the two that wait go; the done one stays.
    let (st, body) = call(
        &state,
        "POST",
        "/api/v1/library/audio-tracks/stop",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], 2);
    let (_, after) = call(
        &state,
        "GET",
        "/api/v1/library/audio-tracks",
        "operator-token",
        None,
    )
    .await;
    assert_eq!(
        (after["queued"].as_i64(), after["done"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(need(&after, "movie")["files"], 2);

    // The setting off shows on the page.
    let (st, _) = call(
        &state,
        "PUT",
        "/api/v1/config/import.add_playable_audio",
        "operator-token",
        Some(serde_json::json!({"value": "false"})),
    )
    .await;
    if st.is_success() {
        let (_, off) = call(
            &state,
            "GET",
            "/api/v1/library/audio-tracks",
            "operator-token",
            None,
        )
        .await;
        assert_eq!(off["enabled"], false);
    }
}
