//! Activity + History view (SKADI-T-0082): live in-flight acquire runs (polled
//! from `/activity`, which names each item and carries its transfer progress,
//! SKADI-T-0690) over the hunter trace stream, whose rows are labelled with
//! titles cross-referenced from the library.

use std::collections::HashMap;

use aurora_leptos::components::{Button, Empty, Panel, Pill};
use aurora_leptos::tokens::token;
use aurora_leptos::widgets::Meter;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::confirm::{ConfirmSpec, confirm};
use crate::loading::{ListLoad, SkeletonKind};
use crate::ui::FilterChip;

/// Longest inline detail before we truncate and tuck the full text behind a
/// disclosure. Keeps the history table to one readable line per row.
const MAX_INLINE: usize = 80;

/// Trace-log color class for a trace `event` word (SKADI-T-0323): imported→ok,
/// decision/snatched→ice, no_release→violet, *_failed→bad, else (candidates_found
/// …)→muted.
fn trace_color(event: &str) -> &'static str {
    match event {
        "imported" => "ev-ok",
        "decision" | "snatched" => "ev-ice",
        "no_release" => "ev-violet",
        "download_failed" | "import_failed" => "ev-bad",
        _ => "ev-muted",
    }
}

/// Trim an RFC-3339 timestamp to `YYYY-MM-DD HH:MM` for compact display.
fn short_time(rfc3339: &str) -> String {
    let date = rfc3339.get(0..10).unwrap_or("");
    let time = rfc3339.get(11..16).unwrap_or("");
    format!("{date} {time}")
}

/// Strip the surrounding quotes (and unescape) from a Rust `Debug` string, so
/// `"magnet:?xt=…"` becomes `magnet:?xt=…`. Non-quoted input passes through.
fn unquote_debug(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        s.to_string()
    }
}

/// Map a `FailureReason` variant name to a human-readable label. Unknown inputs
/// (e.g. a quality name like `Bluray-1080p`) pass through unchanged.
fn humanize_variant(variant: &str) -> String {
    match variant {
        "DownloadFailed" => "Download failed".into(),
        "ImportFailed" => "Import failed".into(),
        "NoSuitableRelease" => "No suitable release".into(),
        "Other" => "Error".into(),
        other => other.to_string(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

/// Title-relevance coverage below which a chosen release is flagged as a weak
/// match. Mirrors `WEAK_MATCH` in `skadi-hunter`'s worker — kept in sync by the
/// shared trace payload, not by import (the crates don't depend on each other).
const WEAK_MATCH: f32 = 0.8;

/// One line of a hunter trace's structured `detail` payload (SKADI-T-0380),
/// ready to render: a label and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailFact {
    pub label: String,
    pub value: String,
    /// Render with warning emphasis — currently only a weak title match, the
    /// signature of a wrong-title grab.
    pub warn: bool,
}

/// Parse a hunter trace `detail` into displayable facts (SKADI-T-0380).
///
/// `search_detail` / `tally_detail` write JSON; older events (and history
/// failures) carry a Rust-`Debug` payload that [`detail_summary`] handles. Only
/// a leading `{` is treated as structured, so the two never collide and old rows
/// keep rendering as they did.
///
/// Returns an empty vec for anything unparseable — a trace panel is a
/// diagnostic, and failing to draw one must never be louder than the thing being
/// diagnosed.
#[must_use]
pub fn detail_facts(detail: &str) -> Vec<DetailFact> {
    let detail = detail.trim();
    if !detail.starts_with('{') {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(detail) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |label: &str, value: String, warn: bool| {
        if !value.is_empty() {
            out.push(DetailFact {
                label: label.to_string(),
                value,
                warn,
            });
        }
    };

    // --- search payload ---
    if let Some(titles) = v.get("searched").and_then(|t| t.as_array()) {
        let joined = titles
            .iter()
            .filter_map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        push("searched", joined, false);
    }
    if let Some(y) = v.get("year").and_then(serde_json::Value::as_u64) {
        push("year", y.to_string(), false);
    }
    if let Some(ids) = v.get("ids").and_then(|i| i.as_object()) {
        let joined = ids
            .iter()
            .filter_map(|(k, val)| val.as_str().map(|s| format!("{k}:{s}")))
            .collect::<Vec<_>>()
            .join(" ");
        push("ids", joined, false);
    }
    if let Some(s) = v.get("season").and_then(serde_json::Value::as_u64) {
        let ep = v.get("episode").and_then(serde_json::Value::as_u64);
        let scope = match ep {
            Some(e) => format!("S{s:02}E{e:02}"),
            None => format!("S{s:02} (season pack)"),
        };
        push("scope", scope, false);
    }

    // Which indexers the search asked and which it left out (SKADI-T-0830).
    if let Some(asked) = v.get("asked").and_then(|a| a.as_array()) {
        let joined = asked
            .iter()
            .filter_map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        push("asked", joined, false);
    }
    if let Some(skipped) = v.get("skipped").and_then(|a| a.as_array()) {
        let joined = skipped
            .iter()
            .filter_map(|s| {
                let name = s.get("indexer")?.as_str()?;
                let reason = s.get("reason")?.as_str()?;
                Some(format!("{name} ({reason})"))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        push("skipped", joined, false);
    }
    // How each challenge-fronted indexer went (SKADI-T-0833); a challenge
    // nothing solved is worth a look.
    if let Some(challenges) = v.get("challenges").and_then(|a| a.as_array()) {
        let mut unsolved = false;
        let joined = challenges
            .iter()
            .filter_map(|c| {
                let name = c.get("indexer")?.as_str()?;
                let outcome = c.get("outcome")?.as_str()?;
                unsolved |= outcome.starts_with("not solved");
                Some(format!("{name}: {outcome}"))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        push("challenges", joined, unsolved);
    }

    // --- decision tally payload ---
    if let Some(n) = v.get("considered").and_then(serde_json::Value::as_u64) {
        push("considered", n.to_string(), false);
    }
    if let Some(rej) = v.get("rejected").and_then(|r| r.as_object())
        && !rej.is_empty()
    {
        // Busiest gate first — that is the one worth acting on.
        let mut pairs: Vec<(&String, u64)> = rej
            .iter()
            .filter_map(|(k, val)| val.as_u64().map(|n| (k, n)))
            .collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let total: u64 = pairs.iter().map(|(_, n)| n).sum();
        let joined = pairs
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect::<Vec<_>>()
            .join(", ");
        push("rejected", format!("{total} — {joined}"), false);
    }
    if let Some(r) = v
        .get("chosen_relevance")
        .and_then(serde_json::Value::as_f64)
    {
        let weak = (r as f32) < WEAK_MATCH;
        let note = if weak { " — weak match" } else { "" };
        push("title match", format!("{r:.2}{note}"), weak);
    }
    out
}

/// What an operator can do about a stall dominated by one rejection gate
/// (SKADI-T-0381).
///
/// Keyed by the gate labels `skadi-hunter`'s `RejectReason::label()` writes into
/// the trace payload. The copy lives here rather than in the hunter because it
/// is UI guidance, not pipeline logic — the hunter should not own sentences
/// about which knob to turn. An unrecognised label yields `None`, so a future
/// gate degrades to "no suggestion" instead of wrong advice.
#[must_use]
pub fn remedy_for(gate: &str) -> Option<&'static str> {
    Some(match gate {
        "quality" => {
            "Candidates were found but none is allowed by the profile. Widen the \
             allowed qualities or lower the cutoff."
        }
        "relevance" => {
            "Results share some words with the title but aren't this item. The \
             search terms may be too generic — try a manual search."
        }
        "identity" => {
            "Titles matched loosely but the author/title gate rejected them. Try \
             a manual search to confirm the right edition exists."
        }
        "language" => {
            "Results were dubs or machine readings in another language. An English \
             release may not exist yet — try a manual search."
        }
        "seeders" => {
            "Candidates exist but are under-seeded. Lower the minimum-seeders \
             setting or wait for a healthier release."
        }
        "blocklisted" => {
            "Every candidate has already failed and been blocklisted. Clear the \
             blocklist for this item to retry them."
        }
        "size" => {
            "Candidates are far off the expected size for this media kind — \
             usually a mis-tagged or fake release."
        }
        "category" => {
            "Indexers are returning wrong-media results — check the indexer's \
             category mapping."
        }
        "episode" => {
            "Results are for this show but not this episode (or aren't episodes \
             at all). The episode may not be released yet — wait, or try a \
             manual search for a season pack."
        }
        "year" => {
            "Results share the title but name a different year — a remake, \
             sequel, or original. Check the item's year, or try a manual search."
        }
        _ => return None,
    })
}

/// A per-item acquisition diagnosis built from that item's trace rows
/// (SKADI-T-0381) — the "why isn't this grabbed?" answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Diagnosis {
    /// When the most recent search ran (RFC-3339, as stored).
    pub last_attempt: Option<String>,
    /// Candidates the most recent decision weighed.
    pub considered: usize,
    /// Per-gate rejection counts from the most recent decision, busiest first.
    pub rejected: Vec<(String, usize)>,
    /// Title of the release chosen on the most recent decision, if any.
    pub chosen: Option<String>,
    /// Relevance of that chosen release.
    pub chosen_relevance: Option<f32>,
    /// How many of the traced attempts ended with nothing grabbed.
    pub failed_attempts: usize,
    /// Guidance for the busiest gate, when there is one.
    pub remedy: Option<&'static str>,
}

impl Diagnosis {
    /// Total rejected on the most recent decision.
    #[must_use]
    pub fn rejected_total(&self) -> usize {
        self.rejected.iter().map(|(_, n)| n).sum()
    }

    /// The busiest gate and its share of rejections (`0.0..=1.0`).
    #[must_use]
    pub fn top_gate(&self) -> Option<(&str, usize, f32)> {
        let total = self.rejected_total();
        self.rejected.first().map(|(k, n)| {
            let share = if total == 0 {
                0.0
            } else {
                *n as f32 / total as f32
            };
            (k.as_str(), *n, share)
        })
    }

    /// True when there is nothing useful to show — the panel stays quiet rather
    /// than rendering an empty shell.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.last_attempt.is_none() && self.rejected.is_empty() && self.chosen.is_none()
    }
}

/// Diagnose one item from its trace rows, **newest first** as the API returns
/// them (SKADI-T-0381).
///
/// Reads the most recent `decision` / `no_release` event for the breakdown, and
/// counts how many of the traced attempts came up empty. Older events are only
/// counted, not merged: mixing tallies from different profile settings would
/// describe a system state that never existed.
#[must_use]
pub fn diagnose(traces: &[api::TraceRow]) -> Diagnosis {
    let mut d = Diagnosis {
        failed_attempts: traces.iter().filter(|t| t.event == "no_release").count(),
        last_attempt: traces
            .iter()
            .find(|t| {
                matches!(
                    t.event.as_str(),
                    "candidates_found" | "decision" | "no_release"
                )
            })
            .map(|t| t.at.clone()),
        ..Default::default()
    };

    let Some(latest) = traces
        .iter()
        .find(|t| matches!(t.event.as_str(), "decision" | "no_release"))
    else {
        return d;
    };
    // The chosen title lives in the message ("chose \"…\" of N candidates");
    // the structured counts live in `detail`.
    if latest.event == "decision" {
        d.chosen = latest
            .message
            .split_once('"')
            .and_then(|(_, rest)| rest.rsplit_once('"').map(|(t, _)| t.to_string()));
    }
    let Some(detail) = latest.detail.as_deref() else {
        return d;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(detail) else {
        return d;
    };
    d.considered = v
        .get("considered")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    d.chosen_relevance = v
        .get("chosen_relevance")
        .and_then(serde_json::Value::as_f64)
        .map(|f| f as f32);
    if let Some(rej) = v.get("rejected").and_then(|r| r.as_object()) {
        let mut pairs: Vec<(String, usize)> = rej
            .iter()
            .filter_map(|(k, val)| val.as_u64().map(|n| (k.clone(), n as usize)))
            .collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        d.rejected = pairs;
    }
    d.remedy = d.top_gate().and_then(|(gate, _, _)| remedy_for(gate));
    d
}

/// Split a raw history `detail` into a short human summary and an optional
/// expandable payload (the long technical bit — a magnet URI, infohash, or
/// error string). `detail` for failures is the `Debug` of `FailureReason`,
/// e.g. `DownloadFailed("magnet:?xt=…")`; for imports it's a quality name.
///
/// Returns `(summary, expandable)` where `expandable` is `Some` only when there
/// is meaningful extra text worth hiding behind a disclosure.
pub fn detail_summary(detail: &str) -> (String, Option<String>) {
    let detail = detail.trim();
    if detail.is_empty() {
        return (String::new(), None);
    }
    let Some(open) = detail.find('(') else {
        // Bare variant (`NoSuitableRelease`) or a plain label (quality name).
        return (humanize_variant(detail), None);
    };
    let variant = detail[..open].trim();
    let inner = unquote_debug(detail[open + 1..].trim_end_matches(')').trim());
    let inner = inner.trim().to_string();
    let non_empty = |s: String| (!s.is_empty()).then_some(s);
    match variant {
        // The inner message is the signal — keep it inline if short, expand if long.
        "Other" if !inner.is_empty() => {
            if inner.chars().count() > MAX_INLINE {
                (truncate(&inner, MAX_INLINE), Some(inner))
            } else {
                (inner, None)
            }
        }
        // Known failure: friendly label + the raw payload tucked away.
        _ => (humanize_variant(variant), non_empty(inner)),
    }
}

/// The live-work stage board (SKADI-T-0321): each backend `current_stage` maps
/// to one operator-facing group, in pipeline order. The hunter advances a run
/// `running → searching → deciding → grabbing → snatching → downloading →
/// importing → notifying`; we fold those into the five things an operator cares
/// about — *what is each item doing right now*.
pub const STAGE_GROUPS: &[(&str, &[&str])] = &[
    ("Searching", &["running", "searching"]),
    ("Deciding", &["deciding"]),
    ("Grabbing", &["grabbing", "snatching"]),
    ("Downloading", &["downloading"]),
    ("Importing", &["importing", "notifying"]),
];

/// Index of the [`STAGE_GROUPS`] group a raw `current_stage` belongs to. Unknown
/// stages fall into the first group (Searching) so a run is never dropped.
pub fn stage_group(stage: &str) -> usize {
    STAGE_GROUPS
        .iter()
        .position(|(_, stages)| stages.contains(&stage))
        .unwrap_or(0)
}

/// Run-length counts over adjacent equal items, in order. `[A, A, B, A]` →
/// `[2, 1, 1]`. Used to collapse consecutive identical history rows into a
/// single grouped row carrying a repeat count.
pub fn run_lengths<T: PartialEq>(items: &[T]) -> Vec<usize> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let mut n = 1;
        while i + n < items.len() && items[i + n] == items[i] {
            n += 1;
        }
        runs.push(n);
        i += n;
    }
    runs
}

/// Human age of an RFC-3339 timestamp relative to `now_ms` (epoch millis).
/// Falls back to the raw date when the timestamp cannot be parsed or is in
/// the future. Pure so the boundaries are testable.
pub fn ago(rfc3339: &str, now_ms: f64) -> String {
    let t = js_sys::Date::parse(rfc3339);
    if t.is_nan() {
        return short_time(rfc3339);
    }
    let secs = ((now_ms - t) / 1000.0).floor();
    if secs < 0.0 {
        return short_time(rfc3339);
    }
    let secs = secs as u64;
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => short_time(rfc3339),
    }
}

/// `"… — found 576 candidates"` → `Some(576)`.
pub fn parse_found(message: &str) -> Option<usize> {
    let rest = message.split("found ").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// One hunter run, folded from its trace rows (SKADI-T-0582).
///
/// The raw stream is two to four rows per run — `candidates_found`, then a
/// `decision` or `no_release`, then maybe `snatched`, `download_failed`,
/// `imported` — each restating the item and the count. One run is one line.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// The run id, or the row id for a stray row without one.
    pub key: String,
    /// Time of the run's latest event.
    pub at: String,
    pub acquirable_ref: String,
    /// Stage and event of the latest row: the outcome so far.
    pub stage: String,
    pub event: String,
    pub message: String,
    /// From the `candidates_found` row, when the run has one.
    pub candidates: Option<usize>,
    /// Structured detail of the outcome row (rejection tally, decision).
    pub detail: Option<String>,
    /// Structured detail of the search row (what was searched for).
    pub search_detail: Option<String>,
}

/// Fold newest-first trace rows into newest-first run summaries.
pub fn fold_runs(traces: &[api::TraceRow]) -> Vec<RunSummary> {
    let mut out: Vec<RunSummary> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for t in traces {
        let key = t.run_id.clone().unwrap_or_else(|| t.id.clone());
        match index.get(&key) {
            // Later in the list = earlier in time: only backfill the search facts.
            Some(&i) => {
                let r = &mut out[i];
                if t.event == "candidates_found" {
                    if r.candidates.is_none() {
                        r.candidates = parse_found(&t.message);
                    }
                    if r.search_detail.is_none() {
                        r.search_detail = t.detail.clone();
                    }
                }
            }
            None => {
                index.insert(key.clone(), out.len());
                let is_search = t.event == "candidates_found";
                out.push(RunSummary {
                    key,
                    at: t.at.clone(),
                    acquirable_ref: t.acquirable_ref.clone(),
                    stage: t.stage.clone(),
                    event: t.event.clone(),
                    message: t.message.clone(),
                    candidates: is_search.then(|| parse_found(&t.message)).flatten(),
                    detail: (!is_search).then(|| t.detail.clone()).flatten(),
                    search_detail: is_search.then(|| t.detail.clone()).flatten(),
                });
            }
        }
    }
    out
}

/// The part of an item label that names the *show*: `"Um, Actually S07E12"`
/// → `"Um, Actually"`, `"Foo Season 3"` → `"Foo"`. Anything else is itself.
pub fn series_key(label: &str) -> (String, Option<String>) {
    if let Some((head, tail)) = label.rsplit_once(' ') {
        let is_ep = tail.len() >= 6
            && tail.starts_with('S')
            && tail[1..].chars().take(2).all(|c| c.is_ascii_digit())
            && tail.contains('E')
            && tail
                .rsplit('E')
                .next()
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if is_ep {
            return (head.to_string(), Some(tail.to_string()));
        }
        if let Some((h2, word)) = head.rsplit_once(' ')
            && word == "Season"
            && tail.chars().all(|c| c.is_ascii_digit())
        {
            return (h2.to_string(), Some(format!("Season {tail}")));
        }
    }
    (label.to_string(), None)
}

/// Consecutive runs for the same show with the same outcome, folded together.
#[derive(Clone, Debug, PartialEq)]
pub struct RunGroup {
    pub head: RunSummary,
    /// Display label of the group: the show, or the item itself.
    pub label: String,
    /// Episode codes (or item labels) in the group, newest first.
    pub items: Vec<String>,
}

/// Collapse `runs` (newest first, already filtered) where adjacent entries
/// name the same show and ended the same way. A sweep walking a season
/// episode by episode with the same "no suitable release" is one fact, not
/// six lines (SKADI-T-0582).
pub fn collapse_runs(runs: Vec<RunSummary>, name: impl Fn(&str) -> String) -> Vec<RunGroup> {
    let mut out: Vec<RunGroup> = Vec::new();
    for r in runs {
        let label = name(&r.acquirable_ref);
        let (show, part) = series_key(&label);
        let item = part.unwrap_or_else(|| label.clone());
        if let Some(last) = out.last_mut()
            && last.label == show
            && last.head.event == r.event
        {
            last.items.push(item);
            continue;
        }
        out.push(RunGroup {
            head: r,
            label: show,
            items: vec![item],
        });
    }
    out
}

/// Whether the log filter keeps an event.
pub fn filter_allows(filter: &str, event: &str) -> bool {
    match filter {
        "decisions" => matches!(event, "decision" | "no_release"),
        "failures" => event.ends_with("_failed"),
        "imports" => matches!(event, "imported" | "snatched"),
        _ => true,
    }
}

/// Operator wording for a trace event.
pub fn event_label(event: &str) -> &str {
    match event {
        "candidates_found" => "searched",
        "decision" => "chose",
        "no_release" => "no release",
        "snatched" => "grabbed",
        "download_failed" => "download failed",
        "import_failed" => "import failed",
        "imported" => "imported",
        other => other,
    }
}

/// `1.2 MB/s` style rate for a downloading row.
fn fmt_rate(bps: i64) -> String {
    let b = bps.max(0) as f64;
    if b >= 1_048_576.0 {
        format!("{:.1} MB/s", b / 1_048_576.0)
    } else if b >= 1024.0 {
        format!("{:.0} KB/s", b / 1024.0)
    } else {
        format!("{b:.0} B/s")
    }
}

/// The progress line of a downloading run (SKADI-T-0690): percent done and
/// `"40% · 1.2 MB/s · 5m"`. From the transfer fields the server merges into
/// the run; `None` when the run has no download row.
#[must_use]
pub fn run_progress(r: &api::ActivityRun) -> Option<(f64, String)> {
    r.download_id.as_ref()?;
    let pct = match (r.size_bytes, r.downloaded_bytes) {
        (Some(size), Some(done)) if size > 0 => (done as f64 / size as f64 * 100.0).round(),
        _ => 0.0,
    }
    .clamp(0.0, 100.0);
    let eta = r
        .eta_seconds
        .filter(|e| *e > 0)
        .map(|e| {
            if e >= 3600 {
                format!(" · {}h {}m", e / 3600, (e % 3600) / 60)
            } else {
                format!(" · {}m", e / 60)
            }
        })
        .unwrap_or_default();
    Some((
        pct,
        format!(
            "{pct:.0}% · {}{eta}",
            fmt_rate(r.down_speed_bps.unwrap_or(0))
        ),
    ))
}

/// What an Activity row can do to its run's transfer (SKADI-T-0691).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// `POST /downloads/{id}/pause`.
    Pause,
    /// `POST /downloads/{id}/resume`.
    Resume,
    /// `DELETE /downloads/{id}?delete_data=true`: the hunter searches again
    /// after the usual backoff, and the release stays grabbable.
    Remove,
    /// Blocklist the run's release (`/decisions` → `POST /blocklist`), then
    /// remove: the next sweep takes a different release.
    RemoveAndBlocklist,
    /// `POST /activity/{ref}/retry`: drop the transfer and search again now.
    Retry,
}

/// The transfer statuses a pause applies to (the store pauses only these).
const PAUSABLE: [&str; 2] = ["queued", "downloading"];

impl RowAction {
    /// The button text.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            RowAction::Pause => "Pause",
            RowAction::Resume => "Resume",
            RowAction::Remove => "Remove",
            RowAction::RemoveAndBlocklist => "Remove + blocklist",
            RowAction::Retry => "Retry",
        }
    }

    /// The button tooltip: what happens next.
    #[must_use]
    pub fn hint(self) -> &'static str {
        match self {
            RowAction::Pause => "Pause the transfer",
            RowAction::Resume => "Resume the transfer",
            RowAction::Remove => {
                "Drop the transfer; the item is searched again after the usual wait"
            }
            RowAction::RemoveAndBlocklist => {
                "Drop the transfer and blocklist this release; the next sweep picks another"
            }
            RowAction::Retry => "Drop the transfer and search for the item again now",
        }
    }

    /// Whether the action throws work away, so it asks first.
    #[must_use]
    pub fn is_destructive(self) -> bool {
        !matches!(self, RowAction::Pause | RowAction::Resume)
    }
}

/// The actions an Activity row offers (SKADI-T-0691): only to the admin (the
/// routes are admin-only), only for a run with a transfer (`download_id`),
/// and none once a retry is under way. Pause for a queued or downloading
/// transfer, Resume for a paused one; a stalled one can be neither.
#[must_use]
pub fn row_actions(run: &api::ActivityRun, role: Option<&str>) -> Vec<RowAction> {
    if role != Some("admin") || run.download_id.is_none() || run.retry_requested {
        return Vec::new();
    }
    let status = run.download_status.as_deref().unwrap_or("");
    let mut out = Vec::new();
    if PAUSABLE.contains(&status) {
        out.push(RowAction::Pause);
    } else if crate::downloads::is_resumable(status) {
        out.push(RowAction::Resume);
    }
    out.extend([
        RowAction::Retry,
        RowAction::Remove,
        RowAction::RemoveAndBlocklist,
    ]);
    out
}

/// The question a destructive action asks first; `None` for Pause / Resume.
#[must_use]
pub fn confirm_message(action: RowAction, name: &str) -> Option<String> {
    match action {
        RowAction::Pause | RowAction::Resume => None,
        RowAction::Remove => Some(format!(
            "Remove the transfer for \"{name}\" and delete what it has downloaded? \
             The item is searched again after the usual wait, and may get the same release."
        )),
        RowAction::RemoveAndBlocklist => Some(format!(
            "Remove the transfer for \"{name}\", delete what it has downloaded, and \
             blocklist the release? The next sweep picks a different one."
        )),
        RowAction::Retry => Some(format!(
            "Drop the transfer for \"{name}\" (deleting what it has downloaded) and \
             search for it again now?"
        )),
    }
}

/// The run's release to blocklist: the newest decision that carries a key,
/// with its title. `None` when no decision recorded one (rows from before
/// SKADI-T-0196), and Remove + blocklist then refuses rather than remove only.
#[must_use]
pub fn release_to_block(decisions: &[api::DecisionRow]) -> Option<(String, String)> {
    decisions.iter().find_map(|d| {
        d.release_key
            .as_ref()
            .filter(|k| !k.is_empty())
            .map(|k| (k.clone(), d.title.clone()))
    })
}

/// The blocklist reason a Remove + blocklist writes.
pub const BLOCK_REASON: &str = "removed from the queue";

/// The line under the row after an action went through.
#[must_use]
pub fn done_message(action: RowAction) -> &'static str {
    match action {
        RowAction::Pause => "Paused.",
        RowAction::Resume => "Resumed.",
        RowAction::Remove => "Removed. The item is searched again after the usual wait.",
        RowAction::RemoveAndBlocklist => {
            "Removed and blocklisted. The next sweep picks another release."
        }
        RowAction::Retry => "Retrying: the next sweep searches for it again.",
    }
}

/// Carry out `action` on `run` against the API (SKADI-T-0691). Remove +
/// blocklist blocks before it removes: the hunter reads the blocklist when it
/// sees the removal, to decide whether the item is due at once.
async fn perform(action: RowAction, run: &api::ActivityRun) -> Result<(), api::ApiError> {
    let id = run.download_id.clone().unwrap_or_default();
    match action {
        RowAction::Pause => api::pause_download(&id).await,
        RowAction::Resume => api::resume_download(&id).await,
        RowAction::Remove => api::remove_download(&id, true).await,
        RowAction::Retry => api::retry_activity_run(&run.acquirable_ref).await,
        RowAction::RemoveAndBlocklist => {
            let decisions = api::decisions_for(&run.acquirable_ref).await?;
            let Some((key, title)) = release_to_block(&decisions) else {
                return Err(api::ApiError(
                    "No release on record for this run to blocklist; nothing was removed.".into(),
                ));
            };
            api::block_release_because(&key, &title, &run.acquirable_ref, BLOCK_REASON).await?;
            api::remove_download(&id, true).await
        }
    }
}

#[component]
pub fn ActivityPage() -> impl IntoView {
    let runs = RwSignal::new(Vec::<api::ActivityRun>::new());
    let traces = RwSignal::new(Vec::<api::TraceRow>::new());
    let log_filter = RwSignal::new("all".to_string());
    let expanded = RwSignal::new(None::<String>);
    // acquirable ref -> item title, for the trace log's rows (live runs carry
    // their own `title` from the server, SKADI-T-0690).
    let titles = RwSignal::new(HashMap::<String, String>::new());
    // First load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    // The trace log loads on its own, so a failed board never blanks it.
    let trace_load = ListLoad::new();
    let alive = RwSignal::new(true);
    // Row actions (SKADI-T-0691): admin only, read from the shell's role so an
    // unresolved role offers nothing. `busy` holds the ref being acted on; the
    // outcome line sits above the board, since a removed run leaves it.
    let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let busy = RwSignal::new(None::<String>);
    let action_msg = RwSignal::new(None::<(bool, String)>);

    // One fetch of the board and the trace log; the poll and Retry share it.
    let fetch = move || async move {
        if let Some(a) = load.settle(api::activity().await) {
            let _ = runs.try_set(a);
        }
        if let Some(t) = trace_load.settle(api::traces(160).await) {
            let _ = traces.try_set(t);
        }
    };
    Effect::new(move |_| {
        // Resolve titles once (the library rarely changes mid-watch). Both domains:
        // a live run is keyed by its acquirable ref — a movie edition id or an
        // audiobook book-file id — so map both to their item title.
        spawn_local(async move {
            let mut map = HashMap::<String, String>::new();
            if let Ok(ms) = api::list_movies().await {
                for m in ms {
                    let title = m.title.clone();
                    for e in m.editions {
                        map.insert(e.id, title.clone());
                    }
                }
            }
            if let Ok(ss) = api::list_series().await {
                for s in ss {
                    for e in &s.episodes {
                        map.insert(
                            e.id.clone(),
                            format!("{} S{:02}E{:02}", s.title, e.season, e.number),
                        );
                    }
                    // Season-pack runs are keyed `season-<series id>-<n>`.
                    for se in &s.seasons {
                        map.insert(
                            format!("season-{}-{}", s.id, se.number),
                            format!("{} Season {}", s.title, se.number),
                        );
                    }
                }
            }
            if let Ok(bs) = api::list_books(None, None).await {
                for b in bs {
                    let title = b.title.clone();
                    for f in b.files {
                        map.insert(f.id, title.clone());
                    }
                }
            }
            titles.set(map);
        });
        // The board by server push while the tab is visible (SKADI-T-0711),
        // with the ~2 s poll of board and log as the fallback (SKADI-T-0693).
        // The trace log is not a stream topic, so it keeps its own poll.
        let alive_now = move || alive.try_get_untracked().unwrap_or(false);
        spawn_local(crate::live_poll::stream_while_visible(
            alive_now,
            "activity",
            move |topic, data| {
                if topic == "activity"
                    && let Some(a) =
                        load.settle(serde_json::from_str::<Vec<api::ActivityRun>>(data))
                {
                    let _ = runs.try_set(a);
                }
            },
            fetch,
        ));
        spawn_local(crate::live_poll::poll_while_visible(
            alive_now,
            move || async move {
                if let Some(t) = trace_load.settle(api::traces(160).await) {
                    let _ = traces.try_set(t);
                }
            },
        ));
    });
    on_cleanup(move || alive.set(false));

    // The live-work board (SKADI-T-0321): runs grouped by what they're *doing*
    // — Searching · Deciding · Grabbing · Downloading · Importing — each group
    // always shown with its count, an idle placeholder when empty, and per-item
    // transparency (candidates weighed, chosen release, profile decision) that
    // the backend already reports but the old flat list discarded.
    // A compact stage bar (Searching 8 · Deciding 0 · …) always shown, so empty
    // lanes collapse to a chip instead of a full-height empty panel and the
    // trace log gets the vertical space (SKADI-T-0348).
    let stage_bar = move || {
        let rs = runs.get();
        STAGE_GROUPS
            .iter()
            .enumerate()
            .map(|(gi, (group_name, _))| {
                let count = rs
                    .iter()
                    .filter(|r| stage_group(&r.current_stage) == gi)
                    .count();
                let color = if count > 0 { token::ICE } else { token::MUTED };
                view! { <Pill color=color>{format!("{group_name} {count}")}</Pill> }
            })
            .collect_view()
    };

    let stage_board = move || {
        let names = titles.get();
        let rs = runs.get();
        STAGE_GROUPS
            .iter()
            .enumerate()
            // Only NON-empty lanes get a detail section now — empties live in the
            // stage bar above.
            .filter_map(|(gi, (group_name, _))| {
                let items: Vec<_> = rs
                    .iter()
                    .filter(|r| stage_group(&r.current_stage) == gi)
                    .cloned()
                    .collect();
                if items.is_empty() {
                    return None;
                }
                let count = items.len();
                let body = {
                    items
                        .into_iter()
                        .map(|r| {
                            // Unresolved acquirable refs are raw UUIDs — show a
                            // human placeholder with the id demoted, not a bare
                            // GUID masquerading as a title (SKADI-T-0348).
                            // The server names the item (SKADI-T-0690); the
                            // library map is only a fallback.
                            let resolved = r
                                .title
                                .clone()
                                .or_else(|| names.get(&r.acquirable_ref).cloned());
                            let has_name = resolved.is_some();
                            // Past `decide` there is a release title; when the
                            // item itself did not resolve, that title is the
                            // best name there is, so it leads (SKADI-T-0580).
                            let chosen_title = (gi >= 2).then(|| r.chosen_title.clone()).flatten();
                            let name = resolved
                                .clone()
                                .or_else(|| chosen_title.clone())
                                .unwrap_or_else(|| r.acquirable_ref.clone());
                            let actions = row_actions(&r, role.and_then(|s| s.get()).as_deref());
                            let actions_view = (!actions.is_empty()).then(|| {
                                let buttons = actions
                                    .into_iter()
                                    .map(|a| {
                                        let run = r.clone();
                                        let name = name.clone();
                                        let aref = r.acquirable_ref.clone();
                                        let on_click = move |()| {
                                            let question = confirm_message(a, &name);
                                            let run = run.clone();
                                            let name = name.clone();
                                            spawn_local(async move {
                                                if let Some(body) = question {
                                                    // Every asked action drops downloaded data.
                                                    let spec = ConfirmSpec::destructive(format!("{}?", a.label()), body)
                                                        .confirm_label(a.label());
                                                    if !confirm(spec).await {
                                                        return;
                                                    }
                                                }
                                                busy.set(Some(run.acquirable_ref.clone()));
                                                let outcome = match perform(a, &run).await {
                                                    Ok(()) => (true, format!("{name}: {}", done_message(a))),
                                                    Err(e) => (false, format!("{name}: {e}")),
                                                };
                                                action_msg.set(Some(outcome));
                                                busy.set(None);
                                                // Show the effect now rather than on the next tick.
                                                if let Ok(fresh) = api::activity().await {
                                                    runs.set(fresh);
                                                }
                                            });
                                        };
                                        view! {
                                            <Button variant="default" size="xs" bad=a.is_destructive()
                                                button_type="button" title=a.hint()
                                                disabled=move || busy.get().as_deref() == Some(aref.as_str())
                                                on_click=Callback::new(on_click)
                                            >
                                                {a.label()}
                                            </Button>
                                        }
                                    })
                                    .collect_view();
                                view! { <span class="run-actions">{buttons}</span> }
                            });
                            let retrying = r.retry_requested.then(|| {
                                view! { <span class="stage-doing muted">"retrying…"</span> }
                            });
                            let label_view = match resolved.or_else(|| chosen_title.clone()) {
                                Some(t) => view! { <strong>{t}</strong> }.into_any(),
                                None => {
                                    let short = r
                                        .acquirable_ref
                                        .get(0..8)
                                        .unwrap_or(&r.acquirable_ref)
                                        .to_string();
                                    view! {
                                        <strong class="muted">
                                            "Unknown item "
                                            <span class="faint mono">{short}</span>
                                        </strong>
                                    }
                                    .into_any()
                                }
                            };
                            let started = r
                                .started_at
                                .as_deref()
                                .map(|t| ago(t, js_sys::Date::now()))
                                .unwrap_or_default();
                            // Downloading: size, progress, rate and time left
                            // as the server merged them from the download row.
                            let progress = (gi == 3).then(|| run_progress(&r)).flatten().map(|(pct, text)| {
                                view! {
                                    <span class="run-progress">
                                        <span class="run-bar"><Meter value=pct color="var(--aurora-2)"/></span>
                                        <span class="mono tnum">{text}</span>
                                    </span>
                                }
                            });
                            // What is this item doing? Deciding shows how many
                            // candidates are being weighed; once a release is
                            // chosen (grab onward) show its title + decision.
                            let candidates = (gi == 1)
                                .then_some(r.candidates_considered)
                                .flatten()
                                .map(|n| {
                                    let plural = if n == 1 { "" } else { "s" };
                                    view! {
                                        <span class="stage-doing muted">
                                            {format!("weighing {n} candidate{plural}")}
                                        </span>
                                    }
                                });
                            let chosen = has_name
                                .then(|| chosen_title.clone())
                                .flatten()
                                .map(|t| view! { <span class="stage-doing mono">{t}</span> });
                            let decision =
                                (gi >= 2).then(|| r.decision.clone()).flatten().map(|d| {
                                    let color = if d.eq_ignore_ascii_case("upgrade") {
                                        token::VIOLET
                                    } else {
                                        token::OK
                                    };
                                    view! { <Pill color=color>{d}</Pill> }
                                });
                            view! {
                                <div class="activity-row">
                                    <span class="spinner"></span>
                                    {label_view}
                                    {candidates}
                                    {chosen}
                                    {decision}
                                    {progress}
                                    {retrying}
                                    <span class="muted stage-when">{started}</span>
                                    {actions_view}
                                </div>
                            }
                        })
                        .collect_view()
                        .into_any()
                };
                Some(view! {
                    <Panel title=*group_name caption=count.to_string() class:stage-group=true>
                        <div class="stage-items">{body}</div>
                    </Panel>
                })
            })
            .collect_view()
            .into_any()
    };

    // The hunter trace stream, one line per RUN (SKADI-T-0582). The raw stream
    // is two to four rows per run that restate the item and the count, newest
    // first — so a decision read above the search it came from. Rows fold into
    // a run; consecutive runs for the same show with the same outcome fold
    // again, because a sweep walking a season is one fact. A filter row keeps
    // the failures findable, and a click opens the full text and facts.
    let trace_lines = move || {
        let names = titles.get();
        let ts = traces.get();
        let filter = log_filter.get();
        let open = expanded.get();
        if !trace_load.is_loaded() {
            return ().into_any();
        }
        if ts.is_empty() {
            return view! {
                <Empty message="No traces yet."
                    hint="They appear as the hunter searches, decides, grabs and imports."/>
            }
            .into_any();
        }
        let now = js_sys::Date::now();
        let runs: Vec<RunSummary> = fold_runs(&ts)
            .into_iter()
            .filter(|r| filter_allows(&filter, &r.event))
            .collect();
        if runs.is_empty() {
            return view! { <Empty message="Nothing matches this filter in the last 160 events."/> }.into_any();
        }
        let groups = collapse_runs(runs, |r| {
            names.get(r).cloned().unwrap_or_else(|| r.to_string())
        });
        let lines = groups
            .into_iter()
            .take(80)
            .map(|g| {
                let color = trace_color(&g.head.event);
                let is_bad = g.head.event.ends_with("_failed");
                let key = g.head.key.clone();
                let is_open = open.as_deref() == Some(key.as_str());
                let n = g.items.len();
                // "Show — 6 episodes (S07E12, S07E08, …) — <outcome>" for a
                // fold; "Show S07E12 — <outcome>" for one run.
                let subject = if n > 1 {
                    let shown: Vec<&str> = g.items.iter().take(5).map(String::as_str).collect();
                    let more = if n > 5 { ", …" } else { "" };
                    format!("{} — {n} runs ({}{more})", g.label, shown.join(", "))
                } else if g.items[0] == g.label {
                    g.label.clone()
                } else {
                    format!("{} {}", g.label, g.items[0])
                };
                let text = format!("{subject} — {}", g.head.message);
                let cands = g.head.candidates.map(|c| format!("{c} candidates"));
                let facts = |d: Option<&str>| {
                    d.map(detail_facts)
                        .unwrap_or_default()
                        .into_iter()
                        // The count already sits at the end of the line.
                        .filter(|f| f.label != "considered")
                        .map(|f| {
                            let cls = if f.warn { "log-fact mono warn" } else { "log-fact mono" };
                            view! {
                                <span class=cls>
                                    <span class="log-fact-label">{f.label}</span>
                                    {f.value}
                                </span>
                            }
                        })
                        .collect_view()
                };
                let outcome_facts = facts(g.head.detail.as_deref());
                let search_facts = is_open.then(|| facts(g.head.search_detail.as_deref()));
                let toggle_key = key.clone();
                let toggle = move || {
                    expanded.update(|e| {
                        *e = if e.as_deref() == Some(toggle_key.as_str()) { None } else { Some(toggle_key.clone()) }
                    });
                };
                let toggle_key_press = toggle.clone();
                view! {
                    <div
                        class="run-row"
                        class:bad=is_bad
                        class:open=is_open
                        role="button"
                        tabindex="0"
                        aria-expanded=crate::a11y::expanded(is_open)
                        on:click=move |_| toggle()
                        on:keydown=move |ev| {
                            if crate::a11y::activates(&ev) {
                                toggle_key_press();
                            }
                        }
                    >
                        <div class="run-line">
                            <span class="run-time mono" title=g.head.at.clone()>{ago(&g.head.at, now)}</span>
                            <span class=format!("run-ev mono {color}")>{event_label(&g.head.event).to_string()}</span>
                            <span class="run-text">{text}</span>
                            {cands.map(|c| view! { <span class="run-cands mono">{c}</span> })}
                        </div>
                        <div class="log-facts">{outcome_facts}{search_facts}</div>
                    </div>
                }
            })
            .collect_view();
        view! { <div class="event-log-lines">{lines}</div> }.into_any()
    };

    let filter_chip = move |key: &'static str, label: &'static str| {
        view! {
            <FilterChip label=label active=Signal::derive(move || log_filter.get() == key)
                on_click=Callback::new(move |()| log_filter.set(key.to_string()))/>
        }
    };

    view! {
        <crate::subnav::SubNav/>
        <div class="page-head">
            <div>
                <h2 class="page-title">"Running"</h2>
                <p class="page-sub mono">
                    {move || format!("{} in flight", runs.get().len())}
                </p>
            </div>
        </div>

        {load.status(SkeletonKind::Rows, Callback::new(move |()| spawn_local(fetch())))}
        {move || action_msg.get().map(|(ok, text)| {
            let cls = if ok { "run-action-msg ok" } else { "run-action-msg bad" };
            view! { <p class=cls role="status">{text}</p> }
        })}
        {move || load.is_loaded().then(|| view! {
            <div class="stage-bar">{stage_bar}</div>
            <div class="stage-board">{stage_board}</div>
        })}

        <div class="event-log">
            <div class="event-log-head">
                <span class="event-log-label u-label">"Trace log · skadi-hunter"</span>
                <div class="filter-chips log-filters">
                    {filter_chip("all", "All")}
                    {filter_chip("decisions", "Decisions")}
                    {filter_chip("failures", "Failures")}
                    {filter_chip("imports", "Grabs & imports")}
                </div>
            </div>
            {trace_load.status_n(SkeletonKind::Rows, Some(4), Callback::new(move |()| spawn_local(fetch())))}
            {trace_lines}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(v: serde_json::Value) -> api::ActivityRun {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn run_progress_formats_the_merged_transfer() {
        let r = run(serde_json::json!({
            "run_id": "r", "acquirable_ref": "x", "current_stage": "downloading",
            "download_id": "d", "size_bytes": 200, "downloaded_bytes": 50,
            "eta_seconds": 7260, "down_speed_bps": 2048
        }));
        assert_eq!(
            run_progress(&r),
            Some((25.0, "25% · 2 KB/s · 2h 1m".into()))
        );
    }

    fn transfer(status: &str) -> api::ActivityRun {
        run(serde_json::json!({
            "run_id": "r", "acquirable_ref": "ed-1", "current_stage": "downloading",
            "download_id": "d1", "download_status": status
        }))
    }

    #[test]
    fn row_actions_are_the_admins_and_need_a_transfer() {
        let full = [
            RowAction::Pause,
            RowAction::Retry,
            RowAction::Remove,
            RowAction::RemoveAndBlocklist,
        ];
        assert_eq!(row_actions(&transfer("downloading"), Some("admin")), full);
        // Admin short-circuits the API gate, so the other roles are the test:
        // none of them, nor an unresolved role, is offered anything.
        for role in [None, Some("member"), Some("kid"), Some("contributor")] {
            assert!(
                row_actions(&transfer("downloading"), role).is_empty(),
                "{role:?}"
            );
        }
        // No transfer yet (searching / deciding): nothing to act on.
        let searching = run(serde_json::json!({
            "run_id": "r", "acquirable_ref": "ed-1", "current_stage": "searching"
        }));
        assert!(row_actions(&searching, Some("admin")).is_empty());
        // A retry under way: the row waits for the hunter.
        let mut retrying = transfer("downloading");
        retrying.retry_requested = true;
        assert!(row_actions(&retrying, Some("admin")).is_empty());
    }

    #[test]
    fn pause_or_resume_follows_the_transfer_status() {
        let first = |s: &str| row_actions(&transfer(s), Some("admin")).first().copied();
        assert_eq!(first("queued"), Some(RowAction::Pause));
        assert_eq!(first("downloading"), Some(RowAction::Pause));
        assert_eq!(first("paused"), Some(RowAction::Resume));
        assert_eq!(first("buffer_too_small"), Some(RowAction::Resume));
        // The store cannot pause a stalled transfer, so neither is offered.
        assert_eq!(first("stalled"), Some(RowAction::Retry));
    }

    #[test]
    fn destructive_actions_ask_first() {
        for a in [RowAction::Pause, RowAction::Resume] {
            assert!(!a.is_destructive());
            assert_eq!(confirm_message(a, "Dune"), None);
        }
        for a in [
            RowAction::Remove,
            RowAction::RemoveAndBlocklist,
            RowAction::Retry,
        ] {
            assert!(a.is_destructive());
            let q = confirm_message(a, "Dune").unwrap();
            assert!(q.contains("\"Dune\""), "{q}");
        }
        assert!(
            confirm_message(RowAction::RemoveAndBlocklist, "Dune")
                .unwrap()
                .contains("blocklist")
        );
    }

    #[test]
    fn the_release_to_block_is_the_newest_decision_with_a_key() {
        let d = |title: &str, key: Option<&str>| api::DecisionRow {
            title: title.into(),
            release_key: key.map(str::to_string),
        };
        assert_eq!(release_to_block(&[]), None);
        assert_eq!(
            release_to_block(&[d("Old", None), d("Blank", Some(""))]),
            None
        );
        assert_eq!(
            release_to_block(&[
                d("Legacy", None),
                d("New.1080p", Some("btih:n")),
                d("Old", Some("btih:o"))
            ]),
            Some(("btih:n".into(), "New.1080p".into()))
        );
    }

    #[test]
    fn run_progress_without_a_size_is_zero_and_without_a_row_is_none() {
        let r = run(serde_json::json!({
            "run_id": "r", "acquirable_ref": "x", "current_stage": "downloading",
            "download_id": "d", "downloaded_bytes": 0, "eta_seconds": 0
        }));
        assert_eq!(run_progress(&r), Some((0.0, "0% · 0 B/s".into())));
        let none = run(serde_json::json!({
            "run_id": "r", "acquirable_ref": "x", "current_stage": "downloading"
        }));
        assert_eq!(run_progress(&none), None);
    }
}
