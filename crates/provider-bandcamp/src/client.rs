//! Bandcamp transport: public pages and JSON APIs, optional `identity`
//! cookie, artist subdomains through a site template, `429 Retry-After`
//! backoff, closed status mapping and ranged media reads over one egress.

use crate::codes::{
    AUTH_UNAUTHORIZED, NOT_FOUND, UNAVAILABLE_REMOVED, UPSTREAM_DECODE, UPSTREAM_HTTP,
    UPSTREAM_MEDIA, UPSTREAM_RATE_LIMITED, UPSTREAM_TRANSPORT, UPSTREAM_URL_EXPIRED,
};
use serde_json::Value;
use std::time::Duration;
use timbre_provider_sdk::PluginError;
use ureq::http::Response;
use ureq::{Agent, Body};

const MAX_RETRY_SLEEP_SECS: u64 = 5;
const UA: &str = "timbre-provider-bandcamp";

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(get: Lookup<'_>, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
}

/// Base-URL overrides exist for the mock suite. Without `mock-endpoints`
/// the cookie only ever goes to the real hosts.
fn endpoint(get: Lookup<'_>, key: &str) -> Option<String> {
    if cfg!(feature = "mock-endpoints") {
        setting(get, key)
    } else {
        None
    }
}

pub(crate) struct Config {
    pub(crate) base: String,
    pub(crate) site_template: String,
    pub(crate) proxy: Option<String>,
    pub(crate) proxied: bool,
}

impl Config {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    fn from_lookup(get: Lookup<'_>) -> Self {
        let proxy = setting(get, "TIMBRE_PROXY_URL");
        let proxied = match setting(get, "TIMBRE_BANDCAMP_DELIVERY").as_deref() {
            Some("proxied") => true,
            Some("http") => false,
            _ => proxy.is_some(),
        };
        let base = endpoint(get, "TIMBRE_BANDCAMP_BASE")
            .unwrap_or_else(|| "https://bandcamp.com".to_owned());
        let site_template = endpoint(get, "TIMBRE_BANDCAMP_SITE_TEMPLATE")
            .unwrap_or_else(|| "https://{sub}.bandcamp.com".to_owned())
            .replace("{base}", &base);
        Self {
            base,
            site_template,
            proxy,
            proxied,
        }
    }
}

pub(crate) fn status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        401 | 403 => PluginError::new(
            AUTH_UNAUTHORIZED,
            "Bandcamp rejected the identity cookie; link the account again",
            false,
        )
        .with_status(401),
        404 | 410 => {
            PluginError::new(NOT_FOUND, "Bandcamp has no such page", false).with_status(404)
        }
        429 => PluginError::new(
            UPSTREAM_RATE_LIMITED,
            format!("rate limited; retry after {}s", retry_after.unwrap_or(60)),
            true,
        )
        .with_status(429),
        s => PluginError::new(UPSTREAM_HTTP, format!("Bandcamp returned {s}"), s >= 500)
            .with_status(502),
    }
}

/// A refusal of an anonymous request is a bot or edge check, not about any account.
fn blocked(status: u16) -> PluginError {
    PluginError::new(UPSTREAM_HTTP, format!("Bandcamp returned {status}"), true).with_status(502)
}

pub(crate) fn transport(_err: &ureq::Error) -> PluginError {
    PluginError::new(UPSTREAM_TRANSPORT, "Bandcamp could not be reached", true).with_status(502)
}

fn retry_after(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

pub(crate) fn media_status(status: u16) -> PluginError {
    match status {
        401 | 403 | 410 => {
            PluginError::new(UPSTREAM_URL_EXPIRED, "stream URL expired", true).with_status(410)
        }
        404 => PluginError::new(UNAVAILABLE_REMOVED, "stream is gone", false).with_status(409),
        s => PluginError::new(UPSTREAM_MEDIA, format!("media host returned {s}"), true)
            .with_status(502),
    }
}

pub(crate) struct BcClient {
    agent: Agent,
    media: Agent,
    pub(crate) cfg: Config,
}

impl BcClient {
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
        let agent = Agent::config_builder()
            .timeout_global(Some(api_timeout))
            .http_status_as_error(false)
            .proxy(proxy.clone())
            .build()
            .into();
        // Proxied reads can sit under host backpressure for minutes, so the
        // body has no wall-clock bound.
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

    /// Absolute URL of `path` on the artist or label site `sub`.
    pub(crate) fn site(&self, sub: &str, path: &str) -> String {
        format!("{}{path}", self.cfg.site_template.replace("{sub}", sub))
    }

    fn send(
        &self,
        url: &str,
        body: Option<&Value>,
        cookie: Option<&str>,
    ) -> Result<String, PluginError> {
        for attempt in 0..3_u8 {
            let cookie_header = cookie.map(|c| format!("identity={c}"));
            let mut resp = if let Some(b) = body {
                let mut req = self
                    .agent
                    .post(url)
                    .header("User-Agent", UA)
                    .header("Content-Type", "application/json");
                if let Some(h) = cookie_header.as_deref() {
                    req = req.header("Cookie", h);
                }
                req.send(b.to_string().as_str())
            } else {
                let mut req = self.agent.get(url).header("User-Agent", UA);
                if let Some(h) = cookie_header.as_deref() {
                    req = req.header("Cookie", h);
                }
                req.call()
            }
            .map_err(|e| transport(&e))?;
            let status = resp.status().as_u16();
            if status == 429 {
                let wait = retry_after(&resp);
                if attempt < 2 && wait.is_some_and(|s| s <= MAX_RETRY_SLEEP_SECS) {
                    std::thread::sleep(Duration::from_secs(wait.unwrap_or(0)));
                    continue;
                }
                return Err(status_error(429, wait));
            }
            if cookie.is_none() && matches!(status, 401 | 403) {
                return Err(blocked(status));
            }
            if !(200..300).contains(&status) {
                return Err(status_error(status, None));
            }
            return resp.body_mut().read_to_string().map_err(|e| transport(&e));
        }
        Err(status_error(429, None))
    }

    pub(crate) fn page(&self, url: &str) -> Result<String, PluginError> {
        self.send(url, None, None)
    }

    pub(crate) fn api(
        &self,
        path: &str,
        body: Option<&Value>,
        cookie: Option<&str>,
    ) -> Result<Value, PluginError> {
        let text = self.send(&format!("{}{path}", self.cfg.base), body, cookie)?;
        serde_json::from_str(&text).map_err(|_| {
            PluginError::new(UPSTREAM_DECODE, "Bandcamp returned non-JSON", true).with_status(502)
        })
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
            .map_err(|e| transport(&e))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};

    fn trickle(mut stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        while reader.read_line(&mut line)? > 2 {
            line.clear();
        }
        stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 40\r\nContent-Range: bytes 0-39/40\r\nConnection: close\r\n\r\n")?;
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(250));
            stream.write_all(b"abcd")?;
            stream.flush()?;
        }
        Ok(())
    }

    /// Serves `conns` requests, each a 40-byte body trickled over ~2.5 s.
    fn trickle_server(conns: usize) -> std::io::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for stream in listener.incoming().take(conns).flatten() {
                let _ = trickle(stream);
            }
        });
        Ok(format!("http://{addr}"))
    }

    #[test]
    fn media_body_outlives_api_timeout() -> Result<(), String> {
        let base = trickle_server(2).map_err(|e| e.to_string())?;
        let cfg = Config {
            base: base.clone(),
            site_template: base.clone(),
            proxy: None,
            proxied: true,
        };
        let c = BcClient::with_api_timeout(cfg, Duration::from_secs(1))?;
        let resp = c
            .get_range(&format!("{base}/media"), 0, 39)
            .map_err(|e| e.message)?;
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        assert_eq!(body.len(), 40);
        assert!(c.page(&format!("{base}/page")).is_err());
        Ok(())
    }

    #[test]
    fn anonymous_refusal_is_not_an_account_error() {
        let e = blocked(403);
        assert_eq!(
            (e.code.as_str(), e.status, e.retryable),
            (UPSTREAM_HTTP, 502, true)
        );
        assert_eq!(status_error(403, None).code, AUTH_UNAUTHORIZED);
    }

    #[test]
    fn base_overrides_need_the_mock_feature() {
        let mock = "http://127.0.0.1:9";
        let get = |k: &str| {
            matches!(k, "TIMBRE_BANDCAMP_BASE" | "TIMBRE_BANDCAMP_SITE_TEMPLATE")
                .then(|| mock.to_owned())
        };
        let cfg = Config::from_lookup(&get);
        let expected = if cfg!(feature = "mock-endpoints") {
            (mock, mock)
        } else {
            ("https://bandcamp.com", "https://{sub}.bandcamp.com")
        };
        assert_eq!((cfg.base.as_str(), cfg.site_template.as_str()), expected);
    }
}
