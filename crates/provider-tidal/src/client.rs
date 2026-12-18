//! TIDAL transport: BYOC client id, OAuth form posts to the auth host, bearer
//! calls to `api.tidal.com/v1` with `countryCode`, `429 Retry-After` backoff,
//! closed status mapping and ranged media reads through the egress proxy.

use crate::codes;
use serde::Deserialize;
use serde_json::Value;
use std::io::Write as _;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const MAX_RETRY_SLEEP_SECS: u64 = 5;
const MAX_RETRIES: u8 = 2;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
pub(crate) const UA: &str = "timbre-provider-tidal";
pub(crate) const SCOPE: &str = "r_usr w_usr w_sub";

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(get: Lookup<'_>, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

/// Base-URL overrides exist for the mock suite. Without `mock-endpoints`
/// tokens only ever go to the real hosts.
fn endpoint(get: Lookup<'_>, key: &str) -> Option<String> {
    if cfg!(feature = "mock-endpoints") {
        setting(get, key)
    } else {
        None
    }
}

pub(crate) struct Config {
    pub(crate) auth_base: String,
    pub(crate) api_base: String,
    pub(crate) art_base: String,
    pub(crate) client_id: Option<String>,
    pub(crate) client_secret: Option<String>,
    pub(crate) country: String,
    pub(crate) proxy: Option<String>,
    pub(crate) proxied: bool,
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: Lookup<'_>) -> Self {
        let proxy = setting(get, "TIMBRE_PROXY_URL");
        let proxied = match setting(get, "TIMBRE_TIDAL_DELIVERY").as_deref() {
            Some("proxied") => true,
            Some("http") => false,
            _ => proxy.is_some(),
        };
        Self {
            auth_base: endpoint(get, "TIMBRE_TIDAL_AUTH_BASE")
                .unwrap_or_else(|| "https://auth.tidal.com/v1/oauth2".to_owned()),
            api_base: endpoint(get, "TIMBRE_TIDAL_API_BASE")
                .unwrap_or_else(|| "https://api.tidal.com/v1".to_owned()),
            art_base: endpoint(get, "TIMBRE_TIDAL_ART_BASE")
                .unwrap_or_else(|| "https://resources.tidal.com/images".to_owned()),
            client_id: setting(get, "TIMBRE_TIDAL_CLIENT_ID"),
            client_secret: setting(get, "TIMBRE_TIDAL_CLIENT_SECRET"),
            country: setting(get, "TIMBRE_TIDAL_COUNTRY")
                .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()))
                .map_or_else(|| "US".to_owned(), |c| c.to_ascii_uppercase()),
            proxy,
            proxied,
        }
    }
}

#[derive(Clone, Deserialize)]
pub(crate) struct TokenResponse {
    pub(crate) access_token: String,
    #[serde(default)]
    pub(crate) refresh_token: Option<String>,
    #[serde(default)]
    pub(crate) expires_in: Option<u64>,
    #[serde(default)]
    pub(crate) user_id: Option<Value>,
    #[serde(default)]
    pub(crate) user: Option<Value>,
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
            .field("user_id", &self.user_id)
            .field("user", &self.user.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Delete,
}

pub(crate) struct Reply {
    pub(crate) body: Value,
    pub(crate) etag: Option<String>,
}

pub(crate) fn status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        401 => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "TIDAL rejected the access token; link the account again",
            false,
        )
        .with_status(401),
        403 => PluginError::new(
            codes::AUTH_FORBIDDEN,
            "TIDAL refused this request for the account",
            false,
        )
        .with_status(403),
        404 => {
            PluginError::new(codes::NOT_FOUND, "TIDAL has no such entity", false).with_status(404)
        }
        412 => PluginError::new(codes::UPSTREAM_CONFLICT, "playlist changed meanwhile", true)
            .with_status(409),
        429 => PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            format!("rate limited; retry after {}s", retry_after.unwrap_or(60)),
            true,
        )
        .with_status(429),
        400 => PluginError::invalid_request("TIDAL rejected the request").with_status(400),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "TIDAL resource is unavailable in this region",
            false,
        )
        .with_status(451),
        s => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("TIDAL returned HTTP {s}"),
            s >= 500 || s == 408,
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

fn transport_err(err: &ureq::Error) -> PluginError {
    let reason = transport_reason(err);
    PluginError::new(
        codes::UPSTREAM_TRANSPORT,
        format!("TIDAL API {reason}"),
        true,
    )
    .with_status(502)
}

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-tidal: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-tidal: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-tidal: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-tidal: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

pub(crate) fn media_status(status: u16) -> PluginError {
    match status {
        401 | 403 | 410 => {
            PluginError::new(codes::UPSTREAM_URL_EXPIRED, "stream URL expired", true)
                .with_status(410)
        }
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "stream blocked in this region",
            false,
        )
        .with_status(451),
        s => PluginError::new(
            codes::UPSTREAM_MEDIA,
            format!("media host returned {s}"),
            true,
        )
        .with_status(502),
    }
}

fn retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

fn decode(text: &str) -> Result<Value, PluginError> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|_| {
        PluginError::new(codes::UPSTREAM_DECODE, "TIDAL returned non-JSON", true).with_status(502)
    })
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish()
}

pub(crate) struct Timeouts {
    api_global: Duration,
    media_connect: Duration,
    media_response: Duration,
    media_idle: Duration,
}

const TIMEOUTS: Timeouts = Timeouts {
    api_global: Duration::from_secs(25),
    media_connect: Duration::from_secs(10),
    media_response: Duration::from_secs(20),
    media_idle: Duration::from_secs(30),
};

pub(crate) struct TidalClient {
    agent: Agent,
    media: Agent,
    pub(crate) cfg: Config,
}

impl TidalClient {
    pub(crate) fn new(cfg: Config) -> Result<Self, String> {
        Self::with_timeouts(cfg, &TIMEOUTS)
    }

    fn with_timeouts(cfg: Config, t: &Timeouts) -> Result<Self, String> {
        let proxy = cfg
            .proxy
            .as_deref()
            .map(|p| ureq::Proxy::new(p).map_err(|e| format!("invalid TIMBRE_PROXY_URL: {e}")))
            .transpose()?;
        let agent = Agent::config_builder()
            .timeout_global(Some(t.api_global))
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        // A media body drains at the host's pace, so only stalls are bounded.
        let media = Agent::config_builder()
            .timeout_connect(Some(t.media_connect))
            .timeout_recv_response(Some(t.media_response))
            .timeout_per_read(Some(t.media_idle))
            .http_status_as_error(false)
            .proxy(proxy)
            .build()
            .into();
        Ok(Self { agent, media, cfg })
    }

    pub(crate) fn media_agent(&self) -> Agent {
        self.media.clone()
    }

    pub(crate) fn client_id(&self) -> Result<&str, PluginError> {
        self.cfg
            .client_id
            .as_deref()
            .ok_or_else(|| PluginError::config_missing("TIMBRE_TIDAL_CLIENT_ID"))
    }

    /// Form `POST {auth}/{endpoint}`; returns the status with the decoded body
    /// so device-flow errors (`authorization_pending`) stay readable.
    pub(crate) fn auth_post(
        &self,
        endpoint: &str,
        pairs: &[(&str, &str)],
    ) -> Result<(u16, Value), PluginError> {
        let client_id = self.client_id()?;
        let mut all: Vec<(&str, &str)> = vec![("client_id", client_id)];
        all.extend_from_slice(pairs);
        if let Some(secret) = self.cfg.client_secret.as_deref() {
            all.push(("client_secret", secret));
        }
        let url = format!("{}/{endpoint}", self.cfg.auth_base);
        let mut resp = self
            .agent
            .post(&url)
            .header("User-Agent", UA)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send(form(&all).as_str())
            .map_err(|err| transport_err(&err))?;
        let status = resp.status().as_u16();
        if status == 429 {
            return Err(status_error(429, retry_after(&resp)));
        }
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|err| transport_err(&err))?;
        Ok((status, decode(&text).unwrap_or(Value::Null)))
    }

    /// Bearer call to `{api}{path}` with `countryCode`; `form` is the body for writes.
    pub(crate) fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        form_body: &[(&str, String)],
        headers: &[(&str, String)],
        token: &str,
    ) -> Result<Reply, PluginError> {
        let url = self.api_url(path)?;
        self.call_url(method, url, query, form_body, headers, token)
    }

    /// `{api}{path}`, refused unless it stays on the configured API origin,
    /// since the bearer token goes along with it.
    fn api_url(&self, path: &str) -> Result<url::Url, PluginError> {
        let bad = || PluginError::internal("bad TIDAL API URL");
        let base = url::Url::parse(&self.cfg.api_base).map_err(|_| bad())?;
        let url = url::Url::parse(&format!("{}{path}", self.cfg.api_base)).map_err(|_| bad())?;
        if url.origin() != base.origin() || !url.username().is_empty() {
            return Err(PluginError::internal(
                "refusing to send the TIDAL token off the API host",
            ));
        }
        Ok(url)
    }

    fn call_url(
        &self,
        method: Method,
        mut url: url::Url,
        query: &[(&str, String)],
        form_body: &[(&str, String)],
        headers: &[(&str, String)],
        token: &str,
    ) -> Result<Reply, PluginError> {
        url.query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        let body: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form_body.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        let bearer = format!("Bearer {token}");
        let idempotent = method == Method::Get;
        let path = url.path().to_owned();
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            let sent = match method {
                Method::Get => {
                    let mut req = self.agent.get(url.as_str());
                    for (k, v) in headers {
                        req = req.header(*k, v.as_str());
                    }
                    req.header("User-Agent", UA)
                        .header("Authorization", bearer.as_str())
                        .call()
                }
                Method::Post | Method::Delete => {
                    let mut req = if method == Method::Post {
                        self.agent.post(url.as_str())
                    } else {
                        self.agent.delete(url.as_str()).force_send_body()
                    };
                    for (k, v) in headers {
                        req = req.header(*k, v.as_str());
                    }
                    req.header("User-Agent", UA)
                        .header("Authorization", bearer.as_str())
                        .header("Content-Type", "application/x-www-form-urlencoded")
                        .send(body.as_str())
                }
            };
            let mut resp = match sent {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(&path, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(&path, attempt + 1, reason, None);
                    return Err(transport_err(&err));
                }
            };
            let status = resp.status().as_u16();
            if status == 429 {
                let wait = retry_after(&resp);
                if attempt < MAX_RETRIES
                    && wait.is_none_or(|s| s <= MAX_RETRY_SLEEP_SECS)
                    && (wait.is_some() || idempotent)
                {
                    let sleep_for =
                        wait.map_or_else(|| transient_backoff(attempt), Duration::from_secs);
                    log_retry(&path, attempt + 1, "rate_limited", Some(429));
                    std::thread::sleep(sleep_for);
                    continue;
                }
                return Err(status_error(429, wait));
            }
            if idempotent
                && is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry(&path, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(status_error(status, None));
            }
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let text = match resp.body_mut().read_to_string() {
                Ok(text) => text,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(&path, attempt + 1, "body_read", Some(status));
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(&path, attempt + 1, reason, Some(status));
                    return Err(transport_err(&err));
                }
            };
            return Ok(Reply {
                body: decode(&text)?,
                etag,
            });
        }
        Err(status_error(429, None))
    }

    pub(crate) fn get_range(
        &self,
        url: &str,
        start: u64,
        end: u64,
    ) -> Result<Response<Body>, PluginError> {
        range(&self.media, url, start, end)
    }

    /// Exact size from `Content-Range: bytes 0-0/<total>`.
    pub(crate) fn probe_size(&self, url: &str) -> Result<Option<u64>, PluginError> {
        let resp = self.get_range(url, 0, 0)?;
        if !matches!(resp.status().as_u16(), 200 | 206) {
            return Err(media_status(resp.status().as_u16()));
        }
        Ok(resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit_once('/'))
            .and_then(|(_, t)| t.trim().parse().ok()))
    }
}

pub(crate) fn range(
    agent: &Agent,
    url: &str,
    start: u64,
    end: u64,
) -> Result<Response<Body>, PluginError> {
    let started = Instant::now();
    for attempt in 0_u8..=MAX_RETRIES {
        let resp = match agent
            .get(url)
            .header("User-Agent", UA)
            .header("Range", &format!("bytes={start}-{end}"))
            .call()
        {
            Ok(resp) => resp,
            Err(err) => {
                let reason = transport_reason(&err);
                if attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                    log_retry("media/range", attempt + 1, reason, None);
                    std::thread::sleep(transient_backoff(attempt));
                    continue;
                }
                log_failure("media/range", attempt + 1, reason, None);
                return Err(transport_err(&err));
            }
        };
        let status = resp.status().as_u16();
        if status == 429 && attempt < MAX_RETRIES {
            let wait = retry_after(&resp);
            if wait.is_some_and(|s| s > MAX_RETRY_SLEEP_SECS) {
                return Ok(resp);
            }
            let sleep_for = wait.map_or_else(|| transient_backoff(attempt), Duration::from_secs);
            log_retry("media/range", attempt + 1, "rate_limited", Some(429));
            std::thread::sleep(sleep_for);
            continue;
        }
        if is_transient_status(status) && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET
        {
            log_retry("media/range", attempt + 1, "transient_http", Some(status));
            std::thread::sleep(transient_backoff(attempt));
            continue;
        }
        return Ok(resp);
    }
    Err(status_error(429, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        assert_eq!(status_error(401, None).code, "auth.unauthorized");
        assert!(status_error(429, Some(30)).message.contains("30"));
        assert_eq!(status_error(412, None).status, 409);
        assert_eq!(media_status(403).code, "upstream.url_expired");
        assert_eq!(form(&[("a", "b c")]), "a=b+c");
    }

    pub(super) fn config(api_base: &str) -> Config {
        Config {
            auth_base: "https://auth.tidal.com/v1/oauth2".into(),
            api_base: api_base.into(),
            art_base: "https://resources.tidal.com/images".into(),
            client_id: Some("id".into()),
            client_secret: None,
            country: "US".into(),
            proxy: None,
            proxied: true,
        }
    }

    fn trickle_server(conns: usize) -> Result<String, String> {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            for stream in listener.incoming().take(conns).flatten() {
                std::thread::spawn(move || {
                    let mut s = stream;
                    let mut head = [0_u8; 1024];
                    let _ = s.read(&mut head);
                    let _ = s.write_all(
                        b"HTTP/1.1 206 Partial\r\nContent-Length: 1000\r\nContent-Range: bytes 0-999/1000\r\nConnection: close\r\n\r\n",
                    );
                    for _ in 0..10 {
                        std::thread::sleep(Duration::from_millis(150));
                        if s.write_all(&[7_u8; 100]).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Ok(format!("http://{addr}/media"))
    }

    #[test]
    fn media_body_outlives_the_api_timeout() -> Result<(), String> {
        let fast = Timeouts {
            api_global: Duration::from_secs(1),
            media_connect: Duration::from_secs(10),
            media_response: Duration::from_secs(10),
            media_idle: Duration::from_secs(5),
        };
        let c = TidalClient::with_timeouts(config("http://127.0.0.1:1/v1"), &fast)?;
        let url = trickle_server(2)?;
        let resp = c.get_range(&url, 0, 999).map_err(|e| e.message)?;
        let body = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        assert_eq!(body.len(), 1000);
        let api = c
            .agent
            .get(&url)
            .call()
            .and_then(|r| r.into_body().read_to_vec());
        assert!(api.is_err(), "the API agent keeps its global bound");
        Ok(())
    }

    #[test]
    fn bearer_never_leaves_the_api_origin() -> Result<(), String> {
        let c = TidalClient::new(config("https://api.tidal.com"))?;
        assert!(c.api_url("/tracks/1").is_ok());
        for path in [".evil.example/x", "@evil.example/x", ":8443/x"] {
            assert!(c.api_url(path).is_err(), "{path}");
            let err = c.call(Method::Get, path, &[], &[], &[], "secret");
            assert_eq!(err.err().map(|e| e.code), Some("internal".to_owned()));
        }
        Ok(())
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let cfg = Config::from_lookup(&|k: &str| {
            matches!(
                k,
                "TIMBRE_TIDAL_AUTH_BASE" | "TIMBRE_TIDAL_API_BASE" | "TIMBRE_TIDAL_ART_BASE"
            )
            .then(|| mock.to_owned())
        });
        let got = [cfg.auth_base, cfg.api_base, cfg.art_base];
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(got, [mock, mock, mock]);
        } else {
            assert_eq!(
                got,
                [
                    "https://auth.tidal.com/v1/oauth2",
                    "https://api.tidal.com/v1",
                    "https://resources.tidal.com/images",
                ]
            );
        }
    }

    #[test]
    fn transient_503_and_reset_recover_on_get_but_not_on_404_or_post() -> Result<(), String> {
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
                if path.starts_with("/v1/flaky") {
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

        let c = TidalClient::new(config(&format!("http://{addr}/v1")))?;
        let ok = c
            .call(Method::Get, "/flaky", &[], &[], &[], "tok")
            .map_err(|e| e.message)?;
        assert_eq!(ok.body.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(flaky.load(Ordering::SeqCst), 3);

        let err_nf = c
            .call(Method::Get, "/missing", &[], &[], &[], "tok")
            .err()
            .ok_or("expected 404")?;
        assert_eq!(err_nf.code, codes::NOT_FOUND);
        assert_eq!(nf.load(Ordering::SeqCst), 1);

        let err_post = c
            .call(Method::Post, "/write", &[], &[], &[], "tok")
            .err()
            .ok_or("expected 503")?;
        assert_eq!(err_post.code, codes::UPSTREAM_HTTP);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
