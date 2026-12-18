//! Qobuz `api.json/0.2` transport: BYOC app id header, optional user token,
//! `request_sig` signing, `429 Retry-After` backoff, closed status mapping
//! and ranged media reads through the same egress proxy.

use crate::codes;
use md5::{Digest, Md5};
use serde_json::Value;
use std::fmt::Write as _;
use std::io::Write as _;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const MAX_RETRY_SLEEP_SECS: u64 = 5;
const MAX_RETRIES: u8 = 2;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
const UA: &str = "timbre-provider-qobuz";

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(get: Lookup<'_>, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

/// Base-URL overrides exist for the mock suite. Without `mock-endpoints`
/// the user token only ever goes to the real API.
fn endpoint(get: Lookup<'_>, key: &str) -> Option<String> {
    if cfg!(feature = "mock-endpoints") {
        setting(get, key)
    } else {
        None
    }
}

pub(crate) struct Config {
    pub(crate) api_base: String,
    pub(crate) art_base: String,
    pub(crate) app_id: Option<String>,
    pub(crate) app_secret: Option<String>,
    pub(crate) proxy: Option<String>,
    pub(crate) proxied: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |v: &Option<String>| v.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("Config")
            .field("api_base", &self.api_base)
            .field("art_base", &self.art_base)
            .field("app_id", &self.app_id)
            .field("app_secret", &redact(&self.app_secret))
            .field("proxy", &redact(&self.proxy))
            .field("proxied", &self.proxied)
            .finish()
    }
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: Lookup<'_>) -> Self {
        let proxy = setting(get, "TIMBRE_PROXY_URL");
        let proxied = match setting(get, "TIMBRE_QOBUZ_DELIVERY").as_deref() {
            Some("proxied") => true,
            Some("http") => false,
            _ => proxy.is_some(),
        };
        Self {
            api_base: endpoint(get, "TIMBRE_QOBUZ_API_BASE")
                .unwrap_or_else(|| "https://www.qobuz.com/api.json/0.2".to_owned()),
            art_base: endpoint(get, "TIMBRE_QOBUZ_ART_BASE")
                .unwrap_or_else(|| "https://static.qobuz.com/images".to_owned()),
            app_id: setting(get, "TIMBRE_QOBUZ_APP_ID"),
            app_secret: setting(get, "TIMBRE_QOBUZ_APP_SECRET"),
            proxy,
            proxied,
        }
    }
}

pub(crate) fn status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        401 => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "Qobuz rejected the user token; link the account again",
            false,
        )
        .with_status(401),
        403 => PluginError::new(codes::AUTH_FORBIDDEN, "Qobuz refused this request", false)
            .with_status(403),
        404 => {
            PluginError::new(codes::NOT_FOUND, "Qobuz has no such entity", false).with_status(404)
        }
        429 => PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            format!("rate limited; retry after {}s", retry_after.unwrap_or(60)),
            true,
        )
        .with_status(429),
        400 => PluginError::invalid_request("Qobuz rejected the request").with_status(400),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "Qobuz resource is unavailable in this region",
            false,
        )
        .with_status(451),
        s => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Qobuz returned HTTP {s}"),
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
        format!("Qobuz API {reason}"),
        true,
    )
    .with_status(502)
}

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-qobuz: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-qobuz: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-qobuz: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-qobuz: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

fn retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

/// `md5("trackgetFileUrlformat_id{fid}intentstreamtrack_id{tid}{ts}{secret}")`.
pub(crate) fn file_url_sig(track_id: &str, format_id: u32, ts: &str, secret: &str) -> String {
    let raw =
        format!("trackgetFileUrlformat_id{format_id}intentstreamtrack_id{track_id}{ts}{secret}");
    hex(&Md5::digest(raw.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(32), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub(crate) struct QobuzClient {
    agent: Agent,
    media: Agent,
    pub(crate) cfg: Config,
}

impl QobuzClient {
    pub(crate) fn new(cfg: Config) -> Result<Self, String> {
        Self::with_api_timeout(cfg, Duration::from_secs(25))
    }

    fn with_api_timeout(cfg: Config, api_timeout: Duration) -> Result<Self, String> {
        let proxy = cfg
            .proxy
            .as_deref()
            .map(ureq::Proxy::new)
            .transpose()
            .map_err(|e| format!("invalid TIMBRE_PROXY_URL: {e}"))?;
        // ureq keeps custom headers across a redirect, so X-User-Auth-Token
        // would follow a Location to any host.
        let agent = Agent::config_builder()
            .timeout_global(Some(api_timeout))
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        // Proxied bodies drain at the host's pace and may pause for minutes.
        let media = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .proxy(proxy)
            .build()
            .into();
        Ok(Self { agent, media, cfg })
    }

    pub(crate) fn app_id(&self) -> Result<&str, PluginError> {
        self.cfg
            .app_id
            .as_deref()
            .ok_or_else(|| PluginError::config_missing("TIMBRE_QOBUZ_APP_ID"))
    }

    pub(crate) fn app_secret(&self) -> Result<&str, PluginError> {
        self.cfg
            .app_secret
            .as_deref()
            .ok_or_else(|| PluginError::config_missing("TIMBRE_QOBUZ_APP_SECRET"))
    }

    /// `GET {api}/{endpoint}` (`post` sends the same pairs as a form body).
    pub(crate) fn call(
        &self,
        endpoint: &str,
        pairs: &[(&str, String)],
        token: Option<&str>,
        post: bool,
    ) -> Result<Value, PluginError> {
        let app_id = self.app_id()?;
        let mut url = url::Url::parse(&format!("{}/{endpoint}", self.cfg.api_base))
            .map_err(|_| PluginError::internal("bad Qobuz API URL"))?;
        let form: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        if !post {
            url.query_pairs_mut()
                .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let idempotent = !post;
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            let sent = if post {
                let mut req = self
                    .agent
                    .post(url.as_str())
                    .header("User-Agent", UA)
                    .header("X-App-Id", app_id)
                    .header("Content-Type", "application/x-www-form-urlencoded");
                if let Some(t) = token {
                    req = req.header("X-User-Auth-Token", t);
                }
                req.send(form.as_str())
            } else {
                let mut req = self
                    .agent
                    .get(url.as_str())
                    .header("User-Agent", UA)
                    .header("X-App-Id", app_id);
                if let Some(t) = token {
                    req = req.header("X-User-Auth-Token", t);
                }
                req.call()
            };
            let mut resp = match sent {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(endpoint, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(endpoint, attempt + 1, reason, None);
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
                    log_retry(endpoint, attempt + 1, "rate_limited", Some(429));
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
                log_retry(endpoint, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(status_error(status, None));
            }
            let text = match resp.body_mut().read_to_string() {
                Ok(text) => text,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(endpoint, attempt + 1, "body_read", Some(status));
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(endpoint, attempt + 1, reason, Some(status));
                    return Err(transport_err(&err));
                }
            };
            return serde_json::from_str(&text).map_err(|_| {
                PluginError::new(codes::UPSTREAM_DECODE, "Qobuz returned non-JSON", true)
                    .with_status(502)
            });
        }
        Err(status_error(429, None))
    }

    pub(crate) fn get(
        &self,
        endpoint: &str,
        pairs: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<Value, PluginError> {
        self.call(endpoint, pairs, token, false)
    }

    pub(crate) fn get_range(
        &self,
        url: &str,
        start: u64,
        end: u64,
    ) -> Result<Response<Body>, PluginError> {
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            let resp = match self
                .media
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
                let sleep_for =
                    wait.map_or_else(|| transient_backoff(attempt), Duration::from_secs);
                log_retry("media/range", attempt + 1, "rate_limited", Some(429));
                std::thread::sleep(sleep_for);
                continue;
            }
            if is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry("media/range", attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            return Ok(resp);
        }
        Err(status_error(429, None))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_and_statuses() {
        let raw = "trackgetFileUrlformat_id27intentstreamtrack_id1231700000000secret";
        let expected = hex(&Md5::digest(raw.as_bytes()));
        assert_eq!(file_url_sig("123", 27, "1700000000", "secret"), expected);
        assert_eq!(file_url_sig("1", 5, "0", "").len(), 32);
        assert_eq!(
            hex(&Md5::digest(b"abc")),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(status_error(401, None).code, "auth.unauthorized");
        assert!(status_error(429, Some(30)).message.contains("30"));
        assert_eq!(media_status(403).code, "upstream.url_expired");
    }

    #[test]
    fn media_body_may_outlast_the_api_timeout() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        const LEN: usize = 6;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let server = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut s, _) = listener.accept()?;
            let mut r = BufReader::new(s.try_clone()?);
            let mut line = String::new();
            while r.read_line(&mut line)? > 2 {
                line.clear();
            }
            write!(
                s,
                "HTTP/1.1 206 X\r\nContent-Length: {LEN}\r\nContent-Range: bytes 0-{}/{LEN}\r\nConnection: close\r\n\r\n",
                LEN - 1
            )?;
            for b in 0..LEN {
                s.write_all(&[u8::try_from(b).unwrap_or(0)])?;
                s.flush()?;
                std::thread::sleep(Duration::from_millis(400));
            }
            Ok(())
        });
        let cfg = Config {
            api_base: format!("http://{addr}"),
            art_base: String::new(),
            app_id: None,
            app_secret: None,
            proxy: None,
            proxied: true,
        };
        let client = QobuzClient::with_api_timeout(cfg, Duration::from_secs(1))?;
        let resp = client
            .get_range(&format!("http://{addr}/media"), 0, 5)
            .map_err(|e| e.message)?;
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        assert_eq!(body.len(), LEN);
        server
            .join()
            .map_err(|_| "server panicked".to_owned())?
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn config_debug_redacts_secrets() {
        let cfg = Config {
            api_base: "https://www.qobuz.com/api.json/0.2".into(),
            art_base: String::new(),
            app_id: Some("123".into()),
            app_secret: Some("app-secret-value".into()),
            proxy: Some("socks5://user:proxy-pass@127.0.0.1:1080".into()),
            proxied: true,
        };
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("app-secret-value"), "{shown}");
        assert!(!shown.contains("proxy-pass"), "{shown}");
        assert!(shown.contains("[REDACTED]"), "{shown}");
    }

    /// Answers every request on `listener` with `reply` and returns the
    /// request heads it saw.
    fn record(
        listener: std::net::TcpListener,
        reply: String,
    ) -> std::thread::JoinHandle<Vec<String>> {
        use std::io::{BufRead as _, BufReader, Write as _};
        listener.set_nonblocking(true).ok();
        std::thread::spawn(move || {
            let mut heads = Vec::new();
            let until = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < until {
                let Ok((mut s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                s.set_nonblocking(false).ok();
                let Ok(clone) = s.try_clone() else { continue };
                let mut r = BufReader::new(clone);
                let mut head = String::new();
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 2 {
                    head.push_str(&line);
                    line.clear();
                }
                heads.push(head);
                let _ = s.write_all(reply.as_bytes());
            }
            heads
        })
    }

    #[test]
    fn user_token_does_not_follow_a_redirect() -> Result<(), String> {
        let bind = || std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string());
        let (api, other) = (bind()?, bind()?);
        let api_addr = api.local_addr().map_err(|e| e.to_string())?;
        let other_addr = other.local_addr().map_err(|e| e.to_string())?;
        let api_seen = record(
            api,
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{other_addr}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        );
        let other_seen = record(
            other,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_owned(),
        );
        let cfg = Config {
            api_base: format!("http://{api_addr}"),
            art_base: String::new(),
            app_id: Some("123".into()),
            app_secret: None,
            proxy: None,
            proxied: false,
        };
        let client = QobuzClient::new(cfg)?;
        let result = client.get(
            "track/get",
            &[("track_id", "1".into())],
            Some("user-token-value"),
        );
        assert!(result.is_err());
        let api_seen = api_seen.join().map_err(|_| "api thread panicked")?;
        let other_seen = other_seen.join().map_err(|_| "other thread panicked")?;
        assert!(
            api_seen.iter().any(|h| h.contains("user-token-value")),
            "{api_seen:?}"
        );
        assert!(
            other_seen.iter().all(|h| !h.contains("user-token-value")),
            "{other_seen:?}"
        );
        Ok(())
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let get = |k: &str| {
            matches!(k, "TIMBRE_QOBUZ_API_BASE" | "TIMBRE_QOBUZ_ART_BASE").then(|| mock.to_owned())
        };
        let cfg = Config::from_lookup(&get);
        let expected = if cfg!(feature = "mock-endpoints") {
            (mock, mock)
        } else {
            (
                "https://www.qobuz.com/api.json/0.2",
                "https://static.qobuz.com/images",
            )
        };
        assert_eq!((cfg.api_base.as_str(), cfg.art_base.as_str()), expected);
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
            api_base: format!("http://{addr}"),
            art_base: String::new(),
            app_id: Some("123".into()),
            app_secret: None,
            proxy: None,
            proxied: false,
        };
        let client = QobuzClient::new(cfg)?;
        let ok = client.get("flaky", &[], None).map_err(|e| e.message)?;
        assert_eq!(ok.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(flaky.load(Ordering::SeqCst), 3);

        let err_nf = client
            .get("missing", &[], None)
            .err()
            .ok_or("expected 404")?;
        assert_eq!(err_nf.code, codes::NOT_FOUND);
        assert_eq!(nf.load(Ordering::SeqCst), 1);

        let err_post = client
            .call("write", &[], None, true)
            .err()
            .ok_or("expected 503")?;
        assert_eq!(err_post.code, codes::UPSTREAM_HTTP);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
