//! The harness's catalog (SKADI-T-0829): the films, shows and audiobooks its
//! mock providers know, so a browser test has a library to look at.
//!
//! Every name here is invented. A screenshot of the harness shows no real
//! title, cover or person, and can be shared.
//!
//! The Matrix (TMDB 603) and Project Hail Mary (ASIN B08G9PRS1K) stay: the
//! specs older than the catalog add them by id, and a search or lookup that
//! matches nothing still answers with them.

use std::sync::OnceLock;

use chrono::NaiveDate;

/// The base URL of the poster server ([`crate::mocks::spawn_posters`]), set
/// once at startup.
pub static POSTER_BASE: OnceLock<String> = OnceLock::new();

/// A poster the harness draws itself (`GET <poster server>/poster/{label}`).
pub fn poster_url(label: &str) -> String {
    let base = POSTER_BASE.get().map_or("", String::as_str);
    let label: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{base}/poster/{label}")
}

pub struct Film {
    pub tmdb: u64,
    pub title: &'static str,
    pub year: u16,
    pub genres: &'static [&'static str],
    pub runtime: u32,
    pub rating: &'static str,
    /// `(id, name)` of the franchise the film belongs to.
    pub collection: Option<(i64, &'static str)>,
}

pub const MATRIX_TMDB: u64 = 603;

const HARBOUR: Option<(i64, &str)> = Some((9100, "Harbour Lights Collection"));

#[rustfmt::skip]
pub const FILMS: &[Film] = &[
    Film { tmdb: MATRIX_TMDB, title: "The Matrix", year: 1999, genres: &["Action", "Science Fiction"], runtime: 136, rating: "R", collection: None },
    Film { tmdb: 9001, title: "Amber Tide", year: 1974, genres: &["Drama"], runtime: 112, rating: "PG", collection: None },
    Film { tmdb: 9002, title: "Borrowed Light", year: 2011, genres: &["Drama", "Romance"], runtime: 104, rating: "PG-13", collection: None },
    Film { tmdb: 9003, title: "Cold Harbour", year: 1988, genres: &["Thriller", "Crime"], runtime: 118, rating: "R", collection: None },
    Film { tmdb: 9004, title: "Dust and Honey", year: 2003, genres: &["Western"], runtime: 127, rating: "PG-13", collection: None },
    Film { tmdb: 9005, title: "Eleventh Winter", year: 2019, genres: &["Horror"], runtime: 96, rating: "R", collection: None },
    Film { tmdb: 9006, title: "Falling Upward", year: 1996, genres: &["Comedy"], runtime: 92, rating: "PG", collection: None },
    Film { tmdb: 9007, title: "Glass Orchard", year: 2015, genres: &["Fantasy", "Family"], runtime: 101, rating: "PG", collection: None },
    Film { tmdb: 9008, title: "Hollow Crown Road", year: 1981, genres: &["Horror", "Mystery"], runtime: 99, rating: "R", collection: None },
    Film { tmdb: 9009, title: "Iron Lullaby", year: 2008, genres: &["Action", "Thriller"], runtime: 121, rating: "R", collection: None },
    Film { tmdb: 9010, title: "Jackdaw Summer", year: 1992, genres: &["Family", "Adventure"], runtime: 94, rating: "G", collection: None },
    Film { tmdb: 9011, title: "Kite Season", year: 2021, genres: &["Animation", "Family"], runtime: 88, rating: "G", collection: None },
    Film { tmdb: 9012, title: "Last Train to Vesper", year: 1967, genres: &["Mystery", "Crime"], runtime: 109, rating: "PG", collection: None },
    Film { tmdb: 9013, title: "Midnight Cartography", year: 2017, genres: &["Science Fiction"], runtime: 131, rating: "PG-13", collection: None },
    Film { tmdb: 9014, title: "Nine Lanterns", year: 2001, genres: &["Fantasy", "Adventure"], runtime: 143, rating: "PG-13", collection: None },
    Film { tmdb: 9015, title: "Open Water Signal", year: 2013, genres: &["Thriller"], runtime: 97, rating: "PG-13", collection: None },
    Film { tmdb: 9016, title: "Paper Satellites", year: 1985, genres: &["Comedy", "Science Fiction"], runtime: 103, rating: "PG", collection: None },
    Film { tmdb: 9017, title: "Quiet Engines", year: 2022, genres: &["Science Fiction", "Drama"], runtime: 124, rating: "PG-13", collection: None },
    Film { tmdb: 9018, title: "Red Clay", year: 1979, genres: &["Western", "Drama"], runtime: 115, rating: "R", collection: None },
    Film { tmdb: 9019, title: "Salt and Signal", year: 2006, genres: &["War", "History"], runtime: 138, rating: "R", collection: None },
    Film { tmdb: 9020, title: "The Tin Astronomer", year: 1999, genres: &["Animation", "Adventure"], runtime: 86, rating: "G", collection: None },
    Film { tmdb: 9021, title: "Under the Linden", year: 1958, genres: &["Romance"], runtime: 98, rating: "G", collection: None },
    Film { tmdb: 9022, title: "Velvet Static", year: 2010, genres: &["Music", "Drama"], runtime: 107, rating: "R", collection: None },
    Film { tmdb: 9023, title: "Winter Arithmetic", year: 2016, genres: &["Crime", "Thriller"], runtime: 119, rating: "R", collection: None },
    Film { tmdb: 9024, title: "Yellow Door", year: 1990, genres: &["Horror"], runtime: 91, rating: "R", collection: None },
    Film { tmdb: 9025, title: "Zero Meridian", year: 2024, genres: &["Action", "Adventure"], runtime: 128, rating: "PG-13", collection: None },
    Film { tmdb: 9026, title: "The Lamplighter's Map", year: 2004, genres: &["Fantasy"], runtime: 117, rating: "PG", collection: None },
    Film { tmdb: 9027, title: "A Field of Radios", year: 1983, genres: &["Documentary"], runtime: 84, rating: "G", collection: None },
    Film { tmdb: 9028, title: "Small Hours", year: 2018, genres: &["Comedy", "Romance"], runtime: 95, rating: "PG-13", collection: None },
    Film { tmdb: 9029, title: "The Long Thaw", year: 1971, genres: &["Drama", "History"], runtime: 152, rating: "PG", collection: None },
    Film { tmdb: 9030, title: "Harbour Lights", year: 2005, genres: &["Action", "Crime"], runtime: 113, rating: "PG-13", collection: HARBOUR },
    Film { tmdb: 9031, title: "Harbour Lights: Ebb", year: 2008, genres: &["Action", "Crime"], runtime: 119, rating: "PG-13", collection: HARBOUR },
    Film { tmdb: 9032, title: "Harbour Lights: Flood", year: 2012, genres: &["Action", "Crime"], runtime: 126, rating: "PG-13", collection: HARBOUR },
    Film { tmdb: 9033, title: "Counting Rooks", year: 1994, genres: &["Mystery"], runtime: 102, rating: "PG", collection: None },
    Film { tmdb: 9034, title: "The Understudy's Coat", year: 2014, genres: &["Comedy"], runtime: 90, rating: "PG", collection: None },
    Film { tmdb: 9035, title: "Second Moon", year: 2020, genres: &["Science Fiction", "Horror"], runtime: 108, rating: "R", collection: None },
    Film { tmdb: 9036, title: "100 Paper Boats", year: 2009, genres: &["Animation"], runtime: 79, rating: "G", collection: None },
];

pub fn film(tmdb: u64) -> Option<&'static Film> {
    FILMS.iter().find(|f| f.tmdb == tmdb)
}

pub struct Show {
    pub tvdb: u64,
    pub title: &'static str,
    pub year: u16,
    pub genres: &'static [&'static str],
    pub network: &'static str,
    pub ended: bool,
    pub rating: &'static str,
    /// Regular seasons, each of [`EPISODES_PER_SEASON`] episodes.
    pub seasons: u16,
    /// Episodes in season 0.
    pub specials: u16,
}

pub const EPISODES_PER_SEASON: u16 = 4;

#[rustfmt::skip]
pub const SHOWS: &[Show] = &[
    Show { tvdb: 7001, title: "Ashfall", year: 2016, genres: &["Drama", "Mystery"], network: "Northlight", ended: true, rating: "TV-MA", seasons: 3, specials: 2 },
    Show { tvdb: 7002, title: "Brightwater", year: 2021, genres: &["Comedy"], network: "Channel Nine East", ended: false, rating: "TV-PG", seasons: 2, specials: 0 },
    Show { tvdb: 7003, title: "Copper Hollow", year: 2009, genres: &["Crime", "Drama"], network: "Northlight", ended: true, rating: "TV-14", seasons: 4, specials: 0 },
    Show { tvdb: 7004, title: "The Deep End Diner", year: 2018, genres: &["Comedy", "Family"], network: "Kestrel", ended: false, rating: "TV-G", seasons: 2, specials: 1 },
    Show { tvdb: 7005, title: "Evenfall", year: 2023, genres: &["Science Fiction"], network: "Kestrel", ended: false, rating: "TV-14", seasons: 1, specials: 0 },
    Show { tvdb: 7006, title: "Foxglove Lane", year: 1998, genres: &["Mystery"], network: "Channel Nine East", ended: true, rating: "TV-PG", seasons: 3, specials: 0 },
    Show { tvdb: 7007, title: "Greywater Station", year: 2012, genres: &["Science Fiction", "Drama"], network: "Northlight", ended: true, rating: "TV-14", seasons: 2, specials: 0 },
    Show { tvdb: 7008, title: "Halcyon Row", year: 2020, genres: &["Drama"], network: "Kestrel", ended: false, rating: "TV-MA", seasons: 2, specials: 0 },
    Show { tvdb: 7009, title: "Ironbridge", year: 2005, genres: &["Action", "Adventure"], network: "Northlight", ended: true, rating: "TV-14", seasons: 3, specials: 0 },
    Show { tvdb: 7010, title: "Juniper Court", year: 2014, genres: &["Animation", "Family"], network: "Channel Nine East", ended: true, rating: "TV-Y7", seasons: 2, specials: 0 },
];

pub fn show(tvdb: u64) -> Option<&'static Show> {
    SHOWS.iter().find(|s| s.tvdb == tvdb)
}

pub struct Book {
    pub asin: &'static str,
    pub title: &'static str,
    /// Index into [`AUTHORS`].
    pub author: usize,
    pub narrator: &'static str,
    pub year: i32,
    pub minutes: u32,
    /// `(name, position)`.
    pub series: Option<(&'static str, &'static str)>,
}

/// `(asin, name)`.
pub const AUTHORS: &[(&str, &str)] = &[
    ("B0E2EA0001", "Mara Ellison"),
    ("B0E2EA0002", "Tobias Rhee"),
    ("B0E2EA0003", "Ines Varga"),
    ("B0E2EA0004", "Calder Whitlock"),
    ("B0E2EA0005", "Nadia Okafor"),
];

const SALTMARSH: &str = "The Saltmarsh Chronicles";
const LANTERN: &str = "Lantern Station";

#[rustfmt::skip]
pub const BOOKS: &[Book] = &[
    Book { asin: "B0E2E00001", title: "The Reed Cutter", author: 0, narrator: "Jo Marsh", year: 2014, minutes: 612, series: Some((SALTMARSH, "1")) },
    Book { asin: "B0E2E00002", title: "A Tide of Lamps", author: 0, narrator: "Jo Marsh", year: 2015, minutes: 655, series: Some((SALTMARSH, "2")) },
    Book { asin: "B0E2E00003", title: "The Drowned Orchard", author: 0, narrator: "Jo Marsh", year: 2017, minutes: 701, series: Some((SALTMARSH, "3")) },
    Book { asin: "B0E2E00004", title: "Salt Crown", author: 0, narrator: "Jo Marsh", year: 2019, minutes: 748, series: Some((SALTMARSH, "4")) },
    Book { asin: "B0E2E00005", title: "The Last Ferry", author: 0, narrator: "Jo Marsh", year: 2022, minutes: 802, series: Some((SALTMARSH, "5")) },
    Book { asin: "B0E2E00006", title: "Arrivals Board", author: 1, narrator: "Sam Leung", year: 2018, minutes: 498, series: Some((LANTERN, "1")) },
    Book { asin: "B0E2E00007", title: "Platform Nine North", author: 1, narrator: "Sam Leung", year: 2019, minutes: 521, series: Some((LANTERN, "2")) },
    Book { asin: "B0E2E00008", title: "The Signalman's Ledger", author: 1, narrator: "Sam Leung", year: 2021, minutes: 547, series: Some((LANTERN, "3")) },
    Book { asin: "B0E2E00009", title: "Terminus", author: 1, narrator: "Sam Leung", year: 2023, minutes: 590, series: Some((LANTERN, "4")) },
    Book { asin: "B0E2E00010", title: "A Small Atlas of Weather", author: 2, narrator: "Robin Hale", year: 2010, minutes: 384, series: None },
    Book { asin: "B0E2E00011", title: "The Beekeeper's Almanac", author: 2, narrator: "Robin Hale", year: 2013, minutes: 422, series: None },
    Book { asin: "B0E2E00012", title: "Letters to a Lighthouse", author: 2, narrator: "Jamie Frost", year: 2016, minutes: 361, series: None },
    Book { asin: "B0E2E00013", title: "Quarry Road", author: 3, narrator: "Jamie Frost", year: 2008, minutes: 677, series: None },
    Book { asin: "B0E2E00014", title: "The Glass Ledger", author: 3, narrator: "Jamie Frost", year: 2011, minutes: 713, series: None },
    Book { asin: "B0E2E00015", title: "Nine Kinds of Rain", author: 3, narrator: "Robin Hale", year: 2020, minutes: 455, series: None },
    Book { asin: "B0E2E00016", title: "Understory", author: 4, narrator: "Ada Quill", year: 2012, minutes: 530, series: None },
    Book { asin: "B0E2E00017", title: "The Cartographer's Apprentice", author: 4, narrator: "Ada Quill", year: 2015, minutes: 568, series: None },
    Book { asin: "B0E2E00018", title: "Zinc and Starlight", author: 4, narrator: "Ada Quill", year: 2018, minutes: 601, series: None },
    Book { asin: "B0E2E00019", title: "101 Ways to Fold a Map", author: 2, narrator: "Robin Hale", year: 2021, minutes: 298, series: None },
    Book { asin: "B0E2E00020", title: "After the Orchard", author: 0, narrator: "Jo Marsh", year: 2024, minutes: 466, series: None },
];

pub fn book(asin: &str) -> Option<&'static Book> {
    BOOKS.iter().find(|b| b.asin == asin)
}

pub fn first_of(year: u16) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(i32::from(year), 3, 1)
}

/// An SVG poster for `label`: a flat ground in a colour of the label's own,
/// with the label on it. No network, no real artwork.
pub fn poster_svg(label: &str) -> String {
    let hash = label
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let hue = hash % 360;
    let words: Vec<&str> = label.split('-').filter(|w| !w.is_empty()).collect();
    let lines: String = words
        .chunks(2)
        .take(5)
        .enumerate()
        .map(|(i, pair)| {
            format!(
                r#"<text x="20" y="{}" font-family="sans-serif" font-size="30" font-weight="700" fill="hsl({hue} 30% 92%)">{}</text>"#,
                70 + i * 38,
                pair.join(" ")
            )
        })
        .collect();
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 342 513" width="342" height="513"><rect width="342" height="513" fill="hsl({hue} 45% 28%)"/><rect y="400" width="342" height="113" fill="hsl({} 50% 20%)"/>{lines}</svg>"#,
        (hue + 40) % 360
    )
}
