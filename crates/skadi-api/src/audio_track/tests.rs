//! The job against real files. The fixture and the run use the real `ffmpeg`
//! and `ffprobe`: a test prints SKIPPED and passes when there is none (set
//! `SKADI_TEST_FFMPEG` and `SKADI_TEST_FFPROBE` to name them). The rules that
//! need no file are tested in `plan`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::*;
use skadi_store::ConfigSource;

/// The tools, or `None` with the reason printed.
async fn tools(test: &str) -> Option<(PathBuf, PathBuf)> {
    let bin = |var: &str, name: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(name))
    };
    let (ff, probe) = (
        bin("SKADI_TEST_FFMPEG", "ffmpeg"),
        bin("SKADI_TEST_FFPROBE", "ffprobe"),
    );
    if ffmpeg::available(&ff).await && ffmpeg::available(&probe).await {
        Some((ff, probe))
    } else {
        eprintln!(
            "SKIPPED {test}: no working ffmpeg and ffprobe; set SKADI_TEST_FFMPEG and SKADI_TEST_FFPROBE to run it"
        );
        None
    }
}

fn tmp(tag: &str) -> PathBuf {
    let p = skadi_core::unique_temp_path(tag);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// A three-second film: video, a subtitle track, and the sound tracks
/// `audio` names (`codec:channels`), the first flagged default.
async fn film(ffmpeg_bin: &Path, dir: &Path, name: &str, audio: &[&str]) -> Option<PathBuf> {
    let srt = dir.join("s.srt");
    std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:02,000\nHello\n").unwrap();
    let out = dir.join(name);
    let mut a: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=d=3:s=160x120:r=10",
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:d=3:r=48000",
        "-i",
    ]
    .map(String::from)
    .to_vec();
    a.push(srt.display().to_string());
    a.extend(["-map", "0:v"].map(String::from));
    for _ in audio {
        a.extend(["-map", "1:a"].map(String::from));
    }
    a.extend(
        [
            "-map", "2:s", "-c:v", "mpeg4", "-c:s", "srt", "-strict", "-2",
        ]
        .map(String::from),
    );
    for (i, spec) in audio.iter().enumerate() {
        let (codec, channels) = spec.split_once(':').unwrap();
        a.extend([
            format!("-c:a:{i}"),
            codec.to_string(),
            format!("-ac:a:{i}"),
            channels.to_string(),
            format!("-metadata:s:a:{i}"),
            "language=eng".to_string(),
            format!("-disposition:a:{i}"),
            if i == 0 { "default" } else { "0" }.to_string(),
        ]);
    }
    a.extend(["-disposition:s:0", "0"].map(String::from));
    a.push(out.display().to_string());
    let run = tokio::process::Command::new(ffmpeg_bin)
        .args(&a)
        .output()
        .await
        .unwrap();
    if !run.status.success() {
        eprintln!(
            "SKIPPED: this ffmpeg cannot make the test film: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        );
        return None;
    }
    Some(out)
}

/// The film that raised the task: DTS 5.1, then two stereo AC3 tracks.
const WITH_COMMENTARIES: &[&str] = &["dca:6", "ac3:2", "ac3:2"];

fn codecs(s: &Streams) -> Vec<(String, Option<u32>, bool)> {
    s.audio
        .iter()
        .map(|t| (t.codec.clone(), t.channels, t.default))
        .collect()
}

async fn add(ff: &Path, probe_bin: &Path, path: &Path) -> Outcome {
    add_track(ff, probe_bin, path, &CancellationToken::new(), || async {}).await
}

#[tokio::test]
async fn a_dts_film_gets_an_ac3_track_after_the_main_one_and_nothing_else_changes() {
    let Some((ff, pr)) = tools("a_dts_film_gets_an_ac3_track").await else {
        return;
    };
    let dir = tmp("audio-track-add");
    let Some(path) = film(&ff, &dir, "Film.MKV", WITH_COMMENTARIES).await else {
        return;
    };
    // A copy that still seeds: a hard link to the same data.
    let seed = dir.join("seed.mkv");
    std::fs::hard_link(&path, &seed).unwrap();
    let old = std::fs::read(&path).unwrap();
    let before = probe(&pr, &path).await.unwrap();

    let outcome = add(&ff, &pr, &path).await;
    let Outcome::Added(what) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(what.contains("AC3 5.1") && what.contains("dts"), "{what}");

    let after = probe(&pr, &path).await.unwrap();
    assert_eq!(
        codecs(&after),
        [
            ("dts".to_string(), Some(6), true),
            ("ac3".to_string(), Some(6), false),
            ("ac3".to_string(), Some(2), false),
            ("ac3".to_string(), Some(2), false),
        ]
    );
    assert_eq!(after.audio[1].language.as_deref(), Some("eng"));
    assert_eq!(
        after.audio[1].title.as_deref(),
        Some("AC3 5.1 (added by Skadi)")
    );
    assert_eq!(
        (after.video, after.subtitles),
        (before.video, before.subtitles)
    );
    assert!((after.duration - before.duration).abs() < 1.0);
    // The seeding copy has the old data, byte for byte.
    assert_eq!(std::fs::read(&seed).unwrap(), old);
    assert!(std::fs::read(&path).unwrap().len() > old.len());
    assert!(!work_path(&path).exists());

    // A second run finds the track and leaves the file alone.
    let new = std::fs::read(&path).unwrap();
    assert!(matches!(add(&ff, &pr, &path).await, Outcome::Skipped(_)));
    assert_eq!(std::fs::read(&path).unwrap(), new);
}

#[tokio::test]
async fn a_film_whose_main_track_plays_is_not_written_again() {
    let Some((ff, pr)) = tools("a_film_whose_main_track_plays").await else {
        return;
    };
    let dir = tmp("audio-track-skip");
    let Some(path) = film(&ff, &dir, "film.mkv", &["ac3:6", "dca:6"]).await else {
        return;
    };
    let old = std::fs::read(&path).unwrap();
    let outcome = add(&ff, &pr, &path).await;
    assert_eq!(
        outcome,
        Outcome::Skipped("phones and TVs decode the main sound track".into())
    );
    assert_eq!(std::fs::read(&path).unwrap(), old);
    assert!(!work_path(&path).exists());
}

/// A stand-in `ffmpeg` that writes half a file and fails.
fn failing_ffmpeg(dir: &Path) -> PathBuf {
    let p = dir.join("failing-ffmpeg");
    std::fs::write(
        &p,
        "#!/bin/sh\nif [ \"$1\" = \"-version\" ]; then exit 0; fi\nfor last; do :; done\necho half > \"$last\"\necho 'Conversion failed!' >&2\nexit 1\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[tokio::test]
async fn a_failed_run_leaves_the_old_file_and_no_partial_one() {
    let Some((ff, pr)) = tools("a_failed_run_leaves_the_old_file").await else {
        return;
    };
    let dir = tmp("audio-track-fail");
    let Some(path) = film(&ff, &dir, "film.mkv", WITH_COMMENTARIES).await else {
        return;
    };
    let old = std::fs::read(&path).unwrap();
    // What a run that a restart cut short left behind.
    std::fs::write(work_path(&path), "stale").unwrap();

    let outcome = add(&failing_ffmpeg(&dir), &pr, &path).await;
    let Outcome::Failed(why) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(why.contains("Conversion failed"), "{why}");
    assert_eq!(std::fs::read(&path).unwrap(), old);
    assert!(!work_path(&path).exists());
}

#[tokio::test]
async fn a_container_that_is_not_mkv_or_mp4_is_skipped() {
    let Some((ff, pr)) = tools("a_container_that_is_not_mkv_or_mp4").await else {
        return;
    };
    let dir = tmp("audio-track-container");
    let Some(mkv) = film(&ff, &dir, "film.mkv", &["dca:6"]).await else {
        return;
    };
    // The same bytes under a name this job does not take.
    let path = dir.join("film.m2ts");
    std::fs::rename(&mkv, &path).unwrap();
    let outcome = add(&ff, &pr, &path).await;
    assert_eq!(
        outcome,
        Outcome::Skipped("the file is m2ts; only MKV and MP4 files get the track".into())
    );
}

#[test]
fn the_first_look_queues_only_files_with_a_track_a_phone_cannot_decode() {
    let audio = |codec: &str| skadi_core::AudioInfo {
        codec: Some(codec.into()),
        ..Default::default()
    };
    let info = |codecs: &[&str]| MediaInfo {
        audio: codecs.first().map(|c| audio(c)),
        audio_tracks: codecs.iter().map(|c| audio(c)).collect(),
        ..Default::default()
    };
    assert!(may_need_track(&info(&["dts", "ac3"])));
    assert!(may_need_track(&info(&["ac3", "truehd"])));
    assert!(!may_need_track(&info(&["ac3", "aac"])));
    assert!(!may_need_track(&info(&[])));
    // An old row: the first track only.
    let mut first_only = info(&["dts"]);
    first_only.audio_tracks.clear();
    assert!(may_need_track(&first_only));
}

/// The records of the live library: `audio` of a Matroska file holds the
/// container's name for the codec, the track list the normal one.
#[test]
fn a_record_with_the_containers_codec_name_is_read_right() {
    let audio = |codec: &str| skadi_core::AudioInfo {
        codec: Some(codec.into()),
        ..Default::default()
    };
    let mkv = Path::new("/lib/film/film.MKV");
    let record = |first: &str, tracks: &[&str]| MediaInfo {
        audio: Some(audio(first)),
        audio_tracks: tracks.iter().map(|c| audio(c)).collect(),
        ..Default::default()
    };
    assert!(is_candidate(&record("A_DTS", &["dts", "ac3", "ac3"]), mkv));
    assert!(is_candidate(&record("A_TRUEHD", &[]), mkv));
    assert!(is_candidate(&record("dts", &[]), mkv));
    assert!(!is_candidate(&record("A_AC3", &[]), mkv));
    assert!(!is_candidate(&record("A_PCM/INT/LIT", &["pcm_s24le"]), mkv));
    assert!(
        !is_candidate(&record("ac3", &["ac3", "dts"]), mkv),
        "DTS is not first"
    );
    assert!(!is_candidate(
        &record("A_DTS", &["dts"]),
        Path::new("/lib/film.m2ts")
    ));
    assert!(!is_candidate(&MediaInfo::default(), mkv));

    assert!(may_need_track(&record("A_DTS", &[])));
    assert!(!may_need_track(&record("A_AC3", &["ac3"])));
}

#[test]
fn one_file_at_a_time_unless_the_setting_says_more() {
    assert_eq!(concurrency(None), 1);
    assert_eq!(concurrency(Some(0)), 1);
    assert_eq!(concurrency(Some(3)), 3);
    assert_eq!(concurrency(Some(40)), MAX_CONCURRENCY);
    for n in 1..=MAX_CONCURRENCY as u32 {
        assert_eq!(GATE_PERMITS % n, 0, "{n} runs share the gate evenly");
    }
}

/// A domain with the files a test gives it.
#[derive(Default)]
struct Films {
    files: Mutex<Vec<(String, PathBuf)>>,
    stored: Mutex<Vec<(String, MediaInfo)>>,
}

#[async_trait]
impl AudioTrackSource for Films {
    fn kind(&self) -> MediaKind {
        MediaKind::Movie
    }

    async fn locate(&self, acquirable_ref: &str) -> Result<Option<Located>> {
        Ok(self
            .files
            .lock()
            .unwrap()
            .iter()
            .find(|(aref, _)| aref == acquirable_ref)
            .map(|(_, path)| Located {
                path: path.clone(),
                title: "Robin's Film (2005)".into(),
            }))
    }

    async fn candidates(&self, _parent: Option<&str>) -> Result<Vec<Candidate>> {
        Ok(self
            .files
            .lock()
            .unwrap()
            .iter()
            .map(|(aref, _)| Candidate {
                acquirable_ref: aref.clone(),
                size_bytes: 1 << 30,
            })
            .collect())
    }

    async fn store_media_info(&self, acquirable_ref: &str, info: MediaInfo) -> Result<()> {
        self.stored
            .lock()
            .unwrap()
            .push((acquirable_ref.to_string(), info));
        Ok(())
    }
}

async fn temp_store() -> Store {
    let path = skadi_core::unique_temp_path("audio-track-store").with_extension("db");
    let store = Store::connect(&format!("sqlite://{}", path.display())).unwrap();
    store.run_migrations().await.unwrap();
    store
}

fn dts_info() -> MediaInfo {
    MediaInfo {
        audio: Some(skadi_core::AudioInfo {
            codec: Some("dts".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_queued_import_is_changed_recorded_and_traced() {
    let Some((ff, pr)) = tools("a_queued_import_is_changed").await else {
        return;
    };
    let dir = tmp("audio-track-pass");
    let Some(path) = film(&ff, &dir, "film.mkv", WITH_COMMENTARIES).await else {
        return;
    };
    let store = temp_store().await;
    let films = Arc::new(Films::default());
    let aref = uuid::Uuid::new_v4().to_string();
    films
        .files
        .lock()
        .unwrap()
        .push((aref.clone(), path.clone()));
    let job = AudioTrackJobRunner::with_tools(store.clone(), films.clone(), ff, pr.clone());

    assert!(queue_if_needed(&store, MediaKind::Movie, &aref, &dts_info()).await);
    // An audiobook, or a file every phone plays, is not queued.
    assert!(!queue_if_needed(&store, MediaKind::Audiobook, "book", &dts_info()).await);
    assert!(!queue_if_needed(&store, MediaKind::Movie, "plays", &MediaInfo::default()).await);

    let report = job.run_pass(&CancellationToken::new()).await;
    assert_eq!(
        report,
        PassReport {
            enabled: true,
            due: 1,
            added: 1,
            ..Default::default()
        }
    );
    assert_eq!(probe(&pr, &path).await.unwrap().audio.len(), 4);

    let row = store.audio_track_job(&aref).await.unwrap().unwrap();
    assert_eq!(row.state, AudioTrackJobState::Done);
    assert!(row.message.unwrap().contains("AC3 5.1"));
    // The edition shows the new file.
    let stored = films.stored.lock().unwrap().clone();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, aref);
    assert_eq!(stored[0].1.audio_tracks.len(), 4);

    let events: Vec<String> = store
        .traces_for(&aref)
        .await
        .unwrap()
        .into_iter()
        .filter(|t| t.stage == "audio_track" && t.kind == "movie")
        .map(|t| t.event)
        .collect();
    assert!(
        events.contains(&"audio_track_started".to_string()),
        "{events:?}"
    );
    assert!(
        events.contains(&"audio_track_added".to_string()),
        "{events:?}"
    );
    // The activity entry is gone when the run ends.
    assert!(skadi_hunter::tracker().try_start("t", MediaKind::Movie, aref.clone()));
    skadi_hunter::tracker().finish(&aref);

    // Nothing is due after it.
    assert_eq!(job.run_pass(&CancellationToken::new()).await.due, 0);
}

#[tokio::test]
async fn the_setting_turns_the_job_off_and_the_queue_waits() {
    let store = temp_store().await;
    let films = Arc::new(Films::default());
    let job = AudioTrackJobRunner::with_tools(
        store.clone(),
        films,
        "/nonexistent/ffmpeg".into(),
        "/nonexistent/ffprobe".into(),
    );
    assert!(queue_if_needed(&store, MediaKind::Movie, "e1", &dts_info()).await);

    store
        .set_config(ENABLED_KEY, "false", ConfigSource::Runtime)
        .await
        .unwrap();
    let off = job.run_pass(&CancellationToken::new()).await;
    assert_eq!(off, PassReport::default());

    // On, but the tools are not there: the row waits and no try is counted.
    store
        .set_config(ENABLED_KEY, "true", ConfigSource::Runtime)
        .await
        .unwrap();
    let on = job.run_pass(&CancellationToken::new()).await;
    assert!(on.enabled && on.tools_missing);
    assert_eq!(on.due, 1);
    let row = store.audio_track_job("e1").await.unwrap().unwrap();
    assert_eq!((row.state, row.attempts), (AudioTrackJobState::Queued, 0));
}

#[tokio::test]
async fn an_item_with_no_file_is_skipped_and_a_failure_is_counted() {
    let Some((ff, pr)) = tools("an_item_with_no_file_is_skipped").await else {
        return;
    };
    let dir = tmp("audio-track-rows");
    let Some(path) = film(&ff, &dir, "film.mkv", WITH_COMMENTARIES).await else {
        return;
    };
    let old = std::fs::read(&path).unwrap();
    let store = temp_store().await;
    let films = Arc::new(Films::default());
    let (gone, fails) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    films
        .files
        .lock()
        .unwrap()
        .push((fails.clone(), path.clone()));
    let job =
        AudioTrackJobRunner::with_tools(store.clone(), films.clone(), failing_ffmpeg(&dir), pr);
    queue_if_needed(&store, MediaKind::Movie, &gone, &dts_info()).await;
    queue_if_needed(&store, MediaKind::Movie, &fails, &dts_info()).await;

    let report = job.run_pass(&CancellationToken::new()).await;
    assert_eq!((report.due, report.skipped, report.failed), (2, 1, 1));

    let row = store.audio_track_job(&gone).await.unwrap().unwrap();
    assert_eq!(row.state, AudioTrackJobState::Skipped);
    let row = store.audio_track_job(&fails).await.unwrap().unwrap();
    assert_eq!((row.state, row.attempts), (AudioTrackJobState::Queued, 1));
    assert!(row.message.unwrap().contains("Conversion failed"));
    assert_eq!(std::fs::read(&path).unwrap(), old);
    assert!(films.stored.lock().unwrap().is_empty());
    let failed = store
        .traces_for(&fails)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.event == "audio_track_failed")
        .unwrap();
    assert!(failed.message.contains("the file is unchanged"));
    assert!(failed.message.contains("tried again in a day"));

    // The failed file waits a day: the next pass has nothing to do.
    assert_eq!(job.run_pass(&CancellationToken::new()).await.due, 0);
}
