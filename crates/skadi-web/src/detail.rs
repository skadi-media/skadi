//! The shape the film, series and book pages share (SKADI-T-0821).
//!
//! A detail page is for watching or listening first: the title, one line of
//! facts, and one primary action (Play, Listen, or "Get it" when the title is
//! not on disk). The rest is in tabs: About, Files, History, and Manage for a
//! role that may change the item. Everything that runs the server (monitor,
//! exclude, delete, the release search, a manual grab) is under Manage.
//!
//! The pages rebuild their body when the item changes, so the tab is a
//! signal the page holds outside that body ([`tab_state`]); it is also in the
//! page address (`?tab=manage`), so a link opens the same tab.

use aurora_leptos::components::{TabItem, Tabs};
use leptos::prelude::*;

pub const ABOUT: &str = "about";
pub const FILES: &str = "files";
pub const HISTORY: &str = "history";
pub const MANAGE: &str = "manage";

/// The query parameter that holds the tab.
pub const TAB: &str = "tab";

/// The selected tab, started from the page address and written back to it.
/// Call once at the top of the page component, inside the `<Router>`.
pub fn tab_state() -> RwSignal<String> {
    let from_url = crate::library_url::param(TAB);
    let start = crate::library_url::pick(from_url.as_deref(), [FILES, HISTORY, MANAGE], ABOUT);
    let tab = RwSignal::new(start.to_string());
    crate::library_url::sync(move || {
        let t = tab.get();
        vec![(TAB, if t == ABOUT { String::new() } else { t })]
    });
    tab
}

/// The tabs of a detail page, in order. `files` names the Files tab (`None`
/// for a page with none: a series lists its episodes on About); `history`
/// and `manage` say whether the page has those tabs. Manage is for a role
/// that may change the item.
#[must_use]
pub fn tab_list(files: Option<&str>, history: bool, manage: bool) -> Vec<(&'static str, String)> {
    let mut tabs = vec![(ABOUT, "About".to_string())];
    if let Some(label) = files {
        tabs.push((FILES, label.to_string()));
    }
    if history {
        tabs.push((HISTORY, "History".to_string()));
    }
    if manage {
        tabs.push((MANAGE, "Manage".to_string()));
    }
    tabs
}

/// The tab to show: `wanted` when the page has it, else About. A link to
/// `?tab=manage` opened by a role with no Manage tab lands on About.
#[must_use]
pub fn shown_tab(wanted: &str, tabs: &[(&'static str, String)]) -> &'static str {
    tabs.iter()
        .map(|(key, _)| *key)
        .find(|key| *key == wanted)
        .unwrap_or(ABOUT)
}

/// Put the tab strip back on About when the selected tab is one this role
/// does not have (a link to `?tab=manage` opened by a member). Only once the
/// role is known: until `/me` answers, every role has no Manage tab, and an
/// admin's link must keep its tab. Call from the page body.
pub fn settle_tab(tab: RwSignal<String>, tabs: &[(&'static str, String)], role_known: bool) {
    if role_known && shown_tab(&tab.get_untracked(), tabs) != tab.get_untracked() {
        // After this render: the body is being drawn now.
        request_animation_frame(move || {
            let _ = tab.try_set(ABOUT.to_string());
        });
    }
}

/// The facts under a title, as one line: the parts that are there, joined
/// with a middle dot.
#[must_use]
pub fn meta_line(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts
        .into_iter()
        .flatten()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A running time for the meta line: "1 h 46 min", "52 min", "2 h".
#[must_use]
pub fn runtime_label(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// A position as a clock: "41:10", "1:02:03".
#[must_use]
pub fn clock(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs as u64
    } else {
        0
    };
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The primary button's text for a title on disk: `verb` ("Play", "Listen"),
/// or "Resume at 41:10" when this browser holds a place in it worth going
/// back to.
#[must_use]
pub fn play_label(verb: &str, saved: Option<f64>) -> String {
    match crate::watch::resume_at(saved, 0.0) {
        Some(at) => format!("▶ Resume at {}", clock(at)),
        None => format!("▶ {verb}"),
    }
}

/// The tab strip of a detail page. The panels are [`DetailPanel`]s after it.
#[component]
pub fn DetailTabs(tabs: Vec<(&'static str, String)>, value: RwSignal<String>) -> impl IntoView {
    let items = tabs
        .into_iter()
        .map(|(key, label)| TabItem::new(key, label))
        .collect::<Vec<_>>();
    view! {
        <div class="detail-tabs">
            <Tabs tabs=items value=value label="Sections"/>
        </div>
    }
}

/// One tab's content. It stays in the page while another tab shows, hidden,
/// so an open panel or a release search inside it keeps its state.
#[component]
pub fn DetailPanel(
    /// The tab this is the content of.
    tab: &'static str,
    /// Its name, for a screen reader.
    label: &'static str,
    /// The tab on show ([`shown_tab`]).
    #[prop(into)]
    shown: Signal<&'static str>,
    children: Children,
) -> impl IntoView {
    view! {
        <div
            class="detail-panel"
            role="tabpanel"
            aria-label=label
            data-tab=tab
            hidden=move || shown.get() != tab
        >
            {children()}
        </div>
    }
}

/// The shape of a detail page while its item loads (SKADI-T-0826): a poster
/// and lines where the title, the facts and the text will be. Announced once
/// as "Loading"; the shapes are hidden from assistive tech.
#[component]
pub fn DetailSkeleton() -> impl IntoView {
    view! {
        <div class="detail no-hero skeleton sk-detail" role="status" aria-label="Loading">
            <div class="detail-body" aria-hidden="true">
                <div class="detail-poster sk-block"></div>
                <div class="detail-info">
                    <div class="sk-line sk-title"></div>
                    <div class="sk-line sk-short"></div>
                    <div class="sk-line"></div>
                    <div class="sk-line"></div>
                    <div class="sk-line sk-short"></div>
                </div>
            </div>
        </div>
    }
}
