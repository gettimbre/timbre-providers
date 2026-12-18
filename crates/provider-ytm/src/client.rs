//! `InnerTube` transport: JSON `POST`s with client context, BYOC cookie
//! signing, `429 Retry-After` backoff, closed status mapping, and ranged
//! media reads through the same egress proxy.

use crate::auth::Session;
use crate::codes;
use serde_json::{Value, json};
use std::io::Write as _;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const MAX_RETRY_SLEEP_SECS: u64 = 5;
const MAX_RETRIES: u8 = 2;
const RETRY_BUDGET: Duration = Duration::from_secs(8);
const API_TIMEOUT: Duration = Duration::from_secs(25);
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const VR_UA: &str = "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Client {
    /// Music web client: catalog, library, continuations.
    WebRemix,
    /// Player client that returns plain stream URLs without a JS signature.
    AndroidVr,
    /// Music app client: the only one whose lyrics browse carries line timings.
    AndroidMusic,
}

pub(crate) struct Config {
    pub(crate) api_base: String,
    pub(crate) origin: String,
    pub(crate) web_version: String,
    pub(crate) vr_version: String,
    pub(crate) music_version: String,
    pub(crate) visitor_data: Option<String>,
    pub(crate) po_token: Option<String>,
    pub(crate) proxy: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |o: &Option<String>| o.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("Config")
            .field("api_base", &self.api_base)
            .field("origin", &self.origin)
            .field("web_version", &self.web_version)
            .field("vr_version", &self.vr_version)
            .field("music_version", &self.music_version)
            .field("visitor_data", &redact(&self.visitor_data))
            .field("po_token", &redact(&self.po_token))
            .field("proxy", &redact(&self.proxy))
            .finish()
    }
}

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(get: Lookup<'_>, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

/// Base-URL and origin overrides exist for the mock suite. Without
/// `mock-endpoints` cookies and `SAPISIDHASH` only ever go to the real hosts.
fn endpoint(get: Lookup<'_>, key: &str) -> Option<String> {
    if cfg!(feature = "mock-endpoints") {
        setting(get, key)
    } else {
        None
    }
}

/// PO tokens are base64. The token ends up in a yt-dlp `--extractor-args`
/// value, where `;`, `,`, quotes or whitespace would add arguments.
pub(crate) fn po_token_ok(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 4096
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=' | b'+' | b'/' | b'.')
        })
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: Lookup<'_>) -> Self {
        let po_token = get("TIMBRE_YTM_PO_TOKEN").map(|s| s.trim().to_owned());
        let po_token = match po_token {
            Some(t) if po_token_ok(&t) => Some(t),
            Some(t) if !t.is_empty() => {
                let _ = writeln!(
                    std::io::stderr(),
                    "provider-ytm: TIMBRE_YTM_PO_TOKEN has characters a PO token never has; ignoring it"
                );
                None
            }
            _ => None,
        };
        Self {
            api_base: endpoint(get, "TIMBRE_YTM_API_BASE")
                .unwrap_or_else(|| "https://music.youtube.com/youtubei/v1".to_owned()),
            origin: endpoint(get, "TIMBRE_YTM_ORIGIN")
                .unwrap_or_else(|| "https://music.youtube.com".to_owned()),
            web_version: setting(get, "TIMBRE_YTM_CLIENT_VERSION")
                .unwrap_or_else(|| "1.20261201.01.00".to_owned()),
            vr_version: setting(get, "TIMBRE_YTM_PLAYER_CLIENT_VERSION")
                .unwrap_or_else(|| "1.65.10".to_owned()),
            music_version: setting(get, "TIMBRE_YTM_LYRICS_CLIENT_VERSION")
                .unwrap_or_else(|| "7.27.52".to_owned()),
            visitor_data: setting(get, "TIMBRE_YTM_VISITOR_DATA"),
            po_token,
            proxy: setting(get, "TIMBRE_PROXY_URL"),
        }
    }
}

pub(crate) struct WebClient {
    api: Agent,
    media: Agent,
    pub(crate) cfg: Config,
    /// An anonymous visitor id the music app answered with timed lyrics.
    pub(crate) lyrics_visitor: std::sync::Mutex<Option<String>>,
    /// An anonymous visitor id the player answered with plain stream URLs.
    pub(crate) player_visitor: std::sync::Mutex<Option<String>>,
}

pub(crate) fn status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        401 => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "YouTube Music rejected the session; re-link fresh cookies",
            false,
        )
        .with_status(401),
        // Bot checks and region or attestation refusals also answer 403.
        403 => PluginError::new(
            codes::UPSTREAM_FORBIDDEN,
            "YouTube Music refused the request (403); the linked session may still be valid",
            true,
        )
        .with_status(403),
        404 => PluginError::new(codes::NOT_FOUND, "YouTube Music has no such entity", false)
            .with_status(404),
        429 => PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            format!("rate limited; retry after {}s", retry_after.unwrap_or(60)),
            true,
        )
        .with_status(429),
        400 => PluginError::invalid_request("InnerTube rejected the request").with_status(400),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "YouTube Music resource is unavailable in this region",
            false,
        )
        .with_status(451),
        s => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("InnerTube returned HTTP {s}"),
            s >= 500 || s == 408,
        )
        .with_status(502),
    }
}

const fn is_transient_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504)
}

fn is_idempotent_endpoint(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "search" | "browse" | "next" | "player" | "music/get_search_suggestions"
    )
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

fn transport(err: &ureq::Error) -> PluginError {
    let reason = transport_reason(err);
    PluginError::new(
        codes::UPSTREAM_TRANSPORT,
        format!("YouTube Music API {reason}"),
        true,
    )
    .with_status(502)
}

fn log_retry(path: &str, attempt: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-ytm: level=warn event=api_retry path={path} attempt={attempt} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-ytm: level=warn event=api_retry path={path} attempt={attempt} reason={reason}"
        );
    }
}

fn log_failure(path: &str, attempts: u8, reason: &str, status: Option<u16>) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-ytm: level=error event=api_failed path={path} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-ytm: level=error event=api_failed path={path} attempts={attempts} reason={reason}"
        );
    }
}

/// Cookies and `SAPISIDHASH` only go to `YouTube` hosts or a loopback mock.
fn auth_origin(url: &url::Url) -> bool {
    match (url.scheme(), url.host()) {
        ("https", Some(url::Host::Domain(h))) => h == "youtube.com" || h.ends_with(".youtube.com"),
        ("http", Some(url::Host::Domain(h))) => h == "localhost",
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

fn retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

impl WebClient {
    pub(crate) fn new(cfg: Config) -> Result<Self, String> {
        Self::with_api_timeout(cfg, API_TIMEOUT)
    }

    fn with_api_timeout(cfg: Config, api_timeout: Duration) -> Result<Self, String> {
        let proxy = match cfg.proxy.as_deref() {
            Some(p) => {
                Some(ureq::Proxy::new(p).map_err(|_| "invalid TIMBRE_PROXY_URL".to_owned())?)
            }
            None => None,
        };
        let api: Agent = Agent::config_builder()
            .timeout_global(Some(api_timeout))
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        // A proxied read drains at the host's pace, which can outlast any
        // wall-clock bound; only a stalled upstream read times out.
        let media: Agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(api_timeout))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .proxy(proxy)
            .build()
            .into();
        Ok(Self {
            api,
            media,
            cfg,
            lyrics_visitor: std::sync::Mutex::new(None),
            player_visitor: std::sync::Mutex::new(None),
        })
    }

    fn context(&self, client: Client, visitor: Option<&str>) -> Value {
        match client {
            Client::WebRemix => json!({
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": self.cfg.web_version,
                    "hl": "en",
                    "visitorData": visitor
                },
                "user": { "lockedSafetyMode": false }
            }),
            Client::AndroidVr => json!({
                "client": {
                    "clientName": "ANDROID_VR",
                    "clientVersion": self.cfg.vr_version,
                    "deviceMake": "Oculus",
                    "deviceModel": "Quest 3",
                    "androidSdkVersion": 32,
                    "osName": "Android",
                    "osVersion": "12L",
                    "hl": "en",
                    "visitorData": visitor
                }
            }),
            Client::AndroidMusic => json!({
                "client": {
                    "clientName": "ANDROID_MUSIC",
                    "clientVersion": self.cfg.music_version,
                    "androidSdkVersion": 34,
                    "osName": "Android",
                    "osVersion": "14",
                    "hl": "en",
                    "visitorData": visitor
                }
            }),
        }
    }

    /// `POST {api}/{endpoint}`; the session is only sent with `WEB_REMIX`.
    pub(crate) fn post(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Value,
        client: Client,
        session: Option<&Session>,
    ) -> Result<Value, PluginError> {
        let visitor = self.cfg.visitor_data.as_deref();
        self.post_as(endpoint, query, body, client, session, visitor)
    }

    fn send_innertube(
        &self,
        url: &str,
        payload: &str,
        client: Client,
        session: Option<&Session>,
        visitor: Option<&str>,
    ) -> Result<Response<Body>, ureq::Error> {
        let mut req = self
            .api
            .post(url)
            .header("Content-Type", "application/json")
            .header("Origin", &self.cfg.origin)
            .header("X-Origin", &self.cfg.origin);
        req = match client {
            Client::WebRemix => req
                .header("User-Agent", WEB_UA)
                .header("X-YouTube-Client-Name", "67")
                .header("X-YouTube-Client-Version", &self.cfg.web_version),
            Client::AndroidVr => req
                .header("User-Agent", VR_UA)
                .header("X-YouTube-Client-Name", "28"),
            Client::AndroidMusic => req
                .header(
                    "User-Agent",
                    &format!(
                        "com.google.android.apps.youtube.music/{} (Linux; U; Android 14) gzip",
                        self.cfg.music_version
                    ),
                )
                .header("X-YouTube-Client-Name", "21")
                .header("X-YouTube-Client-Version", &self.cfg.music_version),
        };
        if let Some(v) = visitor {
            req = req.header("X-Goog-Visitor-Id", v);
        }
        if let (Client::WebRemix, Some(s)) = (client, session) {
            req = req
                .header("Cookie", &s.cookie())
                .header("Authorization", &s.authorization(&self.cfg.origin))
                .header("X-Goog-AuthUser", "0");
        }
        req.send(payload)
    }

    /// [`Self::post`] as the anonymous `visitor`, or as a new one when `None`.
    pub(crate) fn post_as(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
        mut body: Value,
        client: Client,
        session: Option<&Session>,
        visitor: Option<&str>,
    ) -> Result<Value, PluginError> {
        if let Some(map) = body.as_object_mut() {
            map.insert("context".into(), self.context(client, visitor));
        }
        let payload = body.to_string();
        let mut url = url::Url::parse(&format!("{}/{endpoint}", self.cfg.api_base))
            .map_err(|_| PluginError::internal("bad InnerTube URL"))?;
        url.query_pairs_mut().append_pair("prettyPrint", "false");
        for (k, v) in query {
            url.query_pairs_mut().append_pair(k, v);
        }
        if client == Client::WebRemix && session.is_some() && !auth_origin(&url) {
            return Err(PluginError::new(
                codes::CONFIG_AUTH_ORIGIN,
                "refusing to send YouTube Music cookies outside youtube.com",
                false,
            )
            .with_status(502));
        }
        let idempotent = is_idempotent_endpoint(endpoint);
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            let mut resp =
                match self.send_innertube(url.as_str(), &payload, client, session, visitor) {
                    Ok(resp) => resp,
                    Err(err) => {
                        let reason = transport_reason(&err);
                        if idempotent && attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                            log_retry(endpoint, attempt + 1, reason, None);
                            std::thread::sleep(transient_backoff(attempt));
                            continue;
                        }
                        log_failure(endpoint, attempt + 1, reason, None);
                        return Err(transport(&err));
                    }
                };
            let status = resp.status().as_u16();
            if let (Client::WebRemix, Some(s)) = (client, session) {
                s.absorb(
                    resp.headers()
                        .get_all("set-cookie")
                        .iter()
                        .filter_map(|v| v.to_str().ok()),
                );
            }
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
                    return Err(transport(&err));
                }
            };
            return serde_json::from_str(&text).map_err(|_| {
                PluginError::new(codes::UPSTREAM_DECODE, "InnerTube returned non-JSON", true)
                    .with_status(502)
            });
        }
        Err(status_error(429, None))
    }

    /// Ranged media `GET` with optional extra headers from the resolver.
    pub(crate) fn get_range(
        &self,
        url: &str,
        headers: &[(String, String)],
        start: u64,
        end: u64,
    ) -> Result<Response<Body>, PluginError> {
        let started = Instant::now();
        for attempt in 0_u8..=MAX_RETRIES {
            let mut req = self
                .media
                .get(url)
                .header("Range", &format!("bytes={start}-{end}"));
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = match req.call() {
                Ok(resp) => resp,
                Err(err) => {
                    let reason = transport_reason(&err);
                    if attempt < MAX_RETRIES && started.elapsed() < RETRY_BUDGET {
                        log_retry("media/range", attempt + 1, reason, None);
                        std::thread::sleep(transient_backoff(attempt));
                        continue;
                    }
                    log_failure("media/range", attempt + 1, reason, None);
                    return Err(transport(&err));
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
    pub(crate) fn probe_size(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Option<u64>, PluginError> {
        let resp = self.get_range(url, headers, 0, 0)?;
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
        403 | 410 => PluginError::new(codes::UPSTREAM_URL_EXPIRED, "stream URL expired", true)
            .with_status(410),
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

/// `responseContext.serviceTrackingParams[].params[] {key: logged_in}`.
pub(crate) fn logged_in(resp: &Value) -> Option<bool> {
    resp.pointer("/responseContext/serviceTrackingParams")?
        .as_array()?
        .iter()
        .filter_map(|s| s.get("params")?.as_array())
        .flatten()
        .find(|p| p.get("key").and_then(Value::as_str) == Some("logged_in"))
        .and_then(|p| p.get("value")?.as_str())
        .map(|v| v == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_closed_codes() {
        assert_eq!(status_error(401, None).status, 401);
        assert_eq!(status_error(401, None).code, "auth.unauthorized");
        assert_eq!(status_error(403, None).code, "upstream.forbidden");
        assert!(status_error(403, None).retryable);
        assert!(status_error(429, Some(30)).message.contains("30"));
        assert!(status_error(503, None).retryable);
        assert_eq!(media_status(410).code, "upstream.url_expired");
        let r = json!({ "responseContext": { "serviceTrackingParams": [
            { "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "0" }] }
        ] } });
        assert_eq!(logged_in(&r), Some(false));
        assert_eq!(logged_in(&json!({})), None);
    }

    fn config(api_base: &str) -> Config {
        Config {
            api_base: api_base.to_owned(),
            origin: "https://music.youtube.com".to_owned(),
            web_version: "1".to_owned(),
            vr_version: "1".to_owned(),
            music_version: "1".to_owned(),
            visitor_data: Some("visitor-secret".to_owned()),
            po_token: Some("po-secret".to_owned()),
            proxy: Some("http://user:proxy-secret@127.0.0.1:1".to_owned()),
        }
    }

    #[test]
    fn cookies_only_go_to_youtube_origins() -> Result<(), PluginError> {
        let ok = |u: &str| url::Url::parse(u).is_ok_and(|u| auth_origin(&u));
        assert!(ok("https://music.youtube.com/youtubei/v1/browse"));
        assert!(ok("https://youtube.com/x"));
        assert!(ok("http://127.0.0.1:9/youtubei/v1"));
        assert!(!ok("http://music.youtube.com/youtubei/v1"));
        assert!(!ok("https://music.youtube.com.evil.example/x"));
        assert!(!ok("https://evil.example/youtubei/v1"));
        let mut cfg = config("https://evil.example/youtubei/v1");
        cfg.proxy = None;
        let web = WebClient::new(cfg).map_err(PluginError::internal)?;
        let session = Session::parse("SAPISID=k")?;
        let err = web.post("browse", &[], json!({}), Client::WebRemix, Some(&session));
        assert_eq!(err.err().map(|e| e.code), Some("config.auth_origin".into()));
        Ok(())
    }

    /// Serves a 10-byte body one byte every 300 ms.
    fn trickle_server() -> Result<String, std::io::Error> {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut s) = stream else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0_u8; 2048];
                    let _ = s.read(&mut buf);
                    let head = "HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nContent-Range: bytes 0-9/10\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(head.as_bytes());
                    for b in b"0123456789" {
                        std::thread::sleep(Duration::from_millis(300));
                        if s.write_all(&[*b]).and_then(|()| s.flush()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Ok(format!("http://{addr}/videoplayback"))
    }

    #[test]
    fn media_reads_outlive_the_api_timeout() -> Result<(), String> {
        let mut cfg = config("http://127.0.0.1:9/youtubei/v1");
        cfg.proxy = None;
        let web = WebClient::with_api_timeout(cfg, Duration::from_secs(1))?;
        let url = trickle_server().map_err(|e| e.to_string())?;
        let started = std::time::Instant::now();
        let body = web
            .get_range(&url, &[], 0, 9)
            .map_err(|e| e.message)?
            .into_body()
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        assert_eq!(body, b"0123456789");
        assert!(started.elapsed() > Duration::from_secs(2));
        let api = web
            .api
            .get(&url)
            .call()
            .and_then(|r| r.into_body().read_to_vec());
        assert!(api.is_err(), "the api agent keeps its global timeout");
        Ok(())
    }

    #[test]
    fn config_debug_hides_secrets() {
        let dbg = format!("{:?}", config("https://music.youtube.com/youtubei/v1"));
        assert!(!dbg.contains("secret"), "{dbg}");
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let cfg = Config::from_lookup(&|k: &str| {
            matches!(k, "TIMBRE_YTM_API_BASE" | "TIMBRE_YTM_ORIGIN").then(|| mock.to_owned())
        });
        let got = (cfg.api_base.as_str(), cfg.origin.as_str());
        if cfg!(feature = "mock-endpoints") {
            assert_eq!(got, (mock, mock));
        } else {
            assert_eq!(
                got,
                (
                    "https://music.youtube.com/youtubei/v1",
                    "https://music.youtube.com"
                )
            );
        }
    }

    #[test]
    fn po_token_with_argument_syntax_is_dropped() {
        let po = |raw: &'static str| {
            Config::from_lookup(&move |k: &str| {
                (k == "TIMBRE_YTM_PO_TOKEN").then(|| raw.to_owned())
            })
            .po_token
        };
        assert_eq!(po(" MnQ-abc_123+/=. ").as_deref(), Some("MnQ-abc_123+/=."));
        for bad in [
            "abc;player_client=web",
            "abc def",
            "abc,lang=en",
            "abc\"x",
            "abc\ndef",
            "abc\u{7}",
            "",
        ] {
            assert_eq!(po(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn transient_503_and_reset_recover_on_reads_but_not_on_404_or_writes() -> Result<(), String> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let reads = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let nf = Arc::new(AtomicUsize::new(0));
        let (r_srv, w_srv, nf_srv) = (Arc::clone(&reads), Arc::clone(&writes), Arc::clone(&nf));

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
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                if path.starts_with("/search") {
                    match r_srv.fetch_add(1, Ordering::SeqCst) {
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
                } else if path.starts_with("/like/like") {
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

        let mut cfg = config(&format!("http://{addr}"));
        cfg.proxy = None;
        let web = WebClient::new(cfg)?;

        let ok = web
            .post("search", &[], json!({}), Client::WebRemix, None)
            .map_err(|e| e.message)?;
        assert_eq!(ok.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(reads.load(Ordering::SeqCst), 3);

        let err_nf = web
            .post("browse", &[], json!({}), Client::WebRemix, None)
            .err()
            .ok_or("expected 404")?;
        assert_eq!(err_nf.code, codes::NOT_FOUND);
        assert_eq!(nf.load(Ordering::SeqCst), 1);

        let err_write = web
            .post("like/like", &[], json!({}), Client::WebRemix, None)
            .err()
            .ok_or("expected 503")?;
        assert_eq!(err_write.code, codes::UPSTREAM_HTTP);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
