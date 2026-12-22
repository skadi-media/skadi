//! What the HLS stream needs to know about a file before it can list its
//! segments (SKADI-T-0811): the length, the audio tracks, and where the
//! video's keyframes are.
//!
//! The video is copied, so a segment can only start on a keyframe. Reading
//! every packet of a film to find them would read the whole file over the
//! network. Instead one `ffprobe` seeks to every [`SEGMENT_SECS`] mark and
//! reads the first video packet there: a seek lands on the keyframe at or
//! before the mark, so the answers are keyframes about a segment apart. Each
//! seek reads one block, not the file.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;

/// The length a segment aims for, in seconds. Real segments start on the
/// keyframe at or before each mark, so they vary around this.
pub const SEGMENT_SECS: f64 = 6.0;

/// How long one probe may take before it is abandoned (a stalled mount).
const PROBE_TIMEOUT: Duration = Duration::from_secs(90);

/// One audio track of the file, in the file's order (`0:a:N` in ffmpeg).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct AudioTrack {
    /// Lowercased codec name (`ac3`, `dts`, `truehd`, `aac`).
    pub codec: String,
    pub channels: Option<u32>,
    pub language: Option<String>,
    /// The track's title, when the file names it ("Director's commentary").
    pub title: Option<String>,
    /// The file flags it as the default track.
    pub default: bool,
}

/// The track a player plays unless told otherwise: the one the file flags
/// as default, else the first. Never "the first one the browser can
/// decode": in a film with DTS first and commentaries after, that would be
/// a commentary (SKADI-T-0811).
#[must_use]
pub fn default_audio(tracks: &[AudioTrack]) -> usize {
    tracks.iter().position(|t| t.default).unwrap_or(0)
}

/// The file as the stream sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    /// Length in seconds.
    pub duration: f64,
    /// Where each segment starts, in the file's own time, ascending. Segment
    /// `i` runs from `cuts[i]` to `cuts[i + 1]` (the last one to the end).
    pub cuts: Vec<f64>,
    pub audio: Vec<AudioTrack>,
}

impl Probe {
    /// How many segments the stream has.
    #[must_use]
    pub fn segments(&self) -> usize {
        self.cuts.len()
    }

    /// The listed length of segment `i`. The first starts at 0 in the
    /// playlist, so a player's clock matches the file's (and so subtitles and
    /// markers line up).
    #[must_use]
    pub fn segment_duration(&self, i: usize) -> f64 {
        let start = if i == 0 { 0.0 } else { self.cuts[i] };
        let end = self.cuts.get(i + 1).copied().unwrap_or(self.duration);
        (end - start).max(0.001)
    }
}

/// Probe `file` with the `ffprobe` at `ffprobe`.
///
/// # Errors
/// A message when ffprobe cannot be run, times out, or finds no video or no
/// length.
pub async fn probe(ffprobe: &Path, file: &Path) -> Result<Probe, String> {
    let info = run(ffprobe, STREAMS_ARGS, file).await?;
    let (duration, audio, has_video) = parse_streams(&info)?;
    if !has_video {
        return Err("the file has no video stream".into());
    }
    let marks = marks(duration);
    let intervals = marks
        .iter()
        .map(|t| format!("{t:.3}%+#1"))
        .collect::<Vec<_>>()
        .join(",");
    let packets = run(
        ffprobe,
        &[
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=p=0",
            "-read_intervals",
            &intervals,
        ],
        file,
    )
    .await?;
    Ok(Probe {
        duration,
        cuts: cut_points(&keyframes(&packets), duration),
        audio,
    })
}

const STREAMS_ARGS: &[&str] = &[
    "-v",
    "error",
    "-show_entries",
    "format=duration:stream=codec_type,codec_name,channels:stream_tags=language,title:stream_disposition=attached_pic,default",
    "-of",
    "json",
];

/// The audio tracks of `file` alone: one header read, no keyframe probe.
///
/// # Errors
/// A message when ffprobe cannot be run or finds no length.
pub async fn audio_tracks(ffprobe: &Path, file: &Path) -> Result<Vec<AudioTrack>, String> {
    let info = run(ffprobe, STREAMS_ARGS, file).await?;
    parse_streams(&info).map(|(_, audio, _)| audio)
}

async fn run(ffprobe: &Path, args: &[&str], file: &Path) -> Result<String, String> {
    let child = tokio::process::Command::new(ffprobe)
        .args(args)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("ffprobe could not be started ({}): {e}", ffprobe.display()))?;
    let out = tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("ffprobe took longer than {}s", PROBE_TIMEOUT.as_secs()))?
        .map_err(|e| format!("ffprobe failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffprobe failed: {}", err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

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

#[derive(Deserialize)]
struct Tags {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
struct Disposition {
    #[serde(default)]
    attached_pic: u8,
    #[serde(default)]
    default: u8,
}

/// The length, the audio tracks, and whether there is a real video stream
/// (not cover art), from ffprobe's JSON.
fn parse_streams(json: &str) -> Result<(f64, Vec<AudioTrack>, bool), String> {
    let out: Output =
        serde_json::from_str(json).map_err(|e| format!("ffprobe gave unreadable JSON: {e}"))?;
    let duration = out
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.trim().parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("ffprobe found no length for the file")?;
    let mut audio = Vec::new();
    let mut has_video = false;
    for s in out.streams {
        match s.codec_type.as_deref() {
            Some("audio") => {
                let (language, title) = s.tags.map_or((None, None), |t| (t.language, t.title));
                audio.push(AudioTrack {
                    codec: s.codec_name.unwrap_or_default().to_ascii_lowercase(),
                    channels: s.channels,
                    language: language.filter(|l| !l.is_empty() && l != "und"),
                    title: title.filter(|t| !t.trim().is_empty()),
                    default: s.disposition.as_ref().is_some_and(|d| d.default == 1),
                });
            }
            Some("video") if s.disposition.is_none_or(|d| d.attached_pic == 0) => {
                has_video = true;
            }
            _ => {}
        }
    }
    Ok((duration, audio, has_video))
}

/// The times to seek to: 0, then every [`SEGMENT_SECS`] before the end.
fn marks(duration: f64) -> Vec<f64> {
    let mut out = Vec::new();
    let mut t = 0.0;
    while t < duration {
        out.push(t);
        t += SEGMENT_SECS;
    }
    out
}

/// The keyframe times in ffprobe's `pts_time,flags` lines.
fn keyframes(csv: &str) -> Vec<f64> {
    csv.lines()
        .filter_map(|l| {
            let mut parts = l.trim().split(',');
            let pts = parts.next()?.trim().parse::<f64>().ok()?;
            let flags = parts.next()?;
            (flags.contains('K') && pts.is_finite()).then_some(pts)
        })
        .collect()
}

/// Segment starts from keyframe times: sorted, without repeats (two marks in
/// one long GOP find the same keyframe), and before the end. A file with no
/// keyframe found is one segment.
fn cut_points(keyframes: &[f64], duration: f64) -> Vec<f64> {
    let mut v: Vec<f64> = keyframes
        .iter()
        .copied()
        .filter(|t| *t >= 0.0 && *t < duration)
        .collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    if v.is_empty() {
        v.push(0.0);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_cover_the_file_every_segment() {
        assert_eq!(marks(13.0), vec![0.0, 6.0, 12.0]);
        assert_eq!(marks(12.0), vec![0.0, 6.0]);
    }

    #[test]
    fn only_keyframes_are_cuts_and_repeats_go() {
        let csv = "0.005000,K_\n4.005000,K_\n4.005000,K_\n5.0,__\n10.005,K_\nN/A,K_\n";
        let k = keyframes(csv);
        assert_eq!(k, vec![0.005, 4.005, 4.005, 10.005]);
        assert_eq!(cut_points(&k, 40.0), vec![0.005, 4.005, 10.005]);
        assert_eq!(cut_points(&[], 40.0), vec![0.0]);
        // A keyframe at or past the end is not a segment.
        assert_eq!(cut_points(&[0.0, 40.0], 40.0), vec![0.0]);
    }

    #[test]
    fn the_first_segment_starts_at_zero_and_the_last_ends_at_the_end() {
        let p = Probe {
            duration: 20.0,
            cuts: vec![0.04, 6.04, 12.04],
            audio: vec![],
        };
        assert_eq!(p.segments(), 3);
        assert!((p.segment_duration(0) - 6.04).abs() < 1e-9);
        assert!((p.segment_duration(1) - 6.0).abs() < 1e-9);
        assert!((p.segment_duration(2) - 7.96).abs() < 1e-9);
    }

    /// Serenity's case (Dylan, 2026-12-22): DTS 5.1 first (the film), two
    /// AC-3 stereo commentaries after, no titles. The default is the film,
    /// never the first track a browser could decode.
    #[test]
    fn the_default_track_is_the_flagged_one_else_the_first() {
        let json = r#"{"streams":[
            {"codec_type":"video","codec_name":"h264"},
            {"codec_type":"audio","codec_name":"dts","channels":6,"disposition":{"default":0}},
            {"codec_type":"audio","codec_name":"ac3","channels":2,"disposition":{"default":0}},
            {"codec_type":"audio","codec_name":"ac3","channels":2,"disposition":{"default":0}}
        ],"format":{"duration":"7000"}}"#;
        let (_, audio, _) = parse_streams(json).unwrap();
        assert_eq!(default_audio(&audio), 0);
        let json = r#"{"streams":[
            {"codec_type":"video","codec_name":"h264"},
            {"codec_type":"audio","codec_name":"ac3","channels":2,"tags":{"title":"Commentary"}},
            {"codec_type":"audio","codec_name":"dts","channels":6,"disposition":{"default":1},"tags":{"title":"Main"}}
        ],"format":{"duration":"7000"}}"#;
        let (_, audio, _) = parse_streams(json).unwrap();
        assert_eq!(default_audio(&audio), 1);
        assert_eq!(audio[0].title.as_deref(), Some("Commentary"));
        assert!(audio[1].default);
        assert_eq!(default_audio(&[]), 0);
    }

    #[test]
    fn streams_skip_cover_art_and_read_audio_tracks() {
        let json = r#"{"streams":[
            {"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}},
            {"codec_type":"audio","codec_name":"AC3","channels":6,"tags":{"language":"eng"}},
            {"codec_type":"audio","codec_name":"dts","channels":6,"tags":{"language":"und"}}
        ],"format":{"duration":"42.5"}}"#;
        let (d, audio, video) = parse_streams(json).unwrap();
        assert!((d - 42.5).abs() < 1e-9);
        assert!(!video, "cover art is not a video stream");
        assert_eq!(audio.len(), 2);
        assert_eq!(audio[0].codec, "ac3");
        assert_eq!(audio[0].language.as_deref(), Some("eng"));
        assert_eq!(audio[1].language, None);
        assert!(parse_streams(r#"{"streams":[],"format":{}}"#).is_err());
    }
}
