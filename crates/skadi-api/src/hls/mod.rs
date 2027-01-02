//! Browser audio: an HLS stream of a library video with its audio converted
//! to stereo AAC (SKADI-T-0811, COLLIERY-I-0723).
//!
//! Browsers do not decode AC3, E-AC3, DTS or TrueHD, so such a file plays
//! without sound from `…/video`. This stream copies the video untouched and
//! converts one audio track to stereo AAC, in MPEG-TS segments of about
//! [`SEGMENT_SECS`] seconds that start on the file's keyframes.
//!
//! - The playlist lists every segment from the start ([`probe`] finds where
//!   they start). Nothing is made until a segment is asked for.
//! - A segment is made by an `ffmpeg` that starts at that segment and runs on
//!   from there. A request for a segment far from any running `ffmpeg` (a
//!   seek) starts a new one there. An `ffmpeg` stops when it is
//!   [`AHEAD`] segments past what was last asked of it, and when no one has
//!   asked its file for a segment for [`ENCODER_IDLE`].
//! - Viewers of the same file and track share one set of segments.
//! - Segments live in a scratch folder on local disk, never under the
//!   library. A session's segments go when its viewer ends playback (the last
//!   viewer of a file), and a sweep deletes segments older than the idle
//!   limit and the segments of sessions not heard from in that time. Startup
//!   clears the folder.
//! - The folder has a size cap and a free-space floor: past the cap the
//!   oldest segments go; under the floor no `ffmpeg` starts, and the answer
//!   says why.

mod mkv_index;
pub mod probe;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

pub use probe::{AudioTrack, Probe, SEGMENT_SECS};
use skadi_store::{StreamProbeKey, StreamProbeRepo};

use crate::error::ErrorBody;

/// The folder under the scratch root this feature works in. It alone is
/// cleared at start, so the root may be shared (the download buffer).
pub const WORK_DIR: &str = ".skadi-hls";

/// At most this many `ffmpeg`s per file and track: a viewer and one who has
/// jumped elsewhere.
const PER_STREAM_ENCODERS: usize = 2;
/// A request at most this many segments past an `ffmpeg`'s progress waits
/// for it rather than starting another.
const NEAR: usize = 3;
/// An `ffmpeg` this many segments past the last one asked of it stops.
pub const AHEAD: usize = 10;
/// After serving segment `n`, make sure the next this many are made or on
/// their way.
const PREFETCH: usize = 4;
/// An `ffmpeg` whose file no one asked for a segment in this long stops.
pub const ENCODER_IDLE: Duration = Duration::from_secs(45);
/// How long a request waits for its segment.
const SEGMENT_WAIT: Duration = Duration::from_secs(30);
/// An `ffmpeg` asked for within this long is not stopped to make room for
/// another stream.
const BUSY_GRACE: Duration = Duration::from_secs(10);
/// Probes kept in memory, by file.
const PROBE_CACHE: usize = 32;
/// The sweep runs every this many ticks of the one-second loop.
const SWEEP_EVERY_TICKS: u32 = 30;
/// Seek this far past a segment's keyframe. ffmpeg seeks a stream with
/// B-frames about 0.13 s before the time asked, which would land on the
/// keyframe before; past it by this, the seek lands on the segment's own.
const SEEK_PAD: f64 = 0.15;

/// How the `segment` muxer reads `-segment_times` (SKADI-T-0811). Up to
/// ffmpeg 5 they are timestamps; from ffmpeg 6 (commit 01f46f18db, January
/// 2023) they are durations from the first video packet. The image's ffmpeg
/// is 7.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutTimes {
    /// ffmpeg 5 and before.
    Absolute,
    /// ffmpeg 6 and after (and a build that does not name a release).
    FromStart,
}

/// The major version in `ffmpeg -version`'s first line (`ffmpeg version
/// 7.1.1 …`, `n7.1`, `8.0.1-3ubuntu2`); `None` for a git build (`N-…`).
#[must_use]
pub fn ffmpeg_major(version_line: &str) -> Option<u32> {
    let v = version_line.split_whitespace().nth(2)?;
    let v = v.strip_prefix('n').unwrap_or(v);
    let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl CutTimes {
    /// From the major version of the ffmpeg in use.
    #[must_use]
    pub fn for_major(major: Option<u32>) -> Self {
        match major {
            Some(m) if m < 6 => CutTimes::Absolute,
            _ => CutTimes::FromStart,
        }
    }
}

/// Where and how the stream works.
#[derive(Clone, Debug)]
pub struct HlsSettings {
    /// The work folder (`…/.skadi-hls`), cleared at start.
    pub dir: PathBuf,
    /// Segments and sessions older than this are swept.
    pub idle: Duration,
    /// Size cap of the work folder in bytes; `0` is no cap.
    pub max_bytes: u64,
    /// Free space to keep on the folder's disk; `0` is no floor.
    pub min_free_bytes: u64,
    /// `ffmpeg`s running at once over all streams.
    pub max_encoders: usize,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl HlsSettings {
    /// The work folder: under `setting` when it is set, else under the
    /// download buffer (`buffer`, the daemon's `SKADI_WORKER_BUFFER_DIR`) when
    /// that is set, else under the system's temporary folder.
    #[must_use]
    pub fn work_dir(setting: Option<&Path>, buffer: Option<&str>) -> PathBuf {
        let root = setting
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| {
                buffer
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(std::env::temp_dir);
        root.join(WORK_DIR)
    }

    /// From the `playback.*` settings, and the download buffer of this
    /// process's environment.
    ///
    /// # Errors
    /// A setting that cannot be read.
    pub fn from_config(view: &skadi_config::ConfigView) -> Result<Self, skadi_config::ConfigError> {
        let gb = |k: &str| view.get_u64(k).map(|v| v.saturating_mul(1_000_000_000));
        Ok(Self {
            dir: Self::work_dir(
                view.get_path("playback.hls_dir")?.as_deref(),
                std::env::var("SKADI_WORKER_BUFFER_DIR").ok().as_deref(),
            ),
            idle: Duration::from_secs(view.get_u64("playback.hls_idle_mins")?.max(1) * 60),
            max_bytes: gb("playback.hls_max_gb")?,
            min_free_bytes: gb("playback.hls_min_free_gb")?,
            max_encoders: usize::try_from(view.get_u64("playback.hls_max_streams")?.max(1))
                .unwrap_or(usize::MAX),
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        })
    }
}

/// The query of the stream routes.
#[derive(Debug, Default, serde::Deserialize)]
pub struct StreamQuery {
    /// The audio track, in the file's order (`0:a:N`); default the one the
    /// file flags as default, else the first.
    pub audio: Option<usize>,
    /// The playlist's session; a new one when absent. A player that names
    /// its own can end it later without reading a header.
    pub session: Option<String>,
    /// The key the request was sent with, copied into segment addresses for
    /// a player that cannot set headers.
    pub apikey: Option<String>,
}

fn parse_session(s: &str) -> Result<Uuid, HlsError> {
    Uuid::parse_str(s).map_err(|_| HlsError::NotFound(format!("no stream session {s}")))
}

/// `"12.ts"` → 12.
fn parse_segment(s: &str) -> Result<usize, HlsError> {
    s.strip_suffix(".ts")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| HlsError::NotFound(format!("no segment {s}")))
}

fn off() -> Response {
    HlsError::Unavailable("browser audio streams are off on this server".into()).into_response()
}

/// The playlist route of a domain, after its member-aware lookup of `file`.
pub async fn serve_playlist(hls: Option<&HlsService>, file: &Path, q: &StreamQuery) -> Response {
    let Some(hls) = hls else { return off() };
    let session = match q.session.as_deref().map(parse_session).transpose() {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    hls.playlist(file, q.audio, session, q.apikey.as_deref())
        .await
}

/// The audio-tracks route of a domain (`…/audio-tracks`), after its
/// member-aware lookup of `file`: each track with its codec, channels,
/// language, title and default flag, in the file's order (the `audio`
/// index of the stream), so a player can name a commentary and knows which
/// track the file means to be played (SKADI-T-0811).
pub async fn serve_tracks(hls: Option<&HlsService>, file: &Path) -> Response {
    let Some(hls) = hls else { return off() };
    match probe::audio_tracks(&hls.settings.ffprobe, file).await {
        Ok(tracks) => Json(
            tracks
                .into_iter()
                .enumerate()
                .map(|(index, t)| TrackDto { index, track: t })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => HlsError::Failed(e).into_response(),
    }
}

/// One audio track as `…/audio-tracks` lists it.
#[derive(serde::Serialize)]
struct TrackDto {
    index: usize,
    #[serde(flatten)]
    track: AudioTrack,
}

/// The segment route of a domain (`{session}/{segment}`), after its
/// member-aware lookup of `file`.
pub async fn serve_segment(
    hls: Option<&HlsService>,
    file: &Path,
    session: &str,
    segment: &str,
    q: &StreamQuery,
    headers: &HeaderMap,
) -> Response {
    let Some(hls) = hls else { return off() };
    let parsed = parse_session(session).and_then(|s| Ok((s, parse_segment(segment)?)));
    match parsed {
        Ok((session, n)) => hls.segment(file, q.audio, session, n, headers).await,
        Err(e) => e.into_response(),
    }
}

/// The end route of a domain (`{session}/end`): 204, also for a session
/// already ended.
#[must_use]
pub fn serve_end(hls: Option<&HlsService>, session: &str) -> Response {
    let Some(hls) = hls else { return off() };
    match parse_session(session) {
        Ok(s) => {
            hls.end(s);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// A file and one of its audio tracks: what a set of segments is made from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StreamKey {
    file: PathBuf,
    audio: usize,
}

struct Stream {
    dir: PathBuf,
    probe: Arc<Probe>,
    encoders: Vec<Encoder>,
    sessions: HashSet<Uuid>,
    last_request: Instant,
    /// Why the last `ffmpeg` of this stream failed.
    failure: Option<String>,
}

struct Encoder {
    id: u64,
    child: tokio::process::Child,
    run_dir: PathBuf,
    /// The first segment it makes.
    start: usize,
    /// Segments before this are done and moved to the stream folder.
    produced: usize,
    /// The highest segment asked of it.
    wanted: usize,
    last_wanted: Instant,
}

struct Session {
    key: StreamKey,
    last_seen: Instant,
}

struct CachedProbe {
    stamp: (u64, Option<SystemTime>),
    probe: Arc<Probe>,
    used: Instant,
}

#[derive(Default)]
struct State {
    streams: HashMap<StreamKey, Stream>,
    sessions: HashMap<Uuid, Session>,
    probes: HashMap<PathBuf, CachedProbe>,
    next_id: u64,
}

/// The stream service, shared by the movie and TV routes.
#[derive(Clone)]
pub struct HlsService {
    settings: Arc<HlsSettings>,
    state: Arc<Mutex<State>>,
    /// Asked of the ffmpeg once, before its first run.
    cut_times: Arc<tokio::sync::OnceCell<CutTimes>>,
    /// Where probes are kept over a restart; `None` keeps them in memory only.
    saved: Option<Arc<dyn StreamProbeRepo>>,
}

/// Why a stream request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsError {
    /// 404: no such segment, track or file.
    NotFound(String),
    /// 503: the disk is full or too many streams run; try again later.
    Unavailable(String),
    /// 500: ffprobe or ffmpeg failed.
    Failed(String),
}

impl IntoResponse for HlsError {
    fn into_response(self) -> Response {
        let (status, error, message) = match self {
            HlsError::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m),
            HlsError::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", m),
            HlsError::Failed(m) => (StatusCode::INTERNAL_SERVER_ERROR, "stream_failed", m),
        };
        let body = ErrorBody {
            error,
            message,
            field: None,
        };
        (status, Json(body)).into_response()
    }
}

/// The file as the store knows it; `None` (not saved) where the system gives
/// no modification time.
fn probe_key(file: &Path, meta: &std::fs::Metadata) -> Option<StreamProbeKey> {
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    Some(StreamProbeKey {
        path: file.to_str()?.to_string(),
        size_bytes: i64::try_from(meta.len()).ok()?,
        mtime_ms: i64::try_from(mtime.as_millis()).ok()?,
    })
}

/// The name of segment `n` in a stream folder.
fn segment_name(n: usize) -> String {
    format!("{n:05}.ts")
}

/// The name `ffmpeg` gives segment `n` in its run folder.
fn run_segment_name(n: usize) -> String {
    format!("seg_{n:05}.ts")
}

impl HlsService {
    /// A service working in `settings.dir`, which is cleared now: segments
    /// left by a crash go at start.
    #[must_use]
    pub fn new(settings: HlsSettings) -> Self {
        clear_dir(&settings.dir);
        if let Err(e) = std::fs::create_dir_all(&settings.dir) {
            tracing::warn!(dir = %settings.dir.display(), error = %e, "could not create the stream folder");
        }
        tracing::info!(dir = %settings.dir.display(), "browser audio stream folder");
        Self {
            settings: Arc::new(settings),
            state: Arc::new(Mutex::new(State::default())),
            cut_times: Arc::new(tokio::sync::OnceCell::new()),
            saved: None,
        }
    }

    /// Keep what a probe finds in `repo`, so a file is probed once and not
    /// once per restart (SKADI-T-0840).
    #[must_use]
    pub fn with_saved_probes(mut self, repo: Arc<dyn StreamProbeRepo>) -> Self {
        self.saved = Some(repo);
        self
    }

    /// How this ffmpeg reads `-segment_times`, from its version.
    async fn cut_times(&self) -> CutTimes {
        *self
            .cut_times
            .get_or_init(|| async {
                let out = tokio::process::Command::new(&self.settings.ffmpeg)
                    .arg("-version")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .output()
                    .await;
                let line = out
                    .ok()
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string()
                    })
                    .unwrap_or_default();
                let major = ffmpeg_major(&line);
                let times = CutTimes::for_major(major);
                tracing::info!(version = %line, ?times, "stream ffmpeg");
                times
            })
            .await
    }

    /// The settings in use.
    #[must_use]
    pub fn settings(&self) -> &HlsSettings {
        &self.settings
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The probe of `file`: from memory or the store when the file has not
    /// changed, else made now.
    async fn probe(&self, file: &Path) -> Result<Arc<Probe>, HlsError> {
        let meta = tokio::fs::metadata(file)
            .await
            .map_err(|e| HlsError::NotFound(format!("video file missing: {e}")))?;
        let stamp = (meta.len(), meta.modified().ok());
        {
            let mut st = self.lock();
            if let Some(c) = st.probes.get_mut(file)
                && c.stamp == stamp
            {
                c.used = Instant::now();
                return Ok(c.probe.clone());
            }
        }
        let key = probe_key(file, &meta);
        let probe = match self.saved_probe(key.as_ref()).await {
            Some(p) => Arc::new(p),
            None => {
                let p = probe::probe(&self.settings.ffprobe, file)
                    .await
                    .map_err(HlsError::Failed)?;
                self.save_probe(key.as_ref(), &p).await;
                Arc::new(p)
            }
        };
        let mut st = self.lock();
        if st.probes.len() >= PROBE_CACHE
            && let Some(oldest) = st
                .probes
                .iter()
                .min_by_key(|(_, c)| c.used)
                .map(|(k, _)| k.clone())
        {
            st.probes.remove(&oldest);
        }
        st.probes.insert(
            file.to_path_buf(),
            CachedProbe {
                stamp,
                probe: probe.clone(),
                used: Instant::now(),
            },
        );
        Ok(probe)
    }

    /// The stored probe for `key`. The store is a cache: an error or a row
    /// this version cannot read is a miss.
    async fn saved_probe(&self, key: Option<&StreamProbeKey>) -> Option<Probe> {
        let found = match self.saved.as_ref()?.stream_probe(key?).await {
            Ok(v) => v?,
            Err(e) => {
                tracing::warn!(error = %e, "could not read a saved stream probe");
                return None;
            }
        };
        serde_json::from_value::<Probe>(found)
            .ok()
            .filter(|p| !p.cuts.is_empty())
    }

    async fn save_probe(&self, key: Option<&StreamProbeKey>, probe: &Probe) {
        let (Some(repo), Some(key)) = (self.saved.as_ref(), key) else {
            return;
        };
        let saved = match serde_json::to_value(probe) {
            Ok(v) => repo
                .save_stream_probe(key, &v)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = saved {
            tracing::warn!(error, "could not save a stream probe");
        }
    }

    /// `GET …/stream.m3u8`: the playlist of `file` with audio track `audio`,
    /// for `session` (a new one when `None`). Segment addresses are relative
    /// (`stream/{session}/{n}.ts`) and carry `audio` and, when given, the
    /// `apikey` the playlist was fetched with, for a player that cannot set
    /// headers.
    pub async fn playlist(
        &self,
        file: &Path,
        audio: Option<usize>,
        session: Option<Uuid>,
        apikey: Option<&str>,
    ) -> Response {
        let probe = match self.probe(file).await {
            Ok(p) => p,
            Err(e) => return e.into_response(),
        };
        // Unasked, the file's default track: never the first one a browser
        // could decode, which can be a commentary.
        let audio = audio.unwrap_or_else(|| probe::default_audio(&probe.audio));
        if audio >= probe.audio.len() {
            return HlsError::NotFound(format!(
                "no audio track {audio}: the file has {}",
                probe.audio.len()
            ))
            .into_response();
        }
        let session = session.unwrap_or_else(Uuid::new_v4);
        {
            let mut st = self.lock();
            self.bind(
                &mut st,
                session,
                StreamKey {
                    file: file.to_path_buf(),
                    audio,
                },
                &probe,
            );
        }
        let mut query = format!("audio={audio}");
        if let Some(k) = apikey.filter(|k| !k.is_empty()) {
            query.push_str("&apikey=");
            query.push_str(&urlencode(k));
        }
        let body = render_playlist(&probe, &format!("stream/{session}"), &query);
        (
            [
                (header::CONTENT_TYPE, "application/vnd.apple.mpegurl"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            [("x-skadi-stream-session", session.to_string())],
            body,
        )
            .into_response()
    }

    /// `GET …/stream/{session}/{n}.ts`: segment `n`, made now if it is not
    /// made yet.
    pub async fn segment(
        &self,
        file: &Path,
        audio: Option<usize>,
        session: Uuid,
        n: usize,
        headers: &HeaderMap,
    ) -> Response {
        let audio = match audio {
            Some(a) => a,
            None => match self.probe(file).await {
                Ok(p) => probe::default_audio(&p.audio),
                Err(e) => return e.into_response(),
            },
        };
        match self.segment_path(file, audio, session, n).await {
            Ok(path) => match crate::ranged::serve_file_range(&path, headers, "segment").await {
                Ok(r) => r,
                Err(e) => e.into_response(),
            },
            Err(e) => e.into_response(),
        }
    }

    /// The path of segment `n`, once it is made.
    ///
    /// # Errors
    /// [`HlsError`] when the track or segment does not exist, `ffmpeg` fails,
    /// or the disk or the stream cap says no.
    pub async fn segment_path(
        &self,
        file: &Path,
        audio: usize,
        session: Uuid,
        n: usize,
    ) -> Result<PathBuf, HlsError> {
        let probe = self.probe(file).await?;
        if audio >= probe.audio.len() {
            return Err(HlsError::NotFound(format!("no audio track {audio}")));
        }
        if n >= probe.segments() {
            return Err(HlsError::NotFound(format!(
                "no segment {n}: the stream has {}",
                probe.segments()
            )));
        }
        let key = StreamKey {
            file: file.to_path_buf(),
            audio,
        };
        let cut_times = self.cut_times().await;
        let deadline = Instant::now() + SEGMENT_WAIT;
        let mut started: Option<u64> = None;
        loop {
            {
                let mut st = self.lock();
                self.bind(&mut st, session, key.clone(), &probe);
                let s = st.streams.get_mut(&key).expect("bound above");
                harvest(s);
                s.last_request = Instant::now();
                let path = s.dir.join(segment_name(n));
                note_wanted(s, n);
                if path.exists() {
                    self.prefetch(&mut st, &key, n, cut_times);
                    return Ok(path);
                }
                let s = st.streams.get_mut(&key).expect("bound above");
                let covered = s
                    .encoders
                    .iter()
                    .any(|e| e.start <= n && n <= e.produced + NEAR);
                if !covered {
                    if let Some(id) = started {
                        // Ours stopped without making the segment.
                        let why = s
                            .failure
                            .clone()
                            .unwrap_or_else(|| format!("ffmpeg {id} stopped before segment {n}"));
                        return Err(HlsError::Failed(why));
                    }
                    started = Some(self.start_encoder(&mut st, &key, n, cut_times)?);
                }
            }
            if Instant::now() >= deadline {
                return Err(HlsError::Unavailable(format!(
                    "segment {n} was not ready in {}s",
                    SEGMENT_WAIT.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `POST …/stream/{session}/end`: the viewer stopped. When no other
    /// session plays the same file and track, its `ffmpeg`s stop and its
    /// segments are deleted. An unknown session is already ended.
    pub fn end(&self, session: Uuid) {
        let mut st = self.lock();
        if let Some(s) = st.sessions.remove(&session) {
            release(&mut st, &s.key, session);
        }
    }

    /// Point `session` at `key`, making the stream when it is new. A session
    /// that played another file or track leaves it.
    fn bind(&self, st: &mut State, session: Uuid, key: StreamKey, probe: &Arc<Probe>) {
        let now = Instant::now();
        let previous = st.sessions.insert(
            session,
            Session {
                key: key.clone(),
                last_seen: now,
            },
        );
        if let Some(prev) = previous
            && prev.key != key
        {
            release(st, &prev.key, session);
        }
        if !st.streams.contains_key(&key) {
            st.next_id += 1;
            let dir = self.settings.dir.join(format!("s{}", st.next_id));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                tracing::warn!(dir = %dir.display(), error = %e, "could not create a stream folder");
            }
            st.streams.insert(
                key.clone(),
                Stream {
                    dir,
                    probe: probe.clone(),
                    encoders: Vec::new(),
                    sessions: HashSet::new(),
                    last_request: now,
                    failure: None,
                },
            );
        }
        let s = st.streams.get_mut(&key).expect("inserted above");
        s.probe = probe.clone();
        s.sessions.insert(session);
    }

    /// After serving `n`, start an `ffmpeg` for the first of the next
    /// [`PREFETCH`] segments that is neither made nor on its way.
    fn prefetch(&self, st: &mut State, key: &StreamKey, n: usize, cut_times: CutTimes) {
        let Some(s) = st.streams.get(key) else { return };
        let last = (n + PREFETCH).min(s.probe.segments().saturating_sub(1));
        let missing = (n + 1..=last).find(|m| {
            !s.dir.join(segment_name(*m)).exists()
                // An ffmpeg working towards it will get there.
                && !s
                    .encoders
                    .iter()
                    .any(|e| e.start <= *m && *m <= e.produced + PREFETCH + NEAR)
        });
        if let Some(m) = missing
            && let Err(e) = self.start_encoder(st, key, m, cut_times)
        {
            tracing::debug!(segment = m, error = ?e, "no prefetch");
        }
    }

    /// Start an `ffmpeg` making segments from `n` on. Makes room under the
    /// per-file and overall caps by stopping the `ffmpeg` asked for least
    /// recently.
    fn start_encoder(
        &self,
        st: &mut State,
        key: &StreamKey,
        n: usize,
        cut_times: CutTimes,
    ) -> Result<u64, HlsError> {
        let set = &self.settings;
        if set.min_free_bytes > 0
            && let Some(free) = skadi_importer::available_space(&set.dir)
            && free < set.min_free_bytes
        {
            return Err(HlsError::Unavailable(format!(
                "the stream folder's disk has {} GB free, under its floor of {} GB",
                free / 1_000_000_000,
                set.min_free_bytes / 1_000_000_000
            )));
        }
        if set.max_bytes > 0 && dir_size(&set.dir) >= set.max_bytes {
            evict_oldest(&set.dir, set.max_bytes / 10 * 8);
            if dir_size(&set.dir) >= set.max_bytes {
                return Err(HlsError::Unavailable(format!(
                    "the stream folder is full ({} GB cap)",
                    set.max_bytes / 1_000_000_000
                )));
            }
        }
        // Per file.
        if let Some(s) = st.streams.get_mut(key)
            && s.encoders.len() >= PER_STREAM_ENCODERS
            && let Some(i) = s
                .encoders
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_wanted)
                .map(|(i, _)| i)
        {
            stop(s.encoders.remove(i));
        }
        // Overall.
        let running: usize = st.streams.values().map(|s| s.encoders.len()).sum();
        if running >= set.max_encoders {
            let now = Instant::now();
            let victim = st
                .streams
                .iter()
                .flat_map(|(k, s)| {
                    s.encoders
                        .iter()
                        .map(move |e| (k.clone(), e.id, e.last_wanted))
                })
                .filter(|(_, _, t)| now.duration_since(*t) >= BUSY_GRACE)
                .min_by_key(|(_, _, t)| *t);
            match victim {
                Some((k, id, _)) => {
                    if let Some(s) = st.streams.get_mut(&k)
                        && let Some(i) = s.encoders.iter().position(|e| e.id == id)
                    {
                        stop(s.encoders.remove(i));
                    }
                }
                None => {
                    return Err(HlsError::Unavailable(format!(
                        "{} streams are being converted; try again shortly",
                        set.max_encoders
                    )));
                }
            }
        }
        st.next_id += 1;
        let id = st.next_id;
        let s = st
            .streams
            .get_mut(key)
            .ok_or_else(|| HlsError::NotFound("the stream ended".into()))?;
        let run_dir = s.dir.join(format!("run{id}"));
        std::fs::create_dir_all(&run_dir).map_err(|e| {
            HlsError::Failed(format!("could not create {}: {e}", run_dir.display()))
        })?;
        let log = std::fs::File::create(run_dir.join("ffmpeg.log"))
            .map_err(|e| HlsError::Failed(format!("could not create the ffmpeg log: {e}")))?;
        let args = ffmpeg_args(&s.probe, &key.file, key.audio, n, &run_dir, cut_times);
        let child = tokio::process::Command::new(&set.ffmpeg)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&run_dir);
                HlsError::Failed(format!(
                    "ffmpeg could not be started ({}): {e}",
                    set.ffmpeg.display()
                ))
            })?;
        tracing::debug!(file = %key.file.display(), audio = key.audio, segment = n, encoder = id, "stream ffmpeg started");
        s.failure = None;
        s.encoders.push(Encoder {
            id,
            child,
            run_dir,
            start: n,
            produced: n,
            wanted: n,
            last_wanted: Instant::now(),
        });
        Ok(id)
    }

    /// Every second: move finished segments into place and stop `ffmpeg`s
    /// that are far enough ahead or whose file no one is watching.
    pub fn tick(&self) {
        let mut st = self.lock();
        let now = Instant::now();
        for s in st.streams.values_mut() {
            harvest(s);
            let idle = now.duration_since(s.last_request) >= ENCODER_IDLE;
            let mut i = 0;
            while i < s.encoders.len() {
                let e = &s.encoders[i];
                if idle || e.produced > e.wanted + AHEAD {
                    stop(s.encoders.remove(i));
                } else {
                    i += 1;
                }
            }
        }
    }

    /// The sweep: sessions not heard from in the idle limit end, segments
    /// older than it are deleted, folders no stream owns are deleted, and the
    /// folder is brought under its cap. Under the free-space floor every
    /// `ffmpeg` stops.
    pub fn sweep(&self) {
        let mut st = self.lock();
        let now = Instant::now();
        let idle = self.settings.idle;
        let stale: Vec<Uuid> = st
            .sessions
            .iter()
            .filter(|(_, s)| now.duration_since(s.last_seen) >= idle)
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            if let Some(s) = st.sessions.remove(&id) {
                release(&mut st, &s.key, id);
            }
        }
        let cutoff = SystemTime::now().checked_sub(idle);
        let mut owned: HashSet<PathBuf> = HashSet::new();
        for s in st.streams.values() {
            owned.insert(s.dir.clone());
            if let Some(cutoff) = cutoff {
                delete_older(&s.dir, cutoff);
            }
            // A run folder no live ffmpeg owns.
            let runs: HashSet<PathBuf> = s.encoders.iter().map(|e| e.run_dir.clone()).collect();
            for entry in std::fs::read_dir(&s.dir).into_iter().flatten().flatten() {
                let p = entry.path();
                if p.is_dir() && !runs.contains(&p) {
                    let _ = std::fs::remove_dir_all(&p);
                }
            }
        }
        for entry in std::fs::read_dir(&self.settings.dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            let p = entry.path();
            if !owned.contains(&p) {
                remove_any(&p);
            }
        }
        if self.settings.max_bytes > 0 && dir_size(&self.settings.dir) > self.settings.max_bytes {
            evict_oldest(&self.settings.dir, self.settings.max_bytes / 10 * 8);
        }
        if self.settings.min_free_bytes > 0
            && let Some(free) = skadi_importer::available_space(&self.settings.dir)
            && free < self.settings.min_free_bytes
        {
            let mut stopped = 0;
            for s in st.streams.values_mut() {
                for e in s.encoders.drain(..) {
                    stop(e);
                    stopped += 1;
                }
            }
            if stopped > 0 {
                tracing::warn!(
                    stopped,
                    free,
                    "stream folder disk under its floor: ffmpeg stopped"
                );
            }
        }
    }

    /// Stop every `ffmpeg` and clear the folder (daemon shutdown).
    pub fn shutdown(&self) {
        let mut st = self.lock();
        for (_, s) in st.streams.drain() {
            for e in s.encoders {
                stop(e);
            }
        }
        st.sessions.clear();
        clear_dir(&self.settings.dir);
    }

    /// The loop the daemon runs: [`tick`](Self::tick) every second,
    /// [`sweep`](Self::sweep) every 30, [`shutdown`](Self::shutdown) on
    /// cancel.
    pub async fn run(self, cancel: tokio_util::sync::CancellationToken) {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut n: u32 = 0;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    self.tick();
                    n = n.wrapping_add(1);
                    if n.is_multiple_of(SWEEP_EVERY_TICKS) {
                        self.sweep();
                    }
                }
            }
        }
        self.shutdown();
    }

    /// How many `ffmpeg`s run (tests, diagnostics).
    #[must_use]
    pub fn running_encoders(&self) -> usize {
        self.lock().streams.values().map(|s| s.encoders.len()).sum()
    }

    /// How many sessions are open (tests, diagnostics).
    #[must_use]
    pub fn sessions(&self) -> usize {
        self.lock().sessions.len()
    }

    /// The folder of the stream of `file` and `audio`, if one is open.
    #[must_use]
    pub fn stream_dir(&self, file: &Path, audio: usize) -> Option<PathBuf> {
        self.lock()
            .streams
            .get(&StreamKey {
                file: file.to_path_buf(),
                audio,
            })
            .map(|s| s.dir.clone())
    }
}

/// The session left `key`: the stream goes when no session is left.
fn release(st: &mut State, key: &StreamKey, session: Uuid) {
    let empty = match st.streams.get_mut(key) {
        Some(s) => {
            s.sessions.remove(&session);
            s.sessions.is_empty()
        }
        None => false,
    };
    if empty && let Some(s) = st.streams.remove(key) {
        for e in s.encoders {
            stop(e);
        }
        remove_any(&s.dir);
        tracing::debug!(file = %key.file.display(), audio = key.audio, "stream ended, segments deleted");
    }
}

/// Mark `n` as asked of every `ffmpeg` working at or ahead of it in its
/// range, so the one feeding this viewer is not stopped as too far ahead.
fn note_wanted(s: &mut Stream, n: usize) {
    let now = Instant::now();
    for e in &mut s.encoders {
        if e.start <= n + 1 && n <= e.produced + NEAR {
            e.wanted = e.wanted.max(n);
            e.last_wanted = now;
        }
    }
}

/// Move the segments each `ffmpeg` has finished into the stream folder, and
/// drop the `ffmpeg`s that have exited. A segment is finished when the next
/// one has been started, or `ffmpeg` exited cleanly.
fn harvest(s: &mut Stream) {
    let mut i = 0;
    while i < s.encoders.len() {
        let e = &mut s.encoders[i];
        let exited = match e.child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) => None,
            Err(_) => Some(false),
        };
        loop {
            let cur = e.run_dir.join(run_segment_name(e.produced));
            if !cur.exists() {
                break;
            }
            let next = e.run_dir.join(run_segment_name(e.produced + 1));
            if !(next.exists() || exited == Some(true)) {
                break;
            }
            let dest = s.dir.join(segment_name(e.produced));
            if let Err(err) = std::fs::rename(&cur, &dest) {
                tracing::warn!(from = %cur.display(), error = %err, "could not move a segment");
                break;
            }
            e.produced += 1;
        }
        match exited {
            None => i += 1,
            Some(ok) => {
                let e = s.encoders.remove(i);
                if !ok {
                    let log =
                        std::fs::read_to_string(e.run_dir.join("ffmpeg.log")).unwrap_or_default();
                    let tail: String = log
                        .lines()
                        .rev()
                        .take(5)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join(" | ");
                    tracing::warn!(encoder = e.id, log = %tail, "stream ffmpeg failed");
                    s.failure = Some(if tail.is_empty() {
                        "ffmpeg failed".to_string()
                    } else {
                        format!("ffmpeg failed: {tail}")
                    });
                }
                let _ = std::fs::remove_dir_all(&e.run_dir);
            }
        }
    }
}

/// Stop an `ffmpeg` and delete its unfinished work.
fn stop(mut e: Encoder) {
    let _ = e.child.start_kill();
    let _ = std::fs::remove_dir_all(&e.run_dir);
    tracing::debug!(encoder = e.id, "stream ffmpeg stopped");
}

/// The `ffmpeg` arguments that make segments `n…` of `file` with audio track
/// `audio`: the video copied, the audio as stereo AAC, the file's own
/// timestamps kept so every run's segments line up. The run seeks just past
/// segment `n`'s keyframe ([`SEEK_PAD`]) so it starts on it, and cuts at the
/// later keyframes, given as `cut_times` says this ffmpeg reads them.
fn ffmpeg_args(
    probe: &Probe,
    file: &Path,
    audio: usize,
    n: usize,
    run_dir: &Path,
    cut_times: CutTimes,
) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if n > 0 {
        a.push("-ss".into());
        a.push(format!("{:.6}", probe.cuts[n] + SEEK_PAD));
    }
    a.push("-copyts".into());
    a.push("-i".into());
    a.push(file.to_string_lossy().into_owned());
    for s in ["-map", "0:V:0", "-map"] {
        a.push(s.to_string());
    }
    a.push(format!("0:a:{audio}"));
    for s in [
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        "-ac",
        "2",
        "-b:a",
        "192k",
        "-sn",
        "-dn",
        "-max_muxing_queue_size",
        "4096",
        "-muxdelay",
        "0",
        "-muxpreload",
        "0",
        "-f",
        "segment",
        "-segment_format",
        "mpegts",
    ] {
        a.push(s.to_string());
    }
    // The run's first video packet is segment `n`'s keyframe.
    let base = match cut_times {
        CutTimes::Absolute => 0.0,
        CutTimes::FromStart => probe.cuts[n],
    };
    let rest: Vec<String> = probe.cuts[n + 1..]
        .iter()
        .map(|t| format!("{:.6}", t - base))
        .collect();
    if rest.is_empty() {
        a.push("-segment_time".into());
        a.push("1000000".into());
    } else {
        a.push("-segment_times".into());
        a.push(rest.join(","));
        a.push("-segment_time_delta".into());
        a.push("0.05".into());
    }
    a.push("-segment_start_number".into());
    a.push(n.to_string());
    a.push(run_dir.join("seg_%05d.ts").to_string_lossy().into_owned());
    a
}

/// The VOD playlist: every segment from the start, each addressed as
/// `{prefix}/{n}.ts?{query}`.
#[must_use]
fn render_playlist(probe: &Probe, prefix: &str, query: &str) -> String {
    let n = probe.segments();
    let target = (0..n)
        .map(|i| probe.segment_duration(i))
        .fold(0.0_f64, f64::max)
        .ceil()
        .max(1.0);
    let mut out = String::with_capacity(64 + n * 48);
    out.push_str("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n");
    out.push_str(&format!("#EXT-X-TARGETDURATION:{target:.0}\n"));
    out.push_str("#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for i in 0..n {
        out.push_str(&format!(
            "#EXTINF:{:.6},\n{prefix}/{i}.ts?{query}\n",
            probe.segment_duration(i)
        ));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

/// Percent-encode a query value.
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn remove_any(p: &Path) {
    let r = if p.is_dir() {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p)
    };
    if let Err(e) = r
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %p.display(), error = %e, "could not delete from the stream folder");
    }
}

/// Delete everything in `dir` (not `dir` itself).
fn clear_dir(dir: &Path) {
    let mut n = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        remove_any(&entry.path());
        n += 1;
    }
    if n > 0 {
        tracing::info!(dir = %dir.display(), entries = n, "cleared leftover stream segments");
    }
}

/// Every file under `dir`, with its size and age.
fn files(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            files(&p, out);
        } else {
            out.push((
                p,
                meta.len(),
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            ));
        }
    }
}

fn dir_size(dir: &Path) -> u64 {
    let mut v = Vec::new();
    files(dir, &mut v);
    v.iter().map(|(_, len, _)| len).sum()
}

/// Delete finished segments (`NNNNN.ts` directly in a stream folder), oldest
/// first, until the folder is at most `target` bytes. Work in progress in
/// run folders is left alone.
fn evict_oldest(dir: &Path, target: u64) {
    let mut all = Vec::new();
    files(dir, &mut all);
    let mut total: u64 = all.iter().map(|(_, len, _)| len).sum();
    let mut done: Vec<_> = all
        .into_iter()
        .filter(|(p, _, _)| {
            p.extension().is_some_and(|e| e == "ts")
                && p.parent()
                    .and_then(Path::parent)
                    .is_some_and(|gp| gp == dir)
        })
        .collect();
    done.sort_by_key(|(_, _, t)| *t);
    let mut evicted = 0;
    for (p, len, _) in done {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
            evicted += 1;
        }
    }
    if evicted > 0 {
        tracing::info!(
            evicted,
            "stream folder over its cap: oldest segments deleted"
        );
    }
}

/// Delete the finished segments in a stream folder older than `cutoff`.
fn delete_older(dir: &Path, cutoff: SystemTime) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && meta.modified().is_ok_and(|t| t < cutoff) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod tests;
