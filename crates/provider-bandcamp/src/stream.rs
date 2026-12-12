//! `locate` and proxied `read` for the public `mp3-128` stream.

use crate::catalog::{native_param, release};
use crate::client::{BcClient, media_status};
use crate::codes::{
    FORMAT_MISMATCH, NOT_FOUND, UNAVAILABLE_PREVIEW_ONLY, UNAVAILABLE_REMOVED, UPSTREAM_BODY,
    UPSTREAM_SHORT_BODY, UPSTREAM_SIZE_UNKNOWN,
};
use crate::model::Native;
use crate::wire::stream_url;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read as _;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{DataWriter, PluginError, ResponseOutcome};

const CHUNK: usize = 64 * 1024;
const DEFAULT_TTL_MS: u64 = 10 * 60 * 1000;
const MAX_TTL_MS: u64 = 6 * 3600 * 1000;
const CACHE_CAP: usize = 512;
pub(crate) const VARIANT: &str = "mp3-128";

#[derive(Clone)]
struct Resolved {
    url: String,
    duration_ms: Option<u64>,
    size: Option<u64>,
    expires_at_ms: u64,
    stored_at_ms: u64,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field("url", &"[REDACTED]")
            .field("duration_ms", &self.duration_ms)
            .field("size", &self.size)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `ts=<unix seconds>` when it lands inside a sane window, else a short TTL.
fn url_expiry_ms(url: &str, now: u64) -> u64 {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "ts")
                .and_then(|(_, v)| v.parse::<u64>().ok())
        })
        .map(|s| s.saturating_mul(1000))
        .filter(|ms| *ms > now + 60_000 && *ms <= now + MAX_TTL_MS)
        .unwrap_or(now + DEFAULT_TTL_MS)
}

fn closed(code: &str, msg: &str) -> PluginError {
    PluginError::new(code, msg, false).with_status(409)
}

fn track_native(params: &Value) -> Result<Native, PluginError> {
    match native_param(params)? {
        n @ (Native::Track(..) | Native::AlbumTrack(..)) => Ok(n),
        _ => Err(PluginError::invalid_request("not a track id")),
    }
}

fn check_variant(v: Option<&str>) -> Result<(), PluginError> {
    match v {
        Some(x) if x != VARIANT => Err(closed(
            FORMAT_MISMATCH,
            &format!("variant `{x}` is not offered"),
        )),
        _ => Ok(()),
    }
}

pub(crate) struct Streamer {
    pub(crate) proxied: bool,
    cache: Mutex<HashMap<String, Resolved>>,
}

impl Streamer {
    pub(crate) fn new(proxied: bool) -> Self {
        Self {
            proxied,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn resolve(&self, c: &BcClient, native: &Native, probe: bool) -> Result<Resolved, PluginError> {
        let r = match release(c, native) {
            Err(e) if e.code == NOT_FOUND => {
                return Err(closed(UNAVAILABLE_REMOVED, "track page is gone"));
            }
            other => other?,
        };
        let t = r
            .find_track()
            .ok_or_else(|| closed(UNAVAILABLE_REMOVED, "track is no longer on this release"))?;
        let url = stream_url(t)
            .ok_or_else(|| {
                closed(
                    UNAVAILABLE_PREVIEW_ONLY,
                    "the artist has not enabled streaming for this track",
                )
            })?
            .to_owned();
        let size = if probe { c.probe_size(&url)? } else { None };
        let now = now_ms();
        let res = Resolved {
            duration_ms: t
                .get("duration")
                .and_then(Value::as_f64)
                .and_then(|d| crate::model::whole(d * 1000.0)),
            size,
            expires_at_ms: url_expiry_ms(&url, now),
            stored_at_ms: now,
            url,
        };
        self.remember(native.encode(), res.clone(), now);
        Ok(res)
    }

    fn remember(&self, key: String, res: Resolved, now: u64) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        crate::cap::make_room(
            &mut cache,
            &key,
            CACHE_CAP,
            |v| v.expires_at_ms <= now,
            |v| v.stored_at_ms,
        );
        cache.insert(key, res);
    }

    fn cached(&self, key: &str) -> Option<Resolved> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .get(key)
            .filter(|r| r.expires_at_ms > now_ms() + 60_000 && r.size.is_some())
            .cloned()
    }

    pub(crate) fn locate(&self, c: &BcClient, params: &Value) -> Result<Value, PluginError> {
        let native = track_native(params)?;
        check_variant(params.get("variant").and_then(Value::as_str))?;
        let r = self.resolve(c, &native, self.proxied)?;
        let facts = json!({
            "format": VARIANT, "variant": VARIANT, "mime": "audio/mpeg", "container": "mp3", "codec": "mp3",
            "bitrate_kbps": 128, "lossless": false, "channels": 2, "duration_ms": r.duration_ms, "size": r.size,
        });
        let mut m = facts.as_object().cloned().unwrap_or_default();
        m.retain(|_, v| !v.is_null());
        if self.proxied {
            if r.size.is_none() {
                return Err(PluginError::new(
                    UPSTREAM_SIZE_UNKNOWN,
                    "stream size unknown",
                    true,
                ));
            }
            return Ok(json!({ "proxied": m }));
        }
        m.insert("url".into(), json!(r.url));
        m.insert("headers".into(), json!({}));
        m.insert("expires_at_ms".into(), json!(r.expires_at_ms));
        Ok(json!({ "http": m }))
    }

    pub(crate) fn read(
        &self,
        c: &BcClient,
        params: &Value,
    ) -> Result<ResponseOutcome, PluginError> {
        let native = track_native(params)?;
        check_variant(params.get("format").and_then(Value::as_str))?;
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let mut r = match self.cached(&native.encode()) {
            Some(r) => r,
            None => self.resolve(c, &native, true)?,
        };
        let size = r
            .size
            .ok_or_else(|| PluginError::new(UPSTREAM_SIZE_UNKNOWN, "stream size unknown", true))?;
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
        let mut resp = c.get_range(&r.url, offset, end)?;
        if matches!(resp.status().as_u16(), 401 | 403 | 410) {
            let fresh = self.resolve(c, &native, true)?;
            if fresh.size != r.size {
                return Err(closed(FORMAT_MISMATCH, "stream changed size on refresh"));
            }
            r = fresh;
            resp = c.get_range(&r.url, offset, end)?;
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
}

fn pump(
    resp: ureq::http::Response<ureq::Body>,
    skip: u64,
    len: u64,
    mut writer: DataWriter,
) -> Result<(), PluginError> {
    let body_err = |_: &std::io::Error| {
        PluginError::new(UPSTREAM_BODY, "media read failed", true).with_status(502)
    };
    let short =
        || PluginError::new(UPSTREAM_SHORT_BODY, "media body ended early", true).with_status(502);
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
    fn expiry_window_and_variant_pin() {
        let now = 1_700_000_000_000;
        let inside = format!(
            "https://t4.bcbits.com/stream/x/mp3-128/1?p=0&ts={}&t=y",
            now / 1000 + 3600
        );
        assert_eq!(url_expiry_ms(&inside, now), now + 3_600_000);
        assert_eq!(
            url_expiry_ms("https://t4.bcbits.com/s?ts=1", now),
            now + DEFAULT_TTL_MS
        );
        assert!(check_variant(Some("mp3-128")).is_ok());
        assert_eq!(
            check_variant(Some("flac")).map_err(|e| e.code),
            Err("format.mismatch".to_owned())
        );
    }

    #[test]
    fn stream_cache_is_capped() {
        let s = Streamer::new(true);
        let now = 1_700_000_000_000;
        let entry = |i: u64, expires: u64| Resolved {
            url: format!("https://t4.bcbits.com/stream/{i}"),
            duration_ms: None,
            size: Some(1),
            expires_at_ms: expires,
            stored_at_ms: i,
        };
        s.remember("stale".into(), entry(1000, now - 1), now);
        for i in 0..CACHE_CAP as u64 * 2 {
            s.remember(format!("t{i}"), entry(i, now + DEFAULT_TTL_MS), now);
        }
        let cache = s.cache.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(cache.len(), CACHE_CAP);
        assert!(!cache.contains_key("stale") && !cache.contains_key("t0"));
        assert!(cache.contains_key(&format!("t{}", CACHE_CAP as u64 * 2 - 1)));
        let shown = format!("{:?}", entry(1, now));
        assert!(shown.contains("[REDACTED]") && !shown.contains("bcbits"));
    }
}
