//! Home: pick up where you left off (SKADI-T-0815, decision SKADI-A-0006).
//!
//! Three shelves, for every role: **Continue watching** (the films and the
//! episode of each show the member is part-way through), **Next episode**
//! (the next one on disk after an episode they finished), and **New this
//! week**. The first two read the member's own progress from the server, so
//! a play on the phone shows here. An admin gets one status line above the
//! shelves; it opens the full Overview, which is a page under Activity now.
//!
//! Audiobooks have no shelf: their place stays on the device (SKADI-T-0748).
//!
//! The rule for a show is the phone's (`HomeScreen.kt`): the latest play of
//! the show decides. Not finished: resume it. Finished: the first episode on
//! disk after it in broadcast order, specials left out. Taken off Home: the
//! show is not on Home until it is played again.

use std::collections::HashSet;

use aurora_leptos::components::{Empty, Menu, MenuItem, PageHeader};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api;
use crate::progress::{self, Progress};
use crate::ui::PosterImg;

/// The full Overview's address (the page that was Home).
pub const OVERVIEW_PATH: &str = "/overview";
/// Shows looked up for a next episode on one load of Home.
const NEXT_LOOKUPS: usize = 12;
/// Cards on the New shelf.
const NEW_CARDS: u32 = 20;
/// "This week", in milliseconds.
const WEEK_MS: f64 = 7.0 * 24.0 * 3_600_000.0;

/// One card of a progress shelf.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeCard {
    /// The progress key of the item the card plays.
    pub key: String,
    /// The key of the row "Remove from Home" hides. For a next episode it is
    /// the finished episode before it: with that row hidden the show is off
    /// Home.
    pub hide_key: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub poster_src: Option<String>,
    pub poster_url: Option<String>,
    /// The player, which resumes from the saved place.
    pub href: String,
    /// How much is played, 0 to 1. `None`: not started (a next episode), or
    /// the length is not known.
    pub fraction: Option<f64>,
    /// "42 min left".
    pub left: Option<String>,
    pub position_ms: i64,
    pub duration_ms: i64,
    /// What a report for this item carries.
    pub card: progress::Card,
}

/// Whether the file of an edition or an episode is in the library.
#[must_use]
pub fn on_disk(status: &serde_json::Value) -> bool {
    matches!(api::status_label(status).as_str(), "imported" | "cutoff")
}

/// The player page of a progress key. `None`: not a film's or an episode's.
#[must_use]
pub fn watch_href(key: &str) -> Option<String> {
    let mut parts = key.split(':');
    match (parts.next()?, parts.next()?, parts.next()?, parts.next()) {
        ("movie", id, edition, None) => Some(format!("/watch/movie/{id}/{edition}")),
        ("episode", series, episode, None) => Some(format!("/watch/tv/{series}/{episode}")),
        _ => None,
    }
}

/// "1 h 12 min left", "42 min left", "under a minute left". `None` with no
/// known length.
#[must_use]
pub fn time_left(position_ms: i64, duration_ms: i64) -> Option<String> {
    if duration_ms <= 0 {
        return None;
    }
    let min = (duration_ms - position_ms).max(0) / 60_000;
    Some(match (min / 60, min % 60) {
        (0, 0) => "under a minute left".into(),
        (0, m) => format!("{m} min left"),
        (h, 0) => format!("{h} h left"),
        (h, m) => format!("{h} h {m} min left"),
    })
}

/// The played part of an item, 0 to 1. `None` with no known length.
#[must_use]
pub fn fraction(position_ms: i64, duration_ms: i64) -> Option<f64> {
    (duration_ms > 0).then(|| (position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0))
}

/// The Continue watching shelf, the latest play first. `rows` are the
/// member's, as `GET /progress` gives them (the latest play first).
///
/// A film shows while it is part-way, not finished and not taken off Home. A
/// show gives one card at most: its latest play, when that is not finished.
/// A card needs its film or show in the library lists (which the server
/// cuts to what the member may see) and its file on disk.
#[must_use]
pub fn continue_cards(
    rows: &[Progress],
    movies: &[api::Movie],
    series: &[api::Series],
) -> Vec<HomeCard> {
    let mut shows = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        let latest_of_show = row.kind != "episode" || shows.insert(row.parent_id.as_str());
        if !latest_of_show || row.finished || row.hidden {
            continue;
        }
        let Some(href) = watch_href(&row.key) else {
            continue;
        };
        let (poster_src, poster_url, subtitle) = if row.kind == "episode" {
            let Some(s) = series.iter().find(|s| s.id == row.parent_id) else {
                continue;
            };
            let Some(ep) = s.episodes.iter().find(|e| e.id == row.item_id) else {
                continue;
            };
            if !on_disk(&ep.status) {
                continue;
            }
            let subtitle = row.subtitle.clone().or_else(|| {
                Some(progress::episode_subtitle(
                    ep.season,
                    ep.number,
                    ep.title.as_deref(),
                ))
            });
            (s.poster_src.clone(), s.poster_url.clone(), subtitle)
        } else {
            if row.position_ms <= 0 {
                continue;
            }
            let Some(m) = movies.iter().find(|m| m.id == row.parent_id) else {
                continue;
            };
            if !m
                .editions
                .iter()
                .any(|e| e.id == row.item_id && on_disk(&e.status))
            {
                continue;
            }
            (
                m.poster_src.clone(),
                m.poster_url.clone(),
                m.year.map(|y| y.to_string()),
            )
        };
        out.push(HomeCard {
            key: row.key.clone(),
            hide_key: row.key.clone(),
            title: row.title.clone(),
            subtitle: subtitle.clone(),
            poster_src,
            poster_url: poster_url.or_else(|| row.poster_url.clone()),
            href,
            fraction: fraction(row.position_ms, row.duration_ms),
            left: time_left(row.position_ms, row.duration_ms),
            position_ms: row.position_ms,
            duration_ms: row.duration_ms,
            card: progress::Card {
                title: row.title.clone(),
                subtitle: row.subtitle.clone(),
                poster_url: row.poster_url.clone(),
                season: row.season,
                number: row.number,
            },
        });
    }
    out
}

/// A show whose latest play is a finished episode: the next one is looked
/// for after it.
#[derive(Clone, Debug, PartialEq)]
pub struct NextFrom {
    pub series_id: String,
    /// The finished episode.
    pub episode_id: String,
    pub season: Option<i32>,
    pub number: Option<i32>,
    /// Its progress key.
    pub row_key: String,
}

/// The shows to look for a next episode in, the latest play first.
#[must_use]
pub fn next_from(rows: &[Progress]) -> Vec<NextFrom> {
    let mut shows = HashSet::new();
    rows.iter()
        .filter(|r| r.kind == "episode" && shows.insert(r.parent_id.as_str()))
        .filter(|r| r.finished && !r.hidden)
        .map(|r| NextFrom {
            series_id: r.parent_id.clone(),
            episode_id: r.item_id.clone(),
            season: r.season,
            number: r.number,
            row_key: r.key.clone(),
        })
        .collect()
}

/// The first episode on disk after (season, number), in broadcast order.
/// Specials (season 0) are left out: after S03E10 nobody wants S00E04.
#[must_use]
pub fn next_episode(episodes: &[api::Episode], season: u16, number: u16) -> Option<&api::Episode> {
    episodes
        .iter()
        .filter(|e| e.season > 0 && on_disk(&e.status))
        .filter(|e| (e.season, e.number) > (season, number))
        .min_by_key(|e| (e.season, e.number))
}

/// The Next episode card of a show, from its full record. `None`: nothing
/// on disk comes after the finished episode.
#[must_use]
pub fn next_card(from: &NextFrom, s: &api::Series) -> Option<HomeCard> {
    let done = s.episodes.iter().find(|e| e.id == from.episode_id);
    let season = from
        .season
        .and_then(|n| u16::try_from(n).ok())
        .or(done.map(|e| e.season))?;
    let number = from
        .number
        .and_then(|n| u16::try_from(n).ok())
        .or(done.map(|e| e.number))?;
    let ep = next_episode(&s.episodes, season, number)?;
    let subtitle = progress::episode_subtitle(ep.season, ep.number, ep.title.as_deref());
    Some(HomeCard {
        key: format!("episode:{}:{}", s.id, ep.id),
        hide_key: from.row_key.clone(),
        title: s.title.clone(),
        subtitle: Some(subtitle.clone()),
        poster_src: s.poster_src.clone(),
        poster_url: s.poster_url.clone(),
        href: format!("/watch/tv/{}/{}", s.id, ep.id),
        fraction: None,
        left: None,
        position_ms: 0,
        duration_ms: 0,
        card: progress::Card {
            title: s.title.clone(),
            subtitle: Some(subtitle),
            poster_url: s.poster_url.clone(),
            season: Some(i32::from(ep.season)),
            number: Some(i32::from(ep.number)),
        },
    })
}

/// The New shelf: its heading and its items, one per film, show or book.
/// With something imported in the last 7 days it is "New this week" and
/// holds those; else it is "Latest additions" and holds what there is.
#[must_use]
pub fn new_shelf(items: Vec<api::NewImport>, now_ms: f64) -> (&'static str, Vec<api::NewImport>) {
    let mut seen = HashSet::new();
    let items: Vec<api::NewImport> = items
        .into_iter()
        .filter(|n| seen.insert((n.kind.clone(), n.item_id.clone())))
        .collect();
    let week: Vec<api::NewImport> = items
        .iter()
        .filter(|n| {
            let at = js_sys::Date::parse(&n.at);
            !at.is_nan() && now_ms - at <= WEEK_MS
        })
        .cloned()
        .collect();
    if week.is_empty() {
        ("Latest additions", items)
    } else {
        ("New this week", week)
    }
}

/// The admin's status line: what is downloading and the room left on the
/// fullest library folder.
#[must_use]
pub fn status_text(downloads: &[api::Download], roots: &[api::RootFolder]) -> String {
    let active: Vec<&api::Download> = downloads
        .iter()
        .filter(|d| d.status == "downloading")
        .collect();
    let mut parts = vec![match active.len() {
        0 => "Nothing downloading".to_string(),
        n => format!("{n} downloading"),
    }];
    let speed: i64 = active
        .iter()
        .filter_map(|d| d.down_speed_bps)
        .filter(|b| *b > 0)
        .sum();
    if speed > 0 {
        parts.push(format!("{}/s", crate::movies::size_human(speed as u64)));
    }
    if let Some(free) = roots.iter().filter_map(|r| r.free_bytes).min() {
        parts.push(format!("{} free", crate::movies::size_human(free)));
    }
    parts.join(" · ")
}

/// What "Mark watched" sends for a card.
#[must_use]
pub fn watched_report(c: &HomeCard) -> progress::Report {
    progress::Report {
        position_ms: c.duration_ms.max(c.position_ms),
        duration_ms: c.duration_ms,
        finished: true,
        played_at: None,
        card: c.card.clone(),
    }
}

/// A shelf: a heading over one row of cards that scrolls sideways inside
/// itself.
#[component]
fn Shelf(
    title: &'static str,
    #[prop(optional)] more: Option<(&'static str, &'static str)>,
    children: Children,
) -> impl IntoView {
    view! {
        <section class="home-shelf">
            <div class="home-shelf-head">
                <h3>{title}</h3>
                {more.map(|(href, label)| view! {
                    <A href=href attr:class="home-shelf-more">{label}</A>
                })}
            </div>
            <div class="home-row" role="list" aria-label=title>{children()}</div>
        </section>
    }
}

/// The poster, the title and the lines under it. Shared by every shelf.
fn card_face(
    title: String,
    subtitle: Option<String>,
    left: Option<String>,
    fraction: Option<f64>,
    src: Option<String>,
    fallback: Option<String>,
) -> impl IntoView {
    let (src, fallback) = crate::ui::poster_sources(
        src.as_deref(),
        fallback.map(|u| crate::movies::tmdb_img(&u, "w342")),
    );
    view! {
        <div class="poster-img">
            <PosterImg src=src fallback=fallback alt=title.clone()/>
            {fraction.map(|f| view! {
                <span class="home-bar" aria-hidden="true">
                    <span style=format!("width:{:.1}%", f * 100.0)></span>
                </span>
            })}
        </div>
        <span class="home-card-title">{title}</span>
        {subtitle.map(|s| view! { <span class="home-card-sub muted">{s}</span> })}
        {left.map(|l| view! { <span class="home-card-left mono">{l}</span> })}
    }
}

#[component]
pub fn HomePage() -> impl IntoView {
    let continuing = RwSignal::new(Vec::<HomeCard>::new());
    let next = RwSignal::new(Vec::<HomeCard>::new());
    let news = RwSignal::new(Vec::<api::NewImport>::new());
    let domains = RwSignal::new(Vec::<api::Domain>::new());
    let downloads = RwSignal::new(Vec::<api::Download>::new());
    let roots = RwSignal::new(Vec::<api::RootFolder>::new());
    // `true` when the progress shelves hold what the server said.
    let loaded = RwSignal::new(false);
    let error = RwSignal::new(None::<&'static str>);

    let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin = move || role.and_then(|r| r.get()).as_deref() == Some("admin");

    let load = move || {
        spawn_local(async move {
            let rows = progress::sync_down().await;
            if rows.is_none() {
                error.try_set(Some("Could not read your progress. Is the server up?"));
            }
            let rows = rows.unwrap_or_default();
            let movies = match crate::library_store::movies() {
                Some(m) => m,
                None => api::list_movies().await.unwrap_or_default(),
            };
            let series = match crate::library_store::series() {
                Some(s) => s,
                None => api::list_series().await.unwrap_or_default(),
            };
            continuing.try_set(continue_cards(&rows, &movies, &series));
            // The titles of the episodes are in the full record of a show,
            // not in the list. A show not in the list is one the member may
            // not see: no request for it.
            let mut cards = Vec::new();
            for from in next_from(&rows)
                .into_iter()
                .filter(|f| series.iter().any(|s| s.id == f.series_id))
                .take(NEXT_LOOKUPS)
            {
                if let Ok(s) = api::get_series(&from.series_id).await
                    && let Some(card) = next_card(&from, &s)
                {
                    cards.push(card);
                }
            }
            next.try_set(cards);
            loaded.try_set(true);
        });
    };
    load();

    spawn_local(async move {
        if let Ok(page) = api::new_imports(None, None, NEW_CARDS).await {
            news.try_set(page.items);
        }
    });
    spawn_local(async move {
        if let Ok(d) = api::list_domains().await {
            domains.try_set(d);
        }
    });
    // The admin's line. The effect runs again when `/me` answers; no other
    // role asks for what it would be refused (SKADI-T-0639).
    Effect::new(move |_| {
        if !is_admin() {
            return;
        }
        spawn_local(async move {
            if let Ok(d) = api::list_downloads().await {
                downloads.try_set(d);
            }
        });
        spawn_local(async move {
            if let Ok(r) = api::root_folders().await {
                roots.try_set(r);
            }
        });
    });

    let mark_watched = move |c: HomeCard| {
        spawn_local(async move {
            if api::report_progress(&c.key, &watched_report(&c))
                .await
                .is_ok()
            {
                crate::watch::forget_position(&c.key);
                error.try_set(None);
                load();
            } else {
                error.try_set(Some("Could not mark it watched. Try again."));
            }
        });
    };
    let remove = move |c: HomeCard| {
        spawn_local(async move {
            if api::remove_progress(&c.hide_key).await.is_ok() {
                crate::watch::forget_position(&c.hide_key);
                error.try_set(None);
                load();
            } else {
                error.try_set(Some("Could not remove it from Home. Try again."));
            }
        });
    };

    let progress_card = move |c: HomeCard, verb: &'static str| {
        let label = match &c.subtitle {
            Some(s) => format!("{verb} {}, {s}", c.title),
            None => format!("{verb} {}", c.title),
        };
        let more = format!("More for {}", c.title);
        let face = card_face(
            c.title.clone(),
            c.subtitle.clone(),
            c.left.clone(),
            c.fraction,
            c.poster_src.clone(),
            c.poster_url.clone(),
        );
        let card = StoredValue::new(c.clone());
        view! {
            <div class="home-card" role="listitem">
                <A href=c.href.clone() attr:class="home-card-link" attr:aria-label=label>{face}</A>
                <Menu aria_label=more align="end" trigger_class="home-card-more"
                    trigger=Box::new(|| view! { <span aria-hidden="true">"⋯"</span> }.into_any())>
                    <MenuItem on_click=Callback::new(move |()| mark_watched(card.get_value()))>
                        "Mark watched"
                    </MenuItem>
                    <MenuItem on_click=Callback::new(move |()| remove(card.get_value()))>
                        "Remove from Home"
                    </MenuItem>
                </Menu>
            </div>
        }
    };

    let continue_shelf = move || {
        let cards = continuing.get();
        (!cards.is_empty()).then(|| {
            view! {
                <Shelf title="Continue watching">
                    {cards.into_iter().map(|c| progress_card(c, "Resume")).collect_view()}
                </Shelf>
            }
        })
    };
    let next_shelf = move || {
        let cards = next.get();
        (!cards.is_empty()).then(|| {
            view! {
                <Shelf title="Next episode">
                    {cards.into_iter().map(|c| progress_card(c, "Play")).collect_view()}
                </Shelf>
            }
        })
    };
    let new_shelf_view = move || {
        let (title, items) = new_shelf(news.get(), js_sys::Date::now());
        (!items.is_empty()).then(|| {
            let cards = items
                .into_iter()
                .map(|n| {
                    let href = crate::new_imports::item_href(&n);
                    let sub = Some(crate::new_imports::subtitle(&n)).filter(|s| !s.is_empty());
                    let face = card_face(n.title.clone(), sub, None, None, None, n.poster_url);
                    view! {
                        <div class="home-card" role="listitem">
                            <A href=href attr:class="home-card-link">{face}</A>
                        </div>
                    }
                })
                .collect_view();
            view! { <Shelf title=title more=("/new", "See all")>{cards}</Shelf> }
        })
    };

    // Nothing in progress: say so, and point to the libraries that are on.
    let nothing = move || {
        (loaded.get() && continuing.get().is_empty() && next.get().is_empty()).then(|| {
            let libraries = domains
                .get()
                .into_iter()
                .filter(|d| d.enabled)
                .filter_map(|d| match d.kind.as_str() {
                    "movie" => Some(("/movies", "Movies")),
                    "series" => Some(("/tv", "TV")),
                    _ => None,
                })
                .map(
                    |(href, label)| view! { <A href=href attr:class="home-empty-link">{label}</A> },
                )
                .collect_view();
            view! {
                <div class="home-empty">
                    <Empty message="Nothing in progress. What you start watching shows here."/>
                    <p class="home-empty-links">{libraries}</p>
                </div>
            }
        })
    };

    view! {
        <PageHeader title="Home" class:page-header=true/>
        {move || is_admin().then(|| view! {
            <A href=OVERVIEW_PATH attr:class="home-status">
                <span class="home-status-text mono">
                    {move || status_text(&downloads.get(), &roots.get())}
                </span>
                <span class="home-status-open">"Overview"</span>
            </A>
        })}
        {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        {continue_shelf}
        {next_shelf}
        {nothing}
        {new_shelf_view}
    }
}
