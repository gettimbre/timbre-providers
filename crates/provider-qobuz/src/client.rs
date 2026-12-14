//! Qobuz `api.json/0.2` transport: BYOC app id header, optional user token,
//! `request_sig` signing, `429 Retry-After` backoff, closed status mapping
//! and ranged media reads through the same egress proxy.

use crate::codes;
use md5::{Digest, Md5};
use serde_json::Value;
use std::fmt::Write as _;
use std::time::Duration;
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const MAX_RETRY_SLEEP_SECS: u64 = 5;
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
        s => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("Qobuz returned {s}"),
            s >= 500,
        )
        .with_status(502),
    }
}

pub(crate) fn transport() -> PluginError {
    PluginError::new(
        codes::UPSTREAM_TRANSPORT,
        "Qobuz could not be reached",
        true,
    )
    .with_status(502)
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
        for attempt in 0..3_u8 {
            let mut resp = if post {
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
            }
            .map_err(|_| transport())?;
            let status = resp.status().as_u16();
            if status == 429 {
                let wait = retry_after(&resp);
                if attempt < 2 && wait.is_some_and(|s| s <= MAX_RETRY_SLEEP_SECS) {
                    std::thread::sleep(Duration::from_secs(wait.unwrap_or(0)));
                    continue;
                }
                return Err(status_error(429, wait));
            }
            if !(200..300).contains(&status) {
                return Err(status_error(status, None));
            }
            let text = resp.body_mut().read_to_string().map_err(|_| transport())?;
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
        self.media
            .get(url)
            .header("User-Agent", UA)
            .header("Range", &format!("bytes={start}-{end}"))
            .call()
            .map_err(|_| transport())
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
}
