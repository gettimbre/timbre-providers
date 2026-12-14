//! HTTP client for `SoundCloud` API v2 with shared proxy egress, token-bucket
//! rate limiting, `429` exponential backoff, and `client_id` discovery and
//! rotation.

use crate::codes;
use serde::de::DeserializeOwned;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::Agent;
use url::Url;

const DEFAULT_API_BASE: &str = "https://api-v2.soundcloud.com";
const DEFAULT_WEB_BASE: &str = "https://soundcloud.com";
const DEFAULT_ART_BASE: &str = "https://i1.sndcdn.com";
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const BUCKET_CAPACITY: f64 = 12.0;
const BUCKET_REFILL_PER_SEC: f64 = 6.0;
const MAX_RATE_LIMIT_RETRIES: u8 = 2;
const TOKEN_ROTATION_COOLDOWN: Duration = Duration::from_secs(600);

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
        let mut builder = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false);
        if let Ok(raw_proxy) = std::env::var("TIMBRE_PROXY_URL")
            && !raw_proxy.trim().is_empty()
        {
            let proxy = ureq::Proxy::new(raw_proxy.trim())
                .map_err(|err| format!("invalid TIMBRE_PROXY_URL: {err}"))?;
            builder = builder.proxy(Some(proxy));
        }
        let agent: Agent = builder.build().into();
        let [api_base, web_base, art_base] = bases(&|k| std::env::var(k).ok());
        let configured_client_id = std::env::var("TIMBRE_SC_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let is_loopback =
            api_base.starts_with("http://127.0.0.1") || api_base.starts_with("http://localhost");
        Ok(Self {
            agent,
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

    /// Execute a `GET` request against `{api_base}{path}` with automatic
    /// `client_id` injection, rotation on `401`/`403`, optional
    /// OAuth bearer header, and `429` backoff.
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
            let (status, body) = self.get_with_rate_limit(&signed_url, oauth_token)?;
            if matches!(status, 401 | 403)
                && cid_attempt == 0
                && self.configured_client_id.is_none()
                && self.token_rotation_allowed(oauth_token)
                && let Ok(refreshed) = self.ensure_client_id(Some(&active_cid))
            {
                active_cid = refreshed;
                continue;
            }
            return decode_api_response(status, &body);
        }
        Err(PluginError::new(codes::AUTH_FAILED, "API authorization failed", true).with_status(502))
    }

    fn get_with_rate_limit(
        &self,
        url: &str,
        oauth_token: Option<&str>,
    ) -> Result<(u16, String), PluginError> {
        for attempt in 0_u8..=MAX_RATE_LIMIT_RETRIES {
            self.wait_token();
            let mut req = self
                .agent
                .get(url)
                .header("User-Agent", DEFAULT_USER_AGENT)
                .header("Accept", "application/json");
            if let Some(tok) = oauth_token {
                req = req.header("Authorization", &format!("OAuth {tok}"));
            }
            let mut resp = req.call().map_err(|_| {
                PluginError::new(codes::TRANSPORT, "upstream request failed", true).with_status(502)
            })?;
            let status = resp.status().as_u16();
            if status == 429 && attempt < MAX_RATE_LIMIT_RETRIES {
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map(|secs| Duration::from_secs(secs.min(5)));
                let backoff = retry_after
                    .unwrap_or_else(|| Duration::from_millis(250_u64 << u32::from(attempt)));
                std::thread::sleep(backoff);
                continue;
            }
            let body = resp.body_mut().read_to_string().map_err(|_| {
                PluginError::new(codes::BODY, "upstream response could not be read", true)
                    .with_status(502)
            })?;
            return Ok((status, body));
        }
        Err(PluginError::new(codes::RATE_LIMITED, "upstream returned 429", true).with_status(429))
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
        self.wait_token();
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", DEFAULT_USER_AGENT)
            .call()
            .map_err(|_| {
                PluginError::new(codes::TRANSPORT, "web asset request failed", true)
                    .with_status(502)
            })?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(PluginError::new(
                codes::ASSET_STATUS,
                format!("asset fetch returned HTTP {status}"),
                true,
            )
            .with_status(502));
        }
        resp.body_mut().read_to_string().map_err(|_| {
            PluginError::new(codes::BODY, "web asset could not be read", true).with_status(502)
        })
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

fn decode_api_response<T: DeserializeOwned>(status: u16, body: &str) -> Result<T, PluginError> {
    match status {
        200..=299 => serde_json::from_str(body).map_err(|_| {
            PluginError::new(
                codes::DECODE,
                "upstream response was not the expected JSON",
                false,
            )
            .with_status(502)
        }),
        401 => Err(
            PluginError::new(codes::UNAUTHORIZED, "upstream rejected token", false)
                .with_status(401),
        ),
        403 => Err(
            PluginError::new(codes::FORBIDDEN, "upstream denied access", false).with_status(403),
        ),
        404 => Err(PluginError::not_found("upstream resource was not found")),
        429 => Err(PluginError::new(codes::RATE_LIMITED, "rate limited", true).with_status(429)),
        other => Err(PluginError::new(
            codes::HTTP,
            format!("upstream API returned HTTP {other}"),
            other >= 500,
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

    fn offline_client() -> ScHttpClient {
        ScHttpClient {
            agent: Agent::config_builder().build().into(),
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
}
