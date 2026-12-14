//! Spotify Web API / Accounts HTTP client: OAuth client id, shared
//! `TIMBRE_PROXY_URL` egress, token-bucket pacing, and `429 Retry-After`
//! handling (short waits are slept, long bans are surfaced without sleeping).

use crate::codes;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const DEFAULT_API_BASE: &str = "https://api.spotify.com/v1";
const DEFAULT_ACCOUNTS_BASE: &str = "https://accounts.spotify.com";
const USER_AGENT: &str = "timbre-provider-spotify";
const MAX_RETRIES: u8 = 2;
const MAX_SLEEP_SECS: u64 = 5;
const BUCKET_CAPACITY: f64 = 8.0;
const BUCKET_REFILL_PER_SEC: f64 = 4.0;

const MEDIA_IDLE: Duration = Duration::from_secs(30);

/// Audio bodies drain at the listener's pace, so only the connect, the
/// response head and each single read are bounded.
pub(crate) fn media_agent(proxy: Option<ureq::Proxy>, idle: Duration) -> Agent {
    Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(idle))
        .http_status_as_error(false)
        .proxy(proxy)
        .build()
        .into()
}

pub(crate) struct Config {
    pub(crate) client_id: Option<String>,
    pub(crate) catalog_id: Option<String>,
    pub(crate) catalog_secret: Option<String>,
    pub(crate) api_base: String,
    pub(crate) accounts_base: String,
    pub(crate) audio_base: Option<String>,
    pub(crate) proxy_url: Option<String>,
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let opt = |k: &str| {
            get(k)
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .filter(|s| !s.is_empty())
        };
        // Base-URL overrides exist for the mock suite. Without
        // `mock-endpoints` tokens only ever go to the real hosts.
        let endpoint = |k: &str| opt(k).filter(|_| cfg!(feature = "mock-endpoints"));
        // Trimmed, but `/` stays: unlike the base URLs a secret may end in one.
        let credential = |k: &str| {
            get(k)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            client_id: opt("TIMBRE_SPOTIFY_OAUTH_CLIENT_ID").or_else(builtin_client_id),
            catalog_id: credential("TIMBRE_SPOTIFY_CLIENT_ID"),
            catalog_secret: credential("TIMBRE_SPOTIFY_CLIENT_SECRET"),
            api_base: endpoint("TIMBRE_SPOTIFY_API_BASE")
                .unwrap_or_else(|| DEFAULT_API_BASE.into()),
            accounts_base: endpoint("TIMBRE_SPOTIFY_ACCOUNTS_BASE")
                .unwrap_or_else(|| DEFAULT_ACCOUNTS_BASE.into()),
            audio_base: endpoint("TIMBRE_SPOTIFY_AUDIO_BASE"),
            proxy_url: opt("TIMBRE_PROXY_URL"),
        }
    }

    pub(crate) fn require_client_id(&self) -> Result<&str, PluginError> {
        self.client_id
            .as_deref()
            .ok_or_else(|| PluginError::config_missing("TIMBRE_SPOTIFY_OAUTH_CLIENT_ID"))
    }
}

/// login5 and spclient only accept AP credentials minted under librespot's
/// own desktop client id, so OAuth has to use the same one.
/// `TIMBRE_SPOTIFY_CLIENT_ID` is the optional catalog app instead.
#[cfg(feature = "librespot")]
fn builtin_client_id() -> Option<String> {
    Some(librespot_core::SessionConfig::default().client_id).filter(|id| !id.is_empty())
}

#[cfg(not(feature = "librespot"))]
fn builtin_client_id() -> Option<String> {
    None
}

#[derive(Clone, Deserialize)]
pub(crate) struct TokenResponse {
    pub(crate) access_token: String,
    #[serde(default)]
    pub(crate) refresh_token: Option<String>,
    #[serde(default)]
    pub(crate) expires_in: Option<u64>,
    #[serde(default)]
    pub(crate) scope: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Put,
    Post,
    Delete,
}

pub(crate) struct WebClient {
    agent: Agent,
    media: Agent,
    pub(crate) cfg: Config,
    pub(crate) catalog: Option<crate::catalog_auth::CatalogAuth>,
    bucket: Mutex<(f64, Instant)>,
    bypass_bucket: bool,
}

impl WebClient {
    pub(crate) fn new(cfg: Config) -> Result<Self, String> {
        let proxy = match cfg.proxy_url.as_deref() {
            Some(raw) => {
                Some(ureq::Proxy::new(raw).map_err(|e| format!("invalid TIMBRE_PROXY_URL: {e}"))?)
            }
            None => None,
        };
        let agent: Agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        let media = media_agent(proxy, MEDIA_IDLE);
        let bypass_bucket = cfg.api_base.starts_with("http://127.0.0.1");
        Ok(Self {
            agent,
            media,
            catalog: crate::catalog_auth::CatalogAuth::from_config(&cfg),
            cfg,
            bucket: Mutex::new((BUCKET_CAPACITY, Instant::now())),
            bypass_bucket,
        })
    }

    pub(crate) fn agent(&self) -> &Agent {
        &self.agent
    }

    pub(crate) fn media_agent(&self) -> &Agent {
        &self.media
    }

    /// `GET {api_base}{path}` with a bearer token.
    pub(crate) fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        token: &str,
    ) -> Result<T, PluginError> {
        let url = api_url(&self.cfg.api_base, path)?;
        let (status, retry_after, body) = self.send_with_backoff(|| {
            let mut req = self
                .agent
                .get(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .header("Authorization", &format!("Bearer {token}"));
            for (k, v) in query {
                req = req.query(*k, v);
            }
            req.call()
        })?;
        decode(status, retry_after, &body)
    }

    /// `PUT` / `POST` / `DELETE` with an optional JSON body; any 2xx is success.
    pub(crate) fn write(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
        token: &str,
    ) -> Result<(), PluginError> {
        let url = api_url(&self.cfg.api_base, path)?;
        let (status, retry_after, _) = self.send_with_backoff(|| {
            let mut req = match method {
                Method::Put => self.agent.put(&url),
                Method::Post => self.agent.post(&url),
                Method::Delete => self.agent.delete(&url).force_send_body(),
            }
            .header("User-Agent", USER_AGENT)
            .header("Authorization", &format!("Bearer {token}"));
            for (k, v) in query {
                req = req.query(*k, v);
            }
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        })?;
        match status {
            200..=299 => Ok(()),
            _ => Err(status_error(status, retry_after)),
        }
    }

    pub(crate) fn token_request(
        &self,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, PluginError> {
        let url = format!("{}/api/token", self.cfg.accounts_base);
        let (status, retry_after, body) = self.send_with_backoff(|| {
            self.agent
                .post(&url)
                .header("User-Agent", USER_AGENT)
                .send_form(form.iter().copied())
        })?;
        if status == 400 || status == 401 {
            return Err(PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "Spotify rejected the authorization grant (revoked or expired); link the account again",
                false,
            )
            .with_status(401));
        }
        decode(status, retry_after, &body)
    }

    fn send_with_backoff<F>(&self, send: F) -> Result<(u16, Option<u64>, String), PluginError>
    where
        F: Fn() -> Result<Response<Body>, ureq::Error>,
    {
        let mut attempt = 0_u8;
        loop {
            self.pace();
            let mut resp = send().map_err(|e| {
                codes::upstream(codes::UPSTREAM_TRANSPORT, "Spotify did not answer", e, true)
            })?;
            let status = resp.status().as_u16();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            if status == 429 && attempt < MAX_RETRIES {
                match retry_after {
                    Some(secs) if secs > MAX_SLEEP_SECS => {}
                    other => {
                        let wait = other.map_or_else(
                            || Duration::from_millis(250_u64 << u32::from(attempt)),
                            Duration::from_secs,
                        );
                        std::thread::sleep(wait);
                        attempt += 1;
                        continue;
                    }
                }
            }
            let body = resp.body_mut().read_to_string().map_err(|e| {
                codes::upstream(
                    codes::UPSTREAM_BODY,
                    "Spotify response was cut off",
                    e,
                    true,
                )
            })?;
            return Ok((status, retry_after, body));
        }
    }

    fn pace(&self) {
        if self.bypass_bucket {
            return;
        }
        let wait = {
            let mut g = self
                .bucket
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let tokens = (g.0 + now.duration_since(g.1).as_secs_f64() * BUCKET_REFILL_PER_SEC)
                .min(BUCKET_CAPACITY);
            *g = (tokens - 1.0, now);
            (tokens < 1.0).then(|| Duration::from_secs_f64((1.0 - tokens) / BUCKET_REFILL_PER_SEC))
        };
        if let Some(d) = wait {
            std::thread::sleep(d.min(Duration::from_secs(2)));
        }
    }
}

/// The bearer token only goes to `api_base`, so `path` must be relative.
fn api_url(base: &str, path: &str) -> Result<String, PluginError> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(PluginError::internal(
            "refusing to send the Spotify token outside the API base",
        ));
    }
    Ok(format!("{base}{path}"))
}

pub(crate) fn decode<T: DeserializeOwned>(
    status: u16,
    retry_after: Option<u64>,
    body: &str,
) -> Result<T, PluginError> {
    match status {
        200..=299 => {
            serde_json::from_str(if body.is_empty() { "null" } else { body }).map_err(|e| {
                codes::upstream(
                    codes::UPSTREAM_DECODE,
                    "Spotify sent an unreadable response",
                    e,
                    false,
                )
            })
        }
        _ => Err(status_error(status, retry_after)),
    }
}

pub(crate) fn status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        400 => PluginError::invalid_request("Spotify rejected the request"),
        401 => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "Spotify access token rejected",
            false,
        )
        .with_status(401),
        403 => PluginError::new(
            codes::AUTH_FORBIDDEN,
            "Spotify denied this endpoint for the app (Development Mode limits or missing scope)",
            false,
        )
        .with_status(403),
        404 => PluginError::not_found("Spotify resource not found"),
        429 => PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            match retry_after {
                Some(secs) => format!("Spotify rate limit, retry after {secs}s"),
                None => "Spotify rate limit".to_owned(),
            },
            true,
        )
        .with_status(429),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Spotify returned HTTP {other}"),
            other >= 500,
        )
        .with_status(502),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        assert_eq!(status_error(401, None).status, 401);
        assert_eq!(status_error(403, None).code, "auth.forbidden");
        assert_eq!(status_error(404, None).code, "not_found");
        let rl = status_error(429, Some(86_400));
        assert_eq!((rl.status, rl.retryable), (429, true));
        assert!(rl.message.contains("86400"));
        assert!(status_error(503, None).retryable);
    }

    #[test]
    fn token_stays_on_the_api_base() {
        let base = "https://api.spotify.com/v1";
        assert_eq!(
            api_url(base, "/me").ok().as_deref(),
            Some("https://api.spotify.com/v1/me")
        );
        for bad in ["https://evil.example/v1/me", "//evil.example/me", "me"] {
            assert!(api_url(base, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn token_response_debug_is_redacted() {
        let grant = TokenResponse {
            access_token: "secret-at".into(),
            refresh_token: Some("secret-rt".into()),
            expires_in: Some(3_600),
            scope: None,
        };
        let shown = format!("{grant:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("[REDACTED]"));
    }

    #[test]
    fn decode_ok_and_empty_body() -> Result<(), PluginError> {
        let v: serde_json::Value = decode(200, None, r#"{"a":1}"#)?;
        assert_eq!(v.get("a").and_then(serde_json::Value::as_u64), Some(1));
        let n: Option<u8> = decode(204, None, "")?;
        assert_eq!(n, None);
        Ok(())
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let cfg = Config::from_lookup(&|k: &str| {
            matches!(
                k,
                "TIMBRE_SPOTIFY_API_BASE"
                    | "TIMBRE_SPOTIFY_ACCOUNTS_BASE"
                    | "TIMBRE_SPOTIFY_AUDIO_BASE"
            )
            .then(|| mock.to_owned())
        });
        let got = (
            cfg.api_base.as_str(),
            cfg.accounts_base.as_str(),
            cfg.audio_base.as_deref(),
        );
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(got, (mock, mock, Some(mock)));
        } else {
            assert_eq!(got, (DEFAULT_API_BASE, DEFAULT_ACCOUNTS_BASE, None));
        }
    }
}
