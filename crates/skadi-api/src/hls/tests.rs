//! Tests of the stream service (SKADI-T-0811). The session, sharing, seek and
//! cleanup rules run against stand-in `ffprobe` and `ffmpeg` scripts; one
//! test runs the real ones on a short generated clip with AC3 audio, and is
//! skipped with a message where they are missing.

use super::*;

fn settings(dir: &Path, ffmpeg: &Path, ffprobe: &Path) -> HlsSettings {
    HlsSettings {
        dir: dir.join(WORK_DIR),
        idle: Duration::from_secs(900),
        max_bytes: 0,
        min_free_bytes: 0,
        max_encoders: 4,
        ffmpeg: ffmpeg.to_path_buf(),
        ffprobe: ffprobe.to_path_buf(),
    }
}

#[cfg(unix)]
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stand-in `ffprobe` for a file of `segments` six-second segments with
/// two audio tracks (AC3, DTS).
#[cfg(unix)]
fn fake_ffprobe(dir: &Path, segments: usize) -> PathBuf {
    let p = dir.join("fake-ffprobe");
    let dur = segments * 6;
    let csv: String = (0..segments)
        .map(|i| format!("{}.000000,K_\\n", i * 6))
        .collect();
    script(
        &p,
        &format!(
            r#"case "$*" in
*-read_intervals*) printf '{csv}' ;;
*) printf '%s' '{{"streams":[{{"codec_type":"video","codec_name":"h264"}},{{"codec_type":"audio","codec_name":"ac3","channels":6}},{{"codec_type":"audio","codec_name":"dts","channels":6}}],"format":{{"duration":"{dur}.0"}}}}' ;;
esac"#
        ),
    );
    p
}

/// A stand-in `ffmpeg`: logs its start segment to `starts.log`, writes
/// segments from there to `last` (`pause` seconds apart), then waits
/// `linger` seconds before exiting, as a real one still working would.
#[cfg(unix)]
fn fake_ffmpeg(dir: &Path, last: usize, pause: &str, linger: u32) -> PathBuf {
    let p = dir.join("fake-ffmpeg");
    let log = dir.join("starts.log");
    script(
        &p,
        &format!(
            r#"if [ "$1" = "-version" ]; then echo "ffmpeg version 7.1.1 stand-in"; exit 0; fi
start=0
prev=""
for a in "$@"; do
  if [ "$prev" = "-segment_start_number" ]; then start="$a"; fi
  prev="$a"
  out="$a"
done
echo "$start" >> '{log}'
i=$start
while [ $i -le {last} ]; do
  f=$(printf "$out" $i)
  printf 'segment %s' $i > "$f"
  sleep {pause}
  i=$((i+1))
done
sleep {linger}"#,
            log = log.display()
        ),
    );
    p
}

fn starts(dir: &Path) -> Vec<usize> {
    std::fs::read_to_string(dir.join("starts.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn media(dir: &Path) -> PathBuf {
    let f = dir.join("film.mkv");
    std::fs::write(&f, b"not really a film").unwrap();
    f
}

#[test]
fn the_work_folder_follows_the_setting_then_the_buffer_then_temp() {
    assert_eq!(
        HlsSettings::work_dir(Some(Path::new("/scratch")), Some("/buffer")),
        PathBuf::from("/scratch/.skadi-hls")
    );
    assert_eq!(
        HlsSettings::work_dir(None, Some("/buffer")),
        PathBuf::from("/buffer/.skadi-hls")
    );
    assert_eq!(
        HlsSettings::work_dir(Some(Path::new("")), Some("  ")),
        std::env::temp_dir().join(".skadi-hls")
    );
}

#[test]
fn the_playlist_lists_every_segment_from_the_start() {
    let probe = Probe {
        duration: 15.5,
        cuts: vec![0.0, 6.0, 12.0],
        audio: vec![],
    };
    let m3u8 = render_playlist(&probe, "stream/abc", "audio=1&apikey=k%2B1");
    assert!(m3u8.starts_with("#EXTM3U\n"));
    assert!(m3u8.contains("#EXT-X-PLAYLIST-TYPE:VOD\n"));
    assert!(m3u8.contains("#EXT-X-TARGETDURATION:6\n"));
    assert!(m3u8.contains("#EXTINF:6.000000,\nstream/abc/0.ts?audio=1&apikey=k%2B1\n"));
    assert!(m3u8.contains("#EXTINF:3.500000,\nstream/abc/2.ts?audio=1&apikey=k%2B1\n"));
    assert!(m3u8.trim_end().ends_with("#EXT-X-ENDLIST"));
    assert_eq!(m3u8.matches("#EXTINF").count(), 3);
    assert_eq!(urlencode("a b+c/d"), "a%20b%2Bc%2Fd");
}

#[test]
fn ffmpeg_copies_the_video_and_starts_on_the_asked_segment() {
    let probe = Probe {
        duration: 20.0,
        cuts: vec![0.0, 6.0, 12.0, 18.0],
        audio: vec![],
    };
    // ffmpeg 6 and after: cut times count from the run's first keyframe.
    let a = ffmpeg_args(
        &probe,
        Path::new("/lib/film.mkv"),
        1,
        1,
        Path::new("/s/run1"),
        CutTimes::FromStart,
    );
    let s = a.join(" ");
    assert!(s.contains("-ss 6.150000 -copyts -i /lib/film.mkv"), "{s}");
    assert!(
        s.contains("-map 0:V:0 -map 0:a:1 -c:v copy -c:a aac -ac 2"),
        "{s}"
    );
    assert!(s.contains("-segment_times 6.000000,12.000000"), "{s}");
    assert!(
        s.contains("-segment_start_number 1 /s/run1/seg_%05d.ts"),
        "{s}"
    );
    // ffmpeg 5 and before: timestamps.
    let a = ffmpeg_args(
        &probe,
        Path::new("/f"),
        0,
        1,
        Path::new("/r"),
        CutTimes::Absolute,
    )
    .join(" ");
    assert!(a.contains("-segment_times 12.000000,18.000000"), "{a}");
    // From the start there is no seek; the last segment runs to the end.
    let a = ffmpeg_args(
        &probe,
        Path::new("/f"),
        0,
        0,
        Path::new("/r"),
        CutTimes::FromStart,
    )
    .join(" ");
    assert!(!a.contains("-ss"), "{a}");
    assert!(
        a.contains("-segment_times 6.000000,12.000000,18.000000"),
        "{a}"
    );
    let a = ffmpeg_args(
        &probe,
        Path::new("/f"),
        0,
        3,
        Path::new("/r"),
        CutTimes::FromStart,
    )
    .join(" ");
    assert!(a.contains("-segment_time 1000000"), "{a}");
}

#[test]
fn the_ffmpeg_version_decides_how_cut_times_are_read() {
    let major = |l: &str| ffmpeg_major(l);
    assert_eq!(
        major("ffmpeg version 4.4.6 Copyright (c) 2000-2025"),
        Some(4)
    );
    assert_eq!(major("ffmpeg version 7.1.1 Copyright"), Some(7));
    assert_eq!(major("ffmpeg version n7.1 Copyright"), Some(7));
    assert_eq!(major("ffmpeg version 8.0.1-3ubuntu2 Copyright"), Some(8));
    assert_eq!(major("ffmpeg version N-112345-gabcdef Copyright"), None);
    assert_eq!(CutTimes::for_major(Some(5)), CutTimes::Absolute);
    assert_eq!(CutTimes::for_major(Some(6)), CutTimes::FromStart);
    assert_eq!(CutTimes::for_major(None), CutTimes::FromStart);
}

#[test]
fn startup_clears_what_a_crash_left() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join(WORK_DIR);
    std::fs::create_dir_all(work.join("s7/run9")).unwrap();
    std::fs::write(work.join("s7/00001.ts"), b"old").unwrap();
    std::fs::write(tmp.path().join("other.bin"), b"keep").unwrap();
    let _svc = HlsService::new(settings(
        tmp.path(),
        Path::new("ffmpeg"),
        Path::new("ffprobe"),
    ));
    assert!(work.exists());
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(
        tmp.path().join("other.bin").exists(),
        "only the stream folder is cleared"
    );
}

#[test]
fn old_segments_go_and_the_oldest_go_first_over_the_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::create_dir_all(work.join("s1/run2")).unwrap();
    for i in 0..4 {
        std::fs::write(work.join(format!("s1/{i:05}.ts")), vec![0u8; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
    }
    std::fs::write(work.join("s1/run2/seg_00004.ts"), vec![0u8; 100]).unwrap();
    assert_eq!(dir_size(work), 500);
    // Down to 300 bytes: the two oldest finished segments go; work in
    // progress stays.
    evict_oldest(work, 300);
    assert!(!work.join("s1/00000.ts").exists());
    assert!(!work.join("s1/00001.ts").exists());
    assert!(work.join("s1/00002.ts").exists());
    assert!(work.join("s1/run2/seg_00004.ts").exists());
    // Everything older than a cutoff in the future goes.
    delete_older(&work.join("s1"), SystemTime::now() + Duration::from_secs(5));
    assert!(!work.join("s1/00003.ts").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_segment_is_made_on_demand_and_the_file_is_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let before = std::fs::read(&file).unwrap();
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 9, "0.05", 0),
        &fake_ffprobe(tmp.path(), 10),
    ));
    let sid = Uuid::new_v4();
    let p = svc.segment_path(&file, 0, sid, 0).await.unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "segment 0");
    assert!(p.starts_with(tmp.path().join(WORK_DIR)));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    // A track or segment the file does not have.
    assert!(matches!(
        svc.segment_path(&file, 2, sid, 0).await,
        Err(HlsError::NotFound(_))
    ));
    assert!(matches!(
        svc.segment_path(&file, 0, sid, 10).await,
        Err(HlsError::NotFound(_))
    ));
}

/// A stand-in `ffprobe` that logs its seeks, one line per run, and finds a
/// keyframe every `gop` seconds of a 30 s file.
#[cfg(unix)]
fn logging_ffprobe(dir: &Path, gop: usize) -> PathBuf {
    let p = dir.join("logging-ffprobe");
    let csv: String = (0..30)
        .step_by(gop)
        .map(|t| format!("{t}.000000,K_\\n"))
        .collect();
    script(
        &p,
        &format!(
            r#"prev=""
for a in "$@"; do
  if [ "$prev" = "-read_intervals" ]; then echo "$a" >> '{log}'; fi
  prev="$a"
done
case "$*" in
*-read_intervals*) printf '{csv}' ;;
*) printf '%s' '{{"streams":[{{"codec_type":"video"}},{{"codec_type":"audio","codec_name":"ac3","channels":6}}],"format":{{"duration":"30.0"}}}}' ;;
esac"#,
            log = dir.join("seeks.log").display()
        ),
    );
    p
}

/// How many places each `ffprobe` run sought to.
fn seeks(dir: &Path) -> Vec<usize> {
    std::fs::read_to_string(dir.join("seeks.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split(',').count())
        .collect()
}

fn mkv_with_keyframes(dir: &Path, ms: &[u64]) -> PathBuf {
    let f = dir.join("film.mkv");
    let cues: Vec<(u64, u64)> = ms.iter().map(|t| (*t, 2)).collect();
    std::fs::write(&f, mkv_index::tests::mkv(&cues)).unwrap();
    f
}

#[cfg(unix)]
#[tokio::test]
async fn an_mkv_index_replaces_the_seeks_but_for_three_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let file = mkv_with_keyframes(tmp.path(), &[0, 5000, 10_000, 15_000, 20_000, 25_000]);
    let ffprobe = logging_ffprobe(tmp.path(), 5);
    let svc = HlsService::new(settings(tmp.path(), Path::new("ffmpeg"), &ffprobe));
    let p = svc.probe(&file).await.unwrap();
    assert_eq!(p.cuts, vec![0.0, 5.0, 10.0, 15.0, 20.0]);
    assert_eq!(seeks(tmp.path()), vec![3]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_wrong_or_missing_index_falls_back_to_the_seeks() {
    // The index says every 5 s; ffprobe finds keyframes every 6 s.
    let tmp = tempfile::tempdir().unwrap();
    let file = mkv_with_keyframes(tmp.path(), &[0, 5000, 10_000, 15_000, 20_000, 25_000]);
    let ffprobe = logging_ffprobe(tmp.path(), 6);
    let svc = HlsService::new(settings(tmp.path(), Path::new("ffmpeg"), &ffprobe));
    let p = svc.probe(&file).await.unwrap();
    assert_eq!(p.cuts, vec![0.0, 6.0, 12.0, 18.0, 24.0]);
    assert_eq!(seeks(tmp.path()), vec![3, 5], "the check, then every mark");

    // A gap over 12 s, and a file that is no Matroska: no check is needed.
    for make in [
        (|d: &Path| mkv_with_keyframes(d, &[0, 6000, 24_000])) as fn(&Path) -> PathBuf,
        media,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let file = make(tmp.path());
        let ffprobe = logging_ffprobe(tmp.path(), 6);
        let svc = HlsService::new(settings(tmp.path(), Path::new("ffmpeg"), &ffprobe));
        assert_eq!(svc.probe(&file).await.unwrap().cuts.len(), 5);
        assert_eq!(seeks(tmp.path()), vec![5]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_saved_probe_outlives_a_restart_until_the_file_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let ffprobe = logging_ffprobe(tmp.path(), 6);
    let url = format!("sqlite://{}", tmp.path().join("t.db").display());
    let store = skadi_store::Store::connect(&url).unwrap();
    store.run_migrations().await.unwrap();
    // A new service each time: nothing in memory.
    let svc = || {
        HlsService::new(settings(tmp.path(), Path::new("ffmpeg"), &ffprobe))
            .with_saved_probes(Arc::new(store.clone()))
    };
    let first = svc().probe(&file).await.unwrap();
    assert_eq!(seeks(tmp.path()).len(), 1);
    assert_eq!(svc().probe(&file).await.unwrap(), first);
    assert_eq!(seeks(tmp.path()).len(), 1, "from the database");

    // Another size.
    std::fs::write(&file, b"a longer cut of the film").unwrap();
    svc().probe(&file).await.unwrap();
    assert_eq!(seeks(tmp.path()).len(), 2);
    // The same size, another time.
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    svc().probe(&file).await.unwrap();
    assert_eq!(seeks(tmp.path()).len(), 3);
}

/// The store is a cache: with its table gone, a stream still starts.
#[cfg(unix)]
#[tokio::test]
async fn a_broken_store_does_not_stop_a_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let ffprobe = logging_ffprobe(tmp.path(), 6);
    let url = format!("sqlite://{}", tmp.path().join("empty.db").display());
    let store = skadi_store::Store::connect(&url).unwrap();
    let svc = HlsService::new(settings(tmp.path(), Path::new("ffmpeg"), &ffprobe))
        .with_saved_probes(Arc::new(store));
    assert_eq!(svc.probe(&file).await.unwrap().cuts.len(), 5);
}

#[cfg(unix)]
#[tokio::test]
async fn a_seek_starts_ffmpeg_at_the_segment_without_waiting_for_earlier_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    // Slow: one segment every half second.
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 99, "0.5", 30),
        &fake_ffprobe(tmp.path(), 100),
    ));
    let sid = Uuid::new_v4();
    svc.segment_path(&file, 0, sid, 0).await.unwrap();
    let t = Instant::now();
    let p = svc.segment_path(&file, 0, sid, 60).await.unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "segment 60");
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "the seek waited {:?}",
        t.elapsed()
    );
    let s = starts(tmp.path());
    assert_eq!(s.first(), Some(&0));
    assert!(s.contains(&60), "an ffmpeg started at the seek: {s:?}");
    assert!(svc.running_encoders() <= PER_STREAM_ENCODERS);
    svc.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn two_viewers_share_segments_and_the_last_to_leave_clears_them() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 19, "0.02", 30),
        &fake_ffprobe(tmp.path(), 20),
    ));
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let pa = svc.segment_path(&file, 0, a, 0).await.unwrap();
    let pb = svc.segment_path(&file, 0, b, 0).await.unwrap();
    assert_eq!(pa, pb, "one set of segments for both");
    svc.segment_path(&file, 0, b, 1).await.unwrap();
    assert_eq!(starts(tmp.path()), vec![0], "one ffmpeg for both viewers");
    let dir = svc.stream_dir(&file, 0).unwrap();
    assert_eq!(svc.sessions(), 2);

    svc.end(a);
    assert!(dir.exists(), "b still watches");
    assert_eq!(svc.sessions(), 1);
    svc.end(b);
    assert!(!dir.exists(), "the last viewer left: segments deleted");
    assert_eq!(svc.running_encoders(), 0);
    assert!(svc.stream_dir(&file, 0).is_none());
    // Ending again is harmless.
    svc.end(b);
}

#[cfg(unix)]
#[tokio::test]
async fn another_track_is_another_stream_and_the_session_moves_to_it() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe(tmp.path(), 5),
    ));
    let sid = Uuid::new_v4();
    svc.segment_path(&file, 0, sid, 0).await.unwrap();
    let first = svc.stream_dir(&file, 0).unwrap();
    svc.segment_path(&file, 1, sid, 0).await.unwrap();
    assert!(!first.exists(), "track 0 had no other viewer");
    assert!(svc.stream_dir(&file, 1).is_some());
    assert_eq!(svc.sessions(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn the_sweep_ends_quiet_sessions_and_deletes_their_segments() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let mut set = settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe(tmp.path(), 5),
    );
    set.idle = Duration::from_millis(300);
    let svc = HlsService::new(set);
    svc.segment_path(&file, 0, Uuid::new_v4(), 0).await.unwrap();
    let dir = svc.stream_dir(&file, 0).unwrap();
    // A stray folder no stream owns.
    let stray = tmp.path().join(WORK_DIR).join("s999");
    std::fs::create_dir_all(&stray).unwrap();
    svc.sweep();
    assert!(dir.exists(), "not idle yet");
    assert!(!stray.exists(), "strays go at once");
    tokio::time::sleep(Duration::from_millis(400)).await;
    svc.sweep();
    assert_eq!(svc.sessions(), 0);
    assert!(!dir.exists());
    assert_eq!(
        std::fs::read_dir(tmp.path().join(WORK_DIR))
            .unwrap()
            .count(),
        0,
        "nothing lingers"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn ffmpeg_stops_when_far_ahead_of_the_viewer() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    // Makes 40 segments at once, then keeps running.
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 39, "0", 30),
        &fake_ffprobe(tmp.path(), 40),
    ));
    svc.segment_path(&file, 0, Uuid::new_v4(), 0).await.unwrap();
    // Tick as the daemon does until the stand-in is far enough ahead (a
    // loaded machine writes its 40 files slowly).
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        svc.tick();
        if svc.running_encoders() == 0 {
            break;
        }
    }
    assert_eq!(
        svc.running_encoders(),
        0,
        "more than {AHEAD} ahead: stopped"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn under_the_disk_floor_no_ffmpeg_starts_and_the_answer_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let mut set = settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe(tmp.path(), 5),
    );
    set.min_free_bytes = u64::MAX;
    let svc = HlsService::new(set);
    match svc.segment_path(&file, 0, Uuid::new_v4(), 0).await {
        Err(HlsError::Unavailable(why)) => assert!(why.contains("floor"), "{why}"),
        other => panic!("expected the floor to refuse, got {other:?}"),
    }
    assert!(starts(tmp.path()).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn over_the_size_cap_with_nothing_to_evict_no_ffmpeg_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let mut set = settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe(tmp.path(), 5),
    );
    set.max_bytes = 10;
    let svc = HlsService::new(set);
    // Work in progress of another stream fills the cap.
    let busy = tmp.path().join(WORK_DIR).join("s50/run51");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("seg_00000.ts"), vec![0u8; 100]).unwrap();
    match svc.segment_path(&file, 0, Uuid::new_v4(), 0).await {
        Err(HlsError::Unavailable(why)) => assert!(why.contains("full"), "{why}"),
        other => panic!("expected the cap to refuse, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_ffmpeg_is_reported_with_its_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let bad = tmp.path().join("bad-ffmpeg");
    script(&bad, "echo 'Unknown decoder' >&2; exit 1");
    let svc = HlsService::new(settings(tmp.path(), &bad, &fake_ffprobe(tmp.path(), 5)));
    match svc.segment_path(&file, 0, Uuid::new_v4(), 0).await {
        Err(HlsError::Failed(why)) => assert!(why.contains("Unknown decoder"), "{why}"),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_playlist_names_its_session_and_carries_the_key() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe(tmp.path(), 5),
    ));
    let sid = Uuid::new_v4();
    let res = svc.playlist(&file, Some(1), Some(sid), Some("tok")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()["content-type"],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(res.headers()["x-skadi-stream-session"], sid.to_string());
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        text.contains(&format!("stream/{sid}/4.ts?audio=1&apikey=tok")),
        "{text}"
    );
    assert_eq!(svc.sessions(), 1);
    // A track the file does not have.
    let res = svc.playlist(&file, Some(5), None, None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    // Nothing is made until a segment is asked for.
    assert!(starts(tmp.path()).is_empty());
}

// --- the real ffmpeg ---

fn tool(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(|| PathBuf::from(default), PathBuf::from)
}

fn works(bin: &Path) -> bool {
    std::process::Command::new(bin)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The audio codec, channel count and video codec of a segment.
fn streams_of(ffprobe: &Path, seg: &Path) -> String {
    let out = std::process::Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(seg)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Where the video of a segment starts.
fn video_start(ffprobe: &Path, seg: &Path) -> f64 {
    let out = std::process::Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=start_time",
            "-of",
            "csv=p=0",
        ])
        .arg(seg)
        .output()
        .unwrap();
    // ffprobe repeats the stream under the TS program: the first line is it.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.trim().parse().ok())
        .expect("a start time")
}

#[tokio::test]
async fn real_ffmpeg_turns_ac3_into_stereo_aac_and_copies_the_video() {
    let ffmpeg = tool("SKADI_TEST_FFMPEG", "ffmpeg");
    let ffprobe = tool("SKADI_TEST_FFPROBE", "ffprobe");
    if !works(&ffmpeg) || !works(&ffprobe) {
        eprintln!(
            "SKIPPED real_ffmpeg_turns_ac3_into_stereo_aac_and_copies_the_video: no working ffmpeg/ffprobe ({} / {}); set SKADI_TEST_FFMPEG and SKADI_TEST_FFPROBE to run it",
            ffmpeg.display(),
            ffprobe.display()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("clip.mkv");
    // 30 s, a keyframe every 2 s, 5.1 AC3.
    // The clip needs lavfi, libx264 and the AC-3 encoder, which a minimal
    // ffmpeg (the image's) lacks: SKADI_TEST_FFMPEG_MAKE names another.
    let maker = tool("SKADI_TEST_FFMPEG_MAKE", &ffmpeg.to_string_lossy());
    let made = std::process::Command::new(&maker)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            // B-frames, as most films have: ffmpeg then seeks before the
            // time asked, which the seek pad has to undo.
            "-bf",
            "2",
            "-g",
            "50",
            "-keyint_min",
            "50",
            "-sc_threshold",
            "0",
            "-c:a",
            "ac3",
            "-ac",
            "6",
            "-b:a",
            "192k",
        ])
        .arg(&file)
        .status()
        .unwrap();
    if !made.success() {
        eprintln!(
            "SKIPPED real_ffmpeg_turns_ac3_into_stereo_aac_and_copies_the_video: this ffmpeg cannot make the clip (libx264 or ac3 missing)"
        );
        return;
    }
    let before = std::fs::read(&file).unwrap();
    let svc = HlsService::new(settings(tmp.path(), &ffmpeg, &ffprobe));
    let probe = svc.probe(&file).await.unwrap();
    // ffmpeg wrote Cues: they were used, and give what the seeks give.
    let d = probe.duration;
    let index = probe::index_cuts(&ffprobe, &file, d).await.unwrap();
    let sought = probe::keyframes_at(&ffprobe, &file, &probe::marks(d))
        .await
        .unwrap();
    assert_eq!(index, probe::cut_points(&sought, d));
    assert_eq!(probe.cuts, index);
    assert_eq!(probe.audio.len(), 1);
    assert_eq!(probe.audio[0].codec, "ac3");
    assert!(probe.segments() >= 4, "{probe:?}");
    let total: f64 = (0..probe.segments())
        .map(|i| probe.segment_duration(i))
        .sum();
    assert!((total - 30.0).abs() < 0.5, "{total}");

    // A minimal ffprobe (the image's) has no decoders and reports no
    // channel count: SKADI_TEST_FFPROBE_CHECK names one to inspect with.
    let ffprobe = tool("SKADI_TEST_FFPROBE_CHECK", &ffprobe.to_string_lossy());
    let sid = Uuid::new_v4();
    let first = svc.segment_path(&file, 0, sid, 0).await.unwrap();
    let streams = streams_of(&ffprobe, &first);
    assert!(streams.contains("h264"), "{streams}");
    assert!(streams.contains("aac,2"), "stereo AAC: {streams}");
    // Each segment starts at its cut, in the file's own time: the first two
    // of the run from the start, then a seek's segment and the next one of
    // that run. The second of a run checks how this ffmpeg reads the cut
    // times; the seek's checks the seek pad.
    let n = probe.segments() - 2;
    for i in [0, 1, n, n + 1] {
        let seg = svc.segment_path(&file, 0, sid, i).await.unwrap();
        let start = video_start(&ffprobe, &seg);
        assert!(
            (start - probe.cuts[i]).abs() < 0.1,
            "segment {i} starts at {start}, its cut is {} (cuts {:?})",
            probe.cuts[i],
            probe.cuts
        );
        assert!(streams_of(&ffprobe, &seg).contains("aac,2"));
    }
    assert!(
        svc.running_encoders() <= PER_STREAM_ENCODERS,
        "the start's run and the seek's"
    );
    svc.end(sid);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        before,
        "the library file is never written"
    );
    assert_eq!(
        std::fs::read_dir(tmp.path().join(WORK_DIR))
            .unwrap()
            .count(),
        0
    );
}

/// A stand-in `ffprobe` for a 30 s file with these audio streams (JSON
/// objects, without the braces' outer list).
#[cfg(unix)]
fn fake_ffprobe_audio(dir: &Path, audio: &str) -> PathBuf {
    let p = dir.join("fake-ffprobe-audio");
    script(
        &p,
        &format!(
            r#"case "$*" in
*-read_intervals*) printf '0.0,K_\n6.0,K_\n12.0,K_\n18.0,K_\n24.0,K_\n' ;;
*) printf '%s' '{{"streams":[{{"codec_type":"video","codec_name":"h264"}},{audio}],"format":{{"duration":"30.0"}}}}' ;;
esac"#
        ),
    );
    p
}

/// Serenity's case (Dylan, 2026-12-22): DTS 5.1 first (the film), two AC-3
/// stereo commentaries after, none titled or flagged. A playlist asked with
/// no track streams the film's track, not a commentary the browser could
/// play; a file that flags another track gets that one.
#[cfg(unix)]
#[tokio::test]
async fn unasked_the_stream_plays_the_default_track_not_a_playable_commentary() {
    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let serenity = r#"{"codec_type":"audio","codec_name":"dts","channels":6},{"codec_type":"audio","codec_name":"ac3","channels":2},{"codec_type":"audio","codec_name":"ac3","channels":2}"#;
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe_audio(tmp.path(), serenity),
    ));
    let body = |res: Response| async move {
        let b = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        String::from_utf8(b.to_vec()).unwrap()
    };
    let text = body(svc.playlist(&file, None, None, None).await).await;
    assert!(
        text.contains("0.ts?audio=0"),
        "the film's DTS track: {text}"
    );
    let tracks = body(serve_tracks(Some(&svc), &file).await).await;
    let tracks: serde_json::Value = serde_json::from_str(&tracks).unwrap();
    assert_eq!(tracks.as_array().unwrap().len(), 3);
    assert_eq!(tracks[0]["codec"], "dts");
    assert_eq!(tracks[1]["channels"], 2);
    assert_eq!(tracks[0]["default"], false);
    assert_eq!(tracks[2]["index"], 2);

    let tmp = tempfile::tempdir().unwrap();
    let file = media(tmp.path());
    let flagged = r#"{"codec_type":"audio","codec_name":"ac3","channels":2,"tags":{"title":"Commentary"}},{"codec_type":"audio","codec_name":"dts","channels":6,"disposition":{"default":1}}"#;
    let svc = HlsService::new(settings(
        tmp.path(),
        &fake_ffmpeg(tmp.path(), 4, "0.01", 0),
        &fake_ffprobe_audio(tmp.path(), flagged),
    ));
    let text = body(svc.playlist(&file, None, None, None).await).await;
    assert!(text.contains("0.ts?audio=1"), "the flagged track: {text}");
    let tracks = body(serve_tracks(Some(&svc), &file).await).await;
    assert!(tracks.contains("\"title\":\"Commentary\""), "{tracks}");
    assert!(tracks.contains("\"default\":true"), "{tracks}");
}
