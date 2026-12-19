//! Row state, filter and sort model of the Downloads list (`/downloaders`,
//! SKADI-T-0686). Pure: the component in `app.rs` holds a [`StateFilter`] and
//! two [`SortState`]s in signals and calls [`visible`] on each poll. Because the
//! filter and sort live outside the fetched rows, a poll refresh changes only
//! the values, never the selection.
//!
//! Every row has exactly one [`RowState`] ([`row_state`]), so the chip counts of
//! [`state_counts`] add up to the "All" count. The row badges ([`row_badge`],
//! SKADI-T-0687) come from the same state, so a badge always matches its chip;
//! bulk select (SKADI-T-0688, [`Selection`], [`bulk_targets`]) keys off the
//! row `id`. The manual import of a finished transfer (SKADI-T-0689,
//! [`import_action`], [`plan_view`], [`import_result`]) reads the row's
//! `import` facts.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::api::{Download, ImportOutcome, ImportPlan};

/// The one state a row is in, for the chips and (later) the row badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowState {
    /// `downloading`, `queued`, or any status this build does not know.
    Downloading,
    /// Completed and still managed (the API reports `seeding`).
    Seeding,
    Paused,
    /// The worker saw no peers and no progress for its stall timeout.
    Stalled,
    /// Status `error`, or a row of any status that carries an error message.
    Errored,
}

impl RowState {
    /// Wire/class key (`downloading`, `seeding`, …).
    pub fn key(self) -> &'static str {
        match self {
            RowState::Downloading => "downloading",
            RowState::Seeding => "seeding",
            RowState::Paused => "paused",
            RowState::Stalled => "stalled",
            RowState::Errored => "errored",
        }
    }
}

/// Status of a job the worker holds because it can never fit in its download
/// buffer (SKADI-T-0784). The row carries the reason; Resume retries it.
pub const BUFFER_TOO_SMALL: &str = "buffer_too_small";

/// Status of a job the worker set aside after a stretch with no progress
/// (SKADI-T-0789). The row carries the reason, the try count and when it
/// comes back; Resume brings it back now.
pub const SET_ASIDE: &str = "set_aside";

/// How the reason of a download stopped for good after its last set-aside
/// begins (the store's `NO_PROGRESS_STOP`, SKADI-T-0789).
pub const NO_PROGRESS_STOP: &str = "Stopped after ";

/// Whether a row offers Resume: a paused row, one held as too big for the
/// worker's buffer (Resume is its retry, SKADI-T-0784), or one set aside
/// (Resume brings it back now, SKADI-T-0791).
#[must_use]
pub fn is_resumable(status: &str) -> bool {
    status == "paused" || status == BUFFER_TOO_SMALL || status == SET_ASIDE
}

/// The state of one row. An error wins over the status, so a stalled or
/// seeding row that failed counts once, under Errored. A set-aside row is held,
/// like a paused one: its reason is not an error (SKADI-T-0791).
pub fn row_state(d: &Download) -> RowState {
    if d.status == SET_ASIDE {
        return RowState::Paused;
    }
    let has_error = d.error.as_deref().is_some_and(|e| !e.trim().is_empty());
    if has_error || d.status == "error" || d.status == BUFFER_TOO_SMALL {
        return RowState::Errored;
    }
    match d.status.as_str() {
        "seeding" => RowState::Seeding,
        "paused" => RowState::Paused,
        "stalled" => RowState::Stalled,
        _ => RowState::Downloading,
    }
}

impl RowState {
    /// The status level of the state, in the class names that `.badge`,
    /// `.status-dot` and `.health-dot` share (`ok` / `pending` / `warn` / `bad`
    /// / `muted`).
    pub fn level(self) -> &'static str {
        match self {
            RowState::Downloading => "pending",
            RowState::Seeding => "ok",
            RowState::Paused => "muted",
            RowState::Stalled => "warn",
            RowState::Errored => "bad",
        }
    }
}

/// The badge a row shows before its name (SKADI-T-0687). Only the states that
/// need attention have one: a healthy row stays quiet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowBadge {
    pub label: &'static str,
    /// `.badge` level class (`warn` / `bad`), the same as [`RowState::level`].
    pub level: &'static str,
    /// The tooltip.
    pub title: String,
}

/// Tooltip of the "Stalled" badge when the stalled time is unknown (a daemon
/// older than SKADI-T-0708): the rule, not a duration.
pub const STALLED_TITLE: &str = "No peers and no progress for the stall timeout";

/// Tooltip of the "Stalled" badge: "Stalled for 2h 10m — …" when the row
/// carries its stalled time (`secs` since it, SKADI-T-0708), else the rule
/// alone. Pure.
pub fn stalled_title(secs: Option<f64>) -> String {
    match secs.filter(|s| s.is_finite()) {
        Some(secs) => format!("Stalled for {} — {}", duration_label(secs), STALLED_TITLE),
        None => STALLED_TITLE.to_string(),
    }
}

/// `45s`, `12m`, `2h 10m`, `3d 4h`: an elapsed time for a tooltip. Pure.
pub fn duration_label(secs: f64) -> String {
    let secs = secs.max(0.0) as u64;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3_599 => format!("{}m", secs / 60),
        3_600..=86_399 => format!("{}h {}m", secs / 3_600, (secs % 3_600) / 60),
        _ => format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3_600),
    }
}

/// The message of an errored row: its error text, else a fixed line, so an
/// errored row always shows why.
pub fn error_message(d: &Download) -> Option<String> {
    if row_state(d) != RowState::Errored {
        return None;
    }
    Some(
        d.error
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(if d.status == BUFFER_TOO_SMALL {
                "The download does not fit in the worker's download buffer."
            } else {
                "The transfer failed. The worker gave no reason."
            })
            .to_string(),
    )
}

/// The badge of one row: "Stalled" (warn) or "Error" (bad, the message as
/// tooltip); `None` for a downloading, seeding or paused row. The stalled
/// tooltip gives no duration; [`row_badge_at`] does.
pub fn row_badge(d: &Download) -> Option<RowBadge> {
    row_badge_at(d, None)
}

/// [`row_badge`] with the seconds the row has been stalled, for the tooltip
/// (SKADI-T-0708).
pub fn row_badge_at(d: &Download, stalled_for_secs: Option<f64>) -> Option<RowBadge> {
    let state = row_state(d);
    if d.status == SET_ASIDE {
        return Some(RowBadge {
            label: "Set aside",
            level: "warn",
            title: set_aside_line(d, None).unwrap_or_default(),
        });
    }
    match state {
        RowState::Stalled => Some(RowBadge {
            label: "Stalled",
            level: state.level(),
            title: stalled_title(stalled_for_secs),
        }),
        RowState::Errored => Some(RowBadge {
            label: if d.status == BUFFER_TOO_SMALL {
                "Too big for buffer"
            } else if d
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with(NO_PROGRESS_STOP))
            {
                // Stopped for good after its last set-aside (SKADI-T-0791).
                "Gave up"
            } else {
                "Error"
            },
            level: state.level(),
            title: error_message(d).unwrap_or_default(),
        }),
        _ => None,
    }
}

/// The line under a set-aside row (SKADI-T-0791): why, how many times in a
/// row, and when it comes back. `secs_to_return` is the time until
/// `retry_after` when the caller can read the clock; `None` leaves it out.
/// `None` for any other row. Pure.
#[must_use]
pub fn set_aside_line(d: &Download, secs_to_return: Option<f64>) -> Option<String> {
    if d.status != SET_ASIDE {
        return None;
    }
    let reason = d
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .unwrap_or("No progress.");
    let n = d.set_aside_count.max(1);
    let times = if n == 1 {
        "1 time".to_string()
    } else {
        format!("{n} times")
    };
    let back = match secs_to_return.filter(|s| s.is_finite()) {
        Some(s) if s > 0.0 => format!(" Back in the queue in {}.", duration_label(s)),
        Some(_) => " Back in the queue at the next worker tick.".to_string(),
        None => String::new(),
    };
    Some(format!("Set aside {times} in a row: {reason}{back}"))
}

/// A buffer share typed in the settings form (SKADI-T-0791): a number of GB,
/// 0 or more; anything else keeps `current`. Pure.
#[must_use]
pub fn parse_share(input: &str, current: f64) -> f64 {
    input
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(current)
}

/// Where the buffer share of `queue` is set, for the hint under its field
/// (SKADI-T-0791): the worker's environment (named, as it wins at each worker
/// start), these settings, or the default. Pure.
#[must_use]
pub fn share_set_in_hint(
    queue: &str,
    set_in: &std::collections::BTreeMap<String, String>,
) -> String {
    let var = format!(
        "SKADI_WORKER_BUFFER_SHARE_{}_GB",
        queue.to_ascii_uppercase()
    );
    match set_in.get(queue).map(String::as_str) {
        Some("env") => format!(
            "set in the worker's environment ({var}); it wins at each worker start · 0 = no cap"
        ),
        Some("runtime") => "set here · 0 = no cap".to_string(),
        _ => "default · 0 = no cap".to_string(),
    }
}

/// The name of a media queue for a person (`film`, `TV`, `audiobook`); empty
/// for a row from an older daemon.
#[must_use]
pub fn queue_name(queue: &str) -> &'static str {
    match queue {
        "movie" => "film",
        "tv" => "TV",
        "audiobook" => "audiobook",
        _ => "",
    }
}

/// A filter chip: every row, or the rows in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateFilter {
    All,
    Only(RowState),
}

/// The chips, in display order.
pub const FILTERS: [StateFilter; 6] = [
    StateFilter::All,
    StateFilter::Only(RowState::Downloading),
    StateFilter::Only(RowState::Seeding),
    StateFilter::Only(RowState::Paused),
    StateFilter::Only(RowState::Stalled),
    StateFilter::Only(RowState::Errored),
];

/// localStorage key of the selected chip.
pub const FILTER_STORAGE_KEY: &str = "downloads_filter";

impl StateFilter {
    /// Storage key (`all`, or the [`RowState::key`]).
    pub fn key(self) -> &'static str {
        match self {
            StateFilter::All => "all",
            StateFilter::Only(s) => s.key(),
        }
    }

    /// The chip label.
    pub fn label(self) -> &'static str {
        match self {
            StateFilter::All => "All",
            StateFilter::Only(RowState::Downloading) => "Downloading",
            StateFilter::Only(RowState::Seeding) => "Seeding",
            StateFilter::Only(RowState::Paused) => "Paused",
            StateFilter::Only(RowState::Stalled) => "Stalled",
            StateFilter::Only(RowState::Errored) => "Errored",
        }
    }

    /// Back from a stored key; anything unknown (or nothing) is All.
    pub fn from_key(key: Option<&str>) -> StateFilter {
        FILTERS
            .into_iter()
            .find(|f| Some(f.key()) == key)
            .unwrap_or(StateFilter::All)
    }

    pub fn matches(self, d: &Download) -> bool {
        match self {
            StateFilter::All => true,
            StateFilter::Only(s) => row_state(d) == s,
        }
    }
}

/// Rows per chip, in [`FILTERS`] order.
pub fn state_counts(rows: &[Download]) -> Vec<(StateFilter, usize)> {
    FILTERS
        .into_iter()
        .map(|f| (f, rows.iter().filter(|d| f.matches(d)).count()))
        .collect()
}

/// A sortable column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortKey {
    Name,
    Size,
    Progress,
    Down,
    Up,
    Peers,
    Eta,
    Ratio,
    Added,
}

const SORT_KEYS: [SortKey; 9] = [
    SortKey::Name,
    SortKey::Size,
    SortKey::Progress,
    SortKey::Down,
    SortKey::Up,
    SortKey::Peers,
    SortKey::Eta,
    SortKey::Ratio,
    SortKey::Added,
];

impl SortKey {
    pub fn key(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Progress => "progress",
            SortKey::Down => "down",
            SortKey::Up => "up",
            SortKey::Peers => "peers",
            SortKey::Eta => "eta",
            SortKey::Ratio => "ratio",
            SortKey::Added => "added",
        }
    }

    pub fn from_key(key: &str) -> Option<SortKey> {
        SORT_KEYS.into_iter().find(|k| k.key() == key)
    }
}

/// The header of the active table: column and label, in grid order.
pub const ACTIVE_COLUMNS: [(SortKey, &str); 8] = [
    (SortKey::Name, "Name"),
    (SortKey::Size, "Size"),
    (SortKey::Progress, "Progress"),
    (SortKey::Down, "↓ Spd"),
    (SortKey::Up, "↑ Spd"),
    (SortKey::Peers, "Peers"),
    (SortKey::Eta, "ETA"),
    (SortKey::Added, "Added"),
];

/// The header of the Seeding list.
pub const SEEDING_COLUMNS: [(SortKey, &str); 5] = [
    (SortKey::Name, "Name"),
    (SortKey::Size, "Size"),
    (SortKey::Up, "↑ Spd"),
    (SortKey::Ratio, "Ratio"),
    (SortKey::Added, "Added"),
];

/// localStorage keys of the two sort states.
pub const ACTIVE_SORT_STORAGE_KEY: &str = "downloads_sort";
pub const SEEDING_SORT_STORAGE_KEY: &str = "seeding_sort";

/// Column plus direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortState {
    pub key: SortKey,
    pub asc: bool,
}

impl Default for SortState {
    /// Newest first: `created_at` does not change between polls, so the rows
    /// hold still (a live column such as progress reorders them as they tick).
    fn default() -> Self {
        SortState {
            key: SortKey::Added,
            asc: false,
        }
    }
}

impl SortState {
    /// A header click: the same column flips direction, a new column starts
    /// ascending.
    pub fn clicked(self, key: SortKey) -> SortState {
        if self.key == key {
            SortState {
                key,
                asc: !self.asc,
            }
        } else {
            SortState { key, asc: true }
        }
    }

    /// `added:desc` and the like, for localStorage.
    pub fn encode(self) -> String {
        format!(
            "{}:{}",
            self.key.key(),
            if self.asc { "asc" } else { "desc" }
        )
    }

    /// Back from [`encode`](Self::encode); anything malformed is the default.
    pub fn decode(s: Option<&str>) -> SortState {
        s.and_then(|s| {
            let (k, dir) = s.split_once(':')?;
            let asc = match dir {
                "asc" => true,
                "desc" => false,
                _ => return None,
            };
            Some(SortState {
                key: SortKey::from_key(k)?,
                asc,
            })
        })
        .unwrap_or_default()
    }

    /// The header arrow for `key` (empty when it is not the sort column).
    pub fn arrow(self, key: SortKey) -> &'static str {
        match (self.key == key, self.asc) {
            (false, _) => "",
            (true, true) => " ▲",
            (true, false) => " ▼",
        }
    }
}

fn cmp_by(
    key: SortKey,
    a: &Download,
    b: &Download,
    name: &dyn Fn(&Download) -> String,
) -> Ordering {
    match key {
        SortKey::Name => name(a).to_lowercase().cmp(&name(b).to_lowercase()),
        SortKey::Size => a.total_bytes.cmp(&b.total_bytes),
        SortKey::Progress => a.percent.total_cmp(&b.percent),
        SortKey::Down => a
            .down_speed_bps
            .unwrap_or(0)
            .cmp(&b.down_speed_bps.unwrap_or(0)),
        SortKey::Up => a
            .up_speed_bps
            .unwrap_or(0)
            .cmp(&b.up_speed_bps.unwrap_or(0)),
        SortKey::Peers => a.peers.unwrap_or(0).cmp(&b.peers.unwrap_or(0)),
        // No ETA = never: after every known one.
        SortKey::Eta => a
            .eta_seconds
            .unwrap_or(i64::MAX)
            .cmp(&b.eta_seconds.unwrap_or(i64::MAX)),
        SortKey::Ratio => a.ratio.unwrap_or(0.0).total_cmp(&b.ratio.unwrap_or(0.0)),
        // Fixed-width UTC strings sort in time order; a row without one is oldest.
        SortKey::Added => a
            .created_at
            .as_deref()
            .unwrap_or("")
            .cmp(b.created_at.as_deref().unwrap_or("")),
    }
}

/// Sort in place. Ties fall back to the row `id` (always ascending), so rows
/// with equal values keep one order across polls whatever order the API sends.
pub fn sort_rows(rows: &mut [Download], sort: SortState, name: &dyn Fn(&Download) -> String) {
    rows.sort_by(|a, b| {
        let primary = cmp_by(sort.key, a, b, name);
        let primary = if sort.asc { primary } else { primary.reverse() };
        primary.then_with(|| a.id.cmp(&b.id))
    });
}

/// What the list shows for one filter: the active table and the Seeding list,
/// each filtered and sorted with its own sort state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Visible {
    pub active: Vec<Download>,
    pub seeding: Vec<Download>,
}

/// Split by status (`seeding` goes to the Seeding list, the rest to the active
/// table), keep the rows the filter matches, and sort each part.
pub fn visible(
    rows: &[Download],
    filter: StateFilter,
    active_sort: SortState,
    seeding_sort: SortState,
    name: &dyn Fn(&Download) -> String,
) -> Visible {
    let (mut seeding, mut active): (Vec<Download>, Vec<Download>) = rows
        .iter()
        .filter(|d| filter.matches(d))
        .cloned()
        .partition(|d| d.status == "seeding");
    sort_rows(&mut active, active_sort, name);
    sort_rows(&mut seeding, seeding_sort, name);
    Visible { active, seeding }
}

// ---- Multi-select and bulk actions (SKADI-T-0688) ----
//
// The selection is a set of `Download.id`s held in a signal of its own, apart
// from the polled rows, so a poll refresh keeps it. Only the active table has
// per-row actions (the Seeding list has none), so only its rows can be
// selected, and the bulk actions are the per-row actions: Pause / Resume where
// a row offers it, Remove, Remove with files.

/// The ids of the selected rows.
pub type Selection = HashSet<String>;

/// Keep only the ids that are still selectable: the row is still in the list
/// and still in the active table (a row that went to Seeding or left the
/// client drops out). Called on each poll.
pub fn prune_selection(sel: &Selection, rows: &[Download]) -> Selection {
    rows.iter()
        .filter(|d| d.status != "seeding" && sel.contains(&d.id))
        .map(|d| d.id.clone())
        .collect()
}

/// Select `id`, or unselect it when it is selected.
pub fn toggle_selected(sel: &mut Selection, id: &str) {
    if !sel.remove(id) {
        sel.insert(id.to_string());
    }
}

/// The state of the select-all box over the rows on show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectAll {
    None,
    Some,
    All,
}

/// How many of the `shown` rows are selected, as the select-all box shows it.
/// No rows on show is `None`.
pub fn select_all_state(sel: &Selection, shown: &[Download]) -> SelectAll {
    let n = shown.iter().filter(|d| sel.contains(&d.id)).count();
    match n {
        0 => SelectAll::None,
        n if n == shown.len() => SelectAll::All,
        _ => SelectAll::Some,
    }
}

/// The select-all box was clicked. When every row on show is selected, they
/// are all unselected; else every row on show is selected. Rows the filter
/// hides are not touched: select-all is scoped to the current filter.
pub fn toggle_all(sel: &mut Selection, shown: &[Download]) {
    if select_all_state(sel, shown) == SelectAll::All {
        for d in shown {
            sel.remove(&d.id);
        }
    } else {
        sel.extend(shown.iter().map(|d| d.id.clone()));
    }
}

/// The selected rows among those on show, in on-screen order. A selected row
/// that the filter hides now is left out: a bulk action works only on what the
/// operator can see.
pub fn selected_rows<'a>(sel: &Selection, shown: &'a [Download]) -> Vec<&'a Download> {
    shown.iter().filter(|d| sel.contains(&d.id)).collect()
}

/// An action of the bulk bar. Each one is a per-row action, fanned out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    Pause,
    Resume,
    /// Remove from the client, keep the files.
    Remove,
    /// Remove and delete the downloaded files.
    RemoveWithFiles,
}

/// The bar's order.
pub const BULK_ACTIONS: [BulkAction; 4] = [
    BulkAction::Pause,
    BulkAction::Resume,
    BulkAction::Remove,
    BulkAction::RemoveWithFiles,
];

impl BulkAction {
    pub fn label(self) -> &'static str {
        match self {
            BulkAction::Pause => "Pause",
            BulkAction::Resume => "Resume",
            BulkAction::Remove => "Remove",
            BulkAction::RemoveWithFiles => "Remove with files",
        }
    }

    /// Whether `d` offers this action as a row action. A failed row (status
    /// `error`) has nothing to pause or resume; Pause is offered on a row that
    /// is not paused, Resume on a paused one; every row can be removed.
    pub fn applies_to(self, d: &Download) -> bool {
        match self {
            BulkAction::Pause => d.status != "error" && !is_resumable(&d.status),
            BulkAction::Resume => is_resumable(&d.status),
            BulkAction::Remove | BulkAction::RemoveWithFiles => true,
        }
    }

    /// Both removes ask before they run, as the row buttons do.
    pub fn is_destructive(self) -> bool {
        matches!(self, BulkAction::Remove | BulkAction::RemoveWithFiles)
    }
}

/// The ids `action` runs on: the selected rows on show that offer it, in
/// on-screen order.
pub fn bulk_targets(action: BulkAction, sel: &Selection, shown: &[Download]) -> Vec<String> {
    selected_rows(sel, shown)
        .into_iter()
        .filter(|d| action.applies_to(d))
        .map(|d| d.id.clone())
        .collect()
}

pub fn transfers(n: usize) -> String {
    if n == 1 {
        "1 transfer".into()
    } else {
        format!("{n} transfers")
    }
}

/// The one question a destructive bulk action asks for the whole selection;
/// it names the count. `None` for an action that does not ask.
pub fn bulk_confirm_message(action: BulkAction, n: usize) -> Option<String> {
    match action {
        BulkAction::Remove => Some(format!(
            "Remove {} from the download client? (keeps any downloaded files)",
            transfers(n)
        )),
        BulkAction::RemoveWithFiles => Some(format!(
            "Remove {} AND delete their downloaded files? This can't be undone.",
            transfers(n)
        )),
        BulkAction::Pause | BulkAction::Resume => None,
    }
}

/// The line the bar shows after a fan-out, from the counts of calls that went
/// through and that failed. `None` when all went through.
pub fn bulk_result_message(action: BulkAction, done: usize, failed: usize) -> Option<String> {
    (failed > 0).then(|| format!("{}: {failed} of {} failed.", action.label(), done + failed))
}

// ---------------------------------------------------------------------------
// Manual import (SKADI-T-0689)
// ---------------------------------------------------------------------------

/// The import a finished row offers: a first one, or another try after the
/// importer refused it. Both show the preview first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportAction {
    Import,
    Retry,
}

impl ImportAction {
    /// The row button.
    pub fn label(self) -> &'static str {
        match self {
            ImportAction::Import => "Import…",
            ImportAction::Retry => "Retry import…",
        }
    }

    /// The button under the preview that runs it.
    pub fn confirm_label(self) -> &'static str {
        match self {
            ImportAction::Import => "Import",
            ImportAction::Retry => "Retry import",
        }
    }
}

/// The import `d` offers to this `role`, if any. Only the admin may import
/// (`POST /downloads/import[/preview]` is admin-only on the API), and only a
/// row whose import failed (`Retry`) or that finished without one (`Import`).
/// A row still in the hunter's hands (`pending`), already imported, or
/// imported from this page in this session (`done_here`) offers none.
pub fn import_action(
    d: &Download,
    role: Option<&str>,
    done_here: &HashSet<String>,
) -> Option<ImportAction> {
    if role != Some("admin") || done_here.contains(&d.id) {
        return None;
    }
    match d.import.as_ref()?.state.as_str() {
        "failed" => Some(ImportAction::Retry),
        "not_imported" => Some(ImportAction::Import),
        _ => None,
    }
}

/// The line under a row whose import failed: the importer's reason.
pub fn import_note(d: &Download) -> Option<String> {
    let facts = d.import.as_ref().filter(|f| f.state == "failed")?;
    let reason = facts
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .unwrap_or("no reason given");
    Some(format!("Import failed: {reason}"))
}

/// What one line of the preview says a file will do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanLineKind {
    Place,
    Replace,
    /// The library copy stays: it is as good as or better (SKADI-T-0805).
    Keep,
    Reject,
}

impl PlanLineKind {
    /// The tag before the line.
    pub fn label(self) -> &'static str {
        match self {
            PlanLineKind::Place => "place",
            PlanLineKind::Replace => "replace",
            PlanLineKind::Keep => "keep",
            PlanLineKind::Reject => "reject",
        }
    }
}

/// One line of the preview: a destination (place/replace, with the item it
/// matched) or a rejected source file (with the reason).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanLine {
    pub kind: PlanLineKind,
    pub path: String,
    /// The matched item (place/replace) or why the file was refused (reject).
    pub detail: String,
}

/// The preview as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    pub lines: Vec<PlanLine>,
    /// Something would be imported, so the confirm button is live.
    pub can_import: bool,
    /// Every file matched the item the transfer was grabbed for: the match is
    /// unchanged. `false` for a pack, whose files match the items inside it.
    pub same_target: bool,
    pub summary: String,
}

fn files(n: usize) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// The page's reading of a preview, for the grab target `target`.
pub fn plan_view(plan: &ImportPlan, target: &str) -> PlanView {
    let mut lines: Vec<PlanLine> = plan
        .would_import
        .iter()
        .map(|(aref, dest, action)| PlanLine {
            kind: if action == "replace" {
                PlanLineKind::Replace
            } else {
                PlanLineKind::Place
            },
            path: dest.clone(),
            detail: aref.clone(),
        })
        .collect();
    lines.extend(plan.would_keep.iter().map(|(path, reason)| PlanLine {
        kind: PlanLineKind::Keep,
        path: path.clone(),
        detail: reason.clone(),
    }));
    lines.extend(plan.would_reject.iter().map(|(path, reason)| PlanLine {
        kind: PlanLineKind::Reject,
        path: path.clone(),
        detail: reason.clone(),
    }));
    let replace = lines
        .iter()
        .filter(|l| l.kind == PlanLineKind::Replace)
        .count();
    let place = plan.would_import.len() - replace;
    let reject = plan.would_reject.len();
    let keep = plan.would_keep.len();
    let can_import = !plan.would_import.is_empty();
    let summary = if can_import {
        let mut parts = Vec::new();
        if place > 0 {
            parts.push(format!("{} to place", files(place)));
        }
        if replace > 0 {
            parts.push(format!("{} to replace", files(replace)));
        }
        if keep > 0 {
            parts.push(format!("{keep} kept"));
        }
        if reject > 0 {
            parts.push(format!("{reject} rejected"));
        }
        parts.join(", ")
    } else if keep > 0 {
        format!(
            "Nothing to import: the library already has {} at the same or a better quality.",
            files(keep)
        )
    } else if reject > 0 {
        format!("Nothing to import: {} rejected.", files(reject))
    } else {
        "Nothing to import.".into()
    };
    PlanView {
        same_target: can_import && plan.would_import.iter().all(|(a, _, _)| a == target),
        lines,
        can_import,
        summary,
    }
}

/// The extra question before an import that would replace library files;
/// `None` when it places only new ones.
pub fn import_confirm_message(plan: &ImportPlan) -> Option<String> {
    let n = plan
        .would_import
        .iter()
        .filter(|(_, _, a)| a == "replace")
        .count();
    (n > 0).then(|| {
        format!(
            "This import replaces {} already in the library. Continue?",
            files(n)
        )
    })
}

/// What the import did, as one line: `(true, …)` when it placed or replaced
/// something or found it already in place, `(false, …)` when it did none.
pub fn import_result(outcome: &ImportOutcome) -> (bool, String) {
    let done = outcome.imported.len();
    let replaced = outcome.replaced.len();
    let refused: Vec<&(String, String)> = outcome
        .rejected
        .iter()
        .chain(outcome.failed.iter())
        .collect();
    let present = outcome.already_present.len();
    let kept = outcome.kept.len();
    let first_reason = refused.first().map(|(_, r)| r.as_str());
    if done == 0 && replaced == 0 && present == 0 && kept == 0 {
        return (
            false,
            match first_reason {
                Some(r) => format!("Nothing imported: {r}"),
                None => "Nothing imported.".into(),
            },
        );
    }
    let mut text = if done == 0 && replaced == 0 && present > 0 {
        // Recorded on the item, nothing placed (SKADI-T-0782).
        let mut t = format!("Already in the library: {}", files(present));
        if kept > 0 {
            t.push_str(&format!(", {kept} kept"));
        }
        t
    } else if done == 0 && replaced == 0 {
        // The library copies are as good or better (SKADI-T-0805).
        format!(
            "Kept the library copies: {} at the same or a better quality",
            files(kept)
        )
    } else {
        let mut t = format!("Imported {}", files(done));
        if replaced > 0 {
            t.push_str(&format!(", replaced {replaced}"));
        }
        if present > 0 {
            t.push_str(&format!(", {present} already in place"));
        }
        if kept > 0 {
            t.push_str(&format!(", {kept} kept"));
        }
        t
    };
    if let Some(r) = first_reason {
        text.push_str(&format!("; {} not imported ({r})", refused.len()));
    }
    text.push('.');
    (true, text)
}

/// The "Added" cell: a compact age (`5m`, `3h`, `2d`) from the seconds since
/// the job was enqueued. Unknown (no `created_at`, unparsable) is `—`; a clock
/// a little ahead of the daemon's is `now`.
pub fn age_label(secs: Option<f64>) -> String {
    let Some(secs) = secs.filter(|s| s.is_finite()) else {
        return "—".into();
    };
    let secs = secs.max(0.0) as u64;
    match secs {
        0..=59 => "now".into(),
        60..=3_599 => format!("{}m", secs / 60),
        3_600..=86_399 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// A move of a queued row within the claim order (SKADI-T-0692), what
/// `POST /downloads/{id}/priority` takes as `move`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueMove {
    Top,
    Up,
    Down,
}

/// The queue controls, in the order the row shows them.
pub const QUEUE_MOVES: [QueueMove; 3] = [QueueMove::Top, QueueMove::Up, QueueMove::Down];

impl QueueMove {
    /// The `move` value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            QueueMove::Top => "top",
            QueueMove::Up => "up",
            QueueMove::Down => "down",
        }
    }

    /// The button glyph.
    pub fn glyph(self) -> &'static str {
        match self {
            QueueMove::Top => "⤒",
            QueueMove::Up => "↑",
            QueueMove::Down => "↓",
        }
    }

    /// The button tooltip / accessible name.
    pub fn title(self) -> &'static str {
        match self {
            QueueMove::Top => "Move to the top of the queue (claimed next)",
            QueueMove::Up => "Move up the queue",
            QueueMove::Down => "Move down the queue",
        }
    }
}

/// The queue controls `d` offers to this `role` (SKADI-T-0692), each with
/// whether it is enabled. Only the admin (the priority route is admin-only),
/// and only on a `queued` row with a known place: the other rows are not
/// waiting for a claim. The first row cannot go up or to the top, the last
/// (`queue_len`) cannot go down.
pub fn queue_moves(d: &Download, role: Option<&str>, queue_len: usize) -> Vec<(QueueMove, bool)> {
    if role != Some("admin") || d.status != "queued" {
        return Vec::new();
    }
    let Some(pos) = d.queue_position else {
        return Vec::new();
    };
    QUEUE_MOVES
        .into_iter()
        .map(|m| {
            let enabled = match m {
                QueueMove::Top | QueueMove::Up => pos > 1,
                QueueMove::Down => pos < queue_len,
            };
            (m, enabled)
        })
        .collect()
}

/// How many rows are waiting in the media queue `queue`: the highest
/// `queue_position` among its rows (SKADI-T-0791).
pub fn queue_len(rows: &[Download], queue: &str) -> usize {
    rows.iter()
        .filter(|d| d.queue == queue)
        .filter_map(|d| d.queue_position)
        .max()
        .unwrap_or(0)
}

/// The place label on a queued row, in its media queue (`#1 TV` is the next
/// TV download claimed; SKADI-T-0692, SKADI-T-0791).
pub fn queue_label(d: &Download) -> Option<String> {
    (d.status == "queued")
        .then_some(d.queue_position)
        .flatten()
        .map(|p| match queue_name(&d.queue) {
            "" => format!("#{p}"),
            name => format!("#{p} {name}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_age_label_is_compact_and_unknown_is_a_dash() {
        assert_eq!(age_label(None), "—");
        assert_eq!(age_label(Some(f64::NAN)), "—");
        assert_eq!(age_label(Some(-5.0)), "now");
        assert_eq!(age_label(Some(59.0)), "now");
        assert_eq!(age_label(Some(60.0)), "1m");
        assert_eq!(age_label(Some(3_599.0)), "59m");
        assert_eq!(age_label(Some(3_600.0)), "1h");
        assert_eq!(age_label(Some(86_400.0 * 3.5)), "3d");
    }

    fn row(id: &str, status: &str) -> Download {
        Download {
            id: id.into(),
            acquirable_ref: format!("ref-{id}"),
            status: status.into(),
            ..Default::default()
        }
    }

    fn finished(id: &str, state: &str, error: Option<&str>) -> Download {
        Download {
            import: Some(crate::api::DownloadImport {
                kind: "movie".into(),
                acquirable_ref: "ed-1".into(),
                path: "/dl/complete/Movie.mkv".into(),
                state: state.into(),
                error: error.map(str::to_owned),
            }),
            ..row(id, "seeding")
        }
    }

    #[test]
    fn only_the_admin_is_offered_an_import_and_only_where_it_is_due() {
        let none = HashSet::new();
        let failed = finished("f", "failed", Some("no match"));
        let missed = finished("m", "not_imported", None);
        let admin = Some("admin");
        assert_eq!(
            import_action(&failed, admin, &none),
            Some(ImportAction::Retry)
        );
        assert_eq!(
            import_action(&missed, admin, &none),
            Some(ImportAction::Import)
        );
        // Not the importer's to retry yet, done, or no facts at all.
        assert_eq!(
            import_action(&finished("p", "pending", None), admin, &none),
            None
        );
        assert_eq!(
            import_action(&finished("i", "imported", None), admin, &none),
            None
        );
        assert_eq!(import_action(&row("x", "seeding"), admin, &none), None);
        // The API refuses the import routes to every other role, and an
        // unresolved role is not a known admin.
        for role in [Some("member"), Some("kid"), Some("contributor"), None] {
            assert_eq!(import_action(&failed, role, &none), None, "{role:?}");
        }
        // Imported from the page this session: no second offer.
        let done: HashSet<String> = ["f".to_string()].into();
        assert_eq!(import_action(&failed, admin, &done), None);
    }

    #[test]
    fn a_failed_import_shows_its_reason() {
        assert_eq!(
            import_note(&finished("f", "failed", Some("no match"))).as_deref(),
            Some("Import failed: no match")
        );
        assert_eq!(
            import_note(&finished("f", "failed", Some("  "))).as_deref(),
            Some("Import failed: no reason given")
        );
        assert_eq!(import_note(&finished("m", "not_imported", None)), None);
    }

    fn plan(import: &[(&str, &str, &str)], reject: &[(&str, &str)]) -> ImportPlan {
        ImportPlan {
            would_import: import
                .iter()
                .map(|(a, d, x)| ((*a).into(), (*d).into(), (*x).into()))
                .collect(),
            would_reject: reject
                .iter()
                .map(|(p, r)| ((*p).into(), (*r).into()))
                .collect(),
            would_replace: Vec::new(),
            would_keep: Vec::new(),
        }
    }

    #[test]
    fn the_preview_says_what_goes_where_and_whether_the_match_is_unchanged() {
        let p = plan(
            &[
                ("ed-1", "/lib/Movie (2020)/Movie.mkv", "place"),
                ("ed-1", "/lib/Movie (2020)/Movie.en.srt", "replace"),
            ],
            &[("/dl/complete/sample.mkv", "sample")],
        );
        let v = plan_view(&p, "ed-1");
        assert!(v.can_import);
        assert!(v.same_target);
        assert_eq!(v.summary, "1 file to place, 1 file to replace, 1 rejected");
        assert_eq!(v.lines.len(), 3);
        assert_eq!(v.lines[1].kind, PlanLineKind::Replace);
        assert_eq!(v.lines[2].kind, PlanLineKind::Reject);
        assert_eq!(v.lines[2].detail, "sample");
        // Matched another item than the grab.
        assert!(!plan_view(&p, "ed-2").same_target);
        // Nothing to import: the confirm button is off.
        let none = plan_view(&plan(&[], &[("/dl/a.exe", "not media")]), "ed-1");
        assert!(!none.can_import);
        assert!(!none.same_target);
        assert_eq!(none.summary, "Nothing to import: 1 file rejected.");
        assert_eq!(
            plan_view(&plan(&[], &[]), "ed-1").summary,
            "Nothing to import."
        );
    }

    #[test]
    fn replacing_library_files_asks_first() {
        assert_eq!(
            import_confirm_message(&plan(&[("ed-1", "/lib/a.mkv", "place")], &[])),
            None
        );
        assert_eq!(
            import_confirm_message(&plan(&[("ed-1", "/lib/a.mkv", "replace")], &[])).as_deref(),
            Some("This import replaces 1 file already in the library. Continue?")
        );
    }

    #[test]
    fn the_import_result_line_counts_what_landed_and_names_a_refusal() {
        let ok = ImportOutcome {
            imported: vec!["/lib/a.mkv".into(), "/lib/b.mkv".into()],
            replaced: vec!["/lib/old.mkv".into()],
            rejected: vec![("/dl/s.mkv".into(), "sample".into())],
            failed: vec![],
            already_present: vec![],
            kept: vec![],
        };
        assert_eq!(
            import_result(&ok),
            (
                true,
                "Imported 2 files, replaced 1; 1 not imported (sample).".into()
            )
        );
        let nothing = ImportOutcome {
            failed: vec![("/dl/a.mkv".into(), "disk full".into())],
            ..Default::default()
        };
        assert_eq!(
            import_result(&nothing),
            (false, "Nothing imported: disk full".into())
        );
        assert_eq!(
            import_result(&ImportOutcome::default()),
            (false, "Nothing imported.".into())
        );
        // A file already in place is recorded on the item (SKADI-T-0782).
        let present = ImportOutcome {
            already_present: vec!["/lib/a.mkv".into()],
            ..Default::default()
        };
        assert_eq!(
            import_result(&present),
            (true, "Already in the library: 1 file.".into())
        );
        let mixed = ImportOutcome {
            imported: vec!["/lib/b.mkv".into()],
            already_present: vec!["/lib/a.mkv".into()],
            ..Default::default()
        };
        assert_eq!(
            import_result(&mixed),
            (true, "Imported 1 file, 1 already in place.".into())
        );
        // SKADI-T-0805: a kept file is a success, and the line says so.
        let kept = ImportOutcome {
            kept: vec![("/dl/a.mkv".into(), "kept S01E01".into())],
            ..Default::default()
        };
        assert_eq!(
            import_result(&kept),
            (
                true,
                "Kept the library copies: 1 file at the same or a better quality.".into()
            )
        );
        let pack = ImportOutcome {
            imported: vec!["/lib/a.mkv".into(), "/lib/c.mkv".into()],
            replaced: vec!["/lib/c-old.mkv".into()],
            kept: vec![("/dl/b.mkv".into(), "kept S01E02".into())],
            ..Default::default()
        };
        assert_eq!(
            import_result(&pack),
            (true, "Imported 2 files, replaced 1, 1 kept.".into())
        );
    }

    /// SKADI-T-0805: the preview lists a kept file with its reason.
    #[test]
    fn the_preview_lists_kept_files_with_their_reason() {
        let mut p = plan(&[("ep-1", "/lib/S01E01.mkv", "place")], &[]);
        p.would_keep = vec![("/dl/S01E02.mkv".into(), "kept S01E02: …".into())];
        let v = plan_view(&p, "season");
        assert_eq!(v.summary, "1 file to place, 1 kept");
        assert_eq!(v.lines[1].kind, PlanLineKind::Keep);
        assert_eq!(v.lines[1].detail, "kept S01E02: …");
        p.would_import.clear();
        let v = plan_view(&p, "season");
        assert!(!v.can_import);
        assert_eq!(
            v.summary,
            "Nothing to import: the library already has 1 file at the same or a better quality."
        );
    }

    fn sel(ids: &[&str]) -> Selection {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pausing_ten_selected_transfers_targets_exactly_those_ten() {
        let rows: Vec<Download> = (0..12)
            .map(|i| row(&format!("r{i}"), "downloading"))
            .collect();
        let chosen: Vec<String> = (0..10).map(|i| format!("r{i}")).collect();
        let s: Selection = chosen.iter().cloned().collect();
        assert_eq!(bulk_targets(BulkAction::Pause, &s, &rows), chosen);
    }

    /// SKADI-T-0784: a job held as too big for the buffer shows its reason, is
    /// counted as errored, and offers Resume (its retry), not Pause.
    #[test]
    fn a_job_too_big_for_the_buffer_shows_its_reason_and_offers_resume() {
        let mut held = row("big", BUFFER_TOO_SMALL);
        held.error = Some("150 GB; the buffer cap is 100 GB".into());
        assert_eq!(row_state(&held), RowState::Errored);
        assert_eq!(
            error_message(&held).as_deref(),
            Some("150 GB; the buffer cap is 100 GB")
        );
        let badge = row_badge(&held).unwrap();
        assert_eq!(badge.label, "Too big for buffer");
        assert_eq!(badge.title, "150 GB; the buffer cap is 100 GB");
        assert!(BulkAction::Resume.applies_to(&held));
        assert!(!BulkAction::Pause.applies_to(&held));
        // Even with no reason, the row says what holds it.
        let bare = row("bare", BUFFER_TOO_SMALL);
        assert_eq!(row_state(&bare), RowState::Errored);
        assert!(error_message(&bare).unwrap().contains("buffer"));
    }

    #[test]
    fn pause_skips_failed_and_paused_rows_and_resume_takes_only_paused() {
        let rows = vec![
            row("a", "downloading"),
            row("b", "error"),
            row("c", "paused"),
            row("d", "stalled"),
            row("e", "queued"),
        ];
        let s = sel(&["a", "b", "c", "d", "e"]);
        assert_eq!(bulk_targets(BulkAction::Pause, &s, &rows), ["a", "d", "e"]);
        assert_eq!(bulk_targets(BulkAction::Resume, &s, &rows), ["c"]);
        assert_eq!(
            bulk_targets(BulkAction::RemoveWithFiles, &s, &rows),
            ["a", "b", "c", "d", "e"]
        );
    }

    #[test]
    fn select_all_is_scoped_to_the_rows_on_show() {
        let shown = vec![row("a", "paused"), row("b", "paused")];
        // "z" is selected but the filter hides it.
        let mut s = sel(&["z"]);
        assert_eq!(select_all_state(&s, &shown), SelectAll::None);
        toggle_all(&mut s, &shown);
        assert_eq!(s, sel(&["a", "b", "z"]));
        assert_eq!(select_all_state(&s, &shown), SelectAll::All);
        // A bulk action does not reach the hidden row.
        assert_eq!(bulk_targets(BulkAction::Remove, &s, &shown), ["a", "b"]);
        toggle_all(&mut s, &shown);
        assert_eq!(s, sel(&["z"]));
        toggle_selected(&mut s, "a");
        assert_eq!(select_all_state(&s, &shown), SelectAll::Some);
        toggle_selected(&mut s, "a");
        assert_eq!(select_all_state(&s, &shown), SelectAll::None);
        assert_eq!(select_all_state(&s, &[]), SelectAll::None);
    }

    #[test]
    fn the_selection_survives_a_poll_but_drops_gone_and_seeding_rows() {
        let s = sel(&["a", "b", "c"]);
        let polled = vec![
            row("a", "downloading"),
            row("b", "seeding"),
            row("d", "queued"),
        ];
        assert_eq!(prune_selection(&s, &polled), sel(&["a"]));
    }

    #[test]
    fn the_destructive_actions_ask_once_and_name_the_count() {
        assert_eq!(
            bulk_confirm_message(BulkAction::RemoveWithFiles, 7).as_deref(),
            Some("Remove 7 transfers AND delete their downloaded files? This can't be undone.")
        );
        assert!(
            bulk_confirm_message(BulkAction::Remove, 1)
                .unwrap()
                .contains("Remove 1 transfer from")
        );
        assert_eq!(bulk_confirm_message(BulkAction::Pause, 3), None);
        assert_eq!(bulk_confirm_message(BulkAction::Resume, 3), None);
        assert!(
            BULK_ACTIONS
                .iter()
                .all(|a| a.is_destructive() == bulk_confirm_message(*a, 2).is_some())
        );
    }

    #[test]
    fn a_partial_fan_out_failure_is_reported() {
        assert_eq!(bulk_result_message(BulkAction::Pause, 10, 0), None);
        assert_eq!(
            bulk_result_message(BulkAction::Pause, 8, 2).as_deref(),
            Some("Pause: 2 of 10 failed.")
        );
    }

    /// SKADI-T-0708: the Stalled tooltip says for how long when the row's
    /// stalled time is known.
    #[test]
    fn the_stalled_tooltip_says_for_how_long() {
        assert_eq!(duration_label(45.0), "45s");
        assert_eq!(duration_label(12.0 * 60.0), "12m");
        assert_eq!(duration_label(2.0 * 3600.0 + 10.0 * 60.0), "2h 10m");
        assert_eq!(duration_label(3.0 * 86400.0 + 4.0 * 3600.0), "3d 4h");
        assert_eq!(
            stalled_title(Some(7800.0)),
            format!("Stalled for 2h 10m — {STALLED_TITLE}")
        );
        assert_eq!(stalled_title(None), STALLED_TITLE);
        assert_eq!(stalled_title(Some(f64::NAN)), STALLED_TITLE);

        let stalled = row("s", "stalled");
        let badge = row_badge_at(&stalled, Some(7800.0)).expect("badge");
        assert!(
            badge.title.starts_with("Stalled for 2h 10m"),
            "{}",
            badge.title
        );
        assert_eq!(row_badge(&stalled).unwrap().title, STALLED_TITLE);
        assert_eq!(
            row_badge_at(&row("e", "error"), Some(5.0)).unwrap().label,
            "Error"
        );
    }

    #[test]
    fn stalled_and_errored_rows_get_a_badge_that_matches_their_chip() {
        let stalled = row("s", "stalled");
        let badge = row_badge(&stalled).expect("a stalled row has a badge");
        assert_eq!((badge.label, badge.level), ("Stalled", "warn"));
        assert_eq!(badge.title, STALLED_TITLE);
        assert!(StateFilter::Only(RowState::Stalled).matches(&stalled));

        let failed = Download {
            error: Some(" tracker said no ".into()),
            ..row("e", "error")
        };
        let badge = row_badge(&failed).expect("an errored row has a badge");
        assert_eq!((badge.label, badge.level), ("Error", "bad"));
        assert_eq!(badge.title, "tracker said no");
        assert_eq!(error_message(&failed).as_deref(), Some("tracker said no"));
        assert!(StateFilter::Only(RowState::Errored).matches(&failed));

        // An error on a stalled or seeding row wins: one badge, the Error one.
        let both = Download {
            error: Some("disk full".into()),
            ..row("b", "stalled")
        };
        assert_eq!(row_badge(&both).unwrap().label, "Error");

        // Status `error` without a message still says why it is red.
        let bare = row("x", "error");
        assert_eq!(row_badge(&bare).unwrap().label, "Error");
        assert!(!error_message(&bare).unwrap().is_empty());

        for quiet in ["downloading", "queued", "seeding", "paused"] {
            assert_eq!(row_badge(&row("q", quiet)), None, "{quiet}");
            assert_eq!(error_message(&row("q", quiet)), None, "{quiet}");
        }
    }

    #[test]
    fn each_state_has_a_status_level() {
        assert_eq!(RowState::Seeding.level(), "ok");
        assert_eq!(RowState::Stalled.level(), "warn");
        assert_eq!(RowState::Errored.level(), "bad");
        assert_eq!(RowState::Paused.level(), "muted");
        assert_eq!(RowState::Downloading.level(), "pending");
    }

    fn ref_name(d: &Download) -> String {
        d.acquirable_ref.clone()
    }

    fn ids(rows: &[Download]) -> Vec<&str> {
        rows.iter().map(|d| d.id.as_str()).collect()
    }

    #[test]
    fn each_row_has_one_state_and_an_error_wins() {
        assert_eq!(row_state(&row("a", "downloading")), RowState::Downloading);
        assert_eq!(row_state(&row("a", "queued")), RowState::Downloading);
        assert_eq!(row_state(&row("a", "seeding")), RowState::Seeding);
        assert_eq!(row_state(&row("a", "paused")), RowState::Paused);
        assert_eq!(row_state(&row("a", "stalled")), RowState::Stalled);
        assert_eq!(row_state(&row("a", "error")), RowState::Errored);
        let mut failed = row("a", "stalled");
        failed.error = Some("stats: gone".into());
        assert_eq!(row_state(&failed), RowState::Errored);
        failed.error = Some("  ".into());
        assert_eq!(row_state(&failed), RowState::Stalled);
    }

    #[test]
    fn chip_counts_match_the_rows_each_chip_shows_and_add_up_to_all() {
        let mut rows = vec![
            row("1", "downloading"),
            row("2", "queued"),
            row("3", "seeding"),
            row("4", "paused"),
            row("5", "stalled"),
            row("6", "seeding"),
        ];
        rows[5].error = Some("boom".into());
        let counts = state_counts(&rows);
        let n = |f| counts.iter().find(|(g, _)| *g == f).unwrap().1;
        assert_eq!(n(StateFilter::All), 6);
        assert_eq!(n(StateFilter::Only(RowState::Downloading)), 2);
        assert_eq!(n(StateFilter::Only(RowState::Seeding)), 1);
        assert_eq!(n(StateFilter::Only(RowState::Paused)), 1);
        assert_eq!(n(StateFilter::Only(RowState::Stalled)), 1);
        assert_eq!(n(StateFilter::Only(RowState::Errored)), 1);
        let per_state: usize = counts.iter().skip(1).map(|(_, c)| c).sum();
        assert_eq!(per_state, 6);
        for (f, c) in counts {
            let v = visible(
                &rows,
                f,
                SortState::default(),
                SortState::default(),
                &ref_name,
            );
            assert_eq!(v.active.len() + v.seeding.len(), c, "{f:?}");
            assert!(v.active.iter().chain(&v.seeding).all(|d| f.matches(d)));
        }
    }

    #[test]
    fn the_seeding_chip_leaves_the_active_table_empty() {
        let rows = vec![row("1", "downloading"), row("2", "seeding")];
        let v = visible(
            &rows,
            StateFilter::Only(RowState::Seeding),
            SortState::default(),
            SortState::default(),
            &ref_name,
        );
        assert!(v.active.is_empty());
        assert_eq!(ids(&v.seeding), ["2"]);
    }

    #[test]
    fn the_filter_key_round_trips_and_junk_is_all() {
        for f in FILTERS {
            assert_eq!(StateFilter::from_key(Some(f.key())), f);
        }
        assert_eq!(StateFilter::from_key(Some("nope")), StateFilter::All);
        assert_eq!(StateFilter::from_key(None), StateFilter::All);
    }

    #[test]
    fn the_sort_state_round_trips_and_junk_is_newest_first() {
        for key in SORT_KEYS {
            for asc in [true, false] {
                let s = SortState { key, asc };
                assert_eq!(SortState::decode(Some(&s.encode())), s);
            }
        }
        assert_eq!(
            SortState::decode(Some("added:sideways")),
            SortState::default()
        );
        assert_eq!(SortState::decode(Some("colour:asc")), SortState::default());
        assert_eq!(SortState::decode(None), SortState::default());
        assert_eq!(SortState::default().encode(), "added:desc");
    }

    #[test]
    fn a_header_click_flips_the_same_column_and_starts_a_new_one_ascending() {
        let s = SortState::default();
        assert_eq!(
            s.clicked(SortKey::Added),
            SortState {
                key: SortKey::Added,
                asc: true
            }
        );
        assert_eq!(
            s.clicked(SortKey::Size),
            SortState {
                key: SortKey::Size,
                asc: true
            }
        );
        assert_eq!(s.arrow(SortKey::Added), " ▼");
        assert_eq!(s.arrow(SortKey::Size), "");
    }

    #[test]
    fn added_sorts_by_created_at_and_a_missing_one_is_oldest() {
        let mut a = row("a", "downloading");
        a.created_at = Some("2026-10-07T09:00:00.000Z".into());
        let mut b = row("b", "downloading");
        b.created_at = Some("2026-10-06T23:59:59.999Z".into());
        let c = row("c", "downloading");
        let mut rows = vec![b.clone(), c.clone(), a.clone()];
        sort_rows(&mut rows, SortState::default(), &ref_name);
        assert_eq!(ids(&rows), ["a", "b", "c"]);
        sort_rows(
            &mut rows,
            SortState {
                key: SortKey::Added,
                asc: true,
            },
            &ref_name,
        );
        assert_eq!(ids(&rows), ["c", "b", "a"]);
    }

    #[test]
    fn ties_keep_the_id_order_in_either_direction_whatever_order_arrives() {
        let rows = vec![
            row("b", "downloading"),
            row("c", "paused"),
            row("a", "queued"),
        ];
        for asc in [true, false] {
            let sort = SortState {
                key: SortKey::Size,
                asc,
            };
            let mut one = rows.clone();
            let mut two: Vec<_> = rows.iter().rev().cloned().collect();
            sort_rows(&mut one, sort, &ref_name);
            sort_rows(&mut two, sort, &ref_name);
            assert_eq!(ids(&one), ["a", "b", "c"]);
            assert_eq!(one, two);
        }
    }

    #[test]
    fn a_poll_with_new_live_values_keeps_the_rows_still_under_the_default_sort() {
        let mut a = row("a", "downloading");
        a.created_at = Some("2026-10-07T08:00:00.000Z".into());
        a.percent = 10.0;
        let mut b = row("b", "downloading");
        b.created_at = Some("2026-10-07T07:00:00.000Z".into());
        b.percent = 90.0;
        let name = &ref_name;
        let before = visible(
            &[b.clone(), a.clone()],
            StateFilter::All,
            SortState::default(),
            SortState::default(),
            name,
        );
        a.percent = 95.0;
        a.down_speed_bps = Some(1_000_000);
        let after = visible(
            &[a, b],
            StateFilter::All,
            SortState::default(),
            SortState::default(),
            name,
        );
        assert_eq!(ids(&before.active), ids(&after.active));
    }

    #[test]
    fn the_seeding_list_sorts_by_its_own_columns() {
        let mut x = row("x", "seeding");
        x.ratio = Some(0.4);
        let mut y = row("y", "seeding");
        y.ratio = Some(2.0);
        let z = row("z", "seeding");
        let v = visible(
            &[x, y, z],
            StateFilter::All,
            SortState::default(),
            SortState {
                key: SortKey::Ratio,
                asc: false,
            },
            &ref_name,
        );
        assert_eq!(ids(&v.seeding), ["y", "x", "z"]);
        assert!(SEEDING_COLUMNS.iter().any(|(k, _)| *k == SortKey::Ratio));
    }

    #[test]
    fn name_sort_uses_the_resolved_title_case_blind() {
        let rows = vec![row("1", "downloading"), row("2", "downloading")];
        let title = |d: &Download| {
            if d.id == "1" {
                "zulu".to_string()
            } else {
                "Alpha".to_string()
            }
        };
        let mut sorted = rows.clone();
        sort_rows(
            &mut sorted,
            SortState {
                key: SortKey::Name,
                asc: true,
            },
            &title,
        );
        assert_eq!(ids(&sorted), ["2", "1"]);
    }

    fn queued(id: &str, pos: usize) -> Download {
        Download {
            queue_position: Some(pos),
            ..row(id, "queued")
        }
    }

    #[test]
    fn queue_moves_are_for_the_admin_on_queued_rows_only() {
        let q = queued("a", 2);
        assert!(queue_moves(&q, None, 3).is_empty());
        assert!(queue_moves(&q, Some("member"), 3).is_empty());
        assert!(queue_moves(&q, Some("contributor"), 3).is_empty());
        assert_eq!(
            queue_moves(&q, Some("admin"), 3),
            [
                (QueueMove::Top, true),
                (QueueMove::Up, true),
                (QueueMove::Down, true)
            ]
        );
        for status in ["downloading", "paused", "stalled", "error", "seeding"] {
            let d = Download {
                queue_position: Some(1),
                ..row("x", status)
            };
            assert!(queue_moves(&d, Some("admin"), 3).is_empty(), "{status}");
        }
        // A queued row from an older daemon (no place) offers nothing.
        assert!(queue_moves(&row("old", "queued"), Some("admin"), 3).is_empty());
    }

    #[test]
    fn the_ends_of_the_queue_disable_the_moves_past_them() {
        let first = queue_moves(&queued("a", 1), Some("admin"), 3);
        assert_eq!(
            first,
            [
                (QueueMove::Top, false),
                (QueueMove::Up, false),
                (QueueMove::Down, true)
            ]
        );
        let last = queue_moves(&queued("c", 3), Some("admin"), 3);
        assert_eq!(last[2], (QueueMove::Down, false));
        let only = queue_moves(&queued("o", 1), Some("admin"), 1);
        assert!(only.iter().all(|(_, on)| !on));
    }

    #[test]
    fn the_queue_label_and_length_come_from_the_positions() {
        let rows = [queued("a", 1), queued("b", 2), row("c", "downloading")];
        assert_eq!(queue_len(&rows, ""), 2);
        assert_eq!(queue_len(&[], "tv"), 0);
        assert_eq!(queue_label(&rows[1]).as_deref(), Some("#2"));
        assert_eq!(queue_label(&rows[2]), None);
        assert_eq!(QueueMove::Top.as_str(), "top");
        assert_eq!(QueueMove::Up.as_str(), "up");
        assert_eq!(QueueMove::Down.as_str(), "down");
    }

    fn in_queue(id: &str, queue: &str, pos: usize) -> Download {
        Download {
            queue: queue.into(),
            ..queued(id, pos)
        }
    }

    /// SKADI-T-0791: a row's place is in its own type's queue, and the last
    /// place of one type does not depend on another type's length.
    #[test]
    fn each_row_shows_its_place_in_its_type_queue() {
        let rows = [
            in_queue("f1", "movie", 1),
            in_queue("t1", "tv", 1),
            in_queue("t2", "tv", 2),
            in_queue("t3", "tv", 3),
            in_queue("b1", "audiobook", 1),
        ];
        assert_eq!(queue_label(&rows[0]).as_deref(), Some("#1 film"));
        assert_eq!(queue_label(&rows[2]).as_deref(), Some("#2 TV"));
        assert_eq!(queue_label(&rows[4]).as_deref(), Some("#1 audiobook"));
        assert_eq!(queue_len(&rows, "movie"), 1);
        assert_eq!(queue_len(&rows, "tv"), 3);
        // The only film cannot move down, though TV has three rows.
        let film = queue_moves(&rows[0], Some("admin"), queue_len(&rows, "movie"));
        assert!(film.iter().all(|(_, on)| !on));
    }

    fn set_aside(count: i32, error: Option<&str>) -> Download {
        Download {
            set_aside_count: count,
            error: error.map(str::to_owned),
            retry_after: Some("2026-11-30T12:00:00.000Z".into()),
            ..row("s", SET_ASIDE)
        }
    }

    /// SKADI-T-0791: a set-aside row is held (not an error), shows its reason,
    /// its count and when it comes back, and offers Resume to bring it back now.
    #[test]
    fn a_set_aside_row_shows_why_how_often_and_when_it_comes_back() {
        let d = set_aside(
            2,
            Some("No metadata or no peers for 30 minutes since the claim."),
        );
        assert_eq!(row_state(&d), RowState::Paused);
        assert_eq!(error_message(&d), None, "the reason is not an error");
        assert!(is_resumable(&d.status));
        assert!(BulkAction::Resume.applies_to(&d));
        let line = set_aside_line(&d, Some(4_000.0)).unwrap();
        assert_eq!(
            line,
            "Set aside 2 times in a row: No metadata or no peers for 30 minutes since the claim. \
             Back in the queue in 1h 6m."
        );
        assert!(
            set_aside_line(&set_aside(1, None), Some(-5.0))
                .unwrap()
                .starts_with("Set aside 1 time in a row: No progress.")
        );
        let badge = row_badge(&d).unwrap();
        assert_eq!(badge.label, "Set aside");
        assert!(badge.title.contains("2 times"), "{}", badge.title);
        assert_eq!(set_aside_line(&row("q", "queued"), Some(1.0)), None);
    }

    #[test]
    fn the_buffer_shares_say_where_they_are_set() {
        let mut m = std::collections::BTreeMap::new();
        m.insert("tv".to_string(), "env".to_string());
        m.insert("movie".to_string(), "runtime".to_string());
        assert!(share_set_in_hint("tv", &m).contains("SKADI_WORKER_BUFFER_SHARE_TV_GB"));
        assert!(share_set_in_hint("movie", &m).starts_with("set here"));
        assert!(share_set_in_hint("audiobook", &m).starts_with("default"));
        assert_eq!(parse_share(" 12.5 ", 30.0), 12.5);
        assert_eq!(parse_share("", 30.0), 30.0);
        assert_eq!(parse_share("-1", 30.0), 30.0);
    }

    /// SKADI-T-0791: a download stopped after its last set-aside shows why.
    #[test]
    fn a_download_stopped_after_its_tries_says_why() {
        let d = Download {
            set_aside_count: 5,
            error: Some("Stopped after 5 tries with no progress. Last try: No peers.".into()),
            ..row("x", "error")
        };
        assert_eq!(row_state(&d), RowState::Errored);
        let badge = row_badge(&d).unwrap();
        assert_eq!(badge.label, "Gave up");
        assert!(
            error_message(&d)
                .unwrap()
                .starts_with("Stopped after 5 tries")
        );
        assert!(!is_resumable(&d.status));
    }
}
