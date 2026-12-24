//! The admin's pass over the files already in the library (SKADI-T-0836,
//! SKADI-A-0007), for the "Library details" page and the page of a film or a
//! show.
//!
//! - `GET /library/audio-tracks`: how many files may need the playable sound
//!   track and their size, how many wait, how the others ended, and the
//!   newest failures.
//! - `POST /library/audio-tracks/run`: queue the files that may need it:
//!   every one, or those of one film or one show. The workers take them, one
//!   file at a time.
//! - `POST /library/audio-tracks/stop`: remove the files of the pass that
//!   wait. A file that is running ends its run.
//!
//! Nothing starts by itself: a deploy must not begin to write hundreds of
//! large files again. The queue is in the store, so a pass goes on after a
//! restart.
//!
//! Admin only. `household::path_allowed` refuses every path it does not name
//! to a non-admin, and it names none of these.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use skadi_core::AppError;
use skadi_store::{
    AudioTrackJobRepo, AudioTrackJobState, ConfigRepo, Store, count_audio_track_jobs,
};

use super::{AudioTrackSource, ENABLED_KEY, job_kind, nudge, sources};
use crate::error::ApiError;
use crate::state::AppState;

/// How many failures the overview lists.
const FAILURES: i64 = 50;

/// Routes of the pass, merged into the authed API router.
pub fn audio_track_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/library/audio-tracks", get(overview))
        .route("/library/audio-tracks/run", post(run))
        .route("/library/audio-tracks/stop", post(stop))
}

fn store(state: &AppState) -> Result<&Store, ApiError> {
    state
        .store
        .as_ref()
        .ok_or_else(|| ApiError(AppError::Internal("store not configured".into())))
}

/// `GET /library/audio-tracks`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackOverview {
    /// `import.add_playable_audio`. While it is off the queue waits.
    pub enabled: bool,
    /// The files that may need the track and were never queued, per kind.
    pub needs: Vec<AudioTrackNeed>,
    /// Files that wait for the worker.
    pub queued: i64,
    /// Files that got the track.
    pub done: i64,
    /// Files that did not need it, or cannot take it.
    pub skipped: i64,
    /// Files whose every try failed.
    pub failed: i64,
    /// The newest failures.
    pub failures: Vec<AudioTrackFailure>,
}

/// The files of one kind that may need the track.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackNeed {
    /// `movie` or `series`.
    pub kind: String,
    pub files: i64,
    /// Their size together. Each file needs room for a second copy of itself
    /// while it runs.
    pub bytes: i64,
}

/// A file whose every try failed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackFailure {
    pub kind: String,
    pub acquirable_ref: String,
    /// The film, or the show and the episode. `null` when the item is gone.
    pub title: Option<String>,
    /// What the last try said.
    pub message: String,
    /// When (RFC 3339).
    pub at: String,
}

/// What a domain has that was never queued.
async fn needs_of(
    source: &dyn AudioTrackSource,
    known: &HashMap<String, AudioTrackJobState>,
    parent: Option<&str>,
) -> Result<Vec<super::Candidate>, ApiError> {
    let all = source.candidates(parent).await?;
    Ok(all
        .into_iter()
        // A failed file is offered again: a pass gives it its tries back.
        .filter(|c| {
            matches!(
                known.get(&c.acquirable_ref),
                None | Some(AudioTrackJobState::Failed)
            )
        })
        .collect())
}

async fn overview(
    State(state): State<Arc<AppState>>,
) -> Result<Json<AudioTrackOverview>, ApiError> {
    let store = store(&state)?;
    let states = store.audio_track_job_states().await?;
    let counts = count_audio_track_jobs(&states);
    let known: HashMap<String, AudioTrackJobState> = states.into_iter().collect();
    let sources = sources();
    let mut needs = Vec::new();
    for source in &sources {
        let list = needs_of(source.as_ref(), &known, None).await?;
        needs.push(AudioTrackNeed {
            kind: job_kind(source.kind()).to_string(),
            files: list.len() as i64,
            bytes: list.iter().map(|c| c.size_bytes).sum::<u64>() as i64,
        });
    }
    let mut failures = Vec::new();
    for job in store
        .audio_track_jobs_in(AudioTrackJobState::Failed, FAILURES)
        .await?
    {
        let mut title = None;
        for source in &sources {
            if job_kind(source.kind()) == job.kind {
                title = source
                    .locate(&job.acquirable_ref)
                    .await
                    .ok()
                    .flatten()
                    .map(|l| l.title);
            }
        }
        failures.push(AudioTrackFailure {
            kind: job.kind,
            acquirable_ref: job.acquirable_ref,
            title,
            message: job.message.unwrap_or_default(),
            at: job.updated_at.to_rfc3339(),
        });
    }
    let enabled = match store.get_config(ENABLED_KEY).await? {
        Some(entry) => !matches!(
            entry.value.to_ascii_lowercase().as_str(),
            "false" | "0" | "no"
        ),
        None => true,
    };
    Ok(Json(AudioTrackOverview {
        enabled,
        needs,
        queued: counts.queued,
        done: counts.done,
        skipped: counts.skipped,
        failed: counts.failed,
        failures,
    }))
}

/// `POST /library/audio-tracks/run`.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackRunBody {
    /// `movie` or `series`. Absent: both.
    #[serde(default)]
    pub kind: Option<String>,
    /// One film (the movie id) or one show (the series id); needs `kind`.
    /// Absent: every file of the kind.
    #[serde(default)]
    pub parent: Option<String>,
}

/// What a run queued.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackRunAnswer {
    /// How many files were queued by this call.
    pub queued: i64,
    /// Their size together.
    pub bytes: i64,
}

async fn run(
    State(state): State<Arc<AppState>>,
    member: Option<axum::Extension<crate::household::Member>>,
    body: Option<Json<AudioTrackRunBody>>,
) -> Result<Json<AudioTrackRunAnswer>, ApiError> {
    let store = store(&state)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body.parent.is_some() && body.kind.is_none() {
        return Err(ApiError(AppError::Validation(
            "`parent` names a film or a show: send `kind` (`movie` or `series`) with it".into(),
        )));
    }
    let sources: Vec<_> = sources()
        .into_iter()
        .filter(|s| body.kind.as_deref().is_none_or(|k| k == job_kind(s.kind())))
        .collect();
    if let Some(kind) = &body.kind
        && sources.is_empty()
    {
        return Err(ApiError(AppError::Validation(format!(
            "no domain of kind `{kind}` adds sound tracks; the kinds are `movie` and `series`"
        ))));
    }
    let known: HashMap<String, AudioTrackJobState> =
        store.audio_track_job_states().await?.into_iter().collect();
    let (mut queued, mut bytes) = (0usize, 0u64);
    for source in &sources {
        let list = needs_of(source.as_ref(), &known, body.parent.as_deref()).await?;
        let refs: Vec<String> = list.iter().map(|c| c.acquirable_ref.clone()).collect();
        queued += store
            .queue_audio_track_backfill(job_kind(source.kind()), &refs, Utc::now())
            .await?;
        bytes += list.iter().map(|c| c.size_bytes).sum::<u64>();
    }
    let by = crate::household::member_or_admin(member).name;
    tracing::info!(by, queued, kind = ?body.kind, parent = ?body.parent, "audio track: pass started");
    if queued > 0 {
        nudge();
    }
    Ok(Json(AudioTrackRunAnswer {
        queued: queued as i64,
        bytes: bytes as i64,
    }))
}

/// What a stop removed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackStopAnswer {
    /// How many waiting files of the pass were taken off the queue.
    pub removed: i64,
}

async fn stop(
    State(state): State<Arc<AppState>>,
    member: Option<axum::Extension<crate::household::Member>>,
) -> Result<Json<AudioTrackStopAnswer>, ApiError> {
    let removed = store(&state)?.cancel_audio_track_backfill().await?;
    let by = crate::household::member_or_admin(member).name;
    tracing::info!(by, removed, "audio track: pass stopped");
    Ok(Json(AudioTrackStopAnswer {
        removed: removed as i64,
    }))
}
