//! HTTP client for the Yandex Music API: shared `TIMBRE_PROXY_URL` egress,
//! token-bucket pacing, `429 Retry-After` backoff, `{"result": ...}` envelope
//! unwrapping, and ranged media requests for `read`.

use crate::codes;
use serde::de::DeserializeOwned;
use serde_json::Value;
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
const MAX_RATE_LIMIT_RETRIES: u8 = 2;
const MAX_RETRY_AFTER_SECS: u64 = 5;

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
        let api: Agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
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
        let [api_base, art_base] = bases(&|k| std::env::var(k).ok());
        let is_loopback =
            api_base.starts_with("http://127.0.0.1") || api_base.starts_with("http://localhost");
        Ok(Self {
            api,
            media,
            art_base,
            client_header: env_or("TIMBRE_YM_CLIENT", DEFAULT_CLIENT_HEADER),
            sign_key: std::env::var("TIMBRE_YM_SIGN_KEY")
                .ok()
                .map(|s| s.trim().as_bytes().to_vec())
                .filter(|k| !k.is_empty()),
            api_base,
            bucket: Mutex::new(TokenBucket {
                tokens: BUCKET_CAPACITY,
                last_refill: Instant::now(),
                bypass: is_loopback,
            }),
        })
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

    pub(crate) fn post_form_json<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
        token: Option<&str>,
    ) -> Result<T, PluginError> {
        let url = self.api_url(path);
        let raw = self.with_backoff(|| {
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
        self.with_backoff(|| {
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
        let raw =
            self.with_backoff(|| self.media.get(url).header("User-Agent", USER_AGENT).call())?;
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
        self.with_backoff(|| {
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

    /// Open `url` at `[start, end_inclusive]`; the caller handles a `200`
    /// reply from servers that ignore `Range`.
    pub(crate) fn open_range(
        &self,
        url: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Response<Body>, PluginError> {
        for attempt in 0_u8..=MAX_RATE_LIMIT_RETRIES {
            let resp = self
                .media
                .get(url)
                .header("User-Agent", USER_AGENT)
                .header("Range", &format!("bytes={start}-{end_inclusive}"))
                .call()
                .map_err(|e| transport_err(&e))?;
            if resp.status().as_u16() == 429 && attempt < MAX_RATE_LIMIT_RETRIES {
                std::thread::sleep(retry_delay(&resp, attempt));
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

    fn with_backoff<F>(&self, send: F) -> Result<RawResponse, PluginError>
    where
        F: Fn() -> Result<Response<Body>, ureq::Error>,
    {
        for attempt in 0_u8..=MAX_RATE_LIMIT_RETRIES {
            self.wait_token();
            let mut resp = send().map_err(|e| transport_err(&e))?;
            let status = resp.status().as_u16();
            if status == 429 && attempt < MAX_RATE_LIMIT_RETRIES {
                std::thread::sleep(retry_delay(&resp, attempt));
                continue;
            }
            let body = resp.body_mut().read_to_string().map_err(|_| {
                PluginError::new(codes::UPSTREAM_BODY, "upstream response read failed", true)
                    .with_status(502)
            })?;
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

fn retry_delay(resp: &Response<Body>, attempt: u8) -> Duration {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or_else(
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

fn transport_err(_err: &ureq::Error) -> PluginError {
    PluginError::new(codes::UPSTREAM_TRANSPORT, "upstream request failed", true).with_status(502)
}

fn rate_limited() -> PluginError {
    PluginError::new(codes::UPSTREAM_RATE_LIMITED, "upstream returned 429", true).with_status(429)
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
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("media host returned HTTP {other}"),
            other >= 500,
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
            error_name(body).unwrap_or_else(|| "upstream rejected request".to_owned()),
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
        404 => PluginError::not_found("upstream resource was not found"),
        429 => rate_limited(),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
            format!("upstream API returned HTTP {other}"),
            other >= 500,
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
        "upstream returned malformed JSON",
        false,
    )
    .with_status(502)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
