//! `locate` and `read`: signed `track/getFileUrl` per format tier (27 FLAC
//! 24/192, 7 FLAC 24/96, 6 FLAC 16/44.1, 5 MP3 320), honest stream facts
//! from the response, `http` locators pinned by format id, or `proxied`
//! bytes when the stream URL is bound to the plugin's egress.

use crate::client::{QobuzClient, file_url_sig, media_status};
use crate::codes;
use crate::model::{
    LADDER, MP3, Native, Tier, float, khz_to_hz, num, target, text, tier_by_id, tier_by_label,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read as _;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{DataWriter, PluginError, ResponseOutcome};

const CHUNK: usize = 64 * 1024;
const DEFAULT_TTL_MS: u64 = 30 * 60 * 1000;
const CACHE_CAP: usize = 256;
const FRESH_MARGIN_MS: u64 = 60_000;

#[derive(Clone)]
struct Resolved {
    url: String,
    tier: Tier,
    bit_depth: Option<u64>,
    sample_rate: Option<u32>,
    mime: String,
    duration_ms: Option<u64>,
    size: Option<u64>,
    expires_at_ms: u64,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field("url", &"[REDACTED]")
            .field("tier", &self.tier.label)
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

/// Qobuz CDN URLs carry `etsp=<unix seconds>`.
fn url_expiry_ms(url: &str) -> Option<u64> {
    let parsed = url::Url::parse(url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == "etsp")
        .and_then(|(_, v)| v.parse::<u64>().ok())
        .map(|s| s.saturating_mul(1000))
}

fn closed(code: &str, msg: &str, status: u16) -> PluginError {
    PluginError::new(code, msg, false).with_status(status)
}

/// Restriction codes and `sample: true` map to the closed `unavailable.*` set.
fn check_playable(resp: &Value, has_token: bool) -> Result<(), PluginError> {
    let codes: Vec<String> = resp
        .get("restrictions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("code").and_then(Value::as_str))
        .map(str::to_ascii_lowercase)
        .collect();
    if codes
        .iter()
        .any(|c| c.contains("country") || c.contains("geo") || c.contains("region"))
    {
        return Err(closed(
            codes::UNAVAILABLE_GEO,
            "Qobuz does not offer this track in your region",
            451,
        ));
    }
    if codes
        .iter()
        .any(|c| c.contains("rightholders") || c.contains("removed") || c.contains("notavailable"))
    {
        return Err(closed(
            codes::UNAVAILABLE_REMOVED,
            "the rights holder withdrew this track",
            409,
        ));
    }
    let sample = resp.get("sample").and_then(Value::as_bool).unwrap_or(false);
    if sample && !has_token {
        return Err(closed(
            codes::AUTH_REQUIRED,
            "link a Qobuz account to stream full tracks",
            401,
        ));
    }
    if sample {
        return Err(closed(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "only a 30 s sample is offered for this account",
            409,
        ));
    }
    if text(resp, "/url").is_none() {
        return Err(closed(
            codes::UNAVAILABLE_REMOVED,
            "Qobuz returned no stream for this track",
            409,
        ));
    }
    Ok(())
}

fn track_of(params: &Value) -> Result<String, PluginError> {
    match target(params, None)? {
        Native::Track(id) => Ok(id),
        _ => Err(PluginError::invalid_request("locate needs a track id")),
    }
}

/// Best tier the host accepts: codec / container match and bitrate cap.
fn wanted_tier(params: &Value) -> Tier {
    let prefs: Vec<&Value> = params
        .get("accept")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let ok = |t: &Tier| {
        prefs.is_empty()
            || prefs.iter().any(|p| {
                let codec = p.get("codec").and_then(Value::as_str).unwrap_or("");
                let container = p.get("container").and_then(Value::as_str).unwrap_or("");
                let name = if t.lossless { "flac" } else { "mp3" };
                let matches =
                    codec.is_empty() && container.is_empty() || codec == name || container == name;
                let cap = p.get("max_bitrate_kbps").and_then(Value::as_u64);
                matches && cap.is_none_or(|c| u64::from(t.nominal_kbps) <= c)
            })
    };
    LADDER.iter().copied().find(ok).unwrap_or(MP3)
}

/// Signed URLs are entitlement-bound, so entries are keyed by account id.
#[derive(Default)]
struct UrlCache {
    map: HashMap<String, (u64, Resolved)>,
    seq: u64,
}

fn cache_key(account: &str, id: &str, label: &str) -> String {
    format!("{account}|{id}|{label}")
}

impl UrlCache {
    fn get(&self, key: &str, now: u64) -> Option<Resolved> {
        self.map
            .get(key)
            .filter(|(_, r)| r.expires_at_ms > now + FRESH_MARGIN_MS)
            .map(|(_, r)| r.clone())
    }

    fn insert(&mut self, key: String, r: Resolved, now: u64) {
        if !self.map.contains_key(&key) && self.map.len() >= CACHE_CAP {
            self.map
                .retain(|_, (_, v)| v.expires_at_ms > now + FRESH_MARGIN_MS);
            if self.map.len() >= CACHE_CAP
                && let Some(oldest) = self
                    .map
                    .iter()
                    .min_by_key(|(_, (seq, _))| *seq)
                    .map(|(k, _)| k.clone())
            {
                self.map.remove(&oldest);
            }
        }
        self.seq += 1;
        self.map.insert(key, (self.seq, r));
    }
}

pub(crate) struct Streamer {
    pub(crate) proxied: bool,
    cache: Mutex<UrlCache>,
}

impl Streamer {
    pub(crate) fn new(proxied: bool) -> Self {
        Self {
            proxied,
            cache: Mutex::new(UrlCache::default()),
        }
    }

    fn resolve(
        &self,
        c: &QobuzClient,
        account: &str,
        token: Option<&str>,
        id: &str,
        tier: Tier,
        exact: bool,
    ) -> Result<Resolved, PluginError> {
        let secret = c.app_secret()?;
        let ts = (now_ms() / 1000).to_string();
        let sig = file_url_sig(id, tier.id, &ts, secret);
        let resp = c.get(
            "track/getFileUrl",
            &[
                ("track_id", id.to_owned()),
                ("format_id", tier.id.to_string()),
                ("intent", "stream".into()),
                ("request_ts", ts),
                ("request_sig", sig),
            ],
            token,
        )?;
        check_playable(&resp, token.is_some())?;
        let got = num(&resp, "/format_id")
            .and_then(|f| u32::try_from(f).ok())
            .and_then(tier_by_id)
            .unwrap_or(tier);
        if exact && got.id != tier.id {
            return Err(closed(
                codes::FORMAT_MISMATCH,
                &format!("format {} is no longer offered", tier.id),
                409,
            ));
        }
        let url = text(&resp, "/url").unwrap_or_default().to_owned();
        let size = if self.proxied || num(&resp, "/size").is_none() {
            c.probe_size(&url)?
        } else {
            num(&resp, "/size")
        };
        let r = Resolved {
            tier: got,
            bit_depth: num(&resp, "/bit_depth").filter(|_| got.lossless),
            sample_rate: float(&resp, "/sampling_rate").and_then(khz_to_hz),
            mime: text(&resp, "/mime_type")
                .unwrap_or(if got.lossless {
                    "audio/flac"
                } else {
                    "audio/mpeg"
                })
                .to_owned(),
            duration_ms: num(&resp, "/duration").map(|s| s * 1000),
            size,
            expires_at_ms: url_expiry_ms(&url).unwrap_or_else(|| now_ms() + DEFAULT_TTL_MS),
            url,
        };
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(cache_key(account, id, got.label), r.clone(), now_ms());
        Ok(r)
    }

    pub(crate) fn locate(
        &self,
        c: &QobuzClient,
        account: &str,
        token: Option<&str>,
        params: &Value,
    ) -> Result<Value, PluginError> {
        let id = track_of(params)?;
        let pin = params.get("variant").and_then(Value::as_str);
        let r = match pin {
            Some(p) => {
                let tier = tier_by_label(p).ok_or_else(|| {
                    closed(
                        codes::FORMAT_MISMATCH,
                        &format!("unknown variant `{p}`"),
                        409,
                    )
                })?;
                self.resolve(c, account, token, &id, tier, true)?
            }
            None => self.resolve(c, account, token, &id, wanted_tier(params), false)?,
        };
        let codec = if r.tier.lossless { "flac" } else { "mp3" };
        let kbps = match (r.size, r.duration_ms) {
            (Some(s), Some(d)) if d > 0 => Some(s.saturating_mul(8) / d),
            _ => None,
        };
        let facts = json!({
            "format": r.tier.label, "mime": r.mime, "container": codec, "codec": codec,
            "bitrate_kbps": kbps.unwrap_or(u64::from(r.tier.nominal_kbps)),
            "sample_rate": r.sample_rate, "channels": 2, "bit_depth": r.bit_depth,
            "duration_ms": r.duration_ms, "size": r.size,
        });
        let mut m = facts.as_object().cloned().unwrap_or_default();
        m.retain(|_, v| !v.is_null());
        if self.proxied {
            if r.size.is_none() {
                return Err(PluginError::new(
                    codes::UPSTREAM_SIZE_UNKNOWN,
                    "stream size unknown",
                    true,
                ));
            }
            return Ok(json!({ "proxied": m }));
        }
        m.insert("url".into(), json!(r.url));
        m.insert("headers".into(), json!({}));
        m.insert("variant".into(), json!(r.tier.id.to_string()));
        m.insert("expires_at_ms".into(), json!(r.expires_at_ms));
        Ok(json!({ "http": m }))
    }

    fn cached(&self, account: &str, id: &str, label: &str) -> Option<Resolved> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&cache_key(account, id, label), now_ms())
    }

    pub(crate) fn read(
        &self,
        c: &QobuzClient,
        account: &str,
        token: Option<&str>,
        params: &Value,
    ) -> Result<ResponseOutcome, PluginError> {
        let id = track_of(params)?;
        let want = params.get("format").and_then(Value::as_str);
        let tier = match want {
            Some(f) => tier_by_label(f).ok_or_else(|| {
                closed(
                    codes::FORMAT_MISMATCH,
                    &format!("unknown format `{f}`"),
                    409,
                )
            })?,
            None => wanted_tier(params),
        };
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let mut r = match self.cached(account, &id, tier.label) {
            Some(r) => r,
            None => self.resolve(c, account, token, &id, tier, want.is_some())?,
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
        let mut resp = c.get_range(&r.url, offset, end)?;
        if matches!(resp.status().as_u16(), 401 | 403 | 410) {
            let fresh = self.resolve(c, account, token, &id, r.tier, true)?;
            if fresh.size != r.size {
                return Err(closed(
                    codes::FORMAT_MISMATCH,
                    "stream changed size on refresh",
                    409,
                ));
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
    let body_err =
        || PluginError::new(codes::UPSTREAM_BODY, "media read failed", true).with_status(502);
    let short = || {
        PluginError::new(codes::UPSTREAM_SHORT_BODY, "media body ended early", true)
            .with_status(502)
    };
    let mut reader = resp.into_body().into_reader();
    if skip > 0
        && std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink())
            .map_err(|_| body_err())?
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
        let n = reader.read(slot).map_err(|_| body_err())?;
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
    fn tiers_restrictions_and_expiry() {
        assert_eq!(wanted_tier(&json!({})).id, 27);
        let cd = json!({ "accept": [{ "codec": "flac", "max_bitrate_kbps": 2000 }] });
        assert_eq!(wanted_tier(&cd).id, 6);
        assert_eq!(
            wanted_tier(&json!({ "accept": [{ "codec": "mp3" }] })).id,
            5
        );
        let geo = json!({ "restrictions": [{ "code": "TrackUnavailableInThisCountry" }] });
        assert_eq!(
            check_playable(&geo, true).err().map(|e| e.status),
            Some(451)
        );
        let sample = json!({ "sample": true, "url": "https://x.invalid" });
        assert_eq!(
            check_playable(&sample, true).err().map(|e| e.code),
            Some("unavailable.preview_only".into())
        );
        assert_eq!(
            check_playable(&sample, false).err().map(|e| e.status),
            Some(401)
        );
        assert_eq!(
            url_expiry_ms("https://cdn.invalid/f?etsp=1700000000"),
            Some(1_700_000_000_000)
        );
    }

    fn resolved(url: &str, expires_at_ms: u64) -> Resolved {
        Resolved {
            url: url.to_owned(),
            tier: MP3,
            bit_depth: None,
            sample_rate: None,
            mime: "audio/mpeg".into(),
            duration_ms: None,
            size: Some(1),
            expires_at_ms,
        }
    }

    #[test]
    fn resolved_debug_hides_the_signed_url() {
        let shown = format!("{:?}", resolved("https://cdn.invalid/f?hmac=sig-value", 1));
        assert!(!shown.contains("sig-value"), "{shown}");
    }

    #[test]
    fn url_cache_is_per_account() {
        let mut cache = UrlCache::default();
        let far = 10 * FRESH_MARGIN_MS;
        cache.insert(
            cache_key("a", "1", "mp3_320"),
            resolved("https://a", far),
            0,
        );
        assert!(cache.get(&cache_key("a", "1", "mp3_320"), 0).is_some());
        assert!(cache.get(&cache_key("b", "1", "mp3_320"), 0).is_none());
        assert!(cache.get(&cache_key("", "1", "mp3_320"), 0).is_none());
    }

    #[test]
    fn url_cache_is_capped_expired_first_then_oldest() {
        let mut cache = UrlCache::default();
        let far = 10 * FRESH_MARGIN_MS;
        cache.insert("stale".into(), resolved("https://s", 1), 0);
        for i in 1..CACHE_CAP {
            cache.insert(format!("k{i}"), resolved("https://k", far), 0);
        }
        assert_eq!(cache.map.len(), CACHE_CAP);
        cache.insert("new1".into(), resolved("https://n", far), 0);
        assert_eq!(cache.map.len(), CACHE_CAP);
        assert!(!cache.map.contains_key("stale"));
        assert!(cache.map.contains_key("k1"));
        cache.insert("new2".into(), resolved("https://n", far), 0);
        assert_eq!(cache.map.len(), CACHE_CAP);
        assert!(!cache.map.contains_key("k1"));
        assert!(cache.map.contains_key("new1"));
        for i in 0..CACHE_CAP * 4 {
            cache.insert(format!("burst{i}"), resolved("https://b", far), 0);
        }
        assert_eq!(cache.map.len(), CACHE_CAP);
    }
}
