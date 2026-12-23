//! The app shell: a top bar (brand, daemon health, "+ Add media") and a
//! persistent left sidebar (Home / Library / Settings groups) over a routed
//! main area (SKADI-T-0071). The frame is Aurora's `AppShell` + `SideNav`
//! (SKADI-T-0717); under 768px the sidebar is a drawer behind a menu button
//! ([`AppFrame`], SKADI-T-0697). Split out of `main.rs` into the lib so the
//! bin stays a thin mount point.

use aurora_leptos::components::{
    AppShell, AuthCard, Button, Card, CenterScreen, Chip, Menu, MenuDivider, MenuItem, MenuLabel,
    Modal, PageHeader, PasswordInput, Pill, Select, SideNav, SideNavGroup, SideNavLink, SortHeader,
    Table, TextInput,
};
use aurora_leptos::tokens::token;
use aurora_leptos::widgets::Meter;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::{A, Route, Router, Routes};
use leptos_router::hooks::use_navigate;
use leptos_router::path;

use crate::activity::ActivityPage;
use crate::add::AddPage;
use crate::api;
use crate::audiobook_import::AudiobookImportPage;
use crate::audiobooks::{
    AudiobookDiscoverPage, AudiobooksConfigPage, AudiobooksPage, AuthorDetailPage, BookDetailPage,
};
use crate::config::ConfigPage;
use crate::confirm::{ConfirmDialogHost, ConfirmSpec, confirm};
use crate::import::LibraryImportPage;
use crate::library_toolbar::{local_get, local_set};
use crate::loading::{ListLoad, SkeletonKind};
use crate::movies::{MovieDetailPage, MoviesConfigPage, MoviesPage};
use crate::settings::{ProviderSection, indexer_spec};
use crate::tv::{SeriesDetailPage, TvPage};
use crate::tv_import::TvImportPage;
use crate::ui::{LevelDot, tone};

/// Result of the startup health probe, rendered in the shell.
#[derive(Clone)]
enum HealthState {
    Pending,
    Ok(String),
    Err(String),
}

/// Shared "domains changed" trigger. The Config domains toggle bumps it; the
/// persistent [`Sidebar`] (which never remounts) reads it so an enabled domain
/// appears in the nav immediately, without a page reload.
#[derive(Clone, Copy)]
pub struct DomainsVersion(pub RwSignal<u32>);

/// The sign-in page (SKADI-T-0621).
///
/// Shown when a request has come back `401` — which covers both "this browser
/// has never signed in" and "its token was revoked". An **open-mode** daemon
/// never answers `401`, so it never appears there, which is the whole reason
/// the gate keys off the flag rather than off whether a token is stored.
#[component]
fn LoginPage() -> impl IntoView {
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    let submit = move || {
        let (u, p) = (username.get_untracked(), password.get_untracked());
        if u.trim().is_empty() || p.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match crate::api::login(u.trim(), &p).await {
                // A full reload is the simplest correct thing: every page's
                // data was fetched (or refused) under the old credential.
                Ok(_) => {
                    let _ = window().location().reload();
                }
                Err(e) => {
                    busy.set(false);
                    password.set(String::new());
                    error.set(Some(e.to_string()));
                }
            }
        });
    };

    use wasm_bindgen::JsCast;
    // The name field takes the focus on arrival (Aurora's TextInput has no
    // autofocus attribute).
    Effect::new(move |_| {
        if let Some(el) = document()
            .get_element_by_id("login-user")
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = el.focus();
        }
    });

    // Aurora's sign-in frame and fields (SKADI-T-0719).
    view! {
        <CenterScreen>
            <AuthCard title="Skadi" sub="Sign in to your household account."
                brand=Box::new(|| view! { <Snowflake/> }.into_any())>
                <form class="login-form" on:submit=move |ev| { ev.prevent_default(); submit() }>
                    <TextInput label="Name" id="login-user" value=username
                        autocomplete="username" spellcheck=false/>
                    <PasswordInput label="Password" id="login-pass" value=password
                        autocomplete="current-password"/>
                    {move || error.get().map(|e| view! { <p class="bad" role="alert">{e}</p> })}
                    <Button button_type="submit" loading=busy class:login-submit=true>
                        {move || if busy.get() { "Signing in…" } else { "Sign in" }}
                    </Button>
                </form>
            </AuthCard>
        </CenterScreen>
    }
}

#[component]
pub fn App() -> impl IntoView {
    // The theme state, once at the root (SKADI-T-0720): the toggle on the
    // Settings pages reads it. The init script in index.html has already set
    // the stored choice on <html>.
    // Before the router mounts: note each Back / Forward (SKADI-T-0819).
    crate::library_url::install();
    aurora_leptos::theme::provide_theme();
    // Aurora's toast queue (SKADI-T-0719): views show a result with
    // `use_context::<Toaster>()`; one ToastStack below draws them.
    aurora_leptos::components::provide_toaster();
    // Provided once at the shell so any view can request a sidebar refresh.
    provide_context(DomainsVersion(RwSignal::new(0)));

    // Polled rather than pushed: the flag is set deep inside `api`, where no
    // reactive scope is in hand (SKADI-T-0474 set this shape up).
    let needs_login = RwSignal::new(crate::api::auth_expired());
    Effect::new(move |_| {
        let handle = gloo_timers::callback::Interval::new(500, move || {
            needs_login.set(crate::api::auth_expired());
        });
        handle.forget();
    });

    // One dialog host for every `confirm::confirm` in the app (SKADI-T-0694).
    view! {
        <Show when=move || needs_login.get() fallback=Shell>
            <LoginPage/>
        </Show>
        <ConfirmDialogHost/>
        <aurora_leptos::components::ToastStack/>
    }
}

/// The signed-in console.
#[component]
fn Shell() -> impl IntoView {
    // Fetched once here, above the router, so the sidebar and every section
    // strip agree on who is signed in without a `/me` call apiece.
    let role = RwSignal::new(None::<String>);
    provide_context(crate::subnav::RoleCtx(role));
    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            if let Ok(m) = api::me().await {
                role.set(Some(m.role));
                // Playback progress (SKADI-T-0816): send, once, what this
                // browser held before it knew the server, then take what the
                // server has that is later than this browser's copies. In
                // that order: after the read the browser also holds the
                // server's own places, and to send those back would write
                // over a row with less (no length, a shorter card).
                crate::progress::upload_local_once().await;
                crate::progress::sync_down().await;
            }
        });
    });
    view! {
        <Router>
            <AppFrame>
                // `transition`: the router changes the page inside a view
                // transition, so a page change cross-fades and a tile's
                // poster grows into the poster of its page (SKADI-T-0826).
                // A browser with no view transitions changes the page as
                // before.
                <Routes transition=true fallback=|| view! { <p>"Not found"</p> }>
                    <Route path=path!("/") view=crate::home::HomePage/>
                    <Route path=path!("/overview") view=crate::dashboard::OverviewPage/>
                    <Route path=path!("/add") view=AddPage/>
                    <Route path=path!("/setup") view=crate::setup::SetupPage/>
                    <Route path=path!("/activity") view=ActivityPage/>
                    <Route path=path!("/new") view=crate::new_imports::NewImportsPage/>
                    <Route path=path!("/wanted") view=crate::wanted::WantedPage/>
                    <Route path=path!("/players") view=crate::offline::PlayersPage/>
                    <Route path=path!("/upload") view=crate::upload::UploadPage/>
                    <Route path=path!("/movies") view=MoviesPage/>
                    <Route path=path!("/movies/import") view=LibraryImportPage/>
                    <Route path=path!("/movies/config") view=MoviesConfigPage/>
                    // Dynamic last; leptos_router ranks static segments higher
                    // so /movies/import and /movies/config still win.
                    <Route path=path!("/movies/:id") view=MovieDetailPage/>
                    <Route path=path!("/tv") view=TvPage/>
                    <Route path=path!("/tv/import") view=TvImportPage/>
                    // Dynamic last so any future static /tv/* still wins.
                    <Route path=path!("/tv/:id") view=SeriesDetailPage/>
                    <Route path=path!("/audiobooks") view=AudiobooksPage/>
                    <Route path=path!("/audiobooks/import") view=AudiobookImportPage/>
                    <Route path=path!("/audiobooks/config") view=AudiobooksConfigPage/>
                    <Route path=path!("/audiobooks/discover") view=AudiobookDiscoverPage/>
                    <Route path=path!("/audiobooks/authors/:id") view=AuthorDetailPage/>
                    // Dynamic last; static /audiobooks/config &
                    // /audiobooks/authors/:id rank higher so they still win.
                    <Route path=path!("/audiobooks/:id") view=BookDetailPage/>
                    <Route path=path!("/listen") view=crate::offline::ListenPage/>
                    <Route path=path!("/listen/:id/:fid") view=crate::player::PlayerPage/>
                    <Route path=path!("/watch/movie/:id/:eid") view=crate::watch::WatchMoviePage/>
                    <Route path=path!("/watch/tv/:id/:eid") view=crate::watch::WatchEpisodePage/>
                    <Route path=path!("/indexers") view=IndexersPage/>
                    <Route path=path!("/downloaders") view=DownloadersPage/>
                    <Route path=path!("/config") view=ConfigPage/>
                    <Route path=path!("/household") view=crate::household::HouseholdPage/>
                    <Route path=path!("/naming") view=crate::naming::NamingPage/>
                    <Route path=path!("/importlists") view=crate::import_lists::ImportListsPage/>
                    <Route path=path!("/system") view=crate::system::SystemPage/>
                    <Route path=path!("/library-details") view=crate::library_details::LibraryDetailsPage/>
                    <Route path=path!("/preferences") view=crate::preferences::PreferencesPage/>
                </Routes>
            </AppFrame>
        </Router>
    }
}

/// The `id` of the sidebar `<nav>` (Aurora's `SideNav`).
pub const NAV_ID: &str = "app-nav";

/// The `id` of the routed `<main>`; the skip link's target (SKADI-T-0700).
pub const MAIN_ID: &str = "main";

/// After a route change: focus `<main>`, unless the new page already put the
/// focus inside it.
fn focus_main_after_navigation() {
    use wasm_bindgen::JsCast;
    let Some(main) = document()
        .get_element_by_id(MAIN_ID)
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    else {
        return;
    };
    let inside = document()
        .active_element()
        .is_some_and(|a| a.is_connected() && main.contains(Some(&a)));
    if !inside {
        let _ = main.focus();
    }
}

/// The skip link moves focus to `<main>` itself. It does not change the URL:
/// the router would read `#main` as a navigation.
fn skip_to_main(ev: leptos::ev::MouseEvent) {
    use wasm_bindgen::JsCast;
    ev.prevent_default();
    if let Some(main) = document()
        .get_element_by_id(MAIN_ID)
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = main.focus();
    }
}

/// Whether a sidebar link is the current area: `/` only on `/`, any other
/// link on its own path and the paths under it (`/movies` on `/movies/42`).
/// The rule `leptos_router`'s `<A>` used before SKADI-T-0717.
#[must_use]
pub fn nav_active(href: &str, path: &str) -> bool {
    let path = path
        .strip_suffix('/')
        .filter(|p| !p.is_empty())
        .unwrap_or(path);
    if href == "/" {
        return path == "/";
    }
    path == href
        || path
            .strip_prefix(href)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The shell's frame: Aurora's `AppShell` (SKADI-T-0717) with Skadi's brand
/// and top-bar tools in its header, the [`Sidebar`] as its `SideNav`, and the
/// routed pages in its `<main>`.
///
/// Aurora does the responsive part (SKADI-T-0697): under 768px the sidebar is
/// a drawer behind the menu button, which has `aria-expanded` /
/// `aria-controls`; focus moves to its first link, Tab stays inside it, and
/// Esc, a click on the scrim or a click on a link closes it (Esc gives focus
/// back to the menu button). Since Aurora 0.6 it also closes the drawer when
/// the window grows past the breakpoint, locks the page scroll under the open
/// drawer, and gives `<main>` the `main` id, class and `tabindex="-1"`.
/// Skadi adds:
/// - a skip link before the frame, the first Tab stop (SKADI-T-0700);
/// - focus to `<main>` after a route change, and the drawer closed then.
///
/// Skadi keeps its own skip link, not Aurora's `skip_link`: Aurora's is a
/// plain `<a href="#main">`, which `leptos_router` takes as a navigation (the
/// URL gets `#main`) and the focus does not move.
///
/// Must sit inside a `<Router>` (it watches the location).
#[component]
pub fn AppFrame(children: Children) -> impl IntoView {
    // The drawer's open state, Aurora's `nav_open`: the frame closes it.
    let nav_open = RwSignal::new(false);

    // A new page closes the drawer and takes the keyboard focus to <main>
    // (SKADI-T-0700): the link that was used stays in the sidebar, or is gone
    // with the old page, and Tab would start again from the top. The first
    // run only records the path.
    let location = leptos_router::hooks::use_location();
    Effect::new(move |prev: Option<String>| {
        let path = location.pathname.get();
        // Each page has its own title (SKADI-T-0818). A detail page sets the
        // name of its item after this, when the item loads.
        if prev.as_deref() != Some(path.as_str()) {
            crate::library_url::on_route(&path);
            crate::ui::set_page_title(crate::ui::route_title(&path).unwrap_or(""));
        }
        if prev.is_some_and(|p| p != path) {
            if nav_open.get_untracked() {
                nav_open.set(false);
            }
            request_animation_frame(focus_main_after_navigation);
        }
        path
    });

    view! {
        <a class="skip-link" href=format!("#{MAIN_ID}") on:click=skip_to_main>
            "Skip to content"
        </a>
        <AppShell
            brand=std::sync::Arc::new(|| view! { <Snowflake/><span class="brand-name">"Skadi"</span> }.into_any())
            header=Box::new(|| view! { <TopBarTools/> }.into_any())
            navbar=Box::new(|| view! { <Sidebar/> }.into_any())
            nav_open=nav_open
            main_id=MAIN_ID
            main_class="main"
        >
            <crate::shortcuts::ShortcutsHost/>
            {children()}
        </AppShell>
    }
}

/// The right of the top bar: the daemon's health, for an account that may
/// add the primary "+ Add media", and for every role the account menu
/// (SKADI-T-0822).
#[component]
fn TopBarTools() -> impl IntoView {
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let can_contribute = move || {
        matches!(
            role_ctx.and_then(|r| r.get()).as_deref(),
            Some("admin") | Some("contributor")
        )
    };
    // A `Callback` rather than a bare closure: the button renders inside a
    // reactive closure, and a plain closure that moves `navigate` would make
    // the enclosing view `FnOnce`.
    let navigate = use_navigate();
    let go_add = Callback::new(move |()| navigate("/add", Default::default()));
    view! {
        <div class="topbar-tools">
            // One search for the whole library (SKADI-T-0823). It also
            // offers what the catalog has to add, so "Add media" is a
            // plain icon now.
            <crate::search::GlobalSearch/>
            <HealthBadge/>
            {move || can_contribute().then(|| view! {
                <Button variant="subtle" on_click=go_add class:add-media=true
                    title="Add media" aria_label="Add media">"+"</Button>
            })}
            <AccountMenu/>
        </div>
    }
}

/// The account menu (SKADI-T-0822): who is signed in, your own preferences,
/// your password, and the way out, in one place.
///
/// Before it, the bar had a gear to a page called "Settings" that held only
/// the theme, the sidebar had another "Settings" for the admin, and the
/// password and "Sign out" sat in the sidebar's footer (SKADI-T-0621,
/// SKADI-T-0723).
///
/// In open mode `/me` answers as the synthetic operator and there is no
/// credential to change or drop: the menu then holds the name and the
/// preferences only.
#[component]
fn AccountMenu() -> impl IntoView {
    let me = RwSignal::new(None::<crate::api::Member>);
    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            if let Ok(m) = crate::api::me().await {
                let _ = me.try_set(Some(m));
            }
        });
    });
    let changing = RwSignal::new(false);
    let signed_in = crate::api::is_signed_in();
    view! {
        // Workaround, Aurora defect: Aurora 0.6 has no gear or person icon,
        // so the glyph the library pages use, named for screen readers.
        <Menu aria_label="Account" align="end" trigger_class="cl-btn cl-btn--subtle topbar-account"
            trigger=Box::new(|| view! { <span aria-hidden="true">"⚙"</span> }.into_any())>
            {move || me.get().map(|m| view! {
                <MenuLabel>
                    <span class="account-name">{m.name.clone()}</span>
                    <span class="account-role mono">{m.role.clone()}</span>
                </MenuLabel>
            })}
            <MenuItem href=crate::preferences::PREFERENCES_PATH>"Preferences"</MenuItem>
            {signed_in.then(|| view! {
                <MenuItem on_click=Callback::new(move |()| changing.set(true))>"Change password"</MenuItem>
                <MenuDivider/>
                <MenuItem danger=true on_click=Callback::new(move |()| {
                    leptos::task::spawn_local(async move {
                        crate::api::logout().await;
                        let _ = window().location().reload();
                    });
                })>"Sign out"</MenuItem>
            })}
        </Menu>
        // Aurora's Modal (SKADI-T-0719); the form starts fresh each time.
        <Modal open=changing title="Change password" size="sm">
            {move || changing.get().then(|| view! { <ChangePassword on_done=move || changing.set(false)/> })}
        </Modal>
    }
}

/// Change your own password (SKADI-T-0626). Everyone gets this, whatever their
/// role — a password the operator minted and handed over is one the person
/// should be able to replace with something only they know.
#[component]
fn ChangePassword<F>(on_done: F) -> impl IntoView
where
    F: Fn() + Copy + Send + Sync + 'static,
{
    let current = RwSignal::new(String::new());
    let next = RwSignal::new(String::new());
    let confirm = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let done = RwSignal::new(false);
    let busy = RwSignal::new(false);

    let submit = move || {
        let (c, n, k) = (
            current.get_untracked(),
            next.get_untracked(),
            confirm.get_untracked(),
        );
        if n != k {
            error.set(Some("Those two do not match.".into()));
            return;
        }
        if n.trim().len() < 6 {
            error.set(Some("Use at least 6 characters.".into()));
            return;
        }
        busy.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match crate::api::change_password(&c, n.trim()).await {
                Ok(()) => {
                    busy.set(false);
                    done.set(true);
                    current.set(String::new());
                    next.set(String::new());
                    confirm.set(String::new());
                }
                Err(e) => {
                    busy.set(false);
                    error.set(Some(e.to_string()));
                }
            }
        });
    };

    view! {
        <form class="pw-form" on:submit=move |ev| { ev.prevent_default(); submit() }>
            {move || if done.get() {
                view! {
                    <p class="ok">"Password changed. Your other devices have been signed out."</p>
                    <div class="form-actions">
                        <Button variant="default" button_type="button"
                            on_click=Callback::new(move |()| on_done())>"Close"</Button>
                    </div>
                }.into_any()
            } else {
                view! {
                    <PasswordInput label="Current password" value=current
                        autocomplete="current-password"/>
                    <PasswordInput label="New password" value=next autocomplete="new-password"/>
                    <PasswordInput label="New password again" value=confirm
                        autocomplete="new-password"/>
                    {move || error.get().map(|e| view! { <p class="bad" role="alert">{e}</p> })}
                    <div class="form-actions">
                        <Button button_type="submit" loading=busy>"Change it"</Button>
                        <Button variant="default" button_type="button"
                            on_click=Callback::new(move |()| on_done())>"Cancel"</Button>
                    </div>
                }.into_any()
            }}
        </form>
    }
}

/// Sidebar label + route for a domain, by its `kind`. `None` for a kind with no
/// front-end view (so we don't render a dead link).
fn domain_nav(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "movie" => Some(("Movies", "/movies")),
        "series" => Some(("TV", "/tv")),
        "audiobook" => Some(("Audiobooks", "/audiobooks")),
        _ => None,
    }
}

/// The persistent left navigation: grouped sections, then who is signed in
/// and the root-folder usage. The Library group lists only **enabled** domains
/// (from `/domains`), so it agrees with the dashboard — a disabled domain is enabled under Config → Domains,
/// after which its link appears (SKADI-T-0143 follow-up).
#[component]
fn Sidebar() -> impl IntoView {
    let domains = RwSignal::new(Vec::<api::Domain>::new());
    let movie_count = RwSignal::new(None::<usize>);
    let series_count = RwSignal::new(None::<usize>);
    let book_count = RwSignal::new(None::<usize>);
    let roots = RwSignal::new(Vec::<api::RootFolder>::new());

    // Read before the fetches below, because it gates them. The API has
    // enforced these since SKADI-T-0625; the sidebar was still *asking*, so a
    // read-only member's console fired a 403 on every page load
    // (operator report, 2026-09-24).
    let role_ctx = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let role = move || role_ctx.and_then(|r| r.get());
    let is_admin = move || role().as_deref() == Some("admin");
    let can_contribute = move || matches!(role().as_deref(), Some("admin") | Some("contributor"));
    // Re-fetch on mount and whenever the shared version bumps (a domain toggle in
    // Config), so the nav reflects enable/disable without a reload.
    let version = use_context::<DomainsVersion>();
    Effect::new(move |_| {
        if let Some(DomainsVersion(v)) = version {
            v.track();
        }
        spawn_local(async move {
            if let Ok(d) = api::list_domains().await {
                domains.set(d);
            }
        });
    });
    // Library counts + root-folder usage for the nav badges + footer bars.
    Effect::new(move |_| {
        spawn_local(async move {
            if let Ok(m) = api::list_movies().await {
                movie_count.set(Some(m.len()));
            }
            if let Ok(s) = api::list_series().await {
                series_count.set(Some(s.len()));
            }
            if let Ok(b) = api::list_books(None, None).await {
                book_count.set(Some(b.len()));
            }
            // `/root-folders` is admin-only. Asking as anyone else is a
            // guaranteed 403 in the console and an empty meter either way.
            if is_admin()
                && let Ok(r) = api::root_folders().await
            {
                roots.set(r);
            }
        });
    });

    let location = leptos_router::hooks::use_location();
    let active = move |href: &'static str| {
        Signal::derive(move || nav_active(href, &location.pathname.get()))
    };

    let library_links = move || {
        let enabled: Vec<_> = domains.get().into_iter().filter(|d| d.enabled).collect();
        if enabled.is_empty() {
            return ().into_any();
        }
        let links = enabled
            .into_iter()
            .filter_map(|d| {
                let (label, href) = domain_nav(&d.kind)?;
                // The square marker per domain: ice (movies), gold (TV),
                // teal (audiobooks).
                let (marker, count) = match d.kind.as_str() {
                    "movie" => (token::ICE, movie_count),
                    "series" => (token::GOLD, series_count),
                    "audiobook" => (token::TEAL, book_count),
                    _ => (token::MUTED, RwSignal::new(None)),
                };
                Some(view! {
                    <SideNavLink
                        href=href
                        active=active(href)
                        marker=marker
                        count=Signal::derive(move || count.get())
                    >
                        {label}
                    </SideNavLink>
                })
            })
            .collect_view();
        view! { <SideNavGroup label="Library">{links}</SideNavGroup> }.into_any()
    };

    let storage = move || {
        roots
            .get()
            .into_iter()
            .map(|r| {
                let pct = match (r.total_bytes, r.free_bytes) {
                    (Some(total), Some(free)) if total > 0 => {
                        ((total.saturating_sub(free)) as f64 / total as f64 * 100.0).round() as u64
                    }
                    _ => 0,
                };
                // Severity by fill (SKADI-T-0347): a media box at 92% is a
                // near-failure, not a calm accent-blue bar. ok <75, warn 75-90,
                // bad >90.
                let sev = if pct > 90 {
                    "bad"
                } else if pct >= 75 {
                    "warn"
                } else {
                    "ok"
                };
                // Aurora's Meter (SKADI-T-0719); a calm ice bar until it fills.
                let color = if sev == "ok" { token::ICE } else { tone(sev) };
                let label = format!("{} used", r.path);
                view! {
                    <div class="storage-row">
                        <div class="storage-row-head mono">
                            <span class="storage-path">{r.path.clone()}</span>
                            <span class=format!("storage-pct {sev}")>{pct}"%"</span>
                        </div>
                        <Meter value=pct as f64 color=color label=label/>
                    </div>
                }
            })
            .collect_view()
    };

    // Which areas this account can actually reach (SKADI-T-0627). The API has
    // gated these since SKADI-T-0625, but the sidebar offered them to everyone
    // and let the 403 do the talking. Four links is little enough that a dead
    // one is conspicuous, so ask first. The role comes from the shell, which
    // sits above the router and so can hand the same answer to the section
    // strips on the pages.
    //
    // Aurora's SideNav (SKADI-T-0717). The `nav` class and the id are the
    // hooks the tests use. A click on a link closes the narrow drawer
    // (Aurora's AppShell does that).
    view! {
        <SideNav
            label="Main"
            footer=Box::new(move || view! {
                // Disk usage only: who is signed in, the password and the way
                // out are in the account menu of the top bar (SKADI-T-0822).
                <div class="nav-footer">
                    {storage}
                </div>
            }.into_any())
            {..}
            id=NAV_ID
            class:nav=true
        >
            // One entry per *area*, not per page (SKADI-T-0627). Wanted and
            // the running hunts share an Activity strip; everything that
            // configures skadi sits behind Settings — each as a section
            // strip on the page itself, so deep links still work.
            <SideNavGroup>
                <SideNavLink href="/" active=active("/")>"Home"</SideNavLink>
                // What is new in the library, for every role (SKADI-T-0745).
                <SideNavLink href="/new" active=active("/new")>"New"</SideNavLink>
                // A contributor can see what is still missing but not the
                // hunter's internals, so their Activity link is Wanted.
                {move || is_admin().then(|| view! {
                    // Lit on every page of the Activity strip the admin gets
                    // there from, the Overview too (SKADI-T-0815).
                    <SideNavLink href="/activity" active=Signal::derive(move || {
                        let path = location.pathname.get();
                        nav_active("/activity", &path) || nav_active(crate::home::OVERVIEW_PATH, &path)
                    })>"Activity"</SideNavLink>
                })}
                {move || (!is_admin() && can_contribute()).then(|| view! {
                    <SideNavLink href="/wanted" active=active("/wanted")>"Wanted"</SideNavLink>
                })}
            </SideNavGroup>
            {library_links}
            {move || is_admin().then(|| view! {
                <SideNavGroup>
                    <SideNavLink href="/indexers" active=active("/indexers")>"Settings"</SideNavLink>
                </SideNavGroup>
            })}
        </SideNav>
    }
}

/// The Skadi mark — a 6-point snowflake/asterisk (3 crossing strokes), the brand
/// accent. Inline SVG so there's no raster asset (SKADI-I-0035).
#[component]
fn Snowflake() -> impl IntoView {
    view! {
        <svg
            class="brand-mark"
            width="20"
            height="20"
            viewBox="0 0 24 24"
            fill="none"
            stroke="var(--brand-stroke)"
            stroke-width="1.7"
            stroke-linecap="round"
        >
            <line x1="12" y1="3" x2="12" y2="21"></line>
            <line x1="4.2" y1="7.5" x2="19.8" y2="16.5"></line>
            <line x1="19.8" y1="7.5" x2="4.2" y2="16.5"></line>
        </svg>
    }
}

/// Calls `/api/v1/health` on mount and shows the daemon status + version.
#[component]
fn HealthBadge() -> impl IntoView {
    let (state, set_state) = signal(HealthState::Pending);

    spawn_local(async move {
        match api::health().await {
            Ok(h) => set_state.set(HealthState::Ok(h.version)),
            Err(e) => set_state.set(HealthState::Err(e.to_string())),
        }
    });

    view! {
        <div class="daemon-line mono">
            {move || match state.get() {
                HealthState::Pending => {
                    view! {
                        <LevelDot level="muted"/>
                        <span class="muted">"checking daemon…"</span>
                    }
                        .into_any()
                }
                HealthState::Ok(version) => {
                    view! {
                        <LevelDot level="ok"/>
                        <span class="ok">"daemon ok"</span>
                        <span class="faint">" · v" {version}</span>
                    }
                        .into_any()
                }
                HealthState::Err(msg) => {
                    view! {
                        <LevelDot level="bad"/>
                        <span class="bad">"daemon unreachable: " {msg}</span>
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

/// Indexers (system-wide) — Torznab providers.
#[component]
pub fn IndexersPage() -> impl IntoView {
    view! {
        <crate::subnav::SubNav/>
        <ProviderSection spec=indexer_spec()/>
    }
}

/// Downloaders (system-wide). Skadi ships a single **zero-config built-in**
/// downloader — the VPN-isolated DB-queue worker — so this page is a one-click
/// register rather than a kind selector + form (SKADI-T-0097). The built-in
/// needs no host or secret; its download paths default and are editable only
/// via the settings API.
#[component]
pub fn DownloadersPage() -> impl IntoView {
    // The skadi torrent worker is the *only* downloader — auto-registered on boot,
    // zero-config — so this page is its control surface: engine status + the live
    // torrent list (SKADI-T-0170 / I-0041). The engine status reads the worker's
    // own DB heartbeat (SKADI-T-0288), so it reflects the actual worker *process*,
    // not whether a downloader is registered — truthful even when idle or down.
    let engine = RwSignal::new(None::<api::WorkerStatus>);
    let vpn = RwSignal::new(None::<api::VpnStatus>);
    let loaded = RwSignal::new(false);
    let alive = RwSignal::new(true);
    Effect::new(move |_| {
        spawn_local(async move {
            loop {
                if let Ok(w) = api::worker_status().await {
                    engine.set(Some(w));
                }
                if let Ok(v) = api::vpn_status().await {
                    vpn.set(Some(v));
                }
                loaded.set(true);
                gloo_timers::future::TimeoutFuture::new(3000).await;
                if !alive.try_get_untracked().unwrap_or(false) {
                    break;
                }
            }
        });
    });
    on_cleanup(move || alive.set(false));

    // gluetun VPN tunnel state — the worker is VPN-isolated and the tunnel is
    // always-on (gluetun's firewall is the structural kill-switch), so this just
    // *confirms* it's up and shouts if it ever isn't. Read-only by design — no
    // control to disable it (SKADI-T-0292).
    let vpn_panel = move || match vpn.get() {
        None => ().into_any(),
        Some(v) if !v.reachable => view! {
            <Card class:vpn-panel=true>
                <LevelDot level="muted"/>
                <div class="vpn-text"><strong>"VPN status unavailable"</strong>
                    <span class="muted vpn-sub">"gluetun control API unreachable"</span>
                </div>
            </Card>
        }
        .into_any(),
        Some(v) => {
            let connected = v.connected;
            let loc = match (v.city.clone(), v.country.clone()) {
                (Some(c), Some(co)) => format!("{c}, {co}"),
                (_, Some(co)) => co,
                _ => "location unknown".into(),
            };
            let ip = v.exit_ip.clone().unwrap_or_default();
            let sub = if connected {
                format!("exit {ip} · {loc} · kill-switch armed (egress is the tunnel)")
            } else {
                "tunnel down — the worker's egress is blocked, no leak (kill-switch holding)".into()
            };
            let title = if connected {
                "VPN connected"
            } else {
                "VPN disconnected"
            };
            let dot = if connected { "ok" } else { "bad" };
            view! {
                <Card class:vpn-panel=true class:ok=connected class:bad=!connected>
                    <LevelDot level=dot/>
                    <div class="vpn-text">
                        <strong>{title}</strong>
                        <span class="muted mono vpn-sub">{sub}</span>
                    </div>
                </Card>
            }
            .into_any()
        }
    };

    let engine_card = move || match engine.get() {
        None => {
            let msg = if loaded.get() {
                "Worker status unavailable"
            } else {
                "Checking the torrent worker…"
            };
            view! {
                <Card class:dl-engine=true>
                    <LevelDot level="muted"/>
                    <div class="dl-engine-text"><strong>{msg}</strong></div>
                </Card>
            }
            .into_any()
        }
        Some(w) if w.running => {
            let seen = w
                .age_secs
                .map(|a| format!("last beat {a}s ago"))
                .unwrap_or_else(|| "alive".into());
            let ver = w
                .version
                .clone()
                .map(|v| format!(" · v{v}"))
                .unwrap_or_default();
            let disk = fmt_free_disk(w.free_bytes, w.total_bytes);
            view! {
                <Card class:dl-engine=true class:ok=true>
                    <LevelDot level="ok"/>
                    <div class="dl-engine-text">
                        <strong>"Torrent worker running"</strong>
                        <span class="muted mono dl-engine-sub">{format!("{seen}{ver} · VPN-isolated{disk}")}</span>
                    </div>
                </Card>
            }
            .into_any()
        }
        Some(w) => {
            let detail = match w.age_secs {
                Some(a) => format!("no heartbeat in {a}s"),
                None => "never checked in".into(),
            };
            view! {
                <Card class:dl-engine=true class:bad=true>
                    <LevelDot level="bad"/>
                    <div class="dl-engine-text">
                        <strong>"Torrent worker not running"</strong>
                        <span class="muted dl-engine-sub">
                            {format!("{detail} — new downloads can't start until it's back. It's VPN-isolated, so a down tunnel keeps it from starting.")}
                        </span>
                    </div>
                </Card>
            }
            .into_any()
        }
    };

    view! {
        <crate::subnav::SubNav/>
        <PageHeader title="Downloads" class:page-header=true/>
        <div class="dl-view">
            {vpn_panel}
            {engine_card}
            <DownloadsSection/>
            <DownloadSettingsForm/>
        </div>
    }
}

/// Human download/upload rate, e.g. `1.2 MB/s`; `—` when unknown / zero. Pure.
fn fmt_speed(bps: Option<i64>) -> String {
    match bps {
        Some(b) if b > 0 => format!("{}/s", crate::movies::size_human(b as u64)),
        _ => "—".to_string(),
    }
}

/// Human ETA, e.g. `45s`, `2m 30s`, `1h 05m`; `—` when unknown. Pure.
fn fmt_eta(secs: Option<i64>) -> String {
    match secs {
        Some(s) if s > 0 => {
            let s = s as u64;
            if s >= 3600 {
                format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
            } else if s >= 60 {
                format!("{}m {:02}s", s / 60, s % 60)
            } else {
                format!("{s}s")
            }
        }
        _ => "—".to_string(),
    }
}

/// The "Added" cell of a Downloads row: the age of `created_at` at `now_ms`.
fn added_label(created_at: Option<&str>, now_ms: f64) -> String {
    let secs = created_at
        .map(js_sys::Date::parse)
        .filter(|t| !t.is_nan())
        .map(|t| (now_ms - t) / 1000.0);
    crate::downloads::age_label(secs)
}

/// The "Stalled" / "Error" badge of a download row (SKADI-T-0687), from
/// [`crate::downloads::row_badge`]; nothing for a healthy row.
fn row_badge_view(d: &api::Download) -> Option<AnyView> {
    // Seconds since the row went stalled, for the tooltip (SKADI-T-0708).
    let stalled_for = d
        .stalled_at
        .as_deref()
        .map(js_sys::Date::parse)
        .filter(|t| !t.is_nan())
        .map(|t| (js_sys::Date::now() - t) / 1000.0);
    crate::downloads::row_badge_at(d, stalled_for).map(|b| {
        let cls = format!("dl-badge {}", b.level);
        view! {
            <span class=cls title=b.title><Pill color=tone(b.level)>{b.label}</Pill></span>
        }
        .into_any()
    })
}

/// `" · 1.2 TB free of 4.0 TB"` free-space suffix for the engine card; empty when
/// the download path's space is unknown. Pure.
fn fmt_free_disk(free: Option<u64>, total: Option<u64>) -> String {
    match (free, total) {
        (Some(f), Some(t)) if t > 0 => format!(
            " · {} free of {}",
            crate::movies::size_human(f),
            crate::movies::size_human(t)
        ),
        (Some(f), _) => format!(" · {} free", crate::movies::size_human(f)),
        _ => String::new(),
    }
}

/// Live "Active downloads" list for the Downloaders page (SKADI-T-0166): polls
/// `/downloads` and renders per-torrent progress + speed / ETA / peers / ratio.
#[component]
fn DownloadsSection() -> impl IntoView {
    use crate::downloads::{
        self as dlm, BulkAction, RowState, SelectAll, SortKey, SortState, StateFilter,
    };
    use crate::movies::size_human;
    use std::collections::{HashMap, HashSet};

    let jobs = RwSignal::new(Vec::<api::Download>::new());
    // acquirable-ref -> (title, media tag), so a job shows a name + FILM/BOOK chip.
    let titles = RwSignal::new(HashMap::<String, (String, &'static str)>::new());
    // First load, failure and Retry (SKADI-T-0698).
    let load = ListLoad::new();
    let alive = RwSignal::new(true);

    // Filter chip and sort state (SKADI-T-0686; sorting SKADI-T-0370). Held in
    // their own signals, apart from the polled rows, so a poll refresh keeps the
    // selection; remembered in localStorage like the Seeding accordion.
    let filter = RwSignal::new(StateFilter::from_key(
        local_get(dlm::FILTER_STORAGE_KEY).as_deref(),
    ));
    let active_sort = RwSignal::new(SortState::decode(
        local_get(dlm::ACTIVE_SORT_STORAGE_KEY).as_deref(),
    ));
    let seeding_sort = RwSignal::new(SortState::decode(
        local_get(dlm::SEEDING_SORT_STORAGE_KEY).as_deref(),
    ));

    // Multi-select (SKADI-T-0688): the ids of the selected active rows, in a
    // signal apart from the polled rows so a poll keeps it. Pruned on each poll
    // to the rows still in the active table.
    let selected = RwSignal::new(dlm::Selection::new());
    let bulk_busy = RwSignal::new(false);
    let bulk_msg = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let pruned = jobs.with(|js| selected.with_untracked(|s| dlm::prune_selection(s, js)));
        if selected.with_untracked(|s| *s != pruned) {
            selected.set(pruned);
        }
    });

    // Re-fetch the list now (after a control action), so the UI reflects it without
    // waiting for the next poll tick.
    let refetch = move || {
        spawn_local(async move {
            if let Some(d) = load.settle(api::list_downloads().await) {
                let _ = jobs.try_set(d);
            }
        });
    };

    Effect::new(move |_| {
        spawn_local(async move {
            let mut map = HashMap::<String, (String, &'static str)>::new();
            if let Ok(ms) = api::list_movies().await {
                for m in ms {
                    let t = m.title.clone();
                    for e in m.editions {
                        map.insert(e.id, (t.clone(), "FILM"));
                    }
                }
            }
            if let Ok(bs) = api::list_books(None, None).await {
                for b in bs {
                    let t = b.title.clone();
                    for f in b.files {
                        map.insert(f.id, (t.clone(), "BOOK"));
                    }
                }
            }
            titles.set(map);
        });
        // Server push while the tab is visible (SKADI-T-0711): the daemon's one
        // poller sends the list when it changes. If the stream cannot open or
        // drops, the ~2 s poll (SKADI-T-0693) runs until it reconnects.
        spawn_local(crate::live_poll::stream_while_visible(
            move || alive.try_get_untracked().unwrap_or(false),
            "downloads",
            move |topic, data| {
                if topic == "downloads"
                    && let Some(d) = load.settle(serde_json::from_str::<Vec<api::Download>>(data))
                {
                    let _ = jobs.try_set(d);
                }
            },
            move || async move {
                if let Some(d) = load.settle(api::list_downloads().await) {
                    let _ = jobs.try_set(d);
                }
            },
        ));
    });
    on_cleanup(move || alive.set(false));

    // The rows on show: filtered by the chip, split into the active table and the
    // Seeding list, each sorted by its own header (pure: `downloads::visible`).
    let shown = Memo::new(move |_| {
        let names = titles.get();
        let name = |d: &api::Download| {
            names
                .get(&d.acquirable_ref)
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| d.acquirable_ref.clone())
        };
        dlm::visible(
            &jobs.get(),
            filter.get(),
            active_sort.get(),
            seeding_sort.get(),
            &name,
        )
    });

    // A sort control of the Seeding list (the active table has Aurora's
    // SortHeader cells).
    let sort_header = move |sort: RwSignal<SortState>,
                            storage_key: &'static str,
                            key: SortKey,
                            label: &'static str| {
        let on_click = Callback::new(move |()| {
            let next = sort.get_untracked().clicked(key);
            sort.set(next);
            local_set(storage_key, &next.encode());
        });
        view! {
            <Button variant="subtle" size="xs" button_type="button" on_click=on_click
                class:sort-active=move || sort.get().key == key>
                {label}<span aria-hidden="true">{move || sort.get().arrow(key)}</span>
            </Button>
        }
    };
    // The active table's sort as Aurora's SortState, both ways, so its
    // SortHeader cells drive the stored Skadi sort.
    let active_aurora_sort = RwSignal::new(aurora_sort(active_sort.get_untracked()));
    Effect::new(move |_| {
        if let Some(next) = skadi_sort(&active_aurora_sort.get())
            && next != active_sort.get_untracked()
        {
            active_sort.set(next);
            local_set(dlm::ACTIVE_SORT_STORAGE_KEY, &next.encode());
        }
    });

    // Run one bulk action over the selected rows on show that offer it: one call
    // of the per-row endpoint each, in turn, then one refetch (SKADI-T-0688).
    let run_bulk = move |action: BulkAction| {
        let ids = selected
            .with_untracked(|s| shown.with_untracked(|v| dlm::bulk_targets(action, s, &v.active)));
        if ids.is_empty() || bulk_busy.get_untracked() {
            return;
        }
        let question = dlm::bulk_confirm_message(action, ids.len());
        spawn_local(async move {
            if let Some(body) = question {
                let n = dlm::transfers(ids.len());
                let (title, label) = if action == BulkAction::RemoveWithFiles {
                    (format!("Delete {n} and their files?"), "Remove and delete")
                } else {
                    (format!("Remove {n}?"), "Remove")
                };
                let spec = ConfirmSpec::destructive(title, body).confirm_label(label);
                if !confirm(spec).await || bulk_busy.get_untracked() {
                    return;
                }
            }
            bulk_busy.set(true);
            bulk_msg.set(None);
            let (mut done, mut failed) = (0, 0);
            for id in &ids {
                let r = match action {
                    BulkAction::Pause => api::pause_download(id).await,
                    BulkAction::Resume => api::resume_download(id).await,
                    BulkAction::Remove => api::remove_download(id, false).await,
                    BulkAction::RemoveWithFiles => api::remove_download(id, true).await,
                };
                if r.is_ok() {
                    done += 1;
                } else {
                    failed += 1;
                }
            }
            if action.is_destructive() {
                selected.update(|s| {
                    for id in &ids {
                        s.remove(id);
                    }
                });
            }
            bulk_msg.set(dlm::bulk_result_message(action, done, failed));
            bulk_busy.set(false);
            refetch();
        });
    };

    // The bulk bar, while any row on show is selected (SKADI-T-0688). Each
    // button names how many of the selection it acts on.
    let bulk_bar = move || {
        if filter.get() == StateFilter::Only(RowState::Seeding) {
            return ().into_any();
        }
        let v = shown.get();
        let sel = selected.get();
        let picked = dlm::selected_rows(&sel, &v.active).len();
        if picked == 0 {
            return bulk_msg
                .get()
                .map(|m| view! { <div class="dl-bulk"><span class="bad">{m}</span></div> })
                .into_any();
        }
        let busy = bulk_busy.get();
        let buttons = dlm::BULK_ACTIONS
            .into_iter()
            .map(|a| {
                let n = dlm::bulk_targets(a, &sel, &v.active).len();
                view! {
                    <Button variant="default" size="xs" button_type="button"
                        bad=a == BulkAction::RemoveWithFiles disabled=busy || n == 0
                        on_click=Callback::new(move |()| run_bulk(a))>
                        {format!("{} ({n})", a.label())}
                    </Button>
                }
            })
            .collect_view();
        let on_clear = Callback::new(move |()| {
            selected.set(dlm::Selection::new());
            bulk_msg.set(None);
        });
        view! {
            <div class="dl-bulk" role="toolbar" aria-label="Selected transfers">
                <span class="dl-bulk-count">{format!("{picked} selected")}</span>
                {buttons}
                <Button variant="subtle" size="xs" button_type="button" on_click=on_clear>"Clear"</Button>
                {bulk_msg.get().map(|m| view! { <span class="bad">{m}</span> })}
            </div>
        }
        .into_any()
    };

    // State filter chips with counts over the whole list (SKADI-T-0686).
    let chips = move || {
        let js = jobs.get();
        if !load.is_loaded() || js.is_empty() {
            return ().into_any();
        }
        let current = filter.get();
        // Aurora's Chips (SKADI-T-0719).
        let chips = dlm::state_counts(&js)
            .into_iter()
            .map(|(f, n)| {
                let on_click = Callback::new(move |()| {
                    filter.set(f);
                    local_set(dlm::FILTER_STORAGE_KEY, f.key());
                });
                view! {
                    <Chip label=f.label() count=i32::try_from(n).unwrap_or(i32::MAX)
                        active=f == current on_click=on_click/>
                }
            })
            .collect_view();
        view! { <div class="filter-chips dl-filters">{chips}</div> }.into_any()
    };

    // Queue order controls (SKADI-T-0692): top / up / down on a queued row, for
    // the admin only (the priority route is admin-only). The outcome of a
    // refused move shows above the table until the next move.
    let queue_role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let queue_msg = RwSignal::new(None::<String>);
    let queue_busy = RwSignal::new(false);
    let run_move = move |id: String, how: dlm::QueueMove| {
        if queue_busy.get_untracked() {
            return;
        }
        queue_busy.set(true);
        queue_msg.set(None);
        spawn_local(async move {
            if let Err(e) = api::move_download(&id, how.as_str()).await {
                queue_msg.set(Some(format!("Could not move the download: {}", e.0)));
            }
            queue_busy.set(false);
            refetch();
        });
    };
    let queue_msg_view = move || {
        queue_msg
            .get()
            .map(|m| view! { <div class="run-action-msg bad" role="status">{m}</div> })
    };

    // Active transfers (downloading / paused / stalled): compact table-style rows
    // (SKADI-I-0053). One line per torrent:
    // Name | Size | Progress | ↓Speed | ↑Speed | Peers | ETA | Added
    let active_rows = move || {
        let names = titles.get();
        let f = filter.get();
        if f == StateFilter::Only(RowState::Seeding) {
            return ().into_any();
        }
        let visible = shown.get();
        let js = visible.active;
        if js.is_empty() {
            if !load.is_loaded() {
                return ().into_any();
            }
            if f == StateFilter::All || jobs.with(|j| j.is_empty()) {
                return view! { <div class="dl-empty">"No active transfers."</div> }.into_any();
            }
            if !visible.seeding.is_empty() {
                return ().into_any();
            }
            return view! { <div class="dl-empty">"No transfers in this state."</div> }.into_any();
        }
        let now_ms = js_sys::Date::now();
        let all_rows = jobs.get();
        let q_role = queue_role.and_then(|r| r.get());
        let rows = js
            .into_iter()
            .map(|j| {
                let (label, _tag) = names
                    .get(&j.acquirable_ref)
                    .cloned()
                    .unwrap_or_else(|| (j.acquirable_ref.clone(), "·"));
                let full_name = label.clone();
                let pct = j.percent;
                let state = dlm::row_state(&j);
                // Resume also retries a job held as too big for the buffer.
                let paused = dlm::is_resumable(&j.status);
                // A failed job (status `error`) has nothing to pause or resume;
                // Remove still clears it.
                let failed = j.status == "error";
                let row_cls = format!(
                    "dl-row st-{}{}",
                    state.key(),
                    if paused { " paused" } else { "" }
                );

                // Format columns
                let size_str = size_human(j.total_bytes.max(0) as u64);
                let down_str = fmt_speed(j.down_speed_bps);
                let down_cls = if j.down_speed_bps.map(|b| b > 0).unwrap_or(false) {
                    "dl-down mono tnum active"
                } else {
                    "dl-down mono tnum"
                };
                let up_str = fmt_speed(j.up_speed_bps);
                let up_cls = if j.up_speed_bps.map(|b| b > 0).unwrap_or(false) {
                    "dl-up mono tnum active"
                } else {
                    "dl-up mono tnum"
                };
                let peers_str = j.peers.map(|p| p.to_string()).unwrap_or_else(|| "—".into());
                let eta_str = fmt_eta(j.eta_seconds);
                let added_str = added_label(j.created_at.as_deref(), now_ms);
                let added_title = j.created_at.clone().unwrap_or_default();
                // Icon buttons say what they do and to which row (SKADI-T-0700).
                let set_aside = j.status == dlm::SET_ASIDE;
                // Resume on a set-aside row brings it back now (SKADI-T-0791).
                let pr_title = if set_aside {
                    "Bring back now"
                } else if paused {
                    "Resume"
                } else {
                    "Pause"
                };
                let pr_label = format!("{pr_title} {full_name}");
                let rm_label = format!("Remove {full_name} (keep files)");
                let del_label = format!("Delete {full_name} and its files");

                // Row checkbox (SKADI-T-0688): its own reactive read, so a
                // toggle does not rebuild the table.
                let id_sel = j.id.clone();
                let id_chk = j.id.clone();
                // Aurora has no checkbox: a native one (AURORA-T-0013).
                let check = view! {
                    <input type="checkbox" class="dl-check" aria-label=format!("Select {full_name}")
                        prop:checked=move || selected.with(|s| s.contains(&id_chk))
                        on:change=move |_| selected.update(|s| dlm::toggle_selected(s, &id_sel))/>
                };

                // Action handlers
                let id_pr = j.id.clone();
                let on_pause_resume = move |()| {
                    let id = id_pr.clone();
                    spawn_local(async move {
                        let _ = if paused {
                            api::resume_download(&id).await
                        } else {
                            api::pause_download(&id).await
                        };
                        refetch();
                    });
                };
                let label_rm = label.clone();
                let id_rm = j.id.clone();
                let on_remove = move |()| {
                    let body = format!(
                        "Remove \"{label_rm}\" from the download client? (keeps any downloaded files)"
                    );
                    let id = id_rm.clone();
                    spawn_local(async move {
                        let spec = ConfirmSpec::destructive("Remove the transfer?", body)
                            .confirm_label("Remove");
                        if !confirm(spec).await {
                            return;
                        }
                        let _ = api::remove_download(&id, false).await;
                        refetch();
                    });
                };
                let label_del = label.clone();
                let id_del = j.id.clone();
                let on_delete = move |()| {
                    let body = format!(
                        "Remove \"{label_del}\" AND delete its downloaded files? This can't be undone."
                    );
                    let id = id_del.clone();
                    spawn_local(async move {
                        let spec = ConfirmSpec::destructive("Delete the transfer and its files?", body)
                            .confirm_label("Remove and delete");
                        if !confirm(spec).await {
                            return;
                        }
                        let _ = api::remove_download(&id, true).await;
                        refetch();
                    });
                };

                // Stalled / errored: a badge before the name, and an errored
                // row shows its message in full on its own line (SKADI-T-0687).
                let badge = row_badge_view(&j);
                // Place in the claim order and the queue moves (SKADI-T-0692).
                let q_pos = dlm::queue_label(&j).map(|l| {
                    view! { <span class="dl-qpos mono tnum" title="Place in the queue of its type (#1 is claimed next)">{l}</span> }
                });
                // The moves stay within the row's own type (SKADI-T-0791).
                let q_len = dlm::queue_len(&all_rows, &j.queue);
                let q_buttons = dlm::queue_moves(&j, q_role.as_deref(), q_len)
                    .into_iter()
                    .map(|(m, enabled)| {
                        let id = j.id.clone();
                        view! {
                            <Button variant="subtle" size="xs" button_type="button" class:dl-qmove=true
                                title=m.title() aria_label=m.title()
                                disabled=move || !enabled || queue_busy.get()
                                on_click=Callback::new(move |()| run_move(id.clone(), m))>
                                {m.glyph()}
                            </Button>
                        }
                    })
                    .collect_view();
                // A failed transfer's message, full width under its row.
                let error_row = dlm::error_message(&j).map(|e| {
                    view! {
                        <tr class=format!("dl-error-row st-{}", state.key())>
                            <td colspan="10"><div class="dl-error" title=e.clone()>{e.clone()}</div></td>
                        </tr>
                    }
                });
                // A set-aside row: why, how often and when it comes back,
                // full width under its row (SKADI-T-0791).
                let secs_to_return = j
                    .retry_after
                    .as_deref()
                    .map(js_sys::Date::parse)
                    .filter(|t| !t.is_nan())
                    .map(|t| (t - now_ms) / 1000.0);
                let set_aside_row = dlm::set_aside_line(&j, secs_to_return).map(|line| {
                    view! {
                        <tr class="dl-error-row st-paused dl-set-aside-row">
                            <td colspan="10"><div class="dl-error dl-set-aside" title=line.clone()>{line.clone()}</div></td>
                        </tr>
                    }
                });
                let progress_label = format!("{full_name} progress");

                view! {
                    <tr class=row_cls>
                        <td class="dl-check-cell">{check}</td>
                        <td class="dl-name" title=full_name>{q_pos}{badge}{label}</td>
                        <td class="dl-size cl-num mono">{size_str}</td>
                        <td>
                            <span class="dl-progress">
                                <span class="dl-bar">
                                    <Meter value=pct color="var(--aurora-3)" label=progress_label/>
                                </span>
                                <span class="dl-pct tnum">{format!("{pct:.0}%")}</span>
                            </span>
                        </td>
                        <td class=format!("cl-num {down_cls}")>{down_str}</td>
                        <td class=format!("cl-num {up_cls}")>{up_str}</td>
                        <td class="dl-peers cl-num mono">{peers_str}</td>
                        <td class="dl-eta cl-num mono">{eta_str}</td>
                        <td class="dl-added cl-num mono" title=added_title>{added_str}</td>
                        <td class="dl-actions-cell">
                            <div class="dl-actions">
                                {q_buttons}
                                {(!failed).then(|| view! {
                                    <Button variant="subtle" size="xs" button_type="button"
                                        title=pr_title aria_label=pr_label
                                        on_click=Callback::new(on_pause_resume)>
                                        {if paused { "▶" } else { "⏸" }}
                                    </Button>
                                })}
                                <Button variant="subtle" size="xs" button_type="button"
                                    title="Remove (keep files)" aria_label=rm_label
                                    on_click=Callback::new(on_remove)>"✕"</Button>
                                <Button variant="subtle" size="xs" bad=true button_type="button"
                                    title="Delete files" aria_label=del_label
                                    on_click=Callback::new(on_delete)>"🗑"</Button>
                            </div>
                        </td>
                    </tr>
                    {error_row}
                    {set_aside_row}
                }
            })
            .collect_view();
        // Aurora's Table and SortHeader (SKADI-T-0719).
        let header = dlm::ACTIVE_COLUMNS
            .into_iter()
            .map(|(key, label)| {
                let align_right = key != SortKey::Name && key != SortKey::Progress;
                view! {
                    <SortHeader label=label key=key.key() sort=active_aurora_sort
                        align_right=align_right/>
                }
            })
            .collect_view();
        // Select-all over the rows on show only (the current filter).
        let all_state =
            move || shown.with(|v| selected.with(|s| dlm::select_all_state(s, &v.active)));
        let on_all = move |_| {
            shown.with_untracked(|v| selected.update(|s| dlm::toggle_all(s, &v.active)));
        };
        view! {
            // Fixed columns: a long release name is cut with "…", and under
            // 1210px the table scrolls in its own box.
            <Table class:dl-table=true label="Active transfers" fixed=true min_width="1210px"
                widths=DL_WIDTHS.iter().map(|w| (*w).to_string()).collect()>
                <thead>
                    <tr>
                        <th class="dl-check-cell">
                            <input type="checkbox" class="dl-check" aria-label="Select all shown"
                                prop:checked=move || all_state() == SelectAll::All
                                prop:indeterminate=move || all_state() == SelectAll::Some
                                on:change=on_all/>
                        </th>
                        {header}
                        <th><span class="sr-only">"Actions"</span></th>
                    </tr>
                </thead>
                <tbody>{rows}</tbody>
            </Table>
        }
        .into_any()
    };

    // Manual import of a finished transfer (SKADI-T-0689). Offered to the admin
    // only (the import routes are admin-only on the API); the role is read in
    // the row closure, so an unresolved role offers nothing. One preview is open
    // at a time; its plan, the per-row result or error, and the rows imported
    // here this session live apart from the polled rows, so a poll keeps them.
    let role = use_context::<crate::subnav::RoleCtx>().map(|r| r.0);
    let import_open = RwSignal::new(None::<String>);
    let import_plan = RwSignal::new(None::<Result<api::ImportPlan, String>>);
    let import_busy = RwSignal::new(false);
    let import_msg = RwSignal::new(HashMap::<String, (bool, String)>::new());
    let imported_here = RwSignal::new(HashSet::<String>::new());
    let open_import = move |id: String, facts: api::DownloadImport| {
        import_open.set(Some(id.clone()));
        import_plan.set(None);
        import_msg.update(|m| {
            m.remove(&id);
        });
        spawn_local(async move {
            let plan = api::preview_import(&api::ManualImportRequest::for_download(&facts))
                .await
                .map_err(|e| e.0);
            // A preview for a panel that was closed or moved on is dropped.
            if import_open.get_untracked().as_deref() == Some(id.as_str()) {
                import_plan.set(Some(plan));
            }
        });
    };
    let run_import = move |id: String, facts: api::DownloadImport| {
        if import_busy.get_untracked() {
            return;
        }
        let question = import_plan.with_untracked(|p| match p {
            Some(Ok(plan)) => dlm::import_confirm_message(plan),
            _ => None,
        });
        spawn_local(async move {
            if let Some(body) = question {
                let spec = ConfirmSpec::destructive("Replace library files?", body)
                    .confirm_label("Replace and import");
                if !confirm(spec).await || import_busy.get_untracked() {
                    return;
                }
            }
            import_busy.set(true);
            let result =
                api::run_import(&api::ManualImportRequest::for_download_row(&id, &facts)).await;
            let (ok, text) = match result {
                Ok(outcome) => dlm::import_result(&outcome),
                Err(e) => (false, e.0),
            };
            if ok {
                imported_here.update(|s| {
                    s.insert(id.clone());
                });
                import_open.set(None);
                import_plan.set(None);
            }
            import_msg.update(|m| {
                m.insert(id, (ok, text));
            });
            import_busy.set(false);
            refetch();
        });
    };
    let close_import = move || {
        import_open.set(None);
        import_plan.set(None);
    };

    // Seeding: collapsible accordion below active downloads (SKADI-T-0373).
    // Collapsed by default; state persists via localStorage. The Seeding chip
    // opens it, since it is then the only list on show.
    let seeding_open = RwSignal::new(
        local_get("seeding_open")
            .map(|v| v == "true")
            .unwrap_or(false),
    );
    let seeding_rows = move || {
        let names = titles.get();
        let js = shown.get().seeding;
        if js.is_empty() {
            if load.is_loaded()
                && filter.get() == StateFilter::Only(RowState::Seeding)
                && !jobs.with(|j| j.is_empty())
            {
                return view! { <div class="dl-empty">"No transfers in this state."</div> }
                    .into_any();
            }
            return ().into_any();
        }
        let count = js.len();
        let now_ms = js_sys::Date::now();
        let rows = js
            .into_iter()
            .map(|j| {
                let (label, tag) = names
                    .get(&j.acquirable_ref)
                    .cloned()
                    .unwrap_or_else(|| (j.acquirable_ref.clone(), "·"));
                let size = size_human(j.total_bytes.max(0) as u64);
                let up = j
                    .up_speed_bps
                    .filter(|b| *b > 0)
                    .map(|b| format!("↑ {}", fmt_speed(Some(b))))
                    .unwrap_or_default();
                let ratio_val = j.ratio.unwrap_or(0.0);
                let ratio = j.ratio.map(|r| format!("ratio {r:.2}")).unwrap_or_default();
                let ratio_cls = if ratio_val <= 0.0 {
                    "seed-ratio mono faint"
                } else if ratio_val < 1.0 {
                    "seed-ratio mono"
                } else {
                    "seed-ratio mono ok"
                };
                let added_str = added_label(j.created_at.as_deref(), now_ms);
                let added_title = j.created_at.clone().unwrap_or_default();
                let state = dlm::row_state(&j);
                let row_cls = format!("seed-row st-{}", state.key());
                let dot_level = state.level();
                let badge = row_badge_view(&j);
                let error_line = dlm::error_message(&j)
                    .map(|e| view! { <div class="dl-error seed-error" title=e.clone()>{e.clone()}</div> });

                // Manual import (SKADI-T-0689): the button, the importer's
                // reason, the preview under the row, and the result or error.
                let done_here = imported_here.with(|s| s.contains(&j.id));
                let action = imported_here.with(|s| {
                    dlm::import_action(&j, role.and_then(|r| r.get()).as_deref(), s)
                });
                let import_note = (!done_here)
                    .then(|| dlm::import_note(&j))
                    .flatten()
                    .map(|n| view! { <div class="dl-error seed-error" title=n.clone()>{n.clone()}</div> });
                let facts = j.import.clone();
                let import_btn = action.zip(facts.clone()).map(|(a, f)| {
                    let id = j.id.clone();
                    view! {
                        <Button variant="default" size="xs" button_type="button" class:seed-import=true
                            on_click=Callback::new(move |()| open_import(id.clone(), f.clone()))>
                            {a.label()}
                        </Button>
                    }
                });
                let panel = action
                    .zip(facts)
                    .filter(|_| import_open.with(|o| o.as_deref() == Some(j.id.as_str())))
                    .map(|(a, f)| {
                        let target = names
                            .get(&f.acquirable_ref)
                            .map(|(n, _)| n.clone())
                            .unwrap_or_else(|| f.acquirable_ref.clone());
                        import_panel_view(
                            a,
                            &target,
                            &f,
                            import_plan.get(),
                            import_busy.get(),
                            {
                                let (id, f) = (j.id.clone(), f.clone());
                                move || run_import(id.clone(), f.clone())
                            },
                            close_import,
                        )
                    });
                let msg_line = import_msg.with(|m| m.get(&j.id).cloned()).map(|(ok, t)| {
                    let cls = if ok { "seed-import-msg ok" } else { "seed-import-msg bad" };
                    view! { <div class=cls role="status">{t}</div> }
                });
                view! {
                    <div class=row_cls>
                        <LevelDot level=dot_level/>
                        <Pill color=if tag == "BOOK" { token::TEAL } else { token::ICE }>{tag}</Pill>
                        <span class="seed-title">{badge}{label}</span>
                        <span class="seed-size mono">{size}</span>
                        <span class="seed-up mono gold">{up}</span>
                        <span class=ratio_cls>{ratio}</span>
                        <span class="seed-added mono faint" title=added_title>{added_str}</span>
                        {import_btn}
                        {error_line}
                        {import_note}
                        {msg_line}
                        {panel}
                    </div>
                }
            })
            .collect_view();
        // Toggle handler persists to localStorage
        let on_toggle = move || {
            let next = !seeding_open.get();
            seeding_open.set(next);
            local_set("seeding_open", if next { "true" } else { "false" });
        };
        let is_open =
            move || seeding_open.get() || filter.get() == StateFilter::Only(RowState::Seeding);
        let chevron = move || if is_open() { "▼" } else { "▶" };
        let header = dlm::SEEDING_COLUMNS
            .into_iter()
            .map(|(key, label)| {
                sort_header(seeding_sort, dlm::SEEDING_SORT_STORAGE_KEY, key, label)
            })
            .collect_view();
        view! {
            <div class="seed-accordion">
                <div
                    class="seed-header"
                    role="button"
                    tabindex="0"
                    aria-expanded=move || crate::a11y::expanded(is_open())
                    on:click=move |_| on_toggle()
                    on:keydown=move |ev| {
                        if crate::a11y::activates(&ev) {
                            on_toggle();
                        }
                    }
                >
                    <span class="seed-chevron" aria-hidden="true">{chevron}</span>
                    <span class="u-label">{format!("Seeding ({count})")}</span>
                </div>
                <div class="seed-body" class:collapsed=move || !is_open()>
                    <div class="seed-sort"><span class="u-label">"Sort"</span>{header}</div>
                    {rows}
                </div>
            </div>
        }
        .into_any()
    };

    // Sticky toolbar with global controls and aggregate stats (SKADI-T-0369).
    let toolbar = move || {
        let js = jobs.get();
        if !load.is_loaded() {
            return ().into_any();
        }
        let dl = js.iter().filter(|j| j.status == "downloading").count();
        let qd = js
            .iter()
            .filter(|j| j.status == "queued" || j.status == "stalled")
            .count();
        let sd = js.iter().filter(|j| j.status == "seeding").count();
        // Resume All does not bring back set-aside rows (the API leaves them
        // to their wait), so they do not offer it (SKADI-T-0791).
        let paused = js
            .iter()
            .filter(|j| {
                crate::downloads::is_resumable(&j.status) && j.status != crate::downloads::SET_ASIDE
            })
            .count();
        let down: i64 = js.iter().filter_map(|j| j.down_speed_bps).sum();
        let up: i64 = js.iter().filter_map(|j| j.up_speed_bps).sum();

        let any_active = dl > 0 || qd > 0;
        let any_paused = paused > 0;

        // Counts: "X downloading · Y seeding"
        let mut counts = Vec::new();
        if dl + qd + paused > 0 {
            counts.push(format!("{} active", dl + qd + paused));
        }
        if sd > 0 {
            counts.push(format!("{sd} seeding"));
        }
        let counts_str = if counts.is_empty() {
            "Idle".into()
        } else {
            counts.join(" · ")
        };

        // Aggregate speeds
        let down_str = if down > 0 {
            format!("↓ {}", fmt_speed(Some(down)))
        } else {
            "↓ —".into()
        };
        let up_str = if up > 0 {
            format!("↑ {}", fmt_speed(Some(up)))
        } else {
            "↑ —".into()
        };

        let on_pause_all = Callback::new(move |()| {
            spawn_local(async move {
                let _ = api::pause_all().await;
                refetch();
            })
        });
        let on_resume_all = Callback::new(move |()| {
            spawn_local(async move {
                let _ = api::resume_all().await;
                refetch();
            })
        });

        view! {
            <div class="dl-toolbar">
                <div class="dl-toolbar-controls">
                    {any_active.then(|| view! {
                        <Button variant="default" size="xs" button_type="button" on_click=on_pause_all>
                            "⏸ Pause All"
                        </Button>
                    })}
                    {any_paused.then(|| view! {
                        <Button variant="default" size="xs" button_type="button" on_click=on_resume_all>
                            "▶ Resume All"
                        </Button>
                    })}
                </div>
                <div class="dl-toolbar-stats mono tnum">
                    <span class="dl-toolbar-speed ice">{down_str}</span>
                    <span class="dl-toolbar-speed gold">{up_str}</span>
                </div>
                <div class="dl-toolbar-counts muted">{counts_str}</div>
            </div>
        }
        .into_any()
    };

    view! {
        <section class="provider-section dl-section">
            {toolbar}
            {chips}
            {bulk_bar}
            {queue_msg_view}
            {load.status(SkeletonKind::Rows, Callback::new(move |()| refetch()))}
            {active_rows}
            {seeding_rows}
            {move || (!jobs.get().is_empty()).then_some(()).map(|_| view! {
                <p class="muted dl-footnote">"Failed transfers are in "<A href="/activity">"Activity"</A>"."</p>
            })}
        </section>
    }
}

/// The preview of a manual import, under its row (SKADI-T-0689): where the scan
/// starts, the item it is for, what each file would do, and the confirm button
/// (off while the preview loads, has nothing to import, or an import runs). An
/// error from the preview endpoint is shown here, in place of the plan.
fn import_panel_view(
    action: crate::downloads::ImportAction,
    target: &str,
    facts: &api::DownloadImport,
    plan: Option<Result<api::ImportPlan, String>>,
    busy: bool,
    on_confirm: impl Fn() + Send + Sync + 'static,
    on_cancel: impl Fn() + Send + Sync + 'static,
) -> AnyView {
    use crate::downloads::{ImportAction, plan_view};
    let body = match plan {
        None => view! { <p class="muted">"Loading the preview…"</p> }.into_any(),
        Some(Err(e)) => {
            view! { <div class="seed-import-msg bad" role="status">{e}</div> }.into_any()
        }
        Some(Ok(plan)) => {
            let v = plan_view(&plan, &facts.acquirable_ref);
            let match_note = match (action, v.can_import, v.same_target) {
                (_, false, _) => None,
                (ImportAction::Retry, true, true) => Some("The match is the same as the grab's."),
                (_, true, false) => {
                    Some("The files match other items than the grab's: check the list.")
                }
                (ImportAction::Import, true, true) => None,
            };
            let lines = v
                .lines
                .into_iter()
                .map(|l| {
                    let cls = format!("seed-plan-kind {}", l.kind.label());
                    view! {
                        <li>
                            <span class=cls>{l.kind.label()}</span>
                            <span class="mono" title=l.path.clone()>{l.path.clone()}</span>
                            <span class="faint">{l.detail}</span>
                        </li>
                    }
                })
                .collect_view();
            let can = v.can_import && !busy;
            view! {
                <p class="seed-plan-summary">{v.summary}</p>
                {match_note.map(|n| view! { <p class="muted">{n}</p> })}
                <ul class="seed-plan">{lines}</ul>
                <Button size="xs" button_type="button" disabled=!can
                    on_click=Callback::new(move |()| on_confirm())>
                    {if busy { "Importing…" } else { action.confirm_label() }}
                </Button>
            }
            .into_any()
        }
    };
    view! {
        <div class="seed-import-panel">
            <div class="u-label">"Import preview"</div>
            <p class="muted">"For " <strong>{target.to_string()}</strong></p>
            <p class="mono faint" title=facts.path.clone()>{facts.path.clone()}</p>
            {body}
            <Button variant="default" size="xs" button_type="button"
                on_click=Callback::new(move |()| on_cancel())>"Cancel"</Button>
        </div>
    }
    .into_any()
}

/// The column widths of the active transfers table: select, name, size,
/// progress, down, up, peers, ETA, added, actions.
///
/// The actions column fits a queued row's six buttons (three queue moves,
/// pause, remove, delete). At 6.5rem it fitted three: the queue moves spilled
/// over the ETA and Added cells, which took the clicks, so a mouse could not
/// press them (found by the web-e2e Downloads spec, SKADI-T-0713).
const DL_WIDTHS: [&str; 10] = [
    "2.75rem", "auto", "6rem", "8.5rem", "7rem", "7rem", "4.5rem", "5.5rem", "4.5rem", "15.5rem",
];

/// A Downloads sort as Aurora's `SortState`, for its `SortHeader` cells.
fn aurora_sort(s: crate::downloads::SortState) -> aurora_leptos::components::SortState {
    use aurora_leptos::components::{SortDir, SortState};
    SortState::by(
        s.key.key(),
        if s.asc { SortDir::Asc } else { SortDir::Desc },
    )
}

/// Back from [`aurora_sort`]; `None` for a key the Downloads table does not
/// know.
fn skadi_sort(s: &aurora_leptos::components::SortState) -> Option<crate::downloads::SortState> {
    let key = crate::downloads::SortKey::from_key(s.key.as_deref()?)?;
    Some(crate::downloads::SortState {
        key,
        asc: s.dir == aurora_leptos::components::SortDir::Asc,
    })
}

/// Bytes/sec → "KB/s" string for the form (`0` ⇒ "0", i.e. unlimited). Pure.
fn bps_to_kbps(bps: u64) -> String {
    if bps == 0 {
        "0".into()
    } else {
        format!("{}", bps as f64 / 1000.0)
    }
}

/// "KB/s" string → bytes/sec, clamped non-negative (`""`/junk ⇒ 0). Pure.
fn kbps_to_bps(s: &str) -> u64 {
    (s.trim().parse::<f64>().unwrap_or(0.0).max(0.0) * 1000.0).round() as u64
}

/// Live worker-settings form (SKADI-T-0291): bandwidth caps, the download
/// slots per media type (SKADI-T-0787), seed policy. Writes to the config plane; the worker hot-applies within a tick — no
/// restart. Tucked in a disclosure so the control panel leads with the transfers.
#[component]
fn DownloadSettingsForm() -> impl IntoView {
    let slots_movie = RwSignal::new(String::new());
    let slots_tv = RwSignal::new(String::new());
    let slots_audiobook = RwSignal::new(String::new());
    let down_kbps = RwSignal::new(String::new());
    let up_kbps = RwSignal::new(String::new());
    let seed_ratio = RwSignal::new(String::new());
    let seed_time = RwSignal::new(String::new());
    let seed_action = RwSignal::new(String::from("stop"));
    // The buffer share of each type in GB, and where each is set (SKADI-T-0791).
    let share_movie = RwSignal::new(String::new());
    let share_tv = RwSignal::new(String::new());
    let share_audiobook = RwSignal::new(String::new());
    let share_set_in = RwSignal::new(std::collections::BTreeMap::<String, String>::new());
    let loaded_shares = RwSignal::new((0.0_f64, 0.0_f64, 0.0_f64));
    let saving = RwSignal::new(false);
    let msg = RwSignal::new(String::new());

    Effect::new(move |_| {
        spawn_local(async move {
            if let Ok(s) = api::download_settings().await {
                slots_movie.set(s.slots_movie.to_string());
                slots_tv.set(s.slots_tv.to_string());
                slots_audiobook.set(s.slots_audiobook.to_string());
                down_kbps.set(bps_to_kbps(s.down_limit_bps));
                up_kbps.set(bps_to_kbps(s.up_limit_bps));
                seed_ratio.set(format!("{}", s.seed_ratio));
                seed_time.set(s.seed_time_mins.to_string());
                seed_action.set(s.seed_action);
                share_movie.set(format!("{}", s.buffer_share_movie_gb));
                share_tv.set(format!("{}", s.buffer_share_tv_gb));
                share_audiobook.set(format!("{}", s.buffer_share_audiobook_gb));
                loaded_shares.set((
                    s.buffer_share_movie_gb,
                    s.buffer_share_tv_gb,
                    s.buffer_share_audiobook_gb,
                ));
                share_set_in.set(s.buffer_share_set_in);
            }
        });
    });

    let on_save = move |()| {
        saving.set(true);
        msg.set(String::new());
        let s = api::DownloadSettings {
            slots_movie: slots_movie.get_untracked().trim().parse().unwrap_or(0),
            slots_tv: slots_tv.get_untracked().trim().parse().unwrap_or(0),
            slots_audiobook: slots_audiobook.get_untracked().trim().parse().unwrap_or(0),
            slots_total: 0,
            down_limit_bps: kbps_to_bps(&down_kbps.get_untracked()),
            up_limit_bps: kbps_to_bps(&up_kbps.get_untracked()),
            seed_ratio: seed_ratio.get_untracked().trim().parse().unwrap_or(0.0),
            seed_time_mins: seed_time.get_untracked().trim().parse().unwrap_or(0),
            seed_action: seed_action.get_untracked(),
            // A share that is not a number keeps the value it had.
            buffer_share_movie_gb: crate::downloads::parse_share(
                &share_movie.get_untracked(),
                loaded_shares.get_untracked().0,
            ),
            buffer_share_tv_gb: crate::downloads::parse_share(
                &share_tv.get_untracked(),
                loaded_shares.get_untracked().1,
            ),
            buffer_share_audiobook_gb: crate::downloads::parse_share(
                &share_audiobook.get_untracked(),
                loaded_shares.get_untracked().2,
            ),
            buffer_share_set_in: Default::default(),
        };
        spawn_local(async move {
            match api::set_download_settings(&s).await {
                Ok(()) => msg.set("Saved — the worker applies this within a few seconds.".into()),
                Err(e) => msg.set(format!("Save failed: {}", e.0)),
            }
            saving.set(false);
        });
    };

    view! {
        <details class="dl-settings">
            <summary>"Settings — bandwidth · queue · seeding"</summary>
            // Aurora's fields (SKADI-T-0719). The hints say what 0 means; a
            // number field that may be left at 0 keeps its text, so it is a
            // TextInput of type number, not Aurora's NumberInput.
            <div class="dl-settings-body">
                <div class="dl-field">
                    <TextInput label="Film slots" input_type="number" value=slots_movie/>
                    <span class="muted dl-hint">"films at once · 0 = none"</span>
                </div>
                <div class="dl-field">
                    <TextInput label="TV slots" input_type="number" value=slots_tv/>
                    <span class="muted dl-hint">"TV at once · 0 = none"</span>
                </div>
                <div class="dl-field">
                    <TextInput label="Audiobook slots" input_type="number" value=slots_audiobook/>
                    <span class="muted dl-hint">"audiobooks at once · 0 = none"</span>
                </div>
                <div class="dl-field">
                    <span class="muted dl-hint" data-testid="dl-slots-total">
                        {move || {
                            let n = |s: RwSignal<String>| s.get().trim().parse::<u64>().unwrap_or(0);
                            format!(
                                "Total: {} at once",
                                n(slots_movie) + n(slots_tv) + n(slots_audiobook),
                            )
                        }}
                    </span>
                </div>
                <div class="dl-field">
                    <TextInput label="Film buffer share (GB)" input_type="number" value=share_movie/>
                    <span class="muted dl-hint" data-testid="dl-share-movie-set-in">
                        {move || share_set_in.with(|m| crate::downloads::share_set_in_hint("movie", m))}
                    </span>
                </div>
                <div class="dl-field">
                    <TextInput label="TV buffer share (GB)" input_type="number" value=share_tv/>
                    <span class="muted dl-hint" data-testid="dl-share-tv-set-in">
                        {move || share_set_in.with(|m| crate::downloads::share_set_in_hint("tv", m))}
                    </span>
                </div>
                <div class="dl-field">
                    <TextInput label="Audiobook buffer share (GB)" input_type="number" value=share_audiobook/>
                    <span class="muted dl-hint" data-testid="dl-share-audiobook-set-in">
                        {move || share_set_in.with(|m| crate::downloads::share_set_in_hint("audiobook", m))}
                    </span>
                </div>
                <div class="dl-field">
                    <TextInput label="Download cap (KB/s)" input_type="number" value=down_kbps/>
                    <span class="muted dl-hint">"0 = unlimited"</span>
                </div>
                <div class="dl-field">
                    <TextInput label="Upload cap (KB/s)" input_type="number" value=up_kbps/>
                    <span class="muted dl-hint">"0 = unlimited · default 100"</span>
                </div>
                <div class="dl-field">
                    <TextInput label="Seed ratio" input_type="number" value=seed_ratio/>
                    <span class="muted dl-hint">"0 = no ratio limit"</span>
                </div>
                <div class="dl-field">
                    <TextInput label="Seed time (minutes)" input_type="number" value=seed_time/>
                    <span class="muted dl-hint">"0 = no time limit"</span>
                </div>
                <div class="dl-field">
                    <Select label="On seed limit" value=seed_action option_pairs=vec![
                        ("stop".to_string(), "Stop seeding (keep data)".to_string()),
                        ("remove".to_string(), "Stop + remove torrent (keep data)".to_string()),
                    ]/>
                </div>
                <div class="dl-settings-actions">
                    <Button button_type="button" loading=saving on_click=Callback::new(on_save)>
                        {move || if saving.get() { "Saving…" } else { "Save" }}
                    </Button>
                    <span class="muted dl-save-msg">{move || msg.get()}</span>
                </div>
            </div>
        </details>
    }
}
