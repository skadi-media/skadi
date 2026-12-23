//! Playback progress with the server (SKADI-T-0816, SKADI-A-0006).
//!
//! The server keeps where each member is in a film or an episode
//! (SKADI-T-0813). The browser keeps its own copy in `localStorage`, as it
//! always did: the player reads that copy to resume, and it is what works
//! with the server out of reach. This module keeps the two in step.
//!
//! - **Down** ([`sync_down`]): the server's rows are read, and a row whose
//!   play is later than the browser's copy replaces it. The player and the
//!   detail page then resume from it with no change to how they read.
//! - **Up** ([`report`]): the player reports as it plays. The most recent
//!   play wins on the server, so a report is safe to send late or twice.
//! - **Once** ([`upload_local_once`]): what this browser held before it knew
//!   the server is sent, with the time of each play where the browser kept
//!   one.
//!
//! Films and episodes only. The audiobook player keeps its place in another
//! form and does not report (SKADI-A-0005, SKADI-T-0748).

use serde::{Deserialize, Serialize};

use crate::api;

/// One item of the caller's progress, as `GET /progress` gives it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Progress {
    pub key: String,
    pub kind: String,
    pub parent_id: String,
    pub item_id: String,
    pub position_ms: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub hidden: bool,
    /// RFC 3339.
    pub played_at: String,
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

/// What a Home card shows for an item: sent with each report, so the list
/// needs no lookup.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Card {
    /// The film, or the show.
    pub title: String,
    /// An episode: "S01E03 · Its title".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i32>,
}

/// A report of a place: the body of `PUT /progress/{key}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    pub position_ms: i64,
    pub duration_ms: i64,
    pub finished: bool,
    /// When it was played, RFC 3339. Absent: now, by the server's clock.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played_at: Option<String>,
    #[serde(flatten)]
    pub card: Card,
}

/// Seconds to the server's milliseconds. A place that is not a number (the
/// video has no duration yet) is 0.
#[must_use]
pub fn to_ms(secs: f64) -> i64 {
    if secs.is_finite() && secs > 0.0 {
        (secs * 1000.0).round() as i64
    } else {
        0
    }
}

/// What the browser should hold for an item after it reads the server's row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Local {
    /// The browser's copy is the later play, or there is no row: leave it.
    Keep,
    /// The server's play is later: hold this place (seconds), played at this
    /// time (milliseconds since 1970).
    Take { secs: f64, at_ms: f64 },
    /// The server's play is later, and it is finished or was taken off Home:
    /// hold no place.
    Clear,
}

/// Decide between the browser's copy of a place and the server's row.
/// `local_at_ms` is when the browser's copy was played, when it knows (a
/// copy from before SKADI-T-0816 has no time, and loses to any row).
#[must_use]
pub fn reconcile(has_local: bool, local_at_ms: Option<f64>, server: &Progress) -> Local {
    let server_at = js_sys::Date::parse(&server.played_at);
    if server_at.is_nan() {
        return Local::Keep;
    }
    if has_local && local_at_ms.is_some_and(|at| at >= server_at) {
        return Local::Keep;
    }
    if server.finished || server.hidden {
        return if has_local { Local::Clear } else { Local::Keep };
    }
    Local::Take {
        secs: server.position_ms as f64 / 1000.0,
        at_ms: server_at,
    }
}

/// Read the caller's progress and bring the browser's copies up to it: a
/// row with a later play replaces the browser's place. Returns the rows, or
/// `None` with the server out of reach (the browser's copies stay as they
/// are).
pub async fn sync_down() -> Option<Vec<Progress>> {
    let rows = api::list_progress().await.ok()?;
    for row in &rows {
        let local = crate::watch::saved_position(&row.key);
        match reconcile(local.is_some(), crate::watch::saved_at_ms(&row.key), row) {
            Local::Keep => {}
            Local::Take { secs, at_ms } => crate::watch::hold_position(&row.key, secs, at_ms),
            Local::Clear => crate::watch::forget_position(&row.key),
        }
    }
    Some(rows)
}

/// Report a place to the server. A failure is not an error to show: the
/// browser's copy holds the place, and the next report carries it.
pub async fn report(key: &str, secs: f64, duration_secs: f64, finished: bool, card: &Card) {
    let body = Report {
        position_ms: to_ms(secs),
        duration_ms: to_ms(duration_secs),
        finished,
        played_at: None,
        card: card.clone(),
    };
    let _ = api::report_progress(key, &body).await;
}

/// The flag that says this browser's places from before it knew the server
/// were sent. One per browser, not per account: a sign-in and a sign-out
/// clear the places held here, so only the account that was signed in when
/// the browser first knew the server has any to send.
const UPLOADED_KEY: &str = "skadi.progress.uploaded";

/// The time given to a place the browser kept with no time of play: old
/// enough that any play the server knows is later.
const UNDATED: &str = "2020-01-01T00:00:00Z";

/// Send, once per browser, the places this browser held before
/// it knew the server (SKADI-T-0816). Each goes with the time of its play
/// where the browser kept one, so it does not undo a later play made on
/// another device. The titles come from the library lists; a place whose
/// film or show is not in the library any more is not sent.
pub async fn upload_local_once() {
    let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return;
    };
    let flag = UPLOADED_KEY;
    if storage.get_item(flag).ok().flatten().is_some() {
        return;
    }
    let keys = crate::watch::held_keys();
    if !keys.is_empty() {
        let movies = match crate::library_store::movies() {
            Some(m) => m,
            None => api::list_movies().await.unwrap_or_default(),
        };
        let series = match crate::library_store::series() {
            Some(s) => s,
            None => api::list_series().await.unwrap_or_default(),
        };
        for key in keys {
            let Some(secs) = crate::watch::saved_position(&key) else {
                continue;
            };
            let Some(card) = card_for(&key, &movies, &series) else {
                continue;
            };
            let played_at = crate::watch::saved_at_ms(&key)
                .map(|ms| String::from(js_sys::Date::new(&ms.into()).to_iso_string()))
                .unwrap_or_else(|| UNDATED.to_string());
            let body = Report {
                position_ms: to_ms(secs),
                duration_ms: 0,
                finished: false,
                played_at: Some(played_at),
                card,
            };
            if api::report_progress(&key, &body).await.is_err() {
                // Out of reach: try again at the next start.
                return;
            }
        }
    }
    let _ = storage.set_item(flag, "1");
}

/// The card of a held place, from the library lists. `None`: the key is not
/// a film's or an episode's, or its film or show is not in the lists.
#[must_use]
pub fn card_for(key: &str, movies: &[api::Movie], series: &[api::Series]) -> Option<Card> {
    let mut parts = key.split(':');
    match (parts.next()?, parts.next()?, parts.next()?) {
        ("movie", id, _) => movies.iter().find(|m| m.id == id).map(|m| Card {
            title: m.title.clone(),
            poster_url: m.poster_url.clone(),
            ..Default::default()
        }),
        ("episode", sid, eid) => series.iter().find(|s| s.id == sid).map(|s| {
            let ep = s.episodes.iter().find(|e| e.id == eid);
            Card {
                title: s.title.clone(),
                subtitle: ep.map(|e| episode_subtitle(e.season, e.number, e.title.as_deref())),
                poster_url: s.poster_url.clone(),
                season: ep.map(|e| i32::from(e.season)),
                number: ep.map(|e| i32::from(e.number)),
            }
        }),
        _ => None,
    }
}

/// An episode's line on a card: "S01E03 · Its title", or the code alone.
#[must_use]
pub fn episode_subtitle(season: u16, number: u16, title: Option<&str>) -> String {
    let code = crate::watch::episode_code(season, number);
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("{code} · {t}"),
        None => code,
    }
}
