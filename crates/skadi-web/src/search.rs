//! One search for the whole library, in the top bar of every page
//! (SKADI-T-0823).
//!
//! Before it, "do we have it?" took three steps: guess the library, open it,
//! type in its filter. The field on Overview that read "Search or add
//! anything…" was a button to the Add page.
//!
//! The field finds films, shows and audiobooks in the lists the app already
//! keeps ([`crate::library_store`]), so a library answer needs no request
//! once the lists are in. Titles on disk come first, then the wanted ones.
//! For a role that may add, the catalog's matches that are not in the library
//! follow, each a link to the Add page with the search already made.
//!
//! Keys: `/` and Ctrl or Cmd K put the focus in the field
//! ([`crate::shortcuts`]); ArrowDown and ArrowUp move through the results;
//! Enter opens the one marked (the first, until an arrow moves it); Esc
//! empties the field.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_navigate;

use crate::api;

/// The `id` of the field: the target of the `/` shortcut.
pub const FIELD_ID: &str = "global-search";
const LIST_ID: &str = "global-search-results";

/// The most library results shown, and the most catalog results per kind.
const LIBRARY_LIMIT: usize = 8;
const CATALOG_LIMIT: usize = 2;
/// The catalog is asked after this pause in typing, for a query this long.
const CATALOG_PAUSE_MS: u32 = 450;
const CATALOG_MIN_CHARS: usize = 3;

/// What a result is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Movie,
    Series,
    Book,
}

impl Kind {
    /// The word on the result's tag.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Kind::Movie => "Movie",
            Kind::Series => "TV",
            Kind::Book => "Book",
        }
    }
    /// The Add page's name for the kind (`?kind=`).
    #[must_use]
    pub fn add_key(self) -> &'static str {
        match self {
            Kind::Movie => "movie",
            Kind::Series => "tv",
            Kind::Book => "audiobook",
        }
    }
}

/// One result: a title of the library, or a catalog title to add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    pub title: String,
    /// The year, or the author of a book.
    pub sub: String,
    /// Where the result goes.
    pub href: String,
    /// `owned`, `wanted` (in the library, not on disk) or `add` (not in the
    /// library).
    pub state: &'static str,
}

/// How well `text` answers `needle` (lower case): 0 it starts with it, 1 a
/// word of it starts with it, 2 it holds it; `None` it does not.
fn match_rank(text: &str, needle: &str) -> Option<u8> {
    let text = text.to_lowercase();
    if text.starts_with(needle) {
        Some(0)
    } else if text
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(needle))
    {
        Some(1)
    } else if text.contains(needle) {
        Some(2)
    } else {
        None
    }
}

/// The library's answers to `query`: titles on disk first, then the wanted
/// ones; within each, the better match first, then by title. A book also
/// answers to its author and its series. An empty query has no answers.
#[must_use]
pub fn library_hits(
    query: &str,
    movies: &[api::Movie],
    series: &[api::Series],
    books: &[api::Book],
    limit: usize,
) -> Vec<Hit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(bool, u8, Hit)> = Vec::new();
    let mut push = |rank: u8, owned: bool, hit: Hit| found.push((!owned, rank, hit));
    let state = |owned: bool| if owned { "owned" } else { "wanted" };
    for m in movies {
        if let Some(rank) = match_rank(&m.title, &needle) {
            let owned = crate::movies::movie_lib_status(m) == "owned";
            push(
                rank,
                owned,
                Hit {
                    kind: Kind::Movie,
                    title: m.title.clone(),
                    sub: m.year.map(|y| y.to_string()).unwrap_or_default(),
                    href: format!("/movies/{}", m.id),
                    state: state(owned),
                },
            );
        }
    }
    for s in series {
        if let Some(rank) = match_rank(&s.title, &needle) {
            let owned = crate::tv::series_lib_status(s) == "owned";
            push(
                rank,
                owned,
                Hit {
                    kind: Kind::Series,
                    title: s.title.clone(),
                    sub: s.year.map(|y| y.to_string()).unwrap_or_default(),
                    href: format!("/tv/{}", s.id),
                    state: state(owned),
                },
            );
        }
    }
    for b in books {
        // The title, else an author, else the series: the best of them.
        let by_author = b
            .authors
            .iter()
            .filter_map(|a| match_rank(a, &needle))
            .min();
        let by_series = b.series.as_ref().and_then(|s| match_rank(&s.name, &needle));
        let rank = [
            match_rank(&b.title, &needle),
            by_author.map(|r| r + 1),
            by_series.map(|r| r + 1),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(rank) = rank {
            let owned = crate::audiobooks::audiobook_lib_status(b) == "owned";
            push(
                rank,
                owned,
                Hit {
                    kind: Kind::Book,
                    title: b.title.clone(),
                    sub: b.authors.join(", "),
                    href: format!("/audiobooks/{}", b.id),
                    state: state(owned),
                },
            );
        }
    }
    found.sort_by(|a, b| {
        (a.0, a.1, a.2.title.to_lowercase(), a.2.kind).cmp(&(
            b.0,
            b.1,
            b.2.title.to_lowercase(),
            b.2.kind,
        ))
    });
    found.into_iter().take(limit).map(|(_, _, h)| h).collect()
}

/// The address of the Add page with `title` searched for, in `kind`.
#[must_use]
pub fn add_href(kind: Kind, title: &str) -> String {
    format!(
        "/add{}",
        crate::library_url::build_query(&[
            ("kind", kind.add_key().to_string()),
            ("q", title.to_string())
        ])
    )
}

/// A catalog result as a [`Hit`].
fn catalog_hit(kind: Kind, title: &str, sub: String) -> Hit {
    Hit {
        kind,
        title: title.to_string(),
        sub,
        href: add_href(kind, title),
        state: "add",
    }
}

/// The lists the search reads, loaded once per sign-in from the kept lists
/// or the server.
#[derive(Clone, Default)]
struct Lists {
    movies: Vec<api::Movie>,
    series: Vec<api::Series>,
    books: Vec<api::Book>,
}

/// The search field of the top bar, with its results.
#[component]
pub fn GlobalSearch() -> impl IntoView {
    let query = RwSignal::new(String::new());
    let lists = RwSignal::new(Lists::default());
    let loaded = RwSignal::new(false);
    let focused = RwSignal::new(false);
    let marked = RwSignal::new(0usize);
    let catalog = RwSignal::new(Vec::<Hit>::new());
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let may_add = move || {
        matches!(
            role_ctx.and_then(|r| r.get()).as_deref(),
            Some("admin") | Some("contributor")
        )
    };

    // The lists: what is kept shows at once; the server is asked for a list
    // that is not kept. Each time the field takes the focus, so a title added
    // a moment ago is found.
    let load = move || {
        lists.update(|l| {
            if let Some(m) = crate::library_store::movies() {
                l.movies = m;
            }
            if let Some(s) = crate::library_store::series() {
                l.series = s;
            }
            if let Some(b) = crate::library_store::books() {
                l.books = b;
            }
        });
        spawn_local(async move {
            if let Ok(Some(m)) = crate::library_store::refresh_movies().await {
                let _ = lists.try_update(|l| l.movies = m);
            }
            if let Ok(Some(s)) = crate::library_store::refresh_series().await {
                let _ = lists.try_update(|l| l.series = s);
            }
            if let Ok(Some(b)) = crate::library_store::refresh_books().await {
                let _ = lists.try_update(|l| l.books = b);
            }
            let _ = loaded.try_set(true);
        });
    };

    let library = Memo::new(move |_| {
        let q = query.get();
        lists.with(|l| library_hits(&q, &l.movies, &l.series, &l.books, LIBRARY_LIMIT))
    });

    // The catalog, after a pause in typing, for a role that may add. A later
    // keystroke makes an earlier answer stale: it is dropped.
    let asked = StoredValue::new(0u32);
    Effect::new(move |_| {
        let q = query.get().trim().to_string();
        catalog.set(Vec::new());
        let turn = asked.get_value() + 1;
        asked.set_value(turn);
        if !may_add() || q.chars().count() < CATALOG_MIN_CHARS {
            return;
        }
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(CATALOG_PAUSE_MS).await;
            if asked.try_get_value() != Some(turn) {
                return;
            }
            let (movies, series, books) = (
                api::search_movies(&q, None).await.unwrap_or_default(),
                api::search_series(&q).await.unwrap_or_default(),
                api::search_books(&q).await.unwrap_or_default(),
            );
            if asked.try_get_value() != Some(turn) {
                return;
            }
            let Some(have) = lists.try_get_untracked() else {
                return;
            };
            let mut hits = Vec::new();
            hits.extend(
                movies
                    .into_iter()
                    .filter(|m| {
                        !have
                            .movies
                            .iter()
                            .any(|l| l.external_ids.tmdb == Some(m.tmdb_id))
                    })
                    .take(CATALOG_LIMIT)
                    .map(|m| {
                        catalog_hit(
                            Kind::Movie,
                            &m.title,
                            m.year.map(|y| y.to_string()).unwrap_or_default(),
                        )
                    }),
            );
            hits.extend(
                series
                    .into_iter()
                    .filter(|s| {
                        !have
                            .series
                            .iter()
                            .any(|l| l.external_ids.tvdb == Some(s.tvdb_id))
                    })
                    .take(CATALOG_LIMIT)
                    .map(|s| {
                        catalog_hit(
                            Kind::Series,
                            &s.title,
                            s.year.map(|y| y.to_string()).unwrap_or_default(),
                        )
                    }),
            );
            hits.extend(
                books
                    .into_iter()
                    .filter(|b| {
                        !have
                            .books
                            .iter()
                            .any(|l| l.external_ids.asin.as_deref() == Some(b.asin.as_str()))
                    })
                    .take(CATALOG_LIMIT)
                    .map(|b| catalog_hit(Kind::Book, &b.title, b.authors.join(", "))),
            );
            let _ = catalog.try_set(hits);
        });
    });

    let results = Memo::new(move |_| {
        let mut all = library.get();
        all.extend(catalog.get());
        all
    });
    // A new list starts with its first result marked.
    Effect::new(move |_| {
        results.track();
        marked.set(0);
    });
    let open = move || focused.get() && !query.get().trim().is_empty();

    let navigate = use_navigate();
    let go = move |href: String| {
        query.set(String::new());
        focused.set(false);
        if let Some(el) = document()
            .get_element_by_id(FIELD_ID)
            .and_then(|e| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(e).ok())
        {
            let _ = el.blur();
        }
        navigate(&href, Default::default());
    };
    let go_key = go.clone();

    let on_key = move |ev: web_sys::KeyboardEvent| {
        let n = results.with(Vec::len);
        match ev.key().as_str() {
            "ArrowDown" if n > 0 => {
                ev.prevent_default();
                marked.update(|i| *i = (*i + 1) % n);
            }
            "ArrowUp" if n > 0 => {
                ev.prevent_default();
                marked.update(|i| *i = (*i + n - 1) % n);
            }
            "Enter" => {
                if let Some(hit) = results.with(|r| r.get(marked.get_untracked()).cloned()) {
                    ev.prevent_default();
                    go_key(hit.href);
                }
            }
            "Escape" if !query.get_untracked().is_empty() => {
                ev.prevent_default();
                query.set(String::new());
            }
            _ => {}
        }
    };

    let option_id = |i: usize| format!("{LIST_ID}-{i}");
    let rows = move || {
        let hits = results.get();
        let now = marked.get();
        let first_add = hits.iter().position(|h| h.state == "add");
        hits.into_iter()
            .enumerate()
            .map(|(i, hit)| {
                let go = go.clone();
                let href = hit.href.clone();
                let state_text = match hit.state {
                    "owned" => "In the library",
                    "wanted" => "Wanted",
                    _ => "Add",
                };
                view! {
                    {(first_add == Some(i)).then(|| view! {
                        <li class="gsearch-sep" role="presentation">"Not in the library"</li>
                    })}
                    <li role="presentation">
                        <a
                            class="gsearch-hit"
                            class:marked=move || now == i
                            role="option"
                            id=option_id(i)
                            aria-selected=if now == i { "true" } else { "false" }
                            href=hit.href.clone()
                            // The field keeps the focus: a press on a result
                            // must not blur it and close the list first.
                            on:mousedown=|ev| ev.prevent_default()
                            on:click=move |ev| {
                                if ev.button() == 0 && !ev.ctrl_key() && !ev.meta_key() {
                                    ev.prevent_default();
                                    go(href.clone());
                                }
                            }
                        >
                            <span class="gsearch-kind mono">{hit.kind.label()}</span>
                            <span class="gsearch-title">{hit.title}</span>
                            <span class="gsearch-sub mono">{hit.sub}</span>
                            <span class=format!("gsearch-state mono {}", hit.state)>{state_text}</span>
                        </a>
                    </li>
                }
            })
            .collect_view()
    };

    view! {
        <div class="gsearch" role="search">
            <input
                type="search"
                id=FIELD_ID
                class="gsearch-field"
                placeholder="Find a title…"
                aria-label="Search the library"
                autocomplete="off"
                role="combobox"
                aria-autocomplete="list"
                aria-controls=LIST_ID
                aria-expanded=move || if open() { "true" } else { "false" }
                aria-activedescendant=move || {
                    (open() && results.with(|r| !r.is_empty())).then(|| option_id(marked.get()))
                }
                prop:value=move || query.get()
                on:input=move |ev| query.set(event_target_value(&ev))
                on:focus=move |_| {
                    focused.set(true);
                    load();
                }
                on:blur=move |_| focused.set(false)
                on:keydown=on_key
            />
            <ul
                class="gsearch-list"
                id=LIST_ID
                role="listbox"
                aria-label="Results"
                style:display=move || if open() { "" } else { "none" }
            >
                {rows}
                {move || (open() && results.with(Vec::is_empty)).then(|| view! {
                    <li class="gsearch-none" role="presentation">
                        {move || if loaded.get() {
                            "Nothing in the library matches."
                        } else {
                            "Reading the library…"
                        }}
                    </li>
                })}
            </ul>
        </div>
    }
}
