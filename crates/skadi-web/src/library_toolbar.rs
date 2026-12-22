//! The toolbar over each library wall — Movies, TV and Audiobooks
//! (SKADI-T-0695). One row, the same order on each wall (SKADI-T-0820):
//! status chips with live counts, the Genre menu and its chip, an optional
//! facet ("Organize by"), then the sort, the free-text filter and "Select".
//! The row stays under the header while the wall scrolls. A `bulk` slot
//! under the row is for the selection bar of SKADI-T-0696.
//!
//! The order is applied in the page, not in the API. Each wall loads its
//! whole library in one request (`GET /movies`, `GET /series?view=summary`,
//! `GET /books` with no `limit`), so the sort sees every row; there is no
//! server page to get wrong. If a wall ever starts to page (the SKADI-T-0494
//! `limit`/`offset` params), its sort must move to the API.
//!
//! **One comparison.** Every wall sorts through [`compare_items`]. The title
//! and author keys it uses come from the server (`sort_title`, `sort_authors`,
//! SKADI-T-0737), so the web holds no copy of the rule; a record without one
//! falls back to its raw title ([`crate::sorting::key_or_raw`]).

use std::cmp::Ordering;

use aurora_leptos::components::{Button, Menu, MenuItem, Select, TextInput};
use leptos::prelude::*;

use crate::api;
use crate::library_select::Selection;
use crate::sorting::key_or_raw;
use crate::ui::{FilterChip, mirror};

// --- Sort model (pure) ---

/// A column a library wall can be ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortKey {
    Title,
    Added,
    Year,
    Author,
    Status,
}

/// The sort keys of the movie and TV walls, in menu order.
pub const VIDEO_SORT_KEYS: &[SortKey] = &[
    SortKey::Title,
    SortKey::Added,
    SortKey::Year,
    SortKey::Status,
];
/// The sort keys of the audiobook wall, in menu order: author in place of year.
pub const BOOK_SORT_KEYS: &[SortKey] = &[
    SortKey::Title,
    SortKey::Added,
    SortKey::Author,
    SortKey::Status,
];

/// The order the Status sort puts the wall statuses in, ascending — the same
/// order as the status chips (Owned, Wanted, Downloading).
pub const STATUS_ORDER: &[&str] = &["owned", "wanted", "downloading"];

impl SortKey {
    /// The stable id stored in localStorage and used as the `<option>` value.
    pub fn key(self) -> &'static str {
        match self {
            SortKey::Title => "title",
            SortKey::Added => "added",
            SortKey::Year => "year",
            SortKey::Author => "author",
            SortKey::Status => "status",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Title => "Title",
            SortKey::Added => "Date added",
            SortKey::Year => "Year",
            SortKey::Author => "Author",
            SortKey::Status => "Status",
        }
    }

    pub fn from_key(s: &str) -> Option<SortKey> {
        [
            SortKey::Title,
            SortKey::Added,
            SortKey::Year,
            SortKey::Author,
            SortKey::Status,
        ]
        .into_iter()
        .find(|k| k.key() == s)
    }

    /// The direction a key starts in when it is picked: A–Z for names and
    /// status, newest first for dates and years.
    pub fn default_asc(self) -> bool {
        !matches!(self, SortKey::Added | SortKey::Year)
    }
}

/// The sort of one wall: a key and a direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortState {
    pub key: SortKey,
    pub asc: bool,
}

impl Default for SortState {
    /// Title, A–Z — the order a library is expected to open in.
    fn default() -> Self {
        SortState {
            key: SortKey::Title,
            asc: true,
        }
    }
}

impl SortState {
    /// The state after `key` is picked from the menu: the same state if it is
    /// already the key, else that key in its default direction.
    #[must_use]
    pub fn picked(self, key: SortKey) -> SortState {
        if key == self.key {
            self
        } else {
            SortState {
                key,
                asc: key.default_asc(),
            }
        }
    }

    /// The state after the direction button is pressed.
    #[must_use]
    pub fn flipped(self) -> SortState {
        SortState {
            asc: !self.asc,
            ..self
        }
    }

    /// `"title:asc"` — the localStorage form.
    pub fn encode(self) -> String {
        format!(
            "{}:{}",
            self.key.key(),
            if self.asc { "asc" } else { "desc" }
        )
    }

    /// Parse [`SortState::encode`]'s form. `None` for anything else, and for a
    /// key the wall does not offer (`allowed`).
    pub fn decode(s: &str, allowed: &[SortKey]) -> Option<SortState> {
        let (k, d) = s.split_once(':')?;
        let key = SortKey::from_key(k).filter(|k| allowed.contains(k))?;
        let asc = match d {
            "asc" => true,
            "desc" => false,
            _ => return None,
        };
        Some(SortState { key, asc })
    }

    /// The stored state, or the default when nothing usable is stored.
    pub fn restore(stored: Option<&str>, allowed: &[SortKey]) -> SortState {
        stored
            .and_then(|s| SortState::decode(s, allowed))
            .unwrap_or_default()
    }

    /// `"↑"` A–Z / oldest first, `"↓"` the reverse.
    pub fn arrow(self) -> &'static str {
        if self.asc { "↑" } else { "↓" }
    }

    /// The direction in words, for the button's title and aria-label.
    pub fn direction_label(self) -> &'static str {
        match (self.key, self.asc) {
            (SortKey::Added | SortKey::Year, true) => "Oldest first",
            (SortKey::Added | SortKey::Year, false) => "Newest first",
            (SortKey::Status, true) => "Owned first",
            (SortKey::Status, false) => "Downloading first",
            (_, true) => "A to Z",
            (_, false) => "Z to A",
        }
    }
}

/// What a wall row gives the sort. Implemented for the three library records.
pub trait LibraryItem {
    fn item_id(&self) -> &str;
    fn item_title(&self) -> &str;
    /// The key the title sort reads: the server's `sort_title` (SKADI-T-0737),
    /// else the raw title.
    fn item_sort_title(&self) -> String {
        key_or_raw(None, self.item_title())
    }
    /// The server `added_at` (RFC 3339), when the record carries one.
    fn item_added_at(&self) -> Option<&str>;
    fn item_year(&self) -> Option<u16> {
        None
    }
    /// The key the Author sort reads: the first credited author's surname-first
    /// key from the server, else the raw name.
    fn item_sort_author(&self) -> Option<String> {
        None
    }
    /// The wall status: `owned`, `wanted` or `downloading`.
    fn item_status(&self) -> &'static str;
}

impl LibraryItem for api::Movie {
    fn item_id(&self) -> &str {
        &self.id
    }
    fn item_title(&self) -> &str {
        &self.title
    }
    fn item_sort_title(&self) -> String {
        key_or_raw(self.sort_title.as_deref(), &self.title)
    }
    fn item_added_at(&self) -> Option<&str> {
        self.added_at.as_deref()
    }
    fn item_year(&self) -> Option<u16> {
        self.year
    }
    fn item_status(&self) -> &'static str {
        crate::movies::movie_lib_status(self)
    }
}

impl LibraryItem for api::Series {
    fn item_id(&self) -> &str {
        &self.id
    }
    fn item_title(&self) -> &str {
        &self.title
    }
    fn item_sort_title(&self) -> String {
        key_or_raw(self.sort_title.as_deref(), &self.title)
    }
    fn item_added_at(&self) -> Option<&str> {
        self.added_at.as_deref()
    }
    fn item_year(&self) -> Option<u16> {
        self.year
    }
    fn item_status(&self) -> &'static str {
        crate::tv::series_lib_status(self)
    }
}

impl LibraryItem for api::Book {
    fn item_id(&self) -> &str {
        &self.id
    }
    fn item_title(&self) -> &str {
        &self.title
    }
    fn item_sort_title(&self) -> String {
        crate::audiobooks::book_sort_title(self)
    }
    fn item_added_at(&self) -> Option<&str> {
        self.added_at.as_deref()
    }
    fn item_year(&self) -> Option<u16> {
        self.year
    }
    /// The first non-blank author: the same pick as the author clusters
    /// ([`crate::audiobooks::group_books_by_author`]).
    fn item_sort_author(&self) -> Option<String> {
        crate::audiobooks::primary_author_key(self)
    }
    fn item_status(&self) -> &'static str {
        crate::audiobooks::audiobook_lib_status(self)
    }
}

/// Sort key for a server timestamp. The server writes RFC 3339 in UTC with
/// `Z` and only as many fraction digits as it needs ("…:01Z", "…:01.5Z",
/// "…:01.123456Z"), so the raw strings do not sort in time order inside one
/// second. This pads the fraction to nine digits. A string in another form
/// is used as is. `None` for a blank value.
pub fn added_sort_key(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let Some(body) = raw.strip_suffix('Z') else {
        return Some(raw.to_string());
    };
    let (secs, frac) = body.split_once('.').unwrap_or((body, ""));
    if !frac.chars().all(|c| c.is_ascii_digit()) || frac.len() > 9 {
        return Some(raw.to_string());
    }
    Some(format!("{secs}.{frac:0<9}Z"))
}

fn status_rank(status: &str) -> usize {
    STATUS_ORDER
        .iter()
        .position(|s| *s == status)
        .unwrap_or(STATUS_ORDER.len())
}

/// Order two values; a missing value goes last in both directions.
fn present_first<T: Ord>(a: Option<T>, b: Option<T>, asc: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            if asc {
                a.cmp(&b)
            } else {
                b.cmp(&a)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// **The** wall order (SKADI-T-0695). The chosen key first, in the chosen
/// direction, with a missing value (no year, no author, no date) last. Ties
/// go to the title key A–Z, then the id, so equal rows keep one order between
/// renders. Pure.
pub fn compare_items<T: LibraryItem>(a: &T, b: &T, sort: SortState) -> Ordering {
    let primary = match sort.key {
        SortKey::Title => present_first(
            Some(a.item_sort_title()),
            Some(b.item_sort_title()),
            sort.asc,
        ),
        SortKey::Added => present_first(
            a.item_added_at().and_then(added_sort_key),
            b.item_added_at().and_then(added_sort_key),
            sort.asc,
        ),
        SortKey::Year => present_first(a.item_year(), b.item_year(), sort.asc),
        SortKey::Author => present_first(a.item_sort_author(), b.item_sort_author(), sort.asc),
        SortKey::Status => present_first(
            Some(status_rank(a.item_status())),
            Some(status_rank(b.item_status())),
            sort.asc,
        ),
    };
    primary
        .then_with(|| a.item_sort_title().cmp(&b.item_sort_title()))
        .then_with(|| a.item_id().cmp(b.item_id()))
}

/// Sort `items` in place by [`compare_items`].
pub fn sort_items<T: LibraryItem>(items: &mut [T], sort: SortState) {
    items.sort_by(|a, b| compare_items(a, b, sort));
}

/// Live chip counts of a wall.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LibCounts {
    pub total: usize,
    pub owned: usize,
    pub wanted: usize,
    pub downloading: usize,
}

impl LibCounts {
    /// Count wall statuses. A status other than `owned`/`downloading` is
    /// `wanted`, as the chips filter it.
    pub fn of<'a>(statuses: impl IntoIterator<Item = &'a str>) -> LibCounts {
        let mut c = LibCounts::default();
        for s in statuses {
            c.total += 1;
            match s {
                "owned" => c.owned += 1,
                "downloading" => c.downloading += 1,
                _ => c.wanted += 1,
            }
        }
        c
    }

    /// The count a chip shows: `all` (or any other key) is the total.
    pub fn get(self, chip: &str) -> usize {
        match chip {
            "owned" => self.owned,
            "wanted" => self.wanted,
            "downloading" => self.downloading,
            _ => self.total,
        }
    }
}

/// Whether a row passes the status chip (`all` passes everything).
pub fn chip_matches(chip: &str, status: &str) -> bool {
    chip == "all" || chip == status
}

// --- Persistence ---

/// Read a localStorage value. `None` when storage is not available.
pub fn local_get(key: &str) -> Option<String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
}

/// Write a localStorage value; a failure (private mode, quota) is ignored.
pub fn local_set(key: &str, value: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(key, value);
    }
}

/// The localStorage keys of the three walls' sorts.
pub const MOVIES_SORT_STORAGE: &str = "movies_sort";
pub const TV_SORT_STORAGE: &str = "tv_sort";
pub const AUDIOBOOKS_SORT_STORAGE: &str = "audiobooks_sort";

/// A wall's sort signal, started from what `storage_key` holds. The
/// [`LibraryToolbar`] writes it back on each change.
pub fn stored_sort(storage_key: &str, allowed: &[SortKey]) -> RwSignal<SortState> {
    RwSignal::new(SortState::restore(
        local_get(storage_key).as_deref(),
        allowed,
    ))
}

// --- The component ---

/// The toolbar over a library wall.
///
/// The page owns the state (`filter`, `text`, `sort`) and does the filtering
/// and sorting itself (with [`chip_matches`] and [`sort_items`]); the
/// toolbar only shows the controls and writes the sort to `storage_key`.
///
/// Slots and options:
/// - `genres` and `genre`: the genres the wall's items carry, most common
///   first, and the one picked. The toolbar shows a "Genre" menu, and the
///   picked genre as one chip that removes it (SKADI-T-0820). No menu while
///   the list is empty.
/// - `facets`: more controls after the genre ("Organize by").
/// - `select` and `can_select`: the wall's selection. The toolbar shows
///   "Select" at the end of the row while select mode is off and
///   `can_select` is true.
/// - `bulk`: the selection bar of SKADI-T-0696. It renders as the last row
///   of the toolbar (`.lib-toolbar-bulk`, full width, under the controls),
///   so a bulk bar sits with the filter it acts under.
/// - `sort_hidden`: hide the sort control (the audiobook wall when it is
///   organized into clusters, which have their own order).
#[component]
pub fn LibraryToolbar(
    /// `(key, label)` per status chip, in order; `key` is `all` or a wall status.
    chips: &'static [(&'static str, &'static str)],
    filter: RwSignal<&'static str>,
    #[prop(into)] counts: Signal<LibCounts>,
    text: RwSignal<String>,
    placeholder: &'static str,
    sort: RwSignal<SortState>,
    sort_keys: &'static [SortKey],
    storage_key: &'static str,
    #[prop(optional, into)] genres: Option<Signal<Vec<(String, usize)>>>,
    #[prop(optional)] genre: Option<RwSignal<Option<String>>>,
    #[prop(optional, into)] facets: Option<ViewFn>,
    #[prop(optional)] select: Option<Selection>,
    #[prop(optional, into)] can_select: MaybeProp<bool>,
    #[prop(optional, into)] bulk: Option<ViewFn>,
    #[prop(optional, into)] sort_hidden: MaybeProp<bool>,
) -> impl IntoView {
    let set_sort = move |next: SortState| {
        sort.set(next);
        local_set(storage_key, &next.encode());
    };
    let chip_views = chips
        .iter()
        .map(|&(key, label)| {
            view! {
                <FilterChip label=label count=Signal::derive(move || counts.get().get(key).to_string())
                    active=Signal::derive(move || filter.get() == key)
                    on_click=Callback::new(move |()| filter.set(key))/>
            }
        })
        .collect_view();
    let options = sort_keys
        .iter()
        .map(|&k| (k.key().to_string(), k.label().to_string()))
        .collect::<Vec<_>>();
    let sort_value = mirror(move || sort.get().key.key().to_string());
    // The Genre menu, and the picked genre as one chip that removes it.
    let genre_ui = genres.zip(genre).map(|(list, picked)| {
        view! {
            <div
                class="lib-genre"
                style:display=move || if list.with(Vec::is_empty) { "none" } else { "" }
            >
                <Menu label="Genre">
                    {move || list.get().into_iter().map(|(name, n)| {
                        let pick = name.clone();
                        view! {
                            <MenuItem on_click=Callback::new(move |()| picked.set(Some(pick.clone())))>
                                {name}
                                <span class="lib-genre-n mono">{n}</span>
                            </MenuItem>
                        }
                    }).collect_view()}
                </Menu>
                {move || picked.get().map(|g| view! {
                    <button
                        type="button"
                        class="cl-chip filter-chip cl-chip--active active lib-genre-chip"
                        aria-pressed="true"
                        aria-label=format!("{g}: remove the genre filter")
                        on:click=move |_| picked.set(None)
                    >
                        {g.clone()}
                        <span aria-hidden="true">" ×"</span>
                    </button>
                })}
            </div>
        }
    });
    let select_ui = select.map(|sel| {
        view! {
            {move || (can_select.get().unwrap_or(false) && !sel.mode.get()).then(|| view! {
                <Button variant="default" class:bulk-toggle=true
                    on_click=Callback::new(move |()| sel.mode.set(true))>"Select"</Button>
            })}
        }
    });
    view! {
        <div class="filter-bar lib-toolbar">
            <div class="lib-toolbar-row">
                <div class="lib-toolbar-filters">
                    <div class="filter-chips">{chip_views}</div>
                    {genre_ui}
                    {facets.map(|f| f.run())}
                </div>
                <div class="lib-toolbar-tools">
                    <div
                        class="lib-sort"
                        style:display=move || if sort_hidden.get().unwrap_or(false) { "none" } else { "" }
                    >
                        <span class="org-label mono" aria-hidden="true">"Sort"</span>
                        <Select aria_label="Sort by" option_pairs=options value=sort_value
                            on_change=Callback::new(move |v: String| {
                                if let Some(k) = SortKey::from_key(&v) {
                                    set_sort(sort.get_untracked().picked(k));
                                }
                            })/>
                        <Button variant="default" class:lib-sort-dir=true
                            attr:title=move || sort.get().direction_label()
                            attr:aria-label=move || sort.get().direction_label()
                            on_click=Callback::new(move |()| set_sort(sort.get_untracked().flipped()))
                        >
                            {move || sort.get().arrow()}
                        </Button>
                    </div>
                    <div class="lib-filter">
                        <TextInput value=text placeholder=placeholder aria_label=placeholder/>
                    </div>
                    {select_ui}
                </div>
            </div>
            {bulk.map(|b| view! { <div class="lib-toolbar-bulk">{b.run()}</div> })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct Row {
        id: &'static str,
        title: &'static str,
        added: Option<&'static str>,
        year: Option<u16>,
        /// The keys a server would emit (SKADI-T-0737).
        sort_title: Option<&'static str>,
        author_key: Option<&'static str>,
        status: &'static str,
    }

    impl LibraryItem for Row {
        fn item_id(&self) -> &str {
            self.id
        }
        fn item_title(&self) -> &str {
            self.title
        }
        fn item_sort_title(&self) -> String {
            key_or_raw(self.sort_title, self.title)
        }
        fn item_added_at(&self) -> Option<&str> {
            self.added
        }
        fn item_year(&self) -> Option<u16> {
            self.year
        }
        fn item_sort_author(&self) -> Option<String> {
            self.author_key.map(str::to_string)
        }
        fn item_status(&self) -> &'static str {
            self.status
        }
    }

    fn row(id: &'static str, title: &'static str) -> Row {
        Row {
            id,
            title,
            added: None,
            year: None,
            sort_title: None,
            author_key: None,
            status: "wanted",
        }
    }

    fn ids(rows: &[Row]) -> Vec<&'static str> {
        rows.iter().map(|r| r.id).collect()
    }

    fn sorted(mut rows: Vec<Row>, key: SortKey, asc: bool) -> Vec<&'static str> {
        sort_items(&mut rows, SortState { key, asc });
        ids(&rows)
    }

    #[test]
    fn titles_order_by_the_server_key() {
        // The server drops the article; the web only reads the key.
        let mut hobbit = row("h", "The Hobbit");
        hobbit.sort_title = Some("hobbit");
        let rows = vec![row("z", "Zodiac"), hobbit, row("a", "Alien")];
        assert_eq!(sorted(rows.clone(), SortKey::Title, true), ["a", "h", "z"]);
        assert_eq!(sorted(rows, SortKey::Title, false), ["z", "h", "a"]);
    }

    #[test]
    fn a_record_without_a_key_orders_by_its_raw_title() {
        // An older server sends no key: "The Hobbit" files under T.
        let rows = vec![
            row("z", "Zodiac"),
            row("h", "The Hobbit"),
            row("a", "Alien"),
        ];
        assert_eq!(sorted(rows, SortKey::Title, true), ["a", "h", "z"]);
        let rows = vec![row("t", "The Hobbit"), row("s", "Solaris")];
        assert_eq!(sorted(rows, SortKey::Title, true), ["s", "t"]);
    }

    #[test]
    fn added_sorts_in_time_order_whatever_the_fraction() {
        assert_eq!(
            added_sort_key("2026-10-07T10:12:01Z").as_deref(),
            Some("2026-10-07T10:12:01.000000000Z")
        );
        assert_eq!(
            added_sort_key("2026-10-07T10:12:01.5Z").as_deref(),
            Some("2026-10-07T10:12:01.500000000Z")
        );
        assert_eq!(added_sort_key(" "), None);
        assert_eq!(added_sort_key("yesterday").as_deref(), Some("yesterday"));
        // Raw, ".5Z" < "Z" would put the later one first.
        let mut a = row("whole", "x");
        a.added = Some("2026-10-07T10:12:01Z");
        let mut b = row("half", "x");
        b.added = Some("2026-10-07T10:12:01.5Z");
        let mut c = row("next-day", "x");
        c.added = Some("2026-10-08T00:00:00.000001Z");
        let none = row("none", "x");
        let rows = vec![none, c, b, a];
        assert_eq!(
            sorted(rows.clone(), SortKey::Added, true),
            ["whole", "half", "next-day", "none"]
        );
        // Newest first; the row with no date stays last.
        assert_eq!(
            sorted(rows, SortKey::Added, false),
            ["next-day", "half", "whole", "none"]
        );
    }

    #[test]
    fn year_sorts_with_missing_years_last() {
        let mut a = row("a", "A");
        a.year = Some(1999);
        let mut b = row("b", "B");
        b.year = Some(2024);
        let c = row("c", "C");
        let rows = vec![c, b, a];
        assert_eq!(sorted(rows.clone(), SortKey::Year, true), ["a", "b", "c"]);
        assert_eq!(sorted(rows, SortKey::Year, false), ["b", "a", "c"]);
    }

    #[test]
    fn author_sorts_by_surname() {
        let mut king = row("king", "It");
        king.author_key = Some("king stephen");
        let mut le_guin = row("leguin", "Earthsea");
        le_guin.author_key = Some("le guin ursula k.");
        let mut asimov = row("asimov", "Foundation");
        asimov.author_key = Some("asimov isaac");
        let anon = row("anon", "Beowulf");
        let rows = vec![anon, le_guin, king, asimov];
        assert_eq!(
            sorted(rows.clone(), SortKey::Author, true),
            ["asimov", "king", "leguin", "anon"]
        );
        assert_eq!(
            sorted(rows, SortKey::Author, false),
            ["leguin", "king", "asimov", "anon"]
        );
    }

    #[test]
    fn status_sorts_in_chip_order_then_by_title() {
        let mut o = row("o", "Zed");
        o.status = "owned";
        let mut d = row("d", "Alpha");
        d.status = "downloading";
        let w1 = row("w1", "The Middle");
        let w2 = row("w2", "Beta");
        let rows = vec![d, w1, o, w2];
        assert_eq!(
            sorted(rows.clone(), SortKey::Status, true),
            ["o", "w2", "w1", "d"]
        );
        // Reversed status; ties still A–Z by title.
        assert_eq!(sorted(rows, SortKey::Status, false), ["d", "w2", "w1", "o"]);
    }

    #[test]
    fn equal_rows_keep_one_order() {
        let rows = vec![row("b", "Same"), row("a", "Same"), row("c", "The Same")];
        assert_eq!(sorted(rows.clone(), SortKey::Year, true), ["a", "b", "c"]);
        assert_eq!(sorted(rows, SortKey::Year, false), ["a", "b", "c"]);
    }

    #[test]
    fn sort_state_round_trips_and_rejects_keys_the_wall_lacks() {
        for &k in BOOK_SORT_KEYS.iter().chain(VIDEO_SORT_KEYS) {
            for asc in [true, false] {
                let s = SortState { key: k, asc };
                assert_eq!(SortState::decode(&s.encode(), &[k]), Some(s));
            }
        }
        assert_eq!(SortState::decode("year:desc", BOOK_SORT_KEYS), None);
        assert_eq!(SortState::decode("author:asc", VIDEO_SORT_KEYS), None);
        assert_eq!(SortState::decode("title", VIDEO_SORT_KEYS), None);
        assert_eq!(SortState::decode("title:up", VIDEO_SORT_KEYS), None);
        assert_eq!(
            SortState::restore(Some("garbage"), VIDEO_SORT_KEYS),
            SortState::default()
        );
        assert_eq!(
            SortState::restore(None, VIDEO_SORT_KEYS),
            SortState::default()
        );
        assert_eq!(
            SortState::restore(Some("added:desc"), VIDEO_SORT_KEYS),
            SortState {
                key: SortKey::Added,
                asc: false
            }
        );
    }

    #[test]
    fn picking_a_key_starts_in_its_default_direction() {
        let s = SortState::default();
        assert_eq!(
            s.picked(SortKey::Added),
            SortState {
                key: SortKey::Added,
                asc: false
            }
        );
        assert!(s.picked(SortKey::Status).asc);
        let flipped = s.flipped();
        assert!(!flipped.asc);
        // Picking the current key keeps its direction.
        assert_eq!(flipped.picked(SortKey::Title), flipped);
        assert_eq!(s.arrow(), "↑");
        assert_eq!(flipped.direction_label(), "Z to A");
    }

    #[test]
    fn counts_add_up_to_the_total() {
        let c = LibCounts::of(["owned", "wanted", "downloading", "owned", "other"]);
        assert_eq!(
            c,
            LibCounts {
                total: 5,
                owned: 2,
                wanted: 2,
                downloading: 1
            }
        );
        assert_eq!(c.get("all"), 5);
        assert_eq!(c.get("owned"), 2);
        assert!(chip_matches("all", "owned"));
        assert!(chip_matches("wanted", "wanted"));
        assert!(!chip_matches("owned", "wanted"));
    }
}
