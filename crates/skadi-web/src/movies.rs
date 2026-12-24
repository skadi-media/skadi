//! Movies domain view (SKADI-T-0069): browse the library with per-edition
//! acquisition status, add movies (search by title or by TMDB id), trigger a
//! manual acquire, and toggle monitoring / delete.
//!
//! Lists from `GET /movies` (works even when the movies domain is disabled, so
//! you can add + configure before enabling). Profile/root pickers come from the
//! `profiles`/`root_folders` settings; edition-kind ids are resolved to names
//! via `/edition-kinds`.

use std::collections::{HashMap, HashSet};

use aurora_leptos::components::{
    Alert, Button, Card, DetailList, Empty, FeedList, FeedRow, KeyValue, Loading, PageHeader, Pill,
    Segment, SegmentedBar, Select, Switch, Table, TextInput,
};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_params_map};
use serde_json::{Value, json};

use crate::api;
use crate::confirm::{ConfirmSpec, confirm};
use crate::library_select::{
    BulkBar, Selection, apply_report, tile_check, tile_checked, tile_class, tile_role,
};
use crate::library_toolbar::{
    LibCounts, LibraryToolbar, MOVIES_SORT_STORAGE, VIDEO_SORT_KEYS, chip_matches, sort_items,
    stored_sort,
};
use crate::loading::{ListLoad, SkeletonKind};
use crate::ui::{LevelDot, PosterImg, mirror, tone};

/// The movie wall's status chips (SKADI-T-0245).
pub const MOVIE_CHIPS: &[(&str, &str)] = &[
    ("all", "All"),
    ("owned", "Owned"),
    ("wanted", "Wanted"),
    ("downloading", "Downloading"),
];

/// CSS class for a coarse status label.
pub fn status_class(label: &str) -> &'static str {
    match label {
        "imported" | "cutoff" => "ok",
        "failed" => "bad",
        "missing" => "muted",
        _ => "pending", // searching / snatched / downloading
    }
}

#[component]
pub fn MoviesPage() -> impl IntoView {
    let movies = RwSignal::new(Vec::<api::Movie>::new());
    // First load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    // Library-wall filters (SKADI-T-0245): status chip + free-text filter.
    // The address holds the wall's state (SKADI-T-0819): each of these
    // starts from its query parameter and is written back on a change.
    use crate::library_url as url;
    let lib_filter = RwSignal::new(url::pick(
        url::param(url::STATUS).as_deref(),
        MOVIE_CHIPS.iter().map(|(k, _)| *k),
        "all",
    ));
    let lib_text = RwSignal::new(url::param(url::TEXT).unwrap_or_default());
    // Sort (SKADI-T-0695), remembered across reloads. The address wins.
    let sort = stored_sort(MOVIES_SORT_STORAGE, VIDEO_SORT_KEYS);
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
    url::restore_scroll(move || movies.with(|m| !m.is_empty()));
    // Import and the settings gear are operator surfaces, and were offered to
    // every role — the per-role sweep walks the nav strips and never saw these
    // in-page links (SKADI-T-0639). Gate on a *known* admin so an unresolved
    // role offers nothing.
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");

    // Adding lives in the unified `/add` view (SKADI-T-0248); this page is purely
    // the library wall now.
    // The list kept from the last visit shows at once; the fetch then asks
    // the server whether it changed and re-renders only if it did
    // (SKADI-T-0808).
    if let Some(m) = crate::library_store::movies() {
        movies.set(m);
        load.done();
    }
    let fetch = move || {
        spawn_local(async move {
            if let Some(Some(m)) = load.settle(crate::library_store::refresh_movies().await) {
                let _ = movies.try_set(m);
            }
        });
    };
    Effect::new(move |_| fetch());

    // Chip counts.
    let counts =
        Signal::derive(move || movies.with(|ms| LibCounts::of(ms.iter().map(movie_lib_status))));
    // Multi-select + bulk bar (SKADI-T-0696), admin only.
    let sel = Selection::new();
    // The wall as shown: filtered, then sorted. Tiles and "select all" both
    // read this one list, so "all" is exactly what is on screen.
    let shown_movies = move || {
        let f = lib_filter.get();
        let q = lib_text.get().to_lowercase();
        let mut shown: Vec<api::Movie> = movies
            .get()
            .into_iter()
            .filter(|m| chip_matches(f, movie_lib_status(m)))
            .filter(|m| q.is_empty() || m.title.to_lowercase().contains(&q))
            .filter(|m| {
                genre_filter
                    .get()
                    .is_none_or(|g| m.genres.iter().any(|x| x == &g))
            })
            .collect();
        sort_items(&mut shown, sort.get());
        shown
    };
    let poster_tiles = move || {
        shown_movies()
            .into_iter()
            .map(|m| poster_tile(m, Some(sel)))
            .collect_view()
    };
    let visible_ids =
        Signal::derive(move || shown_movies().into_iter().map(|m| m.id).collect::<Vec<_>>());
    let on_bulk_done = Callback::new(
        move |(action, report): (api::BulkAction, api::BulkReport)| {
            movies.update(|ms| apply_report(ms, action, &report));
        },
    );
    // The genres the wall's items carry, for the toolbar's Genre menu.
    let genres = Signal::derive(move || {
        movies.with(|all| crate::genre_counts(all.iter().map(|m| m.genres.as_slice())))
    });

    view! {
        <section class="library">
            <div class="lib-head">
                <div class="lib-title">
                    <span class="lib-accent ice"></span>
                    <h2>"Movies"</h2>
                </div>
                <div class="lib-head-right">
                    {move || is_admin().then(|| view! {
                        <Button variant="default" size="xs" href="/movies/import"
                            title="Import existing media in place">"Import"</Button>
                        <Button variant="default" size="xs" href="/movies/config"
                            title="Movies settings" aria_label="Movies settings">"⚙"</Button>
                    })}
                </div>
            </div>
            <LibraryToolbar
                chips=MOVIE_CHIPS
                filter=lib_filter
                counts=counts
                text=lib_text
                placeholder="⌕ Filter library…"
                sort=sort
                sort_keys=VIDEO_SORT_KEYS
                storage_key=MOVIES_SORT_STORAGE
                genres=genres
                genre=genre_filter
                select=sel
                can_select=Signal::derive(is_admin)
                // Reactive inside: the slot renders once, and the role resolves later.
                bulk=move || view! { {move || is_admin().then(|| view! {
                    <BulkBar
                        sel=sel
                        visible=visible_ids
                        collection="movies"
                        noun=crate::library_select::MOVIES
                        on_done=on_bulk_done
                    />
                })} }
            />
            {load.status(SkeletonKind::Posters, Callback::new(move |()| fetch()))}
            {move || (load.is_loaded() && movies.get().is_empty()).then(|| view! {
                <Empty message="No movies yet." hint="Add one with + Add media."/>
            })}
            <div class="poster-grid">{poster_tiles}</div>
        </section>
    }
}

/// Rewrite a TMDB image URL (`…/t/p/original/<path>`) to a smaller size segment
/// for lighter loads; non-TMDB URLs pass through unchanged.
pub fn tmdb_img(url: &str, size: &str) -> String {
    if let Some(idx) = url.find("/t/p/") {
        // After `/t/p/` comes `<size>/<path>`; replace the size segment.
        let after = &url[idx + 5..];
        if let Some(slash) = after.find('/') {
            return format!("{}/t/p/{size}{}", &url[..idx], &after[slash..]);
        }
    }
    url.to_string()
}

/// Library-wall status category for a movie (SKADI-T-0245): `owned` (any edition
/// imported/cutoff), `downloading` (any mid-acquisition), else `wanted`. Drives the
/// tile's status-dot color and the filter chips.
pub fn movie_lib_status(m: &api::Movie) -> &'static str {
    let labels: Vec<String> = m
        .editions
        .iter()
        .map(|e| api::status_label(&e.status))
        .collect();
    if labels.iter().any(|l| l == "imported" || l == "cutoff") {
        "owned"
    } else if labels
        .iter()
        .any(|l| matches!(l.as_str(), "searching" | "snatched" | "downloading"))
    {
        "downloading"
    } else {
        "wanted"
    }
}

/// One 2:3 poster tile in the library wall: media tag + status dot, title/sub
/// bottom-anchored over a scrim, a dashed "+" overlay when wanted (SKADI-T-0245).
/// In select mode (SKADI-T-0696) a click toggles the tile instead of opening it.
fn poster_tile(m: api::Movie, sel: Option<Selection>) -> AnyView {
    let id = m.id.clone();
    // Open the full-page detail (the drawer was dropped).
    // A real link (SKADI-T-0818): the browser opens it in a new tab, shows
    // its address and copies it. The router takes a plain click. In select
    // mode the click toggles the tile and does not navigate.
    let href = format!("/movies/{id}");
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
    let base = if m.monitored {
        "poster-tile"
    } else {
        "poster-tile unmonitored"
    };
    let class = tile_class(base, sel, m.id.clone());
    let check = tile_check(sel, m.id.clone());
    let year = m.year.map(|y| y.to_string()).unwrap_or_default();
    let status = movie_lib_status(&m);
    let dot = match status {
        "owned" => "owned",
        "downloading" => "dl",
        _ => "wanted",
    };
    let wanted = status == "wanted";
    // Skadi's poster first, the provider's as the fallback (SKADI-T-0809).
    let (poster_src, poster_fallback) = crate::ui::poster_sources(
        m.poster_src.as_deref(),
        m.poster_url.as_deref().map(|u| tmdb_img(u, "w342")),
    );
    let title = m.title.clone();
    let label = if year.is_empty() {
        title.clone()
    } else {
        format!("{title} ({year})")
    };
    let tile_id = m.id.clone();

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
                // Dot only for non-owned states — a wall of identical green
                // dots on a fully-owned library is pure noise (SKADI-T-0348).
                // Type chip dropped: you're already in the Movies wall.
                {(status != "owned")
                    .then(|| view! { <LevelDot level=dot class="status-dot" size=11/> })}
                {wanted
                    .then(|| view! { <div class="tile-wanted"><span>"+"</span></div> })}
            </div>
            <div class="tile-scrim">
                    <span class="tile-title">{title}</span>
                    <span class="tile-sub mono">{year}</span>
            </div>
        </a>
    }
    .into_any()
}

/// Movie detail page (SKADI-T-0076): backdrop hero + poster + overview, the
/// per-edition status, and the acquire / monitor / delete actions. Read-first —
/// it surfaces the artwork the library now stores and the actions that already
/// existed on the old card.
#[component]
pub fn MovieDetailPage() -> impl IntoView {
    let params = use_params_map();
    // The film as the kept list has it, so the page is drawn at once and
    // its poster is there for the tile's poster to grow into (SKADI-T-0826).
    // The poll below then reads the film itself.
    let kept = params.get_untracked().get("id").and_then(|id| {
        crate::library_store::movies()?
            .into_iter()
            .find(|m| m.id == id)
    });
    let movie = RwSignal::new(kept);
    // The film's name in the browser tab (SKADI-T-0818).
    Effect::new(move |_| {
        if let Some(title) = movie.with(|m| m.as_ref().map(|m| m.title.clone())) {
            crate::ui::set_page_title(&title);
        }
    });
    // The tab on show, kept outside the body: the body is rebuilt when the
    // film changes (SKADI-T-0821).
    let tab = crate::detail::tab_state();
    let kinds = RwSignal::new(HashMap::<String, String>::new());
    let acquire_status = RwSignal::new(HashMap::<String, Result<String, String>>::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let alive = RwSignal::new(true);
    let load = move || {
        let id = params.read().get("id").unwrap_or_default();
        if id.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::get_movie(&id).await {
                Ok(m) => {
                    movie.set(Some(m));
                    error.set(None);
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        });
    };

    Effect::new(move |_| {
        spawn_local(async move {
            if let Ok(ks) = api::list_edition_kinds().await {
                kinds.set(ks.into_iter().map(|k| (k.id, k.name)).collect());
            }
        });
        // Poll the movie every 3s so status + Downloading{progress} stay live
        // (polling-based, no websockets — consistent with the CSR design).
        spawn_local(async move {
            // Only re-render on a changed payload (SKADI-T-0596): a tick that finds
            // nothing new must not wipe an open panel or a release search.
            let mut last: Option<String> = None;
            loop {
                let id = params.get_untracked().get("id").unwrap_or_default();
                if !id.is_empty() {
                    // try_set + break: survives navigating away mid-fetch
                    // (disposed-signal panic, SKADI-T-0331 verification).
                    match api::get_movie_if_changed(&id, &mut last).await {
                        Ok(Some(m)) => {
                            if movie.try_set(Some(m)).is_some() {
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

    // Re-fetch the movie after an action (grab/reset/etc.) for snappy feedback
    // between poll ticks.
    let reload = Callback::new(move |_: ()| load());

    let nav = use_navigate();
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);

    let body = move || {
        let Some(m) = movie.get() else {
            return view! { <crate::detail::DetailSkeleton/> }.into_any();
        };
        // Each control is drawn only for a role that may make its call
        // (SKADI-T-0639): Monitor and Delete were offered to every role. The
        // role is read here, in the reactive body, so the controls appear
        // when `/me` answers, and an unresolved role is offered nothing.
        let role = role_ctx.and_then(|r| r.get());
        let item = format!("/movies/{}", m.id);
        let may_monitor = crate::surface::offered(role.as_deref(), "PATCH", &item);
        let may_delete = crate::surface::offered(role.as_deref(), "DELETE", &item);
        let monitored = m.monitored;
        let overview = m.overview.clone().filter(|o| !o.is_empty());
        let genres = Some(m.genres.join(", ")).filter(|g| !g.is_empty());
        let rating = m.content_rating.clone().filter(|r| !r.is_empty());
        let backdrop = m
            .backdrop_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| tmdb_img(u, "w1280"));
        let poster = m
            .poster_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| tmdb_img(u, "w500"));
        let kmap = kinds.get();

        // Actions reconstructed per render (capture the current movie id).
        let mon_id = m.id.clone();
        let toggle_monitor = move |()| {
            let id = mon_id.clone();
            busy.set(true);
            spawn_local(async move {
                let _ = api::set_movie_monitored(&id, !monitored).await;
                busy.set(false);
                load();
            });
        };
        let del_id = m.id.clone();
        let del_title = m.title.clone();
        let nav_del = nav.clone();
        let on_delete = move |()| {
            let body =
                format!("Delete \"{del_title}\" and its files from disk? This can't be undone.");
            let id = del_id.clone();
            let nav = nav_del.clone();
            spawn_local(async move {
                if !confirm(ConfirmSpec::destructive("Delete the movie?", body)).await {
                    return;
                }
                busy.set(true);
                let _ = api::delete_movie(&id, true).await;
                busy.set(false);
                nav("/movies", Default::default());
            });
        };

        // One pass over the editions gives each tab its rows (SKADI-T-0821):
        // Files (what is on disk, and Watch / Save), History, and Manage
        // (Acquire, Reset, the release search, why it was not grabbed).
        let mut file_rows = Vec::new();
        let mut history_rows = Vec::new();
        let mut manage_rows = Vec::new();
        // The page's primary action: the first edition on disk plays; with
        // none on disk, the first edition this role may acquire is "Get it".
        let mut play: Option<(String, String)> = None;
        let mut save_first: Option<(String, String)> = None;
        let mut get_it: Option<Callback<()>> = None;
        let mut may_manage = may_monitor || may_delete;
        let mut in_flight: Option<String> = None;
        for e in &m.editions {
            let label = api::status_label(&e.status);
            let cls = status_class(&label);
            let on_disk = matches!(label.as_str(), "imported" | "cutoff");
            // Live download progress, when the edition is mid-transfer.
            let progress = api::download_progress(&e.status)
                .map(|p| format!(" {:.0}%", (p * 100.0).clamp(0.0, 100.0)));
            if in_flight.is_none()
                && matches!(label.as_str(), "searching" | "snatched" | "downloading")
            {
                in_flight = Some(format!("{label}{}", progress.clone().unwrap_or_default()));
            }
            let kind_name = kmap
                .get(&e.kind)
                .cloned()
                .unwrap_or_else(|| "edition".into());
            let movie_id = m.id.clone();
            let edition_id = e.id.clone();
            let acq_mid = movie_id.clone();
            let acq_eid = edition_id.clone();
            let on_acquire = Callback::new(move |()| {
                let movie_id = acq_mid.clone();
                let edition_id = acq_eid.clone();
                acquire_status.update(|x| {
                    x.insert(edition_id.clone(), Ok("…".into()));
                });
                spawn_local(async move {
                    let r = api::acquire_edition(&api::AcquirablePath::movie_edition(
                        &movie_id,
                        &edition_id,
                    ))
                    .await;
                    acquire_status.update(|x| {
                        x.insert(
                            edition_id.clone(),
                            r.map(|()| "acquire started".into())
                                .map_err(|e| e.to_string()),
                        );
                    });
                });
            });
            // Reset (unwedge) — only meaningful for an in-flight/failed edition.
            let rst_mid = movie_id.clone();
            let rst_eid = edition_id.clone();
            let resettable = edition_resettable(&label);
            let at = api::AcquirablePath::movie_edition(&movie_id, &edition_id);
            let may_acquire = at.offered(role.as_deref(), "POST", "acquire");
            let may_reset = at.offered(role.as_deref(), "POST", "reset");
            may_manage |= may_acquire || may_reset;
            let on_reset = Callback::new(move |()| {
                let movie_id = rst_mid.clone();
                let edition_id = rst_eid.clone();
                acquire_status.update(|x| {
                    x.insert(edition_id.clone(), Ok("resetting…".into()));
                });
                spawn_local(async move {
                    let r = api::reset_edition(&api::AcquirablePath::movie_edition(
                        &movie_id,
                        &edition_id,
                    ))
                    .await;
                    acquire_status.update(|x| {
                        x.insert(
                            edition_id.clone(),
                            r.map(|()| "reset to Missing".into())
                                .map_err(|e| e.to_string()),
                        );
                    });
                    reload.run(());
                });
            });
            let acq_view = {
                let eid = e.id.clone();
                move || {
                    acquire_status.with(|x| match x.get(&eid) {
                        Some(Ok(msg)) => view! { <span class="ok">{msg.clone()}</span> }.into_any(),
                        Some(Err(msg)) => {
                            view! { <span class="bad">{msg.clone()}</span> }.into_any()
                        }
                        None => ().into_any(),
                    })
                }
            };
            let watch_href = on_disk.then(|| format!("/watch/movie/{movie_id}/{edition_id}"));
            // Save the file itself (SKADI-T-0635). A plain anchor, not an
            // XHR into a blob: the video route already takes `apikey` in
            // the query (that is how `<video>` authenticates) and already
            // answers Range, so the browser streams straight to disk and
            // can resume. Fetching a 40 GB film into memory to hand it
            // back would be the obvious implementation and a terrible one.
            let save = on_disk.then(|| {
                let stem = match m.year {
                    Some(y) => format!("{} ({y})", m.title),
                    None => m.title.clone(),
                };
                let container = e.media_info.as_ref().and_then(|mi| mi.container.clone());
                let name = api::download_filename(&stem, container.as_deref());
                (api::movie_video_url(&movie_id, &edition_id), name)
            });
            if play.is_none()
                && let Some(href) = &watch_href
            {
                let saved = crate::watch::saved_position(&format!("movie:{movie_id}:{edition_id}"));
                play = Some((href.clone(), crate::detail::play_label("Play", saved)));
                save_first = save.clone();
            }
            if get_it.is_none() && !on_disk && may_acquire {
                get_it = Some(on_acquire);
            }
            let (file_kind, file_label, file_progress) =
                (kind_name.clone(), label.clone(), progress.clone());
            file_rows.push(view! {
                <div class="edition-row">
                    <span class="muted">{file_kind}</span>
                    <Pill color=tone(cls)>{file_label}{file_progress}</Pill>
                    {watch_href.map(|h| view! {
                        <Button variant="light" size="xs" href=h class:listen-link=true
                            title="Play in this browser">"▶ Watch"</Button>
                    })}
                    {save.map(|(href, name)| view! {
                        <Button variant="default" size="xs" href=href attr:download=name
                            title="Save this file to your computer">"⇩ Save"</Button>
                    })}
                </div>
            });
            history_rows.push(view! { <HistoryPanel acquirable=edition_id.clone()/> });
            manage_rows.push(view! {
                <div class="edition-block">
                    <div class="edition-row">
                        <span class="muted">{kind_name}</span>
                        <Pill color=tone(cls)>{label}{progress}</Pill>
                        <EditionActions resettable=resettable may_acquire=may_acquire may_reset=may_reset
                            on_acquire=on_acquire on_reset=on_reset/>
                        {acq_view}
                    </div>
                    <ReleasesPanel
                        at=api::AcquirablePath::movie_edition(&movie_id, &edition_id)
                        acquirable=edition_id.clone()
                        reload=reload
                    />
                    {(!on_disk).then(|| view! { <DiagnosticsPanel acquirable=edition_id.clone()/> })}
                </div>
            });
        }

        let meta = crate::detail::meta_line([
            m.year.map(|y| y.to_string()),
            rating,
            m.runtime_minutes
                .filter(|r| *r > 0)
                .map(crate::detail::runtime_label),
            genres,
        ]);
        let tabs = crate::detail::tab_list(Some("Files"), true, may_manage);
        crate::detail::settle_tab(tab, &tabs, role.is_some());
        let shown = {
            let tabs = tabs.clone();
            Signal::derive(move || crate::detail::shown_tab(&tab.get(), &tabs))
        };
        let no_hero = backdrop.is_none();
        view! {
            <div class="detail" class:no-hero=no_hero>
                {backdrop.map(|src| view! {
                    <div class="detail-hero" style=format!("background-image:url('{src}')")></div>
                })}
                <div class="detail-body">
                    {match poster {
                        Some(src) => view! { <img class="detail-poster" src=src alt=m.title.clone()/> }.into_any(),
                        None => view! { <div class="detail-poster poster-ph">{m.title.clone()}</div> }.into_any(),
                    }}
                    <div class="detail-info">
                        <h2>{m.title.clone()}</h2>
                        <p class="detail-meta">{meta}</p>
                        <div class="detail-actions">
                            {match (play, get_it) {
                                (Some((href, label)), _) => view! {
                                    <Button href=href class:detail-primary=true>{label}</Button>
                                    {save_first.map(|(href, name)| view! {
                                        <Button variant="default" href=href attr:download=name
                                            title="Save this file to your computer">"⇩ Save"</Button>
                                    })}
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
                                Some(o) => view! { <p class="overview">{o}</p> }.into_any(),
                                None => view! { <p class="muted">"No synopsis."</p> }.into_any(),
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
                                    <crate::import_lists::ExcludeFromListsButton exclusion=crate::import_lists::exclusion_for(
                                        "movie", "tmdb", m.external_ids.tmdb.map(|t| t.to_string()), &m.title)/>
                                    <crate::library_details::AddAudioTrackButton kind="movie" parent=m.id.to_string()/>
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
            <Button variant="subtle" size="xs" href="/movies"
                on:click=move |ev| {
                    // Back in history when a tile of the wall opened this
                    // page (SKADI-T-0819).
                    crate::library_url::back_to_wall(&ev, "/movies");
                }>"← Library"</Button>
        </div>
        {move || error.get().map(|e| view! { <Alert color=token::BAD>{e}</Alert> })}
        {body}
    }
}

/// Whether an edition in `label` state can be **Reset** (unwedged) — only the
/// non-terminal/failed acquire states (SKADI-T-0112/T-0117). Pure, so it's
/// unit-testable.
pub fn edition_resettable(label: &str) -> bool {
    matches!(label, "searching" | "snatched" | "downloading" | "failed")
}

/// Presentational per-edition action bar (SKADI-T-0117/T-0119): **Acquire** +
/// **Reset** (disabled unless [`edition_resettable`]). Actions delegated via
/// callbacks so it's unit-mountable with no state. `may_acquire` and
/// `may_reset` say whether the role may make each call; a button the role
/// cannot use is not drawn (SKADI-T-0639).
#[component]
pub fn EditionActions(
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

/// Per-item acquisition **History** (SKADI-T-0315): the arr-style timeline of grabbed /
/// imported / failed events for one acquirable, newest first — with the failure reason code
/// and a **blocklist-and-search** action on a grab. Domain-agnostic: takes the opaque
/// `acquirable` ref (movie edition id / book file id / episode id), so movies, audiobooks, and
/// TV all reuse it. Mirrors Sonarr/Radarr's per-item History tab.
#[component]
pub fn HistoryPanel(acquirable: String, #[prop(default = false)] open: bool) -> impl IntoView {
    let rows = RwSignal::new(Vec::<api::HistoryRow>::new());
    // First load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    let note = RwSignal::new(None::<String>);
    // Collapsed by default so it doesn't dominate the detail page; `open` (TV, where the row
    // expand already gates it) starts it expanded.
    // Open/closed survives the page re-rendering this panel (SKADI-T-0596).
    let collapsed = crate::persist::persisted(format!("history:{acquirable}:collapsed"), !open);
    let acq = StoredValue::new(acquirable);

    // Both `/history?acquirable=` and `/traces?acquirable=` are operator
    // diagnostics that no non-admin may read. This panel is shared by the
    // movies, TV and audiobooks detail pages, so gating it here fixes all
    // three: a contributor opening a film fired two 403s per item
    // (SKADI-T-0639). Gate on a *known* admin so an unresolved role fetches
    // nothing.
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");

    let reload = move || {
        let admin = is_admin();
        spawn_local(async move {
            // try_set: this fetch can land after the page is gone (fast
            // navigation into the player) — a plain set on a disposed signal
            // panics the whole wasm app (SKADI-T-0331 verification).
            // A non-admin never sees the panel (hidden below), so it stays
            // unloaded rather than fetching.
            if admin && let Some(h) = load.settle(api::item_history(&acq.get_value(), 50).await) {
                let _ = rows.try_set(h);
            }
        });
    };
    Effect::new(move |_| reload());

    let on_blocklist = Callback::new(move |id: String| {
        note.set(Some(
            "blocklisting + searching for a replacement…".to_string(),
        ));
        spawn_local(async move {
            let r = api::blocklist_and_search(&id).await;
            let _ = note.try_set(Some(match r {
                Ok(()) => "blocklisted — re-searching".to_string(),
                Err(e) => format!("failed: {e}"),
            }));
            reload();
        });
    });

    let body = move || {
        let rs = rows.get();
        if !load.is_loaded() {
            return ().into_any();
        }
        if rs.is_empty() {
            return view! { <p class="muted">"No history yet for this item."</p> }.into_any();
        }
        // Aurora's FeedList and FeedRow (SKADI-T-0719).
        let items = rs
            .into_iter()
            .map(|r| {
                let cls = match r.event.as_str() {
                    "imported" => "ok",
                    "grabbed" => "pending",
                    "failed" => "bad",
                    _ => "muted",
                };
                let detail = r
                    .detail
                    .clone()
                    .or_else(|| r.reason_code.clone())
                    .unwrap_or_default();
                let can_block = matches!(r.event.as_str(), "grabbed" | "imported");
                let id = r.id.clone();
                // "3m ago", with the full time in a tooltip on the row text.
                let when = aurora_leptos::components::parse_timestamp(&r.at)
                    .map(|t| aurora_leptos::components::format_relative(js_sys::Date::now() - t))
                    .unwrap_or_else(|| r.at.get(..16).unwrap_or(&r.at).replace('T', " "));
                let detail_title = detail.clone();
                let color = if cls == "pending" { token::GOLD } else { tone(cls) };
                view! {
                    <FeedRow time=when dot=color subject=r.label.clone()
                        status=r.event.clone() status_color=color>
                        <span class="hist-text">
                            <span class="hist-detail mono" title=detail_title>{detail}</span>
                            {can_block
                                .then(move || {
                                    view! {
                                        <Button variant="subtle" size="xs" bad=true
                                            title="Blocklist this release and search for another"
                                            on_click=Callback::new(move |()| on_blocklist.run(id.clone()))
                                        >
                                            "⊘ replace"
                                        </Button>
                                    }
                                })}
                        </span>
                    </FeedRow>
                }
            })
            .collect_view();
        view! { <FeedList label="History">{items}</FeedList> }.into_any()
    };

    view! {
        <div class="history-panel" class:hidden=move || !is_admin()>
            <button class="hist-head" on:click=move |_| collapsed.update(|c| *c = !*c)>
                <span class="cluster-chevron">
                    {move || if collapsed.get() { "▸" } else { "▾" }}
                </span>
                <h4>"History"</h4>
                {move || {
                    let n = rows.get().len();
                    (n > 0).then(|| view! { <Pill color=token::MUTED>{n}</Pill> })
                }}
                {move || note.get().map(|n| view! { <span class="hist-note mono">{n}</span> })}
            </button>
            {move || {
                (!collapsed.get())
                    .then(move || view! {
                        <div class="hist-rows">
                            {load.status_n(SkeletonKind::Rows, Some(3), Callback::new(move |()| reload()))}
                            {body}
                        </div>
                    })
            }}
        </div>
    }
}

/// Per-item acquisition **diagnostics** (SKADI-T-0381) — the in-UI answer to
/// "this says Missing; what has skadi actually tried?".
///
/// Reads the item's own trace stream and reports the last attempt, how many
/// candidates it weighed, which gate rejected them, and what to do about it.
/// Before this, answering that meant finding the acquirable UUID and querying
/// `trace_events` by hand (2026-09-01).
///
/// Domain-agnostic like [`HistoryPanel`]: takes the opaque `acquirable` ref, so
/// movies, TV and audiobooks all reuse it. Renders nothing at all when the item
/// has no trace history — an empty diagnostic panel is just noise on the many
/// items that were imported without incident.
#[component]
pub fn DiagnosticsPanel(acquirable: String) -> impl IntoView {
    let diag = RwSignal::new(None::<crate::activity::Diagnosis>);
    let loaded = RwSignal::new(false);
    // Open/closed survives the page re-rendering this panel (SKADI-T-0596).
    let collapsed = crate::persist::persisted(format!("diag:{acquirable}:collapsed"), true);
    let acq = StoredValue::new(acquirable);

    // Same operator-only rule as HistoryPanel above, and shared by the same
    // three detail pages (SKADI-T-0639).
    let role_signal = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let is_admin = move || role_signal.and_then(|r| r.get()).as_deref() == Some("admin");

    Effect::new(move |_| {
        let admin = is_admin();
        spawn_local(async move {
            // try_set throughout: this can land after a fast navigation away,
            // and a plain set on a disposed signal takes down the wasm app
            // (same hazard HistoryPanel documents).
            if admin && let Ok(rows) = api::item_traces(&acq.get_value()).await {
                let _ = diag.try_set(Some(crate::activity::diagnose(&rows)));
            }
            let _ = loaded.try_set(true);
        });
    });

    // Rejection breakdown as proportional bars — which gate to loosen, at a
    // glance, without reading numbers.
    let bars = move || {
        let Some(d) = diag.get() else {
            return ().into_any();
        };
        let total = d.rejected_total();
        if total == 0 {
            return ().into_any();
        }
        // Aurora's SegmentedBar (SKADI-T-0719): the busiest gate leads, in
        // gold, as the one to act on.
        const HUES: [&str; 5] = [
            token::GOLD,
            token::ICE,
            token::VIOLET,
            token::TEAL,
            token::MUTED,
        ];
        let segments = d
            .rejected
            .iter()
            .enumerate()
            .map(|(i, (gate, n))| {
                Segment::new(gate.clone(), *n as f64, HUES[i.min(HUES.len() - 1)])
            })
            .collect::<Vec<_>>();
        view! { <SegmentedBar segments=segments legend=true label="Rejected by gate"/> }.into_any()
    };

    let body = move || {
        let Some(d) = diag.get() else {
            return view! { <Loading/> }.into_any();
        };
        let when = d
            .last_attempt
            .as_deref()
            .map(|a| a.get(..16).unwrap_or(a).replace('T', " "))
            .unwrap_or_else(|| "—".into());
        let chosen = d.chosen.clone();
        let relevance = d.chosen_relevance;
        let considered = d.considered;
        let failed = d.failed_attempts;
        let remedy = d.remedy;
        // Aurora's DetailList and Alert (SKADI-T-0719).
        view! {
            <DetailList mono=true label_width="11rem">
                <KeyValue label="Last attempt">{when}</KeyValue>
                <KeyValue label="Candidates weighed">{considered.to_string()}</KeyValue>
                {(failed > 0).then(|| view! {
                    <KeyValue label="Attempts with no grab">{failed.to_string()}</KeyValue>
                })}
                {chosen.map(|t| view! { <KeyValue label="Chose">{t}</KeyValue> })}
                {relevance.map(|r| {
                    let weak = r < 0.8;
                    let text = if weak {
                        format!("{r:.2} — weak, check this is the right title")
                    } else {
                        format!("{r:.2}")
                    };
                    view! {
                        <KeyValue label="Title match">
                            <span class:warn=weak>{text}</span>
                        </KeyValue>
                    }
                })}
            </DetailList>
            <div class="diag-bars">{bars}</div>
            {remedy.map(|r| view! { <Alert color=token::GOLD class:notice=true>{r}</Alert> })}
        }
        .into_any()
    };

    move || {
        // Nothing traced (or nothing useful) ⇒ render nothing.
        let show = loaded.get() && diag.get().is_some_and(|d| !d.is_empty());
        show.then(|| {
            view! {
                <div class="history-panel">
                    <button class="hist-head" on:click=move |_| collapsed.update(|c| *c = !*c)>
                        <span class="cluster-chevron">
                            {move || if collapsed.get() { "▸" } else { "▾" }}
                        </span>
                        <h4>"Why isn't this grabbed?"</h4>
                        {move || {
                            diag.get()
                                .and_then(|d| d.top_gate().map(|(g, n, _)| format!("{n} {g}")))
                                .map(|s| view! { <Pill color=token::GOLD>{s}</Pill> })
                        }}
                    </button>
                    {move || (!collapsed.get()).then(body)}
                </div>
            }
        })
    }
}

/// Interactive search + grab panel for one acquirable (SKADI-T-0117). Collapsed
/// until "Search releases" runs `GET …/releases`; then shows a table of scored
/// candidates with **Grab** and **Block/Unblock** per row. Reuses the shared
/// `evaluate` verdict (a blocklisted candidate shows as rejected, with Unblock).
///
/// Shared by all three domains since SKADI-T-0559. It was movie-specific and
/// audiobooks had already copied it wholesale (`BookReleasesPanel`, whose doc
/// comment said "mirrors the movies ReleasesPanel"); television would have made
/// three copies of the same 130 lines. Now that the manual-acquire routes are
/// identical across domains (SKADI-T-0558), one `AcquirablePath` is the only
/// thing that differs, so the copies collapse into this.
///
/// `acquirable` is the id the blocklist keys on, which is not derivable from the
/// path — it is the edition / episode / file id, not the parent's.
#[component]
pub fn ReleasesPanel(
    at: api::AcquirablePath,
    acquirable: String,
    reload: Callback<()>,
) -> impl IntoView {
    // Everything worth keeping survives the page re-rendering this panel
    // (SKADI-T-0596): the detail pages poll every few seconds and rebuilt the
    // whole item body each tick, which used to blank the search results, the
    // pasted link and the "grab manually" disclosure.
    let k = |what: &str| format!("releases:{acquirable}:{what}");
    let rows = crate::persist::persisted(k("rows"), Vec::<api::ReleaseCandidate>::new());
    let searched = crate::persist::persisted(k("searched"), false);
    let searching = RwSignal::new(false);
    let err = RwSignal::new(None::<String>);
    let note = crate::persist::persisted(k("note"), None::<Result<String, String>>);
    // Manual acquisition (SKADI-I-0043): paste a magnet or .torrent URL.
    let link = crate::persist::persisted(k("link"), String::new());
    let manual_open = crate::persist::persisted(k("manual_open"), false);

    // Interactive search, grab and the pasted link are the operator's tools
    // ("no picking a specific release by hand", `household::Role`): the panel
    // is drawn only for a role that may run the search. It is shared by every
    // detail page and Wanted, so the gate is here, once (SKADI-T-0639). Read
    // reactively, so it shows when `/me` answers.
    let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let may_search = {
        let at = at.clone();
        move || at.offered(role.and_then(|r| r.get()).as_deref(), "GET", "releases")
    };

    // Owned, shared (Copy) into every action closure.
    let ids = StoredValue::new((at, acquirable));

    let run_search = move || {
        let (at, _) = ids.get_value();
        searching.set(true);
        err.set(None);
        spawn_local(async move {
            match api::list_releases(&at).await {
                Ok(r) => {
                    rows.set(r);
                    searched.set(true);
                }
                Err(e) => err.set(Some(e.to_string())),
            }
            searching.set(false);
        });
    };
    let on_search = Callback::new(move |()| run_search());

    // Actions, hoisted to Callbacks so the presentational `ReleasesTable` stays
    // pure (data + callbacks) and unit-mountable (SKADI-T-0119).
    let on_grab = Callback::new(move |release: Value| {
        let (at, _) = ids.get_value();
        note.set(Some(Ok("grabbing…".into())));
        spawn_local(async move {
            let r = api::grab_release(&at, &release).await;
            note.set(Some(
                r.map(|()| "grab started".into()).map_err(|e| e.to_string()),
            ));
            reload.run(());
        });
    });
    let on_block = Callback::new(move |(rk, title): (String, String)| {
        let (_, acquirable) = ids.get_value();
        spawn_local(async move {
            let r = api::block_release(&rk, &title, &acquirable).await;
            note.set(Some(
                r.map(|()| "blocked".into()).map_err(|e| e.to_string()),
            ));
            run_search();
        });
    });
    let on_unblock = Callback::new(move |rk: String| {
        spawn_local(async move {
            match api::list_blocklist(None).await {
                Ok(entries) => match entries.into_iter().find(|e| e.release_key == rk) {
                    Some(e) => note.set(Some(
                        api::unblock_release(&e.id)
                            .await
                            .map(|()| "unblocked".into())
                            .map_err(|e| e.to_string()),
                    )),
                    None => note.set(Some(Ok("already unblocked".into()))),
                },
                Err(e) => note.set(Some(Err(e.to_string()))),
            }
            run_search();
        });
    });

    // Manual acquisition: synthesize a release from the pasted magnet or .torrent
    // URL + grab it through the same pipeline (SKADI-I-0043).
    let on_grab_link = move |()| {
        let (at, _) = ids.get_value();
        let l = link.get_untracked().trim().to_string();
        if l.is_empty() {
            return;
        }
        note.set(Some(Ok("grabbing…".into())));
        spawn_local(async move {
            let r = api::grab_link(&at, &l, None).await;
            note.set(Some(
                r.map(|()| "grab started".into()).map_err(|e| e.to_string()),
            ));
            link.set(String::new());
            reload.run(());
        });
    };

    view! {
        <div class="releases" class:hidden=move || !may_search()>
            <div class="releases-head">
                <Button variant="default" size="xs" loading=searching on_click=on_search>
                    {move || if searching.get() { "Searching…" } else { "Search releases" }}
                </Button>
                // A live region, so the result of a grab is read out (SKADI-T-0700).
                <span class="releases-note" role="status">
                    {move || note.get().map(|s| match s {
                        Ok(m) => view! { <span class="ok">{m}</span> }.into_any(),
                        Err(m) => view! { <span class="bad">{m}</span> }.into_any(),
                    })}
                </span>
            </div>
            <details
                class="manual-grab"
                prop:open=move || manual_open.get()
                on:toggle=move |ev| {
                    let open = event_target::<web_sys::HtmlDetailsElement>(&ev).open();
                    if manual_open.get_untracked() != open {
                        manual_open.set(open);
                    }
                }
            >
                <summary>"Grab manually with a magnet or .torrent URL"</summary>
            <div class="releases-magnet">
                <div class="releases-magnet-field">
                    <TextInput value=link mono=true spellcheck=false
                        placeholder="magnet:?xt=… or https://…/release.torrent"
                        aria_label="Magnet or .torrent URL"/>
                </div>
                <Button variant="default" on_click=Callback::new(on_grab_link)
                    disabled=move || link.get().trim().is_empty()>
                    "Grab"
                </Button>
            </div>
            </details>
            {move || err.get().map(|e| view! { <Alert color=token::BAD>{e}</Alert> })}
            {move || (!rows.get().is_empty()).then(|| view! {
                <ReleasesTable
                    candidates=rows.get()
                    on_grab=on_grab
                    on_block=on_block
                    on_unblock=on_unblock
                />
            })}
            {move || (rows.get().is_empty() && searched.get()).then(|| view! {
                <p class="muted">"No releases found."</p>
            })}
        </div>
    }
}

/// Presentational table of release candidates (SKADI-T-0117/T-0119): pure render
/// of `candidates` with **Grab** + **Block** per accepted row and **Unblock**
/// per blocklisted row. Actions are delegated via callbacks so the table has no
/// network/state of its own and can be unit-mounted in tests.
#[component]
pub fn ReleasesTable(
    candidates: Vec<api::ReleaseCandidate>,
    /// Grab the release (its raw object is echoed back).
    on_grab: Callback<Value>,
    /// Block a release by `(release_key, title)`.
    on_block: Callback<(String, String)>,
    /// Unblock a release by `release_key`.
    on_unblock: Callback<String>,
) -> impl IntoView {
    let rows = candidates
        .into_iter()
        .map(|c| {
            let title = c.title();
            let size = size_human(c.size_bytes());
            let seeders = c
                .seeders()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "—".into());
            let age = format!("{}d", c.age_days.max(0));
            let quality = c.quality.clone();
            let blocked = c.blocklisted();
            let verdict_cls = if c.accepted {
                "ok"
            } else if blocked {
                "muted"
            } else {
                "bad"
            };
            let verdict = if c.accepted {
                quality.clone()
            } else {
                c.reason.clone()
            };

            let action = if blocked {
                let rk = c.release_key.clone();
                view! {
                    <Button variant="subtle" size="xs"
                        on_click=Callback::new(move |()| on_unblock.run(rk.clone()))>
                        "Unblock"
                    </Button>
                }
                .into_any()
            } else {
                let rel = c.release.clone();
                let rk = c.release_key.clone();
                let t = title.clone();
                // A season pack satisfies every episode in the season, not the
                // row it was clicked from (SKADI-T-0559). Said *before* the
                // click and confirmed on it: an operator who asks for one
                // episode and gets twelve reads that as a bug, even though it is
                // the correct and often the only available option.
                let is_pack = c.season_pack;
                let confirm_title = title.clone();
                let grab_label = format!("{} {title}", if is_pack { "Grab pack" } else { "Grab" });
                let block_label = format!("Block {title}");
                view! {
                    <Button size="xs" aria_label=grab_label on_click=Callback::new(move |()| {
                        let rel = rel.clone();
                        let body = format!(
                            "{confirm_title} is a season pack — grabbing it will \
                             satisfy every episode in the season, not just this \
                             one. Continue?"
                        );
                        spawn_local(async move {
                            let spec = ConfirmSpec::new("Grab a season pack?", body)
                                .confirm_label("Grab pack");
                            if is_pack && !confirm(spec).await {
                                return;
                            }
                            on_grab.run(rel);
                        });
                    })>
                        {if is_pack { "Grab pack" } else { "Grab" }}
                    </Button>
                    <Button variant="subtle" size="xs" aria_label=block_label
                        on_click=Callback::new(move |()| on_block.run((rk.clone(), t.clone())))
                    >
                        "Block"
                    </Button>
                }
                .into_any()
            };

            view! {
                <tr>
                    <td class="release-title" data-label="Title">{title}</td>
                    <td data-label="Quality">{quality}</td>
                    <td data-label="Size">{size}</td>
                    <td data-label="Seeders">{seeders}</td>
                    <td data-label="Age">{age}</td>
                    <td class=verdict_cls data-label="Verdict">{verdict}</td>
                    <td class="row-actions">{action}</td>
                </tr>
            }
        })
        .collect_view();

    view! {
        <Table class:releases-table=true label="Releases">
            <thead>
                <tr>
                    <th>"Title"</th><th>"Quality"</th><th>"Size"</th>
                    <th>"Seeders"</th><th>"Age"</th><th>"Verdict"</th><th><span class="sr-only">"Actions"</span></th>
                </tr>
            </thead>
            <tbody>{rows}</tbody>
        </Table>
    }
}

/// Human-readable byte size (binary units). `0` renders as a dash.
pub fn size_human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return "—".into();
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Movies-domain configuration (SKADI-T-0071): movies-specific settings that
/// don't belong in system Config — the quality profile and the edition-kinds
/// registry. Reached via the gear on the Movies library page.
#[component]
pub fn MoviesConfigPage() -> impl IntoView {
    view! {
        <crate::subnav::SubNav/>
        <PageHeader title="Movies · Config" back_href="/movies" back_label="Library"
            class:page-header=true/>
        <ProfileSection/>
        <EditionKindsSection/>
    }
}

/// Name of the profile the daemon will actually enforce, given `rows` in the
/// order `list_settings("profiles")` returns them (`id ASC`).
///
/// Mirrors `resolve_active_profile` in `skadi-movies`/`skadi-tv`: **the first
/// row wins**, so the enforced profile is whichever holds the lowest UUID —
/// never an operator choice. With no rows the daemon falls back to its built-in
/// default. Extracted pure so the surprising rule is pinned by a test
/// (SKADI-T-0379).
#[must_use]
pub fn active_profile_name(rows: &[api::Setting]) -> String {
    match rows.first() {
        None => "built-in default".into(),
        Some(r) => r
            .body
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("(unnamed)")
            .to_string(),
    }
}

/// Whether the profile `id` is the one the daemon enforces — i.e. it is the
/// first row. `None` (an unsaved, brand-new profile) is never active.
#[must_use]
pub fn profile_is_active(rows: &[api::Setting], id: Option<&str>) -> bool {
    match (id, rows.first()) {
        (Some(id), Some(first)) => first.id == id,
        _ => false,
    }
}

/// The quality profile that gates/ranks movie acquisitions (domain-owned for
/// now). Allowed qualities low→high; a release above the cutoff isn't upgraded;
/// anything not allowed is rejected. With none set, all qualities are accepted.
///
/// The `profiles` setting is **global, not per-domain**: `skadi-movies` and
/// `skadi-tv` both resolve the first row of `list_settings("profiles")`, so the
/// profile edited here gates TV acquisitions too. The UI says so (SKADI-T-0379)
/// rather than implying a movies-only scope.
#[component]
fn ProfileSection() -> impl IntoView {
    let defs = RwSignal::new(Vec::<api::QualityDef>::new());
    // Every stored profile (for the picker) + the one currently being edited.
    // `profile_id == None` means the form is composing a brand-new profile.
    let profiles = RwSignal::new(Vec::<api::Setting>::new());
    let profile_id = RwSignal::new(None::<String>);
    let name = RwSignal::new(String::new());
    let allowed = RwSignal::new(HashSet::<String>::new());
    let cutoff = RwSignal::new(String::new());
    let upgrade = RwSignal::new(false);
    let status = RwSignal::new(None::<Result<String, String>>);
    let busy = RwSignal::new(false);

    // Load a profile row into the form, or clear it for a new one (`None`).
    let apply = move |row: Option<api::Setting>| match row {
        Some(r) => {
            profile_id.set(Some(r.id.clone()));
            let b = &r.body;
            name.set(
                b.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            );
            allowed.set(
                b.get("allowed")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            cutoff.set(
                b.get("cutoff")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            );
            upgrade.set(
                b.get("upgrade_allowed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            );
        }
        None => {
            profile_id.set(None);
            name.set(String::new());
            allowed.set(HashSet::new());
            cutoff.set(String::new());
            upgrade.set(false);
        }
    };

    Effect::new(move |_| {
        spawn_local(async move {
            if let Ok(d) = api::list_quality_definitions().await {
                defs.set(d);
            }
            match api::list_settings("profiles").await {
                Ok(rows) => {
                    profiles.set(rows.clone());
                    // Keep the current selection if it still exists, else first.
                    let keep = profile_id.get_untracked();
                    let row = keep
                        .as_deref()
                        .and_then(|id| rows.iter().find(|p| p.id == id).cloned())
                        .or_else(|| rows.into_iter().next());
                    apply(row);
                }
                Err(e) => status.set(Some(Err(e.to_string()))),
            }
        });
    });

    let allowed_in_order = move || {
        defs.get()
            .into_iter()
            .filter(|d| allowed.with(|a| a.contains(&d.id)))
            .collect::<Vec<_>>()
    };

    // Which profile the daemon *actually* enforces (SKADI-T-0379). It resolves
    // the first row of `list_settings("profiles")`, and the store returns those
    // ordered by `id ASC` — so the winner is whichever profile happens to hold
    // the lowest UUID, never an operator choice. A stale SD-only profile
    // sorting first silently rejected every HD release (2026-09-01); surfacing
    // the resolution is the whole point of this banner.
    let active_name = move || profiles.with(|rows| active_profile_name(rows));
    let editing_is_active =
        move || profiles.with(|rows| profile_is_active(rows, profile_id.get().as_deref()));
    let quality_name_of = move |id: &str| {
        defs.get()
            .into_iter()
            .find(|d| d.id == id)
            .map(|d| d.name)
            .unwrap_or_else(|| "the cutoff".into())
    };
    let cutoff_name = move || quality_name_of(&cutoff.get());

    let def_rows = move || {
        defs.get()
            .into_iter()
            .map(|d| {
                let id1 = d.id.clone();
                let id2 = d.id.clone();
                let checked = move || allowed.with(|a| a.contains(&id1));
                let toggle = move |_| {
                    allowed.update(|a| {
                        if a.contains(&id2) {
                            a.remove(&id2);
                        } else {
                            a.insert(id2.clone());
                        }
                    });
                };
                view! {
                    <label class="check">
                        <input type="checkbox" prop:checked=checked on:change=toggle/>
                        {d.name.clone()}
                    </label>
                }
            })
            .collect_view()
    };

    // Aurora's Select takes its options when it is built: build it again
    // when the allowed set changes.
    let cutoff_select = move || {
        let options = allowed_in_order()
            .into_iter()
            .map(|d| (d.id, d.name))
            .collect::<Vec<_>>();
        view! { <Select label="Upgrade cutoff" option_pairs=options value=cutoff/> }
    };
    let picked_profile = mirror(move || profile_id.get().unwrap_or_default());
    let profile_select = move || {
        let options = profiles
            .get()
            .into_iter()
            .map(|p| {
                let pname = p
                    .body
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(unnamed)")
                    .to_string();
                (p.id, pname)
            })
            .collect::<Vec<_>>();
        view! {
            <Select label="Profile" option_pairs=options value=picked_profile
                placeholder="+ New profile"
                on_change=Callback::new(move |v: String| {
                    if v.is_empty() {
                        apply(None);
                    } else {
                        let row = profiles.with(|ps| ps.iter().find(|p| p.id == v).cloned());
                        apply(row);
                    }
                    status.set(None);
                })/>
        }
    };

    let save = move |()| {
        let allowed_ids: Vec<String> = allowed_in_order().into_iter().map(|d| d.id).collect();
        if allowed_ids.is_empty() {
            status.set(Some(Err("select at least one quality".into())));
            return;
        }
        let cut = cutoff.get_untracked();
        let cut = if allowed_ids.contains(&cut) {
            cut
        } else {
            allowed_ids.last().cloned().unwrap()
        };
        let body = json!({
            "name": name.get_untracked(),
            "allowed": allowed_ids,
            "cutoff": cut,
            "upgrade_allowed": upgrade.get_untracked(),
            "min_format_score": 0,
        });
        let id = profile_id.get_untracked();
        busy.set(true);
        status.set(None);
        spawn_local(async move {
            let result = match &id {
                Some(id) => api::update_setting("profiles", id, &body).await,
                None => api::create_setting("profiles", &body).await,
            };
            busy.set(false);
            match result {
                Ok(s) => {
                    profile_id.set(Some(s.id));
                    // Refresh the picker so a new profile appears / a rename shows.
                    if let Ok(rows) = api::list_settings("profiles").await {
                        profiles.set(rows);
                    }
                    status.set(Some(Ok(
                        "saved — the daemon will enforce it within ~5s".into()
                    )));
                }
                Err(e) => status.set(Some(Err(e.to_string()))),
            }
        });
    };

    let delete = move |()| {
        let Some(id) = profile_id.get_untracked() else {
            return;
        };
        spawn_local(async move {
            let spec = ConfirmSpec::destructive("Delete this profile?", "This can't be undone.");
            if !confirm(spec).await {
                return;
            }
            busy.set(true);
            let _ = api::delete_setting("profiles", &id).await;
            busy.set(false);
            // Reload the list and select the first remaining profile (or a new one).
            match api::list_settings("profiles").await {
                Ok(rows) => {
                    profiles.set(rows.clone());
                    apply(rows.into_iter().next());
                }
                Err(_) => apply(None),
            }
            status.set(Some(Ok("deleted".into())));
        });
    };

    view! {
        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Quality profile"</h3>
                    <p class="muted">"Allowed qualities (low→high); a release above the cutoff isn't upgraded; anything not allowed is rejected. With none set, all qualities are accepted."</p>
                </div>
            </div>
            <div class="active-profile">
                <Pill color=token::ICE>"active"</Pill>
                <strong>{active_name}</strong>
                <span class="muted">
                    "— enforced for movies "
                    <em>"and TV"</em>
                    ". The daemon resolves the first profile by internal ID, so other saved profiles are stored but never applied."
                </span>
            </div>
            <div class="form">
                <div class="field">{profile_select}</div>
                <div class="field">
                    <TextInput label="Name" placeholder="1080p" value=name/>
                </div>
                <div class="field" role="group" aria-labelledby="profile-allowed-label">
                    <span class="cl-field__label" id="profile-allowed-label">"Allowed qualities"</span>
                    <div class="checks">{def_rows}</div>
                </div>
                <div class="field">{cutoff_select}</div>
                <div class="field">
                    <Switch checked=upgrade
                        label="Allow upgrades (re-grab a better release until the cutoff)"/>
                </div>
                // Upgrades re-acquire files you already hold — the behaviour that
                // reads as "it's re-grabbing stuff I already have" when it isn't
                // spelled out (SKADI-T-0379).
                {move || upgrade.get().then(|| view! {
                    <Alert color=token::GOLD class:notice=true>
                        "Upgrades enabled — imports below "
                        <strong>{cutoff_name()}</strong>
                        " will be re-downloaded when a better release shows up."
                    </Alert>
                })}
                // Editing a profile the daemon will never read is silent effort;
                // say so rather than letting a save look like it took effect.
                {move || (profile_id.get().is_some() && !editing_is_active()).then(|| view! {
                    <Alert color=token::ICE class:notice=true>
                        "You're editing an inactive profile. "
                        <strong>{active_name()}</strong>
                        " is the one being enforced."
                    </Alert>
                })}
                {move || status.get().map(|s| match s {
                    Ok(m) => view! { <p class="ok">{m}</p> }.into_any(),
                    Err(m) => view! { <p class="bad">{m}</p> }.into_any(),
                })}
                <div class="form-actions">
                    <Button loading=busy on_click=Callback::new(save)>
                        {move || if busy.get() {
                            "Saving…"
                        } else if profile_id.get().is_none() {
                            "Create profile"
                        } else {
                            "Save profile"
                        }}
                    </Button>
                    {move || profile_id.get().map(|_| view! {
                        <Button variant="default" bad=true on_click=Callback::new(delete)>"Delete"</Button>
                    })}
                </div>
            </div>
        </section>
    }
}

/// The edition-kinds registry the MovieMatcher consults (moved here from the
/// old system Config page — it's movies-specific). Built-ins can be edited but
/// not deleted.
#[component]
fn EditionKindsSection() -> impl IntoView {
    let items = RwSignal::new(Vec::<api::EditionKind>::new());
    // The list's first load, failure and Retry (SKADI-T-0698); `error` is a
    // refused save or delete.
    let load = ListLoad::new();
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // Editing target: None = closed, Some("") = adding, Some(id) = editing.
    let editing = RwSignal::new(None::<String>);
    let f_name = RwSignal::new(String::new());
    let f_tag = RwSignal::new(String::new());
    let f_patterns = RwSignal::new(String::new());

    let refresh = move || {
        spawn_local(async move {
            if let Some(list) = load.settle(api::list_edition_kinds().await) {
                let _ = items.try_set(list);
                let _ = error.try_set(None);
            }
        });
    };
    Effect::new(move |_| refresh());

    let open_add = move |()| {
        f_name.set(String::new());
        f_tag.set(String::new());
        f_patterns.set(String::new());
        editing.set(Some(String::new()));
    };

    let submit = move |()| {
        let patterns: Vec<Value> = f_patterns
            .get_untracked()
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_string()))
            .collect();
        let body = json!({
            "name": f_name.get_untracked(),
            "normalized_tag": f_tag.get_untracked(),
            "match_patterns": patterns,
        });
        let target = editing.get_untracked();
        busy.set(true);
        spawn_local(async move {
            let r = match target.as_deref() {
                Some("") | None => api::create_edition_kind(&body).await,
                Some(id) => api::update_edition_kind(id, &body).await,
            };
            busy.set(false);
            match r {
                Ok(()) => {
                    editing.set(None);
                    refresh();
                }
                Err(e) => error.set(Some(e.to_string())),
            }
        });
    };

    let rows = move || {
        items
            .get()
            .into_iter()
            .map(|k| {
                let patterns = k.match_patterns.join(", ");
                let edit_id = k.id.clone();
                let e_name = k.name.clone();
                let e_tag = k.normalized_tag.clone();
                let e_pat = patterns.clone();
                let on_edit = move |()| {
                    f_name.set(e_name.clone());
                    f_tag.set(e_tag.clone());
                    f_patterns.set(e_pat.clone());
                    editing.set(Some(edit_id.clone()));
                };
                let del_id = k.id.clone();
                let del_name = k.name.clone();
                let on_del = move |()| {
                    let del_id = del_id.clone();
                    let title = format!("Delete edition kind \"{del_name}\"?");
                    spawn_local(async move {
                        let spec = ConfirmSpec::destructive(title, "This can't be undone.");
                        if !confirm(spec).await {
                            return;
                        }
                        busy.set(true);
                        let _ = api::delete_edition_kind(&del_id).await;
                        busy.set(false);
                        refresh();
                    });
                };
                let builtin = k.builtin;
                view! {
                    <Card class:card=true>
                        <div class="card-main">
                            <strong>{k.name.clone()}</strong>
                            <span class="muted summary">{patterns}</span>
                            {builtin.then(|| view! { <Pill color=token::ICE>"built-in"</Pill> })}
                        </div>
                        <div class="card-actions">
                            <Button variant="default" size="xs" on_click=Callback::new(on_edit)>"Edit"</Button>
                            <Button variant="default" size="xs" bad=true disabled=builtin
                                on_click=Callback::new(on_del)>"Delete"</Button>
                        </div>
                    </Card>
                }
            })
            .collect_view()
    };

    let form_panel = move || {
        if editing.get().is_none() {
            return ().into_any();
        }
        view! {
            <div class="form">
                <div class="field">
                    <TextInput label="Name" placeholder="Director's Cut" value=f_name/>
                </div>
                <div class="field">
                    <TextInput label="Normalized tag (filesystem-safe)" placeholder="Directors Cut"
                        value=f_tag/>
                </div>
                <div class="field">
                    <TextInput label="Match patterns (comma-separated)" placeholder="director, dc"
                        value=f_patterns/>
                </div>
                <div class="form-actions">
                    <Button loading=busy on_click=Callback::new(submit)>
                        {move || if busy.get() { "Saving…" } else { "Save" }}
                    </Button>
                    <Button variant="default" on_click=Callback::new(move |()| editing.set(None))>
                        "Cancel"
                    </Button>
                </div>
            </div>
        }
        .into_any()
    };

    view! {
        <section class="provider-section">
            <div class="section-head">
                <div>
                    <h3>"Edition kinds"</h3>
                    <p class="muted">"The registry the matcher uses to map a release's edition tag (Director's Cut, IMAX, …). Built-ins can be edited but not deleted."</p>
                </div>
                <Button variant="default" on_click=Callback::new(open_add)>"+ Add"</Button>
            </div>
            {move || error.get().map(|e| view! { <p class="bad">{e}</p> })}
            {load.status(SkeletonKind::Cards, Callback::new(move |()| refresh()))}
            <div class="cards">{rows}</div>
            {form_panel}
        </section>
    }
}
