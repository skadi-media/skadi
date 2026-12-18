//! Names too long for the file system (SKADI-T-0803), offline.
//!
//! APFS, ext4 and btrfs cap one name at 255 bytes. A torrent with a longer
//! name failed the add with "File name too long (os error 36)". Each torrent
//! here is built in the test from local bytes; DHT is off and the torrents
//! have no trackers, so nothing reaches the network.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use librqbit::api::{Api, TorrentIdOrHash};
use librqbit::spawn_utils::BlockingSpawner;
use librqbit::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, SessionOptions,
    SessionPersistenceConfig, create_torrent,
};
use skadi_downloader_worker::fit_names::{NAME_MAX_BYTES, fit_paths, storage_factory};
use skadi_downloader_worker::{Config, SeedPolicy, collect_files, run};
use skadi_store::{DownloadJob, DownloadJobRepo, DownloadJobStatus, NewDownloadJob, Store};

const REF: &str = "Some Audiobook";
const PIECE: u32 = 16384;

fn payload(len: usize, salt: u8) -> Vec<u8> {
    (0..len).map(|i| ((i % 251) as u8) ^ salt).collect()
}

/// The piece hashes of `bytes`, from a torrent librqbit makes of them.
async fn pieces_of(dir: &Path, bytes: &[u8]) -> Vec<u8> {
    let src = dir.join("pieces-src.bin");
    std::fs::write(&src, bytes).unwrap();
    let t = create_torrent(
        &src,
        CreateTorrentOptions {
            name: None,
            trackers: Vec::new(),
            piece_length: Some(PIECE),
        },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    std::fs::remove_file(&src).unwrap();
    t.as_info().info.data.pieces.as_ref().to_vec()
}

fn bstr(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(format!("{}:", s.len()).as_bytes());
    out.extend_from_slice(s);
}

fn bint(out: &mut Vec<u8>, i: u64) {
    out.extend_from_slice(format!("i{i}e").as_bytes());
}

/// A multi-file `.torrent` with the given file paths and contents, any length
/// of name (a file on disk could not be named this way to make one).
async fn multi_file_torrent(dir: &Path, name: &str, files: &[(Vec<String>, Vec<u8>)]) -> Vec<u8> {
    let all: Vec<u8> = files.iter().flat_map(|(_, b)| b.clone()).collect();
    let pieces = pieces_of(dir, &all).await;
    let mut info = b"d".to_vec();
    bstr(&mut info, b"files");
    info.push(b'l');
    for (path, bytes) in files {
        info.push(b'd');
        bstr(&mut info, b"length");
        bint(&mut info, bytes.len() as u64);
        bstr(&mut info, b"path");
        info.push(b'l');
        for c in path {
            bstr(&mut info, c.as_bytes());
        }
        info.extend_from_slice(b"ee");
    }
    info.push(b'e');
    bstr(&mut info, b"name");
    bstr(&mut info, name.as_bytes());
    bstr(&mut info, b"piece length");
    bint(&mut info, u64::from(PIECE));
    bstr(&mut info, b"pieces");
    bstr(&mut info, &pieces);
    info.push(b'e');
    let mut t = b"d".to_vec();
    bstr(&mut t, b"info");
    t.extend_from_slice(&info);
    t.push(b'e');
    t
}

async fn session(state: &Path, with_fix: bool) -> Arc<Api> {
    let opts = SessionOptions {
        dht: None,
        disable_trackers: true,
        disable_local_service_discovery: true,
        listen: None,
        persistence: Some(SessionPersistenceConfig::Json {
            folder: Some(state.to_path_buf()),
        }),
        // A full check on restore: the files written between the two sessions
        // must be found under the names the storage chose.
        fastresume: false,
        default_storage_factory: with_fix.then(storage_factory),
        ..Default::default()
    };
    let s = Session::new_with_opts(state.join("default-out"), opts)
        .await
        .unwrap();
    Arc::new(Api::new(s, None))
}

async fn wait_finished(api: &Api, id: TorrentIdOrHash, secs: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Ok(s) = api.api_stats_v1(id)
            && s.finished
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "torrent not finished after {secs}s: {:?}",
            api.api_stats_v1(id).map(|s| s.state)
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Two 300-byte names that cut to the same name, in a folder whose name is
/// also too long: the add writes both files under distinct names that fit,
/// the worker reports those names, and a restarted session finds them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_names_are_written_shortened_and_found_after_a_restart() {
    let base = skadi_core::unique_temp_path("long-names-session");
    std::fs::create_dir_all(&base).unwrap();
    let folder = "Ö".repeat(150); // 300 bytes, 2 per character
    let a = format!("{} part one.mp3", "x".repeat(287));
    let b = format!("{} part two.mp3", "x".repeat(287));
    assert_eq!(a.len(), 300);
    let files = vec![
        (vec![folder.clone(), a], payload(40_000, 1)),
        (vec![folder.clone(), b], payload(30_000, 2)),
        (vec!["cover.jpg".to_string()], payload(5_000, 3)),
    ];
    let torrent = multi_file_torrent(&base, "Book", &files).await;
    let out = base.join("out");
    let add = |api: Arc<Api>| {
        let torrent = torrent.clone();
        let out = out.clone();
        async move {
            api.api_add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    output_folder: Some(out.to_string_lossy().into_owned()),
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
        }
    };

    // Without the fix the add fails on the name.
    let plain = session(&base.join("state-plain"), false).await;
    let err = add(plain.clone()).await.err().expect("plain storage fails");
    assert!(
        format!("{err:#}").contains("too long"),
        "unexpected error: {err:#}"
    );
    drop(plain);
    let _ = std::fs::remove_dir_all(&out);

    let state = base.join("state");
    let api = session(&state, true).await;
    let resp = add(api.clone()).await.expect("add with long names");
    let id = TorrentIdOrHash::parse(&resp.details.info_hash).unwrap();

    // The worker's file list is the files on disk.
    let reported = collect_files(&api, id);
    assert_eq!(reported.len(), 3);
    for p in &reported {
        let p = Path::new(p);
        assert!(p.is_file(), "reported file not on disk: {}", p.display());
        for c in p.strip_prefix(&out).unwrap().components() {
            assert!(c.as_os_str().len() <= NAME_MAX_BYTES);
        }
    }
    assert_ne!(reported[0], reported[1], "names stay distinct");
    assert_eq!(reported[2], out.join("cover.jpg").to_string_lossy());
    let dir = Path::new(&reported[0]).parent().unwrap();
    assert_eq!(dir, Path::new(&reported[1]).parent().unwrap());
    let dir_name = dir.file_name().unwrap().to_str().unwrap();
    assert!(dir_name.chars().all(|c| c == 'Ö'), "cut on a character");
    assert_eq!(dir_name.len(), 254);
    let expected: Vec<PathBuf> = fit_paths(
        &files.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
        NAME_MAX_BYTES,
    )
    .iter()
    .map(|c| c.iter().fold(out.clone(), |p, c| p.join(c)))
    .collect();
    assert_eq!(
        reported.iter().map(PathBuf::from).collect::<Vec<_>>(),
        expected
    );

    // Put the content where the storage put the files, then restart: the
    // restored torrent checks them and is finished.
    for (path, (_, bytes)) in reported.iter().zip(&files) {
        std::fs::write(path, bytes).unwrap();
    }
    api.session().stop().await;
    drop(api);
    let api = session(&state, true).await;
    wait_finished(&api, id, 30).await;
    assert_eq!(collect_files(&api, id), reported);

    let _ = std::fs::remove_dir_all(&base);
}

fn config(base: &Path, buffer: PathBuf, port: u16) -> Config {
    // SAFETY: the only test in this binary that reads it.
    unsafe { std::env::set_var("SKADI_WORKER_DISABLE_DHT", "1") };
    Config {
        download_dir: base.join("lib/downloads/complete"),
        state_dir: base.join("lib/downloads/.rqbit-session"),
        buffer_dir: Some(buffer),
        buffer_limits: skadi_downloader_worker::buffer::Limits::none(),
        port_range: port..port + 1,
        database_url: format!("sqlite://{}", base.join("worker.db").display()),
        worker_id: "long-names-test".into(),
        poll_interval: Duration::from_millis(300),
        tick_interval: Duration::from_millis(300),
        room_check_interval: Duration::from_secs(1),
        watch_dir: None,
        migrate: true,
        seed_policy: SeedPolicy::unlimited(),
        down_limit_bps: None,
        up_limit_bps: None,
        slots: skadi_downloader_worker::DownloadSlots::default(),
        stall_timeout_secs: None,
        metadata_timeout_secs: None,
        set_aside: skadi_store::SetAsidePolicy::default(),
        lease_secs: 120,
        extra_trackers: Vec::new(),
    }
}

async fn wait_completed(store: &Store, id: &str, secs: u64) -> DownloadJob {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let row = store.get_download(id).await.unwrap().unwrap();
        match row.status {
            DownloadJobStatus::Completed => return row,
            DownloadJobStatus::Error => panic!("job failed: {:?}", row.error),
            _ if std::time::Instant::now() > deadline => {
                panic!("job not complete after {secs}s: {:?}", row.status)
            }
            _ => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
}

/// The live case: a single-file torrent whose name is 300 bytes, with the
/// download buffer on. The worker adds it, the file is in the buffer under a
/// 255-byte name with its extension, and the copy in the library has that
/// name too and is what the job reports for the import.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_adds_a_torrent_with_a_300_byte_name() {
    let base = skadi_core::unique_temp_path("long-names-worker");
    let src_dir = base.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let bytes = payload(100_000, 7);
    let src = src_dir.join("book.m4b");
    std::fs::write(&src, &bytes).unwrap();
    let long = format!("{}.m4b", "a".repeat(296));
    assert_eq!(long.len(), 300);
    let t = create_torrent(
        &src,
        CreateTorrentOptions {
            name: Some(&long),
            trackers: Vec::new(),
            piece_length: Some(PIECE),
        },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let torrent = base.join("book.torrent");
    std::fs::write(&torrent, t.as_bytes().unwrap()).unwrap();

    // The name the file gets: cut to 255 bytes, extension kept.
    let short = format!("{}.m4b", "a".repeat(251));
    let buffer = base.join("buffer");
    let in_buffer = buffer.join(REF).join(&short);
    std::fs::create_dir_all(in_buffer.parent().unwrap()).unwrap();
    std::fs::write(&in_buffer, &bytes).unwrap();

    let cfg = config(&base, buffer, 27981);
    let agent = tokio::spawn(run(cfg.clone()));
    let store = loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if let Ok(s) = Store::connect(&cfg.database_url)
            && s.list_downloads().await.is_ok()
        {
            break s;
        }
    };
    let complete = base.join("lib/downloads/complete");
    let job = store
        .enqueue(&NewDownloadJob {
            acquirable_ref: REF.into(),
            source: torrent.to_string_lossy().into_owned(),
            category: None,
            incomplete_dir: Some(
                base.join("lib/downloads/incomplete")
                    .to_string_lossy()
                    .into(),
            ),
            complete_dir: Some(complete.to_string_lossy().into_owned()),
        })
        .await
        .unwrap();
    let row = wait_completed(&store, &job.id, 90).await;

    let in_library = complete.join(REF).join(&short);
    assert_eq!(row.files, vec![in_library.to_string_lossy().into_owned()]);
    assert_eq!(std::fs::read(&in_library).unwrap(), bytes);
    assert_eq!(std::fs::read(&in_buffer).unwrap(), bytes);

    agent.abort();
    let _ = std::fs::remove_dir_all(&base);
}
