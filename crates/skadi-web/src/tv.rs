//! Television domain view (SKADI-T-0275): the series library wall + a per-series
//! detail page with season/episode rows and monitor toggles.
//!
//! Lists from `GET /series`; the detail page reads `GET /series/{id}` (with
//! seasons + episodes) and toggles monitoring per series / season / episode.
//! Adding a series lives in the unified `/add` flow.

use aurora_leptos::components::{Alert, Button, Empty, Pill};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_params_map, use_query_map};

use crate::api;
use crate::confirm::{ConfirmSpec, confirm};
use crate::library_select::{
    BulkBar, Selection, apply_report, tile_check, tile_checked, tile_class, tile_role,
};
use crate::library_toolbar::{
    LibCounts, LibraryToolbar, TV_SORT_STORAGE, VIDEO_SORT_KEYS, chip_matches, sort_items,
    stored_sort,
};
use crate::loading::{ListLoad, SkeletonKind};
use crate::movies::{DiagnosticsPanel, HistoryPanel, ReleasesPanel, status_class, tmdb_img};
use crate::ui::{LevelDot, PosterImg, tone};

/// The series wall's status chips; a series with every episode is "Complete".
pub const TV_CHIPS: &[(&str, &str)] = &[
    ("all", "All"),
    ("owned", "Complete"),
    ("wanted", "Wanted"),
    ("downloading", "Downloading"),
];

/// Library-wall status for a series: `downloading` (any episode mid-acquisition),
/// `owned` (episodes present + all imported/cutoff), else `wanted`.
pub fn series_lib_status(s: &api::Series) -> &'static str {
    // Activity anywhere (specials included) still reads "downloading".
    if s.episodes.iter().any(|e| {
        matches!(
            api::status_label(&e.status).as_str(),
            "searching" | "snatched" | "downloading"
        )
    }) {
        return "downloading";
    }
    // Specials (season 0) don't count against completeness: a show with every
    // regular episode collected is owned, even with bonus specials missing —
    // same philosophy as import extras (SKADI-T-0329). A specials-only show is
    // judged by its specials.
    let regular: Vec<&api::Episode> = s.episodes.iter().filter(|e| e.season != 0).collect();
    let pool: Vec<&api::Episode> = if regular.is_empty() {
        s.episodes.iter().collect()
    } else {
        regular
    };
    let all_owned = !pool.is_empty()
        && pool.iter().all(|e| {
            let l = api::status_label(&e.status);
            l == "imported" || l == "cutoff"
        });
    if all_owned { "owned" } else { "wanted" }
}

#[component]
pub fn TvPage() -> impl IntoView {
    let series = RwSignal::new(Vec::<api::Series>::new());
    // First load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    // The address holds the wall's state (SKADI-T-0819): each of these
    // starts from its query parameter and is written back on a change.
    use crate::library_url as url;
    let lib_filter = RwSignal::new(url::pick(
        url::param(url::STATUS).as_deref(),
        TV_CHIPS.iter().map(|(k, _)| *k),
        "all",
    ));
    let lib_text = RwSignal::new(url::param(url::TEXT).unwrap_or_default());
    // Sort (SKADI-T-0695), remembered across reloads. The address wins.
    let sort = stored_sort(TV_SORT_STORAGE, VIDEO_SORT_KEYS);
    if let Some(s) = url::param(url::SORT)
        .and_then(|s| crate::library_toolbar::SortState::decode(&s, VIDEO_SORT_KEYS))
    {
        sort.set(s);
    }
    // Genre facet (SKADI-T-0605): one chip per genre the loaded items carry,
    // most common first; empty until the server has refreshed metadata.
    let genre_filter = RwSignal::new(url::param(url::GENRE));
    url::sync(move || {
        url::wall_pairs(
            lib_filter.get(),
            genre_filter.get(),
            lib_text.get(),
            sort.get(),
            "none",
        )
    });
    url::track_scroll();
    url::restore_scroll(move || series.with(|s| !s.is_empty()));
    // Import and the settings gear are operator surfaces, and were offered to
    // every role — the per-role sweep walks the nav strips and never saw these
    // in-page links (SKADI-T-0639). Gate on a *known* admin so an unresolved
    // role offers nothing.
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");

    // Kept list first, then revalidate (SKADI-T-0808, see the films page).
    if let Some(s) = crate::library_store::series() {
        series.set(s);
        load.done();
    }
    let fetch = move || {
        spawn_local(async move {
            if let Some(Some(s)) = load.settle(crate::library_store::refresh_series().await) {
                let _ = series.try_set(s);
            }
        });
    };
    Effect::new(move |_| fetch());

    let counts =
        Signal::derive(move || series.with(|ss| LibCounts::of(ss.iter().map(series_lib_status))));
    // Multi-select + bulk bar (SKADI-T-0696), admin only.
    let sel = Selection::new();
    // The wall as shown: filtered, then sorted; tiles and "select all" share it.
    let shown_series = move || {
        let f = lib_filter.get();
        let q = lib_text.get().to_lowercase();
        let mut shown: Vec<api::Series> = series
            .get()
            .into_iter()
            .filter(|s| chip_matches(f, series_lib_status(s)))
            .filter(|s| q.is_empty() || s.title.to_lowercase().contains(&q))
            .filter(|s| {
                genre_filter
                    .get()
                    .is_none_or(|g| s.genres.iter().any(|x| x == &g))
            })
            .collect();
        sort_items(&mut shown, sort.get());
        shown
    };
    let tiles = move || {
        shown_series()
            .into_iter()
            .map(|s| series_tile(s, Some(sel)))
            .collect_view()
    };
    let visible_ids =
        Signal::derive(move || shown_series().into_iter().map(|s| s.id).collect::<Vec<_>>());
    let on_bulk_done = Callback::new(
        move |(action, report): (api::BulkAction, api::BulkReport)| {
            series.update(|ss| apply_report(ss, action, &report));
        },
    );
    // The genres the wall's items carry, for the toolbar's Genre menu.
    let genres = Signal::derive(move || {
        series.with(|all| crate::genre_counts(all.iter().map(|s| s.genres.as_slice())))
    });

    view! {
        <section class="library">
            <div class="lib-head">
                <div class="lib-title">
                    <span class="lib-accent gold"></span>
                    <h2>"TV"</h2>
                </div>
                <div class="lib-head-right">
                    {move || is_admin().then(|| view! {
                        <Button variant="default" size="xs" href="/tv/import"
                            title="Import an existing TV library">"Import"</Button>
                    })}
                </div>
            </div>
            <LibraryToolbar
                chips=TV_CHIPS
                filter=lib_filter
                counts=counts
                text=lib_text
                placeholder="⌕ Filter series…"
                sort=sort
                sort_keys=VIDEO_SORT_KEYS
                storage_key=TV_SORT_STORAGE
                genres=genres
                genre=genre_filter
                select=sel
                can_select=Signal::derive(is_admin)
                // Reactive inside: the slot renders once, and the role resolves later.
                bulk=move || view! { {move || is_admin().then(|| view! {
                    <BulkBar
                        sel=sel
                        visible=visible_ids
                        collection="series"
                        noun=crate::library_select::SERIES
                        on_done=on_bulk_done
                    />
                })} }
            />
            {load.status(SkeletonKind::Posters, Callback::new(move |()| fetch()))}
            {move || (load.is_loaded() && series.get().is_empty()).then(|| view! {
                <Empty message="No series yet." hint="Add one with + Add media."/>
            })}
            <div class="poster-grid">{tiles}</div>
        </section>
    }
}

/// One poster tile in the series wall; click navigates to the detail page, or
/// toggles the tile in select mode (SKADI-T-0696).
fn series_tile(s: api::Series, sel: Option<Selection>) -> AnyView {
    let id = s.id.clone();
    // A real link (SKADI-T-0818): the browser opens it in a new tab, shows
    // its address and copies it. The router takes a plain click. In select
    // mode the click toggles the tile and does not navigate.
    let href = format!("/tv/{id}");
    let nav = use_navigate();
    let toggle_if_selecting = move || match sel {
        Some(x) if x.mode.get_untracked() => {
            x.toggle(&id);
            true
        }
        _ => false,
    };
    let space_href = href.clone();
    let click_href = href.clone();
    // On the way back from its page, this tile's poster is the one the
    // page's poster shrinks into (SKADI-T-0826).
    let last_opened = crate::library_url::is_last_opened(&href);
    let base = if s.monitored {
        "poster-tile"
    } else {
        "poster-tile unmonitored"
    };
    let class = tile_class(base, sel, s.id.clone());
    let check = tile_check(sel, s.id.clone());
    let year = s.year.map(|y| y.to_string()).unwrap_or_default();
    let status = series_lib_status(&s);
    let dot = match status {
        "owned" => "owned",
        "downloading" => "dl",
        _ => "wanted",
    };
    let wanted = status == "wanted";
    // Skadi's poster first, the provider's as the fallback (SKADI-T-0809).
    let (poster_src, poster_fallback) = crate::ui::poster_sources(
        s.poster_src.as_deref(),
        s.poster_url.as_deref().map(|u| tmdb_img(u, "w342")),
    );
    let title = s.title.clone();
    let label = if year.is_empty() {
        title.clone()
    } else {
        format!("{title} ({year})")
    };
    let tile_id = s.id.clone();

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
            <div class="poster-img" class:vt-poster=last_opened>
                <PosterImg src=poster_src fallback=poster_fallback alt=title.clone()/>
                {check}
                {(status != "owned")
                    .then(|| view! { <LevelDot level=dot class="status-dot" size=11/> })}
                {wanted.then(|| view! { <div class="tile-wanted"><span>"+"</span></div> })}
            </div>
            <div class="tile-scrim">
                    <span class="tile-title">{title}</span>
                    <span class="tile-sub mono">{year}</span>
            </div>
        </a>
    }
    .into_any()
}

/// Series detail page: hero + overview, the per-season episode list with monitor
/// toggles, and series-level monitor / delete actions.
#[component]
pub fn SeriesDetailPage() -> impl IntoView {
    let params = use_params_map();
    // The series as the kept list has it (its summary), so the page's head
    // is drawn at once and its poster is there for the tile's poster to grow
    // into (SKADI-T-0826). The load below then reads the series itself.
    let kept = params.get_untracked().get("id").and_then(|id| {
        crate::library_store::series()?
            .into_iter()
            .find(|s| s.id == id)
    });
    let series = RwSignal::new(kept);
    // The tab on show, kept outside the body: the body is rebuilt when the
    // series changes (SKADI-T-0821).
    let tab = crate::detail::tab_state();
    // The show's name in the browser tab (SKADI-T-0818).
    Effect::new(move |_| {
        if let Some(title) = series.with(|s| s.as_ref().map(|s| s.title.clone())) {
            crate::ui::set_page_title(&title);
        }
    });
    // Which seasons and episode histories are open. Held HERE, not inside the
    // season/episode blocks: those are rebuilt whenever the series reloads
    // after an action, and a signal created inside them was reset with them —
    // every open season snapped shut on the next acquire or monitor toggle.
    let open_seasons = RwSignal::new(std::collections::HashSet::<u16>::new());
    let open_episodes = RwSignal::new(std::collections::HashSet::<String>::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let alive = RwSignal::new(true);
    // `?season=N` opens that season: a new-imports row for an episode lands
    // on it (SKADI-T-0745).
    let query = use_query_map();
    Effect::new(move |_| {
        if let Some(n) = query
            .read()
            .get("season")
            .and_then(|v| v.parse::<u16>().ok())
        {
            open_seasons.update(|o| {
                o.insert(n);
            });
        }
    });

    let load = move || {
        let id = params.read().get("id").unwrap_or_default();
        if id.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::get_series(&id).await {
                Ok(s) => {
                    series.set(Some(s));
                    error.set(None);
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        });
    };

    Effect::new(move |_| {
        spawn_local(async move {
            // Only re-render on a changed payload (SKADI-T-0596): an unchanged tick
            // must not rebuild the episode rows and wipe an open release search.
            let mut last: Option<String> = None;
            loop {
                let id = params.get_untracked().get("id").unwrap_or_default();
                // try_set + break: survives navigating away mid-fetch
                // (disposed-signal panic, SKADI-T-0331 verification).
                if !id.is_empty()
                    && let Ok(Some(s)) = api::get_series_if_changed(&id, &mut last).await
                    && series.try_set(Some(s)).is_some()
                {
                    break;
                }
                gloo_timers::future::TimeoutFuture::new(4000).await;
                if !alive.try_get_untracked().unwrap_or(false) {
                    break;
                }
            }
        });
    });
    on_cleanup(move || alive.set(false));

    let nav = use_navigate();
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);

    let body = move || {
        let Some(s) = series.get() else {
            return view! { <crate::detail::DetailSkeleton/> }.into_any();
        };
        // Each control only for a role that may make its call, read in the
        // reactive body (SKADI-T-0639), as on the movie page.
        let role = role_ctx.and_then(|r| r.get());
        let item = format!("/series/{}", s.id);
        let may_monitor = crate::surface::offered(role.as_deref(), "PATCH", &item);
        let may_delete = crate::surface::offered(role.as_deref(), "DELETE", &item);
        let sid = s.id.clone();
        let monitored = s.monitored;
        let overview = s.overview.clone().filter(|o| !o.is_empty());
        let genres = Some(s.genres.join(", ")).filter(|g| !g.is_empty());
        let rating = s.content_rating.clone().filter(|r| !r.is_empty());
        let network = s.network.clone().filter(|n| !n.is_empty());
        let status = s.status.clone().filter(|n| !n.is_empty());
        let poster = s
            .poster_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| tmdb_img(u, "w500"));
        // Faded banner behind the hero: a wide backdrop when we have one, else the
        // poster as a fallback (same pattern as the movie detail page).
        let backdrop = s
            .backdrop_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| tmdb_img(u, "w780"))
            .or_else(|| poster.clone());

        let mon_id = sid.clone();
        let toggle_monitor = move |_| {
            let id = mon_id.clone();
            busy.set(true);
            spawn_local(async move {
                let _ = api::set_series_monitored(&id, !monitored).await;
                busy.set(false);
                load();
            });
        };
        let del_id = sid.clone();
        let del_title = s.title.clone();
        let nav_del = nav.clone();
        let on_delete = move |_| {
            let body =
                format!("Delete \"{del_title}\" and its files from disk? This can't be undone.");
            let id = del_id.clone();
            let nav = nav_del.clone();
            spawn_local(async move {
                if !confirm(ConfirmSpec::destructive("Delete the series?", body)).await {
                    return;
                }
                busy.set(true);
                let _ = api::delete_series(&id, true).await;
                busy.set(false);
                nav("/tv", Default::default());
            });
        };

        // Season blocks, ascending; specials (0) last.
        let mut seasons = s.seasons.clone();
        seasons.sort_by_key(|sea| {
            if sea.number == 0 {
                u16::MAX
            } else {
                sea.number
            }
        });
        let season_blocks = seasons
            .into_iter()
            .map(|sea| {
                season_block(
                    &s,
                    role.as_deref(),
                    sea,
                    Callback::new(move |()| load()),
                    open_seasons,
                    open_episodes,
                )
            })
            .collect_view();

        // Series-wide progress (fast overview): REGULAR episodes collected /
        // total — specials don't count against completeness (SKADI-T-0329);
        // the Specials season block below still shows its own numbers.
        let total_eps = s.episodes.iter().filter(|e| e.season != 0).count();
        let collected_eps = s
            .episodes
            .iter()
            .filter(|e| e.season != 0 && is_collected(&e.status))
            .count();
        let series_complete = total_eps > 0 && collected_eps == total_eps;
        let progress_cls = if series_complete {
            "series-progress mono ok"
        } else {
            "series-progress mono"
        };

        // The page's primary action (SKADI-T-0821): the episode this browser
        // holds a place in, else the first episode on disk in broadcast order.
        let mut on_disk: Vec<&api::Episode> = s
            .episodes
            .iter()
            .filter(|e| {
                e.season != 0
                    && matches!(api::status_label(&e.status).as_str(), "imported" | "cutoff")
            })
            .collect();
        on_disk.sort_by_key(|e| (e.season, e.number));
        let saved = |e: &api::Episode| {
            crate::watch::resume_at(
                crate::watch::saved_position(&format!("episode:{sid}:{}", e.id)),
                0.0,
            )
        };
        let play = on_disk
            .iter()
            .find_map(|e| saved(e).map(|at| (*e, Some(at))))
            .or_else(|| on_disk.first().map(|e| (*e, None)))
            .map(|(e, at)| {
                let code = crate::watch::episode_code(e.season, e.number);
                let label = match at {
                    Some(at) => format!("▶ Resume {code} at {}", crate::detail::clock(at)),
                    None => format!("▶ Play {code}"),
                };
                (format!("/watch/tv/{sid}/{}", e.id), label)
            });

        let may_manage = may_monitor || may_delete;
        let meta = crate::detail::meta_line([
            s.year.map(|y| y.to_string()),
            rating,
            network,
            status,
            genres,
        ]);
        let tabs = crate::detail::tab_list(None, false, may_manage);
        crate::detail::settle_tab(tab, &tabs, role.is_some());
        let shown = {
            let tabs = tabs.clone();
            Signal::derive(move || crate::detail::shown_tab(&tab.get(), &tabs))
        };
        let no_hero = backdrop.is_none();
        view! {
            <>
                <div class="page-head">
                    // A real link (movies/audiobooks parity) — the old
                    // programmatic-nav <button> didn't navigate (SKADI-T-0329).
                    <Button variant="subtle" size="xs" href="/tv"
                        on:click=move |ev| {
                            // Back in history when a tile of the wall opened
                            // this page (SKADI-T-0819).
                            crate::library_url::back_to_wall(&ev, "/tv");
                        }>"← Library"</Button>
                </div>
                <div class="detail" class:no-hero=no_hero>
                    {backdrop.map(|src| view! {
                        <div class="detail-hero" style=format!("background-image:url('{src}')")></div>
                    })}
                    <div class="detail-body">
                        {match poster {
                            Some(src) => view! { <img class="detail-poster" src=src alt=""/> }.into_any(),
                            None => view! { <div class="detail-poster poster-ph">{s.title.clone()}</div> }.into_any(),
                        }}
                        <div class="detail-info">
                            <h2>{s.title.clone()}</h2>
                            <p class="detail-meta">
                                {meta}
                                <span class=progress_cls>
                                    {format!(" · {collected_eps}/{total_eps} collected")}
                                </span>
                            </p>
                            <div class="detail-actions">
                                {match play {
                                    Some((href, label)) => view! {
                                        <Button href=href class:detail-primary=true>{label}</Button>
                                    }.into_any(),
                                    None => view! {
                                        <span class="detail-state muted">"No episode on disk yet."</span>
                                    }.into_any(),
                                }}
                            </div>
                            <crate::detail::DetailTabs tabs=tabs value=tab/>
                            <crate::detail::DetailPanel tab=crate::detail::ABOUT label="About" shown=shown>
                                {overview.map(|o| view! { <p class="overview">{o}</p> })}
                                <div class="card-editions">{season_blocks}</div>
                            </crate::detail::DetailPanel>
                            {may_manage.then(|| view! {
                                <crate::detail::DetailPanel tab=crate::detail::MANAGE label="Manage" shown=shown>
                                    <div class="card-actions">
                                        {may_monitor.then(|| view! {
                                            <Button variant="default" size="xs" disabled=busy
                                                on_click=Callback::new(toggle_monitor)>
                                                {if monitored { "Unmonitor series" } else { "Monitor series" }}
                                            </Button>
                                        })}
                                        <crate::import_lists::ExcludeFromListsButton exclusion=crate::import_lists::exclusion_for(
                                            "series", "tvdb", s.external_ids.tvdb.map(|t| t.to_string()), &s.title)/>
                                        <crate::library_details::AddAudioTrackButton kind="series" parent=s.id.to_string()/>
                                        {may_delete.then(|| view! {
                                            <Button variant="default" size="xs" bad=true disabled=busy
                                                on_click=Callback::new(on_delete)>"Delete"</Button>
                                        })}
                                    </div>
                                </crate::detail::DetailPanel>
                            })}
                        </div>
                    </div>
                </div>
            </>
        }
        .into_any()
    };

    view! {
        <>
            {move || error.get().map(|e| view! { <Alert color=token::BAD>"Error: " {e}</Alert> })}
            {body}
        </>
    }
}

/// Whether an episode is **collected** (its file is in the library) — i.e. its
/// acquisition status is `Imported`. Used for the per-season / series progress.
pub fn is_collected(status: &serde_json::Value) -> bool {
    api::status_label(status) == "imported"
}

/// One season's block: a **collapsible** header showing `collected/total` + a
/// monitor toggle, over its episode rows. Long shows stay scannable — a fully
/// collected season starts collapsed; an incomplete one starts open so the gaps
/// are visible at a glance.
fn season_block(
    s: &api::Series,
    role: Option<&str>,
    sea: api::Season,
    reload: Callback<()>,
    open_seasons: RwSignal<std::collections::HashSet<u16>>,
    open_episodes: RwSignal<std::collections::HashSet<String>>,
) -> AnyView {
    let sid = s.id.clone();
    let series_title = s.title.clone();
    let num = sea.number;
    let label = if num == 0 {
        "Specials".to_string()
    } else {
        format!("Season {num}")
    };
    let monitored = sea.monitored;
    let may_monitor = crate::surface::offered(
        role,
        "POST",
        &format!("/series/{sid}/seasons/{num}/monitor"),
    );
    let toggle_sid = sid.clone();
    let toggle = move |()| {
        let id = toggle_sid.clone();
        spawn_local(async move {
            let _ = api::monitor_season(&id, num, !monitored).await;
            reload.run(());
        });
    };

    let mut eps: Vec<api::Episode> = s
        .episodes
        .iter()
        .filter(|e| e.season == num)
        .cloned()
        .collect();
    eps.sort_by_key(|e| e.number);
    let total = eps.len();
    let collected = eps.iter().filter(|e| is_collected(&e.status)).count();
    let complete = total > 0 && collected == total;
    let rows = eps
        .into_iter()
        .map(|e| episode_row(&sid, &series_title, role, e, reload, open_episodes))
        .collect_view();

    // Collapsed by default — long shows stay scannable; open the seasons you want.
    // The episode list is kept in the DOM and hidden via CSS so per-episode
    // History stays expanded across toggles. Open state lives on the page.
    let collapsed = move || !open_seasons.get().contains(&num);
    let toggle_open = move |()| {
        open_seasons.update(|o| {
            if !o.remove(&num) {
                o.insert(num);
            }
        });
    };
    let count_cls = if complete {
        "season-count mono ok"
    } else {
        "season-count mono muted"
    };

    view! {
        <div class="edition-block season-block">
            <div class="edition-row season-head">
                <Button variant="subtle" size="xs" class:season-toggle=true
                    attr:aria-expanded=move || crate::a11y::expanded(!collapsed())
                    on_click=Callback::new(toggle_open)
                >
                    <span class="chevron" aria-hidden="true">{move || if collapsed() { "▸" } else { "▾" }}</span>
                    <strong>{label}</strong>
                </Button>
                <span class=count_cls>{format!("{collected}/{total} collected")}</span>
                {may_monitor.then(|| view! {
                    <Button variant="subtle" size="xs" class:season-mon=true on_click=Callback::new(toggle)>
                        {if monitored { "Monitored" } else { "Unmonitored" }}
                    </Button>
                })}
            </div>
            <div class="season-eps" class:collapsed=collapsed>
                {rows}
            </div>
        </div>
    }
    .into_any()
}

/// One episode row: SxxEyy + title + air date + status, with a monitor toggle.
fn episode_row(
    series_id: &str,
    // Only for naming a saved file (SKADI-T-0635). "S01E02 - Pilot.mkv"
    // landing in someone's Downloads beside three other shows is not a name.
    series_title: &str,
    role: Option<&str>,
    e: api::Episode,
    reload: Callback<()>,
    open_episodes: RwSignal<std::collections::HashSet<String>>,
) -> AnyView {
    let sid = series_id.to_string();
    let code = format!("S{:02}E{:02}", e.season, e.number);
    // Icon buttons on the row name the episode (SKADI-T-0700).
    let hist_label = format!("History of {code}");
    let play_label = format!("Play {code}");
    let save_label = format!("Save {code}");
    let mon_label = format!(
        "{} {code}",
        if e.monitored { "Unmonitor" } else { "Monitor" }
    );
    let acquire_label = format!("Search and acquire {code}");
    let reset_label = format!("Reset {code} to Missing");
    let title = e.title.clone().unwrap_or_default();
    let air = e.air_date.clone().unwrap_or_default();
    let label = api::status_label(&e.status);
    let cls = status_class(&label);
    let show_diag = !matches!(label.as_str(), "imported" | "cutoff");
    let watch_href = (!show_diag).then(|| format!("/watch/tv/{series_id}/{}", e.id));
    // Save the file itself (SKADI-T-0635) — a plain anchor against the same
    // route the player uses, which already takes `apikey` and answers Range.
    let save = (!show_diag).then(|| {
        let stem = if title.is_empty() {
            format!("{series_title} - {code}")
        } else {
            format!("{series_title} - {code} - {title}")
        };
        let container = e.media_info.as_ref().and_then(|mi| mi.container.clone());
        (
            api::episode_video_url(series_id, &e.id),
            api::download_filename(&stem, container.as_deref()),
        )
    });
    let monitored = e.monitored;
    let eid = e.id.clone();
    let eid_hist = e.id.clone();
    let eid_diag = e.id.clone();
    // Manual acquire (SKADI-T-0559), reachable from the same expander as the
    // history: TV has no per-episode detail page, so everything about an episode
    // lives inline under its row.
    let at = api::AcquirablePath::tv_episode(series_id, &e.id);
    // Each control only for a role that may make its call (SKADI-T-0639).
    let may_monitor = crate::surface::offered(
        role,
        "POST",
        &format!("/series/{series_id}/episodes/{}/monitor", e.id),
    );
    let may_acquire = at.offered(role, "POST", "acquire");
    let may_reset = at.offered(role, "POST", "reset");
    let eid_panel = e.id.clone();
    let sid_act = series_id.to_string();
    let eid_act = e.id.clone();
    let sid_reset = series_id.to_string();
    let eid_reset = e.id.clone();
    let note = RwSignal::new(None::<Result<String, String>>);

    let on_acquire = move |()| {
        let (sid, eid) = (sid_act.clone(), eid_act.clone());
        note.set(Some(Ok("searching…".into())));
        spawn_local(async move {
            let r = api::acquire_edition(&api::AcquirablePath::tv_episode(&sid, &eid)).await;
            note.set(Some(
                r.map(|()| "acquire started".into())
                    .map_err(|e| e.to_string()),
            ));
            reload.run(());
        });
    };
    let on_reset = move |()| {
        let (sid, eid) = (sid_reset.clone(), eid_reset.clone());
        note.set(Some(Ok("resetting…".into())));
        spawn_local(async move {
            let r = api::reset_edition(&api::AcquirablePath::tv_episode(&sid, &eid)).await;
            note.set(Some(r.map(|()| "reset".into()).map_err(|e| e.to_string())));
            reload.run(());
        });
    };
    // Expand to reveal this episode's acquisition History (SKADI-T-0315) — TV has no per-episode
    // detail page, so the timeline lives inline under the row.
    let ep_key = e.id.clone();
    let expanded = {
        let k = ep_key.clone();
        move || open_episodes.get().contains(&k)
    };
    let expanded_body = expanded.clone();
    let expanded_aria = expanded.clone();
    let toggle_expanded = move |()| {
        let k = ep_key.clone();
        open_episodes.update(|o| {
            if !o.remove(&k) {
                o.insert(k);
            }
        });
    };
    let toggle = move |()| {
        let sid = sid.clone();
        let eid = eid.clone();
        spawn_local(async move {
            let _ = api::monitor_episode(&sid, &eid, !monitored).await;
            reload.run(());
        });
    };

    view! {
        <div class="episode-wrap">
            <div class="edition-row episode-row">
                <Button variant="subtle" size="xs" class:hist-toggle=true title="History"
                    aria_label=hist_label
                    attr:aria-expanded=move || crate::a11y::expanded(expanded_aria())
                    on_click=Callback::new(toggle_expanded)
                >
                    <span aria-hidden="true">{move || if expanded() { "▾" } else { "▸" }}</span>
                </Button>
                <span class="mono">{code}</span>
                <span class="episode-title">{title}</span>
                <span class="mono muted">{air}</span>
                <Pill color=tone(cls)>{label}</Pill>
                {watch_href.map(|h| view! {
                    <Button variant="subtle" size="xs" href=h title="Play in this browser"
                        aria_label=play_label.clone()>"▶"</Button>
                })}
                {save.map(|(href, name)| view! {
                    <Button variant="subtle" size="xs" href=href attr:download=name
                        title="Save this episode to your computer" aria_label=save_label.clone()>"⇩"</Button>
                })}
                {may_monitor.then(|| view! {
                    <Button variant="subtle" size="xs" title="Toggle monitoring" aria_label=mon_label
                        on_click=Callback::new(toggle)>
                        {if monitored { "●" } else { "○" }}
                    </Button>
                })}
                {may_acquire.then(|| view! {
                    <Button variant="subtle" size="xs" title="Search and acquire" aria_label=acquire_label
                        on_click=Callback::new(on_acquire)>
                        "⤓"
                    </Button>
                })}
                {may_reset.then(|| view! {
                    <Button variant="subtle" size="xs" title="Reset to Missing" aria_label=reset_label
                        on_click=Callback::new(on_reset)>
                        "↺"
                    </Button>
                })}
            </div>
            {move || note.get().map(|r| match r {
                Ok(m) => view! { <p class="muted ep-note">{m}</p> }.into_any(),
                Err(e) => view! { <p class="bad ep-note">{e}</p> }.into_any(),
            })}
            {move || {
                expanded_body()
                    .then(|| view! {
                        <ReleasesPanel
                            at=at.clone()
                            acquirable=eid_panel.clone()
                            reload=reload
                        />
                        <HistoryPanel acquirable=eid_hist.clone() open=true/>
                        {show_diag.then(|| view! { <DiagnosticsPanel acquirable=eid_diag.clone()/> })}
                    })
            }}
        </div>
    }
    .into_any()
}
