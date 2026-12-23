//! Playback progress per household member (SKADI-T-0813, SKADI-A-0006).
//!
//! Where the caller is in a film or an episode, so "pick up where you left
//! off" works on every device. A client reports as it plays
//! (`PUT /progress/{key}`), reads its list for Home and for resume
//! (`GET /progress`), and takes an item off Home (`DELETE /progress/{key}`).
//!
//! Every route is the caller's own: the member comes from the token, never
//! from the request. Every role may use them, kids included. In open mode
//! there are no members, so every caller is the operator and there is one
//! shared list.
//!
//! The rules are the store's ([`skadi_store::PlaybackProgressRepo`]): the
//! most recent play wins, and a removal holds against an older report.
//!
//! The row carries what a Home card shows (title, subtitle, poster) as the
//! device that played had it. So the list needs no join with a domain, and a
//! client finds the episode after a finished one from the series, by its own
//! rule, as the Android app has done since SKADI-T-0578. Audiobooks are not
//! here (SKADI-A-0005, SKADI-T-0748).

use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use skadi_core::AppError;
use skadi_store::{PlaybackProgress, PlaybackProgressRepo};

use crate::error::ApiError;
use crate::household::{Member, member_or_admin};
use crate::state::AppState;

/// One item of the caller's progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ProgressDto {
    /// `movie:<movie id>:<edition id>` or `episode:<series id>:<episode id>`.
    pub key: String,
    /// `movie` or `episode`.
    pub kind: String,
    /// The movie id, or the series id.
    pub parent_id: String,
    /// The edition id, or the episode id.
    pub item_id: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    /// Played to the end.
    pub finished: bool,
    /// Taken off Home by the member. A client does not show a hidden item,
    /// and does not show its own copy of it either.
    pub hidden: bool,
    /// When it was played, as the device said.
    pub played_at: DateTime<Utc>,
    pub title: String,
    pub subtitle: Option<String>,
    pub poster_url: Option<String>,
    /// Episodes only.
    pub season: Option<i32>,
    pub number: Option<i32>,
}

impl From<PlaybackProgress> for ProgressDto {
    fn from(p: PlaybackProgress) -> Self {
        ProgressDto {
            key: p.item_key,
            kind: p.kind,
            parent_id: p.parent_id,
            item_id: p.item_id,
            position_ms: p.position_ms,
            duration_ms: p.duration_ms,
            finished: p.finished,
            hidden: p.hidden,
            played_at: p.played_at,
            title: p.title,
            subtitle: p.subtitle,
            poster_url: p.poster_url,
            season: p.season,
            number: p.number,
        }
    }
}

/// A report of where the caller is in one item.
#[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
pub struct ProgressReport {
    pub position_ms: i64,
    #[serde(default)]
    pub duration_ms: i64,
    /// Played to the end. "Mark watched" is a report with this set.
    #[serde(default)]
    pub finished: bool,
    /// When it was played. Absent: now. A device that was offline, and a
    /// device that uploads what it held before it knew the server, send the
    /// time of the play.
    #[serde(default)]
    pub played_at: Option<DateTime<Utc>>,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub season: Option<i32>,
    #[serde(default)]
    pub number: Option<i32>,
}

/// The parts of a progress key: `(kind, parent id, item id)`. A key is
/// `movie:<movie id>:<edition id>` or `episode:<series id>:<episode id>`.
pub fn parse_key(key: &str) -> Result<(&str, &str, &str), AppError> {
    let mut parts = key.split(':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(kind @ ("movie" | "episode")), Some(parent), Some(item), None)
            if !parent.is_empty() && !item.is_empty() =>
        {
            Ok((kind, parent, item))
        }
        _ => Err(AppError::Validation(format!(
            "not a progress key: {key:?}. A key is movie:<movie id>:<edition id> or \
             episode:<series id>:<episode id>"
        ))),
    }
}

/// The progress routes, merged into the authed API router.
pub fn progress_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/progress", get(list))
        .route("/progress/{key}", put(report).delete(remove))
}

fn store(state: &AppState) -> Result<&skadi_store::Store, ApiError> {
    state
        .store
        .as_ref()
        .ok_or_else(|| ApiError(AppError::Internal("no store configured".into())))
}

/// `GET /progress` — the caller's progress, the latest play first. Hidden
/// items are in the list, marked.
async fn list(
    State(state): State<Arc<AppState>>,
    member: Option<Extension<Member>>,
) -> Result<Json<Vec<ProgressDto>>, ApiError> {
    let member = member_or_admin(member);
    let rows = store(&state)?.progress_for(&member.id).await?;
    Ok(Json(rows.into_iter().map(ProgressDto::from).collect()))
}

/// `PUT /progress/{key}` — report where the caller is. Answers with the item
/// as the server holds it after the call: this report, or a later play that
/// stays.
async fn report(
    State(state): State<Arc<AppState>>,
    member: Option<Extension<Member>>,
    Path(key): Path<String>,
    Json(body): Json<ProgressReport>,
) -> Result<Json<ProgressDto>, ApiError> {
    let member = member_or_admin(member);
    let (kind, parent_id, item_id) = parse_key(&key)?;
    if body.position_ms < 0 || body.duration_ms < 0 {
        return Err(ApiError(AppError::Validation(
            "position_ms and duration_ms cannot be negative".into(),
        )));
    }
    if body.title.trim().is_empty() {
        return Err(ApiError(AppError::Validation(
            "title cannot be empty: it is what Home shows".into(),
        )));
    }
    // A play cannot be later than now: a device with a fast clock would
    // otherwise win over every report after it.
    let now = Utc::now();
    let played_at = body.played_at.map_or(now, |at| at.min(now));
    // To the millisecond: the store keeps less than a clock gives (a
    // nanosecond on Linux), and the answer to this call must be the value
    // that a later read gives.
    let played_at =
        DateTime::from_timestamp_millis(played_at.timestamp_millis()).unwrap_or(played_at);
    let row = PlaybackProgress {
        member_id: member.id,
        item_key: key.clone(),
        kind: kind.to_string(),
        parent_id: parent_id.to_string(),
        item_id: item_id.to_string(),
        position_ms: body.position_ms,
        duration_ms: body.duration_ms,
        finished: body.finished,
        hidden: false,
        played_at,
        title: body.title.trim().to_string(),
        subtitle: body.subtitle.filter(|s| !s.trim().is_empty()),
        poster_url: body.poster_url.filter(|s| !s.trim().is_empty()),
        season: body.season,
        number: body.number,
    };
    let kept = store(&state)?.report_progress(&row).await?;
    Ok(Json(ProgressDto::from(kept)))
}

/// `DELETE /progress/{key}` — take the item off the caller's Home. The item
/// comes back when it is played again.
async fn remove(
    State(state): State<Arc<AppState>>,
    member: Option<Extension<Member>>,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    let member = member_or_admin(member);
    parse_key(&key)?;
    if store(&state)?
        .hide_progress(&member.id, &key, Utc::now())
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(AppError::NotFound(format!(
            "no progress for {key}"
        ))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_a_film_or_an_episode() {
        assert_eq!(parse_key("movie:m1:e1").unwrap(), ("movie", "m1", "e1"));
        assert_eq!(
            parse_key("episode:s1:ep3").unwrap(),
            ("episode", "s1", "ep3")
        );
        for bad in [
            "",
            "movie",
            "movie:m1",
            "movie::e1",
            "movie:m1:",
            "book:b1:f1",
            "movie:m1:e1:x",
        ] {
            assert!(parse_key(bad).is_err(), "{bad:?}");
        }
    }
}
