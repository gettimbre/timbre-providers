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
use std::io::Read as _;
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
const MAX_RATE_LIMIT_RETRIES: u8 = 2;
const TOKEN_ROTATION_COOLDOWN: Duration = Duration::from_mins(10);
const STOREFRONT_CAP: usize = 256;
const STOREFRONT_TTL: Duration = Duration::from_mins(30);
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
        self.get_url_json(parsed.as_str(), user_token)
    }

    /// Follow an upstream `next` cursor URL after verifying it stays on the API origin.
    pub(crate) fn get_next_json(
        &self,
        next: &str,
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let url = self.resolve_api_url(next)?;
        self.get_url_json(&url, user_token)
    }

    /// Execute a `GET` request against an absolute Apple Music API URL,
    /// enforcing origin checks, automatic public web JWT discovery/rotation on
    /// `401`/`403`, and `429 Retry-After` backoff.
    pub(crate) fn get_url_json(
        &self,
        raw_url: &str,
        user_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        if !self.is_api_url(raw_url) {
            return Err(foreign_url_error());
        }
        let mut active_dev = self.ensure_dev_token(None)?;
        for token_attempt in 0_u8..2 {
            let (status, retry_after, body) =
                self.send_with_retry(raw_url, &active_dev, user_token)?;
            if matches!(status, 401 | 403)
                && token_attempt == 0
                && self.cfg.dev_token.is_none()
                && self.rotation_allowed(user_token)
                && let Ok(refreshed) = self.ensure_dev_token(Some(&active_dev))
            {
                active_dev = refreshed;
                continue;
            }
            return decode_api_response(status, retry_after, &body, user_token.is_some());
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
        match self.me_storefront(tok) {
            Ok((sf, _)) => {
                self.remember_storefront(key, sf.clone(), now);
                sf
            }
            Err(_) => DEFAULT_STOREFRONT.to_owned(),
        }
    }

    fn cached_storefront(&self, key: &StorefrontKey, now: Instant) -> Option<String> {
        let guard = self
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .get(key)
            .filter(|e| now.saturating_duration_since(e.stored_at) < STOREFRONT_TTL)
            .map(|e| e.storefront.clone())
    }

    fn remember_storefront(&self, key: StorefrontKey, storefront: String, now: Instant) {
        let mut guard = self
            .storefronts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !guard.contains_key(&key) && guard.len() >= STOREFRONT_CAP {
            guard.retain(|_, e| now.saturating_duration_since(e.stored_at) < STOREFRONT_TTL);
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
            },
        );
    }

    fn send_with_retry(
        &self,
        url: &str,
        dev_token: &str,
        user_token: Option<&str>,
    ) -> Result<(u16, Option<u64>, String), PluginError> {
        for attempt in 0_u8..=MAX_RATE_LIMIT_RETRIES {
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
            let resp = req.call().map_err(|_| {
                PluginError::new(
                    codes::UPSTREAM_TRANSPORT,
                    "Apple Music API could not be reached",
                    true,
                )
                .with_status(502)
            })?;
            let status = resp.status().as_u16();
            let retry_after = parse_retry_after(&resp);
            if status == 429 && attempt < MAX_RATE_LIMIT_RETRIES {
                if let Some(secs) = retry_after {
                    if secs <= MAX_RETRY_SLEEP_SECS {
                        std::thread::sleep(Duration::from_secs(secs));
                        continue;
                    }
                    return Ok((status, Some(secs), String::new()));
                }
                let backoff = Duration::from_millis(250_u64 << u32::from(attempt));
                std::thread::sleep(backoff);
                continue;
            }
            let body = read_bounded_string(resp, MAX_API_BODY_BYTES)?;
            return Ok((status, retry_after, body));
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
        for _ in 0..=MAX_WEB_REDIRECTS {
            if !script_origin_ok(&current, &base_url) {
                return Err(foreign_url_error());
            }
            let resp = self
                .web_agent
                .get(current.as_str())
                .header("User-Agent", DEFAULT_USER_AGENT)
                .call()
                .map_err(|_| {
                    PluginError::new(
                        codes::UPSTREAM_TRANSPORT,
                        "Apple Music web page could not be reached",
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
                    status >= 500,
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
            other >= 500,
        )
        .with_status(502)),
    }
}

/// Extract a valid `media-user-token` from either a raw token, a
/// `media-user-token=...` pair, or a full browser `Cookie` header.
pub(crate) fn parse_user_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix("Cookie:")
        .or_else(|| trimmed.strip_prefix("cookie:"))
        .unwrap_or(trimmed)
        .trim();
    let extracted = if let Some(found) = extract_cookie_pair(trimmed, "media-user-token") {
        found
    } else {
        trimmed
    };
    let clean = extracted.trim().trim_matches('"');
    let ok = (16..=4096).contains(&clean.len())
        && clean.bytes().all(|b| b.is_ascii_graphic() && b != b';');
    ok.then(|| clean.to_owned())
}

fn extract_cookie_pair<'a>(header: &'a str, target_name: &str) -> Option<&'a str> {
    for part in header.split(';') {
        if let Some((name, val)) = part.split_once('=')
            && name.trim().eq_ignore_ascii_case(target_name)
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
    fn parses_media_user_token_from_raw_pair_or_cookie_header() {
        let tok = "AtzaFakeUserTokenValue1234567890==";
        assert_eq!(parse_user_token(tok).as_deref(), Some(tok));
        assert_eq!(
            parse_user_token(&format!("media-user-token={tok}")).as_deref(),
            Some(tok)
        );
        assert_eq!(
            parse_user_token(&format!(
                "Cookie: geo=KZ; media-user-token=\"{tok}\"; itp=1"
            ))
            .as_deref(),
            Some(tok)
        );
        assert_eq!(parse_user_token("too-short"), None);
        assert_eq!(parse_user_token("has space inside token 12345"), None);

        let acct = derive_account_id("kz", tok);
        assert!(acct.starts_with("apple-kz-"));
        assert!(!acct.contains("AtzaFake"));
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
