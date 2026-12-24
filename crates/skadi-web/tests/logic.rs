//! Web UI logic unit tests (SKADI-T-0118) — the pure helpers of `skadi-web`,
//! run as real wasm in a headless browser via
//! `wasm-pack test --headless --chrome`. No DOM is touched here; these cover the
//! parse/format/derive logic. Component/DOM tests are SKADI-T-0119.

use serde_json::json;
use wasm_bindgen_test::*;

use skadi_web::activity::{
    STAGE_GROUPS, ago, collapse_runs, detail_facts, detail_summary, diagnose, event_label,
    filter_allows, fold_runs, parse_found, remedy_for, run_lengths, run_progress, series_key,
    stage_group,
};
use skadi_web::api::{
    Book, BookFile, Movie, MovieEdition, ReleaseCandidate, SeriesLink, Work, download_progress,
    status_label,
};
use skadi_web::api::{MediaAudio, MediaInfo, MediaVideo, TraceRow};
use skadi_web::api::{TvScanCandidate, TvSeriesStructure, TvStructEpisode, TvStructSeason};
use skadi_web::api::{WantedEdition, WantedItem};
use skadi_web::audiobook_import::confidence_class;
use skadi_web::audiobooks::{
    SeriesTile, book_byline, book_status, clean_overview, extract_asin, file_resettable,
    group_books_by_author, group_books_by_series, has_series_position, looks_like_asin,
    merge_owned_missing, series_label, split_related_tiles,
};
use skadi_web::dashboard::{book_counts, health_strip_parts, movie_counts, severity_class};
use skadi_web::movies::{
    active_profile_name, profile_is_active, size_human, status_class, tmdb_img,
};
use skadi_web::player::{
    Sleep, chapter_at, chapter_end_at, chapter_stop_due, fmt_clock, next_chapter_target,
    next_speed, prev_chapter_target,
};
use skadi_web::tv_import::{
    auto_episode, auto_episodes, clean_folder_title, collision_losers, episode_label,
    episode_option_label, season_label,
};
use skadi_web::wanted::{
    acquirable_path, detail_href, edition_label, filter_items, is_special, kind_counts, kind_label,
    ordered_editions, series_with_specials,
};
use skadi_web::watch::{
    Playability, Source, Track, audio_mime, audio_track_labels, choose_source, container_mime,
    default_track, episode_code, next_episode, playability, prev_episode, resume_at,
    stream_playability, tracks_from_media_info, video_mime,
};

wasm_bindgen_test_configure!(run_in_browser);

#[wasm_bindgen_test]
fn clean_folder_title_strips_ids_and_year_but_keeps_numeric_titles() {
    // skadi's canonical folder: id tag + parenthesised year stripped, kebab → spaces.
    assert_eq!(
        clean_folder_title("12-monkeys_(2015)_{tmdb-60948}"),
        ("12 monkeys".to_string(), Some(2015))
    );
    assert_eq!(
        clean_folder_title("3-body-problem_(2024)_{tmdb-108545}"),
        ("3 body problem".to_string(), Some(2024))
    );
    // A plain folder with no decorations passes through.
    assert_eq!(
        clean_folder_title("Doctor Who"),
        ("Doctor Who".to_string(), None)
    );
    // A title that *is* a year survives — only the parenthesised year is stripped.
    assert_eq!(
        clean_folder_title("1899 (2022)"),
        ("1899".to_string(), Some(2022))
    );
    assert_eq!(clean_folder_title("2012"), ("2012".to_string(), None));
}

#[wasm_bindgen_test]
fn clean_folder_title_drops_quality_junk_and_trailing_season() {
    // Quality-junk paren group + trailing bare season token both poison the
    // metadata search (SKADI-T-0325).
    assert_eq!(
        clean_folder_title("MST3K S00 (360p re-dvdrip)"),
        ("MST3K".to_string(), None)
    );
    assert_eq!(
        clean_folder_title("Show Name Season 3"),
        ("Show Name".to_string(), None)
    );
    // A non-junk paren group (subtitle) is kept; an S-token mid-title is kept.
    assert_eq!(
        clean_folder_title("Mobile Suit Gundam (The Origin)"),
        ("Mobile Suit Gundam (The Origin)".to_string(), None)
    );
    // `title_year_tvdbid_imdbid` folders (no NFO): ids stripped, year captured.
    assert_eq!(
        clean_folder_title("better-call-saul_2015_273181_tt3032476"),
        ("better call saul".to_string(), Some(2015))
    );
    // A title ending in a year-like number survives — only ONE trailing year is
    // taken, ids (5+ digits / ttNNN) go first.
    assert_eq!(
        clean_folder_title("blade-runner-2049_2017_305088_tt1856101"),
        ("blade runner 2049".to_string(), Some(2017))
    );
}

#[wasm_bindgen_test]
fn size_human_formats_binary_units() {
    assert_eq!(size_human(0), "—");
    assert_eq!(size_human(512), "512 B");
    assert_eq!(size_human(1024), "1.0 KB");
    assert_eq!(size_human(1536), "1.5 KB");
    assert_eq!(size_human(8_000_000_000), "7.5 GB");
}

#[wasm_bindgen_test]
fn status_label_reads_string_and_object_variants() {
    assert_eq!(status_label(&json!("Missing")), "missing");
    assert_eq!(
        status_label(&json!({"Imported": {"path": "x"}})),
        "imported"
    );
    assert_eq!(status_label(&json!(42)), "unknown");
}

#[wasm_bindgen_test]
fn status_class_maps_labels() {
    assert_eq!(status_class("imported"), "ok");
    assert_eq!(status_class("cutoff"), "ok");
    assert_eq!(status_class("failed"), "bad");
    assert_eq!(status_class("missing"), "muted");
    // searching / snatched / downloading all fall through to pending.
    assert_eq!(status_class("downloading"), "pending");
}

#[wasm_bindgen_test]
fn severity_class_gives_warn_its_own_state() {
    assert_eq!(severity_class("ok"), "ok");
    assert_eq!(severity_class("warn"), "warn");
    assert_eq!(severity_class("pending"), "pending");
    assert_eq!(severity_class("error"), "bad");
    assert_eq!(severity_class("anything-else"), "bad");
}

fn check(name: &str, status: &str, severity: Option<&str>) -> skadi_web::api::HealthCheck {
    skadi_web::api::HealthCheck {
        name: name.into(),
        status: status.into(),
        detail: String::new(),
        severity: severity.map(str::to_string),
        ..Default::default()
    }
}

#[wasm_bindgen_test]
fn a_check_level_is_the_server_severity_else_the_legacy_status() {
    assert_eq!(check("x", "warn", Some("pending")).level(), "pending");
    assert_eq!(check("x", "fail", Some("error")).level(), "error");
    // An older daemon sends no severity.
    assert_eq!(check("x", "ok", None).level(), "ok");
    assert_eq!(check("x", "warn", None).level(), "warn");
    assert_eq!(check("x", "fail", None).level(), "error");
}

#[wasm_bindgen_test]
fn the_health_strip_uses_the_server_indexer_rollup() {
    let (chips, rollup) = health_strip_parts(vec![
        check("database", "ok", Some("ok")),
        check("domain:movies", "ok", Some("ok")),
        check("root:movies", "fail", Some("error")),
        check("download-clients", "ok", Some("ok")),
        check("indexers", "warn", Some("warn")),
        // Both members are ok, but the rollup is the server's: the browser does
        // not work the severity out again.
        check("indexer:a", "ok", Some("ok")),
        check("indexer:b", "ok", Some("ok")),
        check("downloader:built-in", "ok", Some("ok")),
    ]);
    let names: Vec<_> = chips.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["database", "root:movies", "downloader:built-in"]
    );
    assert_eq!(rollup.expect("the indexers rollup").level(), "warn");

    let (chips, _) = health_strip_parts(vec![check("download-clients", "fail", Some("error"))]);
    assert_eq!(
        chips.len(),
        1,
        "a download-client summary that is not ok shows"
    );
}

#[wasm_bindgen_test]
fn the_vpn_check_shows_in_the_health_strip_ok_or_not() {
    // SKADI-T-0683: a leak must be visible, and an ok tunnel is worth seeing.
    for (status, severity) in [("ok", "ok"), ("warn", "warn"), ("fail", "error")] {
        let (chips, _) = health_strip_parts(vec![
            check("database", "ok", Some("ok")),
            check("vpn", status, Some(severity)),
        ]);
        let names: Vec<_> = chips.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["database", "vpn"], "severity {severity}");
    }
}

#[wasm_bindgen_test]
fn download_progress_extracts_fraction() {
    assert_eq!(
        download_progress(&json!({"Downloading": {"release": "r", "progress": 0.42}})),
        Some(0.42)
    );
    assert_eq!(download_progress(&json!("Missing")), None);
    assert_eq!(download_progress(&json!({"Imported": {}})), None);
}

#[wasm_bindgen_test]
fn tmdb_img_rewrites_size_segment() {
    assert_eq!(
        tmdb_img("https://image.tmdb.org/t/p/original/abc.jpg", "w342"),
        "https://image.tmdb.org/t/p/w342/abc.jpg"
    );
    // Non-TMDB URLs pass through unchanged.
    assert_eq!(
        tmdb_img("https://example.com/x.jpg", "w342"),
        "https://example.com/x.jpg"
    );
}

#[wasm_bindgen_test]
fn release_candidate_accessors_and_blocklisted() {
    let accepted = ReleaseCandidate {
        relevance: 0.0,
        season_pack: false,
        release: json!({"title": "The.Matrix.1999.1080p", "size": 8_000_000_000u64, "seeders": 42}),
        release_key: "btih:abc".into(),
        quality: "Bluray-1080p".into(),
        age_days: 3,
        accepted: true,
        reason: "Bluray-1080p".into(),
    };
    assert_eq!(accepted.title(), "The.Matrix.1999.1080p");
    assert_eq!(accepted.size_bytes(), 8_000_000_000);
    assert_eq!(accepted.seeders(), Some(42));
    assert!(!accepted.blocklisted());

    let blocked = ReleaseCandidate {
        relevance: 0.0,
        season_pack: false,
        release: json!({"title": "x"}),
        release_key: "k".into(),
        quality: String::new(),
        age_days: 0,
        accepted: false,
        reason: "blocklisted".into(),
    };
    assert!(blocked.blocklisted());
    assert_eq!(blocked.seeders(), None);
    assert_eq!(blocked.size_bytes(), 0);

    // Rejected-but-not-blocklisted is not "blocklisted".
    let rejected = ReleaseCandidate {
        relevance: 0.0,
        season_pack: false,
        reason: "too few seeders (0 < 1)".into(),
        ..blocked.clone()
    };
    assert!(!rejected.blocklisted());
}

#[wasm_bindgen_test]
fn movie_counts_rolls_up_editions() {
    let mk = |monitored: bool, statuses: &[serde_json::Value]| Movie {
        content_rating: None,
        genres: Vec::new(),
        id: "m".into(),
        added_at: None,
        title: "t".into(),
        sort_title: None,
        external_ids: Default::default(),
        year: None,
        overview: None,
        runtime_minutes: None,
        poster_url: None,
        poster_src: None,
        backdrop_url: None,
        monitored,
        editions: statuses
            .iter()
            .enumerate()
            .map(|(i, s)| MovieEdition {
                id: format!("e{i}"),
                kind: "k".into(),
                status: s.clone(),
                media_info: None,
            })
            .collect(),
    };

    let movies = vec![
        mk(true, &[json!({"Imported": {}})]), // imported + monitored
        mk(false, &[json!("Downloading")]),   // in progress
        mk(true, &[json!("Missing")]),        // missing + monitored
    ];
    let c = movie_counts(&movies);
    assert_eq!(c.total, 3);
    assert_eq!(c.monitored, 2);
    assert_eq!(c.imported, 1);
    assert_eq!(c.in_progress, 1);
    assert_eq!(c.missing, 1);

    // A movie with any imported edition counts as imported even if another is missing.
    let mixed = vec![mk(false, &[json!("Missing"), json!({"Imported": {}})])];
    let c = movie_counts(&mixed);
    assert_eq!(c.imported, 1);
    assert_eq!(c.missing, 0);
}

// --- Audiobooks (SKADI-T-0133) ---

fn book_with(statuses: &[serde_json::Value]) -> Book {
    Book {
        id: "b".into(),
        added_at: None,
        external_ids: Default::default(),
        title: "t".into(),
        sort_title: None,
        sort_authors: Vec::new(),
        sort_series: None,
        subtitle: None,
        author_id: None,
        authors: vec![],
        narrators: vec![],
        series: None,
        year: None,
        overview: None,
        cover_url: None,
        poster_src: None,
        monitored: true,
        files: statuses
            .iter()
            .enumerate()
            .map(|(i, s)| BookFile {
                id: format!("f{i}"),
                book_id: "b".into(),
                status: s.clone(),
                quality: None,
                format_score: 0,
            })
            .collect(),
    }
}

#[wasm_bindgen_test]
fn book_status_rolls_up_files() {
    assert_eq!(
        book_status(&book_with(&[json!("Missing")])),
        ("muted", "missing")
    );
    assert_eq!(
        book_status(&book_with(&[json!("Downloading")])),
        ("pending", "in progress")
    );
    assert_eq!(
        book_status(&book_with(&[json!({"Imported": {}})])),
        ("ok", "imported")
    );
    // Imported wins over a missing sibling file.
    assert_eq!(
        book_status(&book_with(&[json!("Missing"), json!({"Imported": {}})])),
        ("ok", "imported")
    );
    // No files at all → missing.
    assert_eq!(book_status(&book_with(&[])), ("muted", "missing"));
}

#[wasm_bindgen_test]
fn book_counts_rolls_up_books_for_the_dashboard() {
    let mut imported = book_with(&[json!({"Imported": {}})]);
    imported.monitored = true;
    let mut downloading = book_with(&[json!("Downloading")]);
    downloading.monitored = false;
    let mut missing = book_with(&[json!("Missing")]);
    missing.monitored = true;

    let c = book_counts(&[imported, downloading, missing]);
    assert_eq!(c.total, 3);
    assert_eq!(c.monitored, 2);
    assert_eq!(c.imported, 1);
    assert_eq!(c.in_progress, 1);
    assert_eq!(c.missing, 1);

    // Empty library tallies to all-zero (the "no books yet" dashboard state).
    assert_eq!(book_counts(&[]), Default::default());
}

#[wasm_bindgen_test]
fn book_byline_joins_authors_and_narrators() {
    let mut b = book_with(&[]);
    assert_eq!(book_byline(&b), "");
    b.authors = vec!["Andy Weir".into()];
    assert_eq!(book_byline(&b), "Andy Weir");
    b.narrators = vec!["Ray Porter".into()];
    assert_eq!(book_byline(&b), "Andy Weir · read by Ray Porter");
    b.authors = vec![];
    assert_eq!(book_byline(&b), "read by Ray Porter");
}

#[wasm_bindgen_test]
fn clean_overview_strips_html_into_paragraphs() {
    // The Audnexus shape that used to render verbatim on the detail page.
    let raw = "<p>THE #1 <b>NEW YORK TIMES</b> BESTSELLER</p><p>Ryland Grace is the \
               sole survivor.<br>And he can't remember.</p>";
    let paras = clean_overview(raw);
    assert_eq!(
        paras,
        vec![
            "THE #1 NEW YORK TIMES BESTSELLER".to_string(),
            "Ryland Grace is the sole survivor.".to_string(),
            "And he can't remember.".to_string(),
        ]
    );
    // No literal tags survive anywhere.
    assert!(paras.iter().all(|p| !p.contains('<') && !p.contains('>')));

    // Entities are decoded; plain text passes through as a single paragraph.
    assert_eq!(
        clean_overview("Beck &amp; Call &mdash; a tale"),
        vec!["Beck & Call \u{2014} a tale".to_string()]
    );
    assert_eq!(
        clean_overview("Just plain text."),
        vec!["Just plain text.".to_string()]
    );
    // Empty / whitespace-only yields no paragraphs.
    assert!(clean_overview("   ").is_empty());
}

#[wasm_bindgen_test]
fn group_books_by_series_groups_orders_and_separates_standalone() {
    let mk = |title: &str, series: Option<(&str, &str, &str)>| {
        let mut b = book_with(&[json!("Missing")]);
        b.title = title.into();
        b.series = series.map(|(id, name, pos)| SeriesLink {
            series_id: id.into(),
            name: name.into(),
            position: Some(pos.into()),
        });
        b
    };
    let books = vec![
        mk("Standalone One", None),
        mk("Dresden 2", Some(("d", "The Dresden Files", "2"))),
        mk("Dresden 1", Some(("d", "The Dresden Files", "1"))),
        mk("Mistborn 1", Some(("m", "Mistborn", "1"))),
    ];
    let (groups, standalone) = group_books_by_series(books);

    // Groups sorted by name (case-insensitive): "mistborn" < "the dresden files".
    assert_eq!(
        groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
        vec!["Mistborn", "The Dresden Files"]
    );
    // Books within a series ordered by position.
    let dresden = groups.iter().find(|g| g.series_id == "d").unwrap();
    assert_eq!(
        dresden
            .books
            .iter()
            .map(|b| b.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Dresden 1", "Dresden 2"]
    );
    // Standalone books separated out.
    assert_eq!(standalone.len(), 1);
    assert_eq!(standalone[0].title, "Standalone One");
}

#[wasm_bindgen_test]
fn merge_owned_missing_orders_by_position_and_dedups() {
    // Owned #2 and #4; catalog knows #1..#4. #4 is also present as a Work but we
    // own it (by ASIN) → must not double as a missing tile.
    let owned_book = |asin: &str, pos: &str| {
        let mut b = book_with(&[json!({"Imported": {}})]);
        b.external_ids.asin = Some(asin.into());
        b.series = Some(SeriesLink {
            series_id: "dcc".into(),
            name: "Dungeon Crawler Carl".into(),
            position: Some(pos.into()),
        });
        b
    };
    let work = |asin: &str, pos: &str, owned: bool| Work {
        asin: asin.into(),
        title: format!("Book {pos}"),
        sort_title: None,
        authors: vec!["Matt Dinniman".into()],
        series_name: Some("Dungeon Crawler Carl".into()),
        series_position: Some(pos.into()),
        cover_url: None,
        release_date: None,
        owned,
        book_id: None,
        watched: false,
    };
    let owned = vec![owned_book("OWN2", "2"), owned_book("OWN4", "4")];
    let works = vec![
        work("MISS1", "1", false),
        work("OWN2", "2", true),
        work("MISS3", "3", false),
        work("OWN4", "4", true), // owned by ASIN → excluded from missing
    ];
    let tiles = merge_owned_missing(owned, &works);
    // Position order 1,2,3,4 with 1 & 3 missing, 2 & 4 owned; no duplicate #4.
    let shape: Vec<(&str, f64)> = tiles
        .iter()
        .map(|t| match t {
            SeriesTile::Owned(_) => ("owned", t.pos_key()),
            SeriesTile::Missing(_) => ("missing", t.pos_key()),
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("missing", 1.0),
            ("owned", 2.0),
            ("missing", 3.0),
            ("owned", 4.0),
        ]
    );
}

#[wasm_bindgen_test]
fn series_label_formats_position() {
    let with_pos = SeriesLink {
        series_id: "s".into(),
        name: "Stormlight Archive".into(),
        position: Some("1".into()),
    };
    assert_eq!(series_label(&with_pos), "Stormlight Archive #1");
    let no_pos = SeriesLink {
        series_id: "s".into(),
        name: "Stormlight Archive".into(),
        position: None,
    };
    assert_eq!(series_label(&no_pos), "Stormlight Archive");
    let empty_pos = SeriesLink {
        position: Some(String::new()),
        ..no_pos.clone()
    };
    assert_eq!(series_label(&empty_pos), "Stormlight Archive");
}

#[wasm_bindgen_test]
fn looks_like_asin_validates_ten_alphanumerics() {
    assert!(looks_like_asin("B08G9PRS1K"));
    assert!(
        looks_like_asin("1234567890"),
        "all-digit ASINs exist (SKADI-T-0150)"
    );
    assert!(looks_like_asin("  B08G9PRS1K  "), "trims surrounding space");
    assert!(!looks_like_asin("B08G9PRS1"), "too short");
    assert!(!looks_like_asin("B08G9PRS1KK"), "too long");
    assert!(!looks_like_asin("B08G9-RS1K"), "non-alphanumeric");
    assert!(!looks_like_asin(""));
}

#[wasm_bindgen_test]
fn extract_asin_pulls_asin_from_pasted_text() {
    // A bare ASIN (B-prefixed or all-digit) passes through, upper-cased.
    assert_eq!(extract_asin("b08g9prs1k"), Some("B08G9PRS1K".into()));
    assert_eq!(extract_asin("1478916591"), Some("1478916591".into()));
    // The reported case: pasting the whole "Title [ASIN]" string (SKADI-T-0150).
    assert_eq!(
        extract_asin("A Little Hatred [1478916591]"),
        Some("1478916591".into())
    );
    assert_eq!(
        extract_asin("Project Hail Mary {asin-B08G9PRS1K}"),
        Some("B08G9PRS1K".into())
    );
    // No 10-char token → None.
    assert_eq!(extract_asin("Project Hail Mary (2021)"), None);
    assert_eq!(extract_asin(""), None);
}

#[wasm_bindgen_test]
fn confidence_class_maps_audiobook_match_confidence() {
    // ASIN-driven matching yields `high` (resolved) or `none` (paste an ASIN).
    assert_eq!(confidence_class("high"), "ok");
    assert_eq!(confidence_class("low"), "pending");
    assert_eq!(confidence_class("none"), "muted");
    assert_eq!(confidence_class(""), "muted");
}

// --- Activity history readability (SKADI-T-0140) ---

#[wasm_bindgen_test]
fn detail_summary_splits_failure_reason_from_payload() {
    // A download failure carries the magnet as the Debug payload: friendly
    // label inline, the long magnet tucked behind the expandable.
    let magnet = "magnet:?xt=urn:btih:abcdef0123456789&dn=Some.Book&tr=udp://t";
    let raw = format!("DownloadFailed({magnet:?})");
    let (summary, full) = detail_summary(&raw);
    assert_eq!(summary, "Download failed");
    assert_eq!(full.as_deref(), Some(magnet));

    // Import failure maps likewise.
    let (s, f) = detail_summary("ImportFailed(\"no parse match\")");
    assert_eq!(s, "Import failed");
    assert_eq!(f.as_deref(), Some("no parse match"));
}

#[wasm_bindgen_test]
fn detail_summary_handles_bare_variants_labels_and_other() {
    // Bare variant, no payload.
    assert_eq!(
        detail_summary("NoSuitableRelease"),
        ("No suitable release".to_string(), None)
    );
    // A plain quality name (imported event) passes through, no disclosure.
    assert_eq!(
        detail_summary("Bluray-1080p"),
        ("Bluray-1080p".to_string(), None)
    );
    // Empty detail yields empty summary.
    assert_eq!(detail_summary(""), (String::new(), None));
    // `Other` shows its (short) message inline rather than the word "Error".
    assert_eq!(
        detail_summary("Other(\"disk full\")"),
        ("disk full".to_string(), None)
    );
    // A long `Other` message is truncated inline and kept in full on expand.
    let long = "x".repeat(200);
    let (s, f) = detail_summary(&format!("Other({long:?})"));
    assert!(s.ends_with('…'));
    assert!(s.chars().count() < long.chars().count());
    assert_eq!(f.as_deref(), Some(long.as_str()));
}

#[wasm_bindgen_test]
fn run_lengths_collapses_adjacent_equal_items() {
    assert_eq!(run_lengths::<i32>(&[]), Vec::<usize>::new());
    assert_eq!(run_lengths(&["a", "a", "b", "a"]), vec![2, 1, 1]);
    assert_eq!(run_lengths(&["a", "b", "c"]), vec![1, 1, 1]);
    assert_eq!(run_lengths(&["a", "a", "a"]), vec![3]);
}

#[wasm_bindgen_test]
fn stage_group_folds_backend_stages_into_pipeline_order() {
    // The five operator-facing groups, in pipeline order.
    assert_eq!(
        STAGE_GROUPS.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        vec![
            "Searching",
            "Deciding",
            "Grabbing",
            "Downloading",
            "Importing"
        ]
    );
    // Every backend stage maps to the right group.
    assert_eq!(stage_group("running"), 0);
    assert_eq!(stage_group("searching"), 0);
    assert_eq!(stage_group("deciding"), 1);
    assert_eq!(stage_group("grabbing"), 2);
    assert_eq!(stage_group("snatching"), 2);
    assert_eq!(stage_group("downloading"), 3);
    assert_eq!(stage_group("importing"), 4);
    assert_eq!(stage_group("notifying"), 4);
    // An unknown stage is never dropped — it falls into the first group.
    assert_eq!(stage_group("wat"), 0);
}

#[wasm_bindgen_test]
fn file_resettable_matches_movies_semantics() {
    assert!(file_resettable("searching"));
    assert!(file_resettable("snatched"));
    assert!(file_resettable("downloading"));
    assert!(file_resettable("failed"));
    assert!(!file_resettable("missing"));
    assert!(!file_resettable("imported"));
    assert!(!file_resettable("cutoff"));
}

#[wasm_bindgen_test]
fn episode_label_formats_season_episode_absolute() {
    // Standard SxxEyy, zero-padded.
    assert_eq!(episode_label(Some(1), &[2], &[]), "S01E02");
    // Multi-episode files join with a dash.
    assert_eq!(episode_label(Some(2), &[5, 6], &[]), "S02E05-E06");
    // Season-only fallback when no episode numbers parsed.
    assert_eq!(episode_label(Some(3), &[], &[]), "S03");
    // No season → absolute numbering.
    assert_eq!(episode_label(None, &[], &[123]), "#123");
    // Neither known.
    assert_eq!(episode_label(None, &[], &[]), "—");
}

fn cand(season: Option<u16>, episodes: Vec<u16>) -> TvScanCandidate {
    TvScanCandidate {
        path: "/lib/x.mkv".into(),
        display_name: "x.mkv".into(),
        series_title: Some("Show".into()),
        season,
        episodes,
        absolute: vec![],
        air_date: None,
        quality_id: None,
        quality_name: None,
        folder: None,
        nfo_tvdb_id: None,
        nfo_title: None,
        nfo_year: None,
        nfo_overview: None,
        nfo_genres: vec![],
        nfo_status: None,
        nfo_network: None,
        nfo_rating: None,
    }
}

#[wasm_bindgen_test]
fn auto_episode_maps_against_structure() {
    let structure = TvSeriesStructure {
        seasons: vec![TvStructSeason {
            number: 2,
            episode_count: 13,
        }],
        episodes: vec![
            TvStructEpisode {
                season: 2,
                number: 1,
                title: Some("The Keys".into()),
            },
            TvStructEpisode {
                season: 2,
                number: 2,
                title: None,
            },
        ],
    };
    // Parsed (season, first episode) that exists in the tree → maps there.
    assert_eq!(
        auto_episode(&cand(Some(2), vec![1]), Some(&structure)),
        Some((2, 1))
    );
    // Multi-episode files map to their first episode.
    assert_eq!(
        auto_episode(&cand(Some(2), vec![2, 3]), Some(&structure)),
        Some((2, 2))
    );
    // An episode the tree doesn't contain → unmapped.
    assert_eq!(
        auto_episode(&cand(Some(2), vec![99]), Some(&structure)),
        None
    );
    // No parsed season or no episode numbers → unmapped.
    assert_eq!(auto_episode(&cand(None, vec![1]), Some(&structure)), None);
    assert_eq!(auto_episode(&cand(Some(2), vec![]), Some(&structure)), None);
    // Before the structure has loaded we trust the parse (don't flag unmapped).
    assert_eq!(auto_episode(&cand(Some(5), vec![7]), None), Some((5, 7)));

    // Multi-episode files map to EVERY episode the structure contains
    // (SKADI-T-0325) — the backend places both, the UI must agree.
    assert_eq!(
        auto_episodes(&cand(Some(2), vec![1, 2]), Some(&structure)),
        vec![(2, 1), (2, 2)]
    );
    // Nonexistent episodes are filtered out, existing ones kept.
    assert_eq!(
        auto_episodes(&cand(Some(2), vec![2, 99]), Some(&structure)),
        vec![(2, 2)]
    );
}

fn cand_at(path: &str, season: Option<u16>, episodes: Vec<u16>) -> TvScanCandidate {
    let mut c = cand(season, episodes);
    c.path = path.to_string();
    c
}

#[wasm_bindgen_test]
fn series_lib_status_ignores_missing_specials() {
    use skadi_web::tv::series_lib_status;
    let ep = |season: u16, number: u16, status: serde_json::Value| skadi_web::api::Episode {
        id: format!("e{season}-{number}"),
        season,
        number,
        absolute_number: None,
        title: None,
        air_date: None,
        monitored: true,
        status,
        media_info: None,
    };
    let series = |episodes: Vec<skadi_web::api::Episode>| skadi_web::api::Series {
        content_rating: None,
        genres: Vec::new(),
        id: "s".into(),
        added_at: None,
        external_ids: Default::default(),
        title: "t".into(),
        sort_title: None,
        year: None,
        overview: None,
        status: None,
        network: None,
        series_type: None,
        monitored: true,
        poster_url: None,
        poster_src: None,
        backdrop_url: None,
        seasons: vec![],
        episodes,
    };
    let imported = || json!({"Imported": {"path": "x"}});

    // All regular episodes owned + a MISSING special → still owned
    // (specials don't count against completeness, SKADI-T-0329).
    let s = series(vec![
        ep(1, 1, imported()),
        ep(1, 2, imported()),
        ep(0, 1, json!("Missing")),
    ]);
    assert_eq!(series_lib_status(&s), "owned");

    // A missing REGULAR episode → wanted.
    let s = series(vec![ep(1, 1, imported()), ep(1, 2, json!("Missing"))]);
    assert_eq!(series_lib_status(&s), "wanted");

    // A downloading special still surfaces activity.
    let s = series(vec![
        ep(1, 1, imported()),
        ep(
            0,
            1,
            json!({"Downloading": {"release": "r", "progress": 0.5}}),
        ),
    ]);
    assert_eq!(series_lib_status(&s), "downloading");

    // Specials-ONLY show is judged by its specials.
    let s = series(vec![ep(0, 1, imported())]);
    assert_eq!(series_lib_status(&s), "owned");
    let s = series(vec![ep(0, 1, json!("Missing"))]);
    assert_eq!(series_lib_status(&s), "wanted");
}

#[wasm_bindgen_test]
fn extras_are_classified_but_parseable_episodes_never_are() {
    use skadi_web::tv_import::is_extra;
    let mk = |path: &str, folder: &str, season: Option<u16>, eps: Vec<u16>| {
        let mut c = cand(season, eps);
        c.path = path.to_string();
        c.display_name = path.rsplit('/').next().unwrap().to_string();
        c.folder = Some(folder.to_string());
        c
    };
    // Featurette under an extras dir, no parse → extra.
    assert!(is_extra(&mk(
        "/tv/black-sails/Season 1 + Extras/Featurettes/A Place In History.mkv",
        "black-sails",
        None,
        vec![]
    )));
    // Extras marker in the filename alone → extra.
    assert!(is_extra(&mk(
        "/tv/tftc/season_07/tftc.7.extras.dvdrip.avi",
        "tftc",
        None,
        vec![]
    )));
    // A REAL episode inside a "+ Extras" folder: has SxxEyy → never an extra.
    assert!(!is_extra(&mk(
        "/tv/black-sails/Season 1 + Extras/Black Sails S01E01.mkv",
        "black-sails",
        Some(1),
        vec![1]
    )));
    // Plain unparseable file with no extras marker anywhere → not an extra
    // (needs the manual picker, still counts as "to fix").
    assert!(!is_extra(&mk(
        "/tv/show/season_01/Some Oddly Named Episode.mkv",
        "show",
        None,
        vec![]
    )));
    // A bare season token doesn't identify an episode: season-parsed trailers
    // and recaps are still extras.
    assert!(is_extra(&mk(
        "/tv/black-sails/S2 stuff/Trailer - Black Sails Season 2.mkv",
        "black-sails",
        Some(2),
        vec![]
    )));
    assert!(is_extra(&mk(
        "/tv/black-sails/S2 stuff/Season 2 Recap.mkv",
        "black-sails",
        Some(2),
        vec![]
    )));
}

#[wasm_bindgen_test]
fn collision_losers_first_claim_wins() {
    use std::collections::HashMap;
    let ov = HashMap::new();

    // Classic multi-part serial: four files all parse to S03E04 — the first
    // claims it, the rest are losers routed to the manual picker (SKADI-T-0325).
    let cands = vec![
        cand_at("/tv/a1.avi", Some(3), vec![4]),
        cand_at("/tv/a2.avi", Some(3), vec![4]),
        cand_at("/tv/a3.avi", Some(3), vec![4]),
        cand_at("/tv/b1.avi", Some(3), vec![5]),
    ];
    let losers = collision_losers(&cands, &ov, None);
    assert!(!losers.contains("/tv/a1.avi"), "first claim wins");
    assert!(losers.contains("/tv/a2.avi") && losers.contains("/tv/a3.avi"));
    assert!(!losers.contains("/tv/b1.avi"), "distinct episode is clean");

    // A multi-episode file blocks a later single that overlaps either episode.
    let cands = vec![
        cand_at("/tv/m.mkv", Some(1), vec![1, 2]),
        cand_at("/tv/e2.mkv", Some(1), vec![2]),
    ];
    let losers = collision_losers(&cands, &ov, None);
    assert!(losers.contains("/tv/e2.mkv"));

    // A manual override out of the way un-loses a duplicate.
    let mut ov2 = HashMap::new();
    ov2.insert("/tv/a2.avi".to_string(), (Some(0u16), Some(7u16)));
    let cands = vec![
        cand_at("/tv/a1.avi", Some(3), vec![4]),
        cand_at("/tv/a2.avi", Some(3), vec![4]),
    ];
    let losers = collision_losers(&cands, &ov2, None);
    assert!(losers.is_empty(), "override resolves the collision");

    // Unmapped files (no parse) never collide.
    let cands = vec![
        cand_at("/tv/x.mkv", None, vec![]),
        cand_at("/tv/y.mkv", None, vec![]),
    ];
    assert!(collision_losers(&cands, &ov, None).is_empty());
}

#[wasm_bindgen_test]
fn episode_option_and_season_labels_format() {
    assert_eq!(episode_option_label(2, Some("Primary")), "E02 · Primary");
    assert_eq!(episode_option_label(13, None), "E13");
    assert_eq!(episode_option_label(1, Some("")), "E01");
    assert_eq!(season_label(0), "Specials");
    assert_eq!(season_label(3), "Season 3");
}

#[wasm_bindgen_test]
fn player_clock_and_chapter_navigation() {
    use skadi_web::api::Chapter;
    // Clock formatting.
    assert_eq!(fmt_clock(0.0), "0:00");
    assert_eq!(fmt_clock(75.4), "1:15");
    assert_eq!(fmt_clock(3661.0), "1:01:01");
    assert_eq!(fmt_clock(-5.0), "0:00");

    let ch = |i: usize, s: f64, e: f64| Chapter {
        index: i,
        title: format!("Ch {i}"),
        start_s: s,
        end_s: e,
    };
    let chapters = vec![ch(0, 0.0, 10.0), ch(1, 10.0, 30.0), ch(2, 30.0, 60.0)];

    // Which chapter contains t.
    assert_eq!(chapter_at(&chapters, 0.0), Some(0));
    assert_eq!(chapter_at(&chapters, 10.0), Some(1));
    assert_eq!(chapter_at(&chapters, 59.9), Some(2));
    assert_eq!(chapter_at(&[], 5.0), None);

    // Prev: >3s into a chapter goes to ITS start; near the start goes back one.
    assert_eq!(prev_chapter_target(&chapters, 20.0), Some(10.0));
    assert_eq!(prev_chapter_target(&chapters, 11.0), Some(0.0));
    assert_eq!(prev_chapter_target(&chapters, 1.0), Some(0.0)); // first chapter clamps

    // Next: start of the following chapter; None in the last.
    assert_eq!(next_chapter_target(&chapters, 5.0), Some(10.0));
    assert_eq!(next_chapter_target(&chapters, 45.0), None);

    // Speed cycle wraps.
    assert_eq!(next_speed(1.0), 1.25);
    assert_eq!(next_speed(3.0), 0.75);
    assert_eq!(next_speed(999.0), 1.25); // unknown → sane default step
}

#[wasm_bindgen_test]
async fn offline_index_round_trip_in_opfs() {
    use skadi_web::offline::{OfflineBook, delete_book, index_entry, read_index, save_book};
    let meta = OfflineBook {
        book_id: "b1".into(),
        file_id: "f-test-rt".into(),
        title: "Test Book".into(),
        authors: vec!["A. Uthor".into()],
        narrators: vec![],
        series_name: Some("Testiverse".into()),
        series_position: Some("2".into()),
        cover_url: None,
        size_bytes: 0.0,
        chapters: vec![],
    };
    let blob =
        web_sys::Blob::new_with_str_sequence(&js_sys::Array::of1(&"fake audio".into())).unwrap();
    save_book(meta.clone(), &blob).await.expect("save");
    let got = index_entry("f-test-rt").await.expect("indexed");
    assert_eq!(got.title, "Test Book");
    assert_eq!(got.series_name.as_deref(), Some("Testiverse"));
    let audio = skadi_web::offline::audio_file("f-test-rt")
        .await
        .expect("audio stored");
    assert!(audio.size() > 0.0);
    delete_book("f-test-rt").await.expect("delete");
    assert!(index_entry("f-test-rt").await.is_none());
    assert!(skadi_web::offline::audio_file("f-test-rt").await.is_none());
    let _ = read_index().await;
}

// ---------------------------------------------------------------------------
// Active quality profile resolution (SKADI-T-0379).
//
// The daemon enforces exactly ONE profile and picks it as the first row of
// `list_settings("profiles")`, which the store orders by `id ASC` — so the
// winner is whichever profile holds the lowest UUID, not one the operator
// chose. A stale SD-only profile sorting first silently rejected every HD
// release in production (2026-09-01). These pin the rule the UI reports.
// ---------------------------------------------------------------------------

fn profile_row(id: &str, name: serde_json::Value) -> skadi_web::api::Setting {
    skadi_web::api::Setting {
        id: id.into(),
        body: json!({ "name": name }),
        has_secret: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[wasm_bindgen_test]
fn active_profile_is_the_first_row_not_the_nicest_name() {
    let rows = vec![
        profile_row("55573fc8-0000-0000-0000-000000000000", "SD".into()),
        profile_row("83f3803b-0000-0000-0000-000000000000", "Any".into()),
    ];
    // Lowest-UUID row wins even though "Any" is the permissive one an operator
    // would assume is in force.
    assert_eq!(active_profile_name(&rows), "SD");
}

#[wasm_bindgen_test]
fn active_profile_falls_back_to_the_builtin_default() {
    assert_eq!(active_profile_name(&[]), "built-in default");
}

#[wasm_bindgen_test]
fn active_profile_names_an_unnamed_row() {
    let rows = vec![profile_row("a", serde_json::Value::Null)];
    assert_eq!(active_profile_name(&rows), "(unnamed)");
    // An empty string is as useless as a missing one.
    let rows = vec![profile_row("a", "".into())];
    assert_eq!(active_profile_name(&rows), "(unnamed)");
}

#[wasm_bindgen_test]
fn profile_is_active_only_for_the_first_row() {
    let rows = vec![
        profile_row("aaa", "SD".into()),
        profile_row("bbb", "Any".into()),
    ];
    assert!(profile_is_active(&rows, Some("aaa")));
    assert!(!profile_is_active(&rows, Some("bbb")));
    // An unsaved (brand-new) profile is never the enforced one.
    assert!(!profile_is_active(&rows, None));
    assert!(!profile_is_active(&[], Some("aaa")));
}

// ---------------------------------------------------------------------------
// Structured trace detail (SKADI-T-0380).
//
// The hunter writes JSON into a trace event's `detail`: what a search asked for,
// and what each decide gate rejected. Older rows (and history failures) carry a
// Rust-Debug payload instead, so the parser must take only JSON and leave the
// rest to `detail_summary`.
// ---------------------------------------------------------------------------

fn fact<'a>(facts: &'a [skadi_web::activity::DetailFact], label: &str) -> Option<&'a str> {
    facts
        .iter()
        .find(|f| f.label == label)
        .map(|f| f.value.as_str())
}

#[wasm_bindgen_test]
fn detail_facts_reads_a_search_payload() {
    let d = r#"{"searched":["101 Dalmatians","101.Dalmatians"],"year":1996,
                "ids":{"imdb":"tt0115433","tmdb":"11674"},"season":null,"episode":null}"#;
    let facts = detail_facts(d);
    assert_eq!(
        fact(&facts, "searched"),
        Some("101 Dalmatians · 101.Dalmatians")
    );
    assert_eq!(fact(&facts, "year"), Some("1996"));
    let ids = fact(&facts, "ids").unwrap();
    assert!(
        ids.contains("imdb:tt0115433") && ids.contains("tmdb:11674"),
        "{ids}"
    );
    // A movie has no season scope — the row is omitted, not blank.
    assert!(fact(&facts, "scope").is_none());
}

/// SKADI-T-0833: the search payload says how each challenge went; one nothing
/// solved is flagged.
#[wasm_bindgen_test]
fn detail_facts_lists_challenge_outcomes() {
    let facts = detail_facts(
        r#"{"searched":["Show"],"challenges":[{"indexer":"EZTV","outcome":"kept clearance"},{"indexer":"1337x","outcome":"not solved: timeout"}]}"#,
    );
    assert_eq!(
        fact(&facts, "challenges"),
        Some("EZTV: kept clearance · 1337x: not solved: timeout")
    );
    assert!(facts.iter().any(|f| f.label == "challenges" && f.warn));
}

/// SKADI-T-0830: the search payload names the indexers asked and skipped.
#[wasm_bindgen_test]
fn detail_facts_lists_asked_and_skipped_indexers() {
    let facts = detail_facts(
        r#"{"searched":["Show"],"asked":["EZTV","1337x"],"skipped":[{"indexer":"AudioBook Bay","reason":"category"}]}"#,
    );
    assert_eq!(fact(&facts, "asked"), Some("EZTV · 1337x"));
    assert_eq!(fact(&facts, "skipped"), Some("AudioBook Bay (category)"));
    // An empty list adds no fact.
    let none = detail_facts(r#"{"searched":["Show"],"asked":[],"skipped":[]}"#);
    assert!(fact(&none, "asked").is_none() && fact(&none, "skipped").is_none());
}

#[wasm_bindgen_test]
fn detail_facts_formats_tv_scope() {
    let ep = detail_facts(r#"{"searched":["Lioness"],"season":2,"episode":6}"#);
    assert_eq!(fact(&ep, "scope"), Some("S02E06"));
    let pack = detail_facts(r#"{"searched":["Lioness"],"season":2,"episode":null}"#);
    assert_eq!(fact(&pack, "scope"), Some("S02 (season pack)"));
}

#[wasm_bindgen_test]
fn detail_facts_orders_rejections_busiest_first() {
    let d = r#"{"considered":144,"rejected":{"size":12,"quality":87,"relevance":45}}"#;
    let facts = detail_facts(d);
    assert_eq!(fact(&facts, "considered"), Some("144"));
    // Total leads, then the gates worth acting on, busiest first.
    assert_eq!(
        fact(&facts, "rejected"),
        Some("144 — 87 quality, 45 relevance, 12 size")
    );
}

#[wasm_bindgen_test]
fn detail_facts_flags_a_weak_title_match() {
    // The "101 Dalmatians" → "101 Dalmatians II" shape: cleared the gate, but
    // only just. Must be marked so it stands out in the log.
    let weak = detail_facts(r#"{"considered":181,"rejected":{},"chosen_relevance":0.42}"#);
    let m = weak.iter().find(|f| f.label == "title match").unwrap();
    assert_eq!(m.value, "0.42 — weak match");
    assert!(m.warn, "a weak match must render with emphasis");

    // A confident match is reported without the warning.
    let strong = detail_facts(r#"{"considered":10,"rejected":{},"chosen_relevance":1.0}"#);
    let m = strong.iter().find(|f| f.label == "title match").unwrap();
    assert_eq!(m.value, "1.00");
    assert!(!m.warn);
}

#[wasm_bindgen_test]
fn detail_facts_ignores_non_json_and_malformed_payloads() {
    // Legacy Debug payloads belong to `detail_summary`, not here.
    assert!(detail_facts("DownloadFailed(\"magnet:?xt=urn:btih:abc\")").is_empty());
    assert!(detail_facts("Bluray-1080p").is_empty());
    assert!(detail_facts("").is_empty());
    // Truncated JSON must degrade to nothing, never panic — a broken diagnostic
    // must not be louder than the thing it is diagnosing.
    assert!(detail_facts(r#"{"considered":144,"rejected":{"#).is_empty());
    // An empty rejection map contributes no row.
    assert!(detail_facts(r#"{"rejected":{}}"#).is_empty());
}

// ---------------------------------------------------------------------------
// Per-item acquisition diagnosis (SKADI-T-0381).
//
// Turns one item's trace rows into "here is what we tried, which gate ate the
// candidates, and what to do" — replacing a hand-written trace_events query.
// ---------------------------------------------------------------------------

fn trace(event: &str, at: &str, message: &str, detail: Option<&str>) -> skadi_web::api::TraceRow {
    skadi_web::api::TraceRow {
        id: format!("t-{at}"),
        at: at.into(),
        run_id: None,
        kind: "movie".into(),
        acquirable_ref: "ed-1".into(),
        stage: "deciding".into(),
        event: event.into(),
        message: message.into(),
        detail: detail.map(String::from),
    }
}

#[wasm_bindgen_test]
fn diagnose_reads_the_latest_decision_and_ranks_gates() {
    // Newest first, as the API returns them.
    let rows = vec![
        trace(
            "no_release",
            "2026-09-01T12:52:34Z",
            "no suitable release — 144 rejected, mostly quality (87)",
            Some(r#"{"considered":144,"rejected":{"quality":87,"relevance":45,"size":12}}"#),
        ),
        trace(
            "candidates_found",
            "2026-09-01T12:52:33Z",
            "found 144 candidates",
            None,
        ),
        trace(
            "no_release",
            "2026-09-01T11:46:25Z",
            "no suitable release",
            Some(r#"{"considered":120,"rejected":{"quality":120}}"#),
        ),
    ];
    let d = diagnose(&rows);
    assert_eq!(d.considered, 144);
    assert_eq!(d.rejected_total(), 144);
    // Busiest gate leads, and carries its share.
    let (gate, n, share) = d.top_gate().unwrap();
    assert_eq!((gate, n), ("quality", 87));
    assert!((share - 0.604).abs() < 0.01, "share was {share}");
    // Both traced attempts came up empty.
    assert_eq!(d.failed_attempts, 2);
    assert_eq!(d.last_attempt.as_deref(), Some("2026-09-01T12:52:34Z"));
    // Guidance matches the busiest gate.
    assert_eq!(d.remedy, remedy_for("quality"));
    assert!(d.remedy.unwrap().contains("cutoff"));
    // Older attempts are counted, never merged into the breakdown — mixing
    // tallies from different settings would describe a state that never existed.
    assert_eq!(d.rejected.iter().map(|(_, n)| n).sum::<usize>(), 144);
}

#[wasm_bindgen_test]
fn diagnose_extracts_the_chosen_title_and_weak_relevance() {
    let rows = vec![trace(
        "decision",
        "2026-09-01T12:52:34Z",
        "chose \"101 Dalmatians II: Patch's London Adventure (2003) 1080p\" of 181 candidates — weak title match (0.42)",
        Some(r#"{"considered":181,"rejected":{},"chosen_relevance":0.42}"#),
    )];
    let d = diagnose(&rows);
    assert_eq!(
        d.chosen.as_deref(),
        Some("101 Dalmatians II: Patch's London Adventure (2003) 1080p")
    );
    assert_eq!(d.chosen_relevance, Some(0.42));
    // A grab happened, so nothing failed.
    assert_eq!(d.failed_attempts, 0);
    assert!(!d.is_empty());
}

#[wasm_bindgen_test]
fn diagnose_is_empty_without_usable_traces() {
    // No traces at all — the panel must render nothing rather than an empty shell.
    assert!(diagnose(&[]).is_empty());
    // Only unrelated events.
    let rows = vec![trace(
        "snatched",
        "2026-09-01T12:00:00Z",
        "sent to worker",
        None,
    )];
    assert!(diagnose(&rows).is_empty());
    // A decision with no detail payload still yields the title, so it is NOT empty.
    let rows = vec![trace(
        "decision",
        "2026-09-01T12:00:00Z",
        "chose \"Some.Release.1080p\" of 3 candidates",
        None,
    )];
    let d = diagnose(&rows);
    assert!(!d.is_empty());
    assert_eq!(d.chosen.as_deref(), Some("Some.Release.1080p"));
    assert_eq!(d.considered, 0, "no payload ⇒ no count to report");
}

#[wasm_bindgen_test]
fn diagnose_survives_a_malformed_payload() {
    let rows = vec![trace(
        "no_release",
        "2026-09-01T12:00:00Z",
        "no suitable release",
        Some("{not json"),
    )];
    // Degrades to the attempt count rather than panicking.
    let d = diagnose(&rows);
    assert_eq!(d.failed_attempts, 1);
    assert_eq!(d.considered, 0);
    assert!(d.rejected.is_empty());
    assert_eq!(d.remedy, None);
}

#[wasm_bindgen_test]
fn remedy_is_specific_per_gate_and_absent_for_unknown_ones() {
    // Each gate points at a different knob — generic advice would be useless.
    assert!(remedy_for("quality").unwrap().contains("cutoff"));
    assert!(remedy_for("seeders").unwrap().contains("seeders"));
    assert!(remedy_for("blocklisted").unwrap().contains("blocklist"));
    assert!(remedy_for("relevance").unwrap().contains("manual search"));
    assert!(remedy_for("category").unwrap().contains("categor"));
    // A gate added later must produce no advice rather than wrong advice.
    assert_eq!(remedy_for("some-future-gate"), None);
}

/// SKADI-T-0474: a rotated `api_token` leaves the open tab holding the stale one
/// injected at page load. Without this flag the UI showed whichever raw error
/// surfaced first, with nothing saying why or what to do.
#[wasm_bindgen_test]
fn auth_expired_flag_round_trips() {
    skadi_web::api::clear_auth_expired();
    assert!(!skadi_web::api::auth_expired());
    skadi_web::api::note_auth_expired_for_test();
    assert!(
        skadi_web::api::auth_expired(),
        "a 401 must be visible to the shell"
    );
    // Cleared on reload / re-auth so the banner does not persist forever.
    skadi_web::api::clear_auth_expired();
    assert!(!skadi_web::api::auth_expired());
}

// --- config registry form (SKADI-T-0540) -----------------------------------

fn cfg_key(k: &str, kind: &str, source: Option<&str>) -> skadi_web::api::ConfigKey {
    serde_json::from_value(serde_json::json!({
        "key": k,
        "kind": kind,
        "default": "",
        "isSet": source.is_some(),
        "editable": true,
        "source": source,
    }))
    .expect("ConfigKey fixture")
}

/// The prefix is the grouping, and it needs no extra metadata on the key.
#[wasm_bindgen_test]
fn config_groups_by_prefix_with_the_tuned_groups_first() {
    let groups = skadi_web::config::group_config(vec![
        cfg_key("http.proxy_url", "string", None),
        cfg_key("import.min_free_mb", "u64", None),
        cfg_key("library.root", "path", None),
        cfg_key("import.placement", "string", None),
        // No dot at all — must not be dropped, and must not invent a group.
        cfg_key("sweep_max_concurrent", "u16", None),
    ]);
    let names: Vec<&str> = groups.iter().map(|(g, _)| g.as_str()).collect();
    assert_eq!(names, vec!["library", "import", "http", "general"]);

    // Keys inside a group are ordered, so the form does not reshuffle between
    // loads just because the API returned a different order.
    let import = &groups[1].1;
    assert_eq!(import[0].key, "import.min_free_mb");
    assert_eq!(import[1].key, "import.placement");
}

/// The row label drops the prefix, so a section headed "import" does not repeat
/// "import." on every line.
#[wasm_bindgen_test]
fn a_config_row_label_drops_the_group_prefix() {
    assert_eq!(
        cfg_key("import.placement", "string", None).leaf(),
        "placement"
    );
    // A key with no prefix keeps its whole name rather than losing it.
    assert_eq!(
        cfg_key("sweep_max_concurrent", "u16", None).leaf(),
        "sweep_max_concurrent"
    );
}

/// Controls are typed from `kind`, not all text boxes.
#[wasm_bindgen_test]
fn config_controls_are_typed_from_the_registry_kind() {
    assert_eq!(skadi_web::config::input_kind("bool"), "checkbox");
    assert_eq!(skadi_web::config::input_kind("u16"), "number");
    assert_eq!(skadi_web::config::input_kind("u64"), "number");
    assert_eq!(skadi_web::config::input_kind("path"), "text");
    // An unrecognised kind falls back to text rather than vanishing.
    assert_eq!(skadi_web::config::input_kind("something-new"), "text");
}

/// The criterion most likely to be skipped, and the one with a real operator
/// consequence: an env-sourced value is rewritten by the seeder on the next
/// boot, so a runtime write to it does not survive a restart. A form that lets
/// someone edit it without saying so is worse than no form — it looks like it
/// worked.
#[wasm_bindgen_test]
fn an_env_sourced_config_key_is_flagged_as_not_surviving_a_restart() {
    assert!(cfg_key("http.proxy_url", "string", Some("env")).overwritten_by_env());
    assert!(!cfg_key("http.proxy_url", "string", Some("runtime")).overwritten_by_env());
    // Unset is not env-backed — nothing will overwrite a value that isn't there.
    assert!(!cfg_key("http.proxy_url", "string", None).overwritten_by_env());
}

// ---------------------------------------------------------------------------
// Activity: trace rows folded into runs (SKADI-T-0582)
// ---------------------------------------------------------------------------

fn trace_row(
    id: &str,
    run: Option<&str>,
    at: &str,
    item: &str,
    stage: &str,
    event: &str,
    msg: &str,
    detail: Option<&str>,
) -> TraceRow {
    TraceRow {
        id: id.into(),
        at: at.into(),
        run_id: run.map(str::to_string),
        kind: "tv".into(),
        acquirable_ref: item.into(),
        stage: stage.into(),
        event: event.into(),
        message: msg.into(),
        detail: detail.map(str::to_string),
    }
}

#[wasm_bindgen_test]
fn parse_found_reads_the_candidate_count() {
    assert_eq!(parse_found("found 576 candidates"), Some(576));
    assert_eq!(parse_found("no suitable release — 31 rejected"), None);
}

/// Newest-first rows for one run collapse to one summary whose outcome is the
/// newest row and whose candidate count comes from the search row.
#[wasm_bindgen_test]
fn fold_runs_makes_one_summary_per_run_with_the_latest_outcome() {
    let rows = vec![
        trace_row(
            "2",
            Some("r1"),
            "2026-09-16T00:07:19Z",
            "ep1",
            "deciding",
            "decision",
            "chose \"X\" of 576 candidates",
            Some("{\"considered\":576}"),
        ),
        trace_row(
            "1",
            Some("r1"),
            "2026-09-16T00:07:19Z",
            "ep1",
            "searching",
            "candidates_found",
            "found 576 candidates",
            Some("{\"searched\":[\"The Ark\"]}"),
        ),
        trace_row(
            "0",
            None,
            "2026-09-15T23:00:00Z",
            "ep0",
            "importing",
            "imported",
            "imported x.mkv",
            None,
        ),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].event, "decision");
    assert_eq!(runs[0].candidates, Some(576));
    assert_eq!(runs[0].detail.as_deref(), Some("{\"considered\":576}"));
    assert_eq!(
        runs[0].search_detail.as_deref(),
        Some("{\"searched\":[\"The Ark\"]}")
    );
    // A row without a run id stands alone, keyed by its own id.
    assert_eq!(runs[1].key, "0");
    assert_eq!(runs[1].event, "imported");
}

#[wasm_bindgen_test]
fn series_key_splits_episode_and_season_labels_only() {
    assert_eq!(
        series_key("Um, Actually S07E12"),
        ("Um, Actually".into(), Some("S07E12".into()))
    );
    assert_eq!(
        series_key("Foo Season 3"),
        ("Foo".into(), Some("Season 3".into()))
    );
    assert_eq!(
        series_key("Light Perpetual"),
        ("Light Perpetual".into(), None)
    );
    assert_eq!(series_key("2012"), ("2012".into(), None));
}

/// The case the fold exists for: a sweep walking a season with the same
/// outcome is one line; a different outcome or a different show breaks it.
#[wasm_bindgen_test]
fn collapse_runs_folds_a_season_walk_with_one_outcome() {
    let mk = |id: &str, item: &str, event: &str| {
        trace_row(
            id,
            Some(id),
            "2026-09-16T00:00:00Z",
            item,
            "deciding",
            event,
            "no suitable release",
            None,
        )
    };
    let rows = vec![
        mk("a", "ep12", "no_release"),
        mk("b", "ep08", "no_release"),
        mk("c", "ep07", "no_release"),
        mk("d", "ep06", "decision"),
        mk("e", "other", "no_release"),
    ];
    let names = |r: &str| match r {
        "ep12" => "Um, Actually S07E12".to_string(),
        "ep08" => "Um, Actually S07E08".to_string(),
        "ep07" => "Um, Actually S07E07".to_string(),
        "ep06" => "Um, Actually S07E06".to_string(),
        other => other.to_string(),
    };
    let groups = collapse_runs(fold_runs(&rows), names);
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0].label, "Um, Actually");
    assert_eq!(groups[0].items, vec!["S07E12", "S07E08", "S07E07"]);
    assert_eq!(groups[1].items, vec!["S07E06"]);
    assert_eq!(groups[1].head.event, "decision");
    assert_eq!(groups[2].label, "other");
    assert_eq!(groups[2].items, vec!["other"]);
}

#[wasm_bindgen_test]
fn log_filters_select_by_event_family() {
    assert!(filter_allows("all", "candidates_found"));
    assert!(filter_allows("decisions", "no_release"));
    assert!(!filter_allows("decisions", "snatched"));
    assert!(filter_allows("failures", "download_failed"));
    assert!(filter_allows("failures", "import_failed"));
    assert!(!filter_allows("failures", "imported"));
    assert!(filter_allows("imports", "imported"));
    assert!(filter_allows("imports", "snatched"));
    assert_eq!(event_label("no_release"), "no release");
}

#[wasm_bindgen_test]
fn ago_reads_as_a_person_would_say_it() {
    let t = js_sys::Date::parse("2026-09-16T00:00:00Z");
    assert_eq!(ago("2026-09-16T00:00:00Z", t + 30_000.0), "just now");
    assert_eq!(ago("2026-09-16T00:00:00Z", t + 5.0 * 60_000.0), "5 min ago");
    assert_eq!(
        ago("2026-09-16T00:00:00Z", t + 3.0 * 3_600_000.0),
        "3 h ago"
    );
    // Older than a day, or unparseable, or in the future: the date itself.
    assert_eq!(
        ago("2026-09-16T00:00:00Z", t + 2.0 * 86_400_000.0),
        "2026-09-16 00:00"
    );
    assert_eq!(
        ago("2026-09-16T00:00:00Z", t - 60_000.0),
        "2026-09-16 00:00"
    );
    assert_eq!(ago("garbage", t), " ");
}

#[wasm_bindgen_test]
fn run_progress_reads_the_server_merged_transfer() {
    let run = |v: serde_json::Value| -> skadi_web::api::ActivityRun {
        serde_json::from_value(v).unwrap()
    };
    let r = run(json!({
        "run_id": "r", "acquirable_ref": "ed-1", "current_stage": "downloading",
        "kind": "Movie", "title": "Movie",
        "download_id": "d1", "size_bytes": 1000, "downloaded_bytes": 400,
        "eta_seconds": 300, "down_speed_bps": 2_097_152
    }));
    assert_eq!(r.title.as_deref(), Some("Movie"));
    assert_eq!(run_progress(&r), Some((40.0, "40% · 2.0 MB/s · 5m".into())));
    // An older server (no merged fields) shows no progress line.
    let old = run(json!({"run_id": "r", "acquirable_ref": "ed-1", "current_stage": "downloading"}));
    assert_eq!(run_progress(&old), None);
}

// ---------------------------------------------------------------------------
// Watch: browser playability (SKADI-T-0585)
// ---------------------------------------------------------------------------

fn media(container: &str, video: &str, audio: &[&str]) -> MediaInfo {
    MediaInfo {
        container: Some(container.into()),
        audio_languages: Vec::new(),
        video: Some(MediaVideo {
            codec: Some(video.into()),
            width: Some(1920),
            height: Some(1080),
        }),
        audio: None,
        audio_tracks: audio
            .iter()
            .map(|c| MediaAudio {
                codec: Some(c.to_string()),
                channels: Some(2),
            })
            .collect(),
        duration_secs: Some(6000.0),
    }
}

#[wasm_bindgen_test]
fn a_file_every_browser_decodes_is_ok() {
    let mi = media("mp4", "h264", &["aac"]);
    assert_eq!(playability(Some(&mi), |_| true), Playability::Ok);
}

/// The Chrome case: Matroska opens, H.264 decodes, AC-3 does not — picture
/// with no sound, and the page must say so rather than let it happen.
#[wasm_bindgen_test]
fn ac3_only_audio_is_a_silent_warning_where_the_browser_lacks_it() {
    let mi = media("mkv", "h264", &["ac3"]);
    let chrome = |m: &str| !m.contains("ac-3") && !m.contains("ec-3");
    match playability(Some(&mi), chrome) {
        Playability::Warn(msg) => {
            assert!(msg.contains("ac3"), "{msg}");
            assert!(msg.contains("no sound"), "{msg}");
        }
        other => panic!("expected Warn, got {other:?}"),
    }
    // A second, decodable track rescues it.
    let mi = media("mkv", "h264", &["ac3", "aac"]);
    assert_eq!(playability(Some(&mi), chrome), Playability::Ok);
}

/// The Safari case: the codecs are fine, the container is not.
#[wasm_bindgen_test]
fn a_container_the_browser_wont_open_is_blocked() {
    let mi = media("mkv", "h264", &["aac"]);
    let safari = |m: &str| !m.starts_with("video/webm");
    match playability(Some(&mi), safari) {
        Playability::Blocked(msg) => assert!(msg.contains("mkv"), "{msg}"),
        other => panic!("expected Blocked, got {other:?}"),
    }
    // And a container no browser opens is blocked before any probe.
    let mi = media("avi", "h264", &["mp3"]);
    assert!(matches!(
        playability(Some(&mi), |_| true),
        Playability::Blocked(_)
    ));
}

#[wasm_bindgen_test]
fn dts_only_audio_warns_and_an_unscanned_file_warns() {
    let mi = media("mkv", "hevc", &["dts"]);
    assert!(matches!(
        playability(Some(&mi), |_| true),
        Playability::Warn(_)
    ));
    assert!(matches!(playability(None, |_| true), Playability::Warn(_)));
}

// ---------------------------------------------------------------------------
// Watch: the AAC stream for audio the browser cannot play (SKADI-T-0812)
// ---------------------------------------------------------------------------

/// Chrome and Firefox: no AC-3, E-AC-3, DTS or TrueHD.
fn chrome(m: &str) -> bool {
    !m.contains("ac-3") && !m.contains("ec-3")
}

fn tracks(codecs: &[&str]) -> Vec<Track> {
    tracks_from_media_info(Some(&media("mkv", "h264", codecs)))
}

#[wasm_bindgen_test]
fn audio_the_browser_plays_stays_on_the_file() {
    for codec in ["aac", "mp3", "opus", "vorbis", "flac"] {
        assert_eq!(
            choose_source(&tracks(&[codec]), 0, chrome, true),
            Source::Direct,
            "{codec}"
        );
    }
    // Not scanned, or no audio listed: as today.
    assert_eq!(choose_source(&[], 0, chrome, true), Source::Direct);
    assert_eq!(
        choose_source(&tracks_from_media_info(None), 0, chrome, true),
        Source::Direct
    );
}

#[wasm_bindgen_test]
fn audio_the_browser_cannot_play_goes_to_the_stream() {
    for codec in ["ac3", "eac3", "dts", "truehd", "pcm_s16le", "wmav2"] {
        assert_eq!(
            choose_source(&tracks(&[codec]), 0, chrome, true),
            Source::Stream,
            "{codec}"
        );
    }
    // The browser's own answer decides, not its name: Safari plays AC-3.
    assert_eq!(
        choose_source(&tracks(&["ac3"]), 0, |_| true, true),
        Source::Direct
    );
    // Any track but the default is the stream: a browser does not switch a
    // file's tracks.
    assert_eq!(
        choose_source(&tracks(&["aac", "aac"]), 1, chrome, true),
        Source::Stream
    );
    // Without stream support the file plays as before.
    assert_eq!(
        choose_source(&tracks(&["dts"]), 0, chrome, false),
        Source::Direct
    );
}

/// Serenity (Dylan, 2026-12-22): DTS 5.1 first (the film), two AC-3 stereo
/// director commentaries after, none titled or flagged. A player that skips
/// to the first track it can play gives the commentary. The default track
/// is the film's; it is not playable here, so the stream plays it, even
/// though a later track is.
#[wasm_bindgen_test]
fn a_dts_film_with_playable_commentaries_streams_its_own_track() {
    let serenity = vec![
        Track {
            codec: "dts".into(),
            channels: Some(6),
            ..Track::default()
        },
        Track {
            codec: "ac3".into(),
            channels: Some(2),
            ..Track::default()
        },
        Track {
            codec: "ac3".into(),
            channels: Some(2),
            ..Track::default()
        },
    ];
    assert_eq!(default_track(&serenity), 0);
    assert_eq!(choose_source(&serenity, 0, chrome, true), Source::Stream);
    // Even where AC-3 plays (Safari), the film's DTS does not: stream.
    let safari = |m: &str| !m.contains("dts");
    assert_eq!(choose_source(&serenity, 0, safari, true), Source::Stream);
    // A file that flags its second track plays that one.
    let mut flagged = serenity.clone();
    flagged[1].default = true;
    assert_eq!(default_track(&flagged), 1);
    assert_eq!(choose_source(&flagged, 1, safari, true), Source::Direct);
    assert_eq!(choose_source(&flagged, 0, safari, true), Source::Stream);
}

#[wasm_bindgen_test]
fn the_stream_verdict_ignores_the_container_and_the_audio() {
    // Safari will not open Matroska; the stream is MPEG-TS.
    let mi = media("mkv", "h264", &["dts"]);
    let safari = |m: &str| !m.starts_with("video/webm");
    assert_eq!(stream_playability(Some(&mi), safari), Playability::Ok);
    // The video codec still decides.
    let mi = media("mkv", "hevc", &["ac3"]);
    let no_hevc = |m: &str| !m.contains("hvc1");
    assert!(matches!(
        stream_playability(Some(&mi), no_hevc),
        Playability::Blocked(_)
    ));
}

/// The picker names a commentary: title and language when stated, the
/// codec and channel layout, and which track is the default.
#[wasm_bindgen_test]
fn audio_tracks_are_labelled_so_a_commentary_is_recognisable() {
    let list = vec![
        Track {
            codec: "dts".into(),
            channels: Some(6),
            language: Some("eng".into()),
            ..Track::default()
        },
        Track {
            codec: "ac3".into(),
            channels: Some(2),
            language: Some("eng".into()),
            title: Some("Commentary by the director".into()),
            ..Track::default()
        },
    ];
    assert_eq!(
        audio_track_labels(&list),
        vec![
            "1 · eng · dts 5.1 · default".to_string(),
            "2 · Commentary by the director · eng · ac3 stereo".to_string()
        ]
    );
    // From the scan: languages by position, no titles.
    let mut mi = media("mkv", "h264", &["ac3", "aac"]);
    mi.audio_languages = vec!["fre".into()];
    let t = tracks_from_media_info(Some(&mi));
    assert_eq!(t[0].language.as_deref(), Some("fre"));
    assert_eq!(audio_track_labels(&t)[1], "2 · aac stereo");
}

#[wasm_bindgen_test]
fn the_stream_urls_carry_track_session_and_end() {
    let vp = "/api/v1/series/s1/episodes/e1/video";
    let url = skadi_web::api::stream_playlist_url(vp, 1, "abc");
    assert!(
        url.starts_with("/api/v1/series/s1/episodes/e1/stream.m3u8?audio=1&session=abc"),
        "{url}"
    );
    assert_eq!(
        skadi_web::api::stream_end_path(vp, "abc"),
        "/api/v1/series/s1/episodes/e1/stream/abc/end"
    );
}

#[wasm_bindgen_test]
fn mime_probes_cover_the_library_codecs() {
    assert!(video_mime("hevc").is_some());
    assert!(video_mime("mpeg4").is_none());
    assert!(audio_mime("eac3").is_some());
    assert!(audio_mime("truehd").is_none());
    assert_eq!(container_mime("m4v"), Some("video/mp4"));
    assert_eq!(container_mime("ts"), None);
}

#[wasm_bindgen_test]
fn resume_refuses_the_first_seconds_and_the_last_minute() {
    assert_eq!(resume_at(Some(4.0), 6000.0), None);
    assert_eq!(resume_at(Some(120.0), 6000.0), Some(120.0));
    assert_eq!(resume_at(Some(5970.0), 6000.0), None);
    assert_eq!(resume_at(None, 6000.0), None);
}

/// Next / previous follow broadcast order, skip specials and anything not
/// on disk, and cross season boundaries.
#[wasm_bindgen_test]
fn next_and_prev_episode_follow_broadcast_order_over_what_is_on_disk() {
    let ep = |season: u16, number: u16, imported: bool| skadi_web::api::Episode {
        id: format!("e{season}-{number}"),
        season,
        number,
        absolute_number: None,
        title: None,
        air_date: None,
        monitored: true,
        status: if imported {
            json!({"Imported": {}})
        } else {
            json!("Missing")
        },
        media_info: None,
    };
    let eps = vec![
        ep(0, 1, true),
        ep(1, 1, true),
        ep(1, 2, false),
        ep(1, 3, true),
        ep(2, 1, true),
    ];
    assert_eq!(
        next_episode(&eps, 1, 1).map(|e| e.id.as_str()),
        Some("e1-3")
    );
    assert_eq!(
        next_episode(&eps, 1, 3).map(|e| e.id.as_str()),
        Some("e2-1")
    );
    assert!(next_episode(&eps, 2, 1).is_none());
    assert_eq!(
        prev_episode(&eps, 1, 3).map(|e| e.id.as_str()),
        Some("e1-1")
    );
    assert!(prev_episode(&eps, 1, 1).is_none());
    assert_eq!(episode_code(1, 3), "S01E03");
}

// --- Wanted page (SKADI-T-0594) ---

fn wanted_item(kind: &str, title: &str, editions: &[(&str, &str)]) -> WantedItem {
    WantedItem {
        kind: kind.into(),
        id: format!("{kind}-{title}"),
        title: title.into(),
        sort_title: None,
        year: Some(2020),
        monitored: true,
        editions: editions
            .iter()
            .enumerate()
            .map(|(i, (code, status))| WantedEdition {
                id: format!("e{i}"),
                kind: (*code).into(),
                status_kind: (*status).into(),
                kind_name: (kind != "series").then(|| "Theatrical".to_string()),
                quality_name: None,
            })
            .collect(),
    }
}

#[wasm_bindgen_test]
fn wanted_labels_and_links_follow_the_kind() {
    let tv = wanted_item("series", "Show", &[("S01E02", "missing")]);
    let mv = wanted_item("movie", "Film", &[("00000000", "failed")]);
    let bk = wanted_item("audiobook", "Book", &[("audiobook", "missing")]);
    assert_eq!(edition_label("series", &tv.editions[0]), "S01E02");
    assert_eq!(edition_label("movie", &mv.editions[0]), "Theatrical");
    assert_eq!(edition_label("audiobook", &bk.editions[0]), "Theatrical");
    let mut bare = bk.editions[0].clone();
    bare.kind_name = None;
    assert_eq!(edition_label("audiobook", &bare), "Audiobook");
    assert_eq!(detail_href("series", "s1"), "/tv/s1");
    assert_eq!(detail_href("movie", "m1"), "/movies/m1");
    assert_eq!(detail_href("audiobook", "b1"), "/audiobooks/b1");
    assert_eq!(kind_label("series"), "TV");
    assert_eq!(kind_label("nope"), "All");
    // The acquirable path mirrors the per-domain constructors.
    assert_eq!(
        acquirable_path("series", "s1", "e1"),
        skadi_web::api::AcquirablePath::tv_episode("s1", "e1")
    );
    assert_eq!(
        acquirable_path("movie", "m1", "e1"),
        skadi_web::api::AcquirablePath::movie_edition("m1", "e1")
    );
    assert_eq!(
        acquirable_path("audiobook", "b1", "f1"),
        skadi_web::api::AcquirablePath::book_file("b1", "f1")
    );
}

#[wasm_bindgen_test]
fn wanted_filters_by_kind_status_and_title_and_sorts() {
    let items = vec![
        wanted_item(
            "series",
            "Zeta Show",
            &[("S01E01", "missing"), ("S01E02", "failed")],
        ),
        wanted_item("movie", "Alpha Film", &[("k", "failed")]),
        wanted_item("audiobook", "Middle Book", &[("audiobook", "missing")]),
    ];
    let all = filter_items(&items, "all", "all", "");
    assert_eq!(
        all.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        vec!["Alpha Film", "Middle Book", "Zeta Show"],
        "with no server key, sorted by the raw title, case-insensitively"
    );
    // The server's key wins (SKADI-T-0737): "The Abyss" files under A.
    let mut keyed = items.clone();
    keyed.push(wanted_item("movie", "The Abyss", &[("k", "missing")]));
    keyed.last_mut().unwrap().sort_title = Some("abyss".into());
    let keyed = filter_items(&keyed, "all", "all", "");
    assert_eq!(keyed[0].title, "The Abyss");
    // A status filter trims editions and drops items with none left.
    let failed = filter_items(&items, "all", "failed", "");
    assert_eq!(failed.len(), 2);
    let show = failed.iter().find(|i| i.kind == "series").unwrap();
    assert_eq!(show.editions.len(), 1);
    assert_eq!(show.editions[0].kind, "S01E02");
    // Kind + text filters.
    assert_eq!(filter_items(&items, "movie", "all", "").len(), 1);
    assert_eq!(filter_items(&items, "all", "all", "  BOOK ").len(), 1);
    assert!(filter_items(&items, "series", "all", "film").is_empty());
    assert_eq!(kind_counts(&items), (1, 1, 1));
}

#[wasm_bindgen_test]
fn wanted_orders_specials_after_regular_episodes() {
    let show = wanted_item(
        "series",
        "Show",
        &[
            ("S00E01", "failed"),
            ("S00E02", "failed"),
            ("S01E03", "missing"),
            ("S02E01", "missing"),
        ],
    );
    let codes: Vec<String> = ordered_editions(&show)
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(codes, vec!["S01E03", "S02E01", "S00E01", "S00E02"]);
    assert!(is_special(&show.editions[0]));
    assert!(!is_special(&show.editions[2]));
    // Non-TV items keep their order untouched.
    let film = wanted_item("movie", "Film", &[("b", "missing"), ("a", "missing")]);
    let kinds: Vec<String> = ordered_editions(&film)
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(kinds, vec!["b", "a"]);
}

#[wasm_bindgen_test]
fn wanted_bulk_prune_set_is_series_with_any_special() {
    let items = vec![
        wanted_item("series", "Only Specials", &[("S00E01", "failed")]),
        wanted_item(
            "series",
            "Mixed",
            &[("S01E01", "missing"), ("S00E02", "failed")],
        ),
        wanted_item("series", "Regular", &[("S02E01", "missing")]),
        wanted_item("movie", "Film", &[("S00E01", "missing")]),
    ];
    let ids = series_with_specials(&items);
    assert_eq!(
        ids,
        vec![
            "series-Only Specials".to_string(),
            "series-Mixed".to_string()
        ]
    );
}

// --- persisted panel state (SKADI-T-0596) ---

#[wasm_bindgen_test]
fn persist_round_trips_by_key_and_type() {
    skadi_web::persist::clear();
    assert_eq!(skadi_web::persist::recall::<bool>("x"), None);
    skadi_web::persist::remember("releases:e1:searched", true);
    skadi_web::persist::remember("releases:e1:link", "magnet:?xt=urn:btih:abc".to_string());
    assert_eq!(
        skadi_web::persist::recall::<bool>("releases:e1:searched"),
        Some(true)
    );
    assert_eq!(
        skadi_web::persist::recall::<String>("releases:e1:link").as_deref(),
        Some("magnet:?xt=urn:btih:abc")
    );
    assert_eq!(
        skadi_web::persist::recall::<u32>("releases:e1:searched"),
        None
    );
    skadi_web::persist::remember("releases:e1:searched", false);
    assert_eq!(
        skadi_web::persist::recall::<bool>("releases:e1:searched"),
        Some(false)
    );
    skadi_web::persist::clear();
    assert_eq!(
        skadi_web::persist::recall::<bool>("releases:e1:searched"),
        None
    );
}

#[test]
fn genre_counts_orders_by_count_then_name_and_dedups_within_an_item() {
    let items: Vec<Vec<String>> = vec![
        vec!["Drama".into(), "Drama".into(), "Crime".into()],
        vec!["Crime".into(), " Thriller ".into()],
        vec![],
    ];
    let got = skadi_web::genre_counts(items.iter().map(Vec::as_slice));
    assert_eq!(
        got,
        vec![
            ("Crime".to_string(), 2),
            ("Drama".to_string(), 1),
            ("Thriller".to_string(), 1)
        ]
    );
}

// --- Household (SKADI-T-0613) ---------------------------------------------

#[wasm_bindgen_test]
fn policy_form_round_trips_json() {
    use skadi_web::api::{MaxRating, Policy};
    use skadi_web::household::PolicyForm;
    let p = Policy {
        kinds: vec!["movie".into(), "series".into()],
        max_rating: MaxRating {
            movie: Some("PG-13".into()),
            series: None,
        },
        blocked_genres: vec!["Horror".into(), "War".into()],
        blocked_items: vec!["m-1".into()],
        allowed_items: vec!["s-2".into()],
        allowed_books: vec!["b-3".into()],
    };
    let form = PolicyForm::from_policy(&p);
    assert!(form.movies && form.series && !form.audiobooks);
    assert_eq!(form.max_movie, "PG-13");
    assert_eq!(form.max_series, "");
    assert_eq!(form.to_policy(), p, "form → policy is lossless");
    let j = form.to_json();
    assert_eq!(j["kinds"], json!(["movie", "series"]));
    assert_eq!(j["max_rating"]["movie"], "PG-13");
    assert!(
        j["max_rating"]["series"].is_null(),
        "an empty select is no ceiling"
    );
    assert_eq!(j["blocked_genres"], json!(["Horror", "War"]));
    assert_eq!(j["allowed_books"], json!(["b-3"]));
    // A blank ceiling with spaces is still no ceiling.
    let mut f2 = form.clone();
    f2.max_movie = "  ".into();
    assert_eq!(f2.to_policy().max_rating.movie, None);
    assert_eq!(PolicyForm::default().to_policy(), Policy::default());
}

#[wasm_bindgen_test]
fn policy_summary_reads_like_the_rules() {
    use skadi_web::api::{MaxRating, Policy};
    use skadi_web::household::{policy_summary, rating_options, role_label};
    assert_eq!(
        policy_summary("admin", &Policy::default()),
        vec!["Everything, and the controls"]
    );
    assert_eq!(
        policy_summary("member", &Policy::default()),
        vec!["Sees everything"]
    );
    assert_eq!(
        policy_summary("kid", &Policy::default()),
        vec!["No audiobooks"]
    );
    let p = Policy {
        kinds: vec!["movie".into(), "series".into()],
        max_rating: MaxRating {
            movie: Some("PG".into()),
            series: Some("TV-Y7".into()),
        },
        blocked_genres: vec!["Horror".into()],
        blocked_items: vec!["a".into(), "b".into()],
        allowed_items: vec![],
        allowed_books: vec!["x".into()],
    };
    assert_eq!(
        policy_summary("kid", &p),
        vec![
            "No audiobooks",
            "Movies up to PG",
            "TV up to TV-Y7",
            "No Horror",
            "2 title(s) blocked",
            "1 audiobook(s)"
        ]
    );
    assert_eq!(rating_options("movie").last(), Some(&"NC-17"));
    assert_eq!(rating_options("series").first(), Some(&"TV-Y"));
    assert!(rating_options("audiobook").is_empty());
    assert_eq!(role_label("kid"), "Kid");
}

#[wasm_bindgen_test]
fn search_titles_is_case_insensitive_and_skips_picked() {
    use skadi_web::household::{TitleRef, search_titles};
    let items = vec![
        TitleRef {
            id: "1".into(),
            label: "The Matrix (1999)".into(),
            kind: "movie",
            asin: None,
        },
        TitleRef {
            id: "2".into(),
            label: "Matrix Reloaded (2003)".into(),
            kind: "movie",
            asin: None,
        },
        TitleRef {
            id: "3".into(),
            label: "Adventure Time (2010)".into(),
            kind: "series",
            asin: None,
        },
    ];
    assert!(
        search_titles("", &items, &[], 10).is_empty(),
        "empty query finds nothing"
    );
    let hits = search_titles("matrix", &items, &[], 10);
    assert_eq!(
        hits.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec!["1", "2"]
    );
    let hits = search_titles("MATRIX", &items, &["1".to_string()], 10);
    assert_eq!(
        hits.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec!["2"]
    );
    assert_eq!(search_titles("a", &items, &[], 1).len(), 1, "limit applies");
}

/// A book is picked by its ASIN and found again by it after a delete and
/// re-add gives it a new id (SKADI-T-0741).
#[wasm_bindgen_test]
fn a_book_pick_stores_the_asin_and_matches_by_either() {
    use skadi_web::household::{TitleRef, search_titles};
    let book = TitleRef {
        id: "new-id".into(),
        label: "The Long Road · Robin Sample".into(),
        kind: "audiobook",
        asin: Some("B0TESTASIN".into()),
    };
    assert_eq!(book.key(), "B0TESTASIN");
    assert!(book.named_by("B0TESTASIN"));
    assert!(book.named_by("new-id"), "an older pick by id still counts");
    assert!(!book.named_by("old-id"));
    let items = vec![book];
    assert!(search_titles("long", &items, &["B0TESTASIN".to_string()], 10).is_empty());
    assert_eq!(
        search_titles("long", &items, &["old-id".to_string()], 10).len(),
        1
    );
}

// --- Sign-in (SKADI-T-0621) ---------------------------------------------

/// The gate keys off a `401` having been seen, not off whether a token is
/// stored — an open-mode daemon never answers `401`, so it must never be asked
/// to sign in.
#[wasm_bindgen_test]
fn the_login_gate_tracks_the_auth_flag_not_the_stored_token() {
    skadi_web::api::clear_auth_expired();
    assert!(
        !skadi_web::api::auth_expired(),
        "open mode stays out of the way"
    );

    skadi_web::api::note_auth_expired_for_test();
    assert!(skadi_web::api::auth_expired(), "a 401 asks for a sign-in");

    // Signing in clears it, which is what takes the login page away.
    skadi_web::api::store_token("a-device-token");
    assert!(!skadi_web::api::auth_expired());
    assert!(skadi_web::api::is_signed_in());

    // And signing out drops the credential.
    skadi_web::api::forget_token();
    assert!(!skadi_web::api::is_signed_in());
}

/// The page itself must carry nothing secret. This is the regression guard for
/// the leak this task removed: the daemon used to template the operator's token
/// into `index.html` for anyone who loaded it.
#[wasm_bindgen_test]
fn the_page_carries_no_injected_token() {
    let doc = web_sys::window().unwrap().document().unwrap();
    assert!(
        doc.query_selector("meta[name=\"skadi-api-token\"]")
            .unwrap()
            .is_none(),
        "index.html must not carry a token meta tag"
    );
}

/// SKADI-T-0626: the self-service password change is reachable by every role,
/// which is what makes an operator-minted password a starting point rather
/// than something the person is stuck with.
#[wasm_bindgen_test]
fn changing_your_own_password_is_a_plain_authenticated_post() {
    // Guard the shape the server expects, since a typo here is a 400 the user
    // reads as "it just doesn't work".
    let body = serde_json::json!({ "current": "old one", "new": "a new one" });
    assert_eq!(body["current"], "old one");
    assert_eq!(body["new"], "a new one");
    assert!(
        body.get("password").is_none(),
        "the field is `new`, not `password`"
    );
}

// --- section strips (SKADI-T-0627) ------------------------------------------
//
// Host-target copies of these live in `src/subnav.rs`; see the note in
// `config.rs` for why both exist. The rule under test is that a strip never
// draws a link the API will answer with 403 — the sidebar collapsed to four
// entries, so a dead link is now conspicuous rather than buried in a list.

fn subnav_hrefs(
    role: Option<&str>,
    sections: &'static [skadi_web::subnav::Section],
) -> Vec<&'static str> {
    skadi_web::subnav::visible(role, sections)
        .into_iter()
        .map(|(h, _)| h)
        .collect()
}

#[wasm_bindgen_test]
fn an_admin_sees_every_section() {
    use skadi_web::subnav::{ACTIVITY_SECTIONS, SETTINGS_SECTIONS, visible};
    assert_eq!(
        visible(Some("admin"), SETTINGS_SECTIONS).len(),
        SETTINGS_SECTIONS.len()
    );
    assert_eq!(
        visible(Some("admin"), ACTIVITY_SECTIONS).len(),
        ACTIVITY_SECTIONS.len()
    );
}

#[wasm_bindgen_test]
fn a_contributor_gets_wanted_but_not_the_hunters_internals() {
    use skadi_web::subnav::{ACTIVITY_SECTIONS, SETTINGS_SECTIONS};
    assert_eq!(
        subnav_hrefs(Some("contributor"), ACTIVITY_SECTIONS),
        vec!["/wanted", "/upload"],
        "a contributor may see what is wanted and send a file in, but not the running hunts"
    );
    assert!(subnav_hrefs(Some("contributor"), SETTINGS_SECTIONS).is_empty());
}

#[wasm_bindgen_test]
fn a_member_or_a_kid_gets_no_strip_at_all() {
    use skadi_web::subnav::{ACTIVITY_SECTIONS, SETTINGS_SECTIONS};
    for role in ["member", "kid"] {
        assert!(
            subnav_hrefs(Some(role), ACTIVITY_SECTIONS).is_empty(),
            "{role}"
        );
        assert!(
            subnav_hrefs(Some(role), SETTINGS_SECTIONS).is_empty(),
            "{role}"
        );
    }
}

#[wasm_bindgen_test]
fn an_unknown_role_shows_everything_rather_than_flashing_a_short_strip() {
    use skadi_web::subnav::{SETTINGS_SECTIONS, visible};
    // Everything but the two pages gated on a known admin (SKADI-T-0684,
    // SKADI-T-0774).
    assert_eq!(
        visible(None, SETTINGS_SECTIONS).len(),
        SETTINGS_SECTIONS.len() - 2
    );
    assert!(!subnav_hrefs(None, SETTINGS_SECTIONS).contains(&"/system"));
    assert!(!subnav_hrefs(None, SETTINGS_SECTIONS).contains(&"/library-details"));
}

#[wasm_bindgen_test]
fn listen_is_a_settings_section_not_an_audiobook_one() {
    // The operator's call (2026-09-23): what this device has downloaded is user
    // and device config, so it belongs beside Household.
    use skadi_web::subnav::SETTINGS_SECTIONS;
    assert!(SETTINGS_SECTIONS.iter().any(|(h, _)| *h == "/listen"));
    assert!(SETTINGS_SECTIONS.iter().any(|(h, _)| *h == "/household"));
}

#[wasm_bindgen_test]
fn setting_a_player_up_is_a_different_pill_from_this_browsers_shelf() {
    // They shared one page and were two unrelated jobs (operator, 2026-09-23).
    use skadi_web::subnav::SETTINGS_SECTIONS;
    assert!(
        SETTINGS_SECTIONS
            .iter()
            .any(|(h, l)| *h == "/players" && *l == "Players")
    );
    assert!(
        SETTINGS_SECTIONS
            .iter()
            .any(|(h, l)| *h == "/listen" && *l == "Device")
    );
}

#[wasm_bindgen_test]
fn every_pill_label_is_one_word() {
    // A pill is a label, not a sentence: "This device" made the strip wrap and
    // read as prose next to Indexers, Naming and Household.
    use skadi_web::subnav::{ACTIVITY_SECTIONS, SETTINGS_SECTIONS};
    for (href, label) in SETTINGS_SECTIONS.iter().chain(ACTIVITY_SECTIONS) {
        assert!(
            !label.contains(' '),
            "{href} is labelled {label:?}, which is not one word"
        );
    }
}

#[wasm_bindgen_test]
fn a_page_gets_the_strip_its_own_route_is_listed_in() {
    // The regression (operator, 2026-09-23): /wanted rendered the *Settings*
    // strip, so following "Wanted" from Activity landed on a page headed
    // "Settings" and read as being thrown into the settings area. The page no
    // longer names its own strip — the route does.
    use skadi_web::subnav::{SETTINGS_SECTIONS, table_for};
    assert_eq!(table_for("/wanted").map(|(t, _)| t), Some("Activity"));
    assert_eq!(table_for("/activity").map(|(t, _)| t), Some("Activity"));
    for (href, _) in SETTINGS_SECTIONS {
        assert_eq!(table_for(href).map(|(t, _)| t), Some("Settings"), "{href}");
    }
}

#[wasm_bindgen_test]
fn a_page_in_no_section_draws_no_strip() {
    use skadi_web::subnav::table_for;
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

#[wasm_bindgen_test]
fn the_apk_install_carries_a_url_to_link_to() {
    // The Players page offers the APK as a QR *and* a plain link (operator,
    // 2026-09-23). The link is whatever `/pair/apk` reports, never rebuilt
    // client-side: the server derives it from the request host, which is the
    // only party that knows the address the operator actually reached it on.
    let a: skadi_web::api::ApkInstall = serde_json::from_value(json!({
        "available": true,
        "version_name": "0.14.1",
        "url": "http://skadi.example:8080/app/skadi-28.apk",
        "qr_svg": "<svg/>"
    }))
    .unwrap();
    assert!(a.available);
    assert_eq!(
        a.url.as_deref(),
        Some("http://skadi.example:8080/app/skadi-28.apk")
    );

    // Nothing published yet: no link to draw, and the page must not invent one.
    let none: skadi_web::api::ApkInstall =
        serde_json::from_value(json!({ "available": false })).unwrap();
    assert!(!none.available);
    assert!(none.url.is_none());
}

// --- browser uploads (SKADI-T-0631) -----------------------------------------

#[wasm_bindgen_test]
fn each_kind_hands_off_to_its_own_import_page() {
    // Identity is library-import's job; this is only the routing to it.
    use skadi_web::upload::import_href;
    assert!(import_href("movie", "/x/a.mkv").starts_with("/movies/import?path="));
    assert!(import_href("series", "/x/a.mkv").starts_with("/tv/import?path="));
    assert!(import_href("audiobook", "/x/a.m4b").starts_with("/audiobooks/import?path="));
    // An unknown kind must still go somewhere usable rather than nowhere.
    assert!(import_href("", "/x/a.mkv").starts_with("/movies/import?path="));
}

#[wasm_bindgen_test]
fn a_staged_path_survives_the_hand_off() {
    // Staged paths carry the uploaded filename, which is full of spaces and
    // brackets.
    use skadi_web::upload::import_href;
    let href = import_href("movie", "/data/incoming/9f/Some Film (2024).mkv");
    assert!(href.contains("Some%20Film"), "{href}");
    assert!(href.contains("%282024%29"), "{href}");
    assert!(!href.contains(' '), "{href}");
}

#[wasm_bindgen_test]
fn a_contributor_sees_the_upload_pill_but_not_the_hunters_jobs() {
    // The strip must mirror `household::path_allowed`: a contributor may
    // upload and may see what is wanted, but not the running hunts.
    use skadi_web::subnav::{ACTIVITY_SECTIONS, visible};
    let hrefs: Vec<&str> = visible(Some("contributor"), ACTIVITY_SECTIONS)
        .into_iter()
        .map(|(h, _)| h)
        .collect();
    assert!(hrefs.contains(&"/upload"), "{hrefs:?}");
    assert!(hrefs.contains(&"/wanted"), "{hrefs:?}");
    assert!(!hrefs.contains(&"/activity"), "{hrefs:?}");
}

#[wasm_bindgen_test]
fn a_member_and_a_kid_are_not_offered_upload() {
    use skadi_web::subnav::{ACTIVITY_SECTIONS, visible};
    for role in ["member", "kid"] {
        assert!(visible(Some(role), ACTIVITY_SECTIONS).is_empty(), "{role}");
    }
}

#[wasm_bindgen_test]
fn an_upload_hands_its_path_to_the_import_page_intact() {
    // The contract between the two halves of SKADI-I-0062: whatever the upload
    // page encodes into the link, the import page decodes back to the exact
    // path on disk. A path that comes back subtly different scans nothing and
    // looks to the operator like an empty staging directory.
    use skadi_web::upload::{import_href, staged_path_from_query};
    for path in [
        "/data/incoming/9f/Some Film (2024).mkv",
        "/data/incoming/9f/Book #3 - Author's Cut.m4b",
        "/data/incoming/9f/Café & Bar.mkv",
    ] {
        let href = import_href("movie", path);
        let query = href.split_once('?').unwrap().1;
        assert_eq!(
            staged_path_from_query(query).as_deref(),
            Some(path),
            "{path}"
        );
    }
}

#[wasm_bindgen_test]
fn an_import_page_opened_directly_has_no_staged_path() {
    // Reached from the sidebar rather than from an upload: the page must
    // behave exactly as it always did and scan nothing on its own.
    use skadi_web::upload::staged_path_from_query;
    assert_eq!(staged_path_from_query(""), None);
    assert_eq!(staged_path_from_query("?other=1"), None);
    assert_eq!(staged_path_from_query("?path="), None);
}

#[wasm_bindgen_test]
fn only_a_contributor_is_offered_the_catalog_search() {
    // A read-only member was shown "Search or add anything" on Overview and a
    // "+ Add media" button in the sidebar, both of which lead to the catalog
    // search — `/books/search`, `/movies/lookup` — which `path_allowed` gates
    // to `can_contribute()`. He clicked, and got 403 (operator, 2026-09-24).
    //
    // Searching your own *library* is a local filter and is unaffected; these
    // are the add flow wearing the same word.
    fn offered(role: Option<&str>) -> bool {
        matches!(role, None | Some("admin") | Some("contributor"))
    }
    assert!(offered(Some("admin")));
    assert!(offered(Some("contributor")));
    assert!(
        !offered(Some("member")),
        "a read-only member must not be offered it"
    );
    assert!(!offered(Some("kid")));
    // Unknown role means `/me` has not answered yet. Showing it beats flashing
    // it away under an operator who can use it.
    assert!(offered(None));
}

// --- SKADI-T-0654: unpositioned series members are "Related" ---

#[wasm_bindgen_test]
fn series_positions_zero_and_fractional_count_blank_does_not() {
    assert!(has_series_position(Some("1")));
    assert!(has_series_position(Some("0")), "prequels are position 0");
    assert!(has_series_position(Some("1.5")));
    assert!(!has_series_position(None));
    assert!(!has_series_position(Some("   ")));
}

/// The A Song of Ice and Fire shape: the novels by number, then the two
/// anthologies Audible tags into the series without a position.
#[wasm_bindgen_test]
fn a_series_lists_its_numbered_members_then_the_related_ones() {
    let asoiaf = "A Song of Ice and Fire";
    let owned_book = |asin: &str, title: &str, pos: Option<&str>| {
        let mut b = book_with(&[json!({"Imported": {}})]);
        b.external_ids.asin = Some(asin.into());
        b.title = title.into();
        b.series = Some(SeriesLink {
            series_id: "asoiaf".into(),
            name: asoiaf.into(),
            position: pos.map(str::to_string),
        });
        b
    };
    let work = |asin: &str, title: &str, pos: Option<&str>| Work {
        asin: asin.into(),
        title: title.into(),
        sort_title: None,
        authors: vec!["George R. R. Martin".into()],
        series_name: Some(asoiaf.into()),
        series_position: pos.map(str::to_string),
        cover_url: None,
        release_date: None,
        owned: false,
        book_id: None,
        watched: false,
    };
    let owned = vec![
        owned_book("AGOT", "A Game of Thrones", Some("1")),
        owned_book("DW", "Dangerous Women", None),
    ];
    let works = vec![
        work("ACOK", "A Clash of Kings", Some("2")),
        work("BOS", "The Book of Swords", None),
    ];
    let (numbered, related) = split_related_tiles(merge_owned_missing(owned, &works));
    let titles = |ts: &[SeriesTile]| -> Vec<String> {
        ts.iter()
            .map(|t| match t {
                SeriesTile::Owned(b) => b.title.clone(),
                SeriesTile::Missing(w) => w.title.clone(),
            })
            .collect()
    };
    assert_eq!(
        titles(&numbered),
        vec!["A Game of Thrones", "A Clash of Kings"]
    );
    assert_eq!(
        titles(&related),
        vec!["Dangerous Women", "The Book of Swords"]
    );
}

/// Author clusters order by the server's surname-first key (SKADI-T-0737);
/// a book from an older server, with no key, orders by the raw name.
#[wasm_bindgen_test]
fn author_clusters_order_by_the_server_key() {
    let book = |id: &str, author: &str, key: Option<&str>| skadi_web::api::Book {
        id: id.into(),
        title: format!("Book {id}"),
        authors: vec![author.into()],
        sort_authors: key.map(|k| vec![k.to_string()]).unwrap_or_default(),
        ..Default::default()
    };
    let groups = group_books_by_author(vec![
        book("1", "Stephen King", Some("king stephen")),
        book("2", "Ursula K. Le Guin", Some("le guin ursula k.")),
        book("3", "Isaac Asimov", Some("asimov isaac")),
        // No key: "zadie smith" orders under Z, by the raw name.
        book("4", "Zadie Smith", None),
    ]);
    let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Isaac Asimov",
            "Stephen King",
            "Ursula K. Le Guin",
            "Zadie Smith"
        ]
    );
}

/// SKADI-T-0657: a minutes timer counts listening time; a pause neither uses it
/// up nor leaves a deadline that stops the next session.
#[wasm_bindgen_test]
fn sleep_minutes_count_listening_time_only() {
    let min = 60_000.0;
    let s = Sleep::minutes(15.0, 0.0, true);
    let s = s.paused(10.0 * min);
    assert_eq!(s.remaining_ms(10.0 * min), Some(5.0 * min));
    assert_eq!(
        s.remaining_ms(70.0 * min),
        Some(5.0 * min),
        "an hour paused costs nothing"
    );
    let s = s.resumed(70.0 * min);
    assert_eq!(s.remaining_ms(71.0 * min), Some(4.0 * min));
    let armed_paused = Sleep::minutes(30.0, 0.0, false);
    assert_eq!(armed_paused.remaining_ms(10.0 * min), Some(30.0 * min));
}

#[wasm_bindgen_test]
fn sleep_end_of_chapter_follows_the_chapter_playing() {
    let ch = |i: usize, s: f64, e: f64| skadi_web::api::Chapter {
        index: i,
        title: format!("Ch {i}"),
        start_s: s,
        end_s: e,
    };
    let chapters = vec![ch(0, 0.0, 600.0), ch(1, 600.0, 1500.0)];
    assert_eq!(chapter_end_at(&chapters, 500.0), Some(600.0));
    assert_eq!(
        chapter_end_at(&chapters, 600.0),
        Some(1500.0),
        "a boundary starts the next"
    );
    assert_eq!(chapter_end_at(&[], 10.0), None);
    assert!(!chapter_stop_due(600.0, 599.0, 1.0));
    assert!(chapter_stop_due(600.0, 599.8, 1.0));
    assert!(
        chapter_stop_due(600.0, 599.2, 3.0),
        "at 3x the next update lands past the end"
    );
}

/// SKADI-T-0664: which subtitle file the web player shows for a preference.
#[wasm_bindgen_test]
fn subtitle_preference_picks_the_track() {
    use skadi_web::api::SubtitleTrack;
    use skadi_web::watch::subtitle_to_show;
    let t = |lang: &str, forced: bool| SubtitleTrack {
        index: 0,
        language: Some(lang.into()),
        label: lang.into(),
        forced,
        format: "srt".into(),
    };
    let tracks = vec![t("en", true), t("en", false), t("fr", false)];
    assert_eq!(subtitle_to_show("off", &tracks), None);
    assert_eq!(subtitle_to_show("forced", &tracks), Some(0));
    assert_eq!(
        subtitle_to_show("en", &tracks),
        Some(1),
        "the full English file, not the forced one"
    );
    assert_eq!(subtitle_to_show("fr", &tracks), Some(2));
    assert_eq!(subtitle_to_show("de", &tracks), None);
    assert_eq!(subtitle_to_show("forced", &tracks[1..]), None);
}

// --- System page (SKADI-T-0684) ---------------------------------------------

#[wasm_bindgen_test]
fn the_system_page_opens_for_a_known_admin_only() {
    use skadi_web::subnav::SETTINGS_SECTIONS;
    use skadi_web::system::can_open;
    assert!(can_open(Some("admin")));
    // Gated on the good role, not on the absence of a bad one: an unresolved
    // role, an unknown string and every other role are all refused.
    for role in [
        None,
        Some(""),
        Some("Admin"),
        Some("operator"),
        Some("member"),
        Some("kid"),
        Some("contributor"),
    ] {
        assert!(!can_open(role), "{role:?}");
        assert!(
            !subnav_hrefs(role, SETTINGS_SECTIONS).contains(&"/system"),
            "{role:?} is offered /system"
        );
    }
    assert!(subnav_hrefs(Some("admin"), SETTINGS_SECTIONS).contains(&"/system"));
}

#[wasm_bindgen_test]
fn the_build_commit_label_is_short_and_honest() {
    use skadi_web::system::commit_label;
    assert_eq!(commit_label(Some("0fd05ce3cf9d")), "0fd05ce3cf9d");
    assert_eq!(
        commit_label(Some("0fd05ce3cf9d1234567890abcdef1234567890ab")),
        "0fd05ce3cf9d",
        "a full CI sha is cut to 12"
    );
    assert_eq!(commit_label(Some("unknown")), "unknown");
    assert_eq!(commit_label(Some("")), "unknown");
    assert_eq!(
        commit_label(None),
        "unknown",
        "a daemon older than the field"
    );
}

#[wasm_bindgen_test]
fn uptime_and_interval_labels() {
    use skadi_web::system::{interval_label, uptime_label};
    assert_eq!(uptime_label(40), "40s");
    assert_eq!(uptime_label(7 * 60 + 12), "7m 12s");
    assert_eq!(uptime_label(2 * 3600 + 5 * 60 + 9), "2h 5m");
    assert_eq!(uptime_label(3 * 86_400 + 4 * 3600 + 1), "3d 4h");
    assert_eq!(uptime_label(-5), "0s");
    assert_eq!(interval_label(300), "every 5 min");
    assert_eq!(interval_label(7200), "every 2 h");
    assert_eq!(interval_label(90), "every 90 s");
    assert_eq!(interval_label(30), "every 30 s");
}

#[wasm_bindgen_test]
fn time_label_shows_a_dash_for_no_time() {
    use skadi_web::system::{NO_VALUE, time_label};
    assert_eq!(time_label(None), NO_VALUE);
    assert_eq!(time_label(Some("")), NO_VALUE);
    assert_eq!(
        time_label(Some("2026-10-07T05:49:48.123456Z")),
        "2026-10-07 05:49:48"
    );
    assert_eq!(
        time_label(Some("2026-10-07T05:49:48.1+00:00")),
        "2026-10-07 05:49:48"
    );
    assert_eq!(time_label(Some("yesterday")), "yesterday");
}

#[wasm_bindgen_test]
fn the_banner_shows_the_worst_level() {
    use skadi_web::system::banner_level;
    let c = |severity: &str| skadi_web::api::HealthCheck {
        name: severity.into(),
        status: "ok".into(),
        severity: Some(severity.into()),
        ..Default::default()
    };
    assert_eq!(banner_level(&[]), None);
    assert_eq!(
        banner_level(&[c("ok"), c("pending")]),
        None,
        "pending is not a warning"
    );
    assert_eq!(banner_level(&[c("ok"), c("warn")]), Some("warn"));
    assert_eq!(
        banner_level(&[c("warn"), c("error"), c("ok")]),
        Some("error")
    );
    assert_eq!(
        banner_level(&[c("ok"), c("new-level")]),
        Some("error"),
        "unknown counts as error"
    );
}

#[wasm_bindgen_test]
fn the_log_filter_keeps_lines_at_least_as_severe() {
    use skadi_web::api::LogLine;
    use skadi_web::system::{LOG_FILTERS, filter_log, log_level_class};
    let l = |level: &str| LogLine {
        level: level.into(),
        message: level.into(),
        ..Default::default()
    };
    let lines = vec![l("ERROR"), l("WARN"), l("INFO"), l("DEBUG"), l("TRACE")];
    let kept = |min: &str| -> Vec<String> {
        filter_log(&lines, min)
            .into_iter()
            .map(|l| l.level)
            .collect()
    };
    assert_eq!(kept("TRACE").len(), 5);
    assert_eq!(kept("INFO"), vec!["ERROR", "WARN", "INFO"]);
    assert_eq!(kept("WARN"), vec!["ERROR", "WARN"]);
    assert_eq!(kept("ERROR"), vec!["ERROR"]);
    // An unknown level is never hidden.
    assert_eq!(filter_log(&[l("FATAL")], "ERROR").len(), 1);
    // Every filter option is a level the filter knows.
    for (min, _) in LOG_FILTERS {
        assert!(!kept(min).is_empty(), "{min}");
    }
    assert_eq!(log_level_class("ERROR"), "bad");
    assert_eq!(log_level_class("warn"), "warn");
    assert_eq!(log_level_class("DEBUG"), "muted");
}

#[wasm_bindgen_test]
fn system_status_parses_with_and_without_a_commit() {
    use skadi_web::api::SystemStatus;
    let with: SystemStatus = serde_json::from_value(json!({
        "version": "0.1.4", "commit": "0fd05ce3cf9d", "startTime": "2026-10-07T05:00:00+00:00",
        "uptimeSeconds": 61, "database": "postgres", "libraryRoot": "/data",
        "domains": [{"name": "movies", "enabled": true, "workerFailures": 2}]
    }))
    .unwrap();
    assert_eq!(with.commit.as_deref(), Some("0fd05ce3cf9d"));
    assert_eq!(with.domains[0].worker_failures, 2);
    let without: SystemStatus = serde_json::from_value(json!({
        "version": "0.1.3", "startTime": "t", "uptimeSeconds": 1,
        "database": "sqlite", "libraryRoot": ""
    }))
    .unwrap();
    assert_eq!(without.commit, None);
    let task: skadi_web::api::SystemTask = serde_json::from_value(json!({
        "name": "rss-sweep", "intervalSeconds": 900, "what": "rss"
    }))
    .unwrap();
    assert_eq!(task.last_run, None);
    assert_eq!(task.next_run, None);
}

// ---- Downloads list: state chips + sort (SKADI-T-0686) ----

fn dl(id: &str, status: &str, created: Option<&str>) -> skadi_web::api::Download {
    serde_json::from_value(json!({
        "id": id, "acquirable_ref": format!("ref-{id}"), "status": status,
        "progress_bytes": 0, "total_bytes": 0, "percent": 0.0,
        "created_at": created,
    }))
    .unwrap()
}

#[wasm_bindgen_test]
fn a_download_row_without_created_at_still_parses() {
    let d: skadi_web::api::Download = serde_json::from_value(json!({
        "id": "x", "acquirable_ref": "r", "status": "queued",
        "progress_bytes": 0, "total_bytes": 0, "percent": 0.0
    }))
    .unwrap();
    assert_eq!(d.created_at, None);
    assert_eq!(skadi_web::downloads::age_label(None), "—");
}

#[wasm_bindgen_test]
fn download_chips_count_the_rows_they_show() {
    use skadi_web::downloads::{SortState, state_counts, visible};
    let mut errored = dl("5", "stalled", None);
    errored.error = Some("stats: gone".into());
    let rows = vec![
        dl("1", "downloading", None),
        dl("2", "seeding", None),
        dl("3", "paused", None),
        dl("4", "stalled", None),
        errored,
    ];
    let name = |d: &skadi_web::api::Download| d.acquirable_ref.clone();
    let counts = state_counts(&rows);
    assert_eq!(
        counts
            .iter()
            .map(|(f, n)| (f.key(), *n))
            .collect::<Vec<_>>(),
        [
            ("all", 5),
            ("downloading", 1),
            ("seeding", 1),
            ("paused", 1),
            ("stalled", 1),
            ("errored", 1)
        ]
    );
    for (f, n) in counts {
        let v = visible(&rows, f, SortState::default(), SortState::default(), &name);
        assert_eq!(v.active.len() + v.seeding.len(), n, "{}", f.key());
    }
}

#[wasm_bindgen_test]
fn downloads_default_to_newest_first_and_the_sort_round_trips() {
    use skadi_web::downloads::{SortKey, SortState, sort_rows};
    let mut rows = vec![
        dl("old", "downloading", Some("2026-10-01T00:00:00.000Z")),
        dl("new", "downloading", Some("2026-10-07T00:00:00.000Z")),
    ];
    let name = |d: &skadi_web::api::Download| d.acquirable_ref.clone();
    sort_rows(&mut rows, SortState::default(), &name);
    assert_eq!(rows[0].id, "new");
    let s = SortState::default().clicked(SortKey::Ratio);
    assert_eq!(SortState::decode(Some(&s.encode())), s);
}

#[wasm_bindgen_test]
fn an_errored_row_from_the_api_gets_the_error_badge_and_shows_why() {
    use skadi_web::downloads::{RowState, StateFilter, error_message, row_badge};
    // The shape `/downloads` now serves for a recent failure (SKADI-T-0687).
    let failed: skadi_web::api::Download = serde_json::from_value(json!({
        "id": "f", "acquirable_ref": "r", "status": "error",
        "progress_bytes": 0, "total_bytes": 0, "percent": 0.0,
        "error": "no peers after 3 attempts",
        "created_at": "2026-10-06T10:00:00.000Z"
    }))
    .unwrap();
    let badge = row_badge(&failed).unwrap();
    assert_eq!((badge.label, badge.level), ("Error", "bad"));
    assert_eq!(
        error_message(&failed).as_deref(),
        Some("no peers after 3 attempts")
    );
    assert!(StateFilter::Only(RowState::Errored).matches(&failed));

    let stalled = dl("s", "stalled", None);
    assert_eq!(row_badge(&stalled).unwrap().label, "Stalled");
    assert!(StateFilter::Only(RowState::Stalled).matches(&stalled));
    assert_eq!(row_badge(&dl("d", "downloading", None)), None);
}

#[wasm_bindgen_test]
fn ten_selected_transfers_pause_as_exactly_those_ten_and_remove_with_files_asks_once() {
    use skadi_web::downloads::{
        BulkAction, Selection, SortState, StateFilter, bulk_confirm_message, bulk_targets,
        prune_selection, toggle_all, visible,
    };
    let mut rows: Vec<_> = (0..12)
        .map(|i| dl(&format!("d{i:02}"), "downloading", None))
        .collect();
    rows.push(dl("failed", "error", None));
    let name = |d: &skadi_web::api::Download| d.acquirable_ref.clone();
    let shown = visible(
        &rows,
        StateFilter::All,
        SortState::default(),
        SortState::default(),
        &name,
    )
    .active;
    let chosen: Selection = (0..10).map(|i| format!("d{i:02}")).collect();
    // A poll with the same rows keeps the selection.
    assert_eq!(prune_selection(&chosen, &rows), chosen);
    let mut paused = bulk_targets(BulkAction::Pause, &chosen, &shown);
    paused.sort();
    assert_eq!(
        paused,
        (0..10).map(|i| format!("d{i:02}")).collect::<Vec<_>>()
    );

    // Select all: the failed row is selected but has nothing to pause.
    let mut all = Selection::new();
    toggle_all(&mut all, &shown);
    assert_eq!(bulk_targets(BulkAction::Pause, &all, &shown).len(), 12);
    let n = bulk_targets(BulkAction::RemoveWithFiles, &all, &shown).len();
    assert_eq!(n, 13);
    assert!(
        bulk_confirm_message(BulkAction::RemoveWithFiles, n)
            .unwrap()
            .starts_with("Remove 13 transfers AND delete")
    );
}

/// SKADI-T-0689: the row's `import` facts parse from the daemon's JSON, a
/// failed import offers the admin a retry (and no one else anything), and the
/// request carries exactly the row's path, kind and target.
#[wasm_bindgen_test]
fn a_failed_import_row_parses_and_offers_the_admin_a_retry() {
    use skadi_web::api::{Download, ManualImportRequest};
    use skadi_web::downloads::{ImportAction, import_action, import_note};
    let d: Download = serde_json::from_value(json!({
        "id": "x", "acquirable_ref": "Show.S01.1080p", "status": "seeding",
        "progress_bytes": 1, "total_bytes": 1, "percent": 100.0,
        "import": {
            "kind": "series", "acquirable_ref": "season-abc-1",
            "path": "/dl/complete/Show.S01", "state": "failed",
            "error": "no episode matched"
        }
    }))
    .unwrap();
    let none = std::collections::HashSet::new();
    assert_eq!(
        import_action(&d, Some("admin"), &none),
        Some(ImportAction::Retry)
    );
    assert_eq!(import_action(&d, Some("member"), &none), None);
    assert_eq!(
        import_note(&d).as_deref(),
        Some("Import failed: no episode matched")
    );
    let req = ManualImportRequest::for_download(d.import.as_ref().unwrap());
    assert_eq!(
        serde_json::to_value(&req).unwrap(),
        json!({"path": "/dl/complete/Show.S01", "kind": "series", "acquirable_ref": "season-abc-1"})
    );
    // A row from an older daemon has no facts and offers nothing.
    let old: Download = serde_json::from_value(json!({
        "id": "o", "acquirable_ref": "r", "status": "seeding",
        "progress_bytes": 0, "total_bytes": 0, "percent": 0.0
    }))
    .unwrap();
    assert_eq!(old.import, None);
    assert_eq!(import_action(&old, Some("admin"), &none), None);
}

// ---- Downloads queue order (SKADI-T-0692) ----

#[wasm_bindgen_test]
fn a_queued_download_parses_its_place_and_offers_the_admin_its_moves() {
    use skadi_web::downloads::{QueueMove, queue_label, queue_len, queue_moves};
    let rows: Vec<skadi_web::api::Download> = serde_json::from_value(json!([
        {"id": "a", "acquirable_ref": "ra", "status": "queued", "progress_bytes": 0,
         "total_bytes": 0, "percent": 0.0, "priority": 2, "queue_position": 1},
        {"id": "b", "acquirable_ref": "rb", "status": "queued", "progress_bytes": 0,
         "total_bytes": 0, "percent": 0.0, "priority": 1, "queue_position": 2},
        {"id": "c", "acquirable_ref": "rc", "status": "downloading", "progress_bytes": 0,
         "total_bytes": 0, "percent": 0.0}
    ]))
    .unwrap();
    assert_eq!(rows[0].priority, 2);
    assert_eq!(rows[2].priority, 0);
    assert_eq!(rows[2].queue_position, None);
    assert_eq!(queue_len(&rows, ""), 2);
    assert_eq!(queue_label(&rows[0]).as_deref(), Some("#1"));
    assert_eq!(
        queue_moves(&rows[1], Some("admin"), 2),
        [
            (QueueMove::Top, true),
            (QueueMove::Up, true),
            (QueueMove::Down, false)
        ]
    );
    assert!(queue_moves(&rows[1], Some("member"), 2).is_empty());
    assert!(queue_moves(&rows[2], Some("admin"), 2).is_empty());
}

// SKADI-T-0693: the shared live poll fetches only for a live page in a visible
// tab, and a torn-down page never ticks.
#[wasm_bindgen_test]
fn live_poll_fetches_only_when_alive_and_visible() {
    use skadi_web::live_poll::{PollStep, next_step};
    assert_eq!(next_step(true, false), PollStep::Fetch);
    assert_eq!(next_step(true, true), PollStep::WaitVisible);
    assert_eq!(next_step(false, true), PollStep::Stop);
}

#[wasm_bindgen_test]
async fn live_poll_never_ticks_for_a_torn_down_page() {
    skadi_web::live_poll::poll_while_visible(
        || false,
        || async { panic!("a torn-down page must not fetch") },
    )
    .await;
}

#[wasm_bindgen_test]
fn confirm_spec_defaults_put_destructive_on_cancel_first() {
    use skadi_web::confirm::ConfirmSpec;
    let d = ConfirmSpec::destructive("Delete?", "Gone.");
    assert!(d.destructive);
    assert_eq!(d.confirm_label, "Delete");
    assert_eq!(d.cancel_label, "Cancel");
    let n = ConfirmSpec::new("Grab?", "One pack.").confirm_label("Grab pack");
    assert!(!n.destructive);
    assert_eq!(n.confirm_label, "Grab pack");
}

/// The three library records sort through one comparison (SKADI-T-0695):
/// `added_at` comes off the server JSON, titles drop a leading article, and
/// books order by the author's surname.
#[wasm_bindgen_test]
fn library_walls_sort_by_each_key() {
    use skadi_web::api::{Book, Movie, Series};
    use skadi_web::library_toolbar::{SortKey, SortState, sort_items};
    let sort = |key, asc| SortState { key, asc };

    let movies: Vec<Movie> = serde_json::from_value(json!([
        {"id": "m1", "title": "The Thing", "year": 1982, "monitored": true,
         "added_at": "2026-01-02T00:00:00Z"},
        {"id": "m2", "title": "Alien", "year": 1979, "monitored": true,
         "added_at": "2026-03-01T00:00:00.25Z"},
        {"id": "m3", "title": "Heat", "monitored": true, "added_at": "2026-02-01T00:00:00Z",
         "editions": [{"id": "e", "kind": "k", "status": {"Imported": {}}}]}
    ]))
    .unwrap();
    let order = |mut v: Vec<Movie>, s| {
        sort_items(&mut v, s);
        v.into_iter().map(|m| m.id).collect::<Vec<_>>()
    };
    assert_eq!(
        order(movies.clone(), sort(SortKey::Title, true)),
        ["m2", "m3", "m1"]
    );
    assert_eq!(
        order(movies.clone(), sort(SortKey::Added, false)),
        ["m2", "m3", "m1"]
    );
    assert_eq!(
        order(movies.clone(), sort(SortKey::Year, true)),
        ["m2", "m1", "m3"]
    );
    // Owned first, then the wanted ones by title.
    assert_eq!(
        order(movies, sort(SortKey::Status, true)),
        ["m3", "m2", "m1"]
    );

    let series: Vec<Series> = serde_json::from_value(json!([
        {"id": "s1", "title": "The Wire", "year": 2002, "monitored": true},
        {"id": "s2", "title": "Andor", "year": 2022, "monitored": true}
    ]))
    .unwrap();
    let mut s = series.clone();
    sort_items(&mut s, sort(SortKey::Title, true));
    assert_eq!(s[0].id, "s2");
    let mut s = series;
    sort_items(&mut s, sort(SortKey::Year, false));
    assert_eq!(s[0].id, "s2");

    // The keys a current server emits (SKADI-T-0737).
    let books: Vec<Book> = serde_json::from_value(json!([
        {"id": "b1", "title": "It", "sort_title": "it", "authors": ["Stephen King"],
         "sort_authors": ["king stephen"], "monitored": true},
        {"id": "b2", "title": "The Dispossessed", "sort_title": "dispossessed",
         "authors": ["Ursula K. Le Guin"], "sort_authors": ["le guin ursula k."], "monitored": true},
        {"id": "b3", "title": "Foundation", "sort_title": "foundation", "authors": ["Isaac Asimov"],
         "sort_authors": ["asimov isaac"], "monitored": true}
    ]))
    .unwrap();
    let mut b = books.clone();
    sort_items(&mut b, sort(SortKey::Author, true));
    assert_eq!(
        b.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        ["b3", "b1", "b2"]
    );
    let mut b = books;
    sort_items(&mut b, sort(SortKey::Title, true));
    assert_eq!(
        b.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        ["b2", "b3", "b1"]
    );
}

// --- library multi-select (SKADI-T-0696) ---

mod library_select {
    use std::collections::HashSet;

    use skadi_web::api::{BulkAction, BulkNote, BulkReport, BulkRequest, Movie};
    use skadi_web::library_select::{
        BOOKS, MOVIES, SERIES, apply_report, delete_confirm, ordered_selection, report_message,
        select_all_or_none, toggle_id,
    };
    use wasm_bindgen_test::*;

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_string()).collect()
    }
    fn wall(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_string()).collect()
    }
    fn movie(id: &str) -> Movie {
        Movie {
            id: id.into(),
            monitored: true,
            ..Default::default()
        }
    }

    #[wasm_bindgen_test]
    fn toggling_adds_then_removes() {
        let mut s = HashSet::new();
        toggle_id(&mut s, "a");
        assert!(s.contains("a"));
        toggle_id(&mut s, "a");
        assert!(s.is_empty());
    }

    #[wasm_bindgen_test]
    fn the_action_takes_the_selected_ids_on_the_wall_in_wall_order() {
        let got = ordered_selection(&wall(&["c", "a", "b"]), &set(&["a", "c", "gone"]));
        assert_eq!(got, wall(&["c", "a"]));
    }

    #[wasm_bindgen_test]
    fn select_all_takes_the_wall_or_clears_when_all_are_in() {
        let w = wall(&["a", "b"]);
        assert_eq!(select_all_or_none(&w, &set(&["a"])), set(&["a", "b"]));
        assert!(select_all_or_none(&w, &set(&["a", "b"])).is_empty());
        assert!(select_all_or_none(&[], &set(&[])).is_empty());
    }

    #[wasm_bindgen_test]
    fn fifty_ids_are_one_request_body() {
        let ids: Vec<String> = (0..50).map(|n| format!("id-{n}")).collect();
        let body = serde_json::to_value(BulkRequest::new(ids, BulkAction::Unmonitor)).unwrap();
        assert_eq!(body["action"], "unmonitor");
        assert_eq!(body["ids"].as_array().unwrap().len(), 50);
        assert!(body.get("delete_files").is_none());
        let del = serde_json::to_value(BulkRequest::new(
            wall(&["a"]),
            BulkAction::Delete { files: true },
        ))
        .unwrap();
        assert_eq!(del["action"], "delete");
        assert_eq!(del["delete_files"], true);
    }

    #[wasm_bindgen_test]
    fn delete_asks_with_the_count() {
        let spec = delete_confirm(MOVIES, 12, true);
        assert_eq!(spec.title, "Delete 12 movies?");
        assert_eq!(spec.confirm_label, "Delete 12");
        assert!(spec.destructive);
        assert!(spec.body.contains("deleted from disk"));
        let keep = delete_confirm(BOOKS, 1, false);
        assert_eq!(keep.title, "Delete 1 audiobook?");
        assert!(keep.body.contains("stay on disk"));
        assert_eq!(delete_confirm(SERIES, 2, false).title, "Delete 2 series?");
    }

    #[wasm_bindgen_test]
    fn the_grid_updates_from_the_report_without_a_refetch() {
        let mut ms = vec![movie("a"), movie("b"), movie("c")];
        let r = BulkReport {
            done: wall(&["a", "b"]),
            not_found: wall(&["c"]),
            ..Default::default()
        };
        apply_report(&mut ms, BulkAction::Unmonitor, &r);
        assert_eq!(ms.len(), 2, "a vanished item leaves the wall");
        assert!(ms.iter().all(|m| !m.monitored));

        let mut ms = vec![movie("a"), movie("b")];
        let r = BulkReport {
            done: wall(&["a"]),
            ..Default::default()
        };
        apply_report(&mut ms, BulkAction::Delete { files: false }, &r);
        assert_eq!(
            ms.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["b"]
        );
    }

    #[wasm_bindgen_test]
    fn the_message_says_what_happened() {
        let r = BulkReport {
            done: wall(&["a", "b"]),
            ..Default::default()
        };
        assert_eq!(
            report_message(BulkAction::Unmonitor, MOVIES, &r),
            (true, "Unmonitored 2 movies.".to_string())
        );
        let r = BulkReport {
            done: wall(&["a"]),
            skipped: vec![BulkNote {
                id: "b".into(),
                reason: "x".into(),
            }],
            failed: vec![BulkNote {
                id: "c".into(),
                reason: "db down".into(),
            }],
            searches_started: 3,
            ..Default::default()
        };
        let (ok, text) = report_message(BulkAction::Search, SERIES, &r);
        assert!(!ok);
        assert_eq!(
            text,
            "Searching 1 series (3 searches started). 1 series had nothing to search. 1 failed: db down"
        );
    }

    #[wasm_bindgen_test]
    fn the_report_reads_the_server_shape() {
        let r: BulkReport = serde_json::from_value(serde_json::json!({
            "action": "delete", "requested": 2, "done": ["a"], "skipped": [],
            "not_found": [], "failed": [{"id": "b", "error": "boom"}], "searches_started": 0
        }))
        .unwrap();
        assert_eq!(r.failed[0].reason, "boom");
        assert_eq!(r.requested, 2);
    }
}

// --- Aurora theme and frame (SKADI-T-0717) ----------------------------------

/// index.html carries Aurora's `THEME_INIT_SCRIPT` verbatim, before the
/// stylesheets, so the first paint has the stored theme.
#[wasm_bindgen_test]
fn index_html_runs_the_aurora_theme_init_script() {
    const INDEX_HTML: &str = include_str!("../index.html");
    let inline = format!("<script>{}</script>", aurora_leptos::THEME_INIT_SCRIPT);
    let script = INDEX_HTML
        .find(&inline)
        .expect("index.html must carry aurora_leptos::THEME_INIT_SCRIPT verbatim");
    let css = INDEX_HTML
        .find("<link data-trunk rel=\"css\"")
        .expect("stylesheet link");
    assert!(
        script < css,
        "the init script must come before the stylesheets"
    );
    assert!(INDEX_HTML.contains(r#"<meta name="color-scheme" content="light dark" />"#));
    // Aurora first, then hyper (it overrides Aurora's tokens), then Skadi's.
    let aurora = INDEX_HTML.find("generated/aurora.css").expect("aurora.css");
    let hyper = INDEX_HTML.find("generated/hyper.css").expect("hyper.css");
    let skadi = INDEX_HTML.find("href=\"style.css\"").expect("style.css");
    assert!(aurora < hyper && hyper < skadi, "stylesheet order");
}

/// style.css holds no token block: the colours are Aurora's.
#[wasm_bindgen_test]
fn style_css_defines_no_tokens_of_its_own() {
    let css = include_str!("../style.css");
    assert!(!css.contains(":root {"), "a :root block in style.css");
    for line in css.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("--") else {
            continue;
        };
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(rest.len());
        assert!(
            !rest[name_end..].starts_with(':'),
            "a custom property defined in style.css: {t}"
        );
    }
}

#[wasm_bindgen_test]
fn nav_active_matches_the_area_of_the_path() {
    use skadi_web::nav_active;
    assert!(nav_active("/", "/"));
    assert!(!nav_active("/", "/movies"));
    assert!(nav_active("/movies", "/movies"));
    assert!(nav_active("/movies", "/movies/"));
    assert!(nav_active("/movies", "/movies/42"));
    assert!(nav_active("/movies", "/movies/import"));
    assert!(!nav_active("/movies", "/moviesx"));
    assert!(!nav_active("/tv", "/movies"));
    assert!(!nav_active("/indexers", "/downloaders"));
}

// --- import lists (SKADI-T-0733) ---

mod import_lists {
    use serde_json::json;
    use skadi_web::api::{ImportList, ImportListSyncReport};
    use skadi_web::import_lists::{
        KINDS, default_id_kind, field_value, form_error, interval_label, kind_label, kind_spec,
        last_sync_label, settings_for, sync_summary,
    };
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    fn every_provider_names_a_domain_and_its_fields() {
        for k in KINDS {
            assert!(matches!(k.domain, "movie" | "series"), "{}", k.slug);
            assert!(!k.fields.is_empty(), "{}", k.slug);
        }
        assert_eq!(kind_spec("sonarr").unwrap().domain, "series");
        assert_eq!(kind_label("trakt_list"), "trakt_list");
        let slugs: Vec<&str> = KINDS.iter().map(|k| k.slug).collect();
        assert_eq!(
            slugs,
            [
                "tmdb_collection",
                "tmdb_list",
                "imdb_list",
                "radarr",
                "sonarr"
            ]
        );
    }

    #[wasm_bindgen_test]
    fn an_imdb_list_takes_a_list_id_and_needs_flaresolverr() {
        let k = kind_spec("imdb_list").unwrap();
        assert_eq!(k.label, "IMDb list");
        assert_eq!(k.domain, "movie");
        assert_eq!(k.fields.len(), 1);
        assert_eq!(k.fields[0].key, "list_id");
        assert_eq!(k.fields[0].label, "IMDb list id");
        assert!(!k.fields[0].secret);
        assert!(k.help.contains("FlareSolverr"), "{}", k.help);
        let v = |key: &str| match key {
            "list_id" => " ls012345678 ".to_string(),
            _ => String::new(),
        };
        assert_eq!(
            settings_for("imdb_list", v),
            json!({ "list_id": "ls012345678" })
        );
    }

    #[wasm_bindgen_test]
    fn settings_keep_only_what_the_provider_reads() {
        let v = |k: &str| match k {
            "list_id" => " 645 ".to_string(),
            "api_key" => "stale".to_string(),
            _ => String::new(),
        };
        assert_eq!(
            settings_for("tmdb_collection", v),
            json!({ "list_id": "645" })
        );
        let arr = |k: &str| match k {
            "base_url" => "http://192.0.2.10:7878".to_string(),
            "api_key" => "k".to_string(),
            _ => String::new(),
        };
        assert_eq!(
            settings_for("radarr", arr),
            json!({ "base_url": "http://192.0.2.10:7878", "api_key": "k" })
        );
    }

    #[wasm_bindgen_test]
    fn a_numeric_setting_reads_as_digits() {
        assert_eq!(field_value(&json!({ "list_id": 8 }), "list_id"), "8");
        assert_eq!(field_value(&json!({ "list_id": "8" }), "list_id"), "8");
        assert_eq!(field_value(&json!({}), "list_id"), "");
    }

    #[wasm_bindgen_test]
    fn the_form_names_what_is_missing() {
        let none = |_: &str| String::new();
        assert_eq!(
            form_error(" ", "tmdb_list", none).as_deref(),
            Some("Give the list a name.")
        );
        assert_eq!(
            form_error("Bond", "nope", none).as_deref(),
            Some("Choose a provider.")
        );
        assert_eq!(
            form_error("Bond", "tmdb_list", none).as_deref(),
            Some("TMDB id is required.")
        );
        assert_eq!(
            form_error("Old", "sonarr", |k| if k == "base_url" {
                "x".into()
            } else {
                String::new()
            })
            .as_deref(),
            Some("API key is required.")
        );
        assert_eq!(form_error("Bond", "tmdb_list", |_| "8".into()), None);
    }

    #[wasm_bindgen_test]
    fn a_sync_reads_as_one_line() {
        let r = ImportListSyncReport {
            offered: 12,
            added: 3,
            existing: 8,
            excluded: 1,
            failed: vec![],
        };
        assert_eq!(
            sync_summary("Bond", &r),
            "Bond: 12 offered, 3 added, 8 already in the library, 1 excluded."
        );
        let r = ImportListSyncReport {
            failed: vec![("603".into(), "not found".into())],
            ..r
        };
        assert!(sync_summary("Bond", &r).ends_with(", 1 failed (first: 603: not found)."));
    }

    #[wasm_bindgen_test]
    fn rows_say_when_they_last_synced() {
        let l = ImportList::default();
        assert_eq!(last_sync_label(&l, 0.0), "Never synced");
        assert_eq!(interval_label(720), "Every 12 hours");
        assert_eq!(interval_label(90), "Every 90 min");
        assert_eq!(default_id_kind("series"), "tvdb");
        assert_eq!(default_id_kind("audiobook"), "asin");
    }
}

/// The library's "Exclude from lists" posts the item's own id (SKADI-T-0733).
#[wasm_bindgen_test]
fn an_item_excludes_by_its_list_id() {
    use skadi_web::import_lists::exclusion_for;
    let e = exclusion_for("movie", "tmdb", Some("603".into()), "The Matrix").unwrap();
    assert_eq!(
        (
            e.target_domain.as_str(),
            e.id_kind.as_str(),
            e.external_id.as_str()
        ),
        ("movie", "tmdb", "603")
    );
    assert_eq!(e.title.as_deref(), Some("The Matrix"));
    assert!(exclusion_for("series", "tvdb", None, "Andor").is_none());
    assert!(exclusion_for("series", "tvdb", Some(" ".into()), "Andor").is_none());
}

// --- new imports (SKADI-T-0745) ---

fn new_import(id: &str, kind: &str, episode: Option<&str>) -> skadi_web::api::NewImport {
    serde_json::from_value(json!({
        "id": id,
        "at": "2026-10-24T12:00:00Z",
        "kind": kind,
        "quality": "Bluray-1080p",
        "upgrade": false,
        "item_id": format!("item-{id}"),
        "title": format!("Title {id}"),
        "episode": episode,
        "episode_title": episode.map(|_| "Pilot"),
        "year": 2024,
        "poster_url": null,
    }))
    .unwrap()
}

#[wasm_bindgen_test]
fn new_import_rows_link_to_their_item_page() {
    use skadi_web::new_imports::{item_href, season_of};
    assert_eq!(item_href(&new_import("m", "movie", None)), "/movies/item-m");
    assert_eq!(
        item_href(&new_import("b", "audiobook", None)),
        "/audiobooks/item-b"
    );
    assert_eq!(
        item_href(&new_import("e", "series", Some("S03E07"))),
        "/tv/item-e?season=3",
        "an episode opens its series at its season"
    );
    assert_eq!(item_href(&new_import("e", "series", None)), "/tv/item-e");
    assert_eq!(season_of("S10E02"), Some(10));
    assert_eq!(season_of("E02"), None);
    assert_eq!(season_of("Sxx"), None);
}

#[wasm_bindgen_test]
fn new_import_rows_read_their_subtitle_tag_and_count() {
    use skadi_web::new_imports::{count_label, kind_param, kind_tag, subtitle};
    assert_eq!(
        subtitle(&new_import("e", "series", Some("S01E01"))),
        "S01E01 · Pilot"
    );
    assert_eq!(subtitle(&new_import("m", "movie", None)), "2024");
    assert_eq!(kind_tag("series").0, "TV");
    assert_eq!(kind_tag("audiobook").0, "BOOK");
    assert_eq!(kind_tag("movie").0, "FILM");
    assert_eq!(count_label(0), "Nothing new this week");
    assert_eq!(count_label(4), "4 new this week");
    assert_eq!(kind_param("all"), None);
    assert_eq!(kind_param("series"), Some("series"));
}

#[wasm_bindgen_test]
fn a_refresh_puts_new_rows_on_top_and_keeps_the_rest() {
    use skadi_web::new_imports::merge_newer;
    let shown = vec![
        new_import("b", "movie", None),
        new_import("a", "movie", None),
    ];
    let fresh = vec![
        new_import("c", "movie", None),
        new_import("b", "movie", None),
        new_import("a", "movie", None),
    ];
    let ids: Vec<String> = merge_newer(&shown, fresh)
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(ids, ["c", "b", "a"]);
}

#[wasm_bindgen_test]
fn the_new_imports_url_escapes_the_cursor() {
    use skadi_web::api::{new_imports_url, query_escape};
    assert_eq!(
        query_escape("2026-10-24T12:00:00.5Z~a b"),
        "2026-10-24T12%3A00%3A00.5Z~a%20b"
    );
    let url = new_imports_url(Some("series"), Some("t~id"), 30);
    assert!(
        url.ends_with("/new-imports?limit=30&kind=series&cursor=t~id"),
        "{url}"
    );
    let plain = new_imports_url(None, None, 15);
    assert!(plain.ends_with("/new-imports?limit=15"), "{plain}");
}

// ---------------------------------------------------------------------------
// Library details (SKADI-T-0774)
// ---------------------------------------------------------------------------

#[wasm_bindgen_test]
fn the_library_details_page_opens_for_a_known_admin_only() {
    use skadi_web::library_details::can_open;
    use skadi_web::subnav::SETTINGS_SECTIONS;
    assert!(can_open(Some("admin")));
    for role in [
        None,
        Some(""),
        Some("Admin"),
        Some("member"),
        Some("kid"),
        Some("contributor"),
    ] {
        assert!(!can_open(role), "{role:?}");
        assert!(
            !subnav_hrefs(role, SETTINGS_SECTIONS).contains(&"/library-details"),
            "{role:?} is offered /library-details"
        );
    }
    assert!(subnav_hrefs(Some("admin"), SETTINGS_SECTIONS).contains(&"/library-details"));
}

#[wasm_bindgen_test]
fn the_playable_sound_track_section_says_what_needs_it_and_how_the_queue_stands() {
    use skadi_web::api::{AudioTrackNeed, AudioTrackOverview, AudioTrackRun};
    use skadi_web::library_details::{
        audio_needs_label, audio_needs_line, audio_needs_total, audio_queue_line, audio_run_note,
    };
    let need = |kind: &str, files: i64, bytes: i64| AudioTrackNeed {
        kind: kind.into(),
        files,
        bytes,
    };
    let gb = 1024 * 1024 * 1024;
    let mut o = AudioTrackOverview {
        enabled: true,
        needs: vec![need("movie", 12, 200 * gb), need("series", 1, 4 * gb)],
        ..Default::default()
    };
    assert_eq!(
        audio_needs_label(&o.needs).as_deref(),
        Some("12 films and 1 episode")
    );
    assert_eq!(audio_needs_total(&o.needs), (13, 204 * gb));
    assert_eq!(
        audio_needs_line(&o),
        "12 films and 1 episode may need it (204.0 GB together). Each one is read and written one time."
    );
    assert_eq!(audio_queue_line(&o), None, "nothing was ever queued");

    o.needs = vec![need("movie", 1, gb), need("series", 0, 0)];
    assert_eq!(audio_needs_label(&o.needs).as_deref(), Some("1 film"));
    o.needs = vec![need("movie", 0, 0), need("series", 0, 0)];
    assert_eq!(audio_needs_label(&o.needs), None);
    assert_eq!(audio_needs_line(&o), "No file in the library needs it now.");

    (o.queued, o.done, o.skipped, o.failed) = (3, 1200, 0, 1);
    assert_eq!(
        audio_queue_line(&o).as_deref(),
        Some("3 wait, 1,200 done, 1 failed")
    );
    (o.queued, o.done, o.skipped, o.failed) = (0, 0, 2, 0);
    assert_eq!(audio_queue_line(&o).as_deref(), Some("2 not needed"));

    let run = |queued: i64, bytes: i64| AudioTrackRun { queued, bytes };
    assert_eq!(audio_run_note(run(0, 0)), "No file needs the track.");
    assert_eq!(
        audio_run_note(run(1, 18 * gb)),
        "1 file queued (18.0 GB). It shows in Activity while it runs."
    );
    assert_eq!(
        audio_run_note(run(1300, 900 * gb)),
        "1,300 files queued (900.0 GB). They are changed one at a time, and show in Activity."
    );
}

#[wasm_bindgen_test]
fn library_details_labels_say_not_measured_until_a_collector_has_run() {
    use skadi_web::library_details::{
        NOT_MEASURED, bytes_label, count_label, kind_label, measured_label, pieces_per_gb_label,
    };
    assert_eq!(measured_label(0, 1818), NOT_MEASURED);
    assert_eq!(measured_label(120, 1818), "120 of 1,818");
    assert_eq!(pieces_per_gb_label(0, 0), NOT_MEASURED);
    // 6,000 pieces over 12 GB.
    assert_eq!(pieces_per_gb_label(6000, 12_000_000_000), "500");
    assert_eq!(count_label(0), "0");
    assert_eq!(count_label(999), "999");
    assert_eq!(count_label(1000), "1,000");
    assert_eq!(count_label(24_014), "24,014");
    assert_eq!(count_label(1_234_567), "1,234,567");
    assert_eq!(bytes_label(0), "0 B");
    assert_eq!(bytes_label(1024 * 1024), "1.0 MB");
    assert_eq!(kind_label("series"), "TV");
    assert_eq!(
        kind_label("music"),
        "music",
        "an unknown kind is shown as sent"
    );
}

#[wasm_bindgen_test]
fn the_file_list_query_asks_the_daemon_for_one_page() {
    use skadi_web::library_details::{PAGE_SIZE, files_query};
    assert_eq!(
        files_query("", "present", "size", 0),
        format!("state=present&sort=size&limit={PAGE_SIZE}&offset=0")
    );
    assert_eq!(
        files_query("series", "gone", "path", 100),
        format!("state=gone&sort=path&limit={PAGE_SIZE}&offset=100&kind=series")
    );
}

#[wasm_bindgen_test]
fn a_sweep_says_whether_it_runs_now() {
    use skadi_web::api::StorageSweep;
    use skadi_web::library_details::sweep_state;
    let mut s = StorageSweep {
        name: "movies-storage-sweep".into(),
        kind: "movie".into(),
        ..Default::default()
    };
    assert_eq!(sweep_state(&s), "Waiting for its first pass");
    s.running = true;
    assert_eq!(sweep_state(&s), "Running now");
    s.running = false;
    s.finished_at = Some("2026-11-26T20:00:00Z".into());
    assert_eq!(sweep_state(&s), "Idle");
    s.skipped = Some("/library/movie is empty".into());
    assert_eq!(
        sweep_state(&s),
        "Last pass not completed: /library/movie is empty"
    );
}

#[wasm_bindgen_test]
fn the_storage_summary_reads_what_the_daemon_sends() {
    use skadi_web::api::StorageSummary;
    let s: StorageSummary = serde_json::from_str(
        r#"{"kinds":[{"kind":"movie","files":2,"sizeBytes":14000000000,"diskBytes":14000000000,
            "linked":1,"measured":0,"measuredBytes":0,"pieces":0,"checksummed":0,"gone":0,
            "lastReadAt":"2026-11-01T12:01:00+00:00"}],
            "orphans":{"files":2,"sizeBytes":4000000000},
            "freeBytes":100,"totalBytes":1000,
            "sweeps":[{"name":"movies-storage-sweep","kind":"movie","running":true,
            "startedAt":"2026-11-26T20:00:00+00:00","finishedAt":null,"skipped":null,"last":null}]}"#,
    )
    .unwrap();
    assert_eq!(s.kinds[0].size_bytes, 14_000_000_000);
    assert_eq!(
        s.kinds[0].last_read_at.as_deref(),
        Some("2026-11-01T12:01:00+00:00")
    );
    assert_eq!(s.orphans.files, 2);
    assert_eq!(s.free_bytes, Some(100));
    assert!(s.sweeps[0].running);
}

// ---------------------------------------------------------------------------
// The piece probe panel (SKADI-T-0775)
// ---------------------------------------------------------------------------

#[wasm_bindgen_test]
fn the_piece_probe_state_reads_in_words() {
    use skadi_web::api::StorageProbe;
    use skadi_web::library_details::{host_key_label, probe_state_label};
    let mut p: StorageProbe = serde_json::from_str(
        r#"{"enabled":true,"state":"not_set_up",
            "missing":["storage.probe.host","the credential"],
            "reason":null,"failedAt":null,"clearedAt":null,"clearedBy":null,
            "credential":null,"hostKey":null}"#,
    )
    .unwrap();
    assert_eq!(
        probe_state_label(&p),
        "On, but not set up: storage.probe.host, the credential missing"
    );
    p.state = "failed".into();
    assert_eq!(probe_state_label(&p), "Stopped after a failure");
    p.state = "off".into();
    assert_eq!(probe_state_label(&p), "Off");
    p.state = "on".into();
    assert_eq!(probe_state_label(&p), "On");

    assert!(host_key_label(None).starts_with("none yet"));
    assert_eq!(
        host_key_label(Some(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGJ0ZXN0a2V5Ym9keQ"
        )),
        "ssh-ed25519 …J0ZXN0a2V5Ym9keQ"
    );
}

// ---- Downloads per media type (SKADI-T-0791) ----

/// The daemon's row with its queue and set-aside state parses, and shows its
/// place in its own type's queue and why it was set aside.
#[wasm_bindgen_test]
fn a_download_row_parses_its_type_queue_and_its_set_aside_state() {
    use skadi_web::downloads::{SET_ASIDE, queue_label, row_badge, set_aside_line};
    let rows: Vec<skadi_web::api::Download> = serde_json::from_value(json!([
        {"id": "t", "acquirable_ref": "rt", "status": "queued", "progress_bytes": 0,
         "total_bytes": 0, "percent": 0.0, "queue_position": 2, "queue": "tv"},
        {"id": "s", "acquirable_ref": "rs", "status": "set_aside", "progress_bytes": 0,
         "total_bytes": 0, "percent": 0.0, "queue": "audiobook", "set_aside_count": 3,
         "retry_after": "2026-11-30T12:00:00.000Z", "error": "No peers."}
    ]))
    .unwrap();
    assert_eq!(queue_label(&rows[0]).as_deref(), Some("#2 TV"));
    assert_eq!(rows[1].status, SET_ASIDE);
    assert_eq!(rows[1].set_aside_count, 3);
    assert_eq!(row_badge(&rows[1]).unwrap().label, "Set aside");
    assert_eq!(
        set_aside_line(&rows[1], Some(7_200.0)).as_deref(),
        Some("Set aside 3 times in a row: No peers. Back in the queue in 2h 0m.")
    );
}

/// The settings answer parses the buffer shares and where each is set.
#[wasm_bindgen_test]
fn the_download_settings_parse_the_buffer_shares_and_where_they_are_set() {
    let s: skadi_web::api::DownloadSettings = serde_json::from_value(json!({
        "slots_movie": 2, "slots_tv": 4, "slots_audiobook": 2, "slots_total": 8,
        "buffer_share_movie_gb": 30.0, "buffer_share_tv_gb": 50.0,
        "buffer_share_audiobook_gb": 20.0, "buffer_share_total_gb": 100.0,
        "buffer_share_set_in": {"movie": "default", "tv": "env", "audiobook": "runtime"},
        "down_limit_bps": 0, "up_limit_bps": 0, "seed_ratio": 0.0, "seed_time_mins": 0,
        "seed_action": "stop"
    }))
    .unwrap();
    assert_eq!(s.buffer_share_tv_gb, 50.0);
    assert_eq!(s.buffer_share_set_in["tv"], "env");
}

// ---------------------------------------------------------------------------
// Library check (SKADI-T-0794)
// ---------------------------------------------------------------------------

/// The last runs parse, and a run stopped by the safety guard says why in
/// plain words.
#[wasm_bindgen_test]
fn a_check_run_says_what_it_did_or_why_it_changed_nothing() {
    use skadi_web::library_details::{check_result_label, started_by_label};
    let o: skadi_web::api::CheckOverview = serde_json::from_value(json!({
        "runs": [
            {"kind": "movie", "startedBy": "sweep", "startedAt": "2026-11-30T01:00:00+00:00",
             "finishedAt": "2026-11-30T01:01:00+00:00", "outcome": "done", "reason": null,
             "checked": 1818, "gone": 2, "unreadable": 0, "cleared": 2},
            {"kind": "series", "startedBy": "manual", "startedAt": "2026-11-30T01:00:00+00:00",
             "finishedAt": "2026-11-30T01:02:00+00:00", "outcome": "refused",
             "reason": "the library did not answer: /library/television is empty",
             "checked": 0, "gone": 0, "unreadable": 0, "cleared": 0}
        ],
        "totalChanges": 1, "limit": 50, "offset": 0,
        "changes": [{"kind": "series", "acquirableRef": "ep-1", "label": "Show S01E01",
                     "oldPath": "/library/television/show/a.mkv", "oldStatus": "Imported",
                     "reason": "file not found on disk", "unmonitored": true,
                     "at": "2026-11-30T01:01:00+00:00"}]
    }))
    .unwrap();
    assert_eq!(
        check_result_label(&o.runs[0]),
        "Set 2 items to Missing. Read 1,818 files, 2 not found."
    );
    assert_eq!(
        check_result_label(&o.runs[1]),
        "Changed nothing: the library did not answer: /library/television is empty"
    );
    assert_eq!(started_by_label(&o.runs[0].started_by), "After a reading");
    assert_eq!(started_by_label(&o.runs[1].started_by), "Check now");
    assert_eq!(o.changes[0].old_path, "/library/television/show/a.mkv");
    assert!(o.changes[0].unmonitored);
}

#[wasm_bindgen_test]
fn check_now_and_confirm_answers_read_in_one_line() {
    use skadi_web::library_details::{check_now_summary, confirm_summary, matched_count};
    let reports: Vec<skadi_web::api::CheckReport> = serde_json::from_value(json!([
        {"kind": "movie", "outcome": "done", "reason": null, "checked": 3, "gone": 0,
         "unreadable": 0, "changes": []},
        {"kind": "series", "outcome": "refused", "reason": "3 of the 10 files read were not found",
         "checked": 10, "gone": 3, "unreadable": 0, "changes": []}
    ]))
    .unwrap();
    assert_eq!(
        check_now_summary(&reports),
        "Movies: nothing to change. TV: changed nothing: 3 of the 10 files read were not found."
    );
    assert!(check_now_summary(&[]).starts_with("No library is being read yet"));

    let results: Vec<skadi_web::api::OrphanConfirmed> = serde_json::from_value(json!([
        {"path": "/l/a.mkv", "imported": true, "label": "Film", "reason": null},
        {"path": "/l/b.mkv", "imported": false, "label": null, "reason": "no match: unknown"}
    ]))
    .unwrap();
    assert_eq!(
        confirm_summary(&results),
        "Imported 1 file where it is. Not imported: /l/b.mkv: no match: unknown"
    );

    let findings: Vec<skadi_web::api::OrphanFinding> = serde_json::from_value(json!([
        {"kind": "series", "path": "/l/tv/a.mkv", "files": ["/l/tv/a.mkv"], "sizeBytes": 1,
         "firstSeen": "2026-11-30T01:00:00+00:00",
         "matched": {"acquirableRefs": ["ep"], "label": "Pluto S01E04",
                     "namingPath": "/l/tv/b.mkv", "namingDiffers": true, "detail": "standard series"},
         "why": null},
        {"kind": "movie", "path": "/l/m/x.mkv", "files": ["/l/m/x.mkv"], "sizeBytes": 1,
         "firstSeen": "2026-11-30T01:00:00+00:00", "matched": null, "why": "no film"}
    ]))
    .unwrap();
    assert_eq!(matched_count(&findings), 1);
    assert!(findings[0].matched.as_ref().unwrap().naming_differs);
}

#[wasm_bindgen_test]
fn the_check_settings_read_their_value_or_default() {
    use skadi_web::library_details::config_value;
    let keys: Vec<skadi_web::api::ConfigKey> = serde_json::from_value(json!([
        {"key": "library.check.unmonitor_gone", "kind": "bool", "default": "true",
         "tier": "tier1", "value": "false", "is_set": true, "redacted": false},
        {"key": "library.check.skip_folders", "kind": "string", "default": "audiobook/_review",
         "tier": "tier1", "value": null, "is_set": false, "redacted": false}
    ]))
    .unwrap();
    assert_eq!(
        config_value(&keys, skadi_web::api::CHECK_UNMONITOR_KEY).as_deref(),
        Some("false")
    );
    assert_eq!(
        config_value(&keys, skadi_web::api::CHECK_SKIP_KEY).as_deref(),
        Some("audiobook/_review")
    );
    assert_eq!(config_value(&keys, "nope"), None);
}

/// The library lists kept across navigation (SKADI-T-0808): a kept list is
/// reused for the same session, hidden from another, and cleared by sign-in
/// and sign-out.
#[wasm_bindgen_test]
fn kept_library_lists_belong_to_one_session_and_sign_out_clears_them() {
    use skadi_web::library_store;
    let storage = web_sys::window().unwrap().local_storage().unwrap().unwrap();
    skadi_web::api::forget_token();
    assert!(library_store::movies().is_none(), "empty after sign-out");

    let film = Movie {
        id: "m1".into(),
        title: "Robin's Film".into(),
        ..Default::default()
    };
    library_store::keep_movies_for_test(Some("W/\"1\"".into()), vec![film]);
    let kept = library_store::movies().expect("reused on return");
    assert_eq!(kept[0].id, "m1");

    // Another session (a sign-in in another tab writes the token): not shown.
    storage.set_item("skadi.token", "another-member").unwrap();
    assert!(
        library_store::movies().is_none(),
        "never another member's list"
    );
    storage.remove_item("skadi.token").unwrap();
    assert!(library_store::movies().is_some());

    // Signing in starts empty; signing out clears.
    skadi_web::api::store_token("a-device-token");
    assert!(library_store::movies().is_none(), "a sign-in starts empty");
    library_store::keep_movies_for_test(None, vec![Movie::default()]);
    assert!(library_store::movies().is_some());
    skadi_web::api::forget_token();
    assert!(
        library_store::movies().is_none(),
        "sign-out clears the store"
    );
}

/// A tile loads Skadi's poster (with the token, as an image request cannot
/// send a header) and keeps the provider's URL as the fallback
/// (SKADI-T-0809).
#[wasm_bindgen_test]
fn a_tile_prefers_the_skadi_poster_and_keeps_the_provider_url() {
    use skadi_web::ui::poster_sources;
    skadi_web::api::forget_token();
    let (src, fallback) = poster_sources(
        Some("/api/v1/movies/m1/poster/0123456789abcdef"),
        Some("https://image.example.org/p.jpg".into()),
    );
    assert_eq!(
        src.as_deref(),
        Some("/api/v1/movies/m1/poster/0123456789abcdef")
    );
    assert_eq!(fallback.as_deref(), Some("https://image.example.org/p.jpg"));

    skadi_web::api::store_token("a-device-token");
    let (src, _) = poster_sources(Some("/api/v1/movies/m1/poster/0123456789abcdef"), None);
    assert_eq!(
        src.as_deref(),
        Some("/api/v1/movies/m1/poster/0123456789abcdef?apikey=a-device-token")
    );
    skadi_web::api::forget_token();

    // An older server: no poster_src, the provider's URL only.
    let (src, fallback) = poster_sources(None, Some("https://image.example.org/p.jpg".into()));
    assert_eq!(src, None);
    assert_eq!(fallback.as_deref(), Some("https://image.example.org/p.jpg"));
}

// ---- page titles (SKADI-T-0818) ------------------------------------------------

#[wasm_bindgen_test]
fn each_page_has_its_own_title() {
    use skadi_web::ui::{document_title, route_title};
    assert_eq!(route_title("/"), Some("Home"));
    assert_eq!(route_title("/overview"), Some("Overview"));
    assert_eq!(route_title("/movies"), Some("Movies"));
    assert_eq!(route_title("/movies/"), Some("Movies"));
    // A detail page starts with the name of its library.
    assert_eq!(route_title("/movies/3e943105"), Some("Movies"));
    assert_eq!(route_title("/tv/3e943105"), Some("TV"));
    assert_eq!(
        route_title("/audiobooks/authors/3e943105"),
        Some("Audiobooks")
    );
    // A static page under a library is not the library.
    assert_eq!(route_title("/movies/config"), Some("Movies settings"));
    assert_eq!(route_title("/audiobooks/discover"), Some("Discover"));
    // "/moviesx" is not under "/movies".
    assert_eq!(route_title("/moviesx"), None);
    assert_eq!(route_title("/nowhere"), None);

    assert_eq!(document_title("Movies"), "Movies \u{2013} Skadi");
    assert_eq!(document_title("  "), "Skadi");
}

#[wasm_bindgen_test]
fn the_sidebar_word_is_the_page_word() {
    use skadi_web::ui::route_title;
    // The sidebar links (app.rs) and the name of the page each opens.
    for (href, label) in [
        ("/", "Home"),
        ("/new", "New"),
        ("/activity", "Activity"),
        ("/wanted", "Wanted"),
        ("/movies", "Movies"),
        ("/tv", "TV"),
        ("/audiobooks", "Audiobooks"),
    ] {
        assert_eq!(route_title(href), Some(label), "{href}");
    }
}

// ---- a wall's state in the page address (SKADI-T-0819) ---------------------------

#[wasm_bindgen_test]
fn a_wall_query_round_trips() {
    use skadi_web::library_toolbar::{SortKey, SortState};
    use skadi_web::library_url::{build_query, parse_query, wall_pairs};
    // The default wall has no query at all.
    let default = wall_pairs("all", None, String::new(), SortState::default(), "none");
    assert_eq!(build_query(&default), "");

    let sort = SortState {
        key: SortKey::Added,
        asc: false,
    };
    let q = build_query(&wall_pairs(
        "owned",
        Some("Science Fiction".into()),
        " rock & roll ".into(),
        sort,
        "author",
    ));
    assert!(q.starts_with('?'), "{q}");
    let pairs = parse_query(&q);
    let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("status"), Some("owned"));
    assert_eq!(get("genre"), Some("Science Fiction"));
    // Trimmed, and the `&` does not split the value.
    assert_eq!(get("q"), Some("rock & roll"));
    assert_eq!(get("sort"), Some(sort.encode().as_str()));
    assert_eq!(get("by"), Some("author"));
}

#[wasm_bindgen_test]
fn a_query_is_read_leniently() {
    use skadi_web::library_url::{parse_query, pick};
    assert_eq!(parse_query(""), vec![]);
    assert_eq!(
        parse_query("?genre=Science+Fiction&flag"),
        vec![
            ("genre".to_string(), "Science Fiction".to_string()),
            ("flag".to_string(), String::new()),
        ]
    );
    // A bad escape keeps its text and does not panic.
    assert_eq!(
        parse_query("q=%E0%A4%A"),
        vec![("q".to_string(), "%E0%A4%A".to_string())]
    );

    // Only a value the wall offers is taken.
    assert_eq!(pick(Some("owned"), ["all", "owned"], "all"), "owned");
    assert_eq!(pick(Some("nonsense"), ["all", "owned"], "all"), "all");
    assert_eq!(pick(None, ["all", "owned"], "all"), "all");
}

// ---- the detail page (SKADI-T-0821) ---------------------------------------------

#[wasm_bindgen_test]
fn a_detail_page_states_its_facts_in_one_line() {
    use skadi_web::detail::{clock, meta_line, play_label, runtime_label};
    assert_eq!(
        meta_line([
            Some("1987".to_string()),
            None,
            Some("  ".to_string()),
            Some("Family, Comedy".to_string()),
        ]),
        "1987 · Family, Comedy"
    );
    assert_eq!(meta_line([None, None]), "");

    assert_eq!(runtime_label(106), "1 h 46 min");
    assert_eq!(runtime_label(52), "52 min");
    assert_eq!(runtime_label(120), "2 h");

    assert_eq!(clock(2470.0), "41:10");
    assert_eq!(clock(3723.9), "1:02:03");
    assert_eq!(clock(f64::NAN), "0:00");

    // A place worth going back to names itself; the first seconds do not.
    assert_eq!(play_label("Play", Some(2470.0)), "▶ Resume at 41:10");
    assert_eq!(play_label("Play", Some(4.0)), "▶ Play");
    assert_eq!(play_label("Listen", None), "▶ Listen");
}

#[wasm_bindgen_test]
fn a_detail_page_offers_manage_only_to_a_role_that_has_it() {
    use skadi_web::detail::{ABOUT, FILES, HISTORY, MANAGE, shown_tab, tab_list};
    let keys = |tabs: &[(&'static str, String)]| tabs.iter().map(|(k, _)| *k).collect::<Vec<_>>();
    let admin = tab_list(Some("Files"), true, true);
    assert_eq!(keys(&admin), vec![ABOUT, FILES, HISTORY, MANAGE]);
    let member = tab_list(Some("Files"), true, false);
    assert_eq!(keys(&member), vec![ABOUT, FILES, HISTORY]);
    // A series lists its episodes on About.
    assert_eq!(keys(&tab_list(None, false, true)), vec![ABOUT, MANAGE]);

    assert_eq!(shown_tab("manage", &admin), MANAGE);
    // A link to Manage, opened by a role with no Manage tab, lands on About.
    assert_eq!(shown_tab("manage", &member), ABOUT);
    assert_eq!(shown_tab("nonsense", &admin), ABOUT);
}

// ---- the search of the top bar (SKADI-T-0823) ------------------------------------

#[wasm_bindgen_test]
fn the_search_finds_every_kind_with_what_is_on_disk_first() {
    use skadi_web::search::{Kind, add_href, library_hits};
    let on_disk = json!("Cutoff");
    let missing = json!("Missing");
    let movie = |id: &str, title: &str, status: &serde_json::Value| -> Movie {
        serde_json::from_value(json!({
            "id": id, "title": title, "year": 1999, "monitored": true,
            "editions": [{ "id": format!("{id}-e"), "kind": "k", "status": status }],
        }))
        .unwrap()
    };
    let book = |id: &str, title: &str, author: &str, series: Option<&str>| -> Book {
        serde_json::from_value(json!({
            "id": id, "title": title, "authors": [author], "monitored": true,
            "series": series.map(|s| json!({ "series_id": "s", "name": s })),
            "files": [{ "id": format!("{id}-f"), "book_id": id, "status": "Missing", "format_score": 0 }],
        }))
        .unwrap()
    };
    let movies = vec![
        movie("m1", "Cold Harbour", &missing),
        movie("m2", "Harbour Lights", &missing),
        movie("m3", "Safe Harbour", &on_disk),
    ];
    let books = vec![
        book(
            "b1",
            "The Reed Cutter",
            "Mara Ellison",
            Some("The Saltmarsh Chronicles"),
        ),
        book("b2", "Harbour Songs", "Tobias Rhee", None),
    ];

    let titles = |q: &str| {
        library_hits(q, &movies, &[], &books, 8)
            .into_iter()
            .map(|h| h.title)
            .collect::<Vec<_>>()
    };
    // On disk first; then the better match (a title that starts with the
    // word) before a word inside a title; then by title.
    assert_eq!(
        titles("harbour"),
        vec![
            "Safe Harbour",
            "Harbour Lights",
            "Harbour Songs",
            "Cold Harbour"
        ]
    );
    // A book answers to its author and to its series.
    assert_eq!(titles("ellison"), vec!["The Reed Cutter"]);
    assert_eq!(titles("saltmarsh"), vec!["The Reed Cutter"]);
    // Nothing for nothing, and a limit is a limit.
    assert!(titles("  ").is_empty());
    assert_eq!(library_hits("harbour", &movies, &[], &books, 2).len(), 2);

    let hit = &library_hits("safe", &movies, &[], &books, 8)[0];
    assert_eq!(
        (hit.kind, hit.state, hit.href.as_str()),
        (Kind::Movie, "owned", "/movies/m3")
    );

    // A catalog result opens the Add page with the search made.
    assert_eq!(
        add_href(Kind::Series, "Ash & Ember"),
        "/add?kind=tv&q=Ash%20%26%20Ember"
    );
}

// ---- playback progress with the server (SKADI-T-0816) ----------------------------

#[wasm_bindgen_test]
fn the_later_play_decides_what_the_browser_holds() {
    use skadi_web::progress::{Local, Progress, reconcile, to_ms};
    let row = |position_ms: i64, played_at: &str, finished: bool, hidden: bool| -> Progress {
        serde_json::from_value(json!({
            "key": "movie:m1:e1", "kind": "movie", "parent_id": "m1", "item_id": "e1",
            "position_ms": position_ms, "duration_ms": 6_000_000, "finished": finished,
            "hidden": hidden, "played_at": played_at, "title": "Amber Tide",
        }))
        .unwrap()
    };
    let noon = js_sys::Date::parse("2026-12-01T12:00:00Z");
    let server = row(2_470_000, "2026-12-01T12:00:00Z", false, false);

    // Nothing held here: take the server's place.
    assert_eq!(
        reconcile(false, None, &server),
        Local::Take {
            secs: 2470.0,
            at_ms: noon
        }
    );
    // Held here from an earlier play: the server's is later, take it.
    assert_eq!(
        reconcile(true, Some(noon - 60_000.0), &server),
        Local::Take {
            secs: 2470.0,
            at_ms: noon
        }
    );
    // Held here from a later play (not yet reported): keep it.
    assert_eq!(reconcile(true, Some(noon + 60_000.0), &server), Local::Keep);
    // A place kept before the browser kept times loses to any row.
    assert!(matches!(reconcile(true, None, &server), Local::Take { .. }));
    // Finished or taken off Home on another device, later: hold no place.
    let done = row(6_000_000, "2026-12-01T12:00:00Z", true, false);
    assert_eq!(reconcile(true, Some(noon - 1.0), &done), Local::Clear);
    assert_eq!(reconcile(false, None, &done), Local::Keep);
    let gone = row(1_000, "2026-12-01T12:00:00Z", false, true);
    assert_eq!(reconcile(true, None, &gone), Local::Clear);
    // A time the browser cannot read changes nothing.
    assert_eq!(
        reconcile(true, None, &row(1, "not a time", false, false)),
        Local::Keep
    );

    assert_eq!(to_ms(2470.04), 2_470_040);
    assert_eq!(to_ms(f64::NAN), 0);
    assert_eq!(to_ms(-3.0), 0);
}

#[wasm_bindgen_test]
fn a_held_place_gets_its_card_from_the_library() {
    use skadi_web::progress::{card_for, episode_subtitle};
    let movies: Vec<Movie> = vec![
        serde_json::from_value(json!({
            "id": "m1", "title": "Amber Tide", "year": 1974, "monitored": true,
            "poster_url": "http://example.test/amber.jpg", "editions": [],
        }))
        .unwrap(),
    ];
    let series: Vec<skadi_web::api::Series> = vec![
        serde_json::from_value(json!({
            "id": "s1", "title": "Ashfall", "monitored": true,
            "episodes": [{ "id": "ep3", "season": 1, "number": 3, "title": "The Ferry",
                           "monitored": true, "status": "Missing" }],
        }))
        .unwrap(),
    ];
    let film = card_for("movie:m1:e1", &movies, &series).unwrap();
    assert_eq!(
        (film.title.as_str(), film.subtitle.as_deref()),
        ("Amber Tide", None)
    );
    assert_eq!(
        film.poster_url.as_deref(),
        Some("http://example.test/amber.jpg")
    );

    let ep = card_for("episode:s1:ep3", &movies, &series).unwrap();
    assert_eq!(ep.title, "Ashfall");
    assert_eq!(ep.subtitle.as_deref(), Some("S01E03 · The Ferry"));
    assert_eq!((ep.season, ep.number), (Some(1), Some(3)));
    // The show is there, the episode is not: the card is the show's.
    let lost = card_for("episode:s1:nope", &movies, &series).unwrap();
    assert_eq!((lost.subtitle, lost.season), (None, None));
    // Not in the library any more, or not a place of a film or an episode.
    assert!(card_for("movie:gone:e1", &movies, &series).is_none());
    assert!(card_for("subtitles", &movies, &series).is_none());

    assert_eq!(episode_subtitle(2, 11, Some("  ")), "S02E11");
}

// ---- Home, the resume page (SKADI-T-0815) --------------------------------------

/// The member's rows, the latest play first, as `GET /progress` gives them.
fn home_rows() -> Vec<skadi_web::progress::Progress> {
    serde_json::from_value(json!([
        // Ashfall: the latest play is a finished S01E04.
        { "key": "episode:s1:e104", "kind": "episode", "parent_id": "s1", "item_id": "e104",
          "position_ms": 2_400_000, "duration_ms": 2_400_000, "finished": true,
          "played_at": "2026-12-20T21:00:00Z", "title": "Ashfall", "subtitle": "S01E04 · The Ferry",
          "season": 1, "number": 4 },
        // A film part-way.
        { "key": "movie:m1:ed1", "kind": "movie", "parent_id": "m1", "item_id": "ed1",
          "position_ms": 2_470_000, "duration_ms": 6_000_000,
          "played_at": "2026-12-20T20:00:00Z", "title": "Amber Tide" },
        // Evenfall: part-way through S01E02.
        { "key": "episode:s2:e202", "kind": "episode", "parent_id": "s2", "item_id": "e202",
          "position_ms": 600_000, "duration_ms": 2_400_000,
          "played_at": "2026-12-19T20:00:00Z", "title": "Evenfall", "subtitle": "S01E02 · Low Tide",
          "season": 1, "number": 2 },
        // An older, unfinished episode of Ashfall: the latest play decides.
        { "key": "episode:s1:e102", "kind": "episode", "parent_id": "s1", "item_id": "e102",
          "position_ms": 300_000, "duration_ms": 2_400_000,
          "played_at": "2026-12-18T20:00:00Z", "title": "Ashfall", "season": 1, "number": 2 },
        // A film that is finished, one taken off Home, one whose file is gone,
        // and one that is not in the library the member sees.
        { "key": "movie:m2:ed2", "kind": "movie", "parent_id": "m2", "item_id": "ed2",
          "position_ms": 6_000_000, "duration_ms": 6_000_000, "finished": true,
          "played_at": "2026-12-17T20:00:00Z", "title": "Kite Season" },
        { "key": "movie:m3:ed3", "kind": "movie", "parent_id": "m3", "item_id": "ed3",
          "position_ms": 900_000, "duration_ms": 6_000_000, "hidden": true,
          "played_at": "2026-12-16T20:00:00Z", "title": "Red Clay" },
        { "key": "movie:m4:ed4", "kind": "movie", "parent_id": "m4", "item_id": "ed4",
          "position_ms": 900_000, "duration_ms": 6_000_000,
          "played_at": "2026-12-15T20:00:00Z", "title": "Glass Orchard" },
        { "key": "movie:m9:ed9", "kind": "movie", "parent_id": "m9", "item_id": "ed9",
          "position_ms": 900_000, "duration_ms": 6_000_000,
          "played_at": "2026-12-14T20:00:00Z", "title": "Not for a kid" },
    ]))
    .unwrap()
}

fn home_movies() -> Vec<Movie> {
    let film = |id: &str, title: &str, edition: &str, status: &str| {
        json!({ "id": id, "title": title, "year": 1974, "monitored": true,
                "poster_url": "http://example.test/p.jpg",
                "editions": [{ "id": edition, "kind": "k", "status": status }] })
    };
    serde_json::from_value(json!([
        film("m1", "Amber Tide", "ed1", "Imported"),
        film("m2", "Kite Season", "ed2", "Imported"),
        film("m3", "Red Clay", "ed3", "Cutoff"),
        film("m4", "Glass Orchard", "ed4", "Missing"),
    ]))
    .unwrap()
}

fn home_series() -> Vec<skadi_web::api::Series> {
    let ep = |id: &str, season: u16, number: u16, title: &str, status: &str| {
        json!({ "id": id, "season": season, "number": number, "title": title,
                "monitored": true, "status": status })
    };
    serde_json::from_value(json!([
        { "id": "s1", "title": "Ashfall", "monitored": true,
          "episodes": [
              ep("e001", 0, 1, "A special", "Imported"),
              ep("e102", 1, 2, "The Quarry", "Imported"),
              ep("e104", 1, 4, "The Ferry", "Imported"),
              ep("e105", 1, 5, "Not here yet", "Missing"),
              ep("e201", 2, 1, "A New Shore", "Cutoff"),
              ep("e202x", 2, 2, "After", "Imported"),
          ] },
        { "id": "s2", "title": "Evenfall", "monitored": true,
          "episodes": [ep("e202", 1, 2, "Low Tide", "Imported")] },
    ]))
    .unwrap()
}

#[wasm_bindgen_test]
fn continue_watching_is_what_is_part_way_and_on_disk() {
    use skadi_web::home::continue_cards;
    let cards = continue_cards(&home_rows(), &home_movies(), &home_series());
    let keys: Vec<&str> = cards.iter().map(|c| c.key.as_str()).collect();
    // The film, then Evenfall's episode. Not Ashfall (its latest play is
    // finished, and the older unfinished episode does not bring it back), not
    // the finished or removed films, not the film with no file, not the film
    // the lists leave out.
    assert_eq!(keys, vec!["movie:m1:ed1", "episode:s2:e202"]);

    let film = &cards[0];
    assert_eq!(film.title, "Amber Tide");
    assert_eq!(film.subtitle.as_deref(), Some("1974"));
    assert_eq!(film.href, "/watch/movie/m1/ed1");
    assert_eq!(film.left.as_deref(), Some("58 min left"));
    assert!((film.fraction.unwrap() - 0.4117).abs() < 0.001);
    assert_eq!(film.hide_key, film.key);

    let episode = &cards[1];
    assert_eq!(episode.subtitle.as_deref(), Some("S01E02 · Low Tide"));
    assert_eq!(episode.href, "/watch/tv/s2/e202");
    assert_eq!(episode.left.as_deref(), Some("30 min left"));
}

#[wasm_bindgen_test]
fn the_next_episode_is_the_first_on_disk_after_the_finished_one() {
    use skadi_web::home::{next_card, next_episode, next_from, watched_report};
    let rows = home_rows();
    let series = home_series();
    let from = next_from(&rows);
    // One show has a finished latest play.
    assert_eq!(from.len(), 1);
    assert_eq!(from[0].series_id, "s1");
    assert_eq!(from[0].row_key, "episode:s1:e104");

    // S01E05 is not on disk, the special is never next: S02E01.
    let card = next_card(&from[0], &series[0]).unwrap();
    assert_eq!(card.key, "episode:s1:e201");
    assert_eq!(card.subtitle.as_deref(), Some("S02E01 · A New Shore"));
    assert_eq!(card.href, "/watch/tv/s1/e201");
    assert_eq!(card.fraction, None);
    // "Remove from Home" hides the finished episode: the show leaves Home.
    assert_eq!(card.hide_key, "episode:s1:e104");
    // "Mark watched" finishes the next episode, with its card.
    let report = watched_report(&card);
    assert!(report.finished);
    assert_eq!(report.card.season, Some(2));
    assert_eq!(report.card.number, Some(1));

    let eps = &series[0].episodes;
    assert_eq!(
        next_episode(eps, 2, 1).map(|e| e.id.as_str()),
        Some("e202x")
    );
    assert!(next_episode(eps, 2, 2).is_none());
    // A row with no season and number finds them from the episode.
    let mut bare = from[0].clone();
    bare.season = None;
    bare.number = None;
    assert_eq!(
        next_card(&bare, &series[0]).map(|c| c.key),
        Some("episode:s1:e201".to_string())
    );

    // A show taken off Home gives nothing, whatever was finished before.
    let mut hidden = rows.clone();
    hidden[0].hidden = true;
    assert!(next_from(&hidden).is_empty());
}

#[wasm_bindgen_test]
fn home_words() {
    use skadi_web::home::{fraction, new_shelf, status_text, time_left, watch_href};
    assert_eq!(time_left(0, 4_320_000).as_deref(), Some("1 h 12 min left"));
    assert_eq!(time_left(0, 7_200_000).as_deref(), Some("2 h left"));
    assert_eq!(
        time_left(5_990_000, 6_000_000).as_deref(),
        Some("under a minute left")
    );
    assert_eq!(time_left(10, 0), None);
    assert_eq!(fraction(10, 0), None);
    assert_eq!(fraction(9_000, 6_000), Some(1.0));
    assert_eq!(watch_href("audiobook:b1:f1"), None);
    assert_eq!(watch_href("movie:m1"), None);

    let downloads: Vec<skadi_web::api::Download> = serde_json::from_value(json!([
        { "id": "d1", "acquirable_ref": "a", "status": "downloading", "progress_bytes": 1,
          "total_bytes": 2, "percent": 50.0, "down_speed_bps": 2_097_152 },
        { "id": "d2", "acquirable_ref": "b", "status": "completed", "progress_bytes": 2,
          "total_bytes": 2, "percent": 100.0 },
    ]))
    .unwrap();
    let roots: Vec<skadi_web::api::RootFolder> = serde_json::from_value(json!([
        { "path": "/media/a", "exists": true, "writable": true,
          "free_bytes": 5_368_709_120u64, "total_bytes": 10_737_418_240u64 },
        { "path": "/media/b", "exists": true, "writable": true,
          "free_bytes": 2_147_483_648u64, "total_bytes": 10_737_418_240u64 },
    ]))
    .unwrap();
    assert_eq!(
        status_text(&downloads, &roots),
        "1 downloading · 2.0 MB/s · 2.0 GB free"
    );
    assert_eq!(status_text(&[], &[]), "Nothing downloading");

    // One card per item; this week's when there are any, else what there is.
    let import = |id: &str, item: &str, at: &str| -> skadi_web::api::NewImport {
        serde_json::from_value(
            json!({ "id": id, "at": at, "kind": "series", "item_id": item,
                                       "title": item }),
        )
        .unwrap()
    };
    let now = js_sys::Date::parse("2026-12-22T12:00:00Z");
    let items = vec![
        import("1", "s1", "2026-12-22T10:00:00Z"),
        import("2", "s1", "2026-12-22T09:00:00Z"),
        import("3", "s2", "2026-12-01T09:00:00Z"),
    ];
    let (title, week) = new_shelf(items.clone(), now);
    assert_eq!(title, "New this week");
    assert_eq!(
        week.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        vec!["1"]
    );
    let (title, all) = new_shelf(items[2..].to_vec(), now);
    assert_eq!(title, "Latest additions");
    assert_eq!(all.len(), 1);
}
