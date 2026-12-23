//! Small adapters from Skadi's data to Aurora's components (SKADI-T-0719).
//!
//! Skadi names a state with a level class (`ok`, `warn`, `bad`, `pending`,
//! `muted`); [`tone`] turns it into the Aurora token, so a dot or a pill gets
//! its colour from the theme. [`LevelDot`] is Aurora's `Dot` in a span that
//! keeps the class hooks (`health-dot ok`) the tests and the layout read.
//! [`mirror`] binds an Aurora field, which takes an `RwSignal<String>`, to a
//! value that lives in a larger form state.

use aurora_leptos::components::Dot;
use aurora_leptos::tokens::token;
use leptos::prelude::*;

/// The Aurora token for a Skadi level class. Unknown levels are muted.
#[must_use]
pub fn tone(level: &str) -> &'static str {
    match level {
        "ok" | "owned" => token::OK,
        "warn" | "wanted" | "gold" => token::GOLD,
        "bad" | "fail" | "error" => token::BAD,
        "pending" | "dl" | "ice" => token::ICE,
        "teal" => token::TEAL,
        "violet" | "upgrade" => token::VIOLET,
        _ => token::MUTED,
    }
}

/// Aurora's `Dot` in the colour of `level`. The span around it carries
/// `class` plus the level (`health-dot ok`), and `title` when given.
#[component]
pub fn LevelDot(
    /// The level class: `ok`, `warn`, `bad`, `pending` or `muted`.
    #[prop(into)]
    level: String,
    /// The hook class of the span (`health-dot`, `status-dot`).
    #[prop(default = "health-dot".to_string(), into)]
    class: String,
    /// The dot's diameter in px.
    #[prop(default = 9)]
    size: i32,
    /// A hover text (the raw status).
    #[prop(optional, into)]
    title: String,
) -> impl IntoView {
    let color = tone(&level);
    let hidden = title.is_empty().then_some("true");
    let title = (!title.is_empty()).then_some(title);
    view! {
        <span class=format!("{class} {level}") title=title aria-hidden=hidden>
            <Dot color=color size=size/>
        </span>
    }
}

/// A filter toggle in Aurora's chip markup (`cl-chip`), with the
/// `filter-chip` hook. Aurora's `Chip` takes its count once, when it is
/// built; a wall's counts change with each poll, so the count here is
/// reactive (AURORA-T-0013).
#[component]
pub fn FilterChip(
    #[prop(into)] label: String,
    /// The count after the label; none when it is not given.
    #[prop(optional, into)]
    count: MaybeProp<String>,
    #[prop(into)] active: Signal<bool>,
    on_click: Callback<()>,
) -> impl IntoView {
    view! {
        <button
            type="button"
            class="cl-chip filter-chip"
            class:cl-chip--active=move || active.get()
            class:active=move || active.get()
            aria-pressed=move || if active.get() { "true" } else { "false" }
            on:click=move |_| on_click.run(())
        >
            {label}
            {move || count.get().map(|n| view! { <span class="cl-chip__count">{n}</span> })}
        </button>
    }
}

/// An `RwSignal` for an Aurora field that shows `get()` and follows it when
/// the source changes (a form reset, a new item). Write the field's input
/// back to the source with the field's `on_input`.
pub fn mirror(get: impl Fn() -> String + Send + Sync + 'static) -> RwSignal<String> {
    let value = RwSignal::new(untrack(&get));
    Effect::new(move |_| {
        let v = get();
        if value.get_untracked() != v {
            value.set(v);
        }
    });
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_level_has_its_token() {
        assert_eq!(tone("ok"), token::OK);
        assert_eq!(tone("warn"), token::GOLD);
        assert_eq!(tone("bad"), token::BAD);
        assert_eq!(tone("pending"), token::ICE);
        assert_eq!(tone("muted"), token::MUTED);
        assert_eq!(tone("something else"), token::MUTED);
    }
}

/// A library tile's poster (SKADI-T-0809). Loads `src` (the poster Skadi
/// serves) lazily; if it fails, loads `fallback` (the provider's URL); if
/// that fails too, shows the title placeholder instead of a broken image.
/// With no `src`, starts from `fallback`.
#[component]
pub fn PosterImg(
    src: Option<String>,
    fallback: Option<String>,
    #[prop(into)] alt: String,
) -> impl IntoView {
    let (first, rest) = match (src, fallback) {
        (Some(s), f) => (Some(s), f),
        (None, f) => (f, None),
    };
    let current = RwSignal::new(first);
    let rest = StoredValue::new(rest);
    let on_error = move |_| {
        let next = rest.get_value();
        rest.set_value(None);
        current.set(next);
    };
    let placeholder = alt.clone();
    move || match current.get() {
        Some(url) => view! {
            <img src=url alt=alt.clone() loading="lazy" decoding="async" on:error=on_error/>
        }
        .into_any(),
        None => view! { <div class="poster-ph">{placeholder.clone()}</div> }.into_any(),
    }
}

/// The poster URLs of a library tile (SKADI-T-0809): Skadi's `poster_src`
/// (with the token) first, the provider's URL as the fallback.
#[must_use]
pub fn poster_sources(
    poster_src: Option<&str>,
    provider_url: Option<String>,
) -> (Option<String>, Option<String>) {
    let src = poster_src
        .filter(|s| !s.is_empty())
        .map(crate::api::poster_img_url);
    let fallback = provider_url.filter(|u| !u.is_empty());
    (src, fallback)
}

/// The name of the page at `path`, for the document title (SKADI-T-0818).
/// A detail page starts with the name of its library and takes the name of
/// its item when the item loads ([`set_page_title`]). `None`: a path with no
/// page.
#[must_use]
pub fn route_title(path: &str) -> Option<&'static str> {
    let path = path
        .strip_suffix('/')
        .filter(|p| !p.is_empty())
        .unwrap_or(path);
    let under = |root: &str| {
        path == root
            || path
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    Some(match path {
        "/" => "Home",
        "/overview" => "Overview",
        "/new" => "New",
        "/activity" => "Activity",
        "/wanted" => "Wanted",
        "/upload" => "Upload",
        "/add" => "Add media",
        "/setup" => "Setup",
        "/players" => "Players",
        "/listen" => "On this device",
        "/indexers" => "Indexers",
        "/downloaders" => "Downloads",
        "/config" => "Library settings",
        "/household" => "Household",
        "/naming" => "Naming",
        "/importlists" => "Import lists",
        "/system" => "System",
        "/library-details" => "Library details",
        "/preferences" => "Preferences",
        "/movies/import" => "Library import",
        "/movies/config" => "Movies settings",
        "/tv/import" => "TV import",
        "/audiobooks/import" => "Audiobook import",
        "/audiobooks/config" => "Audiobooks settings",
        "/audiobooks/discover" => "Discover",
        _ if under("/movies") => "Movies",
        _ if under("/tv") => "TV",
        _ if under("/audiobooks") => "Audiobooks",
        _ if under("/listen") => "Listen",
        _ if under("/watch") => "Watch",
        _ => return None,
    })
}

/// The document title for a page called `name`: "Movies – Skadi". An empty
/// name gives "Skadi".
#[must_use]
pub fn document_title(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        "Skadi".to_string()
    } else {
        format!("{name} \u{2013} Skadi")
    }
}

/// Set the document title to the page called `name` (SKADI-T-0818), so the
/// browser's tabs and history tell the pages apart.
pub fn set_page_title(name: &str) {
    document().set_title(&document_title(name));
}
