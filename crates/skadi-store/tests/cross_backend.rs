//! Cross-backend conformance harness.
//!
//! Runs the same migration and repository assertions against every available
//! backend, so SQLite and Postgres are proven to behave identically. SQLite
//! always runs (temp file); Postgres runs when `SKADI_TEST_DATABASE_URL` is set
//! (e.g. the `docker compose` postgres service) and is skipped — not failed —
//! otherwise, so the default local `cargo test` needs no database.
//!
//! Bring up the Postgres backend with:
//! ```text
//! docker compose up -d postgres
//! export SKADI_TEST_DATABASE_URL=postgres://skadi:skadi@127.0.0.1:5433/skadi
//! ```
//!
//! The URL names an admin database; the harness never runs against it. It
//! creates one throwaway database per run and drops it at the end
//! (SKADI-T-0714): in a workspace run the domain crates' tests share the
//! same Postgres and apply their own migrations, so the schema this harness
//! reverts and re-applies is not the one it expects.

use chrono::{DateTime, Duration, TimeZone, Utc};
use diesel::{Connection, PgConnection, RunQueryDsl};
use skadi_store::{
    ConfigRepo, ConfigSource, DomainState, DomainStateRepo, DownloadJobRepo, DownloadJobStatus,
    ImportState, LibraryCheckChange, LibraryCheckOutcome, LibraryCheckRepo, LibraryCheckRun,
    LibraryFileRepo, LibraryFileStat, MediaQueue, NewDownloadJob, ProbeState, SetAsideOutcome,
    SetAsidePolicy, StorageProbeRepo, Store, StreamProbeKey, StreamProbeRepo,
};

fn unique_sqlite_url() -> String {
    let path = skadi_core::unique_temp_path("xbtest").with_extension("db");
    format!("sqlite://{}", path.display())
}

/// The backends under test, and the throwaway Postgres database that lives
/// as long as this value.
struct Backends {
    list: Vec<(&'static str, String)>,
    _scratch: Option<ScratchPostgres>,
}

fn backends() -> Backends {
    let mut list = vec![("sqlite", unique_sqlite_url())];
    let scratch = match std::env::var("SKADI_TEST_DATABASE_URL") {
        Ok(url) if !url.is_empty() => {
            let scratch = ScratchPostgres::create(&url);
            list.push(("postgres", scratch.url.clone()));
            Some(scratch)
        }
        _ => {
            eprintln!("SKADI_TEST_DATABASE_URL unset — skipping Postgres backend");
            None
        }
    };
    Backends {
        list,
        _scratch: scratch,
    }
}

/// A Postgres database created from the admin URL for one run, dropped on
/// `Drop`. The same pattern as `TestDb` in `skadi-testsupport`, which this
/// crate cannot depend on without a cycle.
struct ScratchPostgres {
    admin_url: String,
    db_name: String,
    url: String,
}

impl ScratchPostgres {
    fn create(admin_url: &str) -> Self {
        let db_name = format!("skadi_xb_{}", uuid::Uuid::new_v4().simple());
        let mut conn =
            PgConnection::establish(admin_url).expect("connect to the admin postgres database");
        // Other test binaries create their databases at the same time, and
        // concurrent CREATE DATABASE statements contend on template1 with
        // "source database … is being accessed by other users". Retry those.
        for attempt in 0u64..10 {
            match diesel::sql_query(format!("CREATE DATABASE {db_name}")).execute(&mut conn) {
                Ok(_) => break,
                Err(e)
                    if e.to_string().contains("being accessed by other users") && attempt < 9 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(50 * (attempt + 1)));
                }
                Err(e) => panic!("CREATE DATABASE {db_name}: {e} (does the role have CREATEDB?)"),
            }
        }
        Self {
            admin_url: admin_url.to_string(),
            url: with_database(admin_url, &db_name),
            db_name,
        }
    }
}

impl Drop for ScratchPostgres {
    fn drop(&mut self) {
        // Best effort, and never a panic in Drop. The store's pool may still
        // hold a connection while it winds down, so refuse new connections,
        // terminate the open ones, then drop, with a short retry.
        let Ok(mut conn) = PgConnection::establish(&self.admin_url) else {
            return;
        };
        let db_name = &self.db_name;
        let _ = diesel::sql_query(format!(
            "UPDATE pg_database SET datallowconn = false WHERE datname = '{db_name}'"
        ))
        .execute(&mut conn);
        for attempt in 0u64..20 {
            let _ = diesel::sql_query(format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = '{db_name}' AND pid <> pg_backend_pid()"
            ))
            .execute(&mut conn);
            match diesel::sql_query(format!("DROP DATABASE IF EXISTS {db_name}")).execute(&mut conn)
            {
                Ok(_) => return,
                Err(e) if e.to_string().contains("being accessed by other users") => {
                    std::thread::sleep(std::time::Duration::from_millis(25 * (attempt + 1)));
                }
                Err(_) => return,
            }
        }
    }
}

/// `postgres://…/<db>[?query]` with the database part replaced.
fn with_database(url: &str, db_name: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    let rebuilt = match base.rsplit_once('/') {
        Some((prefix, _db)) => format!("{prefix}/{db_name}"),
        None => format!("{base}/{db_name}"),
    };
    match query {
        Some(q) => format!("{rebuilt}?{q}"),
        None => rebuilt,
    }
}

/// Migration round-trip (up → down → up) leaving a clean, empty schema.
async fn migrate_clean(store: &Store, label: &str) {
    store.run_migrations().await.unwrap();
    let reverted = store.revert_migrations().await.unwrap();
    assert!(reverted >= 1, "{label}: revert should undo >= 1 migration");
    let reapplied = store.run_migrations().await.unwrap();
    assert_eq!(
        reapplied, reverted,
        "{label}: re-applying should match the reverted count"
    );
}

/// The behavioral contract `DomainStateRepo` must satisfy on every backend.
async fn assert_domain_state_contract(store: &Store, label: &str) {
    assert!(
        store.list().await.unwrap().is_empty(),
        "{label}: starts empty"
    );

    let mut movies = DomainState::new("movies");
    movies.settings = serde_json::json!({ "root": "/movies", "quality": 1080 });
    store.upsert(&movies).await.unwrap();
    assert_eq!(
        store.get("movies").await.unwrap(),
        Some(movies.clone()),
        "{label}: round-trips settings JSON"
    );

    assert_eq!(store.get("music").await.unwrap(), None, "{label}: missing");

    let enabled = store.set_enabled("movies", true).await.unwrap();
    assert!(enabled.enabled, "{label}: enabled flag set");
    assert!(enabled.enabled_at.is_some(), "{label}: enabled_at stamped");
    assert_eq!(enabled.settings, movies.settings, "{label}: settings kept");

    // Creating-on-enable for an absent domain.
    store.set_enabled("books", true).await.unwrap();

    let all = store.list().await.unwrap();
    assert_eq!(all.len(), 2, "{label}: two domains");
    assert_eq!(all[0].name, "books", "{label}: ordered by name");
    assert_eq!(all[1].name, "movies");

    let disabled = store.set_enabled("movies", false).await.unwrap();
    assert!(!disabled.enabled, "{label}: disabled");
    assert!(disabled.enabled_at.is_none(), "{label}: enabled_at cleared");
}

/// The behavioral contract `ConfigRepo` must satisfy on every backend
/// (SKADI-T-0099).
async fn assert_config_contract(store: &Store, label: &str) {
    assert!(
        store.list_config().await.unwrap().is_empty(),
        "{label}: config starts empty"
    );
    assert_eq!(
        store.get_config("mode").await.unwrap(),
        None,
        "{label}: missing key is None"
    );

    // Insert (source=env).
    let e = store
        .set_config("mode", "testing", ConfigSource::Env)
        .await
        .unwrap();
    assert_eq!(e.key, "mode");
    assert_eq!(e.value, "testing");
    assert_eq!(e.source, ConfigSource::Env);
    let fp1 = store.config_fingerprint().await.unwrap();

    // Fingerprint is stable across a re-read (no write).
    assert_eq!(
        store.config_fingerprint().await.unwrap(),
        fp1,
        "{label}: fingerprint stable without a write"
    );

    // Upsert same key (source=runtime) overwrites value + source and bumps fp.
    let e2 = store
        .set_config("mode", "production", ConfigSource::Runtime)
        .await
        .unwrap();
    assert_eq!(e2.value, "production");
    assert_eq!(e2.source, ConfigSource::Runtime);
    assert_eq!(
        store.list_config().await.unwrap().len(),
        1,
        "{label}: upsert, not insert"
    );
    assert_ne!(
        store.config_fingerprint().await.unwrap(),
        fp1,
        "{label}: fingerprint changes on a value write"
    );

    // A second key; list is ordered by key.
    store
        .set_config("bind_addr", "0.0.0.0:9000", ConfigSource::Env)
        .await
        .unwrap();
    let all = store.list_config().await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
        vec!["bind_addr", "mode"],
        "{label}: list ordered by key"
    );

    // Delete.
    assert!(
        store.delete_config("mode").await.unwrap(),
        "{label}: deleted"
    );
    assert!(
        !store.delete_config("mode").await.unwrap(),
        "{label}: second delete is a no-op"
    );
    assert_eq!(store.get_config("mode").await.unwrap(), None);
}

fn t(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap() + Duration::minutes(minute)
}

fn stat(kind: &str, path: &str, size_bytes: i64, links: i64) -> LibraryFileStat {
    LibraryFileStat {
        kind: kind.into(),
        acquirable_ref: format!("ref-{path}"),
        path: path.into(),
        dev: 64,
        ino: path.len() as i64,
        size_bytes,
        disk_bytes: size_bytes,
        links,
        mtime: t(0),
    }
}

const GB: i64 = 1_000_000_000;

/// The behavioral contract of the library storage tables on every backend
/// (SKADI-T-0772).
async fn assert_library_files_contract(store: &Store, label: &str) {
    // A new file: a row, nothing measured.
    let a = store
        .record_library_file_stat(&stat("movie", "/lib/movie/a.mkv", 10 * GB, 1), t(1))
        .await
        .unwrap();
    assert_eq!(a.size_bytes, 10 * GB, "{label}");
    assert_eq!((a.pieces, a.pieces_at, a.checksum_at), (None, None, None));
    assert_eq!(a.stat_at, t(1), "{label}: timestamps round-trip");
    assert_eq!(a.mtime, t(0), "{label}");

    // The same facts again: the same row.
    let again = store
        .record_library_file_stat(&stat("movie", "/lib/movie/a.mkv", 10 * GB, 1), t(2))
        .await
        .unwrap();
    assert_eq!(again.id, a.id, "{label}: the path is the key");
    assert_eq!(again.stat_at, t(2), "{label}: stat_at moves");

    // Pieces and a checksum arrive.
    assert!(
        store
            .record_library_file_pieces(&a.id, 5000, t(3))
            .await
            .unwrap()
    );
    assert!(
        store
            .record_library_file_checksum(&a.id, "abc", t(3))
            .await
            .unwrap()
    );
    assert!(
        store
            .record_library_file_pieces(&a.id, 5000, t(4))
            .await
            .unwrap()
    );
    assert!(
        !store
            .record_library_file_pieces("no-such-id", 1, t(4))
            .await
            .unwrap(),
        "{label}: unknown file"
    );

    // Only the link count changes: the measurements stay current, because
    // the content did not change.
    let linked = store
        .record_library_file_stat(&stat("movie", "/lib/movie/a.mkv", 10 * GB, 2), t(5))
        .await
        .unwrap();
    assert_eq!(
        linked.pieces_at,
        Some(t(4)),
        "{label}: pieces still current"
    );
    assert_eq!(linked.checksum_at, Some(t(3)), "{label}");
    assert_eq!(linked.links, 2, "{label}: the row holds the new link count");

    // The size changes: both measurements are queued again with the last
    // known values kept.
    let grown = store
        .record_library_file_stat(&stat("movie", "/lib/movie/a.mkv", 12 * GB, 2), t(6))
        .await
        .unwrap();
    assert_eq!(
        (grown.pieces, grown.pieces_at),
        (Some(5000), None),
        "{label}"
    );
    assert_eq!(
        (grown.checksum.as_deref(), grown.checksum_at),
        (Some("abc"), None),
        "{label}"
    );

    // An mtime finer than a microsecond does not read back as a change.
    let mut fine = stat("movie", "/lib/movie/a.mkv", 12 * GB, 2);
    fine.mtime = t(0) + Duration::nanoseconds(1_234_567);
    store.record_library_file_stat(&fine, t(6)).await.unwrap();
    store
        .record_library_file_checksum(&a.id, "abc", t(6))
        .await
        .unwrap();
    let same = store.record_library_file_stat(&fine, t(6)).await.unwrap();
    assert_eq!(
        same.checksum_at,
        Some(t(6)),
        "{label}: the same mtime again is not a change"
    );
    let reset = stat("movie", "/lib/movie/a.mkv", 12 * GB, 2);
    store.record_library_file_stat(&reset, t(6)).await.unwrap();

    // Gone, then found: gone_at is set once, and cleared by the next stat.
    assert!(store.mark_library_file_gone(&a.id, t(7)).await.unwrap());
    assert!(store.mark_library_file_gone(&a.id, t(8)).await.unwrap());
    let gone = store
        .library_file_by_path("/lib/movie/a.mkv")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(gone.gone_at, Some(t(7)), "{label}: the first time is kept");
    assert!(
        !store
            .mark_library_file_gone("no-such-id", t(8))
            .await
            .unwrap(),
        "{label}"
    );
    let back = store
        .record_library_file_stat(&stat("movie", "/lib/movie/a.mkv", 12 * GB, 2), t(9))
        .await
        .unwrap();
    assert_eq!(back.gone_at, None, "{label}: found again");

    // Orphans: first_seen is kept, a file row's path is refused, and a stat of
    // the path claims the orphan.
    let o = "/lib/tv/Show/extra.mkv";
    assert!(
        store
            .record_library_orphan(o, 3 * GB, t(0), t(10))
            .await
            .unwrap()
    );
    assert!(
        store
            .record_library_orphan(o, 3 * GB, t(0), t(11))
            .await
            .unwrap()
    );
    assert!(
        store
            .record_library_orphan("/lib/tv/small.nfo", 10, t(0), t(11))
            .await
            .unwrap()
    );
    assert!(
        !store
            .record_library_orphan("/lib/movie/a.mkv", 12 * GB, t(0), t(11))
            .await
            .unwrap(),
        "{label}: a path a record holds is not an orphan"
    );
    let orphans = store.list_library_orphans(10, 0).await.unwrap();
    assert_eq!(orphans.len(), 2, "{label}");
    assert_eq!(orphans[0].path, o, "{label}: largest first");
    assert_eq!(
        (orphans[0].first_seen, orphans[0].last_seen),
        (t(10), t(11)),
        "{label}: first_seen kept, last_seen moved"
    );
    assert_eq!(
        store.list_library_orphans(10, 1).await.unwrap().len(),
        1,
        "{label}: offset"
    );
    let claimed = store
        .record_library_file_stat(&stat("series", o, 3 * GB, 1), t(12))
        .await
        .unwrap();
    let orphans = store.list_library_orphans(10, 0).await.unwrap();
    assert_eq!(
        orphans.iter().map(|o| o.path.as_str()).collect::<Vec<_>>(),
        vec!["/lib/tv/small.nfo"],
        "{label}: a claimed path leaves the orphans"
    );
    assert_eq!(
        store.prune_library_orphans("/lib/t", t(12)).await.unwrap(),
        0,
        "{label}: /lib/t is not a parent folder of /lib/tv"
    );
    assert_eq!(
        store
            .prune_library_orphans("/lib/movie", t(12))
            .await
            .unwrap(),
        0,
        "{label}: another folder's orphans stay"
    );
    assert_eq!(
        store.prune_library_orphans("/lib/tv", t(12)).await.unwrap(),
        1,
        "{label}: not seen since the pass began"
    );
    assert!(store.list_library_orphans(10, 0).await.unwrap().is_empty());

    // More files for the queries. Pieces per GB: b 500, a 5000/12, c 100,
    // d equal to c. e is measured and gone; f has no size.
    let mut ids = std::collections::HashMap::new();
    for (path, kind, size, pieces) in [
        ("/lib/movie/b.mkv", "movie", 2 * GB, Some(1000)),
        ("/lib/tv/c.mkv", "series", 10 * GB, Some(1000)),
        ("/lib/tv/d.mkv", "series", 20 * GB, Some(2000)),
        ("/lib/tv/e.mkv", "series", GB, Some(900_000)),
        ("/lib/book/f.m4b", "audiobook", 0, Some(5)),
        ("/lib/book/g.m4b", "audiobook", GB, None),
    ] {
        let f = store
            .record_library_file_stat(&stat(kind, path, size, 1), t(20))
            .await
            .unwrap();
        if let Some(p) = pieces {
            store
                .record_library_file_pieces(&f.id, p, t(21))
                .await
                .unwrap();
        }
        ids.insert(path, f.id);
    }
    store
        .mark_library_file_gone(&ids["/lib/tv/e.mkv"], t(22))
        .await
        .unwrap();
    store
        .record_library_file_pieces(&a.id, 5000, t(23))
        .await
        .unwrap();

    let worst = store.worst_library_files(None, 10).await.unwrap();
    assert_eq!(
        worst.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec![
            "/lib/movie/b.mkv",
            "/lib/movie/a.mkv",
            "/lib/tv/c.mkv",
            "/lib/tv/d.mkv"
        ],
        "{label}: worst pieces per GB first, ties by path; gone, unmeasured and empty left out"
    );
    let worst = store.worst_library_files(Some("series"), 1).await.unwrap();
    assert_eq!(
        worst.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec!["/lib/tv/c.mkv"],
        "{label}: kind filter and limit"
    );

    let totals = store.library_totals_by_kind().await.unwrap();
    assert_eq!(
        totals.iter().map(|k| k.kind.as_str()).collect::<Vec<_>>(),
        vec!["audiobook", "movie", "series"],
        "{label}: kind order"
    );
    let movie = &totals[1];
    assert_eq!(
        (movie.files, movie.size_bytes, movie.linked, movie.gone),
        (2, 14 * GB, 1, 0),
        "{label}"
    );
    assert_eq!(
        (movie.measured, movie.measured_bytes, movie.pieces),
        (2, 14 * GB, 6000),
        "{label}"
    );
    let series = &totals[2];
    // c, d and the claimed orphan are on disk; e is gone and counts only there.
    assert_eq!(
        (series.files, series.size_bytes, series.gone),
        (3, 33 * GB, 1),
        "{label}"
    );
    assert_eq!(
        (series.measured, series.measured_bytes, series.pieces),
        (2, 30 * GB, 3000),
        "{label}: a gone file's pieces are not counted"
    );
    assert_eq!(
        (totals[0].files, totals[0].measured, totals[0].checksummed),
        (2, 1, 0),
        "{label}"
    );

    // The queues. Pieces: the claimed orphan (stat at 12), then g (20); the
    // gone file is not asked for. Checksum: nothing has a current one.
    let waiting = store.library_files_awaiting_pieces(10).await.unwrap();
    assert_eq!(
        waiting.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec![o, "/lib/book/g.m4b"],
        "{label}: unmeasured files, longest unread first"
    );
    assert_eq!(claimed.pieces_at, None);
    let waiting = store.library_files_awaiting_checksum(3).await.unwrap();
    assert_eq!(
        waiting.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec!["/lib/movie/a.mkv", o, "/lib/book/f.m4b"],
        "{label}: checksum queue, limit 3"
    );
    let oldest = store.library_files_oldest_pieces(2).await.unwrap();
    assert_eq!(
        oldest.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec!["/lib/book/f.m4b", "/lib/movie/b.mkv"],
        "{label}: oldest measurement first, ties by path"
    );

    // The paged file list. On disk: a 12 GB, b 2, c 10, d 20, extra 3, f 0,
    // g 1; e (1 GB) is gone.
    use skadi_store::{LibraryFileQuery, LibraryFileSort};
    let (page, total) = store
        .list_library_files(&LibraryFileQuery {
            limit: 3,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(total, 8, "{label}: every row, gone ones too");
    assert_eq!(
        page.iter().map(|f| f.size_bytes / GB).collect::<Vec<_>>(),
        vec![20, 12, 10],
        "{label}: largest first by default"
    );
    let (next, _) = store
        .list_library_files(&LibraryFileQuery {
            limit: 3,
            offset: 3,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        next.iter().map(|f| f.size_bytes / GB).collect::<Vec<_>>(),
        vec![3, 2, 1],
        "{label}: the next page"
    );
    let ones: Vec<String> = [&next[2].id]
        .into_iter()
        .cloned()
        .chain(
            store
                .list_library_files(&LibraryFileQuery {
                    limit: 1,
                    offset: 6,
                    ..Default::default()
                })
                .await
                .unwrap()
                .0
                .into_iter()
                .map(|f| f.id),
        )
        .collect();
    assert_ne!(
        ones[0], ones[1],
        "{label}: equal sizes do not repeat across pages"
    );
    let (gone, total) = store
        .list_library_files(&LibraryFileQuery {
            gone: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((gone.len(), total), (1, 1), "{label}: only the gone file");
    assert_eq!(gone[0].path, "/lib/tv/e.mkv", "{label}");
    let (small, total) = store
        .list_library_files(&LibraryFileQuery {
            kind: Some("series".into()),
            gone: Some(false),
            sort: LibraryFileSort::Size,
            descending: false,
            limit: 1,
            offset: 0,
        })
        .await
        .unwrap();
    assert_eq!(total, 3, "{label}: series on disk");
    assert_eq!(small[0].path, o, "{label}: smallest first");
    let (linked, _) = store
        .list_library_files(&LibraryFileQuery {
            sort: LibraryFileSort::Links,
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        linked[0].path, "/lib/movie/a.mkv",
        "{label}: most links first"
    );

    assert_eq!(
        store.library_last_stat_at("series").await.unwrap(),
        Some(t(20)),
        "{label}: the newest stat of the kind"
    );
    assert_eq!(store.library_last_stat_at("music").await.unwrap(), None);
    assert_eq!(
        store.library_orphan_totals().await.unwrap(),
        (0, 0),
        "{label}: no orphans left"
    );
    store
        .record_library_orphan("/lib/x/one.mkv", 5, t(0), t(30))
        .await
        .unwrap();
    store
        .record_library_orphan("/lib/x/two.mkv", 7, t(0), t(30))
        .await
        .unwrap();
    assert_eq!(
        store.library_orphan_totals().await.unwrap(),
        (2, 12),
        "{label}: orphans and their bytes"
    );

    // Rows of one kind, and the removal of a row with its history.
    let series = store.library_files_of_kind("series").await.unwrap();
    assert_eq!(
        series.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec![o, "/lib/tv/c.mkv", "/lib/tv/d.mkv", "/lib/tv/e.mkv"],
        "{label}: every row of the kind, gone ones too, by path"
    );
    let c = &ids["/lib/tv/c.mkv"];
    assert!(store.delete_library_file(c).await.unwrap());
    assert!(!store.delete_library_file(c).await.unwrap(), "{label}");
    assert_eq!(
        store.library_file_by_path("/lib/tv/c.mkv").await.unwrap(),
        None
    );
}

/// The behavioral contract of the probe state on every backend (SKADI-T-0772).
async fn assert_storage_probe_contract(store: &Store, label: &str) {
    assert_eq!(
        store.storage_probe_status("pieces").await.unwrap(),
        None,
        "{label}: a probe that never failed has no row"
    );
    assert!(
        !store
            .clear_storage_probe("pieces", "robin", t(0))
            .await
            .unwrap(),
        "{label}: nothing to clear"
    );

    store
        .fail_storage_probe("pieces", "filefrag: not found", t(1))
        .await
        .unwrap();
    let s = store.storage_probe_status("pieces").await.unwrap().unwrap();
    assert_eq!(s.state, ProbeState::Failed, "{label}");
    assert_eq!(s.failed_at, Some(t(1)), "{label}");
    assert_eq!(s.reason.as_deref(), Some("filefrag: not found"), "{label}");

    assert!(
        store
            .clear_storage_probe("pieces", "robin", t(2))
            .await
            .unwrap()
    );
    let s = store.storage_probe_status("pieces").await.unwrap().unwrap();
    assert_eq!(s.state, ProbeState::On, "{label}: cleared, may run");
    assert_eq!(
        (s.cleared_at, s.cleared_by.as_deref()),
        (Some(t(2)), Some("robin")),
        "{label}"
    );
    assert_eq!(
        s.failed_at,
        Some(t(1)),
        "{label}: the failure stays on record"
    );
    assert!(
        !store
            .clear_storage_probe("pieces", "sam", t(3))
            .await
            .unwrap(),
        "{label}: a second clear writes nothing"
    );

    // A new failure is not cleared by the old clear.
    store
        .fail_storage_probe("pieces", "host key changed", t(4))
        .await
        .unwrap();
    let s = store.storage_probe_status("pieces").await.unwrap().unwrap();
    assert_eq!(s.state, ProbeState::Failed, "{label}");
    assert_eq!((s.cleared_at, s.cleared_by), (None, None), "{label}");
    assert_eq!(s.reason.as_deref(), Some("host key changed"), "{label}");

    // Probes are separate.
    assert_eq!(
        store.storage_probe_status("checksum").await.unwrap(),
        None,
        "{label}: one probe's failure is not another's"
    );
}

/// The record of the library check on every backend (SKADI-T-0792).
async fn assert_library_check_contract(store: &Store, label: &str) {
    let run = |id: &str, kind: &str, at: i64, outcome| LibraryCheckRun {
        id: id.into(),
        kind: kind.into(),
        started_by: "manual".into(),
        started_at: t(at),
        finished_at: t(at + 1),
        outcome,
        reason: (outcome == LibraryCheckOutcome::Refused)
            .then(|| "the library did not answer".into()),
        checked: 100,
        gone: 3,
        unreadable: 1,
        cleared: 2,
    };
    assert!(
        store.last_library_check_runs().await.unwrap().is_empty(),
        "{label}"
    );
    for r in [
        run("r1", "series", 1, LibraryCheckOutcome::Done),
        run("r2", "series", 4, LibraryCheckOutcome::Refused),
        run("r3", "movie", 2, LibraryCheckOutcome::Done),
    ] {
        store.record_library_check_run(&r).await.unwrap();
    }
    let last = store.last_library_check_runs().await.unwrap();
    assert_eq!(
        last,
        vec![
            run("r3", "movie", 2, LibraryCheckOutcome::Done),
            run("r2", "series", 4, LibraryCheckOutcome::Refused),
        ],
        "{label}: the newest run of each kind"
    );

    for (id, at) in [("c1", 1), ("c2", 3)] {
        store
            .record_library_check_change(&LibraryCheckChange {
                id: id.into(),
                run_id: "r1".into(),
                at: t(at),
                kind: "series".into(),
                acquirable_ref: format!("ep-{id}"),
                label: "Show S01E02".into(),
                old_path: "/library/tv/Show/S01E02.mkv".into(),
                old_status: "Imported".into(),
                reason: "file not found on disk".into(),
                unmonitored: id == "c2",
            })
            .await
            .unwrap();
    }
    let (rows, total) = store.list_library_check_changes(10, 0).await.unwrap();
    assert_eq!(total, 2, "{label}");
    assert_eq!(
        rows.iter()
            .map(|c| (c.id.as_str(), c.unmonitored))
            .collect::<Vec<_>>(),
        vec![("c2", true), ("c1", false)],
        "{label}: newest first"
    );
}

/// The download queue per media type (SKADI-T-0787): each queue is claimed on
/// its own, in priority then age order, with a full queue, an empty queue and
/// mixed rows, and a row with no type in the film queue.
/// A saved stream probe (SKADI-T-0840): the JSON comes back with the same
/// numbers, and only for the file as it was.
async fn assert_stream_probe_contract(store: &Store, label: &str) {
    let key = |size_bytes, mtime_ms| StreamProbeKey {
        path: "/library/film.mkv".into(),
        size_bytes,
        mtime_ms,
    };
    let old = serde_json::json!({"duration": 3045.184, "cuts": [0.0, 4.005, 1801.258]});
    let new = serde_json::json!({"duration": 10.5, "cuts": [0.042]});
    let big = 5_000_000_000;
    store.save_stream_probe(&key(big, 1), &old).await.unwrap();
    assert_eq!(
        store.stream_probe(&key(big, 1)).await.unwrap(),
        Some(old),
        "{label}"
    );
    store.save_stream_probe(&key(big, 2), &new).await.unwrap();
    assert_eq!(
        store.stream_probe(&key(big, 1)).await.unwrap(),
        None,
        "{label}"
    );
    assert_eq!(
        store.stream_probe(&key(big, 2)).await.unwrap(),
        Some(new),
        "{label}"
    );
}

async fn assert_download_queue_contract(store: &Store, label: &str) {
    let mut ids = std::collections::HashMap::new();
    for (name, category, priority) in [
        ("tv-a", Some("5000"), 0),
        ("film-a", Some("2000"), 0),
        ("tv-b", Some("5040"), 2),
        ("untyped", None, 0),
        ("tv-c", Some("5000"), 0),
    ] {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: name.into(),
                source: format!("magnet:?{name}"),
                category: category.map(str::to_string),
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        if priority != 0 {
            store
                .set_download_priority(&job.id, priority)
                .await
                .unwrap();
        }
        ids.insert(name, job.id);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let next = |q| async move {
        store
            .claim_next_in("w", q)
            .await
            .unwrap()
            .map(|j| j.acquirable_ref)
    };
    assert_eq!(
        next(MediaQueue::Audiobook).await,
        None,
        "{label}: empty queue"
    );
    assert_eq!(
        next(MediaQueue::Tv).await.as_deref(),
        Some("tv-b"),
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Tv).await.as_deref(),
        Some("tv-a"),
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Movie).await.as_deref(),
        Some("film-a"),
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Movie).await.as_deref(),
        Some("untyped"),
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Movie).await,
        None,
        "{label}: films drained"
    );
    assert_eq!(
        store.count_active_in(MediaQueue::Tv).await.unwrap(),
        2,
        "{label}"
    );
    assert_eq!(
        store.count_active_in(MediaQueue::Movie).await.unwrap(),
        2,
        "{label}"
    );
    let released = store
        .release_active_beyond_in(MediaQueue::Tv, 1)
        .await
        .unwrap();
    assert_eq!(released.len(), 1, "{label}");
    assert_eq!(
        released[0].acquirable_ref, "tv-a",
        "{label}: last in order goes"
    );
    assert_eq!(
        store.count_active_in(MediaQueue::Movie).await.unwrap(),
        2,
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Tv).await.as_deref(),
        Some("tv-a"),
        "{label}"
    );
    assert_eq!(
        next(MediaQueue::Tv).await.as_deref(),
        Some("tv-c"),
        "{label}"
    );
}

/// The set-aside (SKADI-T-0789) on both backends: a set-aside row is not
/// claimed until it is due, and comes back behind the rows already queued.
async fn assert_set_aside_contract(store: &Store, label: &str) {
    let mut ids = Vec::new();
    for name in ["book-dead", "book-b", "book-c"] {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: name.into(),
                source: format!("magnet:?{name}"),
                category: Some("3030".into()),
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        ids.push(job.id);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let first = store
        .claim_next_in("w", MediaQueue::Audiobook)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.acquirable_ref, "book-dead", "{label}");
    // A long wait: not due.
    let out = store
        .set_aside(&ids[0], "No peers.", false, &SetAsidePolicy::default())
        .await
        .unwrap();
    assert!(
        matches!(out, SetAsideOutcome::SetAside { count: 1, .. }),
        "{label}: {out:?}"
    );
    assert!(
        store.return_due_set_asides().await.unwrap().is_empty(),
        "{label}"
    );
    assert_eq!(
        store.count_active_in(MediaQueue::Audiobook).await.unwrap(),
        0,
        "{label}"
    );
    // Due at once: back behind b and c.
    store.resume(&ids[0]).await.unwrap();
    store
        .claim_next_in("w", MediaQueue::Audiobook)
        .await
        .unwrap()
        .unwrap();
    let due = SetAsidePolicy {
        wait_secs: 0,
        ..SetAsidePolicy::default()
    };
    store
        .set_aside(&ids[0], "No peers.", false, &due)
        .await
        .unwrap();
    let back = store.return_due_set_asides().await.unwrap();
    assert_eq!(back.len(), 1, "{label}");
    assert_eq!(back[0].set_aside_count, 2, "{label}");
    let mut order = Vec::new();
    while let Some(j) = store
        .claim_next_in("w", MediaQueue::Audiobook)
        .await
        .unwrap()
    {
        order.push(j.acquirable_ref);
    }
    assert_eq!(order, ["book-b", "book-c", "book-dead"], "{label}");
}

/// A finished download with no import recorded (SKADI-T-0804) on both
/// backends: found by its target until an import outcome is written; a row
/// that finished is never put back in the queue by the cap.
async fn assert_unimported_finished_contract(store: &Store, label: &str) {
    let job = store
        .enqueue(&NewDownloadJob {
            acquirable_ref: "Show.S01E01.unimported".into(),
            source: "magnet:?unimported".into(),
            category: Some("5000".into()),
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    store
        .set_download_target(&job.id, "tv", "ep-unimported")
        .await
        .unwrap();
    while let Some(j) = store.claim_next_in("w", MediaQueue::Tv).await.unwrap() {
        if j.id == job.id {
            break;
        }
    }
    let found = || async {
        store
            .unimported_downloads_for("tv", "ep-unimported")
            .await
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect::<Vec<_>>()
    };
    assert!(found().await.is_empty(), "{label}: still downloading");
    store
        .mark_complete(&job.id, &["/dl/a.mkv".to_string()])
        .await
        .unwrap();
    assert_eq!(found().await, vec![job.id.clone()], "{label}");
    // The cap never re-queues it.
    store
        .release_active_beyond_in(MediaQueue::Tv, 0)
        .await
        .unwrap();
    let row = store.get_download(&job.id).await.unwrap().unwrap();
    assert_eq!(row.status, DownloadJobStatus::Completed, "{label}");
    store
        .set_download_import(&job.id, ImportState::Imported, None)
        .await
        .unwrap();
    assert!(found().await.is_empty(), "{label}: imported");
}

/// The worker's rows (SKADI-T-0806) on both backends: the status filter of
/// `WORKER_HELD` returns every row but the `seeded` and `removed` history.
async fn assert_worker_held_contract(store: &Store, label: &str) {
    let mut ids = std::collections::HashMap::new();
    for name in [
        "queued",
        "completed",
        "seeded",
        "error",
        "remove_req",
        "removed",
    ] {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("Held.{name}"),
                source: format!("magnet:?held-{name}"),
                category: None,
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        ids.insert(name, job.id);
    }
    store.mark_complete(&ids["completed"], &[]).await.unwrap();
    store.mark_complete(&ids["seeded"], &[]).await.unwrap();
    store.mark_seeded(&ids["seeded"]).await.unwrap();
    store.mark_error(&ids["error"], "boom").await.unwrap();
    store
        .request_remove(&ids["remove_req"], false)
        .await
        .unwrap();
    store.request_remove(&ids["removed"], false).await.unwrap();
    store.mark_removed(&ids["removed"]).await.unwrap();

    let before = skadi_store::download_rows_read();
    let rows = store
        .list_downloads_with_status(&DownloadJobStatus::WORKER_HELD)
        .await
        .unwrap();
    assert_eq!(
        skadi_store::download_rows_read() - before,
        rows.len() as u64,
        "{label}: the gauge counts the rows returned"
    );
    let mut got: Vec<&str> = ids
        .iter()
        .filter(|(_, id)| rows.iter().any(|r| &r.id == *id))
        .map(|(name, _)| *name)
        .collect();
    got.sort_unstable();
    assert_eq!(
        got,
        ["completed", "error", "queued", "remove_req"],
        "{label}"
    );
    assert!(
        rows.iter().all(|r| !matches!(
            r.status,
            DownloadJobStatus::Seeded | DownloadJobStatus::Removed
        )),
        "{label}"
    );
}

/// The retention of `removed` rows (SKADI-T-0807) on both backends: a purge
/// deletes the `removed` rows older than the cutoff and nothing else.
async fn assert_removed_retention_contract(store: &Store, label: &str) {
    for name in ["kept", "gone"] {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("Retain.{name}"),
                source: format!("magnet:?retain-{name}"),
                category: None,
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        if name == "gone" {
            store.request_remove(&job.id, false).await.unwrap();
            store.mark_removed(&job.id).await.unwrap();
        }
    }
    let removed = |rows: &[skadi_store::DownloadJob]| {
        rows.iter()
            .filter(|r| r.status == DownloadJobStatus::Removed)
            .count()
    };
    let before = store.list_downloads().await.unwrap();
    assert!(removed(&before) >= 1, "{label}: a removed row to purge");

    // A cutoff in the past keeps the rows just removed.
    let past = Utc::now() - Duration::days(1);
    assert_eq!(
        store.purge_removed_downloads_before(past).await.unwrap(),
        0,
        "{label}: nothing older than a day"
    );

    let future = Utc::now() + Duration::minutes(1);
    assert_eq!(
        store.purge_removed_downloads_before(future).await.unwrap(),
        removed(&before),
        "{label}: every removed row goes"
    );
    let after = store.list_downloads().await.unwrap();
    assert_eq!(removed(&after), 0, "{label}");
    assert_eq!(
        after.len(),
        before.len() - removed(&before),
        "{label}: the other rows stay"
    );
    assert!(
        after.iter().any(|r| r.acquirable_ref == "Retain.kept"),
        "{label}"
    );
}

#[derive(diesel::QueryableByName)]
struct PlanLine {
    #[diesel(sql_type = diesel::sql_types::Text, column_name = "QUERY PLAN")]
    line: String,
}

/// `EXPLAIN` of `sql` on Postgres, one string.
fn pg_plan(conn: &mut PgConnection, sql: &str) -> String {
    diesel::sql_query(format!("EXPLAIN {sql}"))
        .load::<PlanLine>(conn)
        .expect("explain")
        .into_iter()
        .map(|l| l.line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The Postgres planner uses the indexes of SKADI-T-0807 for the worker's
/// status read and the per-item lookups, on a table shaped like the live one:
/// many `removed` rows, few live ones. The SQL has the shape the store's
/// queries send (`list_downloads_with_status(WORKER_HELD)`,
/// `live_download_for`, `unimported_downloads_for`); the planner settings are
/// the defaults (no `enable_seqscan = off`).
fn assert_download_indexes_used_on_postgres(url: &str) {
    let mut conn = PgConnection::establish(url).expect("connect");
    diesel::sql_query(
        "INSERT INTO downloads (id, acquirable_ref, source, status, progress_bytes, \
         total_bytes, files, delete_data, created_at, updated_at, target_kind, target_ref) \
         SELECT 'bulk-' || g, 'Bulk.' || g, 'magnet:?bulk-' || g, \
         CASE WHEN g % 50 = 0 THEN 'seeded' ELSE 'removed' END, 0, 0, '[]'::jsonb, false, \
         now() - g * interval '1 minute', now() - g * interval '1 minute', \
         CASE g % 3 WHEN 0 THEN 'movie' WHEN 1 THEN 'tv' ELSE 'audiobook' END, \
         'item-' || (g % 5000) \
         FROM generate_series(1, 20000) AS g",
    )
    .execute(&mut conn)
    .expect("bulk insert");
    diesel::sql_query("ANALYZE downloads")
        .execute(&mut conn)
        .expect("analyze");

    let held = DownloadJobStatus::WORKER_HELD
        .iter()
        .map(|s| format!("'{}'", s.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let worker = pg_plan(
        &mut conn,
        &format!(
            "SELECT * FROM downloads WHERE status IN ({held}) \
             ORDER BY created_at DESC, id ASC"
        ),
    );
    assert!(
        worker.contains("downloads_status_idx"),
        "the worker's status read uses downloads_status_idx:\n{worker}"
    );

    let live = DownloadJobStatus::ALL
        .iter()
        .filter(|s| s.is_live())
        .map(|s| format!("'{}'", s.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let per_item = pg_plan(
        &mut conn,
        &format!(
            "SELECT * FROM downloads WHERE target_kind = 'tv' AND target_ref = 'item-7' \
             AND status IN ({live}) ORDER BY created_at DESC, id ASC LIMIT 1"
        ),
    );
    assert!(
        per_item.contains("downloads_target_idx"),
        "the per-item lookup uses downloads_target_idx:\n{per_item}"
    );

    let unimported = pg_plan(
        &mut conn,
        "SELECT * FROM downloads WHERE target_kind = 'tv' AND target_ref = 'item-7' \
         AND status IN ('completed', 'seeded') AND import_state IS NULL \
         ORDER BY created_at DESC, id ASC",
    );
    assert!(
        unimported.contains("downloads_target_idx"),
        "the unimported lookup uses downloads_target_idx:\n{unimported}"
    );
}

#[tokio::test]
async fn backends_behave_identically() {
    let backends = backends();
    for (label, url) in &backends.list {
        let store = Store::connect(url).expect("connect");
        // up/down/up leaves an empty schema, which the repo contract then assumes.
        migrate_clean(&store, label).await;
        assert_domain_state_contract(&store, label).await;
        assert_config_contract(&store, label).await;
        assert_library_files_contract(&store, label).await;
        assert_storage_probe_contract(&store, label).await;
        assert_library_check_contract(&store, label).await;
        assert_stream_probe_contract(&store, label).await;
        assert_download_queue_contract(&store, label).await;
        assert_set_aside_contract(&store, label).await;
        assert_unimported_finished_contract(&store, label).await;
        assert_worker_held_contract(&store, label).await;
        assert_removed_retention_contract(&store, label).await;
        if *label == "postgres" {
            assert_download_indexes_used_on_postgres(url);
        }
    }
}
