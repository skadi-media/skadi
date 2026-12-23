//! Audiobooks domain view (SKADI-T-0133): browse the book library with per-file
//! acquisition status, add books by Audible ASIN, manage authors, trigger a
//! manual acquire, and toggle monitoring / delete. A deliberate parallel to
//! [`crate::movies`], adapted to the Author → Series → Book shape.
//!
//! Lists come from `GET /books` and `GET /authors` (they work even when the
//! audiobooks domain is disabled, so you can add + configure before enabling).
//! Profile/root pickers come from the shared `profiles`/`root_folders` settings.

use std::collections::{HashMap, HashSet};

use aurora_leptos::components::{
    Alert, Button, Code, CopyButton, Empty, Loading, PageHeader, Pill, SegmentedControl, Table,
};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::{use_navigate, use_params_map};

use crate::api;
use crate::confirm::{ConfirmSpec, confirm};
use crate::library_select::{
    BulkBar, Selection, apply_report, tile_check, tile_checked, tile_class, tile_role,
};
use crate::library_toolbar::{
    AUDIOBOOKS_SORT_STORAGE, BOOK_SORT_KEYS, LibCounts, LibraryToolbar, chip_matches, sort_items,
    stored_sort,
};
use crate::loading::{ListLoad, SkeletonKind};
use crate::movies::{DiagnosticsPanel, HistoryPanel, ReleasesPanel, status_class};
use crate::sorting::{key_or_raw, sort_by_key};
use crate::ui::{LevelDot, PosterImg, tone};

/// Decode the handful of HTML entities Audnexus/Audible synopses actually use.
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&rsquo;", "\u{2019}")
        .replace("&lsquo;", "\u{2018}")
        .replace("&rdquo;", "\u{201d}")
        .replace("&ldquo;", "\u{201c}")
        .replace("&mdash;", "\u{2014}")
        .replace("&ndash;", "\u{2013}")
        .replace("&hellip;", "\u{2026}")
        .replace("&nbsp;", " ")
}

/// Turn an HTML-ish description into clean plain-text paragraphs. Audnexus /
/// Audible synopses carry `<p>`, `<b>`, `<br>` markup that we used to print
/// verbatim (SKADI-T-0141). Block boundaries (`<p>`, `</p>`, `<br>`, `<div>`,
/// `<li>`) become paragraph breaks; every other tag is dropped; common HTML
/// entities are decoded; internal whitespace is collapsed. Returns one string
/// per non-empty paragraph. Pure, so it's unit-testable.
pub fn clean_overview(raw: &str) -> Vec<String> {
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '<' {
            text.push(c);
            continue;
        }
        // Consume the tag up to the closing '>'.
        let mut tag = String::new();
        for n in chars.by_ref() {
            if n == '>' {
                break;
            }
            tag.push(n);
        }
        // Block-level tags become paragraph breaks; inline tags just vanish.
        let name: String = tag
            .trim()
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "p" | "br" | "div" | "li"
        ) {
            text.push('\n');
        }
    }
    let text = decode_entities(&text);
    text.split('\n')
        .map(|para| para.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|para| !para.is_empty())
        .collect()
}

/// A book's coarse library status for its cover tile: green when its file is
/// imported, amber while mid-acquisition, grey when missing. Pure, so it's
/// unit-testable.
pub fn book_status(b: &api::Book) -> (&'static str, &'static str) {
    let labels: Vec<String> = b
        .files
        .iter()
        .map(|f| api::status_label(&f.status))
        .collect();
    if labels.iter().any(|l| l == "imported" || l == "cutoff") {
        ("ok", "imported")
    } else if labels
        .iter()
        .any(|l| matches!(l.as_str(), "searching" | "snatched" | "downloading"))
    {
        ("pending", "in progress")
    } else {
        ("muted", "missing")
    }
}

/// A one-line "authors · narrators" byline for a book, omitting empties. Pure.
pub fn book_byline(b: &api::Book) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !b.authors.is_empty() {
        parts.push(b.authors.join(", "));
    }
    if !b.narrators.is_empty() {
        parts.push(format!("read by {}", b.narrators.join(", ")));
    }
    parts.join(" · ")
}

/// A series and its books, for the collapsible library grouping (SKADI-T-0153) —
/// the audiobook parallel to a Sonarr show + its seasons.
pub struct SeriesGroup {
    pub series_id: String,
    pub name: String,
    /// Books in the series, ordered by series position (then title).
    pub books: Vec<api::Book>,
}

/// Numeric sort key for a series position string (`"1"`, `"1.5"`, `"0.5"`);
/// unparseable / missing positions sort last.
fn series_pos_key(book: &api::Book) -> f64 {
    book.series
        .as_ref()
        .and_then(|s| s.position.as_ref())
        .and_then(|p| p.trim().parse::<f64>().ok())
        .unwrap_or(f64::INFINITY)
}

/// Split a book list into **series groups** (each a collapsible unit, in title
/// order of name; books within sorted by series position then title) and **standalone**
/// books (no series), preserving the input order of standalones. Pure, so it's
/// unit-testable (SKADI-T-0153).
pub fn group_books_by_series(books: Vec<api::Book>) -> (Vec<SeriesGroup>, Vec<api::Book>) {
    let mut groups: Vec<SeriesGroup> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut standalone: Vec<api::Book> = Vec::new();
    for b in books {
        match b.series.clone() {
            Some(s) => {
                let i = *index.entry(s.series_id.clone()).or_insert_with(|| {
                    groups.push(SeriesGroup {
                        series_id: s.series_id.clone(),
                        name: s.name.clone(),
                        books: Vec::new(),
                    });
                    groups.len() - 1
                });
                groups[i].books.push(b);
            }
            None => standalone.push(b),
        }
    }
    for g in &mut groups {
        g.books.sort_by(|a, b| {
            series_pos_key(a)
                .partial_cmp(&series_pos_key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| book_sort_title(a).cmp(&book_sort_title(b)))
        });
    }
    // Series names are titles: *The Expanse* files under E, as on Android. The
    // key is the server's `sort_series` (SKADI-T-0737).
    sort_by_key(&mut groups, |g| {
        key_or_raw(
            g.books.first().and_then(|b| b.sort_series.as_deref()),
            &g.name,
        )
    });
    (groups, standalone)
}

/// A normalized key for matching an author name across sources — ASCII
/// alphanumerics only (drops '.', spacing, punctuation, and any non-ASCII
/// character), then lowercase. A book may store "A.G. Riddle" while the
/// registered author is "A. G. Riddle"; keying both by this lets the cluster
/// still find its ASIN (and thus render the Watch button).
///
/// The same rule is `skadi_audiobooks::discovery::name_key` on the server and
/// `nameKey` in the Android `core`; the three test one shared vector
/// (SKADI-T-0648 F4). Filter first, lowercase second: "İ" (U+0130) is dropped,
/// where lowercasing first would leave an "i" behind.
pub fn author_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The key a book sorts by in title order: the server's `sort_title`
/// (SKADI-T-0737), else the raw title.
#[must_use]
pub fn book_sort_title(b: &api::Book) -> String {
    key_or_raw(b.sort_title.as_deref(), &b.title)
}

/// The surname-first key of a book's primary author (its first non-blank
/// credit): the server's `sort_authors` entry for that credit, else the raw
/// name. `None` when the book credits no one.
#[must_use]
pub fn primary_author_key(b: &api::Book) -> Option<String> {
    let i = b.authors.iter().position(|a| !a.trim().is_empty())?;
    Some(key_or_raw(
        b.sort_authors.get(i).map(String::as_str),
        &b.authors[i],
    ))
}

/// The key an author cluster sorts by: the primary-author key of a book that
/// gave the cluster its name.
fn author_group_key(g: &AuthorGroup) -> String {
    g.books
        .iter()
        .find(|b| primary_author(b) == Some(g.name.as_str()))
        .and_then(primary_author_key)
        .unwrap_or_else(|| key_or_raw(None, &g.name))
}

/// One author cluster of the "organize by author" pivot (SKADI-T-0655).
#[derive(Debug, Clone)]
pub struct AuthorGroup {
    /// Stable cluster key: `id:<author_id>` for a linked author, else
    /// `name:<author_key>`. Distinct per row, so two people with one name
    /// do not share an expanded state.
    pub key: String,
    /// The display name, as the first book credits it.
    pub name: String,
    pub author_id: Option<String>,
    /// In title order.
    pub books: Vec<api::Book>,
    /// Set only when another cluster shows the same name: the first book's
    /// title, so the two rows can be told apart.
    pub hint: Option<String>,
}

/// The name a book is filed under: its first non-blank credit.
fn primary_author(b: &api::Book) -> Option<&str> {
    b.authors
        .iter()
        .map(String::as_str)
        .find(|a| !a.trim().is_empty())
}

/// Group books by **primary author** for the "organize by author" pivot (the
/// author parallel to [`group_books_by_series`]).
///
/// A book linked to an author record (`author_id`, SKADI-T-0653) groups by the
/// record; an unlinked one by its name key ([`author_key`]). Two different
/// people whose names key alike therefore stay two clusters when both are
/// linked. An unlinked book joins a linked cluster only when exactly one
/// cluster carries its name — the same rule the server links by — else it
/// keeps its own row. Clusters sort by surname (the server's key); books
/// within by title. Books with no author go under "Unknown author". Pure.
#[must_use]
pub fn group_books_by_author(books: Vec<api::Book>) -> Vec<AuthorGroup> {
    let mut by_key: HashMap<String, AuthorGroup> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut unlinked: Vec<api::Book> = Vec::new();
    for b in books {
        let Some(id) = b.author_id.clone().filter(|i| !i.trim().is_empty()) else {
            unlinked.push(b);
            continue;
        };
        let key = format!("id:{id}");
        let g = by_key.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            AuthorGroup {
                key: String::new(),
                name: primary_author(&b).unwrap_or("Unknown author").to_string(),
                author_id: Some(id),
                books: Vec::new(),
                hint: None,
            }
        });
        g.books.push(b);
    }
    // Linked clusters by their name key: an unlinked book folds into the
    // one cluster of its name, never into one of two.
    let mut linked_by_name: HashMap<String, Vec<String>> = HashMap::new();
    for key in &order {
        linked_by_name
            .entry(author_key(&by_key[key].name))
            .or_default()
            .push(key.clone());
    }
    for b in unlinked {
        let name = primary_author(&b).unwrap_or("Unknown author").to_string();
        let nk = author_key(&name);
        let key = match linked_by_name.get(&nk).map(Vec::as_slice) {
            Some([only]) => only.clone(),
            _ => format!("name:{nk}"),
        };
        let g = by_key.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            AuthorGroup {
                key: String::new(),
                name,
                author_id: None,
                books: Vec::new(),
                hint: None,
            }
        });
        g.books.push(b);
    }
    let mut groups: Vec<AuthorGroup> = order
        .into_iter()
        .map(|key| {
            let mut g = by_key.remove(&key).expect("every key was inserted");
            g.key = key;
            sort_by_key(&mut g.books, book_sort_title);
            g
        })
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for g in &groups {
        *seen.entry(author_key(&g.name)).or_default() += 1;
    }
    for g in &mut groups {
        if seen[&author_key(&g.name)] > 1 {
            g.hint = g.books.first().map(|b| format!("e.g. {}", b.title));
        }
    }
    groups.sort_by_cached_key(author_group_key);
    groups
}

/// Roll up a series' books into a status dot class + an `"N/M imported"` summary
/// for its collapsed header.
#[allow(dead_code)]
fn series_status(books: &[api::Book]) -> (&'static str, String) {
    let total = books.len();
    let imported = books
        .iter()
        .filter(|b| book_status(b).1 == "imported")
        .count();
    let in_progress = books.iter().any(|b| book_status(b).1 == "in progress");
    let dot = if total > 0 && imported == total {
        "ok"
    } else if imported > 0 || in_progress {
        "pending"
    } else {
        "muted"
    };
    (dot, format!("{imported}/{total} imported"))
}

/// `"1 book"` / `"N books"` — correct singular/plural for a series count. Pure.
pub fn books_label(n: usize) -> String {
    if n == 1 {
        "1 book".to_string()
    } else {
        format!("{n} books")
    }
}

/// Series label with position, e.g. `"Stormlight Archive #1"`. Pure.
pub fn series_label(link: &api::SeriesLink) -> String {
    match &link.position {
        Some(p) if !p.is_empty() => format!("{} #{p}", link.name),
        _ => link.name.clone(),
    }
}

/// Whether an ASIN string looks plausibly like an Audible ASIN (10 alphanumeric
/// chars — all-digit ASINs are valid, SKADI-T-0150). Used to validate the
/// add-by-ASIN forms before hitting the API. Pure.
pub fn looks_like_asin(s: &str) -> bool {
    let s = s.trim();
    s.len() == 10 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Pull a 10-character ASIN out of whatever the user pasted — a bare ASIN, or a
/// `Title [ASIN]` / `{asin-ASIN}` string copied from a folder or a store page.
/// Returns the upper-cased ASIN, or `None` if there's no 10-char alphanumeric
/// token. The **last** 10-char run wins (the ASIN is conventionally at the end,
/// often bracketed). All-digit ASINs are accepted (SKADI-T-0150). Pure.
pub fn extract_asin(raw: &str) -> Option<String> {
    let s = raw.trim();
    if looks_like_asin(s) {
        return Some(s.to_uppercase());
    }
    let mut best: Option<String> = None;
    let mut run = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            run.push(ch);
        } else {
            if run.len() == 10 {
                best = Some(run.to_uppercase());
            }
            run.clear();
        }
    }
    if run.len() == 10 {
        best = Some(run.to_uppercase());
    }
    best
}

/// A collapsible library cluster (SKADI-T-0254): a clickable heading (chevron + name +
/// count) that reveals its tiles only when expanded — collapsed by default so an
/// organized wall scrolls fast. `sub_series` sub-groups an author's books by series
/// under smaller headings. Expansion is tracked by `key` in the shared `expanded` set,
/// so it persists across filter/search re-renders.
#[component]
fn BookCluster(
    name: String,
    /// A muted line after the name that tells two same-named clusters apart
    /// (SKADI-T-0655).
    #[prop(default = None)]
    hint: Option<String>,
    key: String,
    books: Vec<api::Book>,
    sub_series: bool,
    expanded: RwSignal<HashSet<String>>,
    /// `(scope, asin)` this cluster can Watch — `"author"`/`"series"` + its ASIN.
    /// `None` for clusters with no catalog identity (Standalone, Unknown author):
    /// no Watch button and no missing-works surfacing (SKADI-T-0353).
    watch: Option<(&'static str, String)>,
    /// Total known works (from the series rollup) for an `N/M` completeness count.
    total: Option<usize>,
    /// A real series cluster: list members with no series position after the
    /// numbered ones under "Related", and leave them out of the count
    /// (SKADI-T-0654). False for Standalone and author clusters, whose books
    /// have no series position by definition.
    split_related: bool,
    /// Shared `(scope, key)` set of active watchers, for reactive toggle state.
    watchers: RwSignal<HashSet<(String, String)>>,
    /// Bump to re-fetch the library after an add/grab/want.
    reload: RwSignal<u32>,
) -> impl IntoView {
    // In a series cluster only *positioned* books count, so the label agrees
    // with the rollup's `total`, which also excludes related members. Counting
    // every book showed "2/1" for A Song of Ice and Fire once its anthology
    // stopped counting.
    let n = if split_related {
        books.iter().filter(|b| book_is_positioned(b)).count()
    } else {
        books.len()
    };
    let count_label = match total {
        Some(t) if t > n => format!("{n}/{t}"),
        _ => n.to_string(),
    };
    let key_chev = key.clone();
    let key_aria = key.clone();
    let key_tog = key.clone();
    let key_body = key.clone();
    let key_fx = key;

    // Missing/unowned known works for this cluster, lazily fetched on first expand
    // (so an organized wall doesn't fan out N catalog calls up front).
    let works = RwSignal::new(None::<Vec<api::Work>>);
    if let Some((scope, asin)) = watch.clone() {
        let asin = asin.clone();
        Effect::new(move |_| {
            if expanded.get().contains(&key_fx) && works.get_untracked().is_none() {
                let asin = asin.clone();
                spawn_local(async move {
                    let res = if scope == "series" {
                        api::list_works_by_series(&asin).await
                    } else {
                        api::list_works_by_author(&asin).await
                    };
                    if let Ok(ws) = res {
                        works.set(Some(ws));
                    }
                });
            }
        });
    }

    // The Watch toggle (author/series scope). Watching backfills current gaps as
    // Wanted immediately AND covers future releases (operator decision, SKADI-T-0353).
    let watch_btn = watch.clone().map(|(scope, asin)| {
        let target_cls = (scope.to_string(), asin.clone());
        let target_lbl = target_cls.clone();
        let is_on = move || watchers.get().contains(&target_cls);
        let is_on_lbl = move || watchers.get().contains(&target_lbl);
        let asin_h = asin.clone();
        let on_toggle = move |()| {
            let asin = asin_h.clone();
            let key = (scope.to_string(), asin.clone());
            let on_now = watchers.get_untracked().contains(&key);
            spawn_local(async move {
                if on_now {
                    let _ = api::clear_watcher(scope, &asin).await;
                    watchers.update(|s| {
                        s.remove(&(scope.to_string(), asin.clone()));
                    });
                } else {
                    let _ = api::set_watcher(scope, &asin).await;
                    watchers.update(|s| {
                        s.insert((scope.to_string(), asin.clone()));
                    });
                    // Rate-limited backfill (SKADI-I-0051 #8): mark at most
                    // BACKFILL_BURST existing gaps Wanted right now so a prolific
                    // author/series doesn't flood the indexers with hundreds of
                    // simultaneous searches. The watcher we just set covers the
                    // rest — the server-side discovery worker backfills the tail
                    // gradually (bounded per pass). Immediate for small gaps,
                    // paced for large ones.
                    const BACKFILL_BURST: usize = 25;
                    let res = if scope == "series" {
                        api::list_works_by_series(&asin).await
                    } else {
                        api::list_works_by_author(&asin).await
                    };
                    if let Ok(ws) = res {
                        for w in ws.into_iter().filter(|w| !w.owned).take(BACKFILL_BURST) {
                            let _ = api::add_book(&w.asin, None, false).await;
                        }
                    }
                    reload.update(|n| *n += 1);
                }
            });
        };
        view! {
            <Button variant="default" size="xs" class:watch-btn=true
                attr:aria-pressed=move || if is_on() { "true" } else { "false" }
                on_click=Callback::new(on_toggle)
                title="Watch — auto-acquire missing & future releases"
            >
                {move || if is_on_lbl() { "★ Watching" } else { "☆ Watch" }}
            </Button>
        }
    });

    let reload_fn = move || reload.update(|n| *n += 1);

    view! {
        <div class="lib-cluster">
            <div class="lib-cluster-head-row">
                <button
                    class="lib-cluster-head"
                    aria-expanded={
                        let k = key_aria;
                        move || crate::a11y::expanded(expanded.with(|s| s.contains(&k)))
                    }
                    on:click=move |_| {
                        expanded
                            .update(|s| {
                                if !s.remove(&key_tog) {
                                    s.insert(key_tog.clone());
                                }
                            })
                    }
                >
                    <span class="cluster-chevron" aria-hidden="true">
                        {move || if expanded.get().contains(&key_chev) { "▾" } else { "▸" }}
                    </span>
                    <span class="lib-cluster-name">{name}</span>
                    {hint.map(|h| view! { <span class="muted">{h}</span> })}
                    <Pill color=token::MUTED>{count_label}</Pill>
                </button>
                {watch_btn}
            </div>
            {move || {
                if !expanded.get().contains(&key_body) {
                    return None;
                }
                let bs = books.clone();
                let ws = works.get().unwrap_or_default();
                Some(
                    if sub_series {
                        author_body(bs, &ws, reload_fn)
                    } else {
                        let tiles = merge_owned_missing(bs, &ws);
                        let (numbered, related) = if split_related {
                            split_related_tiles(tiles)
                        } else {
                            (tiles, Vec::new())
                        };
                        view! {
                            <div class="poster-grid">
                                {numbered.into_iter().map(|t| render_tile(t, reload_fn)).collect_view()}
                            </div>
                            {(!related.is_empty()).then(|| view! {
                                <div class="lib-subcluster">
                                    <h4 class="lib-subcluster-head muted">"Related"</h4>
                                    <div class="poster-grid">
                                        {related.into_iter().map(|t| render_tile(t, reload_fn)).collect_view()}
                                    </div>
                                </div>
                            })}
                        }
                            .into_any()
                    },
                )
            }}
        </div>
    }
}

/// Body of an author cluster: books grouped into per-series subclusters, each merged
/// with that series' missing works (position-ordered), plus a trailing "Standalone &
/// more" subcluster for standalone books and any missing works whose series the user
/// owns nothing of (SKADI-T-0353).
fn author_body<F: Fn() + Copy + Send + Sync + 'static>(
    books: Vec<api::Book>,
    works: &[api::Work],
    reload: F,
) -> AnyView {
    let (groups, standalone) = group_books_by_series(books);
    let mut consumed: HashSet<String> = HashSet::new();
    let mut subs: Vec<AnyView> = groups
        .into_iter()
        .map(|g| {
            let series_works: Vec<api::Work> = works
                .iter()
                .filter(|w| {
                    w.series_name
                        .as_deref()
                        .map(|s| s.eq_ignore_ascii_case(&g.name))
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            for w in &series_works {
                consumed.insert(w.asin.clone());
            }
            let tiles = merge_owned_missing(g.books, &series_works);
            view! {
                <div class="lib-subcluster">
                    <h4 class="lib-subcluster-head">{g.name}</h4>
                    <div class="poster-grid">
                        {tiles.into_iter().map(|t| render_tile(t, reload)).collect_view()}
                    </div>
                </div>
            }
            .into_any()
        })
        .collect();

    // Standalone owned books + any missing works not already placed under a series.
    let mut tail: Vec<SeriesTile> = standalone.into_iter().map(SeriesTile::Owned).collect();
    let have: HashSet<String> = tail
        .iter()
        .filter_map(|t| match t {
            SeriesTile::Owned(b) => b.external_ids.asin.clone(),
            _ => None,
        })
        .collect();
    for w in works {
        if !w.owned && !consumed.contains(&w.asin) && !have.contains(&w.asin) {
            tail.push(SeriesTile::Missing(w.clone()));
        }
    }
    if !tail.is_empty() {
        tail.sort_by_key(|a| a.title_key());
        subs.push(
            view! {
                <div class="lib-subcluster">
                    <h4 class="lib-subcluster-head muted">"Standalone & more"</h4>
                    <div class="poster-grid">
                        {tail.into_iter().map(|t| render_tile(t, reload)).collect_view()}
                    </div>
                </div>
            }
            .into_any(),
        );
    }
    view! { <div class="lib-subclusters">{subs}</div> }.into_any()
}

#[component]
pub fn AudiobooksPage() -> impl IntoView {
    let books = RwSignal::new(Vec::<api::Book>::new());
    // First load, failure and Retry (SKADI-T-0698). Retry bumps `reload`.
    let load = ListLoad::new();
    // Library-wall filters (SKADI-T-0253): status chip + free-text filter.
    // The address holds the wall's state (SKADI-T-0819): each of these
    // starts from its query parameter and is written back on a change.
    use crate::library_url as url;
    let lib_filter = RwSignal::new(url::pick(
        url::param(url::STATUS).as_deref(),
        BOOK_CHIPS.iter().map(|(k, _)| *k),
        "all",
    ));
    let lib_text = RwSignal::new(url::param(url::TEXT).unwrap_or_default());
    // "Organize by" pivot (SKADI-T-0254): "none" (flat wall), "author", or "series".
    let organize = RwSignal::new(url::pick(
        url::param(url::ORGANIZE).as_deref(),
        ["author", "series"],
        "none",
    ));
    // Sort of the flat wall (SKADI-T-0695), remembered across reloads. The
    // author and series clusters keep their own order, so the control hides
    // while the wall is organized. The address wins over the remembered sort.
    let sort = stored_sort(AUDIOBOOKS_SORT_STORAGE, BOOK_SORT_KEYS);
    if let Some(s) = url::param(url::SORT)
        .and_then(|s| crate::library_toolbar::SortState::decode(&s, BOOK_SORT_KEYS))
    {
        sort.set(s);
    }
    url::sync(move || {
        url::wall_pairs(
            lib_filter.get(),
            None,
            lib_text.get(),
            sort.get(),
            organize.get(),
        )
    });
    url::track_scroll();
    url::restore_scroll(move || books.with(|b| !b.is_empty()));
    // Cluster keys (`<mode>:<name>`) currently expanded — clusters are collapsed by
    // default so an organized wall scrolls fast. Keyed by mode so expansion persists
    // per pivot and survives filter/search re-renders.
    let expanded = RwSignal::new(HashSet::<String>::new());
    // Catalog identity + watch state for one-click Watch + missing-book surfacing
    // (SKADI-T-0353). Author name (lc) → ASIN; series name (lc) → rollup; the active
    // `(scope, key)` watcher set. A reload token re-fetches the library after an action.
    let authors_asin = RwSignal::new(HashMap::<String, String>::new());
    let series_roll = RwSignal::new(HashMap::<String, api::SeriesRollup>::new());
    let watchers = RwSignal::new(HashSet::<(String, String)>::new());
    let reload = RwSignal::new(0u32);

    // Adding lives in the unified `/add` view; this page is the library wall.
    // Kept list first, then revalidate (SKADI-T-0808, see the films page).
    if let Some(b) = crate::library_store::books() {
        books.set(b);
        load.done();
    }
    Effect::new(move |_| {
        reload.track();
        spawn_local(async move {
            if let Some(Some(b)) = load.settle(crate::library_store::refresh_books().await) {
                let _ = books.try_set(b);
            }
        });
    });
    // Supporting catalog data for Watch + completeness (re-loaded on reload too, so a
    // watch toggle or add refreshes owned/total counts and watch badges).
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    // Reactive accessors for the view. Same rule as the effect below: gate on a
    // role we actually know, so an unresolved role offers nothing rather than
    // everything.
    let is_admin_view = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");
    let not_kid =
        move || matches!(role_signal.and_then(|r| r.get()).as_deref(), Some(r) if r != "kid");
    Effect::new(move |_| {
        reload.track();
        // Read in the effect body, not the async block below: an async block
        // is outside the reactive scope, so the effect would not re-run when
        // `/me` answers and an operator would lose this data entirely.
        //
        // These three are gated server-side and were being fetched for
        // everyone: authors and series rollups are refused to a kid, and the
        // watch list is admin-only, so an audiobooks page fired up to three
        // 403s per visit for anyone else (SKADI-T-0639).
        let role = role_signal.and_then(|r| r.get());
        let is_admin = role.as_deref() == Some("admin");
        // Wait for the role before fetching, rather than assuming. Negating
        // the kid check meant this was true while `/me` was still in flight,
        // so the first pass fetched anyway and a kid ate two 403s before the
        // effect re-ran. Default to *not* asking; a known role opts in.
        let may_read_rollups = matches!(role.as_deref(), Some(r) if r != "kid");
        spawn_local(async move {
            if may_read_rollups && let Ok(list) = api::list_authors(None).await {
                // Keyed like `AuthorGroup::key`: by record id, and by name key
                // for clusters the server has not linked.
                authors_asin.set(
                    list.into_iter()
                        .filter_map(|a| a.asin.map(|x| (a.id, a.name, x)))
                        .flat_map(|(id, name, asin)| {
                            [
                                (format!("id:{id}"), asin.clone()),
                                (format!("name:{}", author_key(&name)), asin),
                            ]
                        })
                        .collect(),
                );
            }
            if may_read_rollups && let Ok(rolls) = api::list_book_series().await {
                series_roll.set(
                    rolls
                        .into_iter()
                        .map(|r| (r.name.to_lowercase(), r))
                        .collect(),
                );
            }
            if is_admin && let Ok(ws) = api::list_watchers().await {
                watchers.set(ws.into_iter().map(|w| (w.scope, w.key)).collect());
            }
        });
    });

    let counts =
        Signal::derive(move || books.with(|bs| LibCounts::of(bs.iter().map(audiobook_lib_status))));
    // Filtered books, shared by every organize mode.
    let filtered = move || {
        let f = lib_filter.get();
        let q = lib_text.get().to_lowercase();
        books
            .get()
            .into_iter()
            .filter(|b| chip_matches(f, audiobook_lib_status(b)))
            .filter(|b| {
                q.is_empty()
                    || b.title.to_lowercase().contains(&q)
                    || b.authors.join(" ").to_lowercase().contains(&q)
            })
            .collect::<Vec<_>>()
    };
    // Multi-select + bulk bar (SKADI-T-0696), admin only, on the flat wall
    // only: the clusters have their own order and collapse, so "select all"
    // would act on tiles the operator cannot see.
    let sel = Selection::new();
    let flat_shown = move || {
        let mut bs = filtered();
        sort_items(&mut bs, sort.get());
        bs
    };
    let visible_ids =
        Signal::derive(move || flat_shown().into_iter().map(|b| b.id).collect::<Vec<_>>());
    let on_bulk_done = Callback::new(
        move |(action, report): (api::BulkAction, api::BulkReport)| {
            books.update(|bs| apply_report(bs, action, &report));
        },
    );
    Effect::new(move |_| {
        if organize.get() != "none" {
            sel.exit();
        }
    });
    // The wall: a flat poster-grid, or collapsible author/series clusters.
    let grid = move || {
        let bs = filtered();
        match organize.get() {
            "series" => {
                let rolls = series_roll.get();
                let (groups, standalone) = group_books_by_series(bs);
                let mut clusters: Vec<AnyView> = groups
                    .into_iter()
                    .map(|g| {
                        let key = format!("series:{}", g.series_id);
                        // Series ASIN + known-work total come from the completeness
                        // rollup (matched by name — SeriesLink carries no ASIN).
                        let roll = rolls.get(&g.name.to_lowercase());
                        let watch = roll
                            .and_then(|r| r.series_asin.clone())
                            .map(|a| ("series", a));
                        let total = roll.map(|r| r.total);
                        view! {
                            <BookCluster
                                name=g.name
                                key=key
                                books=g.books
                                sub_series=false
                                expanded=expanded
                                watch=watch
                                total=total
                                split_related=true
                                watchers=watchers
                                reload=reload
                            />
                        }
                        .into_any()
                    })
                    .collect();
                if !standalone.is_empty() {
                    clusters.push(
                        view! {
                            <BookCluster
                                name="Standalone".to_string()
                                key="series:__standalone".to_string()
                                books=standalone
                                sub_series=false
                                expanded=expanded
                                watch=None
                                total=None
                                split_related=false
                                watchers=watchers
                                reload=reload
                            />
                        }
                        .into_any(),
                    );
                }
                view! { <div class="lib-clusters">{clusters}</div> }.into_any()
            }
            "author" => {
                let amap = authors_asin.get();
                let clusters: Vec<AnyView> = group_books_by_author(bs)
                    .into_iter()
                    .map(|g| {
                        let key = format!("author:{}", g.key);
                        let watch = amap
                            .get(&g.key)
                            .or_else(|| amap.get(&format!("name:{}", author_key(&g.name))))
                            .cloned()
                            .map(|a| ("author", a));
                        view! {
                            <BookCluster
                                name=g.name
                                hint=g.hint
                                key=key
                                books=g.books
                                sub_series=true
                                expanded=expanded
                                watch=watch
                                total=None
                                split_related=false
                                watchers=watchers
                                reload=reload
                            />
                        }
                        .into_any()
                    })
                    .collect();
                view! { <div class="lib-clusters">{clusters}</div> }.into_any()
            }
            _ => {
                let mut bs = bs;
                sort_items(&mut bs, sort.get());
                view! {
                    <div class="poster-grid">
                        {bs.into_iter().map(|b| cover_tile_in(b, Some(sel))).collect_view()}
                    </div>
                }
                .into_any()
            }
        }
    };
    // "Organize by" pivot — switches the wall between flat / author / series.
    // Aurora's SegmentedControl (SKADI-T-0719); it holds the label, the wall
    // the key.
    let org_label = RwSignal::new(org_label_of(organize.get_untracked()).to_string());
    Effect::new(move |_| {
        let key = org_key_of(&org_label.get());
        if organize.get_untracked() != key {
            organize.set(key);
        }
    });

    view! {
        <section class="library">
            <div class="lib-head">
                <div class="lib-title">
                    <span class="lib-accent teal"></span>
                    <h2>"Audiobooks"</h2>
                </div>
                <div class="lib-head-right">
                    // The "Listen on your phone" signpost that used to sit here
                    // (SKADI-T-0349) is gone: it existed because the sidebar's
                    // "Listen" entry did not read as "phone setup". Players is
                    // its own named Settings section now (SKADI-T-0627), so the
                    // signpost was pointing at a door that already has a sign.
                    // These three were offered to everyone. Discover reads the
                    // works store, which a kid may not; Import and the gear are
                    // operator surfaces outright. The per-role sweep walks the
                    // nav strips, so it never saw them — they are in-page links
                    // (SKADI-T-0639).
                    {move || not_kid().then(|| view! {
                        <Button variant="default" size="xs" href="/audiobooks/discover"
                            title="Discover unowned titles from your authors & series">"Discover"</Button>
                    })}
                    {move || is_admin_view().then(|| view! {
                        <Button variant="default" size="xs" href="/audiobooks/import"
                            title="Import an existing audiobook library">"Import"</Button>
                        <Button variant="default" size="xs" href="/audiobooks/config"
                            title="Audiobooks settings" aria_label="Audiobooks settings">"⚙"</Button>
                    })}
                </div>
            </div>
            <LibraryToolbar
                chips=BOOK_CHIPS
                filter=lib_filter
                counts=counts
                text=lib_text
                placeholder="⌕ Filter library…"
                sort=sort
                sort_keys=BOOK_SORT_KEYS
                storage_key=AUDIOBOOKS_SORT_STORAGE
                sort_hidden=Signal::derive(move || organize.get() != "none")
                facets=move || view! {
                    <div class="filter-chips org-chips" role="group" aria-label="Organize">
                        <span class="org-label mono" aria-hidden="true">"Organize"</span>
                        <SegmentedControl
                            options=ORG_LABELS.iter().map(|(_, l)| (*l).to_string()).collect()
                            value=org_label/>
                    </div>
                }
                select=sel
                can_select=Signal::derive(move || is_admin_view() && organize.get() == "none")
                // Reactive inside: the slot renders once, and the role (and the
                // organize mode) resolve later.
                bulk=move || view! { {move || (is_admin_view() && organize.get() == "none").then(|| view! {
                    <BulkBar
                        sel=sel
                        visible=visible_ids
                        collection="books"
                        noun=crate::library_select::BOOKS
                        on_done=on_bulk_done
                    />
                })} }
            />
            {load.status(SkeletonKind::Posters, Callback::new(move |()| reload.update(|n| *n += 1)))}
            {move || (load.is_loaded() && books.get().is_empty()).then(|| view! {
                <Empty message="No audiobooks yet." hint="Add one with + Add media."/>
            })}
            {grid}
        </section>
    }
}

/// The "Organize by" choices: the wall's key and the control's label.
const ORG_LABELS: [(&str, &str); 3] = [
    ("none", "Default"),
    ("author", "Author"),
    ("series", "Series"),
];

/// The control's label for an organize key.
fn org_label_of(key: &str) -> &'static str {
    ORG_LABELS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or("Default", |(_, l)| *l)
}

/// The organize key for a control label.
fn org_key_of(label: &str) -> &'static str {
    ORG_LABELS
        .iter()
        .find(|(_, l)| *l == label)
        .map_or("none", |(k, _)| *k)
}

/// The audiobook wall's status chips (SKADI-T-0253).
pub const BOOK_CHIPS: &[(&str, &str)] = &[
    ("all", "All"),
    ("owned", "Owned"),
    ("wanted", "Wanted"),
    ("downloading", "Downloading"),
];

/// Library-wall status category for a book (SKADI-T-0253): owned / downloading / wanted.
pub fn audiobook_lib_status(b: &api::Book) -> &'static str {
    match book_status(b).1 {
        "imported" => "owned",
        "in progress" => "downloading",
        _ => "wanted",
    }
}

/// One 2:3 cover tile in the audiobook library wall: BOOK tag + status dot, title/
/// byline over a scrim, dashed "+" when wanted; opens the full-page detail.
fn cover_tile(b: api::Book) -> AnyView {
    cover_tile_in(b, None)
}

/// [`cover_tile`] on the flat wall, where select mode (SKADI-T-0696) makes a
/// click toggle the tile instead of opening it.
fn cover_tile_in(b: api::Book, sel: Option<Selection>) -> AnyView {
    let id = b.id.clone();
    // Open the full-page detail (the drawer was dropped).
    // A real link (SKADI-T-0818): the browser opens it in a new tab, shows
    // its address and copies it. The router takes a plain click. In select
    // mode the click toggles the tile and does not navigate.
    let href = format!("/audiobooks/{id}");
    let nav = use_navigate();
    let toggle_if_selecting = move || match sel {
        Some(s) if s.mode.get_untracked() => {
            s.toggle(&id);
            true
        }
        _ => false,
    };
    let space_href = href.clone();
    let click_href = href.clone();
    // On the way back from its page, this tile's poster is the one the
    // page's poster shrinks into (SKADI-T-0826).
    let last_opened = crate::library_url::is_last_opened(&href);
    let base = if b.monitored {
        "poster-tile book"
    } else {
        "poster-tile book unmonitored"
    };
    let class = tile_class(base, sel, b.id.clone());
    let check = tile_check(sel, b.id.clone());
    let status = audiobook_lib_status(&b);
    let dot = match status {
        "owned" => "owned",
        "downloading" => "dl",
        _ => "wanted",
    };
    let wanted = status == "wanted";
    // Skadi's cover first, the provider's as the fallback (SKADI-T-0809).
    let (cover_src, cover_fallback) =
        crate::ui::poster_sources(b.poster_src.as_deref(), b.cover_url.clone());
    let title = b.title.clone();
    let byline = b.authors.join(", ");
    let label = if byline.is_empty() {
        title.clone()
    } else {
        format!("{title} by {byline}")
    };
    let tile_id = b.id.clone();

    view! {
        <a
            class=class
            href=href
            role=tile_role(sel)
            aria-checked=tile_checked(sel, tile_id)
            aria-label=label
            on:click={
                let toggle = toggle_if_selecting.clone();
                move |ev| {
                    if toggle() {
                        ev.prevent_default();
                    } else {
                        crate::library_url::mark_opened_from_wall(&ev, &click_href);
                    }
                }
            }
            on:keydown=move |ev| {
                // Enter is the link's own key. Space is kept from the tile
                // this was (SKADI-T-0700).
                if ev.key() == " " && crate::a11y::activates(&ev) {
                    ev.prevent_default();
                    if !toggle_if_selecting() {
                        nav(&space_href, Default::default());
                    }
                }
            }
        >
            <div class="poster-img book-cover" class:vt-poster=last_opened>
                <PosterImg src=cover_src fallback=cover_fallback alt=title.clone()/>
                {check}
                {(status != "owned")
                    .then(|| view! { <LevelDot level=dot class="status-dot" size=11/> })}
                {wanted.then(|| view! { <div class="tile-wanted"><span>"+"</span></div> })}
            </div>
            <div class="tile-scrim">
                    <span class="tile-title">{title}</span>
                    <span class="tile-sub mono">{byline}</span>
            </div>
        </a>
    }
    .into_any()
}

/// One entry in an expanded series/author grid: an owned library book, or a catalog
/// work the user doesn't own (rendered muted). Merged and sorted by series position
/// so a series reads with its gaps in order, Sonarr-style (SKADI-T-0165/0353).
pub enum SeriesTile {
    Owned(api::Book),
    Missing(api::Work),
}

impl SeriesTile {
    /// Numeric series-position sort key; missing/unparseable sort last.
    pub fn pos_key(&self) -> f64 {
        match self {
            SeriesTile::Owned(b) => series_pos_key(b),
            SeriesTile::Missing(w) => work_pos_key(w),
        }
    }
    fn title_key(&self) -> String {
        match self {
            SeriesTile::Owned(b) => book_sort_title(b),
            SeriesTile::Missing(w) => key_or_raw(w.sort_title.as_deref(), &w.title),
        }
    }
}

/// Numeric sort key for a work's series position (mirror of [`series_pos_key`]).
fn work_pos_key(w: &api::Work) -> f64 {
    w.series_position
        .as_ref()
        .and_then(|p| p.trim().parse::<f64>().ok())
        .unwrap_or(f64::INFINITY)
}

/// Merge owned books and unowned catalog works into one position-ordered tile list,
/// dropping works already represented by an owned book (dedup by ASIN). This is what
/// makes an expanded series show `#1 (missing) · #2 (owned) · …` in reading order.
pub fn merge_owned_missing(owned: Vec<api::Book>, works: &[api::Work]) -> Vec<SeriesTile> {
    let have: HashSet<String> = owned
        .iter()
        .filter_map(|b| b.external_ids.asin.clone())
        .collect();
    let mut tiles: Vec<SeriesTile> = owned.into_iter().map(SeriesTile::Owned).collect();
    for w in works {
        if !w.owned && !have.contains(&w.asin) {
            tiles.push(SeriesTile::Missing(w.clone()));
        }
    }
    tiles.sort_by(|a, b| {
        a.pos_key()
            .partial_cmp(&b.pos_key())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.title_key().cmp(&b.title_key()))
    });
    tiles
}

/// Whether a series position is a real one (SKADI-T-0654): non-blank after
/// trimming. `"0"` (a prequel) and `"1.5"` count; `None` and blank do not. Mirrors
/// the server's `has_position`.
#[must_use]
pub fn has_series_position(position: Option<&str>) -> bool {
    position.is_some_and(|p| !p.trim().is_empty())
}

/// Whether a library book has a position in its series.
#[must_use]
pub fn book_is_positioned(b: &api::Book) -> bool {
    has_series_position(b.series.as_ref().and_then(|s| s.position.as_deref()))
}

impl SeriesTile {
    /// Whether this member has a position in its series (SKADI-T-0654).
    #[must_use]
    pub fn is_positioned(&self) -> bool {
        match self {
            SeriesTile::Owned(b) => book_is_positioned(b),
            SeriesTile::Missing(w) => has_series_position(w.series_position.as_deref()),
        }
    }
}

/// Split a series' tiles into the numbered members, in order, and the
/// unpositioned ones listed under "Related" (SKADI-T-0654). Order within each
/// part is preserved.
#[must_use]
pub fn split_related_tiles(tiles: Vec<SeriesTile>) -> (Vec<SeriesTile>, Vec<SeriesTile>) {
    tiles.into_iter().partition(SeriesTile::is_positioned)
}

fn render_tile<F: Fn() + Copy + Send + Sync + 'static>(t: SeriesTile, reload: F) -> AnyView {
    match t {
        SeriesTile::Owned(b) => cover_tile(b),
        SeriesTile::Missing(w) => missing_cover_tile(w, reload),
    }
}

/// A muted scrim tile for a **missing** (known-but-unowned) work, sized to sit inline
/// with owned covers in the same `.poster-grid` (SKADI-T-0353). Two one-click actions:
/// **Grab** (add + search/snatch now, `search=true`) and **+ Want** (add as Missing so
/// the hunter sweep fetches it later, `search=false`). `reload` refreshes the library
/// so the tile flips to an owned cover once acquired.
fn missing_cover_tile<F: Fn() + Copy + Send + Sync + 'static>(w: api::Work, reload: F) -> AnyView {
    let cover = w.cover_url.clone().filter(|u| !u.is_empty());
    let title = w.title.clone();
    let byline = w.authors.join(", ");
    let pos = w
        .series_position
        .clone()
        .filter(|p| !p.is_empty())
        .map(|p| format!("#{p} "))
        .unwrap_or_default();
    let asin_g = w.asin.clone();
    let asin_w = w.asin.clone();
    let on_grab = move |()| {
        let asin = asin_g.clone();
        spawn_local(async move {
            let _ = api::add_book(&asin, None, true).await;
            reload();
        });
    };
    let on_want = move |()| {
        let asin = asin_w.clone();
        spawn_local(async move {
            let _ = api::add_book(&asin, None, false).await;
            reload();
        });
    };

    view! {
        <div class="poster-tile book missing" title="Not in your library">
            <div class="poster-img book-cover">
                {match cover {
                    Some(src) => view! { <img src=src alt=title.clone() loading="lazy"/> }.into_any(),
                    None => view! { <div class="poster-ph">{title.clone()}</div> }.into_any(),
                }}
                <LevelDot level="wanted" class="status-dot" size=11/>
            </div>
            <div class="tile-scrim">
                    <span class="tile-title">{format!("{pos}{title}")}</span>
                    <span class="tile-sub mono">{byline}</span>
                    <div class="missing-actions">
                        <Button size="xs" title="Search and download now"
                            on_click=Callback::new(on_grab)>"Grab"</Button>
                        <Button variant="default" size="xs"
                            title="Add to wanted — the hunter fetches it on the next sweep"
                            on_click=Callback::new(on_want)>"+ Want"</Button>
                    </div>
            </div>
        </div>
    }
    .into_any()
}

/// One row in an author's body-of-work browse (SKADI-T-0159). Owned works link to
/// their book; unowned works are "missing" with a per-title **Watch** (book scope)
/// and an immediate **Add**; works already covered by a watcher show "Watching".
/// `reload` re-fetches the page after an action so state reflects immediately.
fn work_row<F: Fn() + Copy + Send + Sync + 'static>(w: api::Work, reload: F) -> AnyView {
    let pos = w.series_position.clone().filter(|p| !p.is_empty());
    let cover = w.cover_url.clone().filter(|u| !u.is_empty());
    let title = w.title.clone();
    let year = w
        .release_date
        .as_deref()
        .and_then(|d| d.get(0..4))
        .map(|y| y.to_string())
        .unwrap_or_default();
    let series = w.series_name.clone().filter(|s| !s.is_empty());

    let thumb = match cover {
        Some(src) => {
            view! { <img class="work-cover" src=src alt=title.clone() loading="lazy"/> }.into_any()
        }
        None => view! { <div class="work-cover poster-ph">{title.clone()}</div> }.into_any(),
    };

    let action = if let Some(bid) = w.book_id.clone() {
        view! {
            <Button variant="light" size="xs" href=format!("/audiobooks/{bid}")>"Owned ✓"</Button>
        }
        .into_any()
    } else if w.watched {
        view! { <Pill color=token::ICE>"Watching"</Pill> }.into_any()
    } else {
        // Each control only for a known role that may make its call
        // (SKADI-T-0639): Watch is `PUT /watchers/book/{asin}` (the admin's), Add
        // is `POST /books` (contributor and up). Both were drawn for every role.
        let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
        let may = move |method: &str, path: &str| {
            crate::surface::offered(role.and_then(|r| r.get()).as_deref(), method, path)
        };
        let asin_w = w.asin.clone();
        let asin_a = w.asin.clone();
        view! {
            <div class="work-actions">
                {move || may("PUT", "/watchers/book/asin").then(|| {
                    let asin = asin_w.clone();
                    let on_watch = move |()| {
                        let asin = asin.clone();
                        spawn_local(async move {
                            let _ = api::set_watcher("book", &asin).await;
                            reload();
                        });
                    };
                    view! {
                        <Button variant="default" size="xs" on_click=Callback::new(on_watch)>"Watch"</Button>
                    }
                })}
                {move || may("POST", "/books").then(|| {
                    let asin = asin_a.clone();
                    let on_add = move |()| {
                        let asin = asin.clone();
                        spawn_local(async move {
                            let _ = api::add_book(&asin, None, true).await;
                            reload();
                        });
                    };
                    view! { <Button size="xs" on_click=Callback::new(on_add)>"Add"</Button> }
                })}
            </div>
        }
        .into_any()
    };

    let pos_label = pos.map(|p| view! { <Pill color=token::MUTED>{format!("#{p}")}</Pill> });
    let sub = series
        .map(|s| {
            if year.is_empty() {
                s
            } else {
                format!("{s} · {year}")
            }
        })
        .unwrap_or(year);

    view! {
        <div class="work-row">
            {thumb}
            <div class="work-meta">
                <span class="work-title">{pos_label}{title}</span>
                <span class="muted">{sub}</span>
            </div>
            {action}
        </div>
    }
    .into_any()
}

/// Discover page (SKADI-T-0317): library-driven recommendations — unowned catalog works by the
/// authors/series already in your library, ranked upcoming → recently-released. Reuses
/// [`work_row`] tiles (Watch / Add), the "what to listen to next" surface.
#[component]
pub fn AudiobookDiscoverPage() -> impl IntoView {
    let works = RwSignal::new(Vec::<api::Work>::new());
    let load = ListLoad::new();
    let reload = move || {
        spawn_local(async move {
            if let Some(w) = load.settle(api::discover_audiobooks(120).await) {
                let _ = works.try_set(w);
            }
        });
    };
    Effect::new(move |_| reload());

    view! {
        <div class="page">
            <PageHeader title="Discover" back_href="/audiobooks" back_label="Library"
                class:page-header=true/>
            <p class="muted">
                "New and unowned titles from the authors and series already in your library — "
                "soonest releases first. Add one to grab it, or Watch its author/series to keep up."
            </p>
            {load.status(SkeletonKind::Rows, Callback::new(move |()| reload()))}
            {move || {
                if !load.is_loaded() {
                    return ().into_any();
                }
                let all = works.get();
                if all.is_empty() {
                    return view! {
                        <Empty message="Nothing to discover yet."
                            hint="Add a book or follow an author or series, and skadi will surface their other titles here as it catalogues them."/>
                    }
                    .into_any();
                }
                view! {
                    <div class="work-list">
                        {all.into_iter().map(|w| work_row(w, reload)).collect_view()}
                    </div>
                }
                .into_any()
            }}
        </div>
    }
}

/// Book detail page (SKADI-T-0133): cover + title/subtitle/byline/series +
/// overview, the per-file status badge, and the acquire / monitor / delete
/// actions. Mirrors [`crate::movies::MovieDetailPage`]; polls every 3s so status
/// + download progress stay live.
#[component]
pub fn BookDetailPage() -> impl IntoView {
    let params = use_params_map();
    // The book as the kept list has it, so the page is drawn at once and its
    // cover is there for the tile's cover to grow into (SKADI-T-0826). The
    // poll below then reads the book itself.
    let kept = params.get_untracked().get("id").and_then(|id| {
        crate::library_store::books()?
            .into_iter()
            .find(|b| b.id == id)
    });
    let book = RwSignal::new(kept);
    // The tab on show, kept outside the body: the body is rebuilt when the
    // book changes (SKADI-T-0821).
    let tab = crate::detail::tab_state();
    // The book's name in the browser tab (SKADI-T-0818).
    Effect::new(move |_| {
        if let Some(title) = book.with(|b| b.as_ref().map(|b| b.title.clone())) {
            crate::ui::set_page_title(&title);
        }
    });
    let acquire_status = RwSignal::new(HashMap::<String, Result<String, String>>::new());
    // Per-file on-disk location (folder + size/count), fetched lazily for imported
    // files and cached by file id (SKADI-T-0147).
    let locations = RwSignal::new(HashMap::<String, api::BookFileLocation>::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let alive = RwSignal::new(true);
    let load = move || {
        let id = params.read().get("id").unwrap_or_default();
        if id.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::get_book(&id).await {
                Ok(b) => {
                    book.set(Some(b));
                    error.set(None);
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        });
    };

    Effect::new(move |_| {
        spawn_local(async move {
            // Only re-render on a changed payload (SKADI-T-0596).
            let mut last: Option<String> = None;
            loop {
                let id = params.get_untracked().get("id").unwrap_or_default();
                if !id.is_empty() {
                    // try_set + break: the fetch straddles navigation — a plain
                    // set on the disposed page panics the wasm app and killed
                    // the player mid-download (SKADI-T-0331 verification).
                    match api::get_book_if_changed(&id, &mut last).await {
                        Ok(Some(b)) => {
                            if book.try_set(Some(b)).is_some() {
                                break;
                            }
                            let _ = error.try_set(None);
                        }
                        Ok(None) => {
                            let _ = error.try_set(None);
                        }
                        Err(e) => {
                            if error.try_set(Some(e.to_string())).is_some() {
                                break;
                            }
                        }
                    }
                }
                gloo_timers::future::TimeoutFuture::new(3000).await;
                if !alive.try_get_untracked().unwrap_or(false) {
                    break;
                }
            }
        });
    });
    on_cleanup(move || alive.set(false));

    // When the book (re)loads, fetch the on-disk location for each imported file
    // that we haven't cached yet. The folder on the server is the operator's:
    // `household::path_allowed` refuses `…/location` to every other role, so
    // it is asked only for a role that may read it, and an unresolved role
    // asks nothing (SKADI-T-0639). The role is read here, in the effect, so
    // the fetch follows `/me`.
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    Effect::new(move |_| {
        let Some(b) = book.get() else {
            return;
        };
        let role = role_ctx.and_then(|r| r.get());
        let book_id = b.id.clone();
        for f in &b.files {
            let label = api::status_label(&f.status);
            if label != "imported" && label != "cutoff" {
                continue;
            }
            let fid = f.id.clone();
            let path = format!("/books/{book_id}/files/{fid}/location");
            if !crate::surface::offered(role.as_deref(), "GET", &path) {
                continue;
            }
            if locations.with_untracked(|m| m.contains_key(&fid)) {
                continue;
            }
            let book_id = book_id.clone();
            spawn_local(async move {
                if let Ok(Some(loc)) = api::book_file_location(&book_id, &fid).await {
                    // try_update: this NFS-backed stat can land AFTER the user
                    // navigated away (e.g. straight into the player) — writing
                    // a disposed signal panics the whole wasm app (found by the
                    // SKADI-T-0331 player verification).
                    let _ = locations.try_update(|m| {
                        m.insert(fid, loc);
                    });
                }
            });
        }
    });

    let reload = Callback::new(move |_: ()| load());
    let nav = use_navigate();

    let body = move || {
        let Some(b) = book.get() else {
            return view! { <crate::detail::DetailSkeleton/> }.into_any();
        };
        // Each control only for a role that may make its call, read in the
        // reactive body (SKADI-T-0639), as on the movie page.
        let role = role_ctx.and_then(|r| r.get());
        let item = format!("/books/{}", b.id);
        let may_monitor = crate::surface::offered(role.as_deref(), "PATCH", &item);
        let may_delete = crate::surface::offered(role.as_deref(), "DELETE", &item);
        let monitored = b.monitored;
        let overview = b.overview.clone().filter(|o| !o.is_empty());
        let cover = b.cover_url.clone().filter(|u| !u.is_empty());
        let subtitle = b.subtitle.clone().filter(|s| !s.is_empty());
        let byline = book_byline(&b);
        let series = b.series.as_ref().map(series_label);

        let mon_id = b.id.clone();
        let toggle_monitor = move |()| {
            let id = mon_id.clone();
            busy.set(true);
            spawn_local(async move {
                let _ = api::set_book_monitored(&id, !monitored).await;
                busy.set(false);
                load();
            });
        };
        let del_id = b.id.clone();
        let del_title = b.title.clone();
        let nav_del = nav.clone();
        let on_delete = move |()| {
            let body =
                format!("Delete \"{del_title}\" and its files from disk? This can't be undone.");
            let id = del_id.clone();
            let nav = nav_del.clone();
            spawn_local(async move {
                if !confirm(ConfirmSpec::destructive("Delete the book?", body)).await {
                    return;
                }
                busy.set(true);
                let _ = api::delete_book(&id, true).await;
                busy.set(false);
                nav("/audiobooks", Default::default());
            });
        };

        // One pass over the files gives each tab its rows (SKADI-T-0821), as
        // on the film page: Files (what is on disk, Listen, Save, where it
        // is), History, and Manage.
        let mut file_rows = Vec::new();
        let mut history_rows = Vec::new();
        let mut manage_rows = Vec::new();
        let mut listen: Option<String> = None;
        let mut get_it: Option<Callback<()>> = None;
        let mut may_manage = may_monitor || may_delete;
        let mut in_flight: Option<String> = None;
        for f in &b.files {
            let label = api::status_label(&f.status);
            let cls = status_class(&label);
            let progress = api::download_progress(&f.status)
                .map(|p| format!(" {:.0}%", (p * 100.0).clamp(0.0, 100.0)));
            let book_id = b.id.clone();
            let file_id = f.id.clone();

            let acq_bid = book_id.clone();
            let acq_fid = file_id.clone();
            let on_acquire = Callback::new(move |()| {
                let book_id = acq_bid.clone();
                let file_id = acq_fid.clone();
                acquire_status.update(|x| {
                    x.insert(file_id.clone(), Ok("…".into()));
                });
                spawn_local(async move {
                    let r = api::acquire_book_file(&book_id, &file_id).await;
                    acquire_status.update(|x| {
                        x.insert(
                            file_id.clone(),
                            r.map(|()| "acquire started".into())
                                .map_err(|e| e.to_string()),
                        );
                    });
                });
            });

            let rst_bid = book_id.clone();
            let rst_fid = file_id.clone();
            let resettable = file_resettable(&label);
            let at = api::AcquirablePath::book_file(&book_id, &file_id);
            let may_acquire = at.offered(role.as_deref(), "POST", "acquire");
            let may_reset = at.offered(role.as_deref(), "POST", "reset");
            let on_reset = Callback::new(move |()| {
                let book_id = rst_bid.clone();
                let file_id = rst_fid.clone();
                acquire_status.update(|x| {
                    x.insert(file_id.clone(), Ok("resetting…".into()));
                });
                spawn_local(async move {
                    let r = api::reset_book_file(&book_id, &file_id).await;
                    acquire_status.update(|x| {
                        x.insert(
                            file_id.clone(),
                            r.map(|()| "reset to Missing".into())
                                .map_err(|e| e.to_string()),
                        );
                    });
                    reload.run(());
                });
            });

            let fid_for_view = f.id.clone();
            let acq_view = move || {
                acquire_status.with(|x| match x.get(&fid_for_view) {
                    Some(Ok(msg)) => view! { <span class="ok">{msg.clone()}</span> }.into_any(),
                    Some(Err(msg)) => view! { <span class="bad">{msg.clone()}</span> }.into_any(),
                    None => ().into_any(),
                })
            };

            // Where this imported file lives on disk (folder + size/count),
            // so people can actually get to the book (SKADI-T-0147).
            let fid_loc = f.id.clone();
            let label_loc = label.clone();
            // Save the file itself (SKADI-T-0635). Reactive on `locations`
            // because that is the only place the container comes from:
            // audiobooks are not probed, so `media_info` is null and the
            // library scan never fills it in. Until the location loads the
            // link still works, just without an extension — which is the
            // honest fallback rather than guessing `.m4b` onto an `.mp3`.
            let save_bid = book_id.clone();
            let save_fid = file_id.clone();
            let save_label = label.clone();
            let save_title = b.title.clone();
            let save_author = b.authors.first().cloned().unwrap_or_default();
            let save_view = move || {
                if save_label != "imported" && save_label != "cutoff" {
                    return ().into_any();
                }
                let ext = locations.with(|m| m.get(&save_fid).map(|l| l.format.clone()));
                let stem = if save_author.is_empty() {
                    save_title.clone()
                } else {
                    format!("{save_author} - {save_title}")
                };
                let name = api::download_filename(&stem, ext.as_deref());
                let href = api::book_audio_download_url(&save_bid, &save_fid);
                view! {
                    <Button variant="default" size="xs" href=href attr:download=name
                        title="Save this audiobook to your computer">"⇩ Save"</Button>
                }
                .into_any()
            };

            let location_view = move || {
                if label_loc != "imported" && label_loc != "cutoff" {
                    return ().into_any();
                }
                match locations.with(|m| m.get(&fid_loc).cloned()) {
                    Some(loc) => {
                        let meta = format!(
                            "{} · {} file{} · {}",
                            loc.format,
                            loc.file_count,
                            if loc.file_count == 1 { "" } else { "s" },
                            crate::movies::size_human(loc.total_bytes),
                        );
                        let folder = loc.folder.clone();
                        let folder_text = folder.clone();
                        let imported = loc
                            .imported_at
                            .as_deref()
                            .and_then(|s| s.get(0..10))
                            .unwrap_or("")
                            .to_string();
                        view! {
                            <div class="file-location">
                                <div class="muted file-meta">{meta}</div>
                                // Aurora's Code and CopyButton (SKADI-T-0719).
                                <div class="path-row">
                                    <Code>{folder_text}</Code>
                                    <CopyButton value=Signal::stored(folder)/>
                                </div>
                                {(!imported.is_empty())
                                    .then(|| view! { <div class="muted">"imported "{imported}</div> })}
                            </div>
                        }
                        .into_any()
                    }
                    None => ().into_any(),
                }
            };

            let on_disk = label == "imported" || label == "cutoff";
            let pill_text = format!("{label}{}", progress.unwrap_or_default());
            may_manage |= may_acquire || may_reset;
            if in_flight.is_none()
                && matches!(label.as_str(), "searching" | "snatched" | "downloading")
            {
                in_flight = Some(pill_text.clone());
            }
            // Offline player entry point (SKADI-T-0331).
            let listen_href = on_disk.then(|| format!("/listen/{book_id}/{file_id}"));
            if listen.is_none() {
                listen.clone_from(&listen_href);
            }
            if get_it.is_none() && !on_disk && may_acquire {
                get_it = Some(on_acquire);
            }
            let file_pill = pill_text.clone();
            file_rows.push(view! {
                <div class="edition-block">
                    <div class="edition-row">
                        <span class="muted">"audiobook"</span>
                        <Pill color=tone(cls)>{file_pill}</Pill>
                        {listen_href.map(|href| view! {
                            <Button variant="light" size="xs" href=href class:listen-link=true>
                                "▶ Listen"
                            </Button>
                        })}
                        {save_view}
                    </div>
                    {location_view}
                </div>
            });
            history_rows.push(view! { <HistoryPanel acquirable=file_id.clone()/> });
            manage_rows.push(view! {
                <div class="edition-block">
                    <div class="edition-row">
                        <span class="muted">"audiobook"</span>
                        <Pill color=tone(cls)>{pill_text}</Pill>
                        <BookFileActions resettable=resettable may_acquire=may_acquire may_reset=may_reset
                            on_acquire=on_acquire on_reset=on_reset/>
                        {acq_view}
                    </div>
                    <ReleasesPanel
                        at=api::AcquirablePath::book_file(&book_id, &file_id)
                        acquirable=file_id.clone()
                        reload=reload
                    />
                    {(!on_disk).then(|| view! { <DiagnosticsPanel acquirable=file_id.clone()/> })}
                </div>
            });
        }

        let meta = crate::detail::meta_line([
            b.year.map(|y| y.to_string()),
            Some(byline).filter(|l| !l.is_empty()),
        ]);
        let tabs = crate::detail::tab_list(Some("Files"), true, may_manage);
        crate::detail::settle_tab(tab, &tabs, role.is_some());
        let shown = {
            let tabs = tabs.clone();
            Signal::derive(move || crate::detail::shown_tab(&tab.get(), &tabs))
        };
        view! {
            <div class="detail no-hero book">
                <div class="detail-body">
                    {match cover {
                        Some(src) => view! { <img class="detail-poster" src=src alt=b.title.clone()/> }.into_any(),
                        None => view! { <div class="detail-poster poster-ph">{b.title.clone()}</div> }.into_any(),
                    }}
                    <div class="detail-info">
                        <h2>{b.title.clone()}</h2>
                        {subtitle.map(|s| view! { <p class="muted detail-subtitle">{s}</p> })}
                        <p class="detail-meta">{meta}</p>
                        {series.map(|s| view! { <p><Pill color=token::TEAL>{s}</Pill></p> })}
                        <div class="detail-actions">
                            {match (listen, get_it) {
                                (Some(href), _) => view! {
                                    <Button href=href class:detail-primary=true>"▶ Listen"</Button>
                                }.into_any(),
                                (None, _) if in_flight.is_some() => view! {
                                    <span class="detail-state muted">
                                        "On its way: "{in_flight.clone().unwrap_or_default()}
                                    </span>
                                }.into_any(),
                                (None, Some(get)) => view! {
                                    <Button on_click=get class:detail-primary=true>"Get it"</Button>
                                }.into_any(),
                                (None, None) => view! {
                                    <span class="detail-state muted">"Not in the library yet."</span>
                                }.into_any(),
                            }}
                        </div>
                        <crate::detail::DetailTabs tabs=tabs value=tab/>
                        <crate::detail::DetailPanel tab=crate::detail::ABOUT label="About" shown=shown>
                            {match overview {
                                Some(o) => clean_overview(&o)
                                    .into_iter()
                                    .map(|p| view! { <p class="overview">{p}</p> })
                                    .collect_view()
                                    .into_any(),
                                None => view! { <p class="muted">"No summary."</p> }.into_any(),
                            }}
                        </crate::detail::DetailPanel>
                        <crate::detail::DetailPanel tab=crate::detail::FILES label="Files" shown=shown>
                            <div class="card-editions">{file_rows}</div>
                        </crate::detail::DetailPanel>
                        <crate::detail::DetailPanel tab=crate::detail::HISTORY label="History" shown=shown>
                            {history_rows}
                        </crate::detail::DetailPanel>
                        {may_manage.then(|| view! {
                            <crate::detail::DetailPanel tab=crate::detail::MANAGE label="Manage" shown=shown>
                                <div class="card-actions">
                                    {may_monitor.then(|| view! {
                                        <Button variant="default" size="xs" disabled=busy
                                            on_click=Callback::new(toggle_monitor)>
                                            {if monitored { "Unmonitor" } else { "Monitor" }}
                                        </Button>
                                    })}
                                    {may_delete.then(|| view! {
                                        <Button variant="default" size="xs" bad=true disabled=busy
                                            on_click=Callback::new(on_delete)>"Delete"</Button>
                                    })}
                                </div>
                                <div class="card-editions">{manage_rows}</div>
                            </crate::detail::DetailPanel>
                        })}
                    </div>
                </div>
            </div>
        }
        .into_any()
    };

    view! {
        <div class="page-head">
            <Button variant="subtle" size="xs" href="/audiobooks"
                on:click=move |ev| {
                    // Back in history when a tile of the wall opened this
                    // page (SKADI-T-0819).
                    crate::library_url::back_to_wall(&ev, "/audiobooks");
                }>"← Library"</Button>
        </div>
        {move || error.get().map(|e| view! { <Alert color=token::BAD>{e}</Alert> })}
        {body}
    }
}

/// Whether a book file in `label` state can be **Reset** (unwedged) — the
/// non-terminal/failed acquire states. Pure, so it's unit-testable. Mirrors
/// [`crate::movies::edition_resettable`].
pub fn file_resettable(label: &str) -> bool {
    matches!(label, "searching" | "snatched" | "downloading" | "failed")
}

/// Presentational per-file action bar: **Acquire** + **Reset** (disabled unless
/// [`file_resettable`]). Actions delegated via callbacks so it's unit-mountable
/// with no state. Mirrors [`crate::movies::EditionActions`].
///
/// As there, a button the role may not use is not drawn (SKADI-T-0639).
#[component]
pub fn BookFileActions(
    resettable: bool,
    may_acquire: bool,
    may_reset: bool,
    on_acquire: Callback<()>,
    on_reset: Callback<()>,
) -> impl IntoView {
    view! {
        {may_acquire.then(|| view! {
            <Button variant="default" size="xs" on_click=on_acquire>"Acquire"</Button>
        })}
        {may_reset.then(|| view! {
            <Button variant="subtle" size="xs" disabled=!resettable on_click=on_reset>"Reset"</Button>
        })}
    }
}

/// Author detail page (SKADI-T-0133): author info + their books + a monitor
/// toggle. Books come from `GET /books?author=<id>`.
#[component]
pub fn AuthorDetailPage() -> impl IntoView {
    let params = use_params_map();
    let author = RwSignal::new(None::<api::Author>);
    let books = RwSignal::new(Vec::<api::Book>::new());
    // The author's name in the browser tab (SKADI-T-0818).
    Effect::new(move |_| {
        if let Some(name) = author.with(|a| a.as_ref().map(|a| a.name.clone())) {
            crate::ui::set_page_title(&name);
        }
    });
    // The author's full body of work (owned + unowned) from the known-works store.
    let works = RwSignal::new(Vec::<api::Work>::new());
    // Whether an author-scope watcher is active (acquire the whole catalog).
    let author_watched = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin_view = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");

    let load = move || {
        let id = params.read().get("id").unwrap_or_default();
        if id.is_empty() {
            return;
        }
        // Read in the effect body, not the async block — see the library page
        // above. `/watchers` is admin-only, so gate on a *known* admin: an
        // unresolved role must fetch nothing (SKADI-T-0639).
        let is_admin = role_signal.and_then(|r| r.get()).as_deref() == Some("admin");
        spawn_local(async move {
            let mut author_asin = None;
            match api::get_author(&id).await {
                Ok(a) => {
                    author_asin = a.asin.clone();
                    author.set(Some(a));
                    error.set(None);
                }
                Err(e) => error.set(Some(e.to_string())),
            }
            if let Ok(b) = api::list_books(None, Some(&id)).await {
                books.set(b);
            }
            // Body of work + author watch state both key off the author's ASIN.
            if let Some(asin) = author_asin {
                if let Ok(w) = api::list_works_by_author(&asin).await {
                    works.set(w);
                }
                let watched = if is_admin {
                    api::list_watchers()
                        .await
                        .map(|ws| ws.iter().any(|w| w.scope == "author" && w.key == asin))
                        .unwrap_or(false)
                } else {
                    false
                };
                author_watched.set(watched);
            } else {
                works.set(Vec::new());
                author_watched.set(false);
            }
        });
    };
    Effect::new(move |_| load());

    let nav = use_navigate();

    let body = move || {
        let Some(a) = author.get() else {
            return view! { <Loading/> }.into_any();
        };
        let monitored = a.monitored;
        let description = a.description.clone().filter(|d| !d.is_empty());
        let image = a.image_url.clone().filter(|u| !u.is_empty());
        // Read here rather than in a closure further down: this whole body is a
        // reactive closure, so reading the role at this level re-renders it when
        // `/me` answers, and the handlers below (created fresh on each run) can
        // then be consumed by a plain `if`.
        let show_actions = is_admin_view();

        // Watch-author toggle (author-scope watcher): acquire the whole catalog's
        // unowned works. Only when we know the author's ASIN.
        let watch_btn = a.asin.clone().map(|asin| {
            let watched = author_watched.get();
            let txt = if watched {
                "Watching author"
            } else {
                "Watch author"
            };
            let toggle_watch = move |()| {
                let asin = asin.clone();
                busy.set(true);
                spawn_local(async move {
                    let _ = if watched {
                        api::clear_watcher("author", &asin).await
                    } else {
                        api::set_watcher("author", &asin).await
                    };
                    busy.set(false);
                    load();
                });
            };
            view! {
                <Button variant=if watched { "light" } else { "default" } size="xs"
                    attr:aria-pressed=if watched { "true" } else { "false" }
                    disabled=busy on_click=Callback::new(toggle_watch)>
                    {txt}
                </Button>
            }
        });

        let mon_id = a.id.clone();
        let toggle_monitor = move |()| {
            let id = mon_id.clone();
            busy.set(true);
            spawn_local(async move {
                let _ = api::set_author_monitored(&id, !monitored).await;
                busy.set(false);
                load();
            });
        };
        let del_id = a.id.clone();
        let del_name = a.name.clone();
        let nav_del = nav.clone();
        let on_delete = move |()| {
            let body = format!("Delete \"{del_name}\"? (library entry only — no files removed)");
            let id = del_id.clone();
            let nav = nav_del.clone();
            spawn_local(async move {
                if !confirm(ConfirmSpec::destructive("Delete the author?", body)).await {
                    return;
                }
                busy.set(true);
                let _ = api::delete_author(&id).await;
                busy.set(false);
                nav("/audiobooks", Default::default());
            });
        };

        view! {
            <div class="detail">
                <div class="detail-body">
                    {match image {
                        Some(src) => view! { <img class="detail-poster" src=src alt=a.name.clone()/> }.into_any(),
                        None => view! { <div class="detail-poster poster-ph">{a.name.clone()}</div> }.into_any(),
                    }}
                    <div class="detail-info">
                        <h2>{a.name.clone()}</h2>
                        // Watch, Monitor and Delete are all writes to
                        // `/authors/{id}` or `/watchers`, which no non-admin may
                        // make. They were rendered for every role, so a
                        // read-only member was shown a **Delete** button that
                        // silently 403'd on click (SKADI-T-0639). The sweep
                        // records 403s from page loads, not clicks, so it could
                        // not have caught these.
                        {show_actions.then(|| view! {
                            <div class="card-actions">
                                {watch_btn}
                                <Button variant="default" size="xs" disabled=busy
                                    on_click=Callback::new(toggle_monitor)>
                                    {if monitored { "Unmonitor" } else { "Monitor" }}
                                </Button>
                                <Button variant="default" size="xs" bad=true disabled=busy
                                    on_click=Callback::new(on_delete)>"Delete"</Button>
                            </div>
                        })}
                        {description.map(|d| clean_overview(&d)
                            .into_iter()
                            .map(|p| view! { <p class="overview">{p}</p> })
                            .collect_view())}
                    </div>
                </div>
                <section class="provider-section">
                    <div class="section-head">
                        <div>
                            <h3>"Body of work"</h3>
                            <p class="muted">
                                "Every known title from this author's catalog — owned + missing.
                                 Watch the author above to acquire them all, or watch/add titles one
                                 at a time below."
                            </p>
                        </div>
                    </div>
                    {move || (works.get().is_empty() && !books.get().is_empty()).then(|| view! {
                        <p class="muted">"Cataloguing this author's works… check back shortly."</p>
                    })}
                    {move || (works.get().is_empty() && books.get().is_empty()).then(|| view! {
                        <Empty message="No works catalogued for this author yet."/>
                    })}
                    <div class="work-list">
                        {move || works.get().into_iter().map(|w| work_row(w, load)).collect_view()}
                    </div>
                </section>
            </div>
        }
        .into_any()
    };

    view! {
        <PageHeader title="Author" back_href="/audiobooks" back_label="Audiobooks"
            class:page-header=true/>
        {move || error.get().map(|e| view! { <Alert color=token::BAD>{e}</Alert> })}
        {body}
    }
}

/// The built-in audiobook quality ladder, best first (split out of
/// [`AudiobooksConfigPage`] so a DOM test can render it with rows,
/// SKADI-T-0697). The page shows a skeleton until the ladder loads. Each cell carries a `data-label`, which
/// the narrow-screen card layout prints beside the value.
#[component]
pub fn QualityLadderTable(tiers: Vec<api::AudiobookQuality>) -> impl IntoView {
    let rows = if tiers.is_empty() {
        view! { <tr><td colspan="4" class="muted">"No tiers."</td></tr> }.into_any()
    } else {
        let last = tiers.len().saturating_sub(1);
        tiers
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let tag = if i == 0 {
                    Some(view! { <Pill color=token::OK>"best"</Pill> }.into_any())
                } else if i == last {
                    Some(view! { <Pill color=token::MUTED>"fallback"</Pill> }.into_any())
                } else {
                    None
                };
                let bitrate = if row.kbps == 0 {
                    "VBR".to_string()
                } else {
                    format!("{} kbps", row.kbps)
                };
                view! {
                    <tr>
                        <td data-label="Tier"><strong>{row.name}</strong></td>
                        <td class="muted" data-label="Format">{row.format}</td>
                        <td class="muted" data-label="Bitrate">{bitrate}</td>
                        <td data-label="Rank">{tag}</td>
                    </tr>
                }
            })
            .collect_view()
            .into_any()
    };
    view! { <Table class:history-table=true><tbody>{rows}</tbody></Table> }
}

/// Audiobooks-domain configuration (SKADI-T-0142): audiobooks rank by a built-in,
/// format-first quality ladder (every M4B beats every MP3) rather than a tunable
/// movie-shaped profile, so this page *displays* that ladder read-only plus the
/// registered root folders, and only nags about enabling the domain when it's
/// actually off.
#[component]
pub fn AudiobooksConfigPage() -> impl IntoView {
    let ladder = RwSignal::new(Vec::<api::AudiobookQuality>::new());
    // The ladder's first load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    let fetch_ladder = move || {
        spawn_local(async move {
            if let Some(q) = load.settle(api::audiobook_quality().await) {
                let _ = ladder.try_set(q);
            }
        });
    };
    // `None` until `/domains` loads — so we don't flash the "disabled" banner.
    let enabled = RwSignal::new(None::<bool>);

    Effect::new(move |_| {
        fetch_ladder();
        spawn_local(async move {
            if let Ok(ds) = api::list_domains().await {
                enabled.set(Some(ds.iter().any(|d| d.kind == "audiobook" && d.enabled)));
            }
        });
    });

    view! {
        <crate::subnav::SubNav/>
        <PageHeader title="Audiobooks · Config" back_href="/audiobooks" back_label="Library"
            class:page-header=true/>

        {move || (enabled.get() == Some(false)).then(|| view! {
            <Alert color=token::BAD>
                "The audiobooks domain is disabled. Enable it under "
                <A href="/config">"Config → Domains"</A>" before acquiring."
            </Alert>
        })}

        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Quality ladder"</h3>
                    <p class="muted">
                        "Audiobooks rank by a built-in, format-first ladder — every M4B beats every
                         MP3. It's fixed (no per-profile tuning): the highest available tier wins,
                         down to the fallback."
                    </p>
                </div>
            </div>
            {load.status_n(SkeletonKind::Rows, Some(4), Callback::new(move |()| fetch_ladder()))}
            {move || load.is_loaded().then(|| view! { <QualityLadderTable tiers=ladder.get()/> })}
        </section>

        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Library"</h3>
                    <p class="muted">
                        "Books are hardlinked into the audiobook/ subfolder of the single library
                         root. See "<A href="/config">"Config → Library root"</A>"."
                    </p>
                </div>
            </div>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::{author_key, group_books_by_author};
    use crate::api::Book;

    fn book(id: &str, title: &str, author: &str, author_id: Option<&str>) -> Book {
        Book {
            id: id.to_string(),
            title: title.to_string(),
            authors: vec![author.to_string()],
            author_id: author_id.map(str::to_string),
            ..Book::default()
        }
    }

    /// `b` with the keys a current server emits for it (SKADI-T-0737).
    fn keyed(mut b: Book, title_key: &str, author_key: &str) -> Book {
        b.sort_title = Some(title_key.to_string());
        b.sort_authors = vec![author_key.to_string()];
        b
    }

    /// SKADI-T-0655: two linked authors with one display name are two rows,
    /// told apart by a hint; an unlinked book joins the one cluster of its
    /// name, and stays alone when there are two.
    #[test]
    fn author_groups_by_record_then_by_name() {
        let groups = group_books_by_author(vec![
            keyed(
                book("1", "The Stand", "Stephen King", Some("a1")),
                "stand",
                "king stephen",
            ),
            keyed(
                book("2", "Misery", "Stephen King", Some("a1")),
                "misery",
                "king stephen",
            ),
            keyed(
                book("3", "Prose and Cons", "Stephen King", Some("a2")),
                "prose and cons",
                "king stephen",
            ),
            keyed(
                book("4", "Carrie", "Stephen  King", None),
                "carrie",
                "king stephen",
            ),
            keyed(
                book("5", "Dune", "Frank Herbert", Some("h1")),
                "dune",
                "herbert frank",
            ),
            keyed(
                book("6", "Dune Messiah", "Frank Herbert", None),
                "dune messiah",
                "herbert frank",
            ),
            keyed(book("7", "Nameless", "", None), "nameless", ""),
        ]);
        let rows: Vec<(&str, &str, Vec<&str>, Option<&str>)> = groups
            .iter()
            .map(|g| {
                (
                    g.key.as_str(),
                    g.name.as_str(),
                    g.books.iter().map(|b| b.id.as_str()).collect(),
                    g.hint.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                // Herbert: the unlinked book folds into the one linked cluster.
                ("id:h1", "Frank Herbert", vec!["5", "6"], None),
                // King: two records, two rows; the unlinked book matches two
                // clusters, so it keeps its own row. All three carry a hint.
                ("id:a1", "Stephen King", vec!["2", "1"], Some("e.g. Misery")),
                (
                    "id:a2",
                    "Stephen King",
                    vec!["3"],
                    Some("e.g. Prose and Cons")
                ),
                (
                    "name:stephenking",
                    "Stephen  King",
                    vec!["4"],
                    Some("e.g. Carrie")
                ),
                // A collective credit keeps its own text as the key, so
                // "Unknown author" sorts after the surnames, as on main.
                ("name:unknownauthor", "Unknown author", vec!["7"], None),
            ]
        );
        assert_eq!(groups[1].author_id.as_deref(), Some("a1"));
        assert_eq!(groups[3].author_id, None);
    }

    /// Books within a cluster are in title order (SKADI-T-0648).
    #[test]
    fn author_group_books_in_title_order() {
        let groups = group_books_by_author(vec![
            keyed(
                book("1", "The Shining", "Stephen King", None),
                "shining",
                "king stephen",
            ),
            keyed(
                book("2", "Carrie", "Stephen King", None),
                "carrie",
                "king stephen",
            ),
            keyed(
                book("3", "A Misery", "Stephen King", None),
                "misery",
                "king stephen",
            ),
        ]);
        assert_eq!(groups.len(), 1);
        let titles: Vec<&str> = groups[0].books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["Carrie", "A Misery", "The Shining"]);
    }

    /// A book from an older server has no keys: it orders by the raw title.
    #[test]
    fn without_keys_books_order_by_raw_title() {
        let groups = group_books_by_author(vec![
            book("1", "The Shining", "Stephen King", None),
            book("2", "Carrie", "Stephen King", None),
        ]);
        let titles: Vec<&str> = groups[0].books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["Carrie", "The Shining"]);
    }

    /// The shared `name_key` vector (SKADI-T-0648 F4): asserted verbatim by
    /// the server (`skadi_audiobooks::discovery` tests) and the Android `core`
    /// `NameKeyTest`, so the three copies are tested to agree, not said to.
    #[test]
    fn author_key_shared_vector() {
        for (name, key) in [
            ("A.G. Riddle", "agriddle"),
            ("A. G. Riddle", "agriddle"),
            ("a g riddle", "agriddle"),
            ("Brandon  Sanderson", "brandonsanderson"),
            ("Ursula K. Le Guin", "ursulakleguin"),
            ("George R. R. Martin", "georgerrmartin"),
            ("Ann Leckie", "annleckie"),
            ("Anne Leckie", "anneleckie"),
            // Non-ASCII: dropped, not transliterated.
            ("İsmail Kadare", "smailkadare"),
            ("Émile Zola", "milezola"),
            ("Zoë Heller", "zoheller"),
            ("Йозеф К", ""),
            ("", ""),
            ("  ", ""),
        ] {
            assert_eq!(author_key(name), key, "{name}");
        }
    }
}
