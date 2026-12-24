//! Which files need a playable sound track, and the `ffmpeg` run that adds it
//! (SKADI-T-0835, SKADI-A-0007). Pure: no file is read here.

use std::path::Path;

use serde::Deserialize;
use skadi_core::streaming::is_decodable_audio;

/// The most channels the new track has. AC3 holds 5.1 and no more.
pub const MAX_CHANNELS: u32 = 6;

/// One sound track of a file, in the file's order (`0:a:N` in ffmpeg).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    /// Lowercased codec name (`dts`, `truehd`, `ac3`, `aac`).
    pub codec: String,
    pub channels: Option<u32>,
    pub language: Option<String>,
    pub title: Option<String>,
    /// The file flags it as the default track.
    pub default: bool,
    /// The file flags it as a commentary, or its title says so.
    pub commentary: bool,
}

/// A file as this job sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Streams {
    /// Length in seconds.
    pub duration: f64,
    pub audio: Vec<Track>,
    /// Video streams, cover art included.
    pub video: usize,
    pub subtitles: usize,
}

/// The container the new file is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Matroska,
    Mp4,
}

impl Container {
    /// From the file's extension. `None` for a container this job leaves
    /// alone (`m2ts`, `avi`, `ts`): a remux of those is a different job.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "mkv" => Some(Self::Matroska),
            "mp4" | "m4v" => Some(Self::Mp4),
            _ => None,
        }
    }
}

/// The track to add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The main track: the one that is copied to AC3.
    pub main: usize,
    /// Channels of the new track; `None` when the file does not say how many
    /// the main track has.
    pub channels: Option<u32>,
    pub bitrate_kbps: u32,
    pub title: String,
}

impl Plan {
    /// Where the new track goes among the sound tracks: directly after the
    /// main track, ahead of any commentary.
    #[must_use]
    pub fn position(&self) -> usize {
        self.main + 1
    }
}

/// Why a file is left as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    NoAudio,
    /// A phone decodes the main track.
    MainDecodes,
    /// Another track already does the job: same language, as many channels,
    /// not a commentary. Holds the track's place.
    HasPlayable(usize),
}

impl Skip {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Skip::NoAudio => "the file has no sound track".into(),
            Skip::MainDecodes => "phones and TVs decode the main sound track".into(),
            Skip::HasPlayable(i) => format!(
                "sound track {} is already a playable copy of the main track",
                i + 1
            ),
        }
    }
}

/// The track a player plays unless told otherwise: the one the file flags as
/// default, else the first (as `hls::probe::default_audio`, SKADI-T-0811).
#[must_use]
pub fn main_track(tracks: &[Track]) -> usize {
    tracks.iter().position(|t| t.default).unwrap_or(0)
}

/// Does this file need the track?
///
/// It does when a phone cannot decode the main track and no other track
/// stands in for it. A stand-in has the language of the main track, at least
/// as many channels (5.1 is enough for a 7.1 main track) and is not a
/// commentary. A file this job changed has such a track, so it is not changed
/// twice.
pub fn decide(tracks: &[Track]) -> Result<Plan, Skip> {
    if tracks.is_empty() {
        return Err(Skip::NoAudio);
    }
    let main = main_track(tracks);
    let m = &tracks[main];
    if is_decodable_audio(&m.codec) {
        return Err(Skip::MainDecodes);
    }
    let channels = m.channels.map(|c| c.clamp(1, MAX_CHANNELS));
    let stands_in = |t: &Track| {
        is_decodable_audio(&t.codec)
            && !t.commentary
            && t.language == m.language
            && match (t.channels, channels) {
                (_, None) => true,
                (Some(have), Some(want)) => have >= want,
                (None, Some(_)) => false,
            }
    };
    if let Some(i) = tracks
        .iter()
        .enumerate()
        .position(|(i, t)| i != main && stands_in(t))
    {
        return Err(Skip::HasPlayable(i));
    }
    Ok(Plan {
        main,
        channels,
        bitrate_kbps: bitrate_kbps(channels),
        title: format!("AC3 {} (added by Skadi)", layout(channels)),
    })
}

/// The AC3 bitrate for a channel count: the top rate the format has for 5.1,
/// and the usual rates below it.
fn bitrate_kbps(channels: Option<u32>) -> u32 {
    match channels {
        Some(1) => 96,
        Some(2) => 192,
        Some(3..=5) => 448,
        _ => 640,
    }
}

fn layout(channels: Option<u32>) -> String {
    match channels {
        Some(1) => "mono".into(),
        Some(2) => "stereo".into(),
        Some(6) | None => "5.1".into(),
        Some(n) => format!("{n} channels"),
    }
}

/// The `ffmpeg` arguments that write `output`: `input` with the planned track
/// added. Every stream is copied but the new one.
///
/// `-default_mode passthrough`: the Matroska muxer otherwise flags the first
/// subtitle track as default when the file flags none, and a player would
/// then show subtitles nobody asked for.
#[must_use]
pub fn ffmpeg_args(
    input: &Path,
    output: &Path,
    tracks: usize,
    plan: &Plan,
    container: Container,
) -> Vec<String> {
    let at = plan.position();
    let mut a: Vec<String> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
        "-y",
        "-i",
    ]
    .map(String::from)
    .to_vec();
    a.push(input.display().to_string());
    let mut map = |spec: String| {
        a.push("-map".into());
        a.push(spec);
    };
    map("0:v?".into());
    for i in 0..=plan.main {
        map(format!("0:a:{i}"));
    }
    // The main track a second time: this copy is the one that is encoded.
    map(format!("0:a:{}", plan.main));
    for i in plan.main + 1..tracks {
        map(format!("0:a:{i}"));
    }
    map("0:s?".into());
    if container == Container::Matroska {
        // Attachments: the fonts of styled subtitles.
        map("0:t?".into());
    }
    for s in ["-map_metadata", "0", "-map_chapters", "0", "-c", "copy"] {
        a.push(s.into());
    }
    a.push(format!("-c:a:{at}"));
    a.push("ac3".into());
    a.push(format!("-b:a:{at}"));
    a.push(format!("{}k", plan.bitrate_kbps));
    if let Some(ch) = plan.channels {
        a.push(format!("-ac:a:{at}"));
        a.push(ch.to_string());
    }
    a.push(format!("-metadata:s:a:{at}"));
    a.push(format!("title={}", plan.title));
    a.push(format!("-disposition:a:{at}"));
    a.push("0".into());
    match container {
        Container::Matroska => {
            for s in ["-default_mode", "passthrough", "-f", "matroska"] {
                a.push(s.into());
            }
        }
        Container::Mp4 => {
            for s in ["-movflags", "+faststart", "-f", "mp4"] {
                a.push(s.into());
            }
        }
    }
    a.push(output.display().to_string());
    a
}

/// Is `after` the file `before` with the planned track added, and nothing
/// else changed? `Err` says what is wrong.
pub fn check(before: &Streams, after: &Streams, plan: &Plan) -> Result<(), String> {
    if after.video != before.video {
        return Err(format!(
            "the new file has {} video streams, the old one {}",
            after.video, before.video
        ));
    }
    if after.subtitles != before.subtitles {
        return Err(format!(
            "the new file has {} subtitle tracks, the old one {}",
            after.subtitles, before.subtitles
        ));
    }
    if after.audio.len() != before.audio.len() + 1 {
        return Err(format!(
            "the new file has {} sound tracks, not {}",
            after.audio.len(),
            before.audio.len() + 1
        ));
    }
    let at = plan.position();
    let added = &after.audio[at];
    if added.codec != "ac3" {
        return Err(format!("the added track is {}, not ac3", added.codec));
    }
    if added.default {
        return Err("the added track is flagged default".into());
    }
    let kept = after
        .audio
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != at)
        .map(|(_, t)| t);
    for (i, (old, new)) in before.audio.iter().zip(kept).enumerate() {
        if old.codec != new.codec || old.channels != new.channels || old.default != new.default {
            return Err(format!("sound track {} is not as it was", i + 1));
        }
    }
    // A cut-short write is far off; a remux moves the length by frames.
    let slack = (before.duration * 0.01).max(2.0);
    if (after.duration - before.duration).abs() > slack {
        return Err(format!(
            "the new file is {:.0}s long, the old one {:.0}s",
            after.duration, before.duration
        ));
    }
    Ok(())
}

/// The `ffprobe` arguments [`parse`] reads the answer of.
pub const PROBE_ARGS: &[&str] = &[
    "-v",
    "error",
    "-show_entries",
    "format=duration:stream=codec_type,codec_name,channels:stream_tags=language,title:stream_disposition=default,comment,attached_pic",
    "-of",
    "json",
];

#[derive(Deserialize)]
struct Output {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Format {
    #[serde(default)]
    duration: Option<String>,
}

#[derive(Deserialize)]
struct Stream {
    #[serde(default)]
    codec_type: Option<String>,
    #[serde(default)]
    codec_name: Option<String>,
    #[serde(default)]
    channels: Option<u32>,
    #[serde(default)]
    tags: Option<Tags>,
    #[serde(default)]
    disposition: Option<Disposition>,
}

// Matroska tags come in any case (`title`, `TITLE`); ffprobe passes them on.
#[derive(Deserialize)]
struct Tags {
    #[serde(default, alias = "LANGUAGE")]
    language: Option<String>,
    #[serde(default, alias = "TITLE")]
    title: Option<String>,
}

#[derive(Deserialize)]
struct Disposition {
    #[serde(default)]
    default: u8,
    #[serde(default)]
    comment: u8,
}

/// The streams of a file, from ffprobe's JSON.
pub fn parse(json: &str) -> Result<Streams, String> {
    let out: Output =
        serde_json::from_str(json).map_err(|e| format!("ffprobe gave unreadable JSON: {e}"))?;
    let duration = out
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.trim().parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("ffprobe found no length for the file")?;
    let mut streams = Streams {
        duration,
        audio: Vec::new(),
        video: 0,
        subtitles: 0,
    };
    for s in out.streams {
        match s.codec_type.as_deref() {
            Some("audio") => {
                let (language, title) = s.tags.map_or((None, None), |t| (t.language, t.title));
                let title = title.filter(|t| !t.trim().is_empty());
                let flagged = s.disposition.as_ref().is_some_and(|d| d.comment == 1);
                let named = title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains("comment"));
                streams.audio.push(Track {
                    codec: s.codec_name.unwrap_or_default().to_ascii_lowercase(),
                    channels: s.channels,
                    language: language.filter(|l| !l.is_empty() && l != "und"),
                    title,
                    default: s.disposition.as_ref().is_some_and(|d| d.default == 1),
                    commentary: flagged || named,
                });
            }
            Some("video") => streams.video += 1,
            Some("subtitle") => streams.subtitles += 1,
            _ => {}
        }
    }
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec: &str, channels: u32) -> Track {
        Track {
            codec: codec.into(),
            channels: Some(channels),
            language: Some("eng".into()),
            title: None,
            default: false,
            commentary: false,
        }
    }

    fn default(mut t: Track) -> Track {
        t.default = true;
        t
    }

    /// The file that raised it: DTS 5.1, then two stereo AC3 tracks with no
    /// name (the commentaries).
    fn film_with_commentaries() -> Vec<Track> {
        vec![default(track("dts", 6)), track("ac3", 2), track("ac3", 2)]
    }

    #[test]
    fn a_dts_film_with_stereo_commentaries_gets_a_5_1_track_after_the_main_one() {
        let plan = decide(&film_with_commentaries()).unwrap();
        assert_eq!(plan.main, 0);
        assert_eq!(plan.position(), 1);
        assert_eq!(plan.channels, Some(6));
        assert_eq!(plan.bitrate_kbps, 640);
        assert_eq!(plan.title, "AC3 5.1 (added by Skadi)");
    }

    #[test]
    fn a_main_track_a_phone_decodes_is_left_alone() {
        for codec in ["ac3", "eac3", "aac", "flac", "opus"] {
            let tracks = vec![default(track(codec, 6)), track("dts", 6)];
            assert_eq!(decide(&tracks), Err(Skip::MainDecodes), "{codec}");
        }
        assert_eq!(decide(&[]), Err(Skip::NoAudio));
    }

    #[test]
    fn dts_truehd_and_mlp_in_every_form_need_the_track() {
        for codec in ["dts", "dca", "truehd", "mlp"] {
            assert!(decide(&[track(codec, 6)]).is_ok(), "{codec}");
        }
    }

    #[test]
    fn the_main_track_is_the_default_one_not_the_first() {
        let tracks = vec![track("ac3", 2), default(track("truehd", 8))];
        let plan = decide(&tracks).unwrap();
        assert_eq!(plan.main, 1);
        assert_eq!(plan.position(), 2);
        // 7.1 does not fit in AC3: the new track is 5.1.
        assert_eq!(plan.channels, Some(6));
    }

    #[test]
    fn a_file_with_a_real_stand_in_is_left_alone() {
        // The usual "compatibility track" of a remux.
        let tracks = vec![default(track("dts", 6)), track("ac3", 6)];
        assert_eq!(decide(&tracks), Err(Skip::HasPlayable(1)));
        // 5.1 stands in for 7.1: it is all the new track would be.
        let tracks = vec![default(track("truehd", 8)), track("eac3", 6)];
        assert_eq!(decide(&tracks), Err(Skip::HasPlayable(1)));
    }

    #[test]
    fn a_commentary_another_language_or_fewer_channels_is_not_a_stand_in() {
        let mut commentary = track("ac3", 6);
        commentary.commentary = true;
        assert!(decide(&[default(track("dts", 6)), commentary]).is_ok());

        let mut french = track("ac3", 6);
        french.language = Some("fra".into());
        assert!(decide(&[default(track("dts", 6)), french]).is_ok());

        assert!(decide(&[default(track("dts", 6)), track("ac3", 2)]).is_ok());

        let mut unknown = track("ac3", 6);
        unknown.channels = None;
        assert!(decide(&[default(track("dts", 6)), unknown]).is_ok());
    }

    #[test]
    fn a_file_this_job_changed_is_not_changed_again() {
        let mut tracks = film_with_commentaries();
        let plan = decide(&tracks).unwrap();
        let mut added = track("ac3", 6);
        added.title = Some(plan.title.clone());
        tracks.insert(plan.position(), added);
        assert_eq!(decide(&tracks), Err(Skip::HasPlayable(1)));
    }

    #[test]
    fn the_new_track_keeps_the_channels_it_can_and_a_rate_to_match() {
        let of = |ch: u32| decide(&[track("dts", ch)]).unwrap();
        assert_eq!((of(1).channels, of(1).bitrate_kbps), (Some(1), 96));
        assert_eq!((of(2).channels, of(2).bitrate_kbps), (Some(2), 192));
        assert_eq!((of(5).channels, of(5).bitrate_kbps), (Some(5), 448));
        assert_eq!((of(6).channels, of(6).bitrate_kbps), (Some(6), 640));
        assert_eq!((of(8).channels, of(8).bitrate_kbps), (Some(6), 640));
        assert_eq!(of(2).title, "AC3 stereo (added by Skadi)");

        let mut t = track("dts", 6);
        t.channels = None;
        let plan = decide(&[t]).unwrap();
        assert_eq!((plan.channels, plan.bitrate_kbps), (None, 640));
    }

    #[test]
    fn the_run_copies_every_stream_and_encodes_only_the_new_one() {
        let plan = decide(&film_with_commentaries()).unwrap();
        let args = ffmpeg_args(
            Path::new("/lib/film.mkv"),
            Path::new("/lib/.film.skadi-audio.mkv"),
            3,
            &plan,
            Container::Matroska,
        );
        let line = args.join(" ");
        assert!(
            line.contains(
                "-i /lib/film.mkv -map 0:v? -map 0:a:0 -map 0:a:0 -map 0:a:1 -map 0:a:2 -map 0:s? -map 0:t?"
            ),
            "{line}"
        );
        assert!(
            line.contains("-map_metadata 0 -map_chapters 0 -c copy"),
            "{line}"
        );
        assert!(line.contains("-c:a:1 ac3 -b:a:1 640k -ac:a:1 6"), "{line}");
        assert!(line.contains("-disposition:a:1 0"), "{line}");
        assert!(
            line.contains("-default_mode passthrough -f matroska"),
            "{line}"
        );
        assert!(args.contains(&"title=AC3 5.1 (added by Skadi)".to_string()));
        assert_eq!(args.last().unwrap(), "/lib/.film.skadi-audio.mkv");
    }

    #[test]
    fn the_track_goes_after_a_main_track_that_is_not_first() {
        let tracks = vec![track("ac3", 2), default(track("dts", 6)), track("ac3", 2)];
        let plan = decide(&tracks).unwrap();
        let line = ffmpeg_args(
            Path::new("a.mp4"),
            Path::new("b.mp4"),
            3,
            &plan,
            Container::Mp4,
        )
        .join(" ");
        assert!(
            line.contains("-map 0:a:0 -map 0:a:1 -map 0:a:1 -map 0:a:2 -map 0:s? -map_metadata"),
            "{line}"
        );
        assert!(line.contains("-c:a:2 ac3"), "{line}");
        assert!(line.contains("-movflags +faststart -f mp4 b.mp4"), "{line}");
        assert!(!line.contains("0:t?"), "{line}");
    }

    #[test]
    fn only_mkv_and_mp4_files_are_taken() {
        assert_eq!(
            Container::of(Path::new("a/Film.MKV")),
            Some(Container::Matroska)
        );
        assert_eq!(Container::of(Path::new("a/film.mp4")), Some(Container::Mp4));
        assert_eq!(Container::of(Path::new("a/film.m4v")), Some(Container::Mp4));
        assert_eq!(Container::of(Path::new("a/film.m2ts")), None);
        assert_eq!(Container::of(Path::new("a/film.avi")), None);
        assert_eq!(Container::of(Path::new("a/film")), None);
    }

    fn streams(audio: Vec<Track>) -> Streams {
        Streams {
            duration: 7140.0,
            audio,
            video: 1,
            subtitles: 2,
        }
    }

    #[test]
    fn the_check_takes_the_file_with_the_track_added_and_nothing_else() {
        let before = streams(film_with_commentaries());
        let plan = decide(&before.audio).unwrap();
        let mut after = before.clone();
        after.audio.insert(1, track("ac3", 6));
        after.duration += 0.4;
        assert_eq!(check(&before, &after, &plan), Ok(()));

        let mut short = after.clone();
        short.duration = 3000.0;
        assert!(check(&before, &short, &plan).unwrap_err().contains("long"));

        let mut no_subs = after.clone();
        no_subs.subtitles = 1;
        assert!(
            check(&before, &no_subs, &plan)
                .unwrap_err()
                .contains("subtitle")
        );

        let mut no_video = after.clone();
        no_video.video = 0;
        assert!(
            check(&before, &no_video, &plan)
                .unwrap_err()
                .contains("video")
        );

        assert!(
            check(&before, &before, &plan)
                .unwrap_err()
                .contains("sound tracks")
        );

        let mut wrong_place = before.clone();
        wrong_place.audio.push(track("ac3", 6));
        assert!(check(&before, &wrong_place, &plan).is_err());

        let mut lost_default = after.clone();
        lost_default.audio[0].default = false;
        assert!(
            check(&before, &lost_default, &plan)
                .unwrap_err()
                .contains("sound track 1")
        );

        let mut stole_default = after.clone();
        stole_default.audio[1].default = true;
        assert!(
            check(&before, &stole_default, &plan)
                .unwrap_err()
                .contains("default")
        );
    }

    #[test]
    fn ffprobe_json_gives_the_tracks_and_marks_commentaries() {
        let json = r#"{
          "streams": [
            {"codec_name":"hevc","codec_type":"video","disposition":{"default":1,"comment":0,"attached_pic":0}},
            {"codec_name":"dts","codec_type":"audio","channels":6,
             "disposition":{"default":1,"comment":0},"tags":{"language":"eng"}},
            {"codec_name":"ac3","codec_type":"audio","channels":2,
             "disposition":{"default":0,"comment":0},"tags":{"language":"eng","title":"Director's Commentary"}},
            {"codec_name":"ac3","codec_type":"audio","channels":2,
             "disposition":{"default":0,"comment":1},"tags":{"LANGUAGE":"und","TITLE":" "}},
            {"codec_name":"hdmv_pgs_subtitle","codec_type":"subtitle","tags":{"language":"eng"}},
            {"codec_name":"ttf","codec_type":"attachment"}
          ],
          "format": {"duration":"7140.512000"}
        }"#;
        let s = parse(json).unwrap();
        assert_eq!((s.video, s.subtitles, s.audio.len()), (1, 1, 3));
        assert!((s.duration - 7140.512).abs() < 1e-6);
        assert_eq!(s.audio[0].codec, "dts");
        assert!(s.audio[0].default && !s.audio[0].commentary);
        assert!(s.audio[1].commentary, "named a commentary");
        assert!(s.audio[2].commentary, "flagged a commentary");
        assert_eq!(s.audio[2].language, None);
        assert_eq!(s.audio[2].title, None);
        assert!(parse(r#"{"streams":[]}"#).is_err());
    }
}
