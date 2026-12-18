//! HTTP client for `SoundCloud` API v2 with shared proxy egress, token-bucket
//! rate limiting, transient retry/backoff (`408`/`429`/`5xx`/transport),
//! `client_id` discovery/rotation, and a dedicated no-global-timeout media
//! agent for HLS manifest and segment downloads.

use crate::codes;
use serde::de::DeserializeOwned;
use std::io::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};
use url::Url;

const DEFAULT_API_BASE: &str = "https://api-v2.soundcloud.com";
const DEFAULT_WEB_BASE: &str = "https://soundcloud.com";
const DEFAULT_ART_BASE: &str = "https://i1.sndcdn.com";
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const BUCKET_CAPACITY: f64 = 12.0;
const BUCKET_REFILL_PER_SEC: f64 = 6.0;
const MAX_API_RETRIES: u8 = 2;
const MAX_RETRY_AFTER_SECS: u64 = 5;
const API_RETRY_BUDGET: Duration = Duration::from_secs(8);
const TOKEN_ROTATION_COOLDOWN: Duration = Duration::from_secs(600);
const MAX_MEDIA_REDIRECTS: u8 = 5;

const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(20);
const MEDIA_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MEDIA_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
const MEDIA_READ_TIMEOUT: Duration = Duration::from_secs(30);

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
    bypass: bool,
}

impl TokenBucket {
    fn new(bypass: bool) -> Self {
        Self {
            tokens: BUCKET_CAPACITY,
            last_refill: Instant::now(),
            bypass,
        }
    }

    fn take(&mut self) -> Option<Duration> {
        if self.bypass {
            return None;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.tokens = (self.tokens + elapsed * BUCKET_REFILL_PER_SEC).min(BUCKET_CAPACITY);
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            None
        } else {
            let need = (1.0 - self.tokens) / BUCKET_REFILL_PER_SEC;
            self.tokens = 0.0;
            Some(Duration::from_secs_f64(need.clamp(0.01, 2.0)))
        }
    }
}

pub(crate) struct ScHttpClient {
    agent: Agent,
    media: Agent,
    api_base: String,
    web_base: String,
    art_base: String,
    configured_client_id: Option<String>,
    client_id: Mutex<Option<String>>,
    bucket: Mutex<TokenBucket>,
    last_token_rotation: Mutex<Option<Instant>>,
}

impl ScHttpClient {
    pub(crate) fn from_env() -> Result<Self, String> {
        let [api_base, web_base, art_base] = bases(&|k| std::env::var(k).ok());
        let configured_client_id = std::env::var("TIMBRE_SC_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let raw_proxy = std::env::var("TIMBRE_PROXY_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Self::build(
            [api_base, web_base, art_base],
            configured_client_id,
            raw_proxy.as_deref(),
            DEFAULT_API_TIMEOUT,
        )
    }

    fn build(
        [api_base, web_base, art_base]: [String; 3],
        configured_client_id: Option<String>,
        raw_proxy: Option<&str>,
        api_timeout: Duration,
    ) -> Result<Self, String> {
        let proxy = match raw_proxy {
            Some(raw) => Some(
                ureq::Proxy::new(raw).map_err(|err| format!("invalid TIMBRE_PROXY_URL: {err}"))?,
            ),
            None => None,
        };
        let agent: Agent = Agent::config_builder()
            .timeout_global(Some(api_timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(proxy.clone())
            .build()
            .into();
        // Media bodies can take minutes to drain under host backpressure or
        // slow links; bound connect, response head and per-read stalls only.
        let media: Agent = Agent::config_builder()
            .timeout_connect(Some(MEDIA_CONNECT_TIMEOUT))
            .timeout_recv_response(Some(MEDIA_RESPONSE_TIMEOUT))
            .timeout_per_read(Some(MEDIA_READ_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(proxy)
            .build()
            .into();
        let is_loopback =
            api_base.starts_with("http://127.0.0.1") || api_base.starts_with("http://localhost");
        Ok(Self {
            agent,
            media,
            api_base,
            web_base,
            art_base,
            client_id: Mutex::new(configured_client_id.clone()),
            configured_client_id,
            bucket: Mutex::new(TokenBucket::new(is_loopback)),
            last_token_rotation: Mutex::new(None),
        })
    }

    pub(crate) fn art_base(&self) -> &str {
        &self.art_base
    }

    pub(crate) fn api_base(&self) -> &str {
        self.api_base.trim_end_matches('/')
    }

    /// `next_href` cursors carry the OAuth header, so they must stay on the API origin.
    pub(crate) fn is_api_url(&self, raw: &str) -> bool {
        match (Url::parse(raw), Url::parse(&self.api_base)) {
            (Ok(a), Ok(b)) => a.origin() == b.origin(),
            _ => false,
        }
    }

    /// Media manifests and segments are fetched only from `SoundCloud` CDN
    /// hosts over HTTPS (or the mock origin when `mock-endpoints` is enabled).
    pub(crate) fn is_allowed_media_url(&self, raw: &str) -> bool {
        let Ok(url) = Url::parse(raw) else {
            return false;
        };
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        if cfg!(feature = "mock-endpoints")
            && (Url::parse(&self.api_base).is_ok_and(|b| b.origin() == url.origin())
                || Url::parse(&self.web_base).is_ok_and(|b| b.origin() == url.origin()))
        {
            return true;
        }
        url.scheme() == "https"
            && url.port().is_none()
            && url.host_str().is_some_and(|h| {
                let h = h.to_ascii_lowercase();
                h == "sndcdn.com"
                    || h.ends_with(".sndcdn.com")
                    || h == "soundcloud.cloud"
                    || h.ends_with(".soundcloud.cloud")
            })
    }

    /// Execute an anonymous media `GET` (no `Authorization` or `client_id`) on
    /// the no-global-timeout media agent, validating every redirect hop
    /// against `is_allowed_media_url`.
    pub(crate) fn media_get(
        &self,
        raw_url: &str,
        byte_range: Option<(u64, u64)>,
    ) -> Result<Response<Body>, PluginError> {
        let mut current = Url::parse(raw_url).map_err(|_| {
            PluginError::new(codes::FOREIGN_URL, "invalid media URL", false).with_status(502)
        })?;
        for _ in 0..=MAX_MEDIA_REDIRECTS {
            if !self.is_allowed_media_url(current.as_str()) {
                return Err(PluginError::new(
                    codes::FOREIGN_URL,
                    "media URL points outside allowed SoundCloud CDN hosts",
                    false,
                )
                .with_status(502));
            }
            let mut req = self
                .media
                .get(current.as_str())
                .header("User-Agent", DEFAULT_USER_AGENT);
            if let Some((start, end)) = byte_range {
                req = req.header("Range", &format!("bytes={start}-{end}"));
            }
            let resp = req.call().map_err(|err| {
                let reason = transport_reason(&err);
                PluginError::new(
                    codes::TRANSPORT,
                    format!("SoundCloud media CDN {reason}"),
                    true,
                )
                .with_status(502)
            })?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let Some(loc) = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Err(PluginError::new(
                        codes::HTTP,
                        format!("SoundCloud media CDN returned HTTP {status} without location"),
                        true,
                    )
                    .with_status(502));
                };
                current = current.join(loc).map_err(|_| {
                    PluginError::new(
                        codes::FOREIGN_URL,
                        "SoundCloud media redirect URL was invalid",
                        false,
                    )
                    .with_status(502)
                })?;
                continue;
            }
            return Ok(resp);
        }
        Err(PluginError::new(
            codes::HTTP,
            "SoundCloud media CDN exceeded redirect limit",
            true,
        )
        .with_status(502))
    }

    /// Execute a `GET` request against `{api_base}{path}` with automatic
    /// `client_id` injection, rotation on `401`/`403`, optional OAuth header,
    /// and transient retry/backoff.
    pub(crate) fn get_api_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        oauth_token: Option<&str>,
    ) -> Result<T, PluginError> {
        let base = format!("{}{}", self.api_base.trim_end_matches('/'), path);
        let mut parsed =
            Url::parse(&base).map_err(|_| PluginError::internal("failed to construct API URL"))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            for &(k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        self.get_url_json(parsed.as_str(), oauth_token)
    }

    /// Execute a `GET` request against an absolute `SoundCloud` API URL
    /// (such as `transcoding.url` or `next_href`), ensuring `client_id` is
    /// present and refreshed once if rejected with `401`/`403`. URLs off the
    /// API origin are refused: they come from upstream JSON and would carry
    /// the OAuth header and `track_authorization`.
    pub(crate) fn get_url_json<T: DeserializeOwned>(
        &self,
        raw_url: &str,
        oauth_token: Option<&str>,
    ) -> Result<T, PluginError> {
        if !self.is_api_url(raw_url) {
            return Err(PluginError::new(
                codes::FOREIGN_URL,
                "upstream pointed a request outside the API origin",
                false,
            )
            .with_status(502));
        }
        let mut active_cid = self.ensure_client_id(None)?;
        for cid_attempt in 0_u8..2 {
            let signed_url = attach_client_id(raw_url, &active_cid)?;
            let (status, retry_after, body) = self.get_with_retry(&signed_url, oauth_token)?;
            if matches!(status, 401 | 403)
                && cid_attempt == 0
                && self.configured_client_id.is_none()
                && self.token_rotation_allowed(oauth_token)
                && let Ok(refreshed) = self.ensure_client_id(Some(&active_cid))
            {
                active_cid = refreshed;
                continue;
            }
            return decode_api_response(status, retry_after, &body);
        }
        Err(PluginError::new(codes::AUTH_FAILED, "API authorization failed", true).with_status(502))
    }

    fn get_with_retry(
        &self,
        url: &str,
        oauth_token: Option<&str>,
    ) -> Result<(u16, Option<u64>, String), PluginError> {
        let started = Instant::now();
        let path_label = url_path_only(url);
        for attempt in 0_u8..=MAX_API_RETRIES {
            self.wait_token();
            let mut req = self
                .agent
                .get(url)
                .header("User-Agent", DEFAULT_USER_AGENT)
                .header("Accept", "application/json");
            if let Some(tok) = oauth_token {
                req = req.header("Authorization", &format!("OAuth {tok}"));
            }
            let mut resp = match req.call() {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if attempt < MAX_API_RETRIES && started.elapsed() < API_RETRY_BUDGET {
                        log_api_retry(path_label.as_str(), attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_api_failure(path_label.as_str(), attempt + 1, reason, None);
                    return Err(PluginError::new(
                        codes::TRANSPORT,
                        format!("SoundCloud API {reason}"),
                        true,
                    )
                    .with_status(502));
                }
            };
            let status = resp.status().as_u16();
            let retry_after = parse_retry_after(&resp);
            if status == 429 && attempt < MAX_API_RETRIES {
                if let Some(secs) = retry_after
                    && secs > MAX_RETRY_AFTER_SECS
                {
                    return Ok((status, Some(secs), String::new()));
                }
                let backoff = retry_after.map_or_else(
                    || Duration::from_millis(250_u64 << u32::from(attempt)),
                    Duration::from_secs,
                );
                log_api_retry(path_label.as_str(), attempt + 1, "rate_limited", Some(429));
                std::thread::sleep(backoff);
                continue;
            }
            if is_transient_http_status(status)
                && attempt < MAX_API_RETRIES
                && started.elapsed() < API_RETRY_BUDGET
            {
                log_api_retry(
                    path_label.as_str(),
                    attempt + 1,
                    "transient_http",
                    Some(status),
                );
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            let body = match resp.body_mut().read_to_string() {
                Ok(body) => body,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if attempt < MAX_API_RETRIES && started.elapsed() < API_RETRY_BUDGET {
                        log_api_retry(path_label.as_str(), attempt + 1, "body_read", Some(status));
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_api_failure(path_label.as_str(), attempt + 1, reason, Some(status));
                    return Err(PluginError::new(
                        codes::BODY,
                        format!("SoundCloud API response body interrupted ({reason})"),
                        true,
                    )
                    .with_status(502));
                }
            };
            return Ok((status, retry_after, body));
        }
        Err(
            PluginError::new(codes::RATE_LIMITED, "SoundCloud API rate limited", true)
                .with_status(429),
        )
    }

    fn wait_token(&self) {
        let sleep_for = {
            let mut guard = self
                .bucket
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        if let Some(dur) = sleep_for {
            std::thread::sleep(dur);
        }
    }

    /// A 401/403 on a request carrying a user token usually means the token
    /// expired, so those rotations happen at most once per cooldown window.
    fn token_rotation_allowed(&self, oauth_token: Option<&str>) -> bool {
        if oauth_token.is_none() {
            return true;
        }
        let mut last = self
            .last_token_rotation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < TOKEN_ROTATION_COOLDOWN) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    fn ensure_client_id(&self, stale: Option<&str>) -> Result<String, PluginError> {
        {
            let guard = self
                .client_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.as_deref()
                && stale != Some(existing)
            {
                return Ok(existing.to_owned());
            }
        }
        let scraped = self.scrape_client_id()?;
        *self
            .client_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(scraped.clone());
        Ok(scraped)
    }

    fn scrape_client_id(&self) -> Result<String, PluginError> {
        let html = self.fetch_plain_text(&self.web_base)?;
        let scripts = extract_asset_scripts(&html, &self.web_base);
        for script_url in scripts.into_iter().rev() {
            if let Ok(js) = self.fetch_plain_text(&script_url)
                && let Some(cid) = scan_js_for_client_id(&js)
            {
                return Ok(cid);
            }
        }
        Err(PluginError::new(
            codes::CLIENT_ID_UNAVAILABLE,
            "could not discover public client_id from web assets",
            true,
        )
        .with_status(502))
    }

    fn fetch_plain_text(&self, url: &str) -> Result<String, PluginError> {
        let started = Instant::now();
        for attempt in 0_u8..=MAX_API_RETRIES {
            self.wait_token();
            let mut resp = match self
                .agent
                .get(url)
                .header("User-Agent", DEFAULT_USER_AGENT)
                .call()
            {
                Ok(resp) => resp,
                Err(err) => {
                    if attempt < MAX_API_RETRIES && started.elapsed() < API_RETRY_BUDGET {
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    let reason = transport_reason(&err);
                    return Err(PluginError::new(
                        codes::TRANSPORT,
                        format!("SoundCloud web asset {reason}"),
                        true,
                    )
                    .with_status(502));
                }
            };
            let status = resp.status().as_u16();
            if (status == 429 || is_transient_http_status(status))
                && attempt < MAX_API_RETRIES
                && started.elapsed() < API_RETRY_BUDGET
            {
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(PluginError::new(
                    codes::ASSET_STATUS,
                    format!("asset fetch returned HTTP {status}"),
                    status >= 500 || status == 429,
                )
                .with_status(502));
            }
            match resp.body_mut().read_to_string() {
                Ok(text) => return Ok(text),
                Err(_) if attempt < MAX_API_RETRIES && started.elapsed() < API_RETRY_BUDGET => {
                    std::thread::sleep(transient_backoff(attempt));
                }
                Err(_) => {
                    return Err(PluginError::new(
                        codes::BODY,
                        "SoundCloud web asset body interrupted",
                        true,
                    )
                    .with_status(502));
                }
            }
        }
        Err(PluginError::new(
            codes::TRANSPORT,
            "SoundCloud web asset request failed",
            true,
        )
        .with_status(502))
    }
}

pub(crate) const fn is_transient_http_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504)
}

pub(crate) const fn transient_backoff(attempt: u8) -> Duration {
    match attempt {
        0 => Duration::from_millis(150),
        1 => Duration::from_millis(350),
        _ => Duration::from_millis(750),
    }
}

pub(crate) fn parse_retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Fixed-text classification of `ureq::Error` safe for logs and `PluginError`
/// messages (never exposes URLs, query parameters, or credentials).
pub(crate) fn transport_reason(err: &ureq::Error) -> &'static str {
    match err {
        ureq::Error::Timeout(_) => "request timed out",
        ureq::Error::HostNotFound => "DNS lookup failed",
        ureq::Error::ConnectionFailed => "connection failed",
        ureq::Error::Tls(_) => "TLS handshake failed",
        ureq::Error::TooManyRedirects => "exceeded redirect limit",
        ureq::Error::BodyStalled => "response body stalled",
        ureq::Error::Io(io_err) => match io_err.kind() {
            std::io::ErrorKind::TimedOut => "socket timed out",
            std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof => "connection reset by peer",
            std::io::ErrorKind::ConnectionRefused => "connection refused",
            _ => "network I/O error",
        },
        _ => "transport error",
    }
}

fn url_path_only(raw: &str) -> String {
    Url::parse(raw).map_or_else(|_| "<invalid>".to_owned(), |u| u.path().to_owned())
}

fn log_api_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_api_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// API, web and art bases. The overrides exist for the mock suite; without
/// `mock-endpoints` the OAuth token only ever goes to the real hosts.
fn bases(get: Lookup<'_>) -> [String; 3] {
    let pick = |key: &str, default: &str| {
        get(key)
            .filter(|_| cfg!(feature = "mock-endpoints"))
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    [
        pick("TIMBRE_SC_API_BASE", DEFAULT_API_BASE),
        pick("TIMBRE_SC_WEB_BASE", DEFAULT_WEB_BASE),
        pick("TIMBRE_SC_ART_BASE", DEFAULT_ART_BASE),
    ]
}

fn attach_client_id(raw_url: &str, client_id: &str) -> Result<String, PluginError> {
    let mut parsed =
        Url::parse(raw_url).map_err(|_| PluginError::internal("invalid upstream URL"))?;
    let existing: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "client_id")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in existing {
            qp.append_pair(&k, &v);
        }
        qp.append_pair("client_id", client_id);
    }
    Ok(parsed.into())
}

fn decode_api_response<T: DeserializeOwned>(
    status: u16,
    retry_after: Option<u64>,
    body: &str,
) -> Result<T, PluginError> {
    match status {
        200..=299 => serde_json::from_str(body).map_err(|_| {
            PluginError::new(
                codes::DECODE,
                "SoundCloud API response was not valid JSON",
                false,
            )
            .with_status(502)
        }),
        400 => Err(PluginError::invalid_request(
            "SoundCloud API rejected the request",
        )),
        401 => Err(PluginError::new(
            codes::UNAUTHORIZED,
            "SoundCloud rejected the OAuth token",
            false,
        )
        .with_status(401)),
        403 => Err(
            PluginError::new(codes::FORBIDDEN, "SoundCloud denied access", false).with_status(403),
        ),
        404 => Err(PluginError::not_found("SoundCloud resource was not found")),
        429 => Err(PluginError::new(
            codes::RATE_LIMITED,
            match retry_after {
                Some(secs) => format!("SoundCloud rate limited requests; retry after {secs}s"),
                None => "SoundCloud rate limited requests".to_owned(),
            },
            true,
        )
        .with_status(429)),
        other => Err(PluginError::new(
            codes::HTTP,
            format!("SoundCloud API returned HTTP {other}"),
            other >= 500 || other == 408,
        )
        .with_status(502)),
    }
}

pub(crate) fn extract_asset_scripts(html: &str, web_base: &str) -> Vec<String> {
    let mut out = Vec::new();
    let base = Url::parse(web_base).ok();
    let mut rest = html;
    while let Some(pos) = rest.find("src=\"") {
        let after = rest.get(pos + 5..).unwrap_or("");
        let Some(end) = after.find('"') else {
            break;
        };
        let candidate = after.get(..end).unwrap_or("");
        if std::path::Path::new(candidate)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
            && (candidate.contains("/assets/") || candidate.contains("a-v2.sndcdn.com"))
            && let Some(ref b) = base
            && let Ok(resolved) = b.join(candidate)
            && script_origin_ok(&resolved, b)
        {
            out.push(resolved.into());
        }
        rest = after.get(end + 1..).unwrap_or("");
    }
    out
}

/// The page itself or the `SoundCloud` CDN over https; a `src` pointing
/// anywhere else is not fetched.
fn script_origin_ok(script: &Url, page: &Url) -> bool {
    if script.origin() == page.origin() {
        return true;
    }
    script.scheme() == "https"
        && script.port().is_none()
        && script
            .host_str()
            .is_some_and(|h| h == "sndcdn.com" || h.ends_with(".sndcdn.com"))
}

pub(crate) fn scan_js_for_client_id(js: &str) -> Option<String> {
    for needle in ["client_id:\"", "client_id:'", "client_id="] {
        let mut rest = js;
        while let Some(pos) = rest.find(needle) {
            let after = rest.get(pos + needle.len()..).unwrap_or("");
            let candidate: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if (24..=40).contains(&candidate.len()) {
                return Some(candidate);
            }
            rest = after;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn offline_client() -> ScHttpClient {
        ScHttpClient {
            agent: Agent::config_builder().build().into(),
            media: Agent::config_builder().build().into(),
            api_base: "https://api-v2.soundcloud.com".to_owned(),
            web_base: "https://soundcloud.com".to_owned(),
            art_base: DEFAULT_ART_BASE.to_owned(),
            configured_client_id: Some("cid".to_owned()),
            client_id: Mutex::new(Some("cid".to_owned())),
            bucket: Mutex::new(TokenBucket::new(true)),
            last_token_rotation: Mutex::new(None),
        }
    }

    #[test]
    fn oauth_request_to_foreign_origin_is_refused() {
        let client = offline_client();
        for url in [
            "https://evil.example/media/soundcloud:tracks:1/stream/hls",
            "http://api-v2.soundcloud.com/media/x",
            "https://api-v2.soundcloud.com.evil.example/media/x",
        ] {
            let err = client
                .get_url_json::<serde_json::Value>(url, Some("user-token"))
                .err();
            assert_eq!(
                err.map(|e| e.code),
                Some(codes::FOREIGN_URL.to_owned()),
                "{url}"
            );
        }
    }

    #[test]
    fn media_url_allowlist_permits_only_soundcloud_cdn_in_prod() {
        let client = offline_client();
        assert!(client.is_allowed_media_url(
            "https://playback.media-streaming.soundcloud.cloud/abc/data000.m4s?Signature=x"
        ));
        assert!(client.is_allowed_media_url("https://cf-hls-media.sndcdn.com/media/a.mp3"));
        for bad in [
            "http://cf-hls-media.sndcdn.com/media/a.mp3",
            "https://evil.example/a.m4s",
            "https://sndcdn.com.evil.example/a.m4s",
            "https://cf-hls-media.sndcdn.com:8443/a.m4s",
            "https://user:pass@cf-hls-media.sndcdn.com/a.m4s",
        ] {
            assert!(!client.is_allowed_media_url(bad), "{bad}");
        }
    }

    #[test]
    fn asset_scripts_come_from_the_page_or_the_cdn() {
        let html = concat!(
            r#"<script src="https://a-v2.sndcdn.com/assets/0-abc.js"></script>"#,
            r#"<script src="http://a-v2.sndcdn.com/assets/1-abc.js"></script>"#,
            r#"<script src="https://evil.example/assets/2-abc.js"></script>"#,
            r#"<script src="https://a-v2.sndcdn.com.evil.example/assets/3-abc.js"></script>"#,
            r#"<script src="//evil.example/assets/4-abc.js"></script>"#,
            r#"<script src="https://a-v2.sndcdn.com:8443/assets/5-abc.js"></script>"#,
            r#"<script src="/assets/6-abc.js"></script>"#,
        );
        assert_eq!(
            extract_asset_scripts(html, "https://soundcloud.com"),
            [
                "https://a-v2.sndcdn.com/assets/0-abc.js",
                "https://soundcloud.com/assets/6-abc.js",
            ]
        );
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let got = bases(&|k: &str| k.starts_with("TIMBRE_SC_").then(|| mock.to_owned()));
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(got, [mock, mock, mock]);
        } else {
            assert_eq!(got, [DEFAULT_API_BASE, DEFAULT_WEB_BASE, DEFAULT_ART_BASE]);
        }
    }

    #[test]
    fn transient_503_and_reset_recover_while_404_is_not_retried() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4).flatten() {
                let mut s = stream;
                let Ok(clone) = s.try_clone() else { continue };
                let mut r = BufReader::new(clone);
                let mut req_line = String::new();
                if r.read_line(&mut req_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 2 {
                    line.clear();
                }
                let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                if req_line.contains("/missing") {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                    continue;
                }
                match n {
                    0 => {
                        // Drop immediately to simulate TCP reset / early EOF.
                    }
                    1 => {
                        let _ = s.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                    }
                    _ => {
                        let _ = s.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\nConnection: close\r\n\r\n{\"ok\":42}",
                        );
                    }
                }
            }
        });

        let base = format!("http://{addr}");
        let client = ScHttpClient::build(
            [base.clone(), base.clone(), DEFAULT_ART_BASE.to_owned()],
            Some("mock-cid".to_owned()),
            None,
            Duration::from_secs(5),
        )?;
        let val: serde_json::Value = client
            .get_api_json("/flaky", &[], None)
            .map_err(|e| format!("flaky failed: {e}"))?;
        assert_eq!(val.get("ok").and_then(serde_json::Value::as_u64), Some(42));
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        // 404 must fail immediately without retrying.
        let before = hits.load(Ordering::SeqCst);
        let err = client
            .get_api_json::<serde_json::Value>("/missing", &[], None)
            .err()
            .ok_or_else(|| "expected 404".to_owned())?;
        assert_eq!(
            (err.code.as_str(), err.status, err.retryable),
            ("not_found", 404, false)
        );
        assert_eq!(hits.load(Ordering::SeqCst), before + 1);
        Ok(())
    }

    fn trickle(mut stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        while reader.read_line(&mut line)? > 2 {
            line.clear();
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\nConnection: close\r\n\r\n")?;
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(250));
            stream.write_all(b"abcd")?;
            stream.flush()?;
        }
        Ok(())
    }

    #[test]
    fn media_body_outlives_api_timeout() -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2).flatten() {
                let _ = trickle(stream);
            }
        });
        let base = format!("http://{addr}");
        let client = ScHttpClient::build(
            [base.clone(), base.clone(), DEFAULT_ART_BASE.to_owned()],
            Some("mock-cid".to_owned()),
            None,
            Duration::from_secs(1),
        )?;
        let url = format!("{base}/media");
        // Media agent completes a 2.5s trickle despite the 1s API global timeout.
        let resp = client.media.get(&url).call().map_err(|e| e.to_string())?;
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        assert_eq!(body.len(), 40);

        // API agent keeps its 1s global timeout and fails on the same trickle.
        let api_res = client
            .agent
            .get(&url)
            .call()
            .and_then(|r| r.into_body().read_to_vec());
        assert!(api_res.is_err(), "API agent must keep its global timeout");
        Ok(())
    }
}
