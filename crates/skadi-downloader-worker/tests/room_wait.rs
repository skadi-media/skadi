//! Downloads waiting for buffer room over a long download history, offline
//! (SKADI-T-0806).
//!
//! The live worker read every download row, history and all, once per tick
//! for each download that waited for room, and again in its main loop. With
//! 11,754 rows (10,476 `removed`) its loop stalled for minutes, its heartbeat
//! went stale and leases lapsed.
//!
//! Here 10,000 `removed` rows sit in the table, one download holds the film
//! share of the buffer and 10 more wait for room. Over the window the worker
//! must read fewer rows than one full read of the table, keep its heartbeat
//! fresh and keep every lease. The test is alone in its binary: it reads the
//! store's process-wide row gauge.
//!
//! The torrents have no peer (DHT off, no trackers, no data on disk), so the
//! admitted one never finishes and the others wait for the whole window.

use std::path::{Path, PathBuf};
use std::time::Duration;

use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{CreateTorrentOptions, create_torrent};
use skadi_downloader_worker::{Buffer, Config, SeedPolicy, run};
use skadi_store::{
    ConfigRepo, ConfigSource, DownloadJob, DownloadJobRepo, DownloadJobStatus, NewDownloadJob,
    Store, WorkerStatusRepo,
};

const HISTORY: usize = 10_000;
const WAITING: usize = 10;
/// The daemon shows the worker offline past this heartbeat age.
const HEARTBEAT_LIMIT: Duration = Duration::from_secs(45);
const WINDOW: Duration = Duration::from_secs(30);

async fn torrent(dir: &Path, name: &str, salt: u8) -> PathBuf {
    let src_dir = dir.join("src").join(name);
    std::fs::create_dir_all(&src_dir).unwrap();
    let payload: Vec<u8> = (0..200_000u32).map(|i| ((i % 251) as u8) ^ salt).collect();
    let src = src_dir.join("episode.mkv");
    std::fs::write(&src, &payload).unwrap();
    let t = create_torrent(
        &src,
        CreateTorrentOptions {
            name: Some(name),
            trackers: Vec::new(),
            piece_length: Some(16384),
        },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let path = dir.join(format!("{name}.torrent"));
    std::fs::write(&path, t.as_bytes().unwrap()).unwrap();
    // No copy of the data anywhere the worker looks: it can never finish.
    std::fs::remove_dir_all(&src_dir).unwrap();
    path
}

fn config(base: &Path, buffer: &Path, lease_secs: i64) -> Config {
    // SAFETY: the only test in this binary.
    unsafe { std::env::set_var("SKADI_WORKER_DISABLE_DHT", "1") };
    Config {
        download_dir: base.join("lib/complete"),
        state_dir: base.join("lib/.rqbit-session"),
        buffer_dir: Some(buffer.to_path_buf()),
        buffer_limits: skadi_downloader_worker::buffer::Limits::none(),
        port_range: 27971..27972,
        database_url: format!("sqlite://{}", base.join("worker.db").display()),
        worker_id: "room-wait-test".into(),
        poll_interval: Duration::from_millis(300),
        tick_interval: Duration::from_millis(300),
        room_check_interval: Duration::from_secs(10),
        watch_dir: None,
        migrate: true,
        seed_policy: SeedPolicy::unlimited(),
        down_limit_bps: None,
        up_limit_bps: None,
        slots: skadi_downloader_worker::DownloadSlots::default(),
        stall_timeout_secs: None,
        metadata_timeout_secs: None,
        set_aside: skadi_store::SetAsidePolicy::default(),
        lease_secs,
        extra_trackers: Vec::new(),
    }
}

/// `count` finished-and-removed rows, as a long-running install gathers.
async fn removed_history(store: &Store, count: usize) {
    for i in 0..count {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("Old Show S01E{i:05}"),
                source: format!("magnet:?xt=urn:btih:{i:040x}"),
                category: None,
                incomplete_dir: None,
                complete_dir: None,
            })
            .await
            .unwrap();
        store.mark_removed(&job.id).await.unwrap();
    }
}

async fn rows_of(store: &Store, ids: &[String]) -> Vec<DownloadJob> {
    let mut out = Vec::new();
    for id in ids {
        out.push(store.get_download(id).await.unwrap().unwrap());
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_downloads_do_not_read_the_history_and_keep_their_leases() {
    let base = skadi_core::unique_temp_path("room-wait");
    let buffer_dir = base.join("buffer");
    let incomplete = base.join("lib/incomplete");
    std::fs::create_dir_all(&incomplete).unwrap();
    let lease_secs = 30;
    let cfg = config(&base, &buffer_dir, lease_secs);

    let store = Store::connect(&cfg.database_url).unwrap();
    store.run_migrations().await.unwrap();
    removed_history(&store, HISTORY).await;
    // Room for one 200 KB film in its share, not two; slots for all of them.
    for (k, v) in [
        ("worker.buffer_share_movie_gb", "0.0003"),
        ("worker.slots_movie", "20"),
    ] {
        store.set_config(k, v, ConfigSource::Env).await.unwrap();
    }

    let mut torrents = Vec::new();
    for n in 0..=WAITING {
        torrents.push(torrent(&base, &format!("Film {n}"), n as u8).await);
    }
    let agent = tokio::spawn(run(cfg.clone()));
    let mut ids = Vec::new();
    for (n, t) in torrents.iter().enumerate() {
        let job = store
            .enqueue(&NewDownloadJob {
                acquirable_ref: format!("Film {n}"),
                source: t.to_string_lossy().into_owned(),
                category: None,
                incomplete_dir: Some(incomplete.to_string_lossy().into_owned()),
                complete_dir: Some(base.join("lib/complete").to_string_lossy().into_owned()),
            })
            .await
            .unwrap();
        ids.push(job.id);
    }

    // One admitted, ten waiting: every row claimed, with its hash and size.
    let buffer = Buffer::new(&buffer_dir, base.join("lib/complete"));
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let rows = rows_of(&store, &ids).await;
        let admitted = ids.iter().filter(|id| buffer.is_admitted(id)).count();
        let ready = rows
            .iter()
            .all(|r| r.status == DownloadJobStatus::Downloading && r.info_hash.is_some());
        if ready && admitted == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "not 1 admitted and {WAITING} waiting: {admitted} admitted, {:?}",
            rows.iter().map(|r| r.status).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Let the start-up reads (session reconcile, buffer status) pass.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let read_before = skadi_store::download_rows_read();
    let start = std::time::Instant::now();
    let mut worst_heartbeat = Duration::ZERO;
    while start.elapsed() < WINDOW {
        let seen = store
            .latest_worker_status()
            .await
            .unwrap()
            .expect("the worker heartbeats");
        let age = (chrono::Utc::now() - seen.last_seen_at)
            .to_std()
            .unwrap_or_default();
        worst_heartbeat = worst_heartbeat.max(age);
        let now = chrono::Utc::now();
        for r in rows_of(&store, &ids).await {
            assert_eq!(r.status, DownloadJobStatus::Downloading, "{}", r.id);
            assert_eq!(r.worker_id.as_deref(), Some("room-wait-test"), "{}", r.id);
            let lease = r.lease_expires_at.expect("a lease");
            assert!(lease > now, "{}: lease lapsed at {lease}", r.id);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let read = skadi_store::download_rows_read() - read_before;
    let admitted = ids.iter().filter(|id| buffer.is_admitted(id)).count();

    agent.abort();
    let _ = std::fs::remove_dir_all(&base);

    assert_eq!(admitted, 1, "the others still wait for room");
    assert!(
        worst_heartbeat < HEARTBEAT_LIMIT,
        "worker heartbeat {worst_heartbeat:?} old"
    );
    // One read of the whole table is over 10,000 rows. The worker's rows are
    // the 11 films; reading them at each room check and main-loop pass stays
    // far under that.
    assert!(
        read < HISTORY as u64,
        "the worker read {read} rows in {WINDOW:?}: it reads the history"
    );
}
