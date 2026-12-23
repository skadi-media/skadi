//! Browser video player (SKADI-T-0585): play a movie edition or an episode
//! in the page with the platform `<video>` element.
//!
//! **Direct play only**, like the phone: the daemon serves the file's bytes
//! with range support and no transcoding. The difference is what the client
//! can decode. The phone's ExoPlayer handles nearly the whole library; a
//! browser is narrower and *varies by browser* — Chrome opens Matroska but
//! will not decode AC-3/E-AC-3 audio; Safari decodes AC-3 but will not open
//! Matroska at all. So before the element is asked to play anything, the
//! file's scanned `media_info` is checked against what *this* browser says
//! it can play (`canPlayType`), and the page says plainly what will happen:
//! fine, silent, or not at all — and that the app plays it. A player that
//! simply goes black, or plays picture with no sound, is worse than a
//! sentence.
//!
//! Since SKADI-T-0812 a file whose default audio track (flagged, else the
//! first; never the first one the browser could decode, which can be a
//! commentary) this browser cannot decode (AC3, DTS, TrueHD in Chrome and
//! Firefox) plays from the server's
//! HLS stream instead (SKADI-T-0811): the video copied, the audio converted
//! to stereo AAC. hls.js plays it where the browser has no native HLS; it is
//! vendored and loaded only then. The verdict for the stream checks the
//! video codec only. Another audio track is played through the stream too,
//! and leaving the player ends the stream session so its segments go.
//!
//! Resume position is kept in `localStorage` under the same key scheme the
//! phone uses (`movie:<id>:<edition>`, `episode:<series>:<episode>`), with
//! the same two refusals: nothing under fifteen seconds is worth restoring,
//! and the last minute counts as finished.

use aurora_leptos::components::{Alert, Button, Loading, Select};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_params_map};

use crate::api;

/// The verdict for a file in this browser.
#[derive(Clone, Debug, PartialEq)]
pub enum Playability {
    /// Everything decodes.
    Ok,
    /// It will play, but with a caveat worth a sentence (usually: no sound).
    Warn(String),
    /// The browser cannot open it; the element will fail.
    Blocked(String),
}

/// A `canPlayType` probe string for a container, or `None` for containers no
/// browser opens. Matroska is probed as WebM: Chrome's WebM demuxer opens
/// `.mkv` with H.264/HEVC inside, and reports `video/webm` as playable, while
/// Safari and Firefox report it as not — which is exactly the split.
pub fn container_mime(container: &str) -> Option<&'static str> {
    match container.to_ascii_lowercase().as_str() {
        "mkv" | "webm" | "matroska" => Some("video/webm"),
        "mp4" | "m4v" | "mov" => Some("video/mp4"),
        _ => None,
    }
}

/// A `canPlayType` probe for a video codec, or `None` for codecs no browser
/// decodes. Probed inside MP4 so the codec is judged on its own; the
/// container is judged separately.
pub fn video_mime(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "h264" | "avc" | "avc1" => Some(r#"video/mp4; codecs="avc1.640028""#),
        "hevc" | "h265" | "hvc1" => Some(r#"video/mp4; codecs="hvc1.1.6.L120.B0""#),
        "av1" => Some(r#"video/mp4; codecs="av01.0.08M.08""#),
        "vp9" => Some(r#"video/webm; codecs="vp9""#),
        "vp8" => Some(r#"video/webm; codecs="vp8""#),
        _ => None,
    }
}

/// A `canPlayType` probe for an audio codec, or `None` for codecs no browser
/// decodes (DTS, TrueHD, raw PCM variants).
pub fn audio_mime(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "aac" => Some(r#"audio/mp4; codecs="mp4a.40.2""#),
        "ac3" => Some(r#"audio/mp4; codecs="ac-3""#),
        "eac3" => Some(r#"audio/mp4; codecs="ec-3""#),
        "opus" => Some(r#"audio/webm; codecs="opus""#),
        "vorbis" => Some(r#"audio/webm; codecs="vorbis""#),
        "flac" => Some("audio/flac"),
        "mp3" | "mp2" => Some("audio/mpeg"),
        _ => None,
    }
}

/// Decide what will happen if this browser is handed the file. `can` is the
/// browser's `canPlayType`, reduced to a bool — injected so the decision is
/// testable without a browser.
pub fn playability(mi: Option<&api::MediaInfo>, can: impl Fn(&str) -> bool) -> Playability {
    let Some(mi) = mi else {
        return Playability::Warn(
            "This file hasn't been scanned yet, so there is no way to tell in advance whether it will play here."
                .into(),
        );
    };
    if let Some(c) = mi.container.as_deref() {
        match container_mime(c) {
            None => {
                return Playability::Blocked(format!(
                    "{c} files don't open in a browser. The Android app plays this file."
                ));
            }
            Some(m) if !can(m) => {
                return Playability::Blocked(format!(
                    "This browser can't open {c} files. Chrome can, and so can the Android app."
                ));
            }
            _ => {}
        }
    }
    if let Some(v) = mi.video.as_ref().and_then(|v| v.codec.as_deref()) {
        match video_mime(v) {
            None => {
                return Playability::Blocked(format!(
                    "{v} video isn't decodable in a browser. The Android app plays this file."
                ));
            }
            Some(m) if !can(m) => {
                return Playability::Blocked(format!(
                    "This browser can't decode {v} video. The Android app plays this file."
                ));
            }
            _ => {}
        }
    }
    let codecs = mi.audio_codecs();
    if codecs.is_empty() {
        return Playability::Ok;
    }
    let any = codecs.iter().any(|c| audio_mime(c).is_some_and(&can));
    if !any {
        return Playability::Warn(format!(
            "This browser can't decode the audio ({}): the picture will play with no sound. The Android app plays it with sound.",
            codecs.join(", ")
        ));
    }
    Playability::Ok
}

/// Where the player gets the video (SKADI-T-0812).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The file as it is, from `…/video`.
    Direct,
    /// The server's HLS stream: the video copied, the audio as stereo AAC.
    Stream,
}

/// `canPlayType` of an HLS playlist: Safari plays one natively.
pub const HLS_MIME: &str = "application/vnd.apple.mpegurl";

/// One audio track as the player sees it (SKADI-T-0812): from the server's
/// `…/audio-tracks` (with title and default flag), or else from the scanned
/// media info (codec and channels only).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Track {
    pub codec: String,
    pub channels: Option<u32>,
    pub language: Option<String>,
    pub title: Option<String>,
    /// The file flags it as the default track.
    pub default: bool,
}

/// The tracks the scan recorded, for a server that does not list them.
pub fn tracks_from_media_info(mi: Option<&api::MediaInfo>) -> Vec<Track> {
    let Some(mi) = mi else { return Vec::new() };
    let src: Vec<&api::MediaAudio> = if mi.audio_tracks.is_empty() {
        mi.audio.iter().collect()
    } else {
        mi.audio_tracks.iter().collect()
    };
    src.into_iter()
        .enumerate()
        .map(|(i, a)| Track {
            codec: a.codec.clone().unwrap_or_default().to_ascii_lowercase(),
            channels: a.channels,
            language: mi.audio_languages.get(i).filter(|l| !l.is_empty()).cloned(),
            title: None,
            default: false,
        })
        .collect()
}

/// The track the file means to be played: the one it flags as default, else
/// the first. Never the first one the browser could decode: in a film with
/// DTS first and commentaries after, that is a commentary (Serenity,
/// 2026-12-22).
pub fn default_track(tracks: &[Track]) -> usize {
    tracks.iter().position(|t| t.default).unwrap_or(0)
}

/// Whether this browser decodes `track` itself. A track not listed (no scan,
/// no audio) is taken to: the player then plays the file as it always did.
pub fn track_decodes(tracks: &[Track], track: usize, can: impl Fn(&str) -> bool) -> bool {
    match tracks.get(track) {
        Some(t) if !t.codec.is_empty() => audio_mime(&t.codec).is_some_and(can),
        _ => true,
    }
}

/// How to play audio track `track` (SKADI-T-0812): the file as it is only
/// when `track` is the file's default track and the browser decodes it,
/// since that is the track a browser plays from the file. Any other case is
/// the AAC stream, when the browser can play one (`stream_ok`). A playable
/// later track does not count: it can be a commentary.
pub fn choose_source(
    tracks: &[Track],
    track: usize,
    can: impl Fn(&str) -> bool,
    stream_ok: bool,
) -> Source {
    if !stream_ok {
        return Source::Direct;
    }
    if track == default_track(tracks) && track_decodes(tracks, track, can) {
        Source::Direct
    } else {
        Source::Stream
    }
}

/// The verdict for the stream: its segments are MPEG-TS with AAC audio, so
/// only the video codec can stop it.
pub fn stream_playability(mi: Option<&api::MediaInfo>, can: impl Fn(&str) -> bool) -> Playability {
    if let Some(v) = mi
        .and_then(|m| m.video.as_ref())
        .and_then(|v| v.codec.as_deref())
    {
        match video_mime(v) {
            None => {
                return Playability::Blocked(format!(
                    "{v} video isn't decodable in a browser. The Android app plays this file."
                ));
            }
            Some(m) if !can(m) => {
                return Playability::Blocked(format!(
                    "This browser can't decode {v} video. The Android app plays this file."
                ));
            }
            _ => {}
        }
    }
    Playability::Ok
}

/// A label per audio track, for the audio choice: number, title and
/// language when the file states them, codec and channel layout, and
/// "default" for the file's default (`1 · eng · dts 5.1 · default`,
/// `2 · Commentary · ac3 stereo`), so a commentary is recognisable.
pub fn audio_track_labels(tracks: &[Track]) -> Vec<String> {
    let layout = |n: Option<u32>| match n {
        Some(1) => " mono".to_string(),
        Some(2) => " stereo".to_string(),
        Some(6) => " 5.1".to_string(),
        Some(8) => " 7.1".to_string(),
        Some(n) => format!(" {n}ch"),
        None => String::new(),
    };
    let def = default_track(tracks);
    tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut parts = vec![(i + 1).to_string()];
            parts.extend(t.title.clone().filter(|x| !x.trim().is_empty()));
            parts.extend(t.language.clone().filter(|x| !x.is_empty()));
            if !t.codec.is_empty() {
                parts.push(format!("{}{}", t.codec, layout(t.channels)));
            }
            if i == def && tracks.len() > 1 {
                parts.push("default".into());
            }
            parts.join(" · ")
        })
        .collect()
}

/// Whether an episode has bytes to play.
fn playable(e: &api::Episode) -> bool {
    matches!(api::status_label(&e.status).as_str(), "imported" | "cutoff")
}

/// The next playable episode after (`season`, `number`) in broadcast order,
/// crossing into later seasons. Specials (season 0) are skipped: after S03E10
/// nobody wants S00E04. Same rule as the phone's Up next.
pub fn next_episode(episodes: &[api::Episode], season: u16, number: u16) -> Option<&api::Episode> {
    episodes
        .iter()
        .filter(|e| e.season > 0 && playable(e))
        .filter(|e| (e.season, e.number) > (season, number))
        .min_by_key(|e| (e.season, e.number))
}

/// The playable episode before (`season`, `number`), same rules.
pub fn prev_episode(episodes: &[api::Episode], season: u16, number: u16) -> Option<&api::Episode> {
    episodes
        .iter()
        .filter(|e| e.season > 0 && playable(e))
        .filter(|e| (e.season, e.number) < (season, number))
        .max_by_key(|e| (e.season, e.number))
}

/// `S01E03`, zero-padded.
pub fn episode_code(season: u16, number: u16) -> String {
    format!("S{season:02}E{number:02}")
}

/// While a video plays, the server hears its place at most this often
/// (SKADI-T-0816).
const REPORT_EVERY_MS: f64 = 15_000.0;

/// Below this, resuming is noise rather than help (matches the phone).
const MIN_RESUME_S: f64 = 15.0;
/// Within this of the end, treat it as watched (matches the phone).
const END_SLACK_S: f64 = 60.0;

/// Where to resume, given a stored position and the media duration.
pub fn resume_at(saved: Option<f64>, duration: f64) -> Option<f64> {
    let pos = saved?;
    if pos < MIN_RESUME_S {
        return None;
    }
    if duration > 0.0 && pos > duration - END_SLACK_S {
        return None;
    }
    Some(pos)
}

/// localStorage key for the viewer's subtitle choice (SKADI-T-0664):
/// `off`, `forced` (the default) or a language code.
const SUB_PREF_KEY: &str = "skadi.watch.subtitles";

/// Which of `tracks` to show for the preference `pref` (SKADI-T-0664):
/// `off` shows none; `forced` the first forced one; a language its first
/// unforced file, else any file in it.
#[must_use]
pub fn subtitle_to_show(pref: &str, tracks: &[api::SubtitleTrack]) -> Option<usize> {
    match pref {
        "off" => None,
        "forced" | "" => tracks.iter().position(|t| t.forced),
        lang => tracks
            .iter()
            .position(|t| t.language.as_deref() == Some(lang) && !t.forced)
            .or_else(|| {
                tracks
                    .iter()
                    .position(|t| t.language.as_deref() == Some(lang))
            }),
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

fn storage_key(key: &str) -> String {
    format!("skadi.watch.{key}")
}

/// The place this browser holds in the film or episode `key`
/// (`movie:<id>:<edition>`, `episode:<series>:<episode>`), in seconds.
#[must_use]
pub fn saved_position(key: &str) -> Option<f64> {
    load_position(key)
}

fn load_position(key: &str) -> Option<f64> {
    storage()?.get_item(&storage_key(key)).ok()??.parse().ok()
}

/// Where the browser keeps when a place was played (SKADI-T-0816):
/// milliseconds since 1970. With it, a place can be weighed against the
/// server's: the later play wins.
fn at_key(key: &str) -> String {
    format!("skadi.watch.{key}.at")
}

fn save_position(key: &str, secs: f64) {
    hold_position(key, secs, js_sys::Date::now());
}

fn clear_position(key: &str) {
    forget_position(key);
}

/// Hold `secs` as the place in `key`, played at `at_ms`.
pub fn hold_position(key: &str, secs: f64, at_ms: f64) {
    if let Some(s) = storage() {
        let _ = s.set_item(&storage_key(key), &format!("{secs:.1}"));
        let _ = s.set_item(&at_key(key), &format!("{at_ms:.0}"));
    }
}

/// Hold no place in `key`.
pub fn forget_position(key: &str) {
    if let Some(s) = storage() {
        let _ = s.remove_item(&storage_key(key));
        let _ = s.remove_item(&at_key(key));
    }
}

/// Hold no place at all (a sign-in, a sign-out). The places are a member's:
/// the next member to use the browser must not resume from them, and must
/// not have them reported as their own (SKADI-A-0006). What was played is on
/// the server already; at most the seconds since the last report are lost.
pub fn forget_all_positions() {
    for key in held_keys() {
        forget_position(&key);
    }
}

/// When the place this browser holds in `key` was played, in milliseconds
/// since 1970. `None`: no place, or a place kept before SKADI-T-0816.
#[must_use]
pub fn saved_at_ms(key: &str) -> Option<f64> {
    storage()?.get_item(&at_key(key)).ok()??.parse().ok()
}

/// The keys of the films and episodes this browser holds a place in.
#[must_use]
pub fn held_keys() -> Vec<String> {
    let Some(s) = storage() else {
        return Vec::new();
    };
    let n = s.length().unwrap_or(0);
    (0..n)
        .filter_map(|i| s.key(i).ok().flatten())
        .filter_map(|k| k.strip_prefix("skadi.watch.").map(str::to_string))
        .filter(|k| (k.starts_with("movie:") || k.starts_with("episode:")) && !k.ends_with(".at"))
        .collect()
}

/// Ask the browser. A `<video>` element answers `canPlayType` for any MIME;
/// "" means no, "maybe"/"probably" mean it will try.
fn browser_can_play(mime: &str) -> bool {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return true;
    };
    let Ok(el) = doc.create_element("video") else {
        return true;
    };
    let Ok(media) = el.dyn_into::<web_sys::HtmlMediaElement>() else {
        return true;
    };
    !media.can_play_type(mime).is_empty()
}

use wasm_bindgen::JsCast;

/// Whether this browser can play the AAC stream at all: with hls.js on Media
/// Source Extensions, or natively (Safari).
fn stream_supported() -> bool {
    let Some(w) = web_sys::window() else {
        return false;
    };
    let has = |name: &str| {
        js_sys::Reflect::get(&w, &name.into()).is_ok_and(|v| !v.is_undefined() && !v.is_null())
    };
    has("MediaSource") || has("ManagedMediaSource") || browser_can_play(HLS_MIME)
}

/// A stream session id: 16 random bytes as a v4 UUID. `crypto.randomUUID`
/// needs a secure context, which a LAN address over HTTP is not;
/// `getRandomValues` does not.
fn new_session_id() -> String {
    let mut b = [0u8; 16];
    let filled = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"crypto".into()).ok())
        .and_then(|c| {
            let arr = js_sys::Uint8Array::new_with_length(16);
            let f = js_sys::Reflect::get(&c, &"getRandomValues".into())
                .ok()?
                .dyn_into::<js_sys::Function>()
                .ok()?;
            f.call1(&c, &arr).ok()?;
            arr.copy_to(&mut b);
            Some(())
        });
    if filled.is_none() {
        for x in &mut b {
            *x = (js_sys::Math::random() * 256.0) as u8;
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// hls.js, the vendored copy (`vendor/`), driven through `js_sys` (SKADI-T-0812).
mod hlsjs {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    /// Where trunk copies it (index.html).
    pub const SCRIPT: &str = "/hls-1.7.5.light.min.js";

    fn ctor() -> Option<js_sys::Function> {
        let w = web_sys::window()?;
        js_sys::Reflect::get(&w, &"Hls".into())
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()
    }

    /// The `Hls` class, loading the script the first time.
    pub async fn load() -> Option<js_sys::Function> {
        if let Some(c) = ctor() {
            return Some(c);
        }
        let doc = web_sys::window()?.document()?;
        let script = doc.create_element("script").ok()?;
        script.set_attribute("src", SCRIPT).ok()?;
        let target: web_sys::EventTarget = script.clone().unchecked_into();
        let done = js_sys::Promise::new(&mut |resolve, reject| {
            let _ = target.add_event_listener_with_callback("load", &resolve);
            let _ = target.add_event_listener_with_callback("error", &reject);
        });
        doc.body()?.append_child(&script).ok()?;
        wasm_bindgen_futures::JsFuture::from(done).await.ok()?;
        ctor()
    }

    /// `Hls.isSupported()`.
    pub fn supported(ctor: &js_sys::Function) -> bool {
        js_sys::Reflect::get(ctor, &"isSupported".into())
            .ok()
            .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
            .and_then(|f| f.call0(ctor).ok())
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// A running hls.js player.
    pub struct Player {
        hls: JsValue,
        _on_error: Closure<dyn FnMut(JsValue, JsValue)>,
    }

    fn call(obj: &JsValue, name: &str, args: &[&JsValue]) -> Result<JsValue, JsValue> {
        let f: js_sys::Function = js_sys::Reflect::get(obj, &name.into())?.dyn_into()?;
        let a = js_sys::Array::new();
        for x in args {
            a.push(x);
        }
        f.apply(obj, &a)
    }

    /// Play `url` in `video`, from `start_at` seconds when given. `on_fatal`
    /// hears a fatal error's details.
    pub fn start(
        ctor: &js_sys::Function,
        url: &str,
        start_at: Option<f64>,
        video: &web_sys::HtmlVideoElement,
        on_fatal: impl Fn(String) + 'static,
    ) -> Result<Player, JsValue> {
        let config = js_sys::Object::new();
        if let Some(t) = start_at {
            js_sys::Reflect::set(&config, &"startPosition".into(), &t.into())?;
        }
        let hls = js_sys::Reflect::construct(ctor, &js_sys::Array::of1(&config))?;
        let on_error =
            Closure::<dyn FnMut(JsValue, JsValue)>::new(move |_ev: JsValue, data: JsValue| {
                let fatal = js_sys::Reflect::get(&data, &"fatal".into())
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if fatal {
                    let details = js_sys::Reflect::get(&data, &"details".into())
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    on_fatal(details);
                }
            });
        call(&hls, "on", &[&"hlsError".into(), on_error.as_ref()])?;
        call(&hls, "loadSource", &[&url.into()])?;
        call(&hls, "attachMedia", &[video.as_ref()])?;
        Ok(Player {
            hls,
            _on_error: on_error,
        })
    }

    impl Player {
        /// Stop loading and detach from the element.
        pub fn destroy(&self) {
            let _ = call(&self.hls, "destroy", &[]);
        }
    }
}

/// What the player needs, resolved by the movie/episode wrappers below.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchItem {
    pub title: String,
    pub subtitle: Option<String>,
    pub back_href: String,
    pub back_label: String,
    pub src: String,
    /// `src` without the key: the base the subtitle routes hang off.
    pub video_path: String,
    /// Resume key, shared with the phone's scheme.
    pub key: String,
    /// What a Home card shows for the item, sent with each report of the
    /// place (SKADI-T-0816).
    pub card: crate::progress::Card,
    pub media_info: Option<api::MediaInfo>,
    /// (href, label) of the previous / next playable episode, for series.
    pub prev: Option<(String, String)>,
    pub next: Option<(String, String)>,
}

/// The player itself, once the item is known.
#[component]
fn Watch(item: WatchItem) -> impl IntoView {
    let key = item.key.clone();
    let subs = RwSignal::new(Vec::<api::SubtitleTrack>::new());
    let sub_pref = RwSignal::new(
        storage()
            .and_then(|s| s.get_item(SUB_PREF_KEY).ok().flatten())
            .unwrap_or_else(|| "forced".into()),
    );
    let video_path = item.video_path.clone();
    {
        let vp = item.video_path.clone();
        spawn_local(async move { subs.set(api::video_subtitles(&vp).await) });
    }
    // The file as it is, or the AAC stream when this browser cannot play
    // its audio (SKADI-T-0812). Decided from the recorded codec and the
    // browser's own answers, never its name.
    let stream_ok = stream_supported();
    // The file's audio tracks: from the file (titles, the default flag),
    // else the scan's list. Nothing plays until they are known.
    let tracks = RwSignal::new(None::<Vec<Track>>);
    {
        let (vp, mi) = (item.video_path.clone(), item.media_info.clone());
        spawn_local(async move {
            let listed: Vec<Track> = api::audio_tracks(&vp)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|t| Track {
                    codec: t.codec.to_ascii_lowercase(),
                    channels: t.channels,
                    language: t.language,
                    title: t.title,
                    default: t.default,
                })
                .collect();
            let list = if listed.is_empty() {
                tracks_from_media_info(mi.as_ref())
            } else {
                listed
            };
            tracks.try_set(Some(list));
        });
    }
    let verdict_mi = item.media_info.clone();
    let note = move || {
        let list = tracks.get()?;
        let first = choose_source(&list, default_track(&list), browser_can_play, stream_ok);
        let verdict = match first {
            Source::Direct => playability(verdict_mi.as_ref(), browser_can_play),
            Source::Stream => stream_playability(verdict_mi.as_ref(), browser_can_play),
        };
        match verdict {
            Playability::Ok => None,
            Playability::Warn(m) => Some((token::GOLD, m)),
            Playability::Blocked(m) => Some((token::BAD, m)),
        }
    };
    let video = NodeRef::<leptos::html::Video>::new();
    // The stream's state: one session per player, the running hls.js, the
    // chosen track, whether a stream was ever asked for (so leaving ends it),
    // and a seek to make once a new source has loaded.
    let session = StoredValue::new(new_session_id());
    let hls = StoredValue::new_local(None::<hlsjs::Player>);
    let streamed = StoredValue::new(false);
    let pending_seek = StoredValue::new(None::<f64>);
    let restored = StoredValue::new(false);
    let stream_error = RwSignal::new(None::<String>);
    let track = RwSignal::new("0".to_string());
    let direct_src = StoredValue::new(item.src.clone());
    let media_info = StoredValue::new(item.media_info.clone());
    let vpath = StoredValue::new(item.video_path.clone());
    let resume_key = StoredValue::new(key.clone());
    // Which source plays now, for the page (and its tests) to read.
    let is_stream = RwSignal::new(false);
    // Load audio track `t` from `at` seconds (None: from the saved position
    // once the length is known).
    let start = move |t: usize, at: Option<f64>| {
        let Some(v) = video.get_untracked() else {
            return;
        };
        if let Some(p) = hls.try_update_value(Option::take).flatten() {
            p.destroy();
        }
        pending_seek.set_value(at);
        stream_error.set(None);
        let src = tracks.with_untracked(|l| {
            choose_source(l.as_deref().unwrap_or(&[]), t, browser_can_play, stream_ok)
        });
        is_stream.set(src == Source::Stream);
        if src == Source::Direct {
            v.set_src(&direct_src.get_value());
            return;
        }
        streamed.set_value(true);
        let url = api::stream_playlist_url(&vpath.get_value(), t, &session.get_value());
        let start_at = at.or_else(|| {
            let total = media_info.with_value(|mi| mi.as_ref().and_then(|m| m.duration_secs));
            resume_at(load_position(&resume_key.get_value()), total.unwrap_or(0.0))
        });
        spawn_local(async move {
            match hlsjs::load().await {
                Some(ctor) if hlsjs::supported(&ctor) => {
                    let on_fatal = move |d: String| {
                        stream_error.try_set(Some(format!(
                            "The converted stream stopped ({d}). Reload the page to try again."
                        )));
                    };
                    match hlsjs::start(&ctor, &url, start_at, &v, on_fatal) {
                        Ok(p) => {
                            // hls.js starts at `start_at`: nothing to seek.
                            pending_seek.set_value(None);
                            restored.set_value(true);
                            let _ = hls.try_set_value(Some(p));
                        }
                        Err(_) => {
                            stream_error
                                .try_set(Some("The converted stream could not start.".into()));
                        }
                    }
                }
                // Native HLS (Safari), or hls.js missing: the element plays
                // the playlist itself.
                _ if browser_can_play(HLS_MIME) => v.set_src(&url),
                _ => {
                    stream_error.try_set(Some(
                        "This browser cannot play the converted stream.".into(),
                    ));
                }
            }
        });
    };
    // Start once the element exists and the tracks are known, on the
    // file's default track.
    let started = StoredValue::new(false);
    Effect::new(move |_| {
        let Some(list) = tracks.get() else { return };
        if video.get().is_some() && !started.get_value() {
            started.set_value(true);
            let d = default_track(&list);
            track.set(d.to_string());
            start(d, None);
        }
    });
    // Leaving the player (another page, the next episode) ends the stream
    // session, so the server deletes its segments now rather than at its
    // sweep. Closing the tab sends the same as a beacon.
    let beacon = window_event_listener(leptos::ev::pagehide, move |_| {
        if streamed.get_value()
            && let Some(nav) = web_sys::window().map(|w| w.navigator())
        {
            let _ = nav.send_beacon(&api::stream_end_beacon_url(
                &vpath.get_value(),
                &session.get_value(),
            ));
        }
    });
    on_cleanup(move || {
        beacon.remove();
        if let Some(p) = hls.try_update_value(Option::take).flatten() {
            p.destroy();
        }
        if streamed.try_get_value().unwrap_or(false)
            && let (Some(vp), Some(sid)) = (vpath.try_get_value(), session.try_get_value())
        {
            spawn_local(async move { api::end_stream(&vp, &sid).await });
        }
    });
    // Restore once the duration is known, so the end-of-file refusal has
    // something to compare against.
    let restore_key = key.clone();
    // Show the preferred subtitle and hide the rest. The browser numbers its
    // text tracks in `<track>` order, which is `subs` order.
    let apply_subs = move || {
        let Some(v) = video.get_untracked() else {
            return;
        };
        let show = subtitle_to_show(&sub_pref.get_untracked(), &subs.get_untracked());
        let Some(list) = v.text_tracks() else { return };
        for i in 0..list.length() {
            if let Some(t) = list.get(i) {
                t.set_mode(if Some(i as usize) == show {
                    web_sys::TextTrackMode::Showing
                } else {
                    web_sys::TextTrackMode::Disabled
                });
            }
        }
    };
    Effect::new(move |_| {
        let _ = (subs.get(), sub_pref.get());
        apply_subs();
    });
    let on_loaded = move |_| {
        apply_subs();
        let Some(v) = video.get() else { return };
        // A track change carries its position over; otherwise the saved
        // position, once.
        if let Some(at) = pending_seek.try_update_value(Option::take).flatten() {
            v.set_current_time(at);
            restored.set_value(true);
            return;
        }
        if restored.get_value() {
            return;
        }
        restored.set_value(true);
        if let Some(at) = resume_at(load_position(&restore_key), v.duration()) {
            v.set_current_time(at);
        }
    };
    // The audio choice: shown when the file has more than one track. A
    // change restarts the video on that track at the current time.
    let on_track = Callback::new(move |v: String| {
        let t: usize = v.parse().unwrap_or(0);
        let at = video.get_untracked().map(|el| el.current_time());
        start(t, at);
    });
    // Save on a coarse cadence: `timeupdate` fires several times a second and
    // localStorage writes are synchronous.
    let last_saved = RwSignal::new(0.0_f64);
    let save_key = key.clone();
    // The server hears where the member is (SKADI-T-0816): while it plays,
    // at most each `REPORT_EVERY_MS`; at a pause; at the end; and when the
    // page is left. The most recent play wins there, so a late or a repeated
    // report does no harm, and one that fails is made up by the next.
    let report_key = StoredValue::new(key.clone());
    let report_card = StoredValue::new(item.card.clone());
    let last_reported = StoredValue::new(0.0_f64);
    let played = StoredValue::new(false);
    let report_now = move |finished: bool| {
        let Some(v) = video.get_untracked() else {
            return;
        };
        let (t, total) = (v.current_time(), v.duration());
        last_reported.set_value(js_sys::Date::now());
        let (key, card) = (report_key.get_value(), report_card.get_value());
        spawn_local(async move {
            crate::progress::report(
                &key,
                if finished { total } else { t },
                total,
                finished,
                &card,
            )
            .await;
        });
    };
    let on_time = move |_| {
        if let Some(v) = video.get() {
            let t = v.current_time();
            if (t - last_saved.get_untracked()).abs() >= 5.0 {
                last_saved.set(t);
                save_position(&save_key, t);
                played.set_value(true);
                if js_sys::Date::now() - last_reported.get_value() >= REPORT_EVERY_MS {
                    report_now(false);
                }
            }
        }
    };
    let on_pause = move |_| {
        // The end of a video pauses it too; `on_ended` reports that.
        if played.get_value() && video.get_untracked().is_some_and(|v| !v.ended()) {
            report_now(false);
        }
    };
    on_cleanup(move || {
        if played.get_value()
            && video
                .try_get_untracked()
                .flatten()
                .is_some_and(|v| !v.ended())
        {
            report_now(false);
        }
    });
    let end_key = key.clone();
    // When an episode ends, go to the next one. Exiting the player, finding
    // the show and clicking through was the whole reason this exists.
    let navigate = use_navigate();
    let next_href = item.next.as_ref().map(|(h, _)| h.clone());
    let prev_href = item.prev.as_ref().map(|(h, _)| h.clone());
    let advance = {
        let navigate = navigate.clone();
        let next_href = next_href.clone();
        move || {
            if let Some(h) = &next_href {
                navigate(h, Default::default());
            }
        }
    };
    let on_ended = {
        let advance = advance.clone();
        move |_| {
            report_now(true);
            clear_position(&end_key);
            advance();
        }
    };
    // `n` / `p` from anywhere on the page, but not with a modifier held
    // (Cmd+N is the browser's) or while typing in a field (SKADI-T-0700).
    let handle = window_event_listener(leptos::ev::keydown, {
        let navigate = navigate.clone();
        move |ev| match ev.key().as_str() {
            _ if !crate::a11y::shortcut_event(&ev) => {}
            "n" | "N" => advance(),
            "p" | "P" => {
                if let Some(h) = &prev_href {
                    navigate(h, Default::default());
                }
            }
            _ => {}
        }
    });
    on_cleanup(move || handle.remove());

    let meta = item.media_info.as_ref().map(|mi| {
        let mut parts = Vec::new();
        if let Some(v) = &mi.video {
            if let (Some(c), Some(h)) = (&v.codec, v.height) {
                parts.push(format!("{c} {h}p"));
            } else if let Some(c) = &v.codec {
                parts.push(c.clone());
            }
        }
        let audio = mi.audio_codecs();
        if !audio.is_empty() {
            parts.push(audio.join(" / "));
        }
        if let Some(c) = &mi.container {
            parts.push(c.clone());
        }
        parts.join(" · ")
    });

    view! {
        <div class="watch-page">
            <div class="page-head">
                <Button variant="subtle" size="xs" href=item.back_href.clone()>
                    {format!("← {}", item.back_label)}
                </Button>
            </div>
            <div class="watch-head">
                <h2>{item.title.clone()}</h2>
                {item.subtitle.clone().map(|s| view! { <span class="muted">{s}</span> })}
                <span class="watch-nav">
                    {item.prev.clone().map(|(h, l)| view! {
                        <Button variant="default" size="xs" href=h title="Previous episode (p)">
                            {format!("◀ {l}")}
                        </Button>
                    })}
                    {item.next.clone().map(|(h, l)| view! {
                        <Button variant="default" size="xs" href=h title="Next episode (n)">
                            {format!("{l} ▶")}
                        </Button>
                    })}
                </span>
            </div>
            {move || note().map(|(color, m)| view! { <Alert color=color class:watch-note=true>{m}</Alert> })}
            {move || stream_error.get().map(|m| view! { <Alert color=token::BAD class:watch-note=true>{m}</Alert> })}
            // `src` is set by `start`: the file, or the stream (SKADI-T-0812).
            <video
                class="watch-video"
                node_ref=video
                data-source=move || if is_stream.get() { "stream" } else { "file" }
                controls=true
                autoplay=true
                playsinline=true
                preload="metadata"
                on:loadedmetadata=on_loaded
                on:timeupdate=on_time
                on:pause=on_pause
                on:ended=on_ended
            >
                // Subtitle files beside the video (SKADI-T-0663), as WebVTT
                // tracks the browser's own captions menu offers.
                {move || subs.get().into_iter().map(|t| {
                    let src = api::video_subtitle_vtt_url(&video_path, t.index);
                    view! {
                        <track
                            kind="subtitles"
                            src=src
                            srclang=t.language.clone().unwrap_or_default()
                            label=t.label.clone()
                        />
                    }
                }).collect_view()}
            </video>
            // The viewer's subtitle choice, remembered for every video
            // (SKADI-T-0664). Shown only when the video has subtitle files.
            {move || (!subs.get().is_empty()).then(|| {
                let mut langs: Vec<(String, String)> = vec![
                    ("off".to_string(), "Off".to_string()),
                    ("forced".to_string(), "Forced only".to_string()),
                ];
                for t in subs.get() {
                    if let Some(l) = t.language.clone()
                        && !langs.iter().any(|(c, _)| *c == l)
                    {
                        let name = t.label.split(" (").next().unwrap_or(&t.label).to_string();
                        langs.push((l, name));
                    }
                }
                // Aurora's Select (SKADI-T-0719).
                view! {
                    <div class="watch-subs">
                        <Select label="Subtitles" option_pairs=langs value=sub_pref
                            on_change=Callback::new(move |v: String| {
                                if let Some(s) = storage() {
                                    let _ = s.set_item(SUB_PREF_KEY, &v);
                                }
                            })/>
                    </div>
                }
            })}
            {move || {
                let labels = audio_track_labels(&tracks.get().unwrap_or_default());
                (labels.len() > 1).then(|| {
                let pairs: Vec<(String, String)> = labels
                    .into_iter()
                    .enumerate()
                    .map(|(i, l)| (i.to_string(), l))
                    .collect();
                view! {
                    <div class="watch-subs watch-audio">
                        <Select label="Audio" option_pairs=pairs value=track on_change=on_track/>
                    </div>
                }
                })
            }}
            {meta.map(|m| view! { <p class="watch-meta mono">{m}</p> })}
        </div>
    }
}

/// `/watch/movie/:id/:eid`
#[component]
pub fn WatchMoviePage() -> impl IntoView {
    let params = use_params_map();
    let item = RwSignal::new(None::<Result<WatchItem, String>>);
    Effect::new(move |_| {
        let p = params.get();
        let (id, eid) = (
            p.get("id").unwrap_or_default(),
            p.get("eid").unwrap_or_default(),
        );
        spawn_local(async move {
            let r = api::get_movie(&id)
                .await
                .map_err(|e| e.to_string())
                .and_then(|m| {
                    let ed =
                        m.editions.iter().find(|e| e.id == eid).ok_or_else(|| {
                            "That edition isn't in the library any more.".to_string()
                        })?;
                    Ok(WatchItem {
                        title: m.title.clone(),
                        subtitle: m.year.map(|y| y.to_string()),
                        back_href: format!("/movies/{id}"),
                        back_label: "Movie".into(),
                        src: api::movie_video_url(&id, &eid),
                        video_path: format!("{}/movies/{id}/editions/{eid}/video", api::API_BASE),
                        key: format!("movie:{id}:{eid}"),
                        card: crate::progress::Card {
                            title: m.title.clone(),
                            poster_url: m.poster_url.clone(),
                            ..Default::default()
                        },
                        media_info: ed.media_info.clone(),
                        prev: None,
                        next: None,
                    })
                });
            // The place may be later on the server (a phone played on): the
            // browser's copy takes it before the player reads it
            // (SKADI-T-0816). With the server out of reach, the copy stands.
            crate::progress::sync_down().await;
            item.try_set(Some(r));
        });
    });
    view! {
        {move || match item.get() {
            None => view! { <Loading/> }.into_any(),
            Some(Err(e)) => view! { <p class="bad">{e}</p> }.into_any(),
            Some(Ok(it)) => view! { <Watch item=it/> }.into_any(),
        }}
    }
}

/// `/watch/tv/:id/:eid`
#[component]
pub fn WatchEpisodePage() -> impl IntoView {
    let params = use_params_map();
    let item = RwSignal::new(None::<Result<WatchItem, String>>);
    Effect::new(move |_| {
        let p = params.get();
        let (sid, eid) = (
            p.get("id").unwrap_or_default(),
            p.get("eid").unwrap_or_default(),
        );
        spawn_local(async move {
            let r = api::get_series(&sid)
                .await
                .map_err(|e| e.to_string())
                .and_then(|s| {
                    let ep =
                        s.episodes.iter().find(|e| e.id == eid).ok_or_else(|| {
                            "That episode isn't in the library any more.".to_string()
                        })?;
                    let code = episode_code(ep.season, ep.number);
                    let link = |e: &api::Episode| {
                        (
                            format!("/watch/tv/{sid}/{}", e.id),
                            episode_code(e.season, e.number),
                        )
                    };
                    Ok(WatchItem {
                        title: format!("{} · {code}", s.title),
                        subtitle: ep.title.clone(),
                        back_href: format!("/tv/{sid}"),
                        back_label: "Series".into(),
                        src: api::episode_video_url(&sid, &eid),
                        video_path: format!("{}/series/{sid}/episodes/{eid}/video", api::API_BASE),
                        key: format!("episode:{sid}:{eid}"),
                        card: crate::progress::Card {
                            title: s.title.clone(),
                            subtitle: Some(crate::progress::episode_subtitle(
                                ep.season,
                                ep.number,
                                ep.title.as_deref(),
                            )),
                            poster_url: s.poster_url.clone(),
                            season: Some(i32::from(ep.season)),
                            number: Some(i32::from(ep.number)),
                        },
                        media_info: ep.media_info.clone(),
                        prev: prev_episode(&s.episodes, ep.season, ep.number).map(link),
                        next: next_episode(&s.episodes, ep.season, ep.number).map(link),
                    })
                });
            // The place may be later on the server (a phone played on): the
            // browser's copy takes it before the player reads it
            // (SKADI-T-0816). With the server out of reach, the copy stands.
            crate::progress::sync_down().await;
            item.try_set(Some(r));
        });
    });
    view! {
        {move || match item.get() {
            None => view! { <Loading/> }.into_any(),
            Some(Err(e)) => view! { <p class="bad">{e}</p> }.into_any(),
            Some(Ok(it)) => view! { <Watch item=it/> }.into_any(),
        }}
    }
}
