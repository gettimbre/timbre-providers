//! `locate` and `read`. Stream URLs are bound to the egress IP that resolved
//! them, so with `TIMBRE_PROXY_URL` (or `TIMBRE_YTM_DELIVERY=proxied`) the
//! plugin serves `proxied` bytes itself; otherwise the host gets an `http`
//! locator pinned to the itag (`variant`).

use crate::cache::Capped;
use crate::client::{WebClient, media_status};
use crate::codes;
use crate::model::Native;
use crate::player::{Format, Playability, choose, formats, playability, request};
use crate::ytdlp::YtDlp;
use serde_json::{Map, Value, json};
use std::io::Read;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{DataWriter, PluginError, ResponseOutcome};

const CHUNK: usize = 16_384;
const DEFAULT_TTL_MS: u64 = 5 * 60 * 60 * 1000;
const REFRESH_MARGIN_MS: u64 = 60_000;
const MAX_RESOLVED: usize = 256;

/// `(account, video id, format id)`.
type Key = (String, String, String);

#[derive(Clone)]
struct Resolved {
    format: Format,
    url: String,
    headers: Vec<(String, String)>,
    size: Option<u64>,
    expires_at_ms: u64,
}

pub(crate) struct Streamer {
    pub(crate) proxied: bool,
    pub(crate) ytdlp: Option<YtDlp>,
    cache: Mutex<Capped<Key, Resolved>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// `expire=<unix secs>` in the signed stream URL.
fn url_expiry_ms(url: &str) -> Option<u64> {
    let u = url::Url::parse(url).ok()?;
    let secs: u64 = u
        .query_pairs()
        .find(|(k, _)| k == "expire")?
        .1
        .parse()
        .ok()?;
    secs.checked_mul(1000)
}

fn track_id(params: &Value) -> Result<String, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
    match Native::parse(raw) {
        Some(Native::Track(id)) => Ok(id),
        _ => Err(PluginError::invalid_request(format!(
            "invalid track id `{raw}`"
        ))),
    }
}

fn accept_prefs(params: &Value) -> Vec<(String, String)> {
    params
        .get("accept")
        .and_then(Value::as_array)
        .map_or_default(|a| {
            a.iter()
                .filter_map(|p| {
                    Some((
                        p.get("container")?.as_str()?.to_owned(),
                        p.get("codec")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
}

impl Streamer {
    pub(crate) fn new(proxied: bool, ytdlp: Option<YtDlp>) -> Self {
        Self {
            proxied,
            ytdlp,
            cache: Mutex::new(Capped::new(MAX_RESOLVED)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Capped<Key, Resolved>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cached(&self, account: &str, id: &str, format_id: Option<&str>) -> Option<Resolved> {
        self.lock()
            .iter()
            .filter(|((acct, vid, fid), r)| {
                acct == account
                    && vid == id
                    && format_id.is_none_or(|f| f == fid)
                    && r.expires_at_ms > now_ms() + REFRESH_MARGIN_MS
            })
            .map(|(_, r)| r.clone())
            .next()
    }

    fn drop_cached(&self, account: &str, id: &str) {
        self.lock()
            .retain(|(acct, vid, _), _| acct != account || vid != id);
    }

    fn remember(&self, account: &str, id: &str, r: &Resolved) {
        self.lock().insert(
            (account.to_owned(), id.to_owned(), r.format.format_id()),
            r.clone(),
            |r| r.expires_at_ms <= now_ms().saturating_add(REFRESH_MARGIN_MS),
        );
    }

    fn resolve(
        &self,
        web: &WebClient,
        account: &str,
        id: &str,
        pin: Option<&str>,
        accept: &[(String, String)],
    ) -> Result<Resolved, PluginError> {
        let resp = request(web, id, pin)?;
        let blocked = match playability(&resp) {
            Playability::Final(e) => return Err(e),
            Playability::Blocked(e) => Some(e),
            Playability::Ok => None,
        };
        let (format, headers, ttl) = match blocked {
            None => {
                let f = choose(formats(&resp), pin, accept)?;
                let ttl = resp
                    .pointer("/streamingData/expiresInSeconds")
                    .and_then(|v| {
                        v.as_str()
                            .and_then(|s| s.parse().ok())
                            .or_else(|| v.as_u64())
                    })
                    .map(|s: u64| s.saturating_mul(1000));
                if f.url.is_some() {
                    (f, Vec::new(), ttl)
                } else {
                    let r = self.fallback(id, Some(&f.itag.to_string()), None)?;
                    (r.format, r.headers, None)
                }
            }
            Some(e) => {
                let r = self.fallback(id, pin, Some(e))?;
                (r.format, r.headers, None)
            }
        };
        let url = format.url.clone().unwrap_or_default();
        let size = match format.size {
            Some(s) => Some(s),
            None if self.proxied => web.probe_size(&url, &headers)?,
            None => None,
        };
        let expires_at_ms = url_expiry_ms(&url)
            .or_else(|| ttl.map(|t| now_ms().saturating_add(t)))
            .unwrap_or_else(|| now_ms().saturating_add(DEFAULT_TTL_MS));
        let r = Resolved {
            format,
            url,
            headers,
            size,
            expires_at_ms,
        };
        self.remember(account, id, &r);
        Ok(r)
    }

    fn fallback(
        &self,
        id: &str,
        pin: Option<&str>,
        original: Option<PluginError>,
    ) -> Result<crate::ytdlp::Resolved, PluginError> {
        match &self.ytdlp {
            Some(y) => y.resolve(id, pin),
            None => Err(original.unwrap_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_CIPHER,
                    "only signature-ciphered formats are offered; install yt-dlp or set TIMBRE_YTDLP_BIN",
                    true,
                )
                .with_status(502)
            })),
        }
    }

    pub(crate) fn locate(
        &self,
        web: &WebClient,
        account: &str,
        params: &Value,
    ) -> Result<Value, PluginError> {
        let id = track_id(params)?;
        let pin = params.get("variant").and_then(Value::as_str);
        let r = self.resolve(web, account, &id, pin, &accept_prefs(params))?;
        let f = &r.format;
        let mut m = Map::new();
        m.insert("format".into(), json!(f.format_id()));
        m.insert("mime".into(), json!(f.mime));
        m.insert("container".into(), json!(f.container));
        m.insert("codec".into(), json!(f.codec));
        m.insert("bitrate_kbps".into(), json!(f.bitrate_kbps));
        m.insert("sample_rate".into(), json!(f.sample_rate));
        m.insert("channels".into(), json!(f.channels));
        m.insert("duration_ms".into(), json!(f.duration_ms));
        if self.proxied {
            let size = r.size.ok_or_else(|| {
                PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "stream size unknown", true)
                    .with_status(502)
            })?;
            m.insert("size".into(), json!(size));
            return Ok(json!({ "proxied": m }));
        }
        m.insert("url".into(), json!(r.url));
        m.insert("size".into(), json!(r.size));
        m.insert("variant".into(), json!(f.itag.to_string()));
        m.insert("expires_at_ms".into(), json!(r.expires_at_ms));
        if !r.headers.is_empty() {
            let h: Map<String, Value> = r
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            m.insert("headers".into(), Value::Object(h));
        }
        Ok(json!({ "http": m }))
    }

    pub(crate) fn read(
        &self,
        web: &WebClient,
        account: &str,
        params: &Value,
    ) -> Result<ResponseOutcome, PluginError> {
        let id = track_id(params)?;
        let want = params.get("format").and_then(Value::as_str);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let mut r = match self.cached(account, &id, want) {
            Some(r) => r,
            None => self.resolve_format(web, account, &id, want)?,
        };
        let size = r.size.ok_or_else(|| {
            PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "stream size unknown", true)
        })?;
        if offset > size {
            return Err(PluginError::invalid_request("offset exceeds track size"));
        }
        let len = params
            .get("len")
            .and_then(Value::as_u64)
            .unwrap_or(size - offset)
            .min(size - offset);
        if len == 0 {
            return Ok(ResponseOutcome::stream(None, DataWriter::finish));
        }
        let end = offset + len - 1;
        let mut resp = web.get_range(&r.url, &r.headers, offset, end)?;
        if matches!(resp.status().as_u16(), 401 | 403 | 410) {
            self.drop_cached(account, &id);
            let fresh = self.resolve_format(web, account, &id, Some(&r.format.format_id()))?;
            if fresh.size != r.size {
                return Err(PluginError::new(
                    codes::FORMAT_MISMATCH,
                    "stream changed size on refresh",
                    false,
                )
                .with_status(409));
            }
            r = fresh;
            resp = web.get_range(&r.url, &r.headers, offset, end)?;
        }
        let skip = match resp.status().as_u16() {
            206 => 0,
            200 => offset,
            s => return Err(media_status(s)),
        };
        Ok(ResponseOutcome::stream(None, move |writer| {
            pump(resp, skip, len, writer)
        }))
    }

    fn resolve_format(
        &self,
        web: &WebClient,
        account: &str,
        id: &str,
        want: Option<&str>,
    ) -> Result<Resolved, PluginError> {
        let r = self.resolve(web, account, id, want, &[])?;
        match want {
            Some(f) if f != r.format.format_id() => Err(PluginError::new(
                codes::FORMAT_MISMATCH,
                format!("format `{f}` is no longer offered"),
                false,
            )
            .with_status(409)),
            _ => Ok(r),
        }
    }
}

fn pump(
    resp: ureq::http::Response<ureq::Body>,
    skip: u64,
    len: u64,
    mut writer: DataWriter,
) -> Result<(), PluginError> {
    let body_err = |_: &std::io::Error| {
        PluginError::new(codes::UPSTREAM_BODY, "media read failed", true).with_status(502)
    };
    let short = || {
        PluginError::new(codes::UPSTREAM_SHORT_BODY, "media body ended early", true)
            .with_status(502)
    };
    let mut reader = resp.into_body().into_reader();
    if skip > 0
        && std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink())
            .map_err(|e| body_err(&e))?
            < skip
    {
        return Err(short());
    }
    let mut buf = vec![0_u8; CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        if writer.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let want = usize::try_from(remaining).unwrap_or(CHUNK).min(CHUNK);
        let slot = buf
            .get_mut(..want)
            .ok_or_else(|| PluginError::internal("chunk bounds"))?;
        let n = reader.read(slot).map_err(|e| body_err(&e))?;
        if n == 0 {
            return Err(short());
        }
        writer.write_chunk(
            slot.get(..n)
                .ok_or_else(|| PluginError::internal("chunk bounds"))?,
        )?;
        remaining = remaining.saturating_sub(u64::try_from(n).unwrap_or(remaining));
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_comes_from_the_signed_url() {
        assert_eq!(
            url_expiry_ms("https://media.invalid/v?expire=1700000000&x=1"),
            Some(1_700_000_000_000)
        );
        assert_eq!(url_expiry_ms("https://media.invalid/v"), None);
    }

    fn resolved(url: &str, expires_at_ms: u64) -> Resolved {
        Resolved {
            format: Format {
                itag: 251,
                url: Some(url.to_owned()),
                container: "webm",
                codec: "opus",
                mime: "audio/webm",
                bitrate_kbps: 160,
                size: Some(10),
                duration_ms: None,
                sample_rate: None,
                channels: None,
            },
            url: url.to_owned(),
            headers: Vec::new(),
            size: Some(10),
            expires_at_ms,
        }
    }

    #[test]
    fn resolved_urls_stay_with_the_account_that_resolved_them() {
        let s = Streamer::new(true, None);
        let later = now_ms() + DEFAULT_TTL_MS;
        s.remember("ytm-a", "vid", &resolved("https://media.invalid/a", later));
        assert!(s.cached("ytm-a", "vid", Some("opus_webm_160")).is_some());
        assert!(s.cached("ytm-b", "vid", None).is_none());
        assert!(s.cached("", "vid", None).is_none());
        s.remember("ytm-b", "vid", &resolved("https://media.invalid/b", later));
        s.drop_cached("ytm-b", "vid");
        assert!(s.cached("ytm-b", "vid", None).is_none());
        assert_eq!(
            s.cached("ytm-a", "vid", None).map(|r| r.url),
            Some("https://media.invalid/a".to_owned())
        );
        for i in 0..(MAX_RESOLVED * 2) {
            s.remember(
                &format!("u{i}"),
                "vid",
                &resolved("https://media.invalid/x", later),
            );
        }
        assert_eq!(s.lock().len(), MAX_RESOLVED);
    }
}
