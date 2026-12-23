//! Native Cardigann indexer adapter (SKADI-T-0257 / T-0258): wraps the
//! `skadi-cardigann` engine as an [`Indexer`], supplying a
//! [`Fetcher`](skadi_cardigann::Fetcher) backed by a **per-indexer reqwest client
//! with its own cookie jar** (so a private-tracker login session is carried into
//! search), and mapping the engine's raw `CardigannRelease`s into skadi
//! [`Release`]s. The decoupled engine runs inside skadi's existing search fan-out
//! (rate-limit + health decorators wrap this like any other indexer); login runs
//! lazily once before the first search.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::header::{CONTENT_TYPE, USER_AGENT};
use skadi_cardigann::engine::{
    FetchReq, FetchResp, Fetcher as EngineFetcher, Method as EngineMethod,
};
use skadi_cardigann::template::Value as TVal;
use skadi_cardigann::{CardigannRelease, Definition, LoginOutcome, SearchInput};
use skadi_core::{AppError, IndexerId, MediaKind, Protocol, Result};
use tokio::sync::Mutex;

use crate::flaresolverr::{self, FlareSolverr};
use crate::{
    Category, IdParam, Indexer, IndexerCaps, Release, ReleaseFetch, SearchQuery, TextSearch,
};

/// A `skadi-cardigann` fetcher with its **own per-indexer cookie jar** (so a login
/// session is carried across requests) and optional **FlareSolverr** fallback for
/// CloudFlare/DDoS-Guard challenges (SKADI-T-0259). GET + POST both supported.
pub struct HttpFetcher {
    client: reqwest::Client,
    jar: Arc<reqwest::cookie::Jar>,
    flaresolverr: Option<FlareSolverr>,
    /// Which indexer's fetches these are, so the solve path can be recorded
    /// against it (SKADI-T-0552). `None` for a fetcher not tied to one — the
    /// definition-refresh path, and tests.
    /// `OnceLock` rather than a mutex: it is written once at construction and
    /// read on every fetch, so there is no guard to hold across an await.
    indexer: std::sync::OnceLock<skadi_core::IndexerId>,
    /// Why the configured proxy could not be applied (SKADI-T-0729). When set,
    /// every fetch fails with this reason instead of going out without the
    /// proxy: tracker traffic must not leave outside the VPN unseen.
    setup_error: Option<String>,
}

/// A reqwest error with its source chain, so a log says why a request failed.
/// reqwest's own message stops at "error sending request for url (...)", which
/// hides whether it was DNS, connect, the proxy, TLS or a timeout (SKADI-T-0729).
pub(crate) fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let msg = s.to_string();
        // hyper and reqwest repeat the inner message in the outer one.
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        source = s.source();
    }
    out
}

/// Send, and send once more if the first try failed while connecting
/// (SKADI-T-0731). Through gluetun's HTTP proxy, some tunnels carry stray bytes
/// under parallel load, so a TLS handshake fails at random; a second tunnel
/// almost always works. Only connect-stage errors (DNS, TCP, proxy tunnel, TLS
/// handshake) are retried: the request has not reached the tracker then, so a
/// retry cannot repeat a search or a login. An HTTP status is never retried.
async fn send_with_retry(
    rb: reqwest::RequestBuilder,
) -> std::result::Result<reqwest::Response, reqwest::Error> {
    let again = rb.try_clone();
    match rb.send().await {
        Err(e) if e.is_connect() => match again {
            Some(again) => {
                tracing::debug!(error = %error_chain(&e), "cardigann request: connect failed, trying once more");
                again.send().await
            }
            None => Err(e),
        },
        other => other,
    }
}

/// A `Retry-After` header as a wait: seconds, or an HTTP date.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = DateTime::parse_from_rfc2822(raw).ok()?;
    (when.with_timezone(&Utc) - Utc::now()).to_std().ok()
}

impl HttpFetcher {
    /// Tie this fetcher's counters to an indexer (SKADI-T-0552).
    pub fn track_as(&self, id: skadi_core::IndexerId) {
        // Setting it twice would mean one fetcher serving two indexers, which
        // would make the counters meaningless — ignore rather than panic.
        let _ = self.indexer.set(id);
    }

    /// Record how a fetch was served, when this fetcher belongs to an indexer.
    fn record_path(&self, path: crate::health::SolvePath) {
        if let Some(id) = self.indexer.get() {
            crate::health::indexer_health().record_path(*id, path);
        }
    }

    /// Fetch a URL through this indexer's session and return the **raw bytes**
    /// (SKADI-T-0497).
    ///
    /// The engine's `fetch` decodes into a `String`, which is right for HTML and
    /// JSON and destroys a `.torrent`: invalid UTF-8 becomes replacement
    /// characters, so an info-hash computed from it would be wrong. This shares
    /// the same client, and therefore the same cookie jar and login state, so a
    /// download link that only works while signed in works here too.
    pub async fn fetch_bytes(&self, url: &str) -> std::result::Result<(u16, Vec<u8>), String> {
        if let Some(e) = &self.setup_error {
            return Err(e.clone());
        }
        let resp = send_with_retry(self.client.get(url))
            .await
            .map_err(|e| format!("GET {url}: {}", error_chain(&e)))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("reading {url}: {}", error_chain(&e)))?
            .to_vec();
        Ok((status, bytes))
    }

    #[must_use]
    pub fn new(flaresolverr_url: Option<&str>, proxy_url: Option<&str>) -> Self {
        let jar = Arc::new(reqwest::cookie::Jar::default());
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .cookie_provider(jar.clone())
            .user_agent("Mozilla/5.0 (compatible; skadi/cardigann)");
        // Route tracker requests via the (VPN) proxy so they share FlareSolverr's
        // exit IP. The FlareSolverr client itself is direct (it talks to the
        // solver service, which already egresses via the VPN).
        //
        // A proxy that is configured but cannot be applied is an error, not a
        // reason to go direct (SKADI-T-0729): the client used to drop a bad URL
        // and fall back to `Client::new()` on a build failure, both silently,
        // which would send tracker traffic outside the VPN.
        let mut setup_error = None;
        if let Some(p) = proxy_url.filter(|s| !s.trim().is_empty()) {
            match reqwest::Proxy::all(p) {
                Ok(proxy) => builder = builder.proxy(proxy),
                Err(e) => {
                    setup_error = Some(format!(
                        "the indexer proxy is configured but not valid: {}",
                        error_chain(&e)
                    ));
                }
            }
        }
        let client = match builder.build() {
            Ok(client) => client,
            Err(e) => {
                setup_error.get_or_insert_with(|| {
                    format!("the indexer HTTP client did not start: {}", error_chain(&e))
                });
                reqwest::Client::new()
            }
        };
        if let Some(e) = &setup_error {
            tracing::error!(error = %e, "cardigann requests are refused until this is fixed");
        }
        let flaresolverr = flaresolverr_url
            .filter(|s| !s.trim().is_empty())
            .map(FlareSolverr::new);
        Self {
            client,
            jar,
            flaresolverr,
            indexer: std::sync::OnceLock::new(),
            setup_error,
        }
    }

    /// Record how a challenge-fronted fetch went (SKADI-T-0833).
    fn record_challenge(&self, outcome: String) {
        if let Some(id) = self.indexer.get() {
            crate::health::indexer_health().record_challenge(*id, outcome);
        }
    }

    /// Send `req` once, carrying `clearance` (its cookies go into this
    /// indexer's jar, next to any login session; its user agent replaces the
    /// definition's, since `cf_clearance` is bound to the solver's browser).
    /// Returns `(status, final url, body)`.
    async fn send(
        &self,
        req: &FetchReq,
        clearance: Option<&flaresolverr::Clearance>,
    ) -> std::result::Result<(u16, String, String), skadi_cardigann::FetchError> {
        use skadi_cardigann::FetchError;
        if let Some(c) = clearance
            && let Ok(parsed) = req.url.parse::<reqwest::Url>()
        {
            for (name, value) in &c.cookies {
                self.jar.add_cookie_str(&format!("{name}={value}"), &parsed);
            }
        }
        let clearance_ua = clearance
            .map(|c| c.user_agent.as_str())
            .filter(|ua| !ua.is_empty());
        let mut rb = match req.method {
            EngineMethod::Get => self.client.get(&req.url),
            EngineMethod::Post => {
                let b = self
                    .client
                    .post(&req.url)
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
                match &req.body {
                    Some(body) => b.body(body.clone()),
                    None => b,
                }
            }
        };
        for (k, v) in &req.headers {
            if clearance_ua.is_some() && k.eq_ignore_ascii_case("user-agent") {
                continue;
            }
            rb = rb.header(k, v);
        }
        if let Some(ua) = clearance_ua {
            rb = rb.header(USER_AGENT, ua);
        }
        let resp = send_with_retry(rb)
            .await
            .map_err(|e| FetchError(error_chain(&e)))?;
        let status = resp.status().as_u16();
        // A 429's `Retry-After` sets how long the indexer rests (SKADI-T-0831).
        if status == 429
            && let Some(id) = self.indexer.get()
            && let Some(wait) = retry_after(resp.headers())
        {
            crate::pacing::indexer_pacing().note_retry_after(*id, wait);
        }
        let final_url = resp.url().to_string();
        let body = resp.text().await.map_err(|e| FetchError(error_chain(&e)))?;
        Ok((status, final_url, body))
    }
}

impl Default for HttpFetcher {
    fn default() -> Self {
        Self::new(None, None)
    }
}

#[async_trait]
impl EngineFetcher for HttpFetcher {
    async fn fetch(
        &self,
        req: FetchReq,
    ) -> std::result::Result<FetchResp, skadi_cardigann::FetchError> {
        use crate::health::SolvePath;
        use skadi_cardigann::FetchError;
        if let Some(e) = &self.setup_error {
            return Err(FetchError(e.clone()));
        }
        // Clearances are kept per host and port (a test tracker and a real one
        // on the same host are different sites).
        let host = req.url.parse::<reqwest::Url>().ok().and_then(|u| {
            let h = u.host_str()?;
            Some(match u.port_or_known_default() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
        });
        let store = flaresolverr::clearances();
        // The host's kept clearance, from any indexer's earlier solve
        // (SKADI-T-0833).
        let kept = host.as_deref().and_then(|h| store.get(h, Utc::now()));
        let (status, final_url, body) = self.send(&req, kept.as_ref()).await?;
        let challenged = flaresolverr::is_challenge(status, &body);
        if !challenged {
            if kept.is_some() {
                self.record_path(SolvePath::Kept);
                self.record_challenge("kept clearance".into());
            } else {
                self.record_path(SolvePath::Direct);
            }
            return Ok(FetchResp {
                status,
                final_url,
                body,
            });
        }

        // Challenged. A kept clearance the tracker no longer accepts is
        // dropped; the solve below refreshes it.
        if kept.is_some()
            && let Some(h) = &host
        {
            store.forget(h);
        }
        let why = match (&self.flaresolverr, &host) {
            (Some(fs), Some(h)) => {
                let fs = fs.clone();
                let url = req.url.clone();
                let post_data = match req.method {
                    EngineMethod::Post => req.body.clone(),
                    EngineMethod::Get => None,
                };
                let started = std::time::Instant::now();
                // One solve per host; a search that finds one running waits
                // for it, and the solve outlives a search that is dropped.
                let (result, ran) = store
                    .solve_once(h, async move { fs.solve(&url, post_data.as_deref()).await })
                    .await;
                match result {
                    Ok(solved) if ran => {
                        self.record_path(SolvePath::Solved);
                        self.record_challenge(format!(
                            "new solve ({} s)",
                            started.elapsed().as_secs()
                        ));
                        let clearance = store.get(h, Utc::now());
                        if let (Some(c), Ok(parsed)) = (&clearance, req.url.parse::<reqwest::Url>())
                        {
                            for (name, value) in &c.cookies {
                                self.jar.add_cookie_str(&format!("{name}={value}"), &parsed);
                            }
                        }
                        return Ok(FetchResp {
                            status: solved.status,
                            final_url: req.url,
                            body: solved.body,
                        });
                    }
                    // Another search's solve for this host: its page is for its
                    // own URL, so send this request again with the clearance.
                    Ok(_) => match store.get(h, Utc::now()) {
                        Some(c) => {
                            let (status, final_url, body) = self.send(&req, Some(&c)).await?;
                            if !flaresolverr::is_challenge(status, &body) {
                                self.record_path(SolvePath::Kept);
                                self.record_challenge("solved by another search".into());
                                return Ok(FetchResp {
                                    status,
                                    final_url,
                                    body,
                                });
                            }
                            "challenged again after another search's solve".to_string()
                        }
                        None => "another search's solve kept no clearance".to_string(),
                    },
                    Err(e) => {
                        tracing::warn!(url = %req.url, error = %e, "flaresolverr solve failed");
                        e
                    }
                }
            }
            (None, _) => "FlareSolverr is not configured".to_string(),
            (_, None) => "the URL has no host".to_string(),
        };
        // A challenge nothing solved (SKADI-T-0552): the tracker fails in a way
        // the current setup cannot fix. The challenged status goes back to the
        // engine, which reports the refusal; the indexer backs off on it
        // (SKADI-T-0831).
        self.record_path(SolvePath::Unsolved);
        self.record_challenge(format!("not solved: {why}"));
        Ok(FetchResp {
            status,
            final_url,
            body,
        })
    }
}

/// A native Cardigann tracker presented as a skadi [`Indexer`].
pub struct CardigannIndexer {
    id: IndexerId,
    def: Arc<Definition>,
    config: BTreeMap<String, TVal>,
    base_url: String,
    fetcher: Arc<HttpFetcher>,
    needs_login: bool,
    /// Whether the per-indexer session has authenticated (login runs lazily once).
    logged_in: Mutex<bool>,
    /// Sonarr's per-indexer flags (SKADI-T-0505).
    flags: crate::config::IndexerFlags,
}

/// The Newznab category-name prefixes that hold `kind`.
fn kind_prefixes(kind: MediaKind) -> &'static [&'static str] {
    match kind {
        MediaKind::Movie => &["Movies"],
        MediaKind::Series => &["TV"],
        MediaKind::Music => &["Audio"],
        // Audiobooks live under Audio/Audiobook; fall back to all Audio.
        MediaKind::Audiobook => &["Audio/Audiobook", "Audio"],
        MediaKind::Book => &["Books"],
        // Kinds without a clean tracker category (e.g. subtitles) aren't scoped.
        _ => &[],
    }
}

impl CardigannIndexer {
    /// Build from a parsed definition + non-secret setting overrides + an optional
    /// sealed secret (a JSON object of secret settings, e.g. password/cookie).
    #[must_use]
    pub fn new(
        id: IndexerId,
        def: Arc<Definition>,
        overrides: &BTreeMap<String, String>,
        secret: Option<&str>,
        flaresolverr_url: Option<&str>,
        proxy_url: Option<&str>,
    ) -> Self {
        let base_url = def.links.first().cloned().unwrap_or_default();
        let mut config = skadi_cardigann::engine::resolve_config(&def, overrides);
        // Cardigann exposes the working base URL as `.Config.sitelink`.
        config.insert("sitelink".into(), TVal::Str(with_trailing_slash(&base_url)));
        // Merge sealed secret settings (a JSON object) into the login config.
        if let Some(secret) = secret
            && let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(secret)
        {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    config.insert(k, TVal::Str(s.to_string()));
                }
            }
        }
        let needs_login = def.needs_login();
        let fetcher = Arc::new(HttpFetcher::new(flaresolverr_url, proxy_url));
        // Attribute this fetcher's solve paths to this indexer (SKADI-T-0552),
        // so /indexers/health can say which trackers actually needed the solver.
        fetcher.track_as(id);
        Self {
            id,
            def,
            config,
            base_url,
            fetcher,
            needs_login,
            logged_in: Mutex::new(false),
            flags: crate::config::IndexerFlags::default(),
        }
    }

    /// Use `url` as the site instead of the definition's first link
    /// (SKADI-T-0730). It is the base of every request and `.Config.sitelink`.
    /// For a tracker that moved or broke a domain the definition still lists
    /// first: EBookBay's `https://ebb.la/` serves another site's certificate,
    /// and `http://ebb.la/` works.
    #[must_use]
    pub fn with_site_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self.config
            .insert("sitelink".into(), TVal::Str(with_trailing_slash(url)));
        self
    }

    /// Apply the stored per-indexer flags (SKADI-T-0505).
    #[must_use]
    pub fn with_flags(mut self, flags: crate::config::IndexerFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Authenticate (once) before searching a private tracker.
    async fn ensure_login(&self) -> Result<()> {
        if !self.needs_login {
            return Ok(());
        }
        let mut guard = self.logged_in.lock().await;
        if *guard {
            return Ok(());
        }
        let outcome = skadi_cardigann::login(
            &self.def,
            &self.config,
            &BTreeMap::new(),
            &self.base_url,
            self.fetcher.as_ref(),
            Utc::now(),
        )
        .await
        .map_err(|e| AppError::Network(format!("cardigann '{}' login: {e}", self.def.id)))?;
        match outcome {
            LoginOutcome::Ok | LoginOutcome::NotRequired => {
                *guard = true;
                Ok(())
            }
            LoginOutcome::Failed(reason) => Err(AppError::Network(format!(
                "cardigann '{}' login failed: {reason}",
                self.def.id
            ))),
        }
    }

    /// The tracker category ids that map to the requested media kind.
    fn tracker_categories(&self, kind: MediaKind) -> Vec<String> {
        let prefixes = kind_prefixes(kind);
        self.def
            .caps
            .category_pairs()
            .into_iter()
            .filter(|(_, cat)| prefixes.iter().any(|p| cat.starts_with(p)))
            .map(|(id, _)| id)
            .collect()
    }

    /// ID query params (`imdbid`/`tmdbid`/`tvdbid`) + scope extras the def can use.
    fn query_params(&self, query: &dyn SearchQuery) -> BTreeMap<String, String> {
        let mut q = BTreeMap::new();
        let e = query.external_ids();
        if let Some(id) = &e.imdb {
            q.insert("imdbid".into(), id.0.clone());
        }
        if let Some(id) = &e.tmdb {
            q.insert("tmdbid".into(), id.0.to_string());
        }
        if let Some(id) = &e.tvdb {
            q.insert("tvdbid".into(), id.0.to_string());
        }
        for (k, v) in query.extra_params() {
            q.insert(k.to_string(), v);
        }
        q
    }

    async fn run(
        &self,
        keywords: String,
        kind: MediaKind,
        query: Option<&dyn SearchQuery>,
    ) -> Result<Vec<Release>> {
        self.ensure_login().await?;
        let input = SearchInput {
            keywords,
            categories: self.tracker_categories(kind),
            query: query.map(|q| self.query_params(q)).unwrap_or_default(),
            config: self.config.clone(),
            base_url: self.base_url.clone(),
        };
        let releases =
            skadi_cardigann::search(&self.def, &input, self.fetcher.as_ref(), Utc::now())
                .await
                .map_err(|e| AppError::Network(format!("cardigann '{}': {e}", self.def.id)))?;
        Ok(releases
            .into_iter()
            .filter_map(|r| to_release(self.id, &self.base_url, r))
            .collect())
    }
}

/// The `SxxEyy` (or `Sxx` for a season pack) marker a TV search appends to its
/// keywords (SKADI-T-0587), from the hunter's `season`/`ep` extra params.
///
/// Public-tracker definitions template `{{ .Keywords }}` and nothing else: the
/// `season`/`ep` params only reach `.Query.*`, which almost no public def reads.
/// A bare-title search returns the tracker's first page — its newest ~100
/// uploads for that show — so any episode older than that page was never in
/// the candidate set at all (Critical Role S04E35: 424 candidates, none of them
/// the episode). Jackett appends the episode string for exactly this reason.
/// `None` for non-TV searches (no `season` param).
pub(crate) fn tv_keyword_suffix(query: &dyn SearchQuery) -> Option<String> {
    let params = query.extra_params();
    let get = |key: &str| {
        params
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    };
    let season: u16 = get("season")?.parse().ok()?;
    Some(match get("ep").and_then(|v| v.parse::<u16>().ok()) {
        Some(episode) => format!("S{season:02}E{episode:02}"),
        None => format!("S{season:02}"),
    })
}

/// `"<title> <suffix>"`, or the title alone when there is no suffix or no title
/// (an empty keyword is the definition's "recent feed" path and must stay empty).
pub(crate) fn with_tv_suffix(title: &str, suffix: Option<&str>) -> String {
    match suffix {
        Some(s) if !title.is_empty() => format!("{title} {s}"),
        _ => title.to_string(),
    }
}

#[async_trait]
impl Indexer for CardigannIndexer {
    fn enable_rss(&self) -> bool {
        self.flags.enable_rss
    }

    fn enable_automatic_search(&self) -> bool {
        self.flags.enable_automatic_search
    }

    fn applies_to_tags(&self, item_tags: &[String]) -> bool {
        self.flags.applies_to(item_tags)
    }

    fn priority(&self) -> u32 {
        self.flags.priority
    }

    fn minimum_seeders(&self) -> u32 {
        self.flags.minimum_seeders
    }

    fn id(&self) -> IndexerId {
        self.id
    }

    fn name(&self) -> String {
        self.def.name.clone()
    }

    fn protocol(&self) -> Protocol {
        Protocol::Torrent
    }

    /// Whether the definition carries a category for `kind` (SKADI-T-0830).
    ///
    /// This used to be "has a category for `kind` **or** has a `search` mode" —
    /// and nearly every definition has a `search` mode, so every tracker served
    /// every kind. Live, AudioBook Bay (one category: Audio/Audiobook) was asked
    /// for "Shaun the Sheep" 214 times in 3 h. Now a definition with a category
    /// map serves only the kinds it maps; one with no map at all is a general
    /// tracker and serves everything (there is nothing to scope by).
    fn supports(&self, kind: MediaKind) -> bool {
        if self.def.caps.category_pairs().is_empty() {
            return true;
        }
        if kind_prefixes(kind).is_empty() {
            // A kind with no tracker category (subtitles): not scoped, as before.
            return self.def.caps.modes.contains_key("search");
        }
        !self.tracker_categories(kind).is_empty()
    }

    async fn capabilities(&self) -> Result<IndexerCaps> {
        let mut id_params = BTreeSet::new();
        for params in self.def.caps.modes.values() {
            for p in params {
                match p.as_str() {
                    "imdbid" => {
                        id_params.insert(IdParam::Imdb);
                    }
                    "tmdbid" => {
                        id_params.insert(IdParam::Tmdb);
                    }
                    "tvdbid" => {
                        id_params.insert(IdParam::Tvdb);
                    }
                    _ => {}
                }
            }
        }
        Ok(IndexerCaps {
            supports_rss: true,
            supports_search: true,
            id_params,
            supports_aggregate_ids: false,
            text_search: TextSearch::Raw,
            // Numeric Newznab category exposure is deferred (the def carries
            // tracker→Newznab *names*); scoping is done via tracker_categories.
            categories: Vec::<Category>::new(),
        })
    }

    async fn search(&self, query: &dyn SearchQuery) -> Result<Vec<Release>> {
        // Search **every** title alias, not just the first (SKADI-T-0506). A
        // series known by an English and a romanised title, or a film by its
        // local release name, is listed on a tracker under whichever the uploader
        // used — searching only `titles()[0]` silently missed the rest.
        let titles = query.titles();
        let suffix = tv_keyword_suffix(query);
        if titles.len() <= 1 {
            let keywords = titles.first().cloned().unwrap_or_default();
            return self
                .run(
                    with_tv_suffix(&keywords, suffix.as_deref()),
                    query.kind(),
                    Some(query),
                )
                .await;
        }
        let mut out: Vec<Release> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut answered = false;
        let mut last_err: Option<AppError> = None;
        for title in titles {
            // One alias failing (a tracker hiccup, a 403 on a odd query) must not
            // lose the results the others found — the whole point is more
            // coverage, so a partial answer beats an error.
            match self
                .run(
                    with_tv_suffix(title, suffix.as_deref()),
                    query.kind(),
                    Some(query),
                )
                .await
            {
                Ok(rels) => {
                    answered = true;
                    for r in rels {
                        if seen.insert(crate::release_key(&r)) {
                            out.push(r);
                        }
                    }
                }
                Err(e) => {
                    // A tracker that refused (403) or rate-limited (429) one
                    // alias refuses the next one too: stop asking it and
                    // report the refusal, so the indexer backs off
                    // (SKADI-T-0831). Live, The Pirate Bay answered 429 and
                    // every further alias added to the count. What earlier
                    // aliases found is dropped with it: an empty success
                    // would clear the back-off.
                    if crate::pacing::is_refused(&e.to_string()) {
                        tracing::warn!(
                            indexer = %self.def.id,
                            alias = %title,
                            "cardigann alias search refused (stopping): {e}"
                        );
                        return Err(e);
                    }
                    tracing::warn!(
                        indexer = %self.def.id,
                        alias = %title,
                        "cardigann alias search failed (continuing): {e}"
                    );
                    last_err = Some(e);
                }
            }
        }
        // Every alias failed: report it, so health and pacing see the failure
        // instead of an empty success (SKADI-T-0831). One alias that answered
        // keeps the partial result.
        if !answered && let Some(e) = last_err {
            return Err(e);
        }
        Ok(out)
    }

    async fn rss(&self) -> Result<Vec<Release>> {
        // An empty keyword renders the definition's "no query" path (recent feed).
        self.run(String::new(), MediaKind::Movie, None).await
    }

    async fn test(&self) -> Result<()> {
        // Private trackers: a real login (with the test selector) is the check.
        if self.needs_login {
            *self.logged_in.lock().await = false;
            return self.ensure_login().await;
        }
        // Public: cheap reachability of the site.
        let resp = self
            .fetcher
            .fetch(FetchReq {
                method: EngineMethod::Get,
                url: self.base_url.clone(),
                headers: Vec::new(),
                body: None,
            })
            .await
            .map_err(|e| AppError::Network(e.0))?;
        if resp.status >= 400 {
            return Err(AppError::Network(format!(
                "cardigann '{}': site returned HTTP {}",
                self.def.id, resp.status
            )));
        }
        Ok(())
    }

    async fn resolve_fetch(&self, fetch: &ReleaseFetch) -> Result<ReleaseFetch> {
        // Detail-page resolution (SKADI-T-0306): when our definition has a
        // `download.infohash` block and the chosen fetch is the detail-page URL
        // (a `TorrentUrl`, not already a magnet), fetch that page through the same
        // authenticated + FlareSolverr client and build a magnet from the scraped
        // info-hash. Magnets / direct `.torrent`s pass through untouched.
        let ReleaseFetch::TorrentUrl(url) = fetch else {
            return Ok(fetch.clone());
        };
        // Belt as well as braces (SKADI-T-0565). `to_release` now classifies by
        // scheme, but this is the last point before the link is HTTP-fetched, and
        // the cost of being wrong here is a snatch that fails with `GET magnet:`
        // — an error that names the tracker and looks like the tracker's fault.
        // Anything not addressable over HTTP is handed on as-is rather than
        // fetched, so a future producer that mis-types a link degrades to
        // "passed through" instead of "failed".
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Ok(ReleaseFetch::from_link(url).unwrap_or_else(|| fetch.clone()));
        }
        let has_download_block = self
            .def
            .download
            .as_ref()
            .is_some_and(|d| d.selectors.is_some() || d.infohash.is_some());
        if !has_download_block {
            // No `download` block, so there is no detail page to scrape — but
            // the link still must not reach the worker bare (SKADI-T-0497).
            // The worker holds no cookies and no solver, so a challenge-fronted or
            // login-gated `.torrent` arrives there as an HTML page and fails with
            // "add failed: error decoding torrent". Fetch it here instead, through
            // the session that can actually get it, and hand on a magnet.
            return self.magnet_from_torrent_link(url).await;
        }
        // The page may sit behind the tracker's session (a no-op for public defs).
        self.ensure_login().await?;
        match skadi_cardigann::resolve_download(
            &self.def,
            url,
            self.fetcher.as_ref(),
            Utc::now(),
            &self.config,
        )
        .await
        .map_err(|e| {
            AppError::Network(format!("cardigann '{}' download resolve: {e}", self.def.id))
        })? {
            // A `download.selectors` block may yield either link shape
            // (SKADI-T-0589): a magnet is final; a `.torrent` URL is fetched
            // through this session and handed on as a magnet like any other.
            Some(link) if link.starts_with("magnet:") => {
                ReleaseFetch::from_link(&link).ok_or_else(|| {
                    AppError::Network(format!(
                        "cardigann '{}': download block yielded a magnet without an info-hash ({link})",
                        self.def.id
                    ))
                })
            }
            Some(link) if link.starts_with("http://") || link.starts_with("https://") => {
                self.magnet_from_torrent_link(&link).await
            }
            Some(link) => Err(AppError::Network(format!(
                "cardigann '{}': download block yielded an unusable link ({link})",
                self.def.id
            ))),
            None => self.magnet_from_torrent_link(url).await,
        }
    }
}

impl CardigannIndexer {
    /// Resolve a direct `.torrent` link to a magnet using this indexer's own
    /// session (SKADI-T-0497).
    ///
    /// This errors rather than falling back to the bare URL. Passing it on is
    /// exactly what produced the unexplained "error decoding torrent" in
    /// production on 2026-09-06, and a failure that names the tracker, the link
    /// and the likely cause is worth more than a retry that cannot succeed.
    async fn magnet_from_torrent_link(&self, url: &str) -> Result<ReleaseFetch> {
        self.ensure_login().await?;
        let (status, bytes) = self
            .fetcher
            .fetch_bytes(url)
            .await
            .map_err(|e| AppError::Network(format!("cardigann '{}': {e}", self.def.id)))?;
        if status >= 400 {
            return Err(AppError::Network(format!(
                "cardigann '{}': the tracker refused the download link (HTTP {status}) — {url}",
                self.def.id
            )));
        }
        match crate::torrent::infohash_from_torrent(&bytes) {
            Some(hash) => Ok(ReleaseFetch::Magnet(format!("magnet:?xt=urn:btih:{hash}"))),
            None => Err(AppError::Network(format!(
                "cardigann '{}': {url} returned {} bytes that are not a torrent file \
                 — a challenge or login page is the usual cause",
                self.def.id,
                bytes.len()
            ))),
        }
    }
}

/// Map one engine release onto a skadi [`Release`] (pure — unit-testable).
/// Map a cardigann definition's Newznab **category name** to its numeric id
/// (SKADI-T-0506).
///
/// Cardigann definitions map a tracker's own category ids to Newznab *names*
/// (`Movies/HD`, `Audio/Audiobook`), and we dropped those on the floor —
/// `Release.categories` came back empty for every cardigann result, so the
/// off-category gate (SKADI-T-0360) never applied to them. That gate is what
/// rejects the games and music a public tracker returns for a text search
/// regardless of the `cat=` filter, so cardigann indexers were the ones that
/// needed it most and were the only ones not getting it.
///
/// Matched most-specific-first, then falling back to the top-level group, so an
/// unrecognised leaf (`Movies/Bluray-Remux`) still lands in `Movies` rather than
/// being dropped — a slightly coarse category still gates correctly, an absent
/// one does not gate at all.
pub(crate) fn newznab_id(name: &str) -> Option<u32> {
    const EXACT: &[(&str, u32)] = &[
        ("Movies/Foreign", 2010),
        ("Movies/Other", 2020),
        ("Movies/SD", 2030),
        ("Movies/HD", 2040),
        ("Movies/UHD", 2045),
        ("Movies/3D", 2050),
        ("Movies/BluRay", 2060),
        ("Movies/DVD", 2070),
        ("Movies/WEB-DL", 2080),
        ("Audio/MP3", 3010),
        ("Audio/Video", 3020),
        ("Audio/Audiobook", 3030),
        ("Audio/Lossless", 3040),
        ("Audio/Foreign", 3060),
        ("PC/0day", 4010),
        ("PC/ISO", 4020),
        ("PC/Mac", 4030),
        ("PC/Mobile-Other", 4040),
        ("PC/Games", 4050),
        ("TV/WEB-DL", 5010),
        ("TV/Foreign", 5020),
        ("TV/SD", 5030),
        ("TV/HD", 5040),
        ("TV/UHD", 5045),
        ("TV/Other", 5050),
        ("TV/Sport", 5060),
        ("TV/Anime", 5070),
        ("TV/Documentary", 5080),
        ("XXX/Other", 6070),
        ("Books/Mags", 7010),
        ("Books/EBook", 7020),
        ("Books/Comics", 7030),
        ("Books/Technical", 7040),
        ("Books/Foreign", 7060),
    ];
    const GROUPS: &[(&str, u32)] = &[
        ("Console", 1000),
        ("Movies", 2000),
        ("Audio", 3000),
        ("PC", 4000),
        ("TV", 5000),
        ("XXX", 6000),
        ("Books", 7000),
        ("Other", 8000),
    ];
    if let Some((_, id)) = EXACT.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(*id);
    }
    let group = name.split('/').next().unwrap_or(name);
    GROUPS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(group))
        .map(|(_, id)| *id)
}

fn to_release(id: IndexerId, base_url: &str, r: CardigannRelease) -> Option<Release> {
    if r.title.is_empty() {
        return None;
    }
    let fetch = if let Some(magnet) = r.magnet {
        ReleaseFetch::Magnet(magnet)
    } else if let Some(hash) = &r.infohash {
        ReleaseFetch::Magnet(format!("magnet:?xt=urn:btih:{hash}"))
    } else if let Some(dl) = r.download {
        // Classify by scheme, not by which field the definition populated
        // (SKADI-T-0565). Many definitions' `download` selector yields a
        // `magnet:` URI; `absolutize` already knows not to treat one as a
        // relative path, and this used to wrap the result in `TorrentUrl`
        // regardless — so the snatch path then tried to HTTP-GET a magnet.
        ReleaseFetch::from_link(&absolutize(base_url, &dl))?
    } else {
        return None;
    };
    let published = r
        .date
        .as_deref()
        .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    Some(Release {
        indexer: id,
        title: r.title.clone(),
        fetch,
        size: r.size.unwrap_or(0),
        published,
        seeders: r.seeders.and_then(|s| u32::try_from(s).ok()),
        // The definition already mapped the tracker's own category to a Newznab
        // name; turn that into the numeric id the off-category gate reads
        // (SKADI-T-0506). De-duplicated, since several names can share a group.
        categories: {
            let mut ids: Vec<Category> = r
                .categories
                .iter()
                .filter_map(|n| newznab_id(n))
                .map(Category)
                .collect();
            ids.sort_unstable_by_key(|c| c.0);
            ids.dedup();
            ids
        },
        parsed: skadi_quality::parse(&r.title),
    })
}

fn absolutize(base_url: &str, url: &str) -> String {
    if url.starts_with("http") || url.starts_with("magnet:") {
        url.to_string()
    } else {
        format!(
            "{}/{}",
            base_url.trim_end_matches('/'),
            url.trim_start_matches('/')
        )
    }
}

fn with_trailing_slash(url: &str) -> String {
    if url.is_empty() || url.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(title: &str) -> CardigannRelease {
        CardigannRelease {
            title: title.into(),
            infohash: Some("ABCDEF".into()),
            size: Some(1024),
            seeders: Some(7),
            date: Some("2025-03-01T08:30:00+00:00".into()),
            ..Default::default()
        }
    }

    fn idx_with_caps(caps: &str) -> CardigannIndexer {
        let yaml = format!(
            "id: t\nname: T\ntype: public\nlinks: [\"https://x.test/\"]\n{caps}\nsearch:\n  paths: [{{path: \"/\"}}]\n  rows: {{selector: tr}}\n  fields: {{title: {{selector: a}}}}\n"
        );
        let def = skadi_cardigann::parse_definition(&yaml).unwrap();
        CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        )
    }

    /// SKADI-T-0830: a definition serves only the kinds its category map holds.
    #[test]
    fn supports_follows_the_category_map() {
        // Audiobook-only (AudioBook Bay's shape): not TV, not film.
        let ab = idx_with_caps(
            "caps:\n  categorymappings: [{id: a, cat: Audio/Audiobook}]\n  modes: {search: [q]}",
        );
        assert!(ab.supports(MediaKind::Audiobook));
        assert!(!ab.supports(MediaKind::Series));
        assert!(!ab.supports(MediaKind::Movie));

        // TV-only (EZTV's shape): not film, not audiobook.
        let tv = idx_with_caps(
            "caps:\n  categorymappings: [{id: 1, cat: TV}, {id: 2, cat: TV/HD}]\n  modes: {search: [q]}",
        );
        assert!(tv.supports(MediaKind::Series));
        assert!(!tv.supports(MediaKind::Movie));
        assert!(!tv.supports(MediaKind::Audiobook));

        // Film-only.
        let mv = idx_with_caps(
            "caps:\n  categorymappings: [{id: 1, cat: Movies/HD}]\n  modes: {search: [q]}",
        );
        assert!(mv.supports(MediaKind::Movie));
        assert!(!mv.supports(MediaKind::Series));

        // A general tracker serves each kind and scopes the query to it.
        let general = idx_with_caps(
            "caps:\n  categories: {1: Movies, 2: TV, 3: Audio/Audiobook, 4: PC}\n  modes: {search: [q]}",
        );
        for kind in [MediaKind::Movie, MediaKind::Series, MediaKind::Audiobook] {
            assert!(general.supports(kind), "{kind:?}");
        }
        assert_eq!(general.tracker_categories(MediaKind::Series), vec!["2"]);
        assert_eq!(general.tracker_categories(MediaKind::Movie), vec!["1"]);

        // No category map at all: treated as general.
        let none = idx_with_caps("caps:\n  modes: {search: [q]}");
        for kind in [MediaKind::Movie, MediaKind::Series, MediaKind::Audiobook] {
            assert!(none.supports(kind), "{kind:?}");
        }
    }

    /// The bundled AudioBook Bay definition is never asked for TV or film.
    #[test]
    fn bundled_audiobookbay_serves_only_audiobooks() {
        let def =
            skadi_cardigann::parse_definition(include_str!("../bundled/audiobookbay.yml")).unwrap();
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        );
        assert_eq!(idx.name(), "AudioBook Bay");
        assert!(idx.supports(MediaKind::Audiobook));
        assert!(!idx.supports(MediaKind::Series));
        assert!(!idx.supports(MediaKind::Movie));
    }

    #[test]
    fn maps_release_with_infohash_to_magnet() {
        let id = IndexerId::new();
        let out = to_release(id, "https://x.test/", rel("The Matrix 1999")).unwrap();
        assert_eq!(out.title, "The Matrix 1999");
        assert_eq!(out.size, 1024);
        assert_eq!(out.seeders, Some(7));
        assert!(matches!(out.fetch, ReleaseFetch::Magnet(m) if m.contains("btih:ABCDEF")));
        assert_eq!(out.published.to_rfc3339(), "2025-03-01T08:30:00+00:00");
    }

    #[test]
    fn relative_download_is_absolutized() {
        let mut r = rel("Dune 2021");
        r.infohash = None;
        r.download = Some("/dl/2.torrent".into());
        let out = to_release(IndexerId::new(), "https://x.test/", r).unwrap();
        assert!(
            matches!(out.fetch, ReleaseFetch::TorrentUrl(u) if u == "https://x.test/dl/2.torrent")
        );
    }

    #[test]
    fn untitled_or_unfetchable_dropped() {
        assert!(to_release(IndexerId::new(), "https://x/", rel("")).is_none());
        let mut r = rel("No Fetch");
        r.infohash = None;
        r.magnet = None;
        r.download = None;
        assert!(to_release(IndexerId::new(), "https://x/", r).is_none());
    }

    /// Private-tracker flow: form login sets a session cookie, which the
    /// per-indexer jar carries into the authenticated search (SKADI-T-0258).
    #[tokio::test]
    async fn private_tracker_logs_in_then_searches_with_session_cookie() {
        use skadi_core::ExternalIds;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Login page → form; POST sets the session cookie.
        Mock::given(method("GET"))
            .and(path("/login.php"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"<form id="login" action="/takelogin.php"></form>"#),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/takelogin.php"))
            .respond_with(ResponseTemplate::new(200).insert_header("set-cookie", "sess=ok; Path=/"))
            .mount(&server)
            .await;
        // login.test path confirms we're authenticated.
        Mock::given(method("GET"))
            .and(path("/account.php"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"<a class="logout">out</a>"#),
            )
            .mount(&server)
            .await;
        // Search ONLY answers when the session cookie is presented.
        Mock::given(method("GET"))
            .and(path("/search.php"))
            .and(header("cookie", "sess=ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"name":"Some Movie 2020 1080p","hash":"DEAD","size":"1000"}]"#,
            ))
            .mount(&server)
            .await;

        let def_yaml = r#"
id: priv
name: Priv
type: private
caps:
  categorymappings: [{id: "1", cat: Movies}]
  modes: {search: [q]}
login:
  path: login.php
  method: form
  form: form#login
  inputs:
    username: "{{ .Config.username }}"
    password: "{{ .Config.password }}"
  test:
    path: account.php
    selector: a.logout
search:
  paths:
    - path: "search.php?q={{ .Keywords }}"
      response: {type: json}
  rows: {selector: "$"}
  fields:
    title: {selector: name}
    infohash: {selector: hash}
    size: {selector: size}
"#;
        let mut def = skadi_cardigann::parse_definition(def_yaml).unwrap();
        def.links = vec![server.uri()];
        let overrides = BTreeMap::from([("username".to_string(), "alice".to_string())]);
        // Password arrives as a sealed secret (JSON object).
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &overrides,
            Some(r#"{"password":"hunter2"}"#),
            None,
            None,
        );

        struct Q;
        impl SearchQuery for Q {
            fn kind(&self) -> MediaKind {
                MediaKind::Movie
            }
            fn titles(&self) -> &[String] {
                static T: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
                T.get_or_init(|| vec!["Some Movie".into()])
            }
            fn year(&self) -> Option<u16> {
                None
            }
            fn external_ids(&self) -> &ExternalIds {
                static E: std::sync::OnceLock<ExternalIds> = std::sync::OnceLock::new();
                E.get_or_init(ExternalIds::default)
            }
            fn categories(&self) -> &[Category] {
                &[]
            }
        }

        let releases = idx.search(&Q).await.unwrap();
        assert_eq!(
            releases.len(),
            1,
            "authenticated search returned the result"
        );
        assert!(releases[0].title.contains("Some Movie"));
    }

    /// A CloudFlare challenge from the tracker is solved via FlareSolverr, and the
    /// fetcher returns the rendered page (SKADI-T-0259).
    #[tokio::test]
    async fn flaresolverr_solves_a_cloudflare_challenge() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // The tracker throws a CloudFlare interstitial.
        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/q"))
            .respond_with(ResponseTemplate::new(503).set_body_string(
                "<title>Just a moment...</title><div id=\"challenge-platform\"></div>",
            ))
            .mount(&tracker)
            .await;

        // FlareSolverr returns the solved page + a clearance cookie.
        let solver = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "ok",
                "solution": {
                    "status": 200,
                    "response": "<html><body>solved results here</body></html>",
                    "userAgent": "Mozilla/5.0 Chrome/120",
                    "cookies": [{"name": "cf_clearance", "value": "abc123"}]
                }
            })))
            .mount(&solver)
            .await;

        let fetcher = HttpFetcher::new(Some(&solver.uri()), None);
        let resp = fetcher
            .fetch(FetchReq {
                method: EngineMethod::Get,
                url: format!("{}/q", tracker.uri()),
                headers: Vec::new(),
                body: None,
            })
            .await
            .unwrap();

        assert_eq!(resp.status, 200, "returned the solved status, not the 503");
        assert!(
            resp.body.contains("solved results"),
            "returned the solved page"
        );
    }

    /// Full chain through the `Indexer` trait: real reqwest GET against a mock
    /// server, JSON parsed by the engine, mapped to a skadi `Release`. Also proves
    /// keyword URL-encoding ("The Matrix" → a valid request URL).
    #[tokio::test]
    async fn end_to_end_search_through_indexer_trait() {
        use skadi_core::ExternalIds;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let body = r#"[{"name":"The Matrix 1999 1080p BluRay x264","info_hash":"AAAABBBB","size":"1500000000","seeders":"42","category":"1","added":"1700000000"}]"#;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "The Matrix"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;

        let def_yaml = r#"
id: synthjson
name: SynthJSON
type: public
caps:
  categorymappings: [{id: "1", cat: Movies}]
  modes: {search: [q], movie-search: [q, imdbid]}
search:
  paths:
    - path: "search?q={{ .Keywords }}"
      response: {type: json}
  rows: {selector: "$"}
  fields:
    title: {selector: name}
    infohash: {selector: info_hash}
    size: {selector: size}
    seeders: {selector: seeders}
    category: {selector: category}
    date: {selector: added}
"#;
        let mut def = skadi_cardigann::parse_definition(def_yaml).unwrap();
        def.links = vec![server.uri()];
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        );

        struct Q {
            titles: Vec<String>,
            ids: ExternalIds,
        }
        impl SearchQuery for Q {
            fn kind(&self) -> MediaKind {
                MediaKind::Movie
            }
            fn titles(&self) -> &[String] {
                &self.titles
            }
            fn year(&self) -> Option<u16> {
                None
            }
            fn external_ids(&self) -> &ExternalIds {
                &self.ids
            }
            fn categories(&self) -> &[Category] {
                &[]
            }
        }

        let q = Q {
            titles: vec!["The Matrix".into()],
            ids: ExternalIds::default(),
        };
        let releases = idx.search(&q).await.unwrap();

        assert_eq!(releases.len(), 1, "one release from the mock");
        let r = &releases[0];
        assert!(r.title.contains("The Matrix"));
        assert_eq!(r.size, 1_500_000_000);
        assert_eq!(r.seeders, Some(42));
        assert!(matches!(&r.fetch, ReleaseFetch::Magnet(m) if m.contains("AAAABBBB")));
        // The title was parsed for quality scoring.
        assert_eq!(r.published.to_rfc3339(), "2023-11-14T22:13:20+00:00");
    }
}

#[cfg(test)]
mod tv_keyword_suffix_tests {
    use super::*;
    use skadi_core::ExternalIds;

    struct Q {
        titles: Vec<String>,
        ids: ExternalIds,
        extra: Vec<(&'static str, String)>,
    }
    impl SearchQuery for Q {
        fn kind(&self) -> MediaKind {
            MediaKind::Series
        }
        fn titles(&self) -> &[String] {
            &self.titles
        }
        fn year(&self) -> Option<u16> {
            None
        }
        fn external_ids(&self) -> &ExternalIds {
            &self.ids
        }
        fn categories(&self) -> &[Category] {
            &[]
        }
        fn extra_params(&self) -> Vec<(&'static str, String)> {
            self.extra.clone()
        }
    }

    fn q(titles: &[&str], extra: Vec<(&'static str, String)>) -> Q {
        Q {
            titles: titles.iter().map(|t| t.to_string()).collect(),
            ids: ExternalIds::default(),
            extra,
        }
    }

    #[test]
    fn suffix_follows_the_tv_scope() {
        let ep = q(&["Show"], vec![("season", "4".into()), ("ep", "35".into())]);
        assert_eq!(tv_keyword_suffix(&ep).as_deref(), Some("S04E35"));
        let pack = q(&["Show"], vec![("season", "4".into())]);
        assert_eq!(tv_keyword_suffix(&pack).as_deref(), Some("S04"));
        let movie = q(&["Film"], vec![]);
        assert_eq!(tv_keyword_suffix(&movie), None);
        assert_eq!(with_tv_suffix("Show", Some("S04E35")), "Show S04E35");
        assert_eq!(with_tv_suffix("Film", None), "Film");
        // The recent-feed path (empty keyword) is never turned into a search.
        assert_eq!(with_tv_suffix("", Some("S04E35")), "");
    }

    /// The production miss (SKADI-T-0587): every alias of a TV search reaches the
    /// tracker with the episode code, so the wanted episode is on the page the
    /// tracker returns instead of buried behind its newest hundred uploads.
    #[tokio::test]
    async fn tv_search_sends_the_episode_code_with_every_alias() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Distinct info hashes: the alias merge dedups by release key.
        let body = |name: &str, hash: &str| {
            format!(
                r#"[{{"name":"{name}","info_hash":"{hash}","size":"1500000000","seeders":"4","category":"5","added":"1700000000"}}]"#
            )
        };
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "Critical Role S04E35"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(body("Critical Role S04E35 1080p WEB", "AAAABBBB")),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "Critical Role Campaign 4 S04E35"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(body("Critical Role Campaign 4 S04E35 720p", "CCCCDDDD")),
            )
            .expect(1)
            .mount(&server)
            .await;

        let def_yaml = r#"
id: synthtv
name: SynthTV
type: public
caps:
  categorymappings: [{id: "5", cat: TV}]
  modes: {search: [q], tv-search: [q, season, ep]}
search:
  paths:
    - path: "search?q={{ .Keywords }}"
      response: {type: json}
  rows: {selector: "$"}
  fields:
    title: {selector: name}
    infohash: {selector: info_hash}
    size: {selector: size}
    seeders: {selector: seeders}
    category: {selector: category}
    date: {selector: added}
"#;
        let mut def = skadi_cardigann::parse_definition(def_yaml).unwrap();
        def.links = vec![server.uri()];
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        );
        let query = q(
            &["Critical Role", "Critical Role Campaign 4"],
            vec![("season", "4".into()), ("ep", "35".into())],
        );
        let releases = idx.search(&query).await.unwrap();
        assert_eq!(
            releases.len(),
            2,
            "both alias searches carried the episode code"
        );
        assert!(releases.iter().all(|r| r.title.contains("S04E35")));
    }

    /// SKADI-T-0831: a 429 on one alias stops the alias loop, fails the search
    /// and notes the tracker's `Retry-After` for the indexer's rest.
    #[tokio::test]
    async fn a_rate_limited_alias_stops_the_search_and_notes_retry_after() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "First"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "90"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "Second"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .expect(0)
            .mount(&server)
            .await;
        let def_yaml = r#"
id: synthrl
name: SynthRL
type: public
caps:
  categorymappings: [{id: "1", cat: Movies}]
  modes: {search: [q]}
search:
  paths:
    - path: "search?q={{ .Keywords }}"
      response: {type: json}
  rows: {selector: "$"}
  fields:
    title: {selector: name}
    infohash: {selector: info_hash}
"#;
        let mut def = skadi_cardigann::parse_definition(def_yaml).unwrap();
        def.links = vec![server.uri()];
        let id = IndexerId::new();
        let idx = CardigannIndexer::new(id, Arc::new(def), &BTreeMap::new(), None, None, None);
        let err = idx
            .search(&q(&["First", "Second"], vec![]))
            .await
            .expect_err("a refused alias fails the search");
        assert!(crate::pacing::is_rate_limited(&err.to_string()), "{err}");
        let now = Utc::now();
        let rest = crate::pacing::indexer_pacing()
            .record_failure(id, &err.to_string(), now)
            .expect("a 429 rests the indexer");
        assert_eq!(
            (rest.until - now).num_seconds(),
            90,
            "the tracker's Retry-After"
        );
    }
}

#[cfg(test)]
mod clearance_tests {
    //! SKADI-T-0833: a solve's clearance is kept per tracker and reused; a
    //! re-challenge refreshes it; one solve runs per tracker at a time.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const CHALLENGE: &str = "<title>Just a moment...</title><div id=\"challenge-platform\"></div>";

    /// A FlareSolverr stub: counts solves, answers after `delay` with a
    /// `cf_clearance` cookie and its own user agent.
    struct Solver {
        solves: Arc<AtomicUsize>,
        delay: Duration,
    }
    impl Respond for Solver {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let n = self.solves.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200)
                .set_delay(self.delay)
                .set_body_json(serde_json::json!({
                    "status": "ok",
                    "solution": {
                        "status": 200,
                        "response": "solved page",
                        "userAgent": "SolverBrowser/1.0",
                        "cookies": [
                            {"name": "cf_clearance", "value": format!("c{n}"), "expires": 4_102_444_800.0_f64}
                        ]
                    }
                }))
        }
    }

    async fn solver(delay: Duration) -> (MockServer, Arc<AtomicUsize>) {
        let server = MockServer::start().await;
        let solves = Arc::new(AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/v1"))
            .respond_with(Solver {
                solves: solves.clone(),
                delay,
            })
            .mount(&server)
            .await;
        (server, solves)
    }

    /// The store key of a mock server. Tests share the process-wide store
    /// and a later test can get the same port, so each test forgets its key
    /// before and after.
    fn key(server: &MockServer) -> String {
        format!("127.0.0.1:{}", server.address().port())
    }

    fn get(url: String) -> FetchReq {
        FetchReq {
            method: EngineMethod::Get,
            url,
            headers: vec![("User-Agent".into(), "DefinitionUA".into())],
            body: None,
        }
    }

    #[tokio::test]
    async fn a_clearance_is_kept_reused_with_its_user_agent_and_refreshed_on_a_new_challenge() {
        let tracker = MockServer::start().await;
        flaresolverr::clearances().forget(&key(&tracker));
        // With the first clearance and the solver's browser: a normal page.
        Mock::given(method("GET"))
            .and(path("/page"))
            .and(header("cookie", "cf_clearance=c1"))
            .and(header("user-agent", "SolverBrowser/1.0"))
            .respond_with(ResponseTemplate::new(200).set_body_string("direct page"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&tracker)
            .await;
        // Anything else: a challenge.
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE))
            .with_priority(5)
            .mount(&tracker)
            .await;
        let (solver, solves) = solver(Duration::ZERO).await;
        let fetcher = HttpFetcher::new(Some(&solver.uri()), None);
        let id = IndexerId::new();
        fetcher.track_as(id);
        let url = format!("{}/page", tracker.uri());

        // 1. Challenged, solved: the solver's page comes back.
        let first = fetcher.fetch(get(url.clone())).await.unwrap();
        assert_eq!(first.body, "solved page");
        assert_eq!(solves.load(Ordering::SeqCst), 1);
        let h = crate::health::indexer_health().get(id).unwrap();
        assert!(
            h.last_challenge
                .as_deref()
                .unwrap()
                .starts_with("new solve")
        );

        // 2. A fresh fetcher for the same tracker (a rebuilt provider set)
        //    reuses the kept clearance: no new solve.
        let rebuilt = HttpFetcher::new(Some(&solver.uri()), None);
        rebuilt.track_as(id);
        let second = rebuilt.fetch(get(url.clone())).await.unwrap();
        assert_eq!(second.body, "direct page");
        assert_eq!(solves.load(Ordering::SeqCst), 1, "kept clearance, no solve");
        let h = crate::health::indexer_health().get(id).unwrap();
        assert_eq!(h.last_challenge.as_deref(), Some("kept clearance"));
        assert_eq!(h.kept_count, 1);

        // 3. Challenged again with the kept clearance: one new solve, and
        //    the kept clearance is the new one.
        let third = rebuilt.fetch(get(url.clone())).await.unwrap();
        assert_eq!(third.body, "solved page");
        assert_eq!(solves.load(Ordering::SeqCst), 2);
        let host = format!("127.0.0.1:{}", tracker.address().port());
        let kept = flaresolverr::clearances().get(&host, Utc::now()).unwrap();
        assert_eq!(
            kept.cookies,
            vec![("cf_clearance".to_string(), "c2".to_string())]
        );
        flaresolverr::clearances().forget(&key(&tracker));
    }

    #[tokio::test]
    async fn one_solve_per_tracker_and_others_wait_for_it() {
        let tracker = MockServer::start().await;
        flaresolverr::clearances().forget(&key(&tracker));
        Mock::given(method("GET"))
            .and(header("cookie", "cf_clearance=c1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("direct page"))
            .with_priority(1)
            .mount(&tracker)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE))
            .with_priority(5)
            .mount(&tracker)
            .await;
        let (solver, solves) = solver(Duration::from_millis(300)).await;
        let a = HttpFetcher::new(Some(&solver.uri()), None);
        let b = HttpFetcher::new(Some(&solver.uri()), None);
        let (ra, rb) = tokio::join!(
            a.fetch(get(format!("{}/one", tracker.uri()))),
            b.fetch(get(format!("{}/two", tracker.uri())))
        );
        assert_eq!(
            solves.load(Ordering::SeqCst),
            1,
            "one solve for the tracker"
        );
        let bodies = [ra.unwrap().body, rb.unwrap().body];
        assert!(bodies.contains(&"solved page".to_string()), "{bodies:?}");
        assert!(
            bodies.contains(&"direct page".to_string()),
            "the waiter sent its own request with the clearance: {bodies:?}"
        );
        flaresolverr::clearances().forget(&key(&tracker));
    }

    #[tokio::test]
    async fn a_solve_outlives_the_search_that_started_it() {
        let tracker = MockServer::start().await;
        flaresolverr::clearances().forget(&key(&tracker));
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE))
            .mount(&tracker)
            .await;
        let (solver, solves) = solver(Duration::from_millis(300)).await;
        let fetcher = HttpFetcher::new(Some(&solver.uri()), None);
        // The hunter's per-indexer budget drops the search mid-solve.
        let dropped = tokio::time::timeout(
            Duration::from_millis(50),
            fetcher.fetch(get(format!("{}/page", tracker.uri()))),
        )
        .await;
        assert!(dropped.is_err(), "the search was cut off");
        let host = format!("127.0.0.1:{}", tracker.address().port());
        for _ in 0..50 {
            if flaresolverr::clearances().get(&host, Utc::now()).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(solves.load(Ordering::SeqCst), 1);
        assert!(
            flaresolverr::clearances().get(&host, Utc::now()).is_some(),
            "the solve finished and its clearance is kept for the next search"
        );
        flaresolverr::clearances().forget(&key(&tracker));
    }

    #[tokio::test]
    async fn an_unsolved_challenge_says_why() {
        let tracker = MockServer::start().await;
        flaresolverr::clearances().forget(&key(&tracker));
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503).set_body_string(CHALLENGE))
            .mount(&tracker)
            .await;
        let fetcher = HttpFetcher::new(None, None);
        let id = IndexerId::new();
        fetcher.track_as(id);
        let resp = fetcher
            .fetch(get(format!("{}/page", tracker.uri())))
            .await
            .unwrap();
        assert_eq!(resp.status, 503);
        let h = crate::health::indexer_health().get(id).unwrap();
        assert_eq!(
            h.last_challenge.as_deref(),
            Some("not solved: FlareSolverr is not configured")
        );
    }
}

#[cfg(test)]
mod magnet_in_download_field_tests {
    use super::*;

    fn release(download: Option<&str>) -> CardigannRelease {
        CardigannRelease {
            title: "Some.Release.1080p".into(),
            download: download.map(str::to_string),
            ..Default::default()
        }
    }

    /// The production failure, reproduced (SKADI-T-0565).
    ///
    /// Six snatches on 2026-09-10 failed with `GET magnet:?xt=urn:btih:...`. Many
    /// cardigann definitions' `download` selector yields a magnet URI, and
    /// `to_release` classified by which *field* was populated rather than by what
    /// the string was — so the magnet arrived as a `TorrentUrl` and the snatch
    /// path tried to fetch it over HTTP.
    #[test]
    fn a_magnet_in_the_download_field_is_a_magnet_not_a_url() {
        let magnet = "magnet:?xt=urn:btih:062f3f58ca0f4c3e1f0000000000000000000000&dn=x";
        let r = to_release(
            IndexerId::new(),
            "https://tracker.example",
            release(Some(magnet)),
        )
        .expect("a magnet download link is a usable release");
        match r.fetch {
            ReleaseFetch::Magnet(m) => assert_eq!(m, magnet),
            other => panic!("classified by field, not scheme: {other:?}"),
        }
    }

    #[test]
    fn an_http_download_field_is_still_a_torrent_url() {
        let r = to_release(
            IndexerId::new(),
            "https://tracker.example",
            release(Some("/download/abc.torrent")),
        )
        .expect("a relative download link is usable");
        match r.fetch {
            ReleaseFetch::TorrentUrl(u) => {
                assert_eq!(u, "https://tracker.example/download/abc.torrent");
            }
            other => panic!("a relative path must absolutize to a URL: {other:?}"),
        }
    }

    #[test]
    fn a_magnet_without_a_btih_hash_is_not_a_release() {
        // Not addressable by any downloader here, so it must not become a release
        // that later fails deep in the snatch path.
        assert!(
            to_release(
                IndexerId::new(),
                "https://tracker.example",
                release(Some("magnet:?dn=no-hash-here")),
            )
            .is_none()
        );
    }

    /// The second half of the fix: even if some future producer mis-types a link,
    /// the last point before an HTTP fetch refuses to make one.
    #[tokio::test]
    async fn fetch_never_http_gets_a_non_http_scheme() {
        const DEF: &str = concat!(
            "id: t\n",
            "name: t\n",
            "type: public\n",
            "links: [\"https://t.test/\"]\n",
            "caps: {}\n",
            "search: {}\n",
        );
        let magnet = "magnet:?xt=urn:btih:084eeb77b8eefe1a0000000000000000000000ab";
        // A definition with no `download.infohash` block — the path that would
        // otherwise reach `magnet_from_torrent_link` and issue the GET.
        let ix = CardigannIndexer::new(
            IndexerId::new(),
            std::sync::Arc::new(
                skadi_cardigann::parse_definition(DEF).expect("minimal definition parses"),
            ),
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
        );
        let out: ReleaseFetch = ix
            .resolve_fetch(&ReleaseFetch::TorrentUrl(magnet.into()))
            .await
            .expect("a mis-typed magnet must not fail the snatch");
        match out {
            ReleaseFetch::Magnet(m) => assert_eq!(m, magnet),
            other => panic!("expected the magnet to be recovered, got {other:?}"),
        }
    }
}

/// The HTTP client: proxy set-up and error causes (SKADI-T-0729).
#[cfg(test)]
mod fetcher_tests {
    use super::*;

    fn get(url: String) -> FetchReq {
        FetchReq {
            method: EngineMethod::Get,
            url,
            headers: Vec::new(),
            body: None,
        }
    }

    /// SKADI-T-0729: a proxy that cannot be applied refuses every fetch, with
    /// the reason, rather than sending the request out directly.
    #[tokio::test]
    async fn an_invalid_proxy_refuses_fetches_instead_of_going_direct() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(0)
            .mount(&tracker)
            .await;

        let fetcher = HttpFetcher::new(None, Some("http://[not a proxy"));
        let err = fetcher
            .fetch(get(format!("{}/q", tracker.uri())))
            .await
            .expect_err("no request without the proxy");
        assert!(
            err.0.contains("proxy is configured but not valid"),
            "names the cause: {}",
            err.0
        );
        let err = fetcher
            .fetch_bytes(&format!("{}/t.torrent", tracker.uri()))
            .await
            .expect_err("no download without the proxy");
        assert!(err.contains("proxy is configured but not valid"), "{err}");
        // `expect(0)` is checked when the server drops.
    }

    /// SKADI-T-0729: a failed request names its cause, not only reqwest's
    /// "error sending request for url (...)".
    #[tokio::test]
    async fn a_failed_fetch_names_its_cause() {
        // Bind then drop a listener, so the port is closed.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let fetcher = HttpFetcher::new(None, None);
        let err = fetcher
            .fetch(get(format!("http://127.0.0.1:{port}/q")))
            .await
            .expect_err("closed port");
        assert!(err.0.contains("error sending request"), "{}", err.0);
        assert!(
            err.0.to_lowercase().contains("refused"),
            "the source chain is kept: {}",
            err.0
        );
    }

    /// A fake proxy that answers every CONNECT with a reply that is not HTTP,
    /// so each tunnel fails at the connect stage. Returns its URL and a count
    /// of the connections it took.
    async fn broken_proxy() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(b"\x16\x03 not http\r\n\r\n").await;
            }
        });
        (format!("http://{addr}"), count)
    }

    /// SKADI-T-0731: a connect-stage failure is tried once more, not more.
    #[tokio::test]
    async fn a_failed_tunnel_is_tried_once_more() {
        let (proxy, connections) = broken_proxy().await;
        let fetcher = HttpFetcher::new(None, Some(&proxy));
        let err = fetcher
            .fetch(get("https://tracker.example/q".into()))
            .await
            .expect_err("the proxy never opens a tunnel");
        assert!(!err.0.is_empty());
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);

        let (proxy, connections) = broken_proxy().await;
        let fetcher = HttpFetcher::new(None, Some(&proxy));
        let _ = fetcher
            .fetch_bytes("https://tracker.example/t.torrent")
            .await;
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// SKADI-T-0731: an HTTP status is an answer, not a connect failure.
    #[tokio::test]
    async fn an_http_error_status_is_not_retried() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let tracker = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&tracker)
            .await;
        let fetcher = HttpFetcher::new(None, None);
        let resp = fetcher
            .fetch(get(format!("{}/q", tracker.uri())))
            .await
            .unwrap();
        assert_eq!(resp.status, 500);
    }

    #[test]
    fn error_chain_skips_a_repeated_message() {
        #[derive(Debug)]
        struct E(&'static str, Option<Box<E>>);
        impl std::fmt::Display for E {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for E {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.1.as_deref().map(|e| e as _)
            }
        }
        let e = E(
            "outer: inner",
            Some(Box::new(E("inner", Some(Box::new(E("root", None)))))),
        );
        assert_eq!(error_chain(&e), "outer: inner: root");
    }
}

/// A per-indexer site URL in place of the definition's first link (SKADI-T-0730).
#[cfg(test)]
mod site_url_tests {
    use super::*;

    const DEF: &str = r#"
id: synthsite
name: SynthSite
type: public
caps:
  categorymappings: [{id: "1", cat: Movies}]
  modes: {search: [q]}
search:
  paths:
    - path: "search?q={{ .Keywords }}"
      response: {type: json}
  rows: {selector: "$"}
  fields:
    title: {selector: name}
    download: {selector: link}
    size: {selector: size}
    seeders: {selector: seeders}
    category: {selector: category}
"#;

    struct Q(Vec<String>, skadi_core::ExternalIds);
    impl SearchQuery for Q {
        fn kind(&self) -> MediaKind {
            MediaKind::Movie
        }
        fn titles(&self) -> &[String] {
            &self.0
        }
        fn year(&self) -> Option<u16> {
            None
        }
        fn external_ids(&self) -> &skadi_core::ExternalIds {
            &self.1
        }
        fn categories(&self) -> &[Category] {
            &[]
        }
    }

    #[tokio::test]
    async fn search_and_download_links_use_the_site_url_not_the_first_link() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let site = MockServer::start().await;
        let body = r#"[{"name":"Some Book 2020","link":"get/1.torrent","size":"1000","seeders":"5","category":"1"}]"#;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&site)
            .await;

        let mut def = skadi_cardigann::parse_definition(DEF).unwrap();
        // The first link is a closed port: a request there would fail.
        def.links = vec!["http://127.0.0.1:1/".into()];
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        )
        .with_site_url(&format!("{}/", site.uri()));

        let q = Q(vec!["Some Book".into()], Default::default());
        let releases = idx.search(&q).await.expect("search goes to the site URL");
        assert_eq!(releases.len(), 1);
        match &releases[0].fetch {
            ReleaseFetch::TorrentUrl(u) => {
                assert_eq!(u, &format!("{}/get/1.torrent", site.uri()));
            }
            other => panic!("expected a torrent URL on the site URL, got {other:?}"),
        }
    }

    #[test]
    fn the_site_url_is_the_sitelink_of_templates() {
        let def = skadi_cardigann::parse_definition(DEF).unwrap();
        let idx = CardigannIndexer::new(
            IndexerId::new(),
            Arc::new(def),
            &BTreeMap::new(),
            None,
            None,
            None,
        )
        .with_site_url("http://ebb.la");
        assert_eq!(idx.base_url, "http://ebb.la");
        assert_eq!(
            idx.config.get("sitelink"),
            Some(&TVal::Str("http://ebb.la/".into()))
        );
    }
}
