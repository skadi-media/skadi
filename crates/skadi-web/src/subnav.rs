//! Shared section navigation (SKADI-T-0627).
//!
//! The sidebar had grown to ten entries, five of them under "System" — two of
//! which (`/indexers`, `/downloaders`) were single-section pages — while the
//! per-domain config lived at `/movies/config` and `/audiobooks/config`,
//! reachable only from inside those library pages. So "where do I change a
//! setting" had seven answers.
//!
//! Rather than merge the pages into one enormous view, each keeps its route and
//! they share a strip of links rendered at the top. The sidebar then needs one
//! entry per *area* instead of one per page, and a deep link to any section
//! still works.

use aurora_leptos::components::{TabItem, Tabs};
use leptos::prelude::*;

use leptos_router::hooks::use_location;

/// One entry in a section strip: where it goes and what it is called.
pub type Section = (&'static str, &'static str);

/// Everything that configures skadi, in one place.
pub const SETTINGS_SECTIONS: &[Section] = &[
    ("/indexers", "Indexers"),
    ("/downloaders", "Downloads"),
    ("/config", "Library"),
    ("/naming", "Naming"),
    ("/importlists", "Lists"),
    ("/movies/config", "Movies"),
    ("/audiobooks/config", "Audiobooks"),
    ("/household", "Household"),
    // Two jobs that used to share one page (operator, 2026-09-23): setting a
    // phone up is a once-per-device task, while the shelf answers "where did
    // that book go" on the browser you are sitting at. Separate pills, and
    // one word each — a pill is a label, not a sentence.
    ("/players", "Players"),
    ("/listen", "Device"),
    // Status, health checks, tasks and logs (SKADI-T-0684).
    ("/system", "System"),
    // What the library takes on disk (SKADI-T-0774). The page is headed
    // "Library details"; the pill is one word, as every pill is.
    ("/library-details", "Storage"),
];

/// The Settings pages in groups (SKADI-T-0822): twelve pages in one strip ran
/// off a phone's screen and gave no order to read them in. The strip is two
/// rows now: the groups, then the pages of the group on show. Each page of
/// [`SETTINGS_SECTIONS`] is in exactly one group.
pub const SETTINGS_GROUPS: &[(&str, &[&str])] = &[
    ("Sources", &["/indexers", "/importlists"]),
    ("Downloads", &["/downloaders"]),
    (
        "Library",
        &[
            "/config",
            "/naming",
            "/movies/config",
            "/audiobooks/config",
            "/library-details",
        ],
    ),
    ("People and devices", &["/household", "/players", "/listen"]),
    ("System", &["/system"]),
];

/// The group of the Settings page at `href`.
#[must_use]
pub fn group_of(href: &str) -> Option<&'static str> {
    SETTINGS_GROUPS
        .iter()
        .find(|(_, pages)| pages.contains(&href))
        .map(|(name, _)| *name)
}

/// The groups this role can open, each with its pages in group order. A
/// group with no page for the role is left out.
#[must_use]
pub fn visible_groups(role: Option<&str>) -> Vec<(&'static str, Vec<Section>)> {
    let shown = visible(role, SETTINGS_SECTIONS);
    SETTINGS_GROUPS
        .iter()
        .filter_map(|(name, pages)| {
            let mine: Vec<Section> = pages
                .iter()
                .filter_map(|href| shown.iter().find(|(h, _)| h == href).copied())
                .collect();
            (!mine.is_empty()).then_some((*name, mine))
        })
        .collect()
}

/// Pages drawn only for a role known to be the admin: an unresolved role does
/// not get them, as it gets the rest of the strip (SKADI-T-0684).
const KNOWN_ADMIN_ONLY: &[&str] = &["/system", "/library-details"];

/// "What is skadi doing, and what is it still missing" — one question, and it
/// used to be two top-level pages. Upload sits here rather than under Settings
/// because sending a file in is something you *do*, like asking skadi to find
/// one, not something you configure (SKADI-T-0631).
pub const ACTIVITY_SECTIONS: &[Section] = &[
    ("/activity", "Running"),
    ("/wanted", "Wanted"),
    ("/upload", "Upload"),
    // The admin's dashboard. It was Home before SKADI-T-0815.
    ("/overview", "Overview"),
];

/// The signed-in role, published by the shell so every strip can filter itself
/// without its own `/me` round trip.
#[derive(Clone, Copy)]
pub struct RoleCtx(pub RwSignal<Option<String>>);

/// Which of `sections` this role can actually open.
///
/// The strings are what `GET /me` returns: `household::Role` carries
/// `#[serde(rename_all = "lowercase")]`, so they are `admin`, `member`,
/// `contributor`, `kid`. This crate is a wasm target and cannot depend on
/// `skadi-api` to share the enum, so an unknown string is treated as a role
/// with no extra surface rather than being trusted.
///
/// Mirrors `household::path_allowed` on the API side: everything under
/// Settings is admin-only, and of the Activity pages a contributor gets Wanted
/// but not the hunter's running jobs. A link that only ever 403s is worse than
/// no link, so it is not drawn.
pub fn visible(role: Option<&str>, sections: &'static [Section]) -> Vec<Section> {
    match role {
        // Unknown role (still loading, or open mode with no household): show
        // everything rather than flash a truncated strip.
        None => sections
            .iter()
            .copied()
            .filter(|(href, _)| !KNOWN_ADMIN_ONLY.contains(href))
            .collect(),
        // A known role sees the sections whose page it can use, decided by the
        // one surface table every request is gated on (SKADI-T-0642), not by a
        // third copy of it.
        Some(r) => {
            let role = crate::surface::Role::parse(r);
            sections
                .iter()
                .copied()
                .filter(|(href, _)| {
                    page_call(href).is_some_and(|(m, p)| crate::surface::allowed(role, m, p))
                })
                .collect()
        }
    }
}

/// The API call that says whether a role can use a section's page
/// (SKADI-T-0642): the page's own read, or for a configuration page the write
/// it exists for. A section missing here is drawn for nobody but the admin.
fn page_call(href: &str) -> Option<(&'static str, &'static str)> {
    Some(match href {
        "/indexers" => ("GET", "/settings/indexers"),
        "/downloaders" => ("GET", "/settings/downloaders"),
        "/config" => ("GET", "/config"),
        "/naming" => ("GET", "/naming/settings"),
        "/importlists" => ("GET", "/importlists"),
        // The profile editors: readable by a contributor (the add flow picks a
        // profile), but the page is for changing them.
        "/movies/config" | "/audiobooks/config" => ("POST", "/settings/profiles"),
        "/household" => ("GET", "/members"),
        "/players" => ("GET", "/players"),
        "/listen" => ("GET", "/listen"),
        "/system" => ("GET", "/system/status"),
        "/library-details" => ("GET", "/library/storage/summary"),
        "/activity" => ("GET", "/activity"),
        "/overview" => ("GET", "/health/checks"),
        "/wanted" => ("GET", "/wanted"),
        "/upload" => ("POST", "/uploads"),
        _ => return None,
    })
}

/// The title of the Settings strip.
const SETTINGS_TITLE: &str = "Settings";

/// Every strip, in the order they are searched.
const TABLES: &[(&str, &[Section])] = &[
    (SETTINGS_TITLE, SETTINGS_SECTIONS),
    ("Activity", ACTIVITY_SECTIONS),
];

/// The strip the page at `path` belongs to, or `None` if it is in no section.
///
/// **The route decides, not the page.** The first cut had each page name its
/// own table, and `/wanted` named the Settings one by mistake — so following
/// "Wanted" from Activity landed on a page headed "Settings" and read as being
/// thrown into the settings area (operator, 2026-09-23). A page cannot get
/// this wrong if it never says which strip it is in.
///
/// Matching is exact rather than by prefix: `/movies/config` must not light up
/// `/movies`, and `/audiobooks` must not light up while you are on
/// `/audiobooks/config`.
pub fn table_for(path: &str) -> Option<(&'static str, &'static [Section])> {
    TABLES
        .iter()
        .find(|(_, sections)| sections.iter().any(|(href, _)| *href == path))
        .map(|(title, sections)| (*title, *sections))
}

/// Render the section strip for whatever page is on screen, marking it.
///
/// Activity is one row of pages. Settings is two rows (SKADI-T-0822): its
/// groups, each a link to the group's first page, then the pages of the
/// group the page on screen is in. A group of one page has no second row.
#[component]
pub fn SubNav() -> impl IntoView {
    let location = use_location();
    let role = use_context::<RoleCtx>();
    move || {
        let path = location.pathname.get();
        let Some((title, sections)) = table_for(&path) else {
            return ().into_any();
        };
        let role = role.and_then(|r| r.0.get());
        // Aurora's route Tabs (SKADI-T-0719): links with aria-current, the
        // arrow keys move along the strip.
        let page_tabs = |pages: Vec<Section>| {
            pages
                .into_iter()
                .map(|(href, label)| TabItem::new(href, label).href(href))
                .collect::<Vec<_>>()
        };
        if title == SETTINGS_TITLE {
            let groups = visible_groups(role.as_deref());
            let pages = visible(role.as_deref(), sections);
            // One reachable page is not a section; drawing a strip of one is noise.
            if pages.len() < 2 {
                return ().into_any();
            }
            let here = group_of(&path).unwrap_or_default();
            let group_tabs = groups
                .iter()
                .map(|(name, pages)| TabItem::new(*name, *name).href(pages[0].0))
                .collect::<Vec<_>>();
            let in_group = groups
                .into_iter()
                .find(|(name, _)| *name == here)
                .map(|(_, pages)| pages)
                .unwrap_or_default();
            let group_value = RwSignal::new(here.to_string());
            let page_value = RwSignal::new(path);
            return view! {
                <div class="subnav subnav-grouped">
                    <div class="subnav-row">
                        <span class="subnav-title">{title}</span>
                        <div class="subnav-links">
                            <Tabs tabs=group_tabs value=group_value label="Settings groups"/>
                        </div>
                    </div>
                    {(in_group.len() > 1).then(|| view! {
                        <div class="subnav-row subnav-pages">
                            <Tabs tabs=page_tabs(in_group) value=page_value label=here/>
                        </div>
                    })}
                </div>
            }
            .into_any();
        }
        let shown = visible(role.as_deref(), sections);
        // One reachable page is not a section; drawing a strip of one is noise.
        if shown.len() < 2 {
            return ().into_any();
        }
        let value = RwSignal::new(path);
        view! {
            <div class="subnav">
                <span class="subnav-title">{title}</span>
                <div class="subnav-links">
                    <Tabs tabs=page_tabs(shown) value=value label=title/>
                </div>
            </div>
        }
        .into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hrefs(role: Option<&str>, sections: &'static [Section]) -> Vec<&'static str> {
        visible(role, sections)
            .into_iter()
            .map(|(h, _)| h)
            .collect()
    }

    /// SKADI-T-0642: every section names the call its page makes, so a new
    /// section cannot silently vanish for the roles that should see it.
    #[test]
    fn every_section_names_its_page_call() {
        for (_, sections) in TABLES {
            for (href, _) in *sections {
                assert!(page_call(href).is_some(), "{href} has no page call");
            }
        }
    }

    #[test]
    fn an_admin_sees_every_section() {
        assert_eq!(
            visible(Some("admin"), SETTINGS_SECTIONS).len(),
            SETTINGS_SECTIONS.len()
        );
        assert_eq!(
            visible(Some("admin"), ACTIVITY_SECTIONS).len(),
            ACTIVITY_SECTIONS.len()
        );
    }

    #[test]
    fn a_contributor_gets_wanted_but_not_the_hunters_internals() {
        assert_eq!(
            hrefs(Some("contributor"), ACTIVITY_SECTIONS),
            vec!["/wanted", "/upload"],
            "a contributor may see what is wanted and send a file in, not the running hunts"
        );
        assert!(hrefs(Some("contributor"), SETTINGS_SECTIONS).is_empty());
    }

    #[test]
    fn a_member_or_a_kid_gets_no_strip_at_all() {
        for role in ["member", "kid"] {
            assert!(hrefs(Some(role), ACTIVITY_SECTIONS).is_empty(), "{role}");
            assert!(hrefs(Some(role), SETTINGS_SECTIONS).is_empty(), "{role}");
        }
    }

    #[test]
    fn an_unknown_role_shows_everything_rather_than_flashing_a_short_strip() {
        // `/me` has not answered yet, or this is open mode with no household.
        // The one exception is a page gated on a known admin (SKADI-T-0684).
        assert_eq!(
            visible(None, SETTINGS_SECTIONS).len(),
            SETTINGS_SECTIONS.len() - KNOWN_ADMIN_ONLY.len()
        );
    }

    #[test]
    fn the_system_page_is_offered_to_a_known_admin_only() {
        assert!(hrefs(Some("admin"), SETTINGS_SECTIONS).contains(&"/system"));
        for role in [
            None,
            Some("contributor"),
            Some("member"),
            Some("kid"),
            Some("Admin"),
            Some(""),
        ] {
            assert!(
                !hrefs(role, SETTINGS_SECTIONS).contains(&"/system"),
                "{role:?} must not be offered /system"
            );
        }
    }

    #[test]
    fn the_library_details_page_is_offered_to_a_known_admin_only() {
        assert!(hrefs(Some("admin"), SETTINGS_SECTIONS).contains(&"/library-details"));
        for role in [None, Some("contributor"), Some("member"), Some("kid")] {
            assert!(
                !hrefs(role, SETTINGS_SECTIONS).contains(&"/library-details"),
                "{role:?} must not be offered /library-details"
            );
        }
    }

    #[test]
    fn a_page_gets_the_strip_its_own_route_is_listed_in() {
        // The regression: /wanted rendered the Settings strip, so arriving from
        // Activity read as being thrown into Settings.
        assert_eq!(table_for("/wanted").map(|(t, _)| t), Some("Activity"));
        assert_eq!(table_for("/activity").map(|(t, _)| t), Some("Activity"));
        for (href, _) in SETTINGS_SECTIONS {
            assert_eq!(table_for(href).map(|(t, _)| t), Some("Settings"), "{href}");
        }
    }

    #[test]
    fn a_page_in_no_section_draws_no_strip() {
        for path in [
            "/",
            "/movies",
            "/tv",
            "/add",
            "/audiobooks",
            "/listen/abc/def",
        ] {
            assert!(table_for(path).is_none(), "{path}");
        }
    }

    #[test]
    fn every_strip_contains_each_of_its_own_pages() {
        // Whatever route a strip offers, following it must land somewhere that
        // draws that same strip — otherwise the header changes under you.
        for (title, sections) in TABLES {
            for (href, _) in *sections {
                assert_eq!(table_for(href).map(|(t, _)| t), Some(*title), "{href}");
            }
        }
    }

    #[test]
    fn every_settings_page_is_in_exactly_one_group() {
        // SKADI-T-0822.
        for (href, _) in SETTINGS_SECTIONS {
            let n = SETTINGS_GROUPS
                .iter()
                .filter(|(_, pages)| pages.contains(href))
                .count();
            assert_eq!(n, 1, "{href} is in {n} groups");
        }
        let grouped: usize = SETTINGS_GROUPS.iter().map(|(_, p)| p.len()).sum();
        assert_eq!(
            grouped,
            SETTINGS_SECTIONS.len(),
            "a group names a page that is not a section"
        );
        assert_eq!(SETTINGS_GROUPS.len(), 5);
        assert_eq!(group_of("/naming"), Some("Library"));
        assert_eq!(group_of("/movies"), None);
    }

    #[test]
    fn a_role_sees_only_the_groups_it_can_open() {
        let admin = visible_groups(Some("admin"));
        assert_eq!(
            admin.iter().map(|(g, _)| *g).collect::<Vec<_>>(),
            vec![
                "Sources",
                "Downloads",
                "Library",
                "People and devices",
                "System"
            ]
        );
        assert_eq!(
            admin.iter().map(|(_, p)| p.len()).sum::<usize>(),
            SETTINGS_SECTIONS.len()
        );
        for role in ["member", "kid", "contributor"] {
            assert!(visible_groups(Some(role)).is_empty(), "{role}");
        }
        // An unresolved role is not offered System or Storage.
        let unknown = visible_groups(None);
        assert!(unknown.iter().all(|(g, _)| *g != "System"));
        assert!(
            unknown
                .iter()
                .all(|(_, pages)| pages.iter().all(|(h, _)| *h != "/library-details"))
        );
    }

    #[test]
    fn every_pill_label_is_one_word() {
        // A pill is a label, not a sentence (operator, 2026-09-23).
        for (href, label) in SETTINGS_SECTIONS.iter().chain(ACTIVITY_SECTIONS) {
            assert!(!label.contains(' '), "{href} is labelled {label:?}");
        }
    }

    #[test]
    fn every_settings_section_points_somewhere_distinct() {
        let mut seen = std::collections::HashSet::new();
        for (href, label) in SETTINGS_SECTIONS.iter().chain(ACTIVITY_SECTIONS) {
            assert!(href.starts_with('/'), "{href} is not a route");
            assert!(!label.is_empty());
            assert!(seen.insert(*href), "{href} listed twice");
        }
    }
}
