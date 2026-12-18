//! Apple Music Web API (`amp-api.music.apple.com`) HTTP transport:
//! - Optional `TIMBRE_APPLE_DEV_TOKEN`, or automatic discovery and rotation of
//!   the public web developer JWT from `music.apple.com`.
//! - Optional per-request `Media-User-Token` header for personal library ops.
//! - Strict API origin enforcement (redirects disabled; off-origin `next`
//!   cursors refused before any credential is sent).
//! - Per-account capped storefront cache keyed by `(account_id, sha256(token))`.
//! - `429 Retry-After` backoff and shared `TIMBRE_PROXY_URL` egress.

use crate::codes;
use crate::model::{DEFAULT_STOREFRONT, normalize_lang, normalize_storefront, text};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::io::{Read as _, Write as _};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};
use url::Url;

const DEFAULT_API_BASE: &str = "https://amp-api.music.apple.com";
const DEFAULT_WEB_BASE: &str = "https://music.apple.com";
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const API_ORIGIN_HEADER: &str = "https://music.apple.com";
const API_REFERER_HEADER: &str = "https://music.apple.com/";

const MAX_RETRY_SLEEP_SECS: u64 = 5;
const MAX_RETRIES: u8 = 2;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
const TOKEN_ROTATION_COOLDOWN: Duration = Duration::from_mins(10);
const STOREFRONT_CAP: usize = 256;
const STOREFRONT_TTL: Duration = Duration::from_mins(30);
const STOREFRONT_RETRY_TTL: Duration = Duration::from_secs(60);
const MAX_WEB_SCRIPTS: usize = 12;
const MAX_WEB_REDIRECTS: u8 = 3;
const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
const MAX_API_BODY_BYTES: u64 = 8 * 1024 * 1024;

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(get: Lookup<'_>, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Base-URL overrides exist only for the mock suite. Without `mock-endpoints`,
/// credentials only ever go to Apple's real origins.
fn endpoint(get: Lookup<'_>, key: &str) -> Option<String> {
    if cfg!(feature = "mock-endpoints") {
        setting(get, key).map(|s| s.trim_end_matches('/').to_owned())
    } else {
        None
    }
}

pub(crate) struct Config {
    pub(crate) api_base: String,
    pub(crate) web_base: String,
    pub(crate) art_base: Option<String>,
    pub(crate) dev_token: Option<String>,
    pub(crate) storefront: Option<String>,
    pub(crate) lang: Option<String>,
    pub(crate) proxy: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_base", &self.api_base)
            .field("web_base", &self.web_base)
            .field("art_base", &self.art_base)
            .field("dev_token", &self.dev_token.as_ref().map(|_| "[REDACTED]"))
            .field("storefront", &self.storefront)
            .field("lang", &self.lang)
            .field("proxy", &self.proxy.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: Lookup<'_>) -> Self {
        let api_base =
            endpoint(get, "TIMBRE_APPLE_API_BASE").unwrap_or_else(|| DEFAULT_API_BASE.to_owned());
        let web_base =
            endpoint(get, "TIMBRE_APPLE_WEB_BASE").unwrap_or_else(|| DEFAULT_WEB_BASE.to_owned());
        let art_base = endpoint(get, "TIMBRE_APPLE_ART_BASE");
        let dev_token = setting(get, "TIMBRE_APPLE_DEV_TOKEN").map(|raw| {
            raw.strip_prefix("Bearer ")
                .or_else(|| raw.strip_prefix("bearer "))
                .unwrap_or(&raw)
                .trim()
                .to_owned()
        });
        let storefront = setting(get, "TIMBRE_APPLE_STOREFRONT")
            .as_deref()
            .and_then(normalize_storefront);
        let lang = setting(get, "TIMBRE_APPLE_LANG")
            .as_deref()
            .and_then(normalize_lang);
        let proxy = setting(get, "TIMBRE_PROXY_URL");
        Self {
            api_base,
            web_base,
            art_base,
            dev_token: dev_token.filter(|t| !t.is_empty()),
            storefront,
            lang,
            proxy,
        }
    }
}

struct StorefrontEntry {
    storefront: String,
    stored_at: Instant,
    ttl: Duration,
}

type StorefrontKey = (String, [u8; 32]);

pub(crate) struct AppleClient {
    agent: Agent,
    web_agent: Agent,
    pub(crate) cfg: Config,
    dev_token: Mutex<Option<String>>,
    last_rotation: Mutex<Option<Instant>>,
    storefronts: Mutex<HashMap<StorefrontKey, StorefrontEntry>>,
}

impl fmt::Debug for AppleClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleClient")
            .field("cfg", &self.cfg)
            .field("dev_token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl AppleClient {
    pub(crate) fn new(cfg: Config) -> Result<Self, String> {
        let proxy = cfg
            .proxy
            .as_deref()
            .map(ureq::Proxy::new)
            .transpose()
            .map_err(|e| format!("invalid TIMBRE_PROXY_URL: {e}"))?;
        // Disable redirects on the API agent so Authorization and
        // Media-User-Token can never be forwarded to a foreign host.
        let agent: Agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(proxy.clone())
            .build()
            .into();
        let web_agent: Agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(proxy)
            .build()
            .into();
        let initial_token = cfg.dev_token.clone();
        Ok(Self {
            agent,
            web_agent,
            cfg,
            dev_token: Mutex::new(initial_token),
            last_rotation: Mutex::new(None),
            storefronts: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn art_base(&self) -> Option<&str> {
        self.cfg.art_base.as_deref()
    }

    /// True only when `raw` shares scheme, host and port with `cfg.api_base`.
    pub(crate) fn is_api_url(&self, raw: &str) -> bool {
        match (Url::parse(raw), Url::parse(&self.cfg.api_base)) {
            (Ok(a), Ok(b)) => a.origin() == b.origin(),
            _ => false,
        }
    }

    /// Resolve a relative `/v1/...` path or full upstream `next` URL onto the
    /// configured API origin, refusing protocol-relative or foreign origins.
    pub(crate) fn resolve_api_url(&self, next: &str) -> Result<String, PluginError> {
        let trimmed = next.trim();
        let candidate = if trimmed.starts_with('/') {
            if trimmed.starts_with("//") {
                return Err(foreign_url_error());
            }
            format!("{}{trimmed}", self.cfg.api_base.trim_end_matches('/'))
        } else {
            trimmed.to_owned()
        };
        if !self.is_api_url(&candidate) {
            return Err(foreign_url_error());
        }
        Ok(candidate)
    }

    /// Perform an authenticated Apple Music API `GET` on `{api_base}{path}`.
    pub(crate) fn get_json(
        &self,
        path: &str,
        query: &[(&str, String)],
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let base = format!("{}{path}", self.cfg.api_base.trim_end_matches('/'));
        let mut parsed =
            Url::parse(&base).map_err(|_| PluginError::internal("failed to construct API URL"))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
            if let Some(lang) = self.cfg.lang.as_deref()
                && !query.iter().any(|(k, _)| *k == "l")
            {
                pairs.append_pair("l", lang);
            }
        }
        self.request_url_json("GET", parsed.as_str(), None, user_token)
    }

    /// Perform an authenticated Apple Music API `POST` on `{api_base}{path}`.
    pub(crate) fn post_json(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &Value,
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let base = format!("{}{path}", self.cfg.api_base.trim_end_matches('/'));
        let mut parsed =
            Url::parse(&base).map_err(|_| PluginError::internal("failed to construct API URL"))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
            if let Some(lang) = self.cfg.lang.as_deref()
                && !query.iter().any(|(k, _)| *k == "l")
            {
                pairs.append_pair("l", lang);
            }
        }
        self.request_url_json("POST", parsed.as_str(), Some(body), user_token)
    }

    /// Follow an upstream `next` cursor URL after verifying it stays on the API origin.
    pub(crate) fn get_next_json(
        &self,
        next: &str,
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let url = self.resolve_api_url(next)?;
        self.request_url_json("GET", &url, None, user_token)
    }

    /// Execute a `GET` or `POST` request against an absolute Apple Music API URL,
    /// enforcing origin checks, automatic public web JWT discovery/rotation on
    /// `401`/`403`, and `429 Retry-After` backoff.
    fn request_url_json(
        &self,
        method: &str,
        raw_url: &str,
        body: Option<&Value>,
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        if !self.is_api_url(raw_url) {
            return Err(foreign_url_error());
        }
        let mut active_dev = self.ensure_dev_token(None)?;
        for token_attempt in 0_u8..2 {
            let (status, retry_after, resp_body) =
                self.send_with_retry(method, raw_url, body, &active_dev, user_token)?;
            if matches!(status, 401 | 403)
                && token_attempt == 0
                && self.cfg.dev_token.is_none()
                && self.rotation_allowed(user_token)
                && let Ok(refreshed) = self.ensure_dev_token(Some(&active_dev))
            {
                active_dev = refreshed;
                continue;
            }
            return decode_api_response(status, retry_after, &resp_body, user_token.is_some());
        }
        Err(PluginError::new(
            codes::UPSTREAM_HTTP,
            "Apple Music authorization failed",
            true,
        )
        .with_status(502))
    }

    /// Validate a `media-user-token` via `/v1/me/storefront` and return
    /// `(storefront_id, storefront_display_name)`.
    pub(crate) fn me_storefront(&self, user_token: &str) -> Result<(String, String), PluginError> {
        let resp = self.get_json("/v1/me/storefront", &[], Some(user_token))?;
        let first = resp.pointer("/data/0").ok_or_else(|| {
            PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "Apple Music rejected the media-user-token; link again",
                false,
            )
            .with_status(401)
        })?;
        let sf = text(first, "/id")
            .and_then(normalize_storefront)
            .unwrap_or_else(|| DEFAULT_STOREFRONT.to_owned());
        let name =
            text(first, "/attributes/name").map_or_else(|| sf.to_ascii_uppercase(), str::to_owned);
        Ok((sf, name))
    }

    /// Resolve the storefront for a request: explicit `TIMBRE_APPLE_STOREFRONT`
    /// wins, otherwise a cached `/v1/me/storefront` lookup for linked accounts,
    /// falling back to `us`.
    pub(crate) fn storefront_for(
        &self,
        account_id: Option<&str>,
        user_token: Option<&str>,
    ) -> String {
        if let Some(configured) = self.cfg.storefront.as_deref() {
            return configured.to_owned();
        }
        let (Some(acct), Some(tok)) = (account_id, user_token) else {
            return DEFAULT_STOREFRONT.to_owned();
        };
        let key = storefront_key(acct, tok);
        let now = Instant::now();
        if let Some(hit) = self.cached_storefront(&key, now) {
            return hit;
        }
        if let Ok((sf, _)) = self.me_storefront(tok) {
            self.remember_storefront(key, sf.clone(), now);
            sf
        } else {
            // `us` is a guess here: cached, it would give a listener from
            // another country the wrong catalog after the endpoint recovers.
            self.last_storefront(&key, Instant::now())
                .unwrap_or_else(|| DEFAULT_STOREFRONT.to_owned())
        }
    }

    /// Last known storefront of an account whose lookup just failed. An
    /// expired one is kept a little longer so that a failing endpoint is not
    /// hit on every call.
    fn last_storefront(&self, key: &StorefrontKey, now: Instant) -> Option<String> {
        let mut guard = self
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = guard.get_mut(key)?;
        if now.saturating_duration_since(entry.stored_at) >= entry.ttl {
            entry.stored_at = now;
            entry.ttl = STOREFRONT_RETRY_TTL;
        }
        Some(entry.storefront.clone())
    }

    fn cached_storefront(&self, key: &StorefrontKey, now: Instant) -> Option<String> {
        let guard = self
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .get(key)
            .filter(|e| now.saturating_duration_since(e.stored_at) < e.ttl)
            .map(|e| e.storefront.clone())
    }

    fn remember_storefront(&self, key: StorefrontKey, storefront: String, now: Instant) {
        let mut guard = self
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !guard.contains_key(&key) && guard.len() >= STOREFRONT_CAP {
            guard.retain(|_, e| now.saturating_duration_since(e.stored_at) < e.ttl);
        }
        if !guard.contains_key(&key)
            && guard.len() >= STOREFRONT_CAP
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, e)| e.stored_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(
            key,
            StorefrontEntry {
                storefront,
                stored_at: now,
                ttl: STOREFRONT_TTL,
            },
        );
    }

    fn send_with_retry(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        dev_token: &str,
        user_token: Option<&str>,
    ) -> Result<(u16, Option<u64>, String), PluginError> {
        let started = Instant::now();
        let path = url_path_only(url);
        for attempt in 0_u8..=MAX_RETRIES {
            let resp = if method == "POST" {
                let mut req = self
                    .agent
                    .post(url)
                    .header("Authorization", &format!("Bearer {dev_token}"))
                    .header("Origin", API_ORIGIN_HEADER)
                    .header("Referer", API_REFERER_HEADER)
                    .header("Accept", "application/json")
                    .header("User-Agent", DEFAULT_USER_AGENT);
                if let Some(mut_tok) = user_token {
                    req = req.header("Media-User-Token", mut_tok);
                }
                if let Some(payload) = body {
                    req.send_json(payload)
                } else {
                    req.send_empty()
                }
            } else {
                let mut req = self
                    .agent
                    .get(url)
                    .header("Authorization", &format!("Bearer {dev_token}"))
                    .header("Origin", API_ORIGIN_HEADER)
                    .header("Referer", API_REFERER_HEADER)
                    .header("Accept", "application/json")
                    .header("User-Agent", DEFAULT_USER_AGENT);
                if let Some(mut_tok) = user_token {
                    req = req.header("Media-User-Token", mut_tok);
                }
                req.call()
            };
            let resp = match resp {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(&path, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(&path, attempt + 1, reason, None);
                    return Err(PluginError::new(
                        codes::UPSTREAM_TRANSPORT,
                        format!("Apple Music API {reason}"),
                        true,
                    )
                    .with_status(502));
                }
            };
            let status = resp.status().as_u16();
            let retry_after = parse_retry_after(&resp);
            if status == 429 && attempt < MAX_RETRIES {
                if let Some(secs) = retry_after {
                    if secs <= MAX_RETRY_SLEEP_SECS {
                        log_retry(&path, attempt + 1, "rate_limited", Some(429));
                        std::thread::sleep(Duration::from_secs(secs));
                        continue;
                    }
                    return Ok((status, Some(secs), String::new()));
                }
                log_retry(&path, attempt + 1, "rate_limited", Some(429));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            if is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry(&path, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            match read_bounded_string(resp, MAX_API_BODY_BYTES) {
                Ok(body) => return Ok((status, retry_after, body)),
                Err(err)
                    if err.retryable
                        && attempt < MAX_RETRIES
                        && started.elapsed() < RETRY_BUDGET =>
                {
                    log_retry(&path, attempt + 1, "body_read", Some(status));
                    std::thread::sleep(transient_backoff(attempt));
                }
                Err(err) => {
                    log_failure(&path, attempt + 1, "body_read", Some(status));
                    return Err(err);
                }
            }
        }
        Err(PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            "Apple Music rate limited requests",
            true,
        )
        .with_status(429))
    }

    fn rotation_allowed(&self, user_token: Option<&str>) -> bool {
        if user_token.is_none() {
            return true;
        }
        let mut last = self
            .last_rotation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < TOKEN_ROTATION_COOLDOWN) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    fn ensure_dev_token(&self, stale: Option<&str>) -> Result<String, PluginError> {
        {
            let guard = self
                .dev_token
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = guard.as_deref()
                && stale != Some(existing)
            {
                return Ok(existing.to_owned());
            }
        }
        let discovered = self.discover_dev_token()?;
        *self
            .dev_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(discovered.clone());
        Ok(discovered)
    }

    fn discover_dev_token(&self) -> Result<String, PluginError> {
        let base = self.cfg.web_base.trim_end_matches('/');
        let html = self
            .fetch_web_text(&format!("{base}/us/new"))
            .or_else(|_| self.fetch_web_text(&format!("{base}/us/browse")))
            .or_else(|_| self.fetch_web_text(&format!("{base}/")))?;
        if let Some(jwt) = scan_html_for_jwt(&html) {
            return Ok(jwt);
        }
        let scripts = extract_script_urls(&html, &self.cfg.web_base);
        for script_url in scripts.into_iter().take(MAX_WEB_SCRIPTS) {
            if let Ok(js) = self.fetch_web_text(&script_url)
                && let Some(jwt) = scan_text_for_jwt(&js)
            {
                return Ok(jwt);
            }
        }
        Err(PluginError::new(
            codes::DEV_TOKEN_UNAVAILABLE,
            "could not discover public Apple Music web token; set TIMBRE_APPLE_DEV_TOKEN",
            true,
        )
        .with_status(502))
    }

    fn fetch_web_text(&self, url: &str) -> Result<String, PluginError> {
        let base_url = Url::parse(&self.cfg.web_base)
            .map_err(|_| PluginError::internal("invalid Apple Music web base URL"))?;
        let mut current = Url::parse(url)
            .map_err(|_| PluginError::internal("invalid Apple Music web asset URL"))?;
        let started = Instant::now();
        for _ in 0..=MAX_WEB_REDIRECTS {
            if !script_origin_ok(&current, &base_url) {
                return Err(foreign_url_error());
            }
            let path = current.path().to_owned();
            let mut resp = None;
            for attempt in 0_u8..=MAX_RETRIES {
                let candidate = match self
                    .web_agent
                    .get(current.as_str())
                    .header("User-Agent", DEFAULT_USER_AGENT)
                    .call()
                {
                    Ok(r) => r,
                    Err(err) => {
                        let reason = transport_reason(&err);
                        if attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                            log_retry(&path, attempt + 1, reason, None);
                            std::thread::sleep(transient_backoff(attempt));
                            continue;
                        }
                        log_failure(&path, attempt + 1, reason, None);
                        return Err(PluginError::new(
                            codes::UPSTREAM_TRANSPORT,
                            format!("Apple Music web page {reason}"),
                            true,
                        )
                        .with_status(502));
                    }
                };
                let status = candidate.status().as_u16();
                if (is_transient_status(status) || status == 429)
                    && attempt < MAX_RETRIES
                    && started.elapsed() < RETRY_BUDGET
                {
                    log_retry(&path, attempt + 1, "transient_http", Some(status));
                    std::thread::sleep(transient_backoff(attempt));
                    continue;
                }
                resp = Some(candidate);
                break;
            }
            let Some(resp) = resp else {
                return Err(PluginError::new(
                    codes::UPSTREAM_HTTP,
                    "Apple Music web asset request failed",
                    true,
                )
                .with_status(502));
            };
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
                        codes::UPSTREAM_HTTP,
                        format!("Apple Music web asset returned HTTP {status} without location"),
                        true,
                    )
                    .with_status(502));
                };
                current = current.join(loc).map_err(|_| foreign_url_error())?;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(PluginError::new(
                    codes::UPSTREAM_HTTP,
                    format!("Apple Music web asset returned HTTP {status}"),
                    status >= 500 || status == 408 || status == 429,
                )
                .with_status(502));
            }
            return read_bounded_string(resp, MAX_ASSET_BYTES);
        }
        Err(PluginError::new(
            codes::UPSTREAM_HTTP,
            "Apple Music web asset exceeded redirect limit",
            true,
        )
        .with_status(502))
    }
}

const fn is_transient_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504)
}

const fn transient_backoff(attempt: u8) -> Duration {
    match attempt {
        0 => Duration::from_millis(150),
        1 => Duration::from_millis(350),
        _ => Duration::from_millis(750),
    }
}

fn transport_reason(err: &ureq::Error) -> &'static str {
    match err {
        ureq::Error::Timeout(_) => "timed out",
        ureq::Error::HostNotFound => "DNS resolution failed",
        ureq::Error::ConnectionFailed => "connection failed",
        ureq::Error::Tls(_) => "TLS handshake failed",
        ureq::Error::Protocol(_) => "HTTP protocol error",
        ureq::Error::Io(io_err) => match io_err.kind() {
            std::io::ErrorKind::TimedOut => "timed out",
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

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-apple: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-apple: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-apple: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-apple: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

fn foreign_url_error() -> PluginError {
    PluginError::new(
        codes::UPSTREAM_FOREIGN_URL,
        "upstream pointed a request outside the Apple Music API origin",
        false,
    )
    .with_status(502)
}

fn parse_retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

fn read_bounded_string(resp: Response<Body>, max_bytes: u64) -> Result<String, PluginError> {
    let mut reader = resp.into_body().into_reader().take(max_bytes + 1);
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).map_err(|_| {
        PluginError::new(
            codes::UPSTREAM_BODY,
            "Apple Music response body could not be read",
            true,
        )
        .with_status(502)
    })?;
    if buf.len() as u64 > max_bytes {
        return Err(PluginError::new(
            codes::UPSTREAM_BODY,
            "Apple Music response body exceeded size limit",
            false,
        )
        .with_status(502));
    }
    String::from_utf8(buf).map_err(|_| {
        PluginError::new(
            codes::UPSTREAM_DECODE,
            "Apple Music response was not valid UTF-8",
            false,
        )
        .with_status(502)
    })
}

fn decode_api_response(
    status: u16,
    retry_after: Option<u64>,
    body: &str,
    has_user_token: bool,
) -> Result<Value, PluginError> {
    match status {
        200..=299 => serde_json::from_str(body).map_err(|_| {
            PluginError::new(
                codes::UPSTREAM_DECODE,
                "Apple Music returned malformed JSON",
                false,
            )
            .with_status(502)
        }),
        401 if has_user_token => Err(PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "Apple Music rejected the media-user-token; link the account again",
            false,
        )
        .with_status(401)),
        403 if has_user_token => Err(PluginError::new(
            codes::AUTH_FORBIDDEN,
            "Apple Music denied access for this account",
            false,
        )
        .with_status(403)),
        401 | 403 => Err(PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Apple Music API rejected anonymous request (HTTP {status})"),
            true,
        )
        .with_status(502)),
        404 => Err(PluginError::new(
            codes::NOT_FOUND,
            "Apple Music resource was not found",
            false,
        )
        .with_status(404)),
        429 => Err(PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            format!("rate limited; retry after {}s", retry_after.unwrap_or(60)),
            true,
        )
        .with_status(429)),
        other => Err(PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Apple Music API returned HTTP {other}"),
            other >= 500 || other == 408,
        )
        .with_status(502)),
    }
}

const MAX_TOKEN_PARSE_DEPTH: u8 = 8;

/// Extract a valid `media-user-token` from any JSON value accepted by
/// `account.complete_link` (raw string, `Cookie`/`Media-User-Token` header,
/// `DevTools` paste, JSON object, or `WebView2` cookie array).
pub(crate) fn parse_user_token_value(val: &Value) -> Option<String> {
    extract_from_json_value(val, 0)
}

/// Extract a valid `media-user-token` from any common paste or `WebView2`
/// capture format:
/// - raw value (optionally quoted or percent-encoded)
/// - `media-user-token=...` pair, `Cookie:` / `Set-Cookie:` header
/// - `Media-User-Token: ...` / `Music-User-Token: ...` header (single or multi-line)
/// - `DevTools` tab-separated cookie row (`media-user-token\t<value>\t...`)
/// - JSON string, object (`{"media-user-token": ...}`, `{"cookie": ...}`,
///   `{"headers": ...}`, `{"cookies": ...}`), or cookie array
///   (`[{"Name": "media-user-token", "Value": ...}]`).
pub(crate) fn parse_user_token(raw: &str) -> Option<String> {
    parse_user_token_depth(raw, 0)
}

fn parse_user_token_depth(raw: &str, depth: u8) -> Option<String> {
    if depth >= MAX_TOKEN_PARSE_DEPTH {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(trimmed.as_bytes().first(), Some(b'{' | b'[' | b'"'))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return extract_from_json_value(&val, depth + 1);
    }
    if trimmed.contains(['\n', '\r']) {
        for line in trimmed.lines() {
            if let Some(found) = parse_structured_line(line.trim(), depth + 1) {
                return Some(found);
            }
        }
        return None;
    }
    if let Some(found) = parse_structured_line(trimmed, depth + 1) {
        return Some(found);
    }
    if looks_like_unmatched_structured_input(trimmed) {
        return None;
    }
    normalize_raw_token(trimmed)
}

fn extract_from_json_value(val: &Value, depth: u8) -> Option<String> {
    if depth >= MAX_TOKEN_PARSE_DEPTH {
        return None;
    }
    match val {
        Value::String(s) => parse_user_token_depth(s, depth + 1),
        Value::Array(items) => items
            .iter()
            .find_map(|item| extract_from_json_value(item, depth + 1)),
        Value::Object(map) => {
            if let Some(name) = map
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("name"))
                .and_then(|(_, v)| v.as_str())
            {
                if is_token_key_name(name) {
                    return map
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("value"))
                        .and_then(|(_, v)| extract_from_json_value(v, depth + 1));
                }
                if map.keys().any(|k| k.eq_ignore_ascii_case("value")) {
                    return None;
                }
            }
            for (k, v) in map {
                if is_token_key_name(k)
                    && let Some(found) = extract_from_json_value(v, depth + 1)
                {
                    return Some(found);
                }
            }
            for (k, v) in map {
                if is_container_key_name(k)
                    && let Some(found) = extract_from_json_value(v, depth + 1)
                {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_structured_line(line: &str, depth: u8) -> Option<String> {
    if line.is_empty() {
        return None;
    }
    let line = strip_curl_header_flag(line);
    if line.contains('\t') {
        let mut cols = line.split('\t');
        if let (Some(name), Some(val)) = (cols.next(), cols.next())
            && is_token_key_name(name.trim())
        {
            return normalize_raw_token(val);
        }
    }
    if let Some((hdr_name, hdr_val)) = line.split_once(':') {
        let hdr_name = hdr_name.trim();
        let hdr_val = hdr_val.trim();
        if is_token_key_name(hdr_name) {
            return parse_user_token_depth(hdr_val, depth + 1);
        }
        if hdr_name.eq_ignore_ascii_case("cookie") || hdr_name.eq_ignore_ascii_case("set-cookie") {
            if let Some(found) = extract_cookie_pair(hdr_val) {
                return normalize_raw_token(found);
            }
            if !hdr_val.contains(';') && !has_non_padding_equals(hdr_val) {
                return normalize_raw_token(hdr_val);
            }
            return None;
        }
    }
    extract_cookie_pair(line).and_then(normalize_raw_token)
}

fn strip_curl_header_flag(line: &str) -> &str {
    let trimmed = line.trim();
    for prefix in ["-H ", "--header ", "-b ", "--cookie "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return strip_matching_quotes(rest.trim());
        }
    }
    trimmed
}

fn looks_like_unmatched_structured_input(s: &str) -> bool {
    if s.contains(';') || has_non_padding_equals(s) || s.contains('\t') {
        return true;
    }
    if let Some((name, _)) = s.split_once(':') {
        let name = name.trim();
        if name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("set-cookie") {
            return true;
        }
    }
    false
}

fn has_non_padding_equals(s: &str) -> bool {
    strip_matching_quotes(s.trim())
        .trim_end_matches('=')
        .contains('=')
}

fn is_token_key_name(key: &str) -> bool {
    let norm: String = key
        .bytes()
        .filter(|b| !matches!(b, b'-' | b'_' | b' '))
        .map(|b| char::from(b.to_ascii_lowercase()))
        .collect();
    matches!(norm.as_str(), "mediausertoken" | "musicusertoken")
}

fn is_container_key_name(key: &str) -> bool {
    let norm: String = key
        .bytes()
        .filter(|b| !matches!(b, b'-' | b'_' | b' '))
        .map(|b| char::from(b.to_ascii_lowercase()))
        .collect();
    matches!(
        norm.as_str(),
        "cookie" | "cookies" | "headers" | "header" | "token" | "credential" | "secret" | "auth"
    )
}

fn strip_matching_quotes(s: &str) -> &str {
    let s = s.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        return inner.trim();
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
        return inner.trim();
    }
    s
}

fn normalize_raw_token(raw: &str) -> Option<String> {
    let unquoted = strip_matching_quotes(raw);
    let decoded = if unquoted.contains('%') {
        percent_decode_ascii(unquoted)
    } else {
        unquoted.to_owned()
    };
    let clean = strip_matching_quotes(&decoded);
    let ok = (16..=4096).contains(&clean.len())
        && clean.bytes().all(|b| {
            b.is_ascii_graphic() && !matches!(b, b';' | b'"' | b'\'' | b'{' | b'}' | b'[' | b']')
        });
    ok.then(|| clean.to_owned())
}

fn extract_cookie_pair(header: &str) -> Option<&str> {
    for part in header.split(';') {
        if let Some((name, val)) = part.split_once('=')
            && is_token_key_name(name.trim())
        {
            return Some(val.trim());
        }
    }
    None
}

fn token_digest(token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

fn storefront_key(account_id: &str, token: &str) -> StorefrontKey {
    (account_id.to_owned(), token_digest(token))
}

/// Derive a deterministic, non-secret `account_id` from `(storefront, token)`.
pub(crate) fn derive_account_id(storefront: &str, user_token: &str) -> String {
    use std::fmt::Write as _;

    let mut hasher = Sha256::new();
    hasher.update(b"timbre-apple-account-v1:");
    hasher.update(storefront.as_bytes());
    hasher.update(b":");
    hasher.update(user_token.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in digest.iter().take(8) {
        let _ = write!(hex, "{b:02x}");
    }
    format!("apple-{storefront}-{hex}")
}

/// Extract same-origin or `https://*.apple.com` JS script URLs from HTML,
/// prioritizing Apple Music's `index` bundle first.
pub(crate) fn extract_script_urls(html: &str, web_base: &str) -> Vec<String> {
    let Some(base) = Url::parse(web_base).ok() else {
        return Vec::new();
    };
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("src=") {
        let after = rest.get(pos + 4..).unwrap_or("");
        let (quote, tail) = match after.as_bytes().first() {
            Some(b'"') => ('"', after.get(1..).unwrap_or("")),
            Some(b'\'') => ('\'', after.get(1..).unwrap_or("")),
            _ => {
                rest = after;
                continue;
            }
        };
        let Some(end) = tail.find(quote) else {
            break;
        };
        let candidate = tail.get(..end).unwrap_or("");
        if std::path::Path::new(candidate.split('?').next().unwrap_or(candidate))
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
            && let Ok(resolved) = base.join(candidate)
            && script_origin_ok(&resolved, &base)
        {
            let url_str: String = resolved.into();
            if candidate.contains("index") {
                if !prioritized.contains(&url_str) {
                    prioritized.push(url_str);
                }
            } else if !others.contains(&url_str) {
                others.push(url_str);
            }
        }
        rest = tail.get(end + 1..).unwrap_or("");
    }
    prioritized.extend(others);
    prioritized
}

fn script_origin_ok(script: &Url, page: &Url) -> bool {
    if script.origin() == page.origin() {
        return true;
    }
    script.scheme() == "https"
        && script.port().is_none()
        && script.host_str().is_some_and(|h| {
            let h = h.to_ascii_lowercase();
            h == "music.apple.com" || h.ends_with(".music.apple.com") || h.ends_with(".apple.com")
        })
}

/// Scan HTML (including percent-encoded `<meta name="desktop-music-app/...">`
/// config blobs) for a valid Apple Music developer JWT.
pub(crate) fn scan_html_for_jwt(html: &str) -> Option<String> {
    if let Some(jwt) = scan_text_for_jwt(html) {
        return Some(jwt);
    }
    let marker = "desktop-music-app/config/environment";
    let pos = html.find(marker)?;
    let tail = html.get(pos..)?;
    let cpos = tail.find("content=")?;
    let after = tail.get(cpos + 8..)?;
    let quote = match after.as_bytes().first() {
        Some(b'"') => '"',
        Some(b'\'') => '\'',
        _ => return None,
    };
    let val_tail = after.get(1..)?;
    let end = val_tail.find(quote)?;
    let encoded = val_tail.get(..end)?;
    let decoded = percent_decode_ascii(encoded);
    scan_text_for_jwt(&decoded)
}

/// Scan a JS bundle or config string for a valid 3-part developer JWT whose
/// header declares an `"alg"` and payload carries `"iss"` and `"exp"`.
pub(crate) fn scan_text_for_jwt(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(pos) = rest.find("eyJ") {
        let after = rest.get(pos..).unwrap_or("");
        let candidate: String = after
            .chars()
            .take(2048)
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_' | '.'))
            .collect();
        if is_valid_dev_jwt(&candidate) {
            return Some(candidate);
        }
        rest = after.get(3..).unwrap_or("");
    }
    None
}

fn is_valid_dev_jwt(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(hdr), Some(pay), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !(16..=256).contains(&hdr.len())
        || !(16..=1024).contains(&pay.len())
        || !(32..=512).contains(&sig.len())
    {
        return false;
    }
    let (Some(hdr_bytes), Some(pay_bytes)) = (b64url_decode(hdr), b64url_decode(pay)) else {
        return false;
    };
    let Ok(hdr_json) = serde_json::from_slice::<Value>(&hdr_bytes) else {
        return false;
    };
    let Ok(pay_json) = serde_json::from_slice::<Value>(&pay_bytes) else {
        return false;
    };
    hdr_json.get("alg").and_then(Value::as_str).is_some()
        && pay_json.get("iss").and_then(Value::as_str).is_some()
        && pay_json.get("exp").and_then(Value::as_u64).is_some()
}

fn b64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val: u32 = match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a') + 26,
            b'0'..=b'9' => u32::from(b - b'0') + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = u8::try_from((buf >> bits) & 0xFF).ok()?;
            out.push(byte);
        }
    }
    Some(out)
}

fn percent_decode_ascii(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        if let Some(&b) = bytes.get(i) {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic 3-part JWT with `{"alg":"ES256","kid":"TESTKEY1"}` and
    /// `{"iss":"TESTTEAM1","iat":1700000000,"exp":4102444800}`.
    const SYNTHETIC_JWT: &str = "eyJhbGciOiJFUzI1NiIsImtpZCI6IlRFU1RLRVkxIn0.eyJpc3MiOiJURVNUVEVBTTExIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjQxMDI0NDQ4MDB9.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn offline_client() -> AppleClient {
        let cfg = Config {
            api_base: DEFAULT_API_BASE.to_owned(),
            web_base: DEFAULT_WEB_BASE.to_owned(),
            art_base: None,
            dev_token: Some("super-secret-dev-jwt-token".to_owned()),
            storefront: None,
            lang: None,
            proxy: Some("socks5://user:pass@127.0.0.1:1080".to_owned()),
        };
        AppleClient {
            agent: Agent::config_builder().build().into(),
            web_agent: Agent::config_builder().build().into(),
            cfg,
            dev_token: Mutex::new(Some("super-secret-dev-jwt-token".to_owned())),
            last_rotation: Mutex::new(None),
            storefronts: Mutex::new(HashMap::new()),
        }
    }

    #[test]
    fn secrets_are_redacted_in_debug() {
        let client = offline_client();
        let dbg_cfg = format!("{:?}", client.cfg);
        let dbg_client = format!("{client:?}");
        for text in [&dbg_cfg, &dbg_client] {
            assert!(!text.contains("super-secret-dev-jwt-token"), "{text}");
            assert!(!text.contains("user:pass"), "{text}");
            assert!(text.contains("[REDACTED]"), "{text}");
        }
    }

    #[test]
    fn credentials_never_leave_api_origin() {
        let client = offline_client();
        for url in [
            "https://evil.example/v1/catalog/us/songs",
            "http://amp-api.music.apple.com/v1/catalog/us/songs",
            "https://amp-api.music.apple.com.evil.example/v1/catalog/us/songs",
            "//evil.example/v1/catalog/us/songs",
        ] {
            let err = client.get_next_json(url, Some("user-secret-token")).err();
            assert_eq!(
                err.map(|e| e.code),
                Some(codes::UPSTREAM_FOREIGN_URL.to_owned()),
                "{url}"
            );
        }
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let get = |k: &str| {
            matches!(
                k,
                "TIMBRE_APPLE_API_BASE" | "TIMBRE_APPLE_WEB_BASE" | "TIMBRE_APPLE_ART_BASE"
            )
            .then(|| mock.to_owned())
        };
        let cfg = Config::from_lookup(&get);
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(cfg.api_base, mock);
            assert_eq!(cfg.web_base, mock);
            assert_eq!(cfg.art_base.as_deref(), Some(mock));
        } else {
            assert_eq!(cfg.api_base, DEFAULT_API_BASE);
            assert_eq!(cfg.web_base, DEFAULT_WEB_BASE);
            assert_eq!(cfg.art_base, None);
        }
    }

    #[test]
    fn extracts_jwt_from_js_and_meta_and_restricts_script_origins() {
        let js = format!("const x=1;const token=\"{SYNTHETIC_JWT}\";export default token;");
        assert_eq!(scan_text_for_jwt(&js).as_deref(), Some(SYNTHETIC_JWT));

        let meta_html = format!(
            r#"<meta name="desktop-music-app/config/environment" content="%7B%22MEDIA_API%22%3A%7B%22token%22%3A%22{SYNTHETIC_JWT}%22%7D%7D">"#
        );
        assert_eq!(
            scan_html_for_jwt(&meta_html).as_deref(),
            Some(SYNTHETIC_JWT)
        );

        let scripts_html = concat!(
            r#"<script type="module" src="/assets/vendor-123.js"></script>"#,
            r#"<script type="module" src="/assets/index~abc999.js"></script>"#,
            r#"<script src="https://cdn.music.apple.com/app/chunk.js"></script>"#,
            r#"<script src="http://cdn.music.apple.com/app/insecure.js"></script>"#,
            r#"<script src="https://evil.example/assets/index.js"></script>"#,
            r#"<script src="https://music.apple.com.evil.example/assets/index.js"></script>"#,
            r#"<script src="https://music.apple.com:8443/assets/index.js"></script>"#,
        );
        assert_eq!(
            extract_script_urls(scripts_html, "https://music.apple.com"),
            vec![
                "https://music.apple.com/assets/index~abc999.js",
                "https://music.apple.com/assets/vendor-123.js",
                "https://cdn.music.apple.com/app/chunk.js",
            ]
        );
    }

    #[test]
    fn parses_media_user_token_from_all_webview_and_manual_formats() {
        let tok = "AtzaFake+User/TokenValue1234567890==";
        let encoded = "AtzaFake%2BUser%2FTokenValue1234567890%3D%3D";

        // Raw, quoted, and URL-encoded base64 values.
        assert_eq!(parse_user_token(tok).as_deref(), Some(tok));
        assert_eq!(
            parse_user_token(&format!("  \"{tok}\"  ")).as_deref(),
            Some(tok)
        );
        assert_eq!(parse_user_token(&format!("'{tok}'")).as_deref(), Some(tok));
        assert_eq!(parse_user_token(encoded).as_deref(), Some(tok));

        // Cookie pairs and Cookie / Set-Cookie headers (any case).
        assert_eq!(
            parse_user_token(&format!("media-user-token={tok}")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!("media_user_token={encoded}")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "Cookie: geo=KZ; media-user-token=\"{tok}\"; itp=1"
            ))
            .as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "COOKIE: geo=KZ; Media-User-Token={encoded}; itp=1"
            ))
            .as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "Set-Cookie: media-user-token={encoded}; Domain=.music.apple.com; Path=/; Secure; HttpOnly"
            ))
            .as_deref(),
            Some(tok)
        );

        // Direct Media-User-Token / Music-User-Token headers, curl -H, multi-line DevTools paste, TSV row.
        assert_eq!(
            parse_user_token(&format!("Media-User-Token: {tok}")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!("Music-User-Token: {encoded}")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!("-H 'Media-User-Token: {tok}'")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "Authorization: Bearer eyJfake\nOrigin: https://music.apple.com\nMedia-User-Token: {tok}\n"
            ))
            .as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "Accept: application/json\r\nCookie: geo=KZ; media-user-token={encoded}\r\n"
            ))
            .as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "media-user-token\t{encoded}\t.music.apple.com\t/\t2027-01-01"
            ))
            .as_deref(),
            Some(tok)
        );

        // JSON objects and WebView2 CoreWebView2Cookie JSON arrays (stringified and Value).
        assert_parses_json_token_variants(tok, encoded);

        // Reject invalid, short, whitespace, unrelated cookies, and unrelated JSON.
        for bad in [
            "",
            "too-short",
            "has space inside token 12345",
            "Cookie: geo=KZ; itp=12345678901234567890",
            "other-cookie=12345678901234567890",
            r#"{"geo":"KZ","itp":"12345678901234567890"}"#,
            r#"[{"Name":"geo","Value":"12345678901234567890"}]"#,
            "Authorization: Bearer 12345678901234567890\nOrigin: https://music.apple.com",
        ] {
            assert_eq!(parse_user_token(bad), None, "expected None for {bad:?}");
        }

        let acct = derive_account_id("kz", tok);
        assert!(acct.starts_with("apple-kz-"));
        assert!(!acct.contains("AtzaFake"));
    }

    fn assert_parses_json_token_variants(tok: &str, encoded: &str) {
        let json_cases = [
            format!(r#""{encoded}""#),
            format!(r#"{{"media-user-token":"{tok}"}}"#),
            format!(r#"{{"media_user_token":"{encoded}"}}"#),
            format!(r#"{{"mediaUserToken":"{tok}"}}"#),
            format!(r#"{{"Media-User-Token":"{tok}"}}"#),
            format!(r#"{{"cookie":"geo=KZ; media-user-token={encoded}; itp=1"}}"#),
            format!(r#"{{"headers":{{"Media-User-Token":"{tok}"}}}}"#),
            format!(r#"{{"headers":{{"Cookie":"media-user-token={encoded}"}}}}"#),
            format!(
                r#"{{"cookies":[{{"Name":"geo","Value":"KZ"}},{{"Name":"media-user-token","Value":"{encoded}"}}]}}"#
            ),
            format!(
                r#"[{{"Name":"geo","Value":"KZ","Domain":".music.apple.com"}},{{"Name":"media-user-token","Value":"{encoded}","Domain":".music.apple.com"}}]"#
            ),
            format!(r#"{{"name":"media-user-token","value":"{tok}"}}"#),
        ];
        for raw in json_cases {
            assert_eq!(parse_user_token(&raw).as_deref(), Some(tok), "{raw}");
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                assert_eq!(parse_user_token_value(&val).as_deref(), Some(tok), "{raw}");
            }
        }
    }

    #[test]
    fn transient_503_and_reset_recover_while_404_is_not_retried() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let flaky_hits = Arc::new(AtomicUsize::new(0));
        let not_found_hits = Arc::new(AtomicUsize::new(0));
        let flaky_srv = Arc::clone(&flaky_hits);
        let nf_srv = Arc::clone(&not_found_hits);

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(4) {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    line.clear();
                }
                let mut s = reader.into_inner();
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                if path.starts_with("/v1/flaky") {
                    let n = flaky_srv.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => {} // abrupt drop
                        1 => {
                            let _ = s.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                        _ => {
                            let body = br#"{"data":[{"id":"1"}]}"#;
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = s.write_all(body);
                        }
                    }
                } else {
                    nf_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                }
                let _ = s.flush();
            }
        });

        let base = format!("http://{addr}");
        let cfg = Config {
            api_base: base.clone(),
            web_base: base,
            art_base: None,
            dev_token: Some(SYNTHETIC_JWT.to_owned()),
            storefront: Some("us".to_owned()),
            lang: None,
            proxy: None,
        };
        let client = AppleClient::new(cfg)?;

        let ok = client
            .get_json("/v1/flaky", &[], None)
            .map_err(|e| e.message)?;
        assert_eq!(ok.pointer("/data/0/id").and_then(Value::as_str), Some("1"));
        assert_eq!(flaky_hits.load(Ordering::SeqCst), 3);

        let err = client
            .get_json("/v1/missing", &[], None)
            .err()
            .ok_or("expected 404")?;
        assert_eq!(err.code, codes::NOT_FOUND);
        assert!(!err.retryable);
        assert_eq!(not_found_hits.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn storefront_cache_is_account_isolated_and_capped() {
        let client = offline_client();
        let now = Instant::now();
        let k1 = storefront_key("acct-1", "token-a-000000000000");
        let k2 = storefront_key("acct-2", "token-a-000000000000");
        let k3 = storefront_key("acct-1", "token-b-000000000000");
        client.remember_storefront(k1.clone(), "kz".to_owned(), now);
        assert_eq!(client.cached_storefront(&k1, now).as_deref(), Some("kz"));
        assert_eq!(client.cached_storefront(&k2, now), None);
        assert_eq!(client.cached_storefront(&k3, now), None);

        // A failed lookup leaves a valid entry alone and extends an expired
        // one by the short retry interval.
        assert_eq!(client.last_storefront(&k2, now), None);
        assert_eq!(client.last_storefront(&k1, now).as_deref(), Some("kz"));
        let expired = now + STOREFRONT_TTL;
        assert_eq!(client.cached_storefront(&k1, expired), None);
        assert_eq!(client.last_storefront(&k1, expired).as_deref(), Some("kz"));
        let hit = |at| client.cached_storefront(&k1, at);
        assert_eq!(hit(expired).as_deref(), Some("kz"));
        assert_eq!(hit(expired + STOREFRONT_RETRY_TTL), None);

        for i in 0..STOREFRONT_CAP + 8 {
            let k = storefront_key(&format!("acct-{i}"), "token-c-000000000000");
            client.remember_storefront(k, "us".to_owned(), now);
        }
        let guard = client
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(guard.len(), STOREFRONT_CAP);
    }

    #[test]
    fn web_redirect_to_foreign_origin_is_refused() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    line.clear();
                }
                let mut s = reader.into_inner();
                let _ = s.write_all(
                    b"HTTP/1.1 301 Moved Permanently\r\nLocation: https://evil.example/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = s.flush();
            }
        });
        let base = format!("http://{addr}");
        let cfg = Config {
            api_base: base.clone(),
            web_base: base.clone(),
            art_base: None,
            dev_token: None,
            storefront: None,
            lang: None,
            proxy: None,
        };
        let client = AppleClient::new(cfg)?;
        let err = client.fetch_web_text(&format!("{base}/us/new")).err();
        assert_eq!(
            err.map(|e| e.code),
            Some(codes::UPSTREAM_FOREIGN_URL.to_owned())
        );
        Ok(())
    }
}
