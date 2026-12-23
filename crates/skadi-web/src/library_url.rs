//! A library wall comes back as you left it (SKADI-T-0819).
//!
//! Three parts:
//! - **The address holds the wall's state.** The status chip, the genre, the
//!   text filter, the sort and the audiobook "Organize by" mode are query
//!   parameters (`/movies?genre=Horror&sort=added:desc`). A wall reads them
//!   when it mounts ([`param`], [`pick`]) and writes them on each change
//!   ([`sync`]). The write replaces the history entry: typing in the filter
//!   adds no entries.
//! - **Back restores the scroll position.** The wall saves where it is
//!   scrolled to under its address ([`track_scroll`]) and goes back there
//!   when the browser's Back or Forward opened it ([`restore_scroll`]). A
//!   plain link to the wall starts at the top.
//! - **"← Library" goes back.** A tile that opens a detail page marks the
//!   visit ([`mark_opened_from_wall`]); the detail page's back link then goes
//!   back in history ([`back_to_wall`]) and does not add an entry.

use std::cell::{Cell, RefCell};

use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// The query parameters of a wall.
pub const STATUS: &str = "status";
pub const GENRE: &str = "genre";
pub const TEXT: &str = "q";
pub const SORT: &str = "sort";
pub const ORGANIZE: &str = "by";

/// The pairs of a query string (`?a=b&c=d`, with or without the `?`),
/// percent-decoded. A pair with no `=` has an empty value.
#[must_use]
pub fn parse_query(search: &str) -> Vec<(String, String)> {
    let decode = |s: &str| {
        js_sys::decode_uri_component(&s.replace('+', " "))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| s.to_string())
    };
    search
        .trim_start_matches('?')
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// The query string for `pairs`, with its `?`. A pair with an empty value is
/// left out, so a wall in its default state has no query: the result is `""`.
#[must_use]
pub fn build_query(pairs: &[(&str, String)]) -> String {
    let encode = |s: &str| String::from(js_sys::encode_uri_component(s));
    let parts: Vec<String> = pairs
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// `value` when it is one of `allowed`, as the `&'static str` the wall's
/// signals hold; `default` for anything else.
#[must_use]
pub fn pick(
    value: Option<&str>,
    allowed: impl IntoIterator<Item = &'static str>,
    default: &'static str,
) -> &'static str {
    let Some(value) = value else { return default };
    allowed.into_iter().find(|a| *a == value).unwrap_or(default)
}

/// The query pairs of a wall, for [`sync`]. A value in its default state
/// ("all", no genre, no text, Title A–Z, not organized) is empty, and so is
/// left out of the address.
#[must_use]
pub fn wall_pairs(
    status: &str,
    genre: Option<String>,
    text: String,
    sort: crate::library_toolbar::SortState,
    organize: &str,
) -> Vec<(&'static str, String)> {
    let unless = |v: &str, default: &str| {
        if v == default {
            String::new()
        } else {
            v.to_string()
        }
    };
    vec![
        (STATUS, unless(status, "all")),
        (GENRE, genre.unwrap_or_default()),
        (TEXT, text.trim().to_string()),
        (
            SORT,
            if sort == crate::library_toolbar::SortState::default() {
                String::new()
            } else {
                sort.encode()
            },
        ),
        (ORGANIZE, unless(organize, "none")),
    ]
}

fn location_parts() -> Option<(String, String)> {
    let loc = web_sys::window()?.location();
    Some((loc.pathname().ok()?, loc.search().ok()?))
}

/// An address in one form, whatever escaped its query: the path, then the
/// pairs with a value, in order of name.
fn address(path: &str, search: &str) -> String {
    let mut pairs: Vec<(String, String)> = parse_query(search)
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .collect();
    pairs.sort();
    let pairs: Vec<(&str, String)> = pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    format!("{path}{}", build_query(&pairs))
}

/// The address in the browser's bar, in the form of [`address`].
fn here() -> String {
    location_parts()
        .map(|(p, s)| address(&p, &s))
        .unwrap_or_default()
}

/// The path and the query of the page that is being drawn, from the router.
///
/// Not from `window.location`: the router draws a page before it writes the
/// page's address to the bar, so a component that reads the bar while it
/// mounts reads the address of the page before (SKADI-T-0821). Call inside
/// the `<Router>`.
fn route() -> (String, String) {
    let loc = leptos_router::hooks::use_location();
    (loc.pathname.get_untracked(), loc.search.get_untracked())
}

/// The value of the query parameter `name` of the page address, if it has one
/// that is not empty. Call inside the `<Router>`, while the page mounts.
#[must_use]
pub fn param(name: &str) -> Option<String> {
    let (_, search) = route();
    parse_query(&search)
        .into_iter()
        .find(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v)
}

/// Keep the page address in step with the page: on each change of what
/// `pairs` reads, replace the query of the current history entry.
///
/// The write goes through the router (`replace`, no scroll). A direct
/// `history.replaceState` leaves the router with the old address, and its
/// next navigation after a Back then changes the page without a new history
/// entry. Call inside the `<Router>`.
pub fn sync(pairs: impl Fn() -> Vec<(&'static str, String)> + 'static) {
    // The page's own path: a late run of the effect, after the page changed,
    // must not write this page's query onto another page.
    let loc = leptos_router::hooks::use_location();
    let home = loc.pathname.get_untracked();
    let navigate = leptos_router::hooks::use_navigate();
    Effect::new(move |_| {
        let query = build_query(&pairs());
        if loc.pathname.get_untracked() != home || same_query(&loc.search.get_untracked(), &query) {
            return;
        }
        navigate(
            &format!("{home}{query}"),
            leptos_router::NavigateOptions {
                resolve: false,
                replace: true,
                scroll: false,
                ..Default::default()
            },
        );
    });
}

/// Whether two query strings hold the same pairs. The browser and
/// [`build_query`] can escape one value in two ways (`:` and `%3A`).
fn same_query(a: &str, b: &str) -> bool {
    let keep = |q: &str| {
        let mut pairs: Vec<_> = parse_query(q)
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .collect();
        pairs.sort();
        pairs
    };
    keep(a) == keep(b)
}

thread_local! {
    /// The address the browser's Back or Forward last went to, until a wall
    /// takes it.
    static POPPED_TO: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The wall address a tile was opened from and the detail path it opened,
    /// while that detail page is the page on screen.
    static OPENED_FROM: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// The detail path the last tile opened: on the way back, that tile's
    /// poster is the one the detail page's poster shrinks into
    /// (SKADI-T-0826).
    static LAST_DETAIL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The class of the one poster that takes part in the page change: its
/// `view-transition-name` is the detail page's poster's.
pub const POSTER_CLASS: &str = "vt-poster";

/// Whether the tile to `detail_path` is the one last opened. Its poster
/// then takes [`POSTER_CLASS`] when the wall is drawn again, so Back shrinks
/// the detail page's poster into it.
#[must_use]
pub fn is_last_opened(detail_path: &str) -> bool {
    LAST_DETAIL.with(|l| l.borrow().as_deref() == Some(detail_path))
}

/// Give [`POSTER_CLASS`] to the poster of the tile that was pressed, and to
/// no other: two elements with one `view-transition-name` stop the
/// transition.
fn mark_poster(ev: &web_sys::MouseEvent, detail_path: &str) {
    LAST_DETAIL.with(|l| *l.borrow_mut() = Some(detail_path.to_string()));
    if let Ok(marked) = document().query_selector_all(&format!(".{POSTER_CLASS}")) {
        for i in 0..marked.length() {
            if let Some(el) = marked
                .item(i)
                .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            {
                let _ = el.class_list().remove_1(POSTER_CLASS);
            }
        }
    }
    if let Some(poster) = ev
        .current_target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|tile| tile.query_selector(".poster-img").ok().flatten())
    {
        let _ = poster.class_list().add_1(POSTER_CLASS);
    }
}

/// Note each Back / Forward. Call once, before the router mounts, so this
/// listener runs before the router draws the page the browser went to.
pub fn install() {
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    let Some(w) = web_sys::window() else { return };
    let on_pop = wasm_bindgen::closure::Closure::<dyn Fn()>::new(|| {
        POPPED_TO.with(|p| *p.borrow_mut() = Some(here()));
    });
    // Capture: at the window, a capture listener runs before the others.
    let _ = w.add_event_listener_with_callback_and_bool(
        "popstate",
        on_pop.as_ref().unchecked_ref(),
        true,
    );
    on_pop.forget();
}

/// Whether Back or Forward opened the page at `at` ([`address`] form). True
/// once for each such visit.
fn arrived_by_history(at: &str) -> bool {
    POPPED_TO.with(|p| {
        let mut p = p.borrow_mut();
        let hit = p.as_deref() == Some(at);
        *p = None;
        hit
    })
}

fn scroll_key(address: &str) -> String {
    format!("skadi.scroll:{address}")
}

fn session() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok()?
}

/// Save how far the wall is scrolled, under its address, while the person
/// scrolls. The listener goes with the component.
pub fn track_scroll() {
    let loc = leptos_router::hooks::use_location();
    let home = loc.pathname.get_untracked();
    let on_scroll = window_event_listener(leptos::ev::scroll, move |_| {
        // The router scrolls a new page to the top before this wall is
        // gone: that is not the wall's position.
        let (Some(path), Some(search)) = (
            loc.pathname.try_get_untracked(),
            loc.search.try_get_untracked(),
        ) else {
            return;
        };
        if path != home {
            return;
        }
        if let (Some(s), Some(y)) = (session(), window().scroll_y().ok()) {
            let _ = s.set_item(&scroll_key(&address(&path, &search)), &format!("{y:.0}"));
        }
    });
    on_cleanup(move || on_scroll.remove());
}

/// Go back to the saved scroll position once `ready` is true (the wall has
/// its tiles), when Back or Forward opened the wall. Any other visit starts
/// at the top and forgets the saved position. Call once per wall, at mount.
pub fn restore_scroll(ready: impl Fn() -> bool + 'static) {
    let (path, search) = route();
    let at = address(&path, &search);
    if !arrived_by_history(&at) {
        if let Some(s) = session() {
            let _ = s.remove_item(&scroll_key(&at));
        }
        return;
    }
    let Some(y) = session()
        .and_then(|s| s.get_item(&scroll_key(&at)).ok().flatten())
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|y| *y > 0.0)
    else {
        return;
    };
    let done = Cell::new(false);
    Effect::new(move |_| {
        if done.get() || !ready() {
            return;
        }
        done.set(true);
        // After the tiles are in the document and laid out. Twice: the first
        // frame can still hold the height of the page before.
        request_animation_frame(move || {
            window().scroll_to_with_x_and_y(0.0, y);
            request_animation_frame(move || window().scroll_to_with_x_and_y(0.0, y));
        });
    });
}

/// A tile's plain click opens its detail page: remember the wall it left.
/// Not for a click that opens a new tab (a modifier key, or not the main
/// button).
pub fn mark_opened_from_wall(ev: &web_sys::MouseEvent, detail_path: &str) {
    if ev.button() != 0 || ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key() {
        return;
    }
    OPENED_FROM.with(|o| *o.borrow_mut() = Some((here(), detail_path.to_string())));
    mark_poster(ev, detail_path);
}

/// The page changed to `path`. A page that is not the detail page a tile
/// opened ends that visit: its "← Library" is a plain link again. The shell
/// calls this on each route change.
pub fn on_route(path: &str) {
    OPENED_FROM.with(|o| {
        let mut o = o.borrow_mut();
        if o.as_ref().is_some_and(|(_, detail)| detail != path) {
            *o = None;
        }
    });
}

/// The detail page's "← Library": when a tile of the wall at `wall_path`
/// opened this page, go back in history, so the wall returns with its filter
/// and its scroll position, and the link adds no entry. Returns whether it
/// went back; if not, the link navigates as usual.
pub fn back_to_wall(ev: &web_sys::MouseEvent, wall_path: &str) -> bool {
    if ev.button() != 0 || ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key() {
        return false;
    }
    let from_wall = OPENED_FROM.with(|o| {
        o.borrow()
            .as_ref()
            .is_some_and(|(wall, _)| wall.split('?').next() == Some(wall_path))
    });
    if !from_wall {
        return false;
    }
    let Some(h) = web_sys::window().and_then(|w| w.history().ok()) else {
        return false;
    };
    ev.prevent_default();
    ev.stop_propagation();
    h.back().is_ok()
}
