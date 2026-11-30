//! The library check (SKADI-T-0792, initiative COLLIERY-I-0693), for the
//! "Library details" page.
//!
//! - `GET /library/check`: the newest run of each kind, and one page of the
//!   items the check set to Missing, newest first.
//! - `POST /library/check/run`: run the check now for every domain, and answer
//!   what it changed.
//! - `GET /library/check/orphans`: the files in the library that no row holds,
//!   each with the item it matches or "no match" (SKADI-T-0793).
//! - `POST /library/check/orphans/confirm`: import the named files, or every
//!   matched one, at the paths where they are.
//!
//! Admin only. `household::path_allowed` refuses every path it does not name
//! to a non-admin, and it names neither of these.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use skadi_core::AppError;
use skadi_library_scan::check::{CheckChange, CheckReport};
use skadi_store::{LibraryCheckChange, LibraryCheckRepo, LibraryCheckRun, Store};

use crate::error::ApiError;
use crate::library_storage::{DEFAULT_PAGE, MAX_PAGE};
use crate::state::AppState;

/// Routes of the library check, merged into the authed API router.
pub fn library_check_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/library/check", get(overview))
        .route("/library/check/run", post(run_now))
        .route("/library/check/orphans", get(orphans))
        .route("/library/check/orphans/confirm", post(confirm))
}

fn store(state: &AppState) -> Result<&Store, ApiError> {
    state
        .store
        .as_ref()
        .ok_or_else(|| ApiError(AppError::Internal("store not configured".into())))
}

/// `GET /library/check`.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCheckOverview {
    /// The newest run of each kind, in kind order.
    pub runs: Vec<CheckRunDto>,
    /// How many items the check has set to Missing in all.
    pub total_changes: i64,
    pub limit: i64,
    pub offset: i64,
    /// One page of them, newest first.
    pub changes: Vec<CheckChangeDto>,
}

/// One run of the check for one kind.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckRunDto {
    /// `movie`, `series` or `audiobook`.
    pub kind: String,
    /// `sweep` (the end of a storage pass) or `manual`.
    pub started_by: String,
    pub started_at: String,
    pub finished_at: String,
    /// `done` or `refused`.
    pub outcome: String,
    /// Why a refused run changed nothing, in plain words. `null` when done.
    pub reason: Option<String>,
    /// Files read, files not found, files that could not be read.
    pub checked: i64,
    pub gone: i64,
    pub unreadable: i64,
    /// Items set to Missing.
    pub cleared: i64,
}

impl From<LibraryCheckRun> for CheckRunDto {
    fn from(r: LibraryCheckRun) -> Self {
        Self {
            kind: r.kind,
            started_by: r.started_by,
            started_at: r.started_at.to_rfc3339(),
            finished_at: r.finished_at.to_rfc3339(),
            outcome: r.outcome.as_str().to_string(),
            reason: r.reason,
            checked: r.checked,
            gone: r.gone,
            unreadable: r.unreadable,
            cleared: r.cleared,
        }
    }
}

/// One item the check set to Missing.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckChangeDto {
    pub kind: String,
    /// The episode or edition.
    pub acquirable_ref: String,
    /// The item's name when the change was made.
    pub label: String,
    pub old_path: String,
    /// The status it had, e.g. `Imported`.
    pub old_status: String,
    pub reason: String,
    /// It was unmonitored as well.
    pub unmonitored: bool,
    /// When (RFC 3339). `null` in the answer of a run: it is now.
    pub at: Option<String>,
}

impl From<LibraryCheckChange> for CheckChangeDto {
    fn from(c: LibraryCheckChange) -> Self {
        Self {
            kind: c.kind,
            acquirable_ref: c.acquirable_ref,
            label: c.label,
            old_path: c.old_path,
            old_status: c.old_status,
            reason: c.reason,
            unmonitored: c.unmonitored,
            at: Some(c.at.to_rfc3339()),
        }
    }
}

#[derive(Deserialize, Default)]
struct PageQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn overview(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PageQuery>,
) -> Result<Json<LibraryCheckOverview>, ApiError> {
    let store = store(&state)?;
    let limit = q.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let offset = q.offset.unwrap_or(0).max(0);
    let runs = store.last_library_check_runs().await?;
    let (changes, total) = store.list_library_check_changes(limit, offset).await?;
    Ok(Json(LibraryCheckOverview {
        runs: runs.into_iter().map(CheckRunDto::from).collect(),
        total_changes: total,
        limit,
        offset,
        changes: changes.into_iter().map(CheckChangeDto::from).collect(),
    }))
}

/// `POST /library/check/run`.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCheckRunAnswer {
    /// One report per domain, in name order.
    pub reports: Vec<CheckReportDto>,
}

/// What one run did for one kind.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckReportDto {
    pub kind: String,
    /// `done` or `refused`.
    pub outcome: String,
    /// Why nothing was changed, in plain words. `null` when done.
    pub reason: Option<String>,
    pub checked: usize,
    pub gone: usize,
    pub unreadable: usize,
    /// The items set to Missing by this run.
    pub changes: Vec<CheckChangeDto>,
}

impl CheckReportDto {
    fn from_report(r: CheckReport) -> Self {
        let kind = r.kind;
        Self {
            outcome: if r.refused.is_some() {
                "refused"
            } else {
                "done"
            }
            .to_string(),
            reason: r.refused,
            checked: r.checked,
            gone: r.gone,
            unreadable: r.unreadable,
            changes: r
                .changes
                .into_iter()
                .map(|c: CheckChange| CheckChangeDto {
                    kind: kind.clone(),
                    acquirable_ref: c.acquirable_ref,
                    label: c.label,
                    old_path: c.old_path,
                    old_status: c.old_status,
                    reason: skadi_library_scan::check::GONE_REASON.to_string(),
                    unmonitored: c.unmonitored,
                    at: None,
                })
                .collect(),
            kind,
        }
    }
}

async fn run_now(
    State(state): State<Arc<AppState>>,
    member: Option<axum::Extension<crate::household::Member>>,
) -> Result<Json<LibraryCheckRunAnswer>, ApiError> {
    // The store must be there, as for the read.
    store(&state)?;
    let by = crate::household::member_or_admin(member).name;
    tracing::info!(by, "library check: run now");
    let reports = skadi_library_scan::check::check_all("manual").await;
    Ok(Json(LibraryCheckRunAnswer {
        reports: reports
            .into_iter()
            .map(CheckReportDto::from_report)
            .collect(),
    }))
}

/// `GET /library/check/orphans`.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrphanFindingsDto {
    /// One per file, or per audiobook folder, in kind then path order.
    pub findings: Vec<OrphanFindingDto>,
}

/// A file in the library that no row holds.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrphanFindingDto {
    /// `movie`, `series` or `audiobook`.
    pub kind: String,
    /// The file to confirm. For an audiobook of many files, the first.
    pub path: String,
    /// Every file of the finding, `path` first.
    pub files: Vec<String>,
    pub size_bytes: i64,
    /// When the storage pass first met it (RFC 3339).
    pub first_seen: String,
    /// The item it matches. `null` = no match; `why` says why.
    pub matched: Option<OrphanMatchDto>,
    pub why: Option<String>,
}

/// The item a file matches.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrphanMatchDto {
    /// The episodes or edition it would be the file of.
    pub acquirable_refs: Vec<String>,
    pub label: String,
    /// Where the library's naming would put it. An import keeps the file
    /// where it is.
    pub naming_path: String,
    /// The naming path is not where the file is.
    pub naming_differs: bool,
    /// E.g. `anime series`.
    pub detail: Option<String>,
}

async fn orphans(State(state): State<Arc<AppState>>) -> Result<Json<OrphanFindingsDto>, ApiError> {
    store(&state)?;
    let findings = skadi_library_scan::orphans::findings()
        .await
        .into_iter()
        .map(|f| {
            let differs = f.naming_differs();
            OrphanFindingDto {
                kind: f.kind,
                path: f.path,
                files: f.files,
                size_bytes: f.size_bytes,
                first_seen: f.first_seen.to_rfc3339(),
                matched: f.item.map(|i| OrphanMatchDto {
                    acquirable_refs: i.acquirable_refs,
                    label: i.label,
                    naming_path: i.naming_path.to_string_lossy().into_owned(),
                    naming_differs: differs,
                    detail: i.detail,
                }),
                why: f.why,
            }
        })
        .collect();
    Ok(Json(OrphanFindingsDto { findings }))
}

/// Body of `POST /library/check/orphans/confirm`: the paths to import, or
/// `all` for every matched file.
#[derive(Deserialize, Default)]
struct ConfirmBody {
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    all: bool,
}

/// `POST /library/check/orphans/confirm`.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrphanConfirmAnswer {
    pub results: Vec<OrphanConfirmDto>,
}

/// What a confirm did with one path.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrphanConfirmDto {
    pub path: String,
    /// Imported at this path now.
    pub imported: bool,
    pub label: Option<String>,
    /// Why it was not imported.
    pub reason: Option<String>,
}

async fn confirm(
    State(state): State<Arc<AppState>>,
    member: Option<axum::Extension<crate::household::Member>>,
    Json(body): Json<ConfirmBody>,
) -> Result<Json<OrphanConfirmAnswer>, ApiError> {
    store(&state)?;
    if body.paths.is_empty() && !body.all {
        return Err(ApiError(AppError::Validation(
            "name the paths to import, or send all: true".into(),
        )));
    }
    let by = crate::household::member_or_admin(member).name;
    let results = skadi_library_scan::orphans::confirm(&body.paths, body.all, &by)
        .await
        .into_iter()
        .map(|r| OrphanConfirmDto {
            path: r.path,
            imported: r.imported,
            label: r.label,
            reason: r.reason,
        })
        .collect();
    Ok(Json(OrphanConfirmAnswer { results }))
}
