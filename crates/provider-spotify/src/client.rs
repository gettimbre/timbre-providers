//! Spotify Web API / Accounts HTTP client: OAuth client id, shared
//! `TIMBRE_PROXY_URL` egress, token-bucket pacing, and `429 Retry-After`
//! handling (short waits are slept, long bans are surfaced without sleeping).

use crate::codes;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::io::Write as _;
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
const DEFAULT_COOLDOWN_SECS: u64 = 60;
const MIN_COOLDOWN_SECS: u64 = 5;
const MAX_COOLDOWN_SECS: u64 = 3_600;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
const BUCKET_CAPACITY: f64 = 8.0;
const BUCKET_REFILL_PER_SEC: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenScope {
    User,
    Catalog,
}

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
    user_rate_limit_until: Mutex<Option<Instant>>,
    catalog_rate_limit_until: Mutex<Option<Instant>>,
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
            user_rate_limit_until: Mutex::new(None),
            catalog_rate_limit_until: Mutex::new(None),
            bypass_bucket,
        })
    }

    pub(crate) fn agent(&self) -> &Agent {
        &self.agent
    }

    pub(crate) fn media_agent(&self) -> &Agent {
        &self.media
    }

    /// `GET {api_base}{path}` with a user bearer token.
    pub(crate) fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        token: &str,
    ) -> Result<T, PluginError> {
        self.get_json_scoped(TokenScope::User, path, query, token)
    }

    /// `GET {api_base}{path}` with a scoped cooldown gate so a `429` on an
    /// optional app token does not block user-scoped calls and vice versa.
    pub(crate) fn get_json_scoped<T: DeserializeOwned>(
        &self,
        scope: TokenScope,
        path: &str,
        query: &[(&str, String)],
        token: &str,
    ) -> Result<T, PluginError> {
        let url = api_url(&self.cfg.api_base, path)?;
        let (status, retry_after, body) =
            self.send_with_backoff(Some(scope), path, true, || {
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
        decode_with_hint(status, retry_after, &body, self.catalog.is_none())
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
        let (status, retry_after, _) =
            self.send_with_backoff(Some(TokenScope::User), path, false, || {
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
            _ => Err(status_error_with_hint(
                status,
                retry_after,
                self.catalog.is_none(),
            )),
        }
    }

    pub(crate) fn token_request(
        &self,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, PluginError> {
        let url = format!("{}/api/token", self.cfg.accounts_base);
        let (status, retry_after, body) =
            self.send_with_backoff(None, "/api/token", false, || {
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
        decode_with_hint(status, retry_after, &body, self.catalog.is_none())
    }

    fn send_with_backoff<F>(
        &self,
        scope: Option<TokenScope>,
        path: &str,
        idempotent: bool,
        send: F,
    ) -> Result<(u16, Option<u64>, String), PluginError>
    where
        F: Fn() -> Result<Response<Body>, ureq::Error>,
    {
        if let Some(scope) = scope
            && let Some(secs) = self.active_cooldown_secs(scope)
        {
            return Err(status_error_with_hint(
                429,
                Some(secs),
                self.catalog.is_none(),
            ));
        }
        let started = Instant::now();
        let clean_path = path.split(['?', '#']).next().unwrap_or(path);
        for attempt in 0_u8..=MAX_RETRIES {
            self.pace();
            let mut resp = match send() {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(clean_path, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(clean_path, attempt + 1, reason, None);
                    return Err(PluginError::new(
                        codes::UPSTREAM_TRANSPORT,
                        format!("Spotify API {reason}"),
                        true,
                    )
                    .with_status(502));
                }
            };
            let status = resp.status().as_u16();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            if status == 429 {
                match retry_after {
                    Some(secs) if secs > 0 && secs <= MAX_SLEEP_SECS && attempt < MAX_RETRIES => {
                        log_retry(clean_path, attempt + 1, "rate_limited", Some(429));
                        std::thread::sleep(Duration::from_secs(secs));
                        continue;
                    }
                    other => {
                        // Record the cooldown before returning so concurrent and
                        // subsequent requests fail fast without multiplying 429s.
                        let cooldown = other
                            .filter(|&s| s > 0)
                            .unwrap_or(DEFAULT_COOLDOWN_SECS)
                            .clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
                        if let Some(scope) = scope {
                            self.record_cooldown(scope, Duration::from_secs(cooldown));
                        }
                        return Err(status_error_with_hint(
                            429,
                            Some(other.unwrap_or(cooldown)),
                            self.catalog.is_none(),
                        ));
                    }
                }
            }
            if idempotent
                && is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry(clean_path, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            let body = match resp.body_mut().read_to_string() {
                Ok(body) => body,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(clean_path, attempt + 1, "body_read", Some(status));
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(clean_path, attempt + 1, reason, Some(status));
                    return Err(PluginError::new(
                        codes::UPSTREAM_BODY,
                        format!("Spotify response body interrupted ({reason})"),
                        true,
                    )
                    .with_status(502));
                }
            };
            return Ok((status, retry_after, body));
        }
        Err(status_error_with_hint(429, None, self.catalog.is_none()))
    }

    fn cooldown_slot(&self, scope: TokenScope) -> &Mutex<Option<Instant>> {
        match scope {
            TokenScope::User => &self.user_rate_limit_until,
            TokenScope::Catalog => &self.catalog_rate_limit_until,
        }
    }

    fn active_cooldown_secs(&self, scope: TokenScope) -> Option<u64> {
        let mut slot = self
            .cooldown_slot(scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let until = (*slot)?;
        let now = Instant::now();
        if now >= until {
            *slot = None;
            return None;
        }
        let rem = until.duration_since(now);
        let secs = rem.as_secs() + u64::from(rem.subsec_nanos() > 0);
        Some(secs.max(1))
    }

    fn record_cooldown(&self, scope: TokenScope, duration: Duration) {
        let mut slot = self
            .cooldown_slot(scope)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let candidate = Instant::now() + duration;
        *slot = Some(slot.map_or(candidate, |cur| cur.max(candidate)));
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

fn decode_with_hint<T: DeserializeOwned>(
    status: u16,
    retry_after: Option<u64>,
    body: &str,
    catalog_hint: bool,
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
        _ => Err(status_error_with_hint(status, retry_after, catalog_hint)),
    }
}

fn status_error_with_hint(
    status: u16,
    retry_after: Option<u64>,
    catalog_hint: bool,
) -> PluginError {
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
        429 => {
            let suffix = if catalog_hint {
                " (configure TIMBRE_SPOTIFY_CLIENT_ID and TIMBRE_SPOTIFY_CLIENT_SECRET for a dedicated catalog quota)"
            } else {
                ""
            };
            PluginError::new(
                codes::UPSTREAM_RATE_LIMITED,
                match retry_after {
                    Some(secs) => format!("Spotify rate limit, retry after {secs}s{suffix}"),
                    None => format!("Spotify rate limit{suffix}"),
                },
                true,
            )
            .with_status(429)
        }
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "Spotify resource is unavailable in this region",
            false,
        )
        .with_status(451),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Spotify returned HTTP {other}"),
            other >= 500 || other == 408,
        )
        .with_status(502),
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

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-spotify: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-spotify: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-spotify: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-spotify: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        assert_eq!(status_error_with_hint(401, None, true).status, 401);
        assert_eq!(
            status_error_with_hint(403, None, true).code,
            "auth.forbidden"
        );
        assert_eq!(status_error_with_hint(404, None, true).code, "not_found");
        let rl = status_error_with_hint(429, Some(86_400), true);
        assert_eq!((rl.status, rl.retryable), (429, true));
        assert!(rl.message.contains("86400"));
        assert!(rl.message.contains("TIMBRE_SPOTIFY_CLIENT_ID"));
        let rl_configured = status_error_with_hint(429, Some(30), false);
        assert_eq!(rl_configured.message, "Spotify rate limit, retry after 30s");
        let rl_no_wait = status_error_with_hint(429, None, false);
        assert_eq!(rl_no_wait.message, "Spotify rate limit");
        assert!(status_error_with_hint(503, None, true).retryable);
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
        let v: serde_json::Value = decode_with_hint(200, None, r#"{"a":1}"#, true)?;
        assert_eq!(v.get("a").and_then(serde_json::Value::as_u64), Some(1));
        let n: Option<u8> = decode_with_hint(204, None, "", true)?;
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

    #[test]
    fn transient_503_and_reset_recover_on_get_but_not_on_404_or_write() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let flaky = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let nf = Arc::new(AtomicUsize::new(0));
        let (f_srv, w_srv, nf_srv) = (Arc::clone(&flaky), Arc::clone(&writes), Arc::clone(&nf));

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(5) {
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
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                if path.starts_with("/flaky") {
                    match f_srv.fetch_add(1, Ordering::SeqCst) {
                        0 => {}
                        1 => {
                            let _ = s.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                        _ => {
                            let _ = s.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                            );
                        }
                    }
                } else if method == "POST" {
                    w_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    nf_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                }
                let _ = s.flush();
            }
        });

        let cfg = Config {
            client_id: Some("cid".into()),
            catalog_id: None,
            catalog_secret: None,
            api_base: format!("http://{addr}"),
            accounts_base: format!("http://{addr}"),
            audio_base: None,
            proxy_url: None,
        };
        let c = WebClient::new(cfg)?;
        let ok: serde_json::Value = c.get_json("/flaky", &[], "tok").map_err(|e| e.message)?;
        assert_eq!(
            ok.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(flaky.load(Ordering::SeqCst), 3);

        let err_nf = c
            .get_json::<serde_json::Value>("/missing", &[], "tok")
            .err()
            .ok_or("expected 404")?;
        assert_eq!(err_nf.code, "not_found");
        assert_eq!(nf.load(Ordering::SeqCst), 1);

        let err_write = c
            .write(Method::Post, "/write", &[], None, "tok")
            .err()
            .ok_or("expected 503")?;
        assert_eq!(err_write.code, codes::UPSTREAM_HTTP);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn rate_limit_cooldown_fails_fast_and_scopes_are_isolated() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let catalog_hits = Arc::new(AtomicUsize::new(0));
        let user_hits = Arc::new(AtomicUsize::new(0));
        let (c_srv, u_srv) = (Arc::clone(&catalog_hits), Arc::clone(&user_hits));

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(3) {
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
                if path.starts_with("/cat") {
                    c_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    u_srv.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                    );
                }
                let _ = s.flush();
            }
        });

        let cfg = Config {
            client_id: Some("cid".into()),
            catalog_id: None,
            catalog_secret: None,
            api_base: format!("http://{addr}"),
            accounts_base: format!("http://{addr}"),
            audio_base: None,
            proxy_url: None,
        };
        let c = WebClient::new(cfg)?;
        let first = c
            .get_json_scoped::<serde_json::Value>(TokenScope::Catalog, "/cat", &[], "app")
            .err()
            .ok_or("expected 429")?;
        assert_eq!(first.status, 429);
        assert!(first.message.contains("retry after 30s"));

        // Second catalog request fails fast from cooldown without hitting the server.
        let second = c
            .get_json_scoped::<serde_json::Value>(TokenScope::Catalog, "/cat", &[], "app")
            .err()
            .ok_or("expected cached 429")?;
        assert_eq!(second.status, 429);
        assert_eq!(catalog_hits.load(Ordering::SeqCst), 1);

        // User-scoped requests are unaffected by the catalog cooldown.
        let ok: serde_json::Value = c
            .get_json_scoped(TokenScope::User, "/user", &[], "usr")
            .map_err(|e| e.message)?;
        assert_eq!(
            ok.get("ok").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(user_hits.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
