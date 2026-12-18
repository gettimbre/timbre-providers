//! HTTP client for the Yandex Music API: shared `TIMBRE_PROXY_URL` egress,
//! token-bucket pacing, transient retry/backoff (`408`/`429`/`5xx`/transport
//! on idempotent requests), `{"result": ...}` envelope unwrapping, and ranged
//! media requests for `read`.

use crate::codes;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const DEFAULT_API_BASE: &str = "https://api.music.yandex.net";
const DEFAULT_ART_BASE: &str = "https://avatars.yandex.net";
const DEFAULT_CLIENT_HEADER: &str = "YandexMusicDesktopAppWindows/5.95.0";
const USER_AGENT: &str = "timbre-provider-yandex";

const BUCKET_CAPACITY: f64 = 10.0;
const BUCKET_REFILL_PER_SEC: f64 = 5.0;
const MAX_RETRIES: u8 = 2;
const MAX_RETRY_AFTER_SECS: u64 = 5;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(20);

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
    bypass: bool,
}

impl TokenBucket {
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
            return None;
        }
        let need = (1.0 - self.tokens) / BUCKET_REFILL_PER_SEC;
        self.tokens = 0.0;
        Some(Duration::from_secs_f64(need.clamp(0.01, 2.0)))
    }
}

pub(crate) struct YmHttpClient {
    api: Agent,
    media: Agent,
    api_base: String,
    art_base: String,
    client_header: String,
    sign_key: Option<Vec<u8>>,
    bucket: Mutex<TokenBucket>,
}

pub(crate) struct RawResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
}

impl YmHttpClient {
    pub(crate) fn from_env() -> Result<Self, String> {
        let proxy = match std::env::var("TIMBRE_PROXY_URL") {
            Ok(raw) if !raw.trim().is_empty() => Some(
                ureq::Proxy::new(raw.trim())
                    .map_err(|err| format!("invalid TIMBRE_PROXY_URL: {err}"))?,
            ),
            _ => None,
        };
        let [api_base, art_base] = bases(&|k| std::env::var(k).ok());
        let sign_key = std::env::var("TIMBRE_YM_SIGN_KEY")
            .ok()
            .map(|s| s.trim().as_bytes().to_vec())
            .filter(|k| !k.is_empty());
        Ok(Self::build(
            api_base,
            art_base,
            env_or("TIMBRE_YM_CLIENT", DEFAULT_CLIENT_HEADER),
            sign_key,
            proxy,
            DEFAULT_API_TIMEOUT,
        ))
    }

    fn build(
        api_base: String,
        art_base: String,
        client_header: String,
        sign_key: Option<Vec<u8>>,
        proxy: Option<ureq::Proxy>,
        api_timeout: Duration,
    ) -> Self {
        let api: Agent = Agent::config_builder()
            .timeout_global(Some(api_timeout))
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        // Media bodies can take minutes to drain under host backpressure.
        let media: Agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .proxy(proxy)
            .build()
            .into();
        let is_loopback =
            api_base.starts_with("http://127.0.0.1") || api_base.starts_with("http://localhost");
        Self {
            api,
            media,
            art_base,
            client_header,
            sign_key,
            api_base,
            bucket: Mutex::new(TokenBucket {
                tokens: BUCKET_CAPACITY,
                last_refill: Instant::now(),
                bypass: is_loopback,
            }),
        }
    }

    pub(crate) fn art_base(&self) -> &str {
        &self.art_base
    }

    pub(crate) fn sign_key(&self) -> Option<&[u8]> {
        self.sign_key.as_deref()
    }

    pub(crate) fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<T, PluginError> {
        let raw = self.get_raw(path, query, token)?;
        decode_result(raw.status, &raw.body)
    }

    /// Read-only form `POST` (for example batch `/tracks` hydration), safe to
    /// retry on transient transport/5xx errors.
    pub(crate) fn post_form_read_json<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<T, PluginError> {
        self.post_form_inner(path, form, token, true)
    }

    /// Mutating form `POST` (likes, playlist edits): retries only on `429`
    /// rate limits, never blindly on transport/5xx errors.
    pub(crate) fn post_form_json<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<T, PluginError> {
        self.post_form_inner(path, form, token, false)
    }

    fn post_form_inner<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
        token: Option<&str>,
        idempotent: bool,
    ) -> Result<T, PluginError> {
        let url = self.api_url(path);
        let raw = self.with_backoff(path, idempotent, || {
            let mut req = self
                .api
                .post(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .header("X-Yandex-Music-Client", &self.client_header);
            if let Some(tok) = token {
                req = req.header("Authorization", &format!("OAuth {tok}"));
            }
            req.send_form(form.iter().map(|(k, v)| (*k, v.as_str())))
        })?;
        decode_result(raw.status, &raw.body)
    }

    pub(crate) fn post_json_body<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &Value,
        token: Option<&str>,
    ) -> Result<T, PluginError> {
        let raw = self.post_json_raw(path, query, body, token)?;
        decode_result(raw.status, &raw.body)
    }

    /// POST JSON to an upstream endpoint whose 2xx reply may carry an empty
    /// body, a bare `"ok"`, or an envelope without a `"result"` field (such
    /// as `/rotor/station/{station}/feedback` and `/rotor/session/{id}/feedback`).
    pub(crate) fn post_json_ok(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &Value,
        token: Option<&str>,
    ) -> Result<(), PluginError> {
        let raw = self.post_json_raw(path, query, body, token)?;
        match raw.status {
            200..=299 => Ok(()),
            status => Err(status_error(status, &raw.body)),
        }
    }

    fn post_json_raw(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &Value,
        token: Option<&str>,
    ) -> Result<RawResponse, PluginError> {
        let url = self.api_url(path);
        self.with_backoff(path, false, || {
            let mut req = self
                .api
                .post(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .header("X-Yandex-Music-Client", &self.client_header);
            for (k, v) in query {
                req = req.query(*k, v);
            }
            if let Some(tok) = token {
                req = req.header("Authorization", &format!("OAuth {tok}"));
            }
            req.send_json(body)
        })
    }

    /// Plain-text body of an absolute upstream URL (lyrics files).
    pub(crate) fn get_text(&self, url: &str) -> Result<String, PluginError> {
        let raw = self.with_backoff("media/download-info", true, || {
            self.media.get(url).header("User-Agent", USER_AGENT).call()
        })?;
        match raw.status {
            200..=299 => Ok(raw.body),
            other => Err(media_status_err(other)),
        }
    }

    pub(crate) fn get_raw(
        &self,
        path: &str,
        query: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<RawResponse, PluginError> {
        let url = self.api_url(path);
        self.with_backoff(path, true, || {
            let mut req = self
                .api
                .get(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .header("X-Yandex-Music-Client", &self.client_header);
            for (k, v) in query {
                req = req.query(*k, v);
            }
            if let Some(tok) = token {
                req = req.header("Authorization", &format!("OAuth {tok}"));
            }
            req.call()
        })
    }

    /// Open `url` at `[start, end_inclusive]` with fast retries on transient
    /// transport/429/5xx errors; the caller handles a `200` reply from servers
    /// that ignore `Range`.
    pub(crate) fn open_range(
        &self,
        url: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Response<Body>, PluginError> {
        let started = Instant::now();
        let path = "media/range";
        for attempt in 0_u8..=MAX_RETRIES {
            let resp = match self
                .media
                .get(url)
                .header("User-Agent", USER_AGENT)
                .header("Range", &format!("bytes={start}-{end_inclusive}"))
                .call()
            {
                Ok(r) => r,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(path, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(path, attempt + 1, reason, None);
                    return Err(transport_err(&err));
                }
            };
            let status = resp.status().as_u16();
            if status == 429 && attempt < MAX_RETRIES {
                if let Some(secs) = retry_after_secs(&resp)
                    && secs > MAX_RETRY_AFTER_SECS
                {
                    return Ok(resp);
                }
                log_retry(path, attempt + 1, "rate_limited", Some(429));
                std::thread::sleep(retry_delay(&resp, attempt));
                continue;
            }
            if is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry(path, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            return Ok(resp);
        }
        Err(rate_limited())
    }

    /// Exact media size from `Content-Range: bytes 0-0/<total>`.
    pub(crate) fn probe_size(&self, url: &str) -> Result<Option<u64>, PluginError> {
        let resp = self.open_range(url, 0, 0)?;
        let status = resp.status().as_u16();
        let total = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.trim().parse::<u64>().ok());
        match status {
            206 => Ok(total),
            200 => Ok(resp.body().content_length()),
            other => Err(media_status_err(other)),
        }
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}{}", self.api_base.trim_end_matches('/'), path)
    }

    fn with_backoff<F>(
        &self,
        path: &str,
        idempotent: bool,
        send: F,
    ) -> Result<RawResponse, PluginError>
    where
        F: Fn() -> Result<Response<Body>, ureq::Error>,
    {
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            self.wait_token();
            let mut resp = match send() {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(path, attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(path, attempt + 1, reason, None);
                    return Err(transport_err(&err));
                }
            };
            let status = resp.status().as_u16();
            if status == 429 && attempt < MAX_RETRIES {
                if let Some(secs) = retry_after_secs(&resp)
                    && secs > MAX_RETRY_AFTER_SECS
                {
                    return Ok(RawResponse {
                        status,
                        body: String::new(),
                    });
                }
                log_retry(path, attempt + 1, "rate_limited", Some(429));
                std::thread::sleep(retry_delay(&resp, attempt));
                continue;
            }
            if idempotent
                && is_transient_status(status)
                && attempt < MAX_RETRIES
                && started.elapsed() < RETRY_BUDGET
            {
                log_retry(path, attempt + 1, "transient_http", Some(status));
                std::thread::sleep(transient_backoff(attempt));
                continue;
            }
            let body = match resp.body_mut().read_to_string() {
                Ok(body) => body,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry(path, attempt + 1, "body_read", Some(status));
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure(path, attempt + 1, reason, Some(status));
                    return Err(PluginError::new(
                        codes::UPSTREAM_BODY,
                        format!("Yandex response body interrupted ({reason})"),
                        true,
                    )
                    .with_status(502));
                }
            };
            return Ok(RawResponse { status, body });
        }
        Err(rate_limited())
    }

    fn wait_token(&self) {
        let sleep_for = self
            .bucket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(dur) = sleep_for {
            std::thread::sleep(dur);
        }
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

fn retry_after_secs(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn retry_delay(resp: &Response<Body>, attempt: u8) -> Duration {
    retry_after_secs(resp).map_or_else(
        || Duration::from_millis(250_u64 << u32::from(attempt)),
        |secs| Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)),
    )
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// API and art bases. The overrides exist for the mock suite; without
/// `mock-endpoints` the OAuth token only ever goes to the real hosts.
fn bases(get: &dyn Fn(&str) -> Option<String>) -> [String; 2] {
    let pick = |key: &str, default: &str| {
        get(key)
            .filter(|_| cfg!(feature = "mock-endpoints"))
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    [
        pick("TIMBRE_YM_API_BASE", DEFAULT_API_BASE),
        pick("TIMBRE_YM_ART_BASE", DEFAULT_ART_BASE),
    ]
}

fn transport_reason(err: &ureq::Error) -> &'static str {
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

fn transport_err(err: &ureq::Error) -> PluginError {
    let reason = transport_reason(err);
    PluginError::new(
        codes::UPSTREAM_TRANSPORT,
        format!("Yandex Music API {reason}"),
        true,
    )
    .with_status(502)
}

fn safe_log_path(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    let path = safe_log_path(path);
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-yandex: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-yandex: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    let path = safe_log_path(path);
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-yandex: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-yandex: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

fn rate_limited() -> PluginError {
    PluginError::new(
        codes::UPSTREAM_RATE_LIMITED,
        "Yandex API returned 429",
        true,
    )
    .with_status(429)
}

pub(crate) fn media_status_err(status: u16) -> PluginError {
    match status {
        401 | 403 | 410 => PluginError::new(
            codes::UPSTREAM_MEDIA_EXPIRED,
            format!("media URL rejected with HTTP {status}"),
            true,
        )
        .with_status(502),
        404 => PluginError::not_found("media object not found"),
        416 => PluginError::invalid_request("requested range not satisfiable"),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "media stream blocked in this region",
            false,
        )
        .with_status(451),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("media host returned HTTP {other}"),
            other >= 500 || other == 408 || other == 429,
        )
        .with_status(502),
    }
}

/// Upstream error name from `{"error": {"name": ...}}` or `{"error": "..."}`.
pub(crate) fn error_name(body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body).ok()?;
    let err = val.get("error")?;
    err.get("name")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .map(str::to_owned)
}

fn status_error(status: u16, body: &str) -> PluginError {
    match status {
        400 => PluginError::invalid_request(
            error_name(body).unwrap_or_else(|| "Yandex rejected the request".to_owned()),
        ),
        401 => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "Yandex rejected the OAuth token",
            false,
        )
        .with_status(401),
        403 => {
            PluginError::new(codes::AUTH_FORBIDDEN, "Yandex denied access", false).with_status(403)
        }
        404 => PluginError::not_found("Yandex resource was not found"),
        429 => rate_limited(),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "Yandex resource is unavailable in this region",
            false,
        )
        .with_status(451),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Yandex API returned HTTP {other}"),
            other >= 500 || other == 408,
        )
        .with_status(502),
    }
}

pub(crate) fn decode_result<T: DeserializeOwned>(
    status: u16,
    body: &str,
) -> Result<T, PluginError> {
    match status {
        200..=299 => {
            let mut envelope: Value = serde_json::from_str(body).map_err(invalid_json)?;
            let inner = envelope
                .get_mut("result")
                .map(Value::take)
                .ok_or_else(|| invalid_json("missing `result` envelope"))?;
            serde_json::from_value(inner).map_err(invalid_json)
        }
        other => Err(status_error(other, body)),
    }
}

fn invalid_json(_err: impl std::fmt::Display) -> PluginError {
    PluginError::new(
        codes::UPSTREAM_DECODE,
        "Yandex returned malformed JSON",
        false,
    )
    .with_status(502)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let got = bases(&|k: &str| k.starts_with("TIMBRE_YM_").then(|| mock.to_owned()));
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(got, [mock, mock]);
        } else {
            assert_eq!(got, [DEFAULT_API_BASE, DEFAULT_ART_BASE]);
        }
    }

    #[test]
    fn retries_transient_503_and_reset_on_get_but_never_retries_permanent_or_writes()
    -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let get_hits = Arc::new(AtomicUsize::new(0));
        let post_write_hits = Arc::new(AtomicUsize::new(0));
        let not_found_hits = Arc::new(AtomicUsize::new(0));
        let g = Arc::clone(&get_hits);
        let p = Arc::clone(&post_write_hits);
        let nf = Arc::clone(&not_found_hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(6).flatten() {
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
                if req_line.contains("/flaky") {
                    match g.fetch_add(1, Ordering::SeqCst) {
                        0 => {} // abrupt TCP close (reset)
                        1 => {
                            let _ = s.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            );
                        }
                        _ => {
                            let _ = s.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"result\":123}",
                            );
                        }
                    }
                } else if req_line.contains("/missing") {
                    nf.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                } else if req_line.contains("/mutate") {
                    p.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    );
                }
            }
        });

        let client = YmHttpClient::build(
            format!("http://{addr}"),
            DEFAULT_ART_BASE.to_owned(),
            DEFAULT_CLIENT_HEADER.to_owned(),
            None,
            None,
            Duration::from_secs(5),
        );
        let ok: u64 = client
            .get_json("/flaky", &[], None)
            .map_err(|e| format!("flaky failed: {e}"))?;
        assert_eq!(ok, 123);
        assert_eq!(get_hits.load(Ordering::SeqCst), 3);

        // 404 is permanent and must not be retried.
        let err = client
            .get_json::<Value>("/missing", &[], None)
            .err()
            .ok_or_else(|| "expected 404".to_owned())?;
        assert_eq!(
            (err.code.as_str(), err.status, err.retryable),
            ("not_found", 404, false)
        );
        assert_eq!(not_found_hits.load(Ordering::SeqCst), 1);

        // Mutating POST must not retry 503.
        let werr = client
            .post_form_json::<Value>("/mutate", &[("k", "v".to_owned())], None)
            .err()
            .ok_or_else(|| "expected 503".to_owned())?;
        assert_eq!(
            (werr.code.as_str(), werr.status, werr.retryable),
            (codes::UPSTREAM_HTTP, 502, true)
        );
        assert_eq!(post_write_hits.load(Ordering::SeqCst), 1);
        Ok(())
    }

    fn trickle(mut stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        while reader.read_line(&mut line)? > 2 {
            line.clear();
        }
        stream.write_all(
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 40\r\nContent-Range: bytes 0-39/40\r\nConnection: close\r\n\r\n",
        )?;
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
        let client = YmHttpClient::build(
            base.clone(),
            DEFAULT_ART_BASE.to_owned(),
            DEFAULT_CLIENT_HEADER.to_owned(),
            None,
            None,
            Duration::from_secs(1),
        );
        let resp = client
            .open_range(&format!("{base}/media"), 0, 39)
            .map_err(|e| e.message)?;
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        assert_eq!(body.len(), 40);

        let api_res = client
            .api
            .get(&format!("{base}/api"))
            .call()
            .and_then(|r| r.into_body().read_to_vec());
        assert!(api_res.is_err(), "API agent must keep its global timeout");
        Ok(())
    }
}
