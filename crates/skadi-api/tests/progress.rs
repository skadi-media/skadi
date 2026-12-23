//! Playback progress per household member (SKADI-T-0813, SKADI-A-0006): a
//! client reports where the caller is, reads the caller's list, and takes an
//! item off Home. Every role, for its own rows only.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use skadi_api::{AppState, Config};
use skadi_testsupport::TestDb;

const OPERATOR: &str = "operator-token";

fn config(token: Option<&str>) -> Config {
    Config {
        database_url: "sqlite://:memory:".into(),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        bearer_token: token.map(str::to_string),
    }
}

async fn call(
    state: &Arc<AppState>,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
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
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A household with the operator and one member of each other role: their
/// tokens, and their ids.
async fn household() -> (Arc<AppState>, TestDb, Vec<(&'static str, String, String)>) {
    let db = TestDb::new_store_only().await;
    let state = AppState::new_full(
        config(Some(OPERATOR)),
        Some(db.store.clone()),
        vec![],
        vec![],
    );
    state.refresh_members().await;
    let mut members = Vec::new();
    for (name, role) in [
        ("Robin", "member"),
        ("Sam", "kid"),
        ("Jamie", "contributor"),
    ] {
        let (st, made) = call(
            &state,
            "POST",
            "/api/v1/members",
            Some(OPERATOR),
            Some(json!({ "name": name, "role": role })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{made}");
        members.push((
            role,
            made["token"].as_str().unwrap().to_string(),
            made["member"]["id"].as_str().unwrap().to_string(),
        ));
    }
    (state, db, members)
}

const FILM: &str = "/api/v1/progress/movie:m1:e1";
const EPISODE: &str = "/api/v1/progress/episode:s1:ep3";

fn film(position_ms: i64) -> Value {
    json!({ "position_ms": position_ms, "duration_ms": 6_000_000, "title": "Amber Tide",
            "poster_url": "http://example.test/p.jpg" })
}

async fn list(state: &Arc<AppState>, token: Option<&str>) -> Vec<Value> {
    let (st, rows) = call(state, "GET", "/api/v1/progress", token, None).await;
    assert_eq!(st, StatusCode::OK, "{rows}");
    rows.as_array().unwrap().clone()
}

#[tokio::test]
async fn a_client_reports_a_position_and_reads_it_back() {
    let (state, _db, members) = household().await;
    let robin = Some(members[0].1.as_str());
    assert!(list(&state, robin).await.is_empty());

    let (st, kept) = call(&state, "PUT", FILM, robin, Some(film(60_000))).await;
    assert_eq!(st, StatusCode::OK, "{kept}");
    assert_eq!(kept["key"], "movie:m1:e1");
    assert_eq!(
        (
            kept["kind"].as_str(),
            kept["parent_id"].as_str(),
            kept["item_id"].as_str()
        ),
        (Some("movie"), Some("m1"), Some("e1"))
    );
    assert_eq!(kept["position_ms"], 60_000);
    assert_eq!(kept["finished"], false);
    assert_eq!(kept["hidden"], false);

    let (st, _) = call(
        &state,
        "PUT",
        EPISODE,
        robin,
        Some(json!({
            "position_ms": 1_000, "duration_ms": 2_600_000, "title": "Ashfall",
            "subtitle": "S01E03 · The Ferry", "season": 1, "number": 3,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // The list is the latest play first, with what a Home card shows.
    let rows = list(&state, robin).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "episode:s1:ep3");
    assert_eq!(rows[0]["subtitle"], "S01E03 · The Ferry");
    assert_eq!(
        (rows[0]["season"].as_i64(), rows[0]["number"].as_i64()),
        (Some(1), Some(3))
    );
    assert_eq!(rows[1]["title"], "Amber Tide");
    assert_eq!(rows[1]["poster_url"], "http://example.test/p.jpg");
}

#[tokio::test]
async fn the_later_play_is_kept_and_a_report_can_carry_a_past_play_time() {
    let (state, _db, members) = household().await;
    let robin = Some(members[0].1.as_str());
    let (_, now) = call(&state, "PUT", FILM, robin, Some(film(600_000))).await;

    // A phone uploads what it held from last week: the play is older, so the
    // row stays, and the answer is the row that stays.
    let mut old = film(90_000);
    old["played_at"] = json!("2026-11-01T10:00:00Z");
    let (st, kept) = call(&state, "PUT", FILM, robin, Some(old)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(kept["position_ms"], 600_000);
    // The answer to a report is the value a later read gives, to the letter:
    // the server keeps the time to the millisecond (a Linux clock gives more
    // than the store keeps).
    assert_eq!(kept["played_at"], now["played_at"]);
    assert_eq!(list(&state, robin).await[0]["played_at"], now["played_at"]);

    // A play now, at an earlier place (a rewatch), replaces it.
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(film(30_000))).await;
    assert_eq!(kept["position_ms"], 30_000);
    assert_eq!(list(&state, robin).await.len(), 1);

    // A device with a fast clock does not win over every later report: a play
    // in the future is taken as now.
    let mut ahead = film(45_000);
    ahead["played_at"] = json!("2999-01-01T00:00:00Z");
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(ahead)).await;
    assert!(kept["played_at"].as_str().unwrap() < "2999", "{kept}");
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(film(50_000))).await;
    assert_eq!(kept["position_ms"], 50_000);
}

#[tokio::test]
async fn a_member_never_sees_or_changes_the_progress_of_another() {
    let (state, _db, members) = household().await;
    let robin = Some(members[0].1.as_str());
    let sam = Some(members[1].1.as_str());
    call(&state, "PUT", FILM, robin, Some(film(60_000))).await;
    call(&state, "PUT", FILM, sam, Some(film(120_000))).await;

    assert_eq!(list(&state, robin).await[0]["position_ms"], 60_000);
    assert_eq!(list(&state, sam).await[0]["position_ms"], 120_000);
    // The operator has their own list, and it is empty.
    assert!(list(&state, Some(OPERATOR)).await.is_empty());

    // Sam takes the film off their Home: Robin's is as it was.
    let (st, _) = call(&state, "DELETE", FILM, sam, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(list(&state, sam).await[0]["hidden"], true);
    assert_eq!(list(&state, robin).await[0]["hidden"], false);
}

#[tokio::test]
async fn every_role_can_report_read_and_remove_its_own_progress() {
    let (state, _db, members) = household().await;
    let mut tokens: Vec<(&str, String)> = members.iter().map(|(r, t, _)| (*r, t.clone())).collect();
    tokens.push(("admin", OPERATOR.to_string()));
    for (role, token) in &tokens {
        let t = Some(token.as_str());
        let (st, body) = call(&state, "PUT", FILM, t, Some(film(1_000))).await;
        assert_eq!(st, StatusCode::OK, "{role}: {body}");
        let (st, _) = call(&state, "GET", "/api/v1/progress", t, None).await;
        assert_eq!(st, StatusCode::OK, "{role}");
        let (st, _) = call(&state, "DELETE", FILM, t, None).await;
        assert_eq!(st, StatusCode::NO_CONTENT, "{role}");
    }
    // No token: nobody.
    let (st, _) = call(&state, "GET", "/api/v1/progress", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&state, "PUT", FILM, None, Some(film(1_000))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mark_watched_and_remove_from_home() {
    let (state, _db, members) = household().await;
    let robin = Some(members[0].1.as_str());
    // "Mark watched" is a report that says finished.
    let mut done = film(6_000_000);
    done["finished"] = json!(true);
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(done)).await;
    assert_eq!(kept["finished"], true);

    // "Remove from Home": the row stays, hidden, so an older report from
    // another device does not put the item back.
    let (st, _) = call(&state, "DELETE", FILM, robin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let mut old = film(90_000);
    old["played_at"] = json!("2026-11-01T10:00:00Z");
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(old)).await;
    assert_eq!(kept["hidden"], true);
    // Playing it again puts it back.
    let (_, kept) = call(&state, "PUT", FILM, robin, Some(film(5_000))).await;
    assert_eq!(kept["hidden"], false);
    assert_eq!(kept["finished"], false);

    // Nothing to remove is a 404, and so is somebody else's item.
    let (st, _) = call(&state, "DELETE", EPISODE, robin, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_bad_key_or_a_bad_report_is_refused_with_the_reason() {
    let (state, _db, members) = household().await;
    let robin = Some(members[0].1.as_str());
    for uri in [
        "/api/v1/progress/book:b1:f1",
        "/api/v1/progress/movie:m1",
        "/api/v1/progress/nonsense",
    ] {
        let (st, body) = call(&state, "PUT", uri, robin, Some(film(1))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("not a progress key"),
            "{body}"
        );
    }
    let (st, body) = call(
        &state,
        "PUT",
        FILM,
        robin,
        Some(json!({ "position_ms": -1, "title": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (st, body) = call(
        &state,
        "PUT",
        FILM,
        robin,
        Some(json!({ "position_ms": 1, "title": " " })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(list(&state, robin).await.is_empty());
}

#[tokio::test]
async fn deleting_a_member_deletes_their_progress() {
    let (state, db, members) = household().await;
    let (robin, robin_id) = (Some(members[0].1.as_str()), members[0].2.clone());
    let sam = Some(members[1].1.as_str());
    call(&state, "PUT", FILM, robin, Some(film(60_000))).await;
    call(&state, "PUT", FILM, sam, Some(film(60_000))).await;

    let (st, _) = call(
        &state,
        "DELETE",
        &format!("/api/v1/members/{robin_id}"),
        Some(OPERATOR),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    use skadi_store::PlaybackProgressRepo;
    assert!(db.store.progress_for(&robin_id).await.unwrap().is_empty());
    assert_eq!(list(&state, sam).await.len(), 1);
}

#[tokio::test]
async fn an_open_mode_server_keeps_one_shared_list() {
    let db = TestDb::new_store_only().await;
    let state = AppState::new_full(config(None), Some(db.store.clone()), vec![], vec![]);
    state.refresh_members().await;
    // No token at all: every caller is the operator.
    let (st, body) = call(&state, "PUT", FILM, None, Some(film(60_000))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rows = list(&state, None).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["position_ms"], 60_000);
}
