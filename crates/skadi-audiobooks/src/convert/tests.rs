//! Tests for the M4B conversion (SKADI-T-0139).
//!
//! The fixtures are silent MP3s written frame by frame here, so only the
//! conversion itself needs ffmpeg. Tests that run the real binary skip, with a
//! printed reason, when no working ffmpeg is found (`SKADI_TEST_FFMPEG`, else
//! `ffmpeg` on `PATH`). The failure paths use a stand-in script and always run.

use std::path::{Path, PathBuf};

use chrono::Utc;
use diesel::connection::Connection;
use diesel::sqlite::SqliteConnection;
use diesel_migrations::MigrationHarness;
use tokio_util::sync::CancellationToken;

use skadi_core::{AcquisitionStatus, ExternalIds, FileRef, ProfileId, RootFolder};
use skadi_store::{ConfigRepo, ConfigSource, HistoryEntry, HistoryRepo, Store, TraceRepo};

use super::*;
use crate::SQLITE_MIGRATIONS;

async fn fresh_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("skadi.db");
    let url = format!("sqlite://{}", path.display());
    let s = Store::connect(&url).unwrap();
    s.run_migrations().await.unwrap();
    drop(s);
    let mut conn = SqliteConnection::establish(&path.display().to_string()).unwrap();
    conn.run_pending_migrations(SQLITE_MIGRATIONS).unwrap();
    (dir, Store::connect(&url).unwrap())
}

/// A silent CBR MP3 of about `secs` seconds: MPEG-1 Layer III, 128 kbps,
/// 44.1 kHz, mono frames whose side info and main data are all zero.
pub(crate) fn silent_mp3(path: &Path, secs: u32) {
    const FRAME_LEN: usize = 417; // 144 * 128000 / 44100, no padding
    let frames = (secs as usize * 44_100).div_ceil(1152);
    let mut frame = vec![0u8; FRAME_LEN];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0xC0]);
    let mut bytes = Vec::with_capacity(frames * FRAME_LEN);
    for _ in 0..frames {
        bytes.extend_from_slice(&frame);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

/// A book with one edition imported as `files` (in its book folder under
/// `root`), recorded in the acquisition history when `acquired`.
async fn imported_book(
    store: &Store,
    root: &Path,
    files: &[(&str, u32)],
    acquired: bool,
) -> (Book, BookFile, PathBuf) {
    let dir = root.join("robin-sample").join("the-long-road");
    for (name, secs) in files {
        silent_mp3(&dir.join(name), *secs);
    }
    let mut book = Book::new(
        ExternalIds::default(),
        "The Long Road",
        ProfileId::new(),
        RootFolder::new(root.to_string_lossy().into_owned()),
    );
    book.authors = vec!["Robin Sample".into()];
    store.upsert_book(&book).await.unwrap();
    let primary = dir.join(files.first().map_or("part 1.m4a", |f| f.0));
    let mut file = BookFile::missing(book.id);
    let mp3 = skadi_quality::audiobook::default_audiobook_definitions()
        .into_iter()
        .find(|d| d.name == "MP3-128")
        .unwrap()
        .id;
    file.status = AcquisitionStatus::Imported {
        file: FileRef {
            path: primary.clone(),
        },
        quality: mp3,
        score: 0,
        at: Utc::now() - chrono::Duration::minutes(5),
    };
    file.file = Some(FileRef {
        path: primary.clone(),
    });
    file.quality = Some(mp3);
    store.upsert_book_file(&file).await.unwrap();
    // As stored: the database keeps microseconds, and a Linux clock gives
    // nanoseconds, so the in-memory row would not compare equal to a read.
    let file = store.get_book_file(file.id).await.unwrap().unwrap();
    if acquired {
        store
            .record_history(&HistoryEntry {
                id: uuid::Uuid::new_v4().to_string(),
                at: Utc::now(),
                kind: "audiobook".into(),
                acquirable_ref: file.acquirable_ref().0,
                label: book.title.clone(),
                event: "imported".into(),
                detail: None,
                reason_code: None,
                upgrade: false,
            })
            .await
            .unwrap();
    }
    book.files = vec![file.clone()];
    (book, file, dir)
}

async fn enable(store: &Store) {
    store
        .set_config(CONVERT_KEY, "true", ConfigSource::Runtime)
        .await
        .unwrap();
}

/// A stand-in ffmpeg: answers `-version`, then runs `body` for a conversion.
fn fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("fake-ffmpeg");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then echo \"ffmpeg version fake\"; exit 0; fi\n{body}\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

/// A working ffmpeg, or `None` with the reason printed.
pub(crate) async fn working_ffmpeg(test: &str) -> Option<PathBuf> {
    let bin = std::env::var_os("SKADI_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    if ffmpeg::available(&bin).await {
        eprintln!("{test}: using {}", bin.display());
        Some(bin)
    } else {
        eprintln!(
            "SKIPPED {test}: no working ffmpeg ({} -version failed); set SKADI_TEST_FFMPEG to run it",
            bin.display()
        );
        None
    }
}

fn hidden_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.starts_with('.'))
        .collect()
}

#[tokio::test]
async fn feature_off_changes_nothing() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("01.mp3", 2), ("02.mp3", 2)], true).await;
    // An ffmpeg that leaves a mark if it is ever run.
    let mark = tmp.path().join("ran");
    let bin = fake_ffmpeg(tmp.path(), &format!("touch '{}'", mark.display()));
    let job = ConvertJob::with_ffmpeg(store.clone(), bin);

    let report = job.run_pass(&CancellationToken::new()).await;
    assert!(!report.enabled);
    // Explicitly off reads the same as unset.
    store
        .set_config(CONVERT_KEY, "false", ConfigSource::Runtime)
        .await
        .unwrap();
    let report = job.run_pass(&CancellationToken::new()).await;
    assert_eq!(report, PassReport::default());

    assert!(!mark.exists(), "ffmpeg was not run");
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert!(dir.join("01.mp3").exists() && dir.join("02.mp3").exists());
    assert!(
        store
            .traces_for(&file.acquirable_ref().0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_library_import_is_not_converted() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    imported_book(&store, &root, &[("01.mp3", 2)], false).await;
    enable(&store).await;
    let bin = fake_ffmpeg(tmp.path(), "exit 1");
    let report = ConvertJob::with_ffmpeg(store, bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert!(report.enabled);
    assert_eq!(
        report.candidates, 0,
        "no acquire-path import, no conversion"
    );
}

#[tokio::test]
async fn missing_ffmpeg_marks_nothing() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, _) = imported_book(&store, &root, &[("01.mp3", 2)], true).await;
    enable(&store).await;
    let report = ConvertJob::with_ffmpeg(store.clone(), "/nonexistent/ffmpeg".into())
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.candidates, 1);
    assert!(report.ffmpeg_missing);
    assert!(
        store
            .traces_for(&file.acquirable_ref().0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_failed_conversion_keeps_the_original_import() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("01.mp3", 2), ("02.mp3", 2)], true).await;
    enable(&store).await;
    let bin = fake_ffmpeg(tmp.path(), "echo 'Invalid data found' >&2\nexit 1");
    let job = ConvertJob::with_ffmpeg(store.clone(), bin);

    let report = job.run_pass(&CancellationToken::new()).await;
    assert_eq!(report.failed, 1);
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert!(dir.join("01.mp3").exists() && dir.join("02.mp3").exists());
    assert!(
        hidden_files(&dir).is_empty(),
        "no partial output left behind"
    );

    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    let failed = traces
        .iter()
        .find(|t| t.event == "convert_failed")
        .expect("the failure is on the trace stream");
    assert!(
        failed
            .detail
            .as_deref()
            .unwrap()
            .contains("Invalid data found")
    );
    assert!(!skadi_hunter::tracker().is_active(&file.acquirable_ref().0));

    // Not tried again straight away.
    let again = job.run_pass(&CancellationToken::new()).await;
    assert_eq!(again.candidates, 0);
}

#[tokio::test]
async fn output_that_is_not_audio_is_refused() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("01.mp3", 2)], true).await;
    enable(&store).await;
    // "Succeeds" but writes junk to its last argument, the output.
    let bin = fake_ffmpeg(
        tmp.path(),
        "for last; do :; done\necho junk > \"$last\"\nexit 0",
    );
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.failed, 1);
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert!(dir.join("01.mp3").exists());
    assert!(hidden_files(&dir).is_empty());
}

#[tokio::test]
async fn a_folder_with_an_m4b_of_another_length_is_skipped_for_good() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("01.mp3", 2)], true).await;
    // Not readable as audio: no length to compare, so not this book.
    std::fs::write(dir.join("the-long-road.m4b"), b"x").unwrap();
    enable(&store).await;
    let job = ConvertJob::with_ffmpeg(store.clone(), fake_ffmpeg(tmp.path(), "exit 1"));
    assert_eq!(job.run_pass(&CancellationToken::new()).await.skipped, 1);
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(
        traces
            .iter()
            .any(|t| t.event == "convert_skipped" && t.message.contains("not the same length"))
    );
    assert_eq!(job.run_pass(&CancellationToken::new()).await.candidates, 0);
}

#[tokio::test]
async fn a_folder_with_two_m4bs_is_skipped_for_good() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("01.mp3", 2)], true).await;
    std::fs::write(dir.join("one.m4b"), b"x").unwrap();
    std::fs::write(dir.join("two.m4b"), b"x").unwrap();
    enable(&store).await;
    let job = ConvertJob::with_ffmpeg(store.clone(), fake_ffmpeg(tmp.path(), "exit 1"));
    assert_eq!(job.run_pass(&CancellationToken::new()).await.skipped, 1);
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(
        traces
            .iter()
            .any(|t| t.message.contains("more than one M4B"))
    );
}

/// A release that ships the M4B beside the MP3s (SKADI-T-0139): the edition
/// moves onto that M4B, the MP3 goes and the download stops seeding, with no
/// encode.
#[tokio::test]
async fn an_m4b_of_the_same_length_is_adopted() {
    let Some(bin) = working_ffmpeg("an_m4b_of_the_same_length_is_adopted").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("the-long-road.mp3", 3)], true).await;
    let m4b = dir.join("the-long-road.m4b");
    let made = tokio::process::Command::new(&bin)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("anullsrc=r=44100:cl=mono")
        .args(["-t", "3", "-c:a", "aac", "-b:a", "64k", "-f", "ipod"])
        .arg(&m4b)
        .status()
        .await
        .unwrap();
    assert!(made.success());
    use skadi_store::DownloadJobRepo;
    let dl = store
        .enqueue(&skadi_store::NewDownloadJob {
            acquirable_ref: "The Long Road".into(),
            source: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    store
        .set_download_target(&dl.id, "audiobook", &file.acquirable_ref().0)
        .await
        .unwrap();
    store.mark_complete(&dl.id, &[]).await.unwrap();
    enable(&store).await;

    // A fake ffmpeg that fails: adoption must not run it.
    let report = ConvertJob::with_ffmpeg(store.clone(), fake_ffmpeg(tmp.path(), "exit 1"))
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.adopted, 1, "{report:?}");
    assert_eq!(report.converted, 0);

    let now = store.get_book_file(file.id).await.unwrap().unwrap();
    assert_eq!(now.file.as_ref().unwrap().path, m4b);
    let AcquisitionStatus::Imported {
        file: f, quality, ..
    } = &now.status
    else {
        panic!("still imported");
    };
    assert_eq!(f.path, m4b);
    let def = skadi_quality::audiobook::default_audiobook_definitions()
        .into_iter()
        .find(|d| d.id == *quality)
        .unwrap();
    assert_eq!(def.format, AudioFormat::M4b);
    assert!(m4b.exists() && !dir.join("the-long-road.mp3").exists());
    let dl = store.get_download(&dl.id).await.unwrap().unwrap();
    assert_eq!(dl.status, skadi_store::DownloadJobStatus::RemoveRequested);
    assert!(dl.delete_data);
}

#[tokio::test]
async fn converts_a_multi_file_mp3_book_to_one_chaptered_m4b() {
    let Some(bin) = working_ffmpeg("converts_a_multi_file_mp3_book_to_one_chaptered_m4b").await
    else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let names = [
        ("01 - Departure.mp3", 3),
        ("02 - The Pass.mp3", 3),
        ("03 - Home.mp3", 3),
    ];
    let (_, file, dir) = imported_book(&store, &root, &names, true).await;
    // `seed` placement: each library file is a hardlink of a seeding download.
    let downloads = tmp.path().join("downloads/The Long Road");
    std::fs::create_dir_all(&downloads).unwrap();
    for (n, _) in &names {
        std::fs::hard_link(dir.join(n), downloads.join(n)).unwrap();
    }
    // The download that brought the book, still seeding.
    use skadi_store::DownloadJobRepo;
    let job = store
        .enqueue(&skadi_store::NewDownloadJob {
            acquirable_ref: "The Long Road".into(),
            source: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            category: None,
            incomplete_dir: None,
            complete_dir: None,
        })
        .await
        .unwrap();
    store
        .set_download_target(&job.id, "audiobook", &file.acquirable_ref().0)
        .await
        .unwrap();
    store.mark_complete(&job.id, &[]).await.unwrap();
    enable(&store).await;

    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.converted, 1, "{report:?}");

    let now = store.get_book_file(file.id).await.unwrap().unwrap();
    let AcquisitionStatus::Imported {
        file: f, quality, ..
    } = &now.status
    else {
        panic!("still imported");
    };
    assert!(is_m4b(&f.path) && f.path.parent() == Some(dir.as_path()));
    assert_eq!(now.file.as_ref().unwrap().path, f.path);
    let def = skadi_quality::audiobook::default_audiobook_definitions()
        .into_iter()
        .find(|d| d.id == *quality)
        .unwrap();
    assert_eq!(def.format, AudioFormat::M4b);

    let marks = skadi_media_probe::chapters::chapters(&f.path).unwrap();
    assert_eq!(marks.len(), 3, "one chapter per file: {marks:?}");
    assert_eq!(marks[1].title, "02 - The Pass");

    // One audio file left in the library, and seeding stops: the download is
    // asked to go with its data (Dylan, 2026-10-17).
    let audio: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| crate::import::is_audio(p))
        .collect();
    assert_eq!(audio, vec![f.path.clone()]);
    let job = store.get_download(&job.id).await.unwrap().unwrap();
    assert_eq!(job.status, skadi_store::DownloadJobStatus::RemoveRequested);
    assert!(job.delete_data, "the source's data goes too");
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(traces.iter().any(|t| t.event == "converted"));
}

#[tokio::test]
async fn a_single_file_without_chapters_gets_one_and_the_original_goes() {
    let Some(bin) = working_ffmpeg("a_single_file_without_chapters_gets_one").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("book.mp3", 3)], true).await;
    enable(&store).await;

    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.converted, 1, "{report:?}");
    let now = store.get_book_file(file.id).await.unwrap().unwrap();
    let path = now.file.unwrap().path;
    assert_eq!(
        skadi_media_probe::chapters::chapters(&path).unwrap().len(),
        1
    );
    assert!(
        !dir.join("book.mp3").exists(),
        "the original goes once the M4B is recorded"
    );
}

#[tokio::test]
async fn a_cue_sheet_gives_the_chapters_of_a_single_file() {
    let Some(bin) = working_ffmpeg("a_cue_sheet_gives_the_chapters_of_a_single_file").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("book.mp3", 6)], true).await;
    std::fs::write(
        dir.join("book.cue"),
        "FILE \"book.mp3\" MP3\nTRACK 01 AUDIO\nTITLE \"First\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"Second\"\nINDEX 01 00:02:00\nTRACK 03 AUDIO\nTITLE \"Third\"\nINDEX 01 00:04:00\n",
    )
    .unwrap();
    enable(&store).await;
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.converted, 1, "{report:?}");
    let path = store
        .get_book_file(file.id)
        .await
        .unwrap()
        .unwrap()
        .file
        .unwrap()
        .path;
    let marks = skadi_media_probe::chapters::chapters(&path).unwrap();
    let titles: Vec<_> = marks.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["First", "Second", "Third"]);
    assert!((marks[1].start_secs - 2.0).abs() < 0.1, "{marks:?}");
}

#[tokio::test]
async fn aac_sources_are_copied_not_re_encoded() {
    let Some(bin) = working_ffmpeg("aac_sources_are_copied_not_re_encoded").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let dir = root.join("robin-sample").join("the-long-road");
    // Two AAC parts, made from the silent MP3 fixture.
    let mp3 = tmp.path().join("seed.mp3");
    silent_mp3(&mp3, 3);
    std::fs::create_dir_all(&dir).unwrap();
    for n in ["part 1.m4a", "part 2.m4a"] {
        let ok = tokio::process::Command::new(&bin)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&mp3)
            .args(["-c:a", "aac", "-b:a", "64k"])
            .arg(dir.join(n))
            .status()
            .await
            .unwrap()
            .success();
        assert!(ok, "making the AAC fixture");
    }
    let (_, file, _) = imported_book(&store, &root, &[], true).await;
    // Point the edition at the first part (the helper wrote no files).
    let mut f = file.clone();
    let first = dir.join("part 1.m4a");
    if let AcquisitionStatus::Imported { file: r, .. } = &mut f.status {
        r.path = first.clone();
    }
    f.file = Some(FileRef { path: first });
    store.upsert_book_file(&f).await.unwrap();
    enable(&store).await;

    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .run_pass(&CancellationToken::new())
        .await;
    assert_eq!(report.converted, 1, "{report:?}");
    let path = store
        .get_book_file(f.id)
        .await
        .unwrap()
        .unwrap()
        .file
        .unwrap()
        .path;
    assert_eq!(
        skadi_media_probe::chapters::chapters(&path).unwrap().len(),
        2
    );
}

#[test]
fn every_original_goes_and_an_only_copy_to_the_bin() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let linked = lib.join("a.mp3");
    let only = lib.join("b.mp3");
    std::fs::write(&linked, b"a").unwrap();
    std::fs::write(&only, b"b").unwrap();
    let seeding = tmp.path().join("seeding-a.mp3");
    std::fs::hard_link(&linked, &seeding).unwrap();

    // With a recycle bin: a second name is removed (its download is stopped
    // with its data separately), the only copy goes to the bin.
    let bin = tmp.path().join("bin");
    assert_eq!(
        retire_originals(&[linked.clone(), only.clone()], Some(&bin)),
        (2, 0)
    );
    assert!(!linked.exists() && !only.exists());
    assert!(bin.join("b.mp3").exists() && !bin.join("a.mp3").exists());

    // Without one: deleted.
    std::fs::write(&only, b"b").unwrap();
    assert_eq!(retire_originals(std::slice::from_ref(&only), None), (1, 0));
    assert!(!only.exists());
}

#[test]
fn retry_rule() {
    let imported = Utc::now() - chrono::Duration::days(10);
    let now = Utc::now();
    let ev = |event: &str, days_ago: i64| TraceEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: now - chrono::Duration::days(days_ago),
        run_id: None,
        kind: "audiobook".into(),
        acquirable_ref: "x".into(),
        stage: STAGE.into(),
        event: event.into(),
        message: String::new(),
        detail: None,
    };
    assert!(attempt_allowed(&[], imported, now));
    assert!(!attempt_allowed(&[ev("convert_failed", 0)], imported, now));
    assert!(attempt_allowed(&[ev("convert_failed", 2)], imported, now));
    let three = [
        ev("convert_failed", 5),
        ev("convert_failed", 4),
        ev("convert_failed", 3),
    ];
    assert!(!attempt_allowed(&three, imported, now));
    assert!(!attempt_allowed(&[ev("convert_skipped", 5)], imported, now));
    // The old "already holds an M4B" skip is tried again: such a folder is now
    // adopted when its M4B matches.
    let legacy = TraceEvent {
        message: LEGACY_M4B_SKIP.into(),
        ..ev("convert_skipped", 5)
    };
    assert!(attempt_allowed(&[legacy], imported, now));
    // Events from before the current import do not count.
    assert!(attempt_allowed(&[ev("convert_skipped", 20)], imported, now));
}

#[test]
fn quality_is_an_m4b_tier() {
    let name = |kbps| {
        let id = m4b_quality(kbps);
        skadi_quality::audiobook::default_audiobook_definitions()
            .into_iter()
            .find(|d| d.id == id)
            .unwrap()
            .name
    };
    assert_eq!(name(64), "M4B-64");
    assert_eq!(name(128), "M4B-128");
    assert_eq!(
        name(32),
        "M4B-64",
        "below the lowest tier is the lowest tier"
    );
}

#[test]
fn the_silent_fixture_reads_as_mp3() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("s.mp3");
    silent_mp3(&p, 3);
    let facts = skadi_media_probe::audio_facts(&p).expect("lofty reads it");
    assert!(
        (2900..=3100).contains(&facts.duration.as_millis()),
        "{facts:?}"
    );
}

#[test]
fn concurrency_is_three_by_default_and_1_to_8() {
    assert_eq!(concurrency(None), 3);
    assert_eq!(concurrency(Some(0)), 1);
    assert_eq!(concurrency(Some(4)), 4);
    assert_eq!(concurrency(Some(64)), MAX_CONCURRENCY);
}

// ---- Joining the parts of a multi-file book (SKADI-T-0796) ----

async fn set_holding(store: &Store, holding: &Path) {
    store
        .set_config(
            "import.audiobook_parts_holding",
            &holding.to_string_lossy(),
            ConfigSource::Runtime,
        )
        .await
        .unwrap();
}

/// The audio files of `dir`, by name.
fn audio_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .map(|e| e.path())
                .filter(|p| crate::import::is_audio(p))
                .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Three generated MP3 parts, numbered 1, 2, 10, from a library import (no
/// acquire history) and with the conversion off: the join makes one M4B in
/// the book's folder with one chapter per part in part order, the edition
/// points at it with M4B quality and its media info, and the parts move to
/// the holding folder. Before the fix nothing joined them.
#[tokio::test]
async fn three_mp3_parts_are_joined_into_one_chaptered_m4b_and_the_parts_held() {
    let Some(bin) = working_ffmpeg("three_mp3_parts_are_joined").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let holding = tmp.path().join("holding");
    let names = [("Part 1.mp3", 2), ("Part 10.mp3", 2), ("Part 2.mp3", 2)];
    let (_, file, dir) = imported_book(&store, &root, &names, false).await;
    set_holding(&store, &holding).await;

    queue_join(file.id);
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_queued(&CancellationToken::new())
        .await;
    assert_eq!(report.joined, 1, "{report:?}");

    let now = store.get_book_file(file.id).await.unwrap().unwrap();
    let AcquisitionStatus::Imported {
        file: f, quality, ..
    } = &now.status
    else {
        panic!("still imported");
    };
    assert!(
        is_m4b(&f.path) && f.path.parent() == Some(dir.as_path()),
        "{f:?}"
    );
    assert_eq!(now.file.as_ref().unwrap().path, f.path);
    let def = skadi_quality::audiobook::default_audiobook_definitions()
        .into_iter()
        .find(|d| d.id == *quality)
        .unwrap();
    assert_eq!(def.format, AudioFormat::M4b);
    assert!(now.media_info.is_some(), "the media info describes the M4B");

    let marks = skadi_media_probe::chapters::chapters(&f.path).unwrap();
    let titles: Vec<_> = marks.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Part 1", "Part 2", "Part 10"],
        "part order: {marks:?}"
    );
    let len = skadi_media_probe::audio_facts(&f.path).unwrap().duration;
    assert!(within(len, Duration::from_secs(6), 0.05), "{len:?}");

    // Only the M4B is left in the book's folder; the parts are held, under
    // the book's folder path.
    let m4b = f.path.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(audio_names(&dir), vec![m4b]);
    let held = holding.join("robin-sample").join("the-long-road");
    assert_eq!(
        audio_names(&held),
        ["Part 1.mp3", "Part 10.mp3", "Part 2.mp3"]
    );
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(traces.iter().any(|t| t.event == "joined"), "{traces:?}");
}

/// M4B parts are joined by copying their AAC stream, without a re-encode.
#[tokio::test]
async fn m4b_parts_are_joined_without_re_encoding() {
    let Some(bin) = working_ffmpeg("m4b_parts_are_joined_without_re_encoding").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let dir = root.join("robin-sample").join("the-long-road");
    let seed = tmp.path().join("seed.mp3");
    silent_mp3(&seed, 2);
    std::fs::create_dir_all(&dir).unwrap();
    for n in ["The Long Road - 01.m4b", "The Long Road - 02.m4b"] {
        let ok = tokio::process::Command::new(&bin)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&seed)
            .args(["-c:a", "aac", "-b:a", "48k", "-f", "mp4"])
            .arg(dir.join(n))
            .status()
            .await
            .unwrap()
            .success();
        assert!(ok, "making the M4B fixture");
    }
    let (_, file, _) = imported_book(&store, &root, &[], false).await;
    let mut f = file.clone();
    let first = dir.join("The Long Road - 01.m4b");
    if let AcquisitionStatus::Imported { file: r, .. } = &mut f.status {
        r.path = first.clone();
    }
    f.file = Some(FileRef { path: first });
    store.upsert_book_file(&f).await.unwrap();
    set_holding(&store, &tmp.path().join("holding")).await;

    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_library(false, &CancellationToken::new())
        .await;
    assert_eq!(report.joined, 1, "{report:?}");
    assert_eq!(report.candidates[0].audio, "copy");
    let path = store
        .get_book_file(f.id)
        .await
        .unwrap()
        .unwrap()
        .file
        .unwrap()
        .path;
    assert_eq!(
        skadi_media_probe::chapters::chapters(&path).unwrap().len(),
        2
    );
    // A copy keeps the parts' 48 kbps stream; a re-encode would be at 64.
    let kbps = skadi_media_probe::audio_facts(&path)
        .and_then(|f| f.bitrate_kbps)
        .unwrap();
    assert!(kbps < 60, "copied, not re-encoded: {kbps} kbps");
}

/// A join that fails leaves the parts, the edition and the holding folder as
/// they were, and says why.
#[tokio::test]
async fn a_failed_join_changes_nothing() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let holding = tmp.path().join("holding");
    let names = [("1.mp3", 2), ("2.mp3", 2), ("3.mp3", 2)];
    let (_, file, dir) = imported_book(&store, &root, &names, false).await;
    set_holding(&store, &holding).await;
    let bin = fake_ffmpeg(tmp.path(), "echo 'boom' >&2; exit 1");

    queue_join(file.id);
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_queued(&CancellationToken::new())
        .await;
    assert_eq!(report.failed, 1, "{report:?}");
    assert!(report.results[0].contains("unchanged"), "{report:?}");
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["1.mp3", "2.mp3", "3.mp3"]);
    assert!(hidden_files(&dir).is_empty(), "no partial output left");
    assert!(!holding.exists(), "nothing held");
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(traces.iter().any(|t| t.event == "join_failed"));
}

/// An M4B more than 1% shorter than its parts is refused: the parts stay.
#[tokio::test]
async fn a_joined_m4b_of_the_wrong_length_is_refused() {
    let Some(real) = working_ffmpeg("a_joined_m4b_of_the_wrong_length_is_refused").await else {
        return;
    };
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let names = [("1.mp3", 3), ("2.mp3", 3)];
    let (_, file, dir) = imported_book(&store, &root, &names, false).await;
    set_holding(&store, &tmp.path().join("holding")).await;
    // A stand-in that writes a valid M4B of 5 s for 6 s of parts.
    let short = tmp.path().join("short.m4b");
    let seed = tmp.path().join("seed.mp3");
    silent_mp3(&seed, 5);
    assert!(
        tokio::process::Command::new(&real)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&seed)
            .args(["-c:a", "aac", "-b:a", "48k", "-f", "mp4"])
            .arg(&short)
            .status()
            .await
            .unwrap()
            .success()
    );
    let bin = fake_ffmpeg(
        tmp.path(),
        &format!(
            "for a; do out=\"$a\"; done\ncp '{}' \"$out\"",
            short.display()
        ),
    );
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_library(false, &CancellationToken::new())
        .await;
    assert_eq!(report.failed, 1, "{report:?}");
    assert!(
        report.results[0].contains("more than 1% apart"),
        "{report:?}"
    );
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["1.mp3", "2.mp3"]);
}

/// A single-file book is not touched, and a dry run lists only the books of
/// several parts and changes nothing.
#[tokio::test]
async fn a_dry_run_lists_the_multi_file_books_and_a_single_file_book_is_left() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, single, single_dir) = imported_book(&store, &root, &[("book.mp3", 2)], false).await;
    let other = tmp.path().join("other");
    let (_, multi, multi_dir) =
        imported_book(&store, &other, &[("a 1.mp3", 2), ("a 2.mp3", 2)], false).await;
    set_holding(&store, &tmp.path().join("holding")).await;
    // A broken ffmpeg: a run that reached it would fail, a dry run does not.
    let bin = fake_ffmpeg(tmp.path(), "exit 1");
    let job = ConvertJob::with_ffmpeg(store.clone(), bin);

    let report = job.join_library(true, &CancellationToken::new()).await;
    assert!(report.dry_run);
    assert_eq!(report.candidates.len(), 1, "{report:?}");
    assert_eq!(report.candidates[0].edition, multi.id.to_string());
    assert_eq!(report.candidates[0].parts, 2);
    assert_eq!(report.candidates[0].audio, "encode");
    assert_eq!(report.joined + report.failed, 0);
    assert_eq!(store.get_book_file(multi.id).await.unwrap().unwrap(), multi);
    assert_eq!(audio_names(&multi_dir), ["a 1.mp3", "a 2.mp3"]);

    // A queued single-file book is passed over.
    queue_join(single.id);
    let report = job.join_queued(&CancellationToken::new()).await;
    assert!(report.candidates.is_empty(), "{report:?}");
    assert_eq!(
        store.get_book_file(single.id).await.unwrap().unwrap(),
        single
    );
    assert_eq!(audio_names(&single_dir), ["book.mp3"]);
}

/// With no holding folder and no recycle bin, nothing is joined.
#[tokio::test]
async fn no_holding_folder_joins_nothing() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("1.mp3", 2), ("2.mp3", 2)], false).await;
    let bin = fake_ffmpeg(tmp.path(), "exit 1");
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_library(false, &CancellationToken::new())
        .await;
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.joined + report.failed, 0);
    assert!(
        report.results[0].contains("no holding folder"),
        "{report:?}"
    );
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["1.mp3", "2.mp3"]);
}

#[test]
fn the_holding_folder_falls_back_to_the_recycle_bin() {
    let view = |pairs: &[(&str, &str)]| {
        skadi_config::ConfigView::from_pairs(
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())),
        )
    };
    assert_eq!(holding_folder(&view(&[])), None);
    assert_eq!(
        holding_folder(&view(&[("import.recycle_bin", "/bin-x")])),
        Some(PathBuf::from("/bin-x"))
    );
    assert_eq!(
        holding_folder(&view(&[
            ("import.recycle_bin", "/bin-x"),
            ("import.audiobook_parts_holding", "/hold"),
        ])),
        Some(PathBuf::from("/hold"))
    );
}

// ---- Joins in the download buffer (SKADI-T-0797) ----

fn buffer_at(root: &Path, floor_bytes: u64) -> JoinBuffer {
    std::fs::create_dir_all(root).unwrap();
    JoinBuffer {
        root: root.to_path_buf(),
        floor_bytes,
    }
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// A real joined M4B of two 3 s parts (6 s, two chapters), made by a join
/// beside a throwaway book; `None` with no working ffmpeg.
async fn joined_m4b(test: &str, tmp: &Path) -> Option<PathBuf> {
    let bin = working_ffmpeg(test).await?;
    let (_d, store) = fresh_store().await;
    let root = tmp.join("prebuilt-lib");
    let (_, file, _) = imported_book(&store, &root, &[("1.mp3", 3), ("2.mp3", 3)], false).await;
    set_holding(&store, &tmp.join("prebuilt-holding")).await;
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .join_library(false, &CancellationToken::new())
        .await;
    assert_eq!(report.joined, 1, "{report:?}");
    let path = store
        .get_book_file(file.id)
        .await
        .unwrap()
        .unwrap()
        .file
        .unwrap()
        .path;
    let keep = tmp.join("prebuilt.m4b");
    std::fs::copy(&path, &keep).unwrap();
    Some(keep)
}

/// A stand-in ffmpeg that logs where it was told to write, then writes the
/// prebuilt M4B there.
fn logging_ffmpeg(dir: &Path, prebuilt: &Path, log: &Path) -> PathBuf {
    fake_ffmpeg(
        dir,
        &format!(
            "for a; do out=\"$a\"; done\necho \"$out\" >> '{}'\ncp '{}' \"$out\"",
            log.display(),
            prebuilt.display()
        ),
    )
}

/// With a buffer set, ffmpeg writes the M4B in the buffer's join folder, the
/// length check runs there, and the checked M4B is copied to the book's
/// folder; then the edition points at it and the parts are held. The buffer
/// copy is gone after.
#[tokio::test]
async fn with_a_buffer_the_join_works_there_and_copies_the_checked_m4b() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(prebuilt) = joined_m4b("with_a_buffer_the_join_works_there", tmp.path()).await else {
        return;
    };
    let (_d, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let holding = tmp.path().join("holding");
    let (_, file, dir) =
        imported_book(&store, &root, &[("a 1.mp3", 3), ("a 2.mp3", 3)], false).await;
    set_holding(&store, &holding).await;
    let buffer = buffer_at(&tmp.path().join("buffer"), 0);
    let log = tmp.path().join("out.txt");
    let bin = logging_ffmpeg(tmp.path(), &prebuilt, &log);

    queue_join(file.id);
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .with_buffer(Some(buffer.clone()))
        .join_queued(&CancellationToken::new())
        .await;
    assert_eq!(report.joined, 1, "{report:?}");

    let outs = std::fs::read_to_string(&log).unwrap();
    let first = outs.lines().next().unwrap();
    assert!(
        Path::new(first).starts_with(buffer.join_dir()),
        "ffmpeg wrote in the buffer: {first}"
    );
    let now = store.get_book_file(file.id).await.unwrap().unwrap();
    let m4b = now.file.unwrap().path;
    assert_eq!(m4b.parent(), Some(dir.as_path()));
    assert_eq!(
        std::fs::read(&m4b).unwrap(),
        std::fs::read(&prebuilt).unwrap()
    );
    assert_eq!(
        audio_names(&dir),
        [m4b.file_name().unwrap().to_str().unwrap()]
    );
    assert!(hidden_files(&dir).is_empty(), "no temporary file left");
    assert_eq!(
        files_under(&holding).len(),
        2,
        "the parts are held in the library's holding folder"
    );
    assert!(
        files_under(&buffer.root).is_empty(),
        "the buffer copy is gone"
    );
}

/// Below the buffer's free-space floor a join does not start: the edition and
/// the parts stay, it says why, and the edition waits in the queue.
#[tokio::test]
async fn a_join_waits_when_the_buffer_is_at_its_floor() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("1.mp3", 2), ("2.mp3", 2)], false).await;
    set_holding(&store, &tmp.path().join("holding")).await;
    let buffer = buffer_at(&tmp.path().join("buffer"), u64::MAX / 4);
    let bin = fake_ffmpeg(tmp.path(), "exit 1");
    let job = ConvertJob::with_ffmpeg(store.clone(), bin).with_buffer(Some(buffer.clone()));

    queue_join(file.id);
    let report = job.join_queued(&CancellationToken::new()).await;
    assert_eq!(report.waiting, 1, "{report:?}");
    assert!(report.results[0].contains("free-space floor"), "{report:?}");
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["1.mp3", "2.mp3"]);
    assert!(files_under(&buffer.root).is_empty());
    let traces = store.traces_for(&file.acquirable_ref().0).await.unwrap();
    assert!(
        traces.iter().any(|t| t.event == "join_waiting"),
        "{traces:?}"
    );
    // Tried again at the next pass: still queued.
    let again = job.join_queued(&CancellationToken::new()).await;
    assert_eq!(again.waiting, 1, "{again:?}");
}

/// A copy to the library that fails leaves the library, the edition and the
/// parts as they were, and the buffer copy is removed.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_copy_to_the_library_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let Some(prebuilt) =
        joined_m4b("a_failed_copy_to_the_library_changes_nothing", tmp.path()).await
    else {
        return;
    };
    let (_d, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let holding = tmp.path().join("holding");
    let (_, file, dir) =
        imported_book(&store, &root, &[("a 1.mp3", 3), ("a 2.mp3", 3)], false).await;
    set_holding(&store, &holding).await;
    let buffer = buffer_at(&tmp.path().join("buffer"), 0);
    let bin = logging_ffmpeg(tmp.path(), &prebuilt, &tmp.path().join("out.txt"));
    // The book's folder takes no new file.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .with_buffer(Some(buffer.clone()))
        .join_library(false, &CancellationToken::new())
        .await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(report.failed, 1, "{report:?}");
    assert!(
        report.results[0].contains("copying the joined M4B"),
        "{report:?}"
    );
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["a 1.mp3", "a 2.mp3"]);
    assert!(hidden_files(&dir).is_empty());
    assert!(!holding.exists());
    assert!(
        files_under(&buffer.root).is_empty(),
        "the buffer copy is removed"
    );
}

/// A failed ffmpeg run in the buffer removes its folder there.
#[tokio::test]
async fn a_failed_join_in_the_buffer_leaves_nothing_there() {
    let (tmp, store) = fresh_store().await;
    let root = tmp.path().join("audiobooks");
    let (_, file, dir) = imported_book(&store, &root, &[("1.mp3", 2), ("2.mp3", 2)], false).await;
    set_holding(&store, &tmp.path().join("holding")).await;
    let buffer = buffer_at(&tmp.path().join("buffer"), 0);
    let bin = fake_ffmpeg(
        tmp.path(),
        "for a; do out=\"$a\"; done\necho junk > \"$out\"\nexit 1",
    );
    let report = ConvertJob::with_ffmpeg(store.clone(), bin)
        .with_buffer(Some(buffer.clone()))
        .join_library(false, &CancellationToken::new())
        .await;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(store.get_book_file(file.id).await.unwrap().unwrap(), file);
    assert_eq!(audio_names(&dir), ["1.mp3", "2.mp3"]);
    assert!(
        files_under(&buffer.root).is_empty(),
        "{:?}",
        files_under(&buffer.root)
    );
}

#[test]
fn the_buffer_comes_from_the_worker_settings_and_leftovers_are_cleared() {
    assert_eq!(JoinBuffer::from_settings(None, None), None);
    assert_eq!(JoinBuffer::from_settings(Some(" "), Some("5")), None);
    let b = JoinBuffer::from_settings(Some("/buffer"), None).unwrap();
    assert_eq!(b.root, PathBuf::from("/buffer"));
    assert_eq!(b.floor_bytes, 20_000_000_000);
    assert_eq!(
        JoinBuffer::from_settings(Some("/buffer"), Some("0"))
            .unwrap()
            .floor_bytes,
        0
    );
    assert_eq!(
        JoinBuffer::from_settings(Some("/buffer"), Some("junk"))
            .unwrap()
            .floor_bytes,
        20_000_000_000
    );

    let tmp = tempfile::tempdir().unwrap();
    let b = buffer_at(tmp.path(), 0);
    std::fs::create_dir_all(b.join_dir().join("x")).unwrap();
    std::fs::write(b.join_dir().join("x/left.m4b"), b"x").unwrap();
    std::fs::create_dir_all(tmp.path().join(".skadi-jobs")).unwrap();
    std::fs::write(tmp.path().join("download.mkv"), b"d").unwrap();
    b.clear_leftovers();
    assert!(!b.join_dir().exists());
    assert!(
        tmp.path().join(".skadi-jobs").exists(),
        "the worker's folders stay"
    );
    assert!(tmp.path().join("download.mkv").exists());
}

#[test]
fn a_checked_copy_replaces_only_with_a_whole_file() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src.m4b");
    std::fs::write(&src, vec![7u8; 4096]).unwrap();
    let dest = tmp.path().join("lib").join(".book.partial.m4b");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    copy_checked(&src, &dest).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), vec![7u8; 4096]);
    assert!(!dest.with_file_name(".book.partial.m4b.skadi-copy").exists());
    let missing = copy_checked(&tmp.path().join("nope"), &tmp.path().join("lib/x.m4b"));
    assert!(missing.is_err());
    assert!(!tmp.path().join("lib/x.m4b").exists());
}
