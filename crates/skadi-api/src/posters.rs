//! Posters served by Skadi (SKADI-T-0809).
//!
//! A library item's `poster_url` points at TheTVDB, TMDB or Audible, full
//! size. The web walls fetched those from the provider on every visit. This
//! cache fetches each poster **once**, on the first request for it, stores a
//! copy about [`POSTER_WIDTH`] px wide as JPEG, and serves it from Skadi's own
//! origin under a content-addressed URL:
//!
//! `/api/v1/{movies|series|books}/{id}/poster/{hash}`
//!
//! `hash` is a hash of the source URL, so the URL changes when the item's
//! poster changes, and the answer can be cached for a year
//! ([`IMMUTABLE`]). The list routes return that URL as `poster_src` beside
//! the original `poster_url`, which older clients keep reading.
//!
//! A poster that cannot be fetched or decoded is answered with a redirect to
//! the original URL, never an error, and is not tried again for
//! [`RETRY_AFTER`]. Fetches are lazy (only what a browser asks for) and at
//! most [`FETCH_CONCURRENCY`] run at once, so opening a wall of 2,000 films
//! does not send 2,000 requests to the provider at the same moment.
//!
//! The files live in `posters.cache_dir` (the daemon's data folder, never the
//! library), one `<hash>.jpg` each. When the folder grows past
//! `posters.cache_max_mb`, the oldest files are deleted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Semaphore};

/// The prefix the API is served under (`serve.rs` nests the router there).
pub const API_BASE: &str = "/api/v1";
/// Width of a stored poster, in pixels: the size the walls draw a tile at
/// (TMDB's `w342`). A smaller source is kept at its own size.
pub const POSTER_WIDTH: u32 = 342;
/// `Cache-Control` of a stored poster. The URL names the source, so the
/// bytes behind it never change.
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";
/// How many posters are fetched from providers at once.
pub const FETCH_CONCURRENCY: usize = 4;
/// How long a source that failed is not tried again.
pub const RETRY_AFTER: Duration = Duration::from_secs(15 * 60);
/// JPEG quality of a stored poster.
const JPEG_QUALITY: u8 = 82;

/// Where the bytes of a source poster come from. The daemon's provider HTTP
/// client in production; a stub in tests, which never touch the network.
#[async_trait]
pub trait PosterFetch: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

#[async_trait]
impl PosterFetch for skadi_http::HttpClient {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.get_bytes(url).await.map_err(|e| e.to_string())
    }
}

/// The hash in a poster URL: 64 bits of SHA-256 of the source URL, in hex.
#[must_use]
pub fn source_hash(source_url: &str) -> String {
    let digest = Sha256::digest(source_url.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The Skadi URL of an item's poster. `kind` is the route segment:
/// `movies`, `series` or `books`.
#[must_use]
pub fn poster_src(kind: &str, id: &str, source_url: &str) -> String {
    format!("{API_BASE}/{kind}/{id}/poster/{}", source_hash(source_url))
}

/// The URL to fetch for a source: a TMDB image is asked for at `w342`
/// rather than `original`, so the provider sends a few tens of kB, not a few
/// MB. Other providers' URLs are used as they are.
#[must_use]
pub fn fetch_url(source_url: &str) -> String {
    if let Some(idx) = source_url.find("/t/p/") {
        let after = &source_url[idx + 5..];
        if let Some(slash) = after.find('/') {
            return format!("{}/t/p/w342{}", &source_url[..idx], &after[slash..]);
        }
    }
    source_url.to_string()
}

/// Decode `bytes` (JPEG, PNG or WebP), shrink to [`POSTER_WIDTH`] wide when
/// larger, and encode as JPEG.
pub fn resize(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("decode: {e}"))?;
    let img = if img.width() > POSTER_WIDTH {
        let h = ((u64::from(img.height()) * u64::from(POSTER_WIDTH)) / u64::from(img.width()))
            .max(1) as u32;
        img.resize_exact(POSTER_WIDTH, h, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|e| format!("encode: {e}"))?;
    Ok(out)
}

/// What the cache has for a source.
#[derive(Debug, PartialEq, Eq)]
pub enum Poster {
    /// The stored, resized JPEG.
    Stored(Vec<u8>),
    /// It could not be fetched or decoded: send the browser to the source.
    Unavailable,
}

/// The poster cache: one folder, the fetcher, and the bookkeeping that keeps
/// fetches lazy, few at a time and once per source.
pub struct PosterCache {
    dir: PathBuf,
    max_bytes: u64,
    fetcher: Arc<dyn PosterFetch>,
    permits: Semaphore,
    /// One lock per source being fetched, so two tiles asking for the same
    /// poster at once fetch it once.
    in_flight: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Sources that failed, and when.
    failed: Mutex<HashMap<String, Instant>>,
    /// Bytes in the folder; `None` until first counted.
    used: Mutex<Option<u64>>,
}

impl PosterCache {
    /// A cache in `dir` (created when the first poster is stored), holding at
    /// most `max_bytes`, fetching through `fetcher`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64, fetcher: Arc<dyn PosterFetch>) -> Self {
        Self {
            dir: dir.into(),
            max_bytes,
            fetcher,
            permits: Semaphore::new(FETCH_CONCURRENCY),
            in_flight: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            used: Mutex::new(None),
        }
    }

    /// The folder the posters are stored in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file_for(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}.jpg"))
    }

    /// The stored poster for `source_url`, fetching and storing it first if
    /// this is the first request for it.
    pub async fn get(&self, source_url: &str) -> Poster {
        let hash = source_hash(source_url);
        let file = self.file_for(&hash);
        if let Ok(bytes) = tokio::fs::read(&file).await {
            return Poster::Stored(bytes);
        }
        if self.recently_failed(&hash).await {
            return Poster::Unavailable;
        }
        let lock = {
            let mut map = self.in_flight.lock().await;
            map.entry(hash.clone()).or_default().clone()
        };
        let _one = lock.lock().await;
        // Another request may have stored it while this one waited.
        if let Ok(bytes) = tokio::fs::read(&file).await {
            self.in_flight.lock().await.remove(&hash);
            return Poster::Stored(bytes);
        }
        let result = self.fetch_and_store(source_url, &hash, &file).await;
        self.in_flight.lock().await.remove(&hash);
        match result {
            Ok(bytes) => Poster::Stored(bytes),
            Err(e) => {
                tracing::debug!(source = %source_url, error = %e, "poster not cached");
                self.failed.lock().await.insert(hash, Instant::now());
                Poster::Unavailable
            }
        }
    }

    async fn recently_failed(&self, hash: &str) -> bool {
        let mut failed = self.failed.lock().await;
        match failed.get(hash) {
            Some(at) if at.elapsed() < RETRY_AFTER => true,
            Some(_) => {
                failed.remove(hash);
                false
            }
            None => false,
        }
    }

    async fn fetch_and_store(
        &self,
        source_url: &str,
        hash: &str,
        file: &Path,
    ) -> Result<Vec<u8>, String> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|e| format!("permits: {e}"))?;
        let raw = self.fetcher.fetch(&fetch_url(source_url)).await?;
        let jpeg = tokio::task::spawn_blocking(move || resize(&raw))
            .await
            .map_err(|e| format!("resize task: {e}"))??;
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        // Write beside, then rename: a reader never sees half a file.
        let tmp = self.dir.join(format!(".{hash}.tmp"));
        tokio::fs::write(&tmp, &jpeg)
            .await
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        tokio::fs::rename(&tmp, file)
            .await
            .map_err(|e| format!("rename {}: {e}", file.display()))?;
        self.account(jpeg.len() as u64).await;
        Ok(jpeg)
    }

    /// Count a newly stored file and, past the cap, delete the oldest files
    /// until the folder is under nine tenths of it.
    async fn account(&self, added: u64) {
        let mut used = self.used.lock().await;
        let total = match *used {
            Some(n) => n + added,
            None => folder_size(&self.dir).await,
        };
        *used = Some(total);
        if total <= self.max_bytes {
            return;
        }
        let target = self.max_bytes / 10 * 9;
        let mut files = list_files(&self.dir).await;
        files.sort_by_key(|(_, modified, _)| *modified);
        let mut now = total;
        for (path, _, len) in files {
            if now <= target {
                break;
            }
            if tokio::fs::remove_file(&path).await.is_ok() {
                now = now.saturating_sub(len);
            }
        }
        tracing::info!(before = total, after = now, "poster cache trimmed");
        *used = Some(now);
    }

    /// The response for `GET /{kind}/{id}/poster/{hash}` once the handler has
    /// found the item (and checked the member may see it): the stored poster,
    /// a redirect to the current URL when `hash` names an old poster, or a
    /// redirect to the source when it cannot be had.
    pub async fn respond(&self, kind: &str, id: &str, hash: &str, source_url: &str) -> Response {
        if source_hash(source_url) != hash {
            return redirect(&poster_src(kind, id, source_url));
        }
        match self.get(source_url).await {
            Poster::Stored(bytes) => (
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg")),
                    (header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE)),
                ],
                bytes,
            )
                .into_response(),
            Poster::Unavailable => redirect(&fetch_url(source_url)),
        }
    }
}

/// A `302` to `to` that no cache keeps: the next request asks again.
fn redirect(to: &str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        resp.headers_mut().insert(header::LOCATION, v);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn list_files(dir: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    let mut out = Vec::new();
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return out;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jpg") {
            continue;
        }
        if let Ok(meta) = entry.metadata().await {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((path, modified, meta.len()));
        }
    }
    out
}

async fn folder_size(dir: &Path) -> u64 {
    list_files(dir).await.iter().map(|(_, _, len)| len).sum()
}

/// A fetcher for tests that never touches the network: it answers every URL
/// with the same bytes (or fails when there are none) and counts the calls.
#[doc(hidden)]
pub struct FixedFetch {
    bytes: Option<Vec<u8>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl FixedFetch {
    /// Answer with a plain `w` x `h` PNG.
    #[must_use]
    pub fn png(w: u32, h: u32) -> Self {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 40, 40]));
        let mut png = Vec::new();
        let _ = image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
        Self {
            bytes: Some(png),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Fail every fetch.
    #[must_use]
    pub fn failing() -> Self {
        Self {
            bytes: None,
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// How many fetches were made.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl PosterFetch for FixedFetch {
    async fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.bytes.clone().ok_or_else(|| "unreachable".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fetcher that serves one PNG of `w` x `h` for any URL, or fails, and
    /// counts the calls.
    struct Stub {
        png: Option<Vec<u8>>,
        calls: AtomicUsize,
        last_url: std::sync::Mutex<String>,
    }

    impl Stub {
        fn image(w: u32, h: u32) -> Arc<Self> {
            let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 40, 40]));
            let mut png = Vec::new();
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            Arc::new(Self {
                png: Some(png),
                calls: AtomicUsize::new(0),
                last_url: std::sync::Mutex::new(String::new()),
            })
        }
        fn failing() -> Arc<Self> {
            Arc::new(Self {
                png: None,
                calls: AtomicUsize::new(0),
                last_url: std::sync::Mutex::new(String::new()),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PosterFetch for Stub {
        async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_url.lock().unwrap() = url.to_string();
            self.png.clone().ok_or_else(|| "unreachable".to_string())
        }
    }

    const SRC: &str = "https://artworks.example.org/banners/poster-1.jpg";

    #[tokio::test]
    async fn the_first_request_fetches_once_and_later_ones_read_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::image(1000, 1500);
        let cache = PosterCache::new(dir.path(), 1 << 30, stub.clone());
        let Poster::Stored(first) = cache.get(SRC).await else {
            panic!("stored");
        };
        assert_eq!(stub.calls(), 1);
        assert!(
            dir.path()
                .join(format!("{}.jpg", source_hash(SRC)))
                .exists()
        );
        // A new cache over the same folder (a restart) still does not fetch.
        let again = PosterCache::new(dir.path(), 1 << 30, stub.clone());
        assert_eq!(again.get(SRC).await, Poster::Stored(first));
        assert_eq!(stub.calls(), 1, "fetched once");
    }

    #[tokio::test]
    async fn concurrent_requests_for_one_poster_fetch_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::image(400, 600);
        let cache = Arc::new(PosterCache::new(dir.path(), 1 << 30, stub.clone()));
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let c = cache.clone();
                tokio::spawn(async move { c.get(SRC).await })
            })
            .collect();
        for t in tasks {
            assert!(matches!(t.await.unwrap(), Poster::Stored(_)));
        }
        assert_eq!(stub.calls(), 1);
    }

    #[tokio::test]
    async fn a_large_poster_is_stored_342_wide_and_a_small_one_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let cache = PosterCache::new(dir.path(), 1 << 30, Stub::image(1000, 1500));
        let Poster::Stored(jpeg) = cache.get(SRC).await else {
            panic!("stored");
        };
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (342, 513));
        assert_eq!(
            image::guess_format(&jpeg).unwrap(),
            image::ImageFormat::Jpeg
        );

        let small = PosterCache::new(dir.path().join("s"), 1 << 30, Stub::image(200, 300));
        let Poster::Stored(jpeg) = small.get(SRC).await else {
            panic!("stored");
        };
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (200, 300));
    }

    #[tokio::test]
    async fn a_stored_poster_is_served_with_a_year_long_immutable_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = PosterCache::new(dir.path(), 1 << 30, Stub::image(400, 600));
        let resp = cache.respond("movies", "m1", &source_hash(SRC), SRC).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], IMMUTABLE);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "image/jpeg");
    }

    #[test]
    fn the_url_changes_when_the_poster_changes() {
        let a = poster_src("movies", "m1", SRC);
        let b = poster_src(
            "movies",
            "m1",
            "https://artworks.example.org/banners/poster-2.jpg",
        );
        assert_ne!(a, b);
        assert!(a.starts_with("/api/v1/movies/m1/poster/"));
        assert_eq!(a, poster_src("movies", "m1", SRC), "stable for one source");
    }

    #[tokio::test]
    async fn an_old_hash_is_sent_to_the_current_url() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::image(400, 600);
        let cache = PosterCache::new(dir.path(), 1 << 30, stub.clone());
        let resp = cache.respond("series", "s1", "0000000000000000", SRC).await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(
            resp.headers()[header::LOCATION],
            poster_src("series", "s1", SRC).as_str()
        );
        assert_eq!(stub.calls(), 0, "nothing fetched for a stale URL");
    }

    #[tokio::test]
    async fn a_poster_that_cannot_be_fetched_falls_back_to_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::failing();
        let cache = PosterCache::new(dir.path(), 1 << 30, stub.clone());
        let resp = cache.respond("books", "b1", &source_hash(SRC), SRC).await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(resp.headers()[header::LOCATION], SRC);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        // Not tried again straight away.
        let _ = cache.respond("books", "b1", &source_hash(SRC), SRC).await;
        assert_eq!(stub.calls(), 1);
    }

    #[tokio::test]
    async fn bytes_that_are_not_an_image_fall_back_too() {
        struct Junk;
        #[async_trait]
        impl PosterFetch for Junk {
            async fn fetch(&self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<html>not a poster</html>".to_vec())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cache = PosterCache::new(dir.path(), 1 << 30, Arc::new(Junk));
        assert_eq!(cache.get(SRC).await, Poster::Unavailable);
    }

    #[tokio::test]
    async fn a_tmdb_poster_is_fetched_at_w342() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::image(342, 513);
        let cache = PosterCache::new(dir.path(), 1 << 30, stub.clone());
        let _ = cache
            .get("https://image.tmdb.org/t/p/original/abc.jpg")
            .await;
        assert_eq!(
            *stub.last_url.lock().unwrap(),
            "https://image.tmdb.org/t/p/w342/abc.jpg"
        );
    }

    #[tokio::test]
    async fn past_the_cap_the_oldest_posters_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Stub::image(342, 513);
        // Room for about two posters.
        let probe = resize(stub.png.as_ref().unwrap()).unwrap().len() as u64;
        let cache = PosterCache::new(dir.path(), probe * 2 + probe / 2, stub.clone());
        for n in 0..4 {
            let src = format!("https://artworks.example.org/banners/p{n}.jpg");
            assert!(matches!(cache.get(&src).await, Poster::Stored(_)));
            // Distinct modification times, oldest first.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left = list_files(dir.path()).await;
        assert!(left.len() <= 2, "trimmed to the cap: {}", left.len());
        let newest = dir.path().join(format!(
            "{}.jpg",
            source_hash("https://artworks.example.org/banners/p3.jpg")
        ));
        assert!(newest.exists(), "the newest is kept");
    }
}
