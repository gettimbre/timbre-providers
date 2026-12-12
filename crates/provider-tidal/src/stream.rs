//! `locate` and `read`: `playbackinfo` per quality tier, honest stream facts,
//! `http` locators for one direct file, and `proxied` bytes over the file or
//! over the concatenated DASH init + media segments.

use crate::api::Api;
use crate::capped;
use crate::client::{media_status, range};
use crate::codes;
use crate::manifest::{self, Media};
use crate::model::{LADDER, LOW, Native, Tier, num, target, text, tier_by_api, tier_by_label};
use crate::pump::{plan, pump};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use timbre_provider_sdk::{DataWriter, PluginError, ResponseOutcome};

const URL_TTL_MS: u64 = 20 * 60 * 1000;

#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    tier: Tier,
    pub(crate) parts: Vec<(String, Option<u64>)>,
    segmented: bool,
    codec: String,
    container: String,
    mime: String,
    bit_depth: Option<u64>,
    sample_rate: Option<u64>,
    duration_ms: Option<u64>,
    expires_at_ms: u64,
}

impl Resolved {
    pub(crate) fn size(&self) -> Option<u64> {
        self.parts.iter().map(|(_, s)| *s).sum()
    }
}

fn closed(code: &str, msg: &str, status: u16) -> PluginError {
    PluginError::new(code, msg, false).with_status(status)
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
                let names: &[&str] = if t.lossless {
                    &["flac"]
                } else {
                    &["aac", "mp4", "m4a"]
                };
                let matches = codec.is_empty() && container.is_empty()
                    || names.contains(&codec)
                    || names.contains(&container);
                let cap = p.get("max_bitrate_kbps").and_then(Value::as_u64);
                matches && cap.is_none_or(|c| u64::from(t.nominal_kbps) <= c)
            })
    };
    LADDER.iter().copied().find(ok).unwrap_or(LOW)
}

fn playback_info(api: &Api<'_>, id: &str, tier: Tier) -> Result<Value, PluginError> {
    let q = [
        ("audioquality", tier.api.to_owned()),
        ("playbackmode", "STREAM".to_owned()),
        ("assetpresentation", "FULL".to_owned()),
    ];
    match api.get(&format!("/tracks/{id}/playbackinfo"), &q) {
        Err(e) if e.status == 404 => api.get(&format!("/tracks/{id}/playbackinfopostpaywall"), &q),
        other => other,
    }
}

/// `(account, track, tier label)`: signed URLs are bound to the account that asked.
type Key = (String, String, &'static str);

fn account_of<'a>(api: &'a Api<'_>) -> &'a str {
    api.acct.map_or("", |a| a.id.as_str())
}

pub(crate) struct Streamer {
    pub(crate) proxied: bool,
    cache: Mutex<HashMap<Key, Resolved>>,
}

impl Streamer {
    pub(crate) fn new(proxied: bool) -> Self {
        Self {
            proxied,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Key, Resolved>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remember(&self, acct: &str, id: &str, label: &'static str, r: &Resolved) {
        let now = crate::token::now_ms();
        capped::insert(
            &mut self.lock(),
            (acct.to_owned(), id.to_owned(), label),
            r.clone(),
            capped::CAP,
            |v| v.expires_at_ms <= now,
            |v| v.expires_at_ms,
        );
    }

    fn resolve(
        &self,
        api: &Api<'_>,
        id: &str,
        tier: Tier,
        exact: bool,
    ) -> Result<Resolved, PluginError> {
        let info = playback_info(api, id, tier)?;
        if text(&info, "/assetPresentation").is_some_and(|p| p.eq_ignore_ascii_case("PREVIEW")) {
            return Err(closed(
                codes::UNAVAILABLE_PREVIEW_ONLY,
                "TIDAL only offers a preview of this track to the account",
                409,
            ));
        }
        let got = text(&info, "/audioQuality")
            .and_then(tier_by_api)
            .unwrap_or(tier);
        if exact && got != tier {
            return Err(closed(
                codes::FORMAT_MISMATCH,
                &format!("quality {} is no longer offered", tier.label),
                409,
            ));
        }
        let mf = manifest::parse(
            text(&info, "/manifestMimeType").unwrap_or_default(),
            text(&info, "/manifest").unwrap_or_default(),
        )?;
        let api_client = api.client;
        let (parts, segmented) = match mf.media {
            Media::Single(url) => {
                let size = if self.proxied {
                    api_client.probe_size(&url)?
                } else {
                    None
                };
                (vec![(url, size)], false)
            }
            Media::Segmented(urls) => {
                let mut parts = Vec::with_capacity(urls.len());
                for u in urls {
                    let size = api_client.probe_size(&u)?;
                    parts.push((u, size));
                }
                (parts, true)
            }
        };
        let r = Resolved {
            tier: got,
            parts,
            segmented,
            bit_depth: num(&info, "/bitDepth").filter(|_| got.lossless),
            sample_rate: num(&info, "/sampleRate").or(mf.sample_rate.map(u64::from)),
            duration_ms: mf.duration_ms,
            codec: mf.codec,
            container: mf.container,
            mime: mf.mime,
            expires_at_ms: crate::token::now_ms() + URL_TTL_MS,
        };
        self.remember(account_of(api), id, got.label, &r);
        Ok(r)
    }

    pub(crate) fn locate(&self, api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
        let id = track_of(params)?;
        let r = match params.get("variant").and_then(Value::as_str) {
            Some(p) => {
                let tier = tier_by_label(p).ok_or_else(|| {
                    closed(
                        codes::FORMAT_MISMATCH,
                        &format!("unknown variant `{p}`"),
                        409,
                    )
                })?;
                self.resolve(api, &id, tier, true)?
            }
            None => self.resolve(api, &id, wanted_tier(params), false)?,
        };
        let size = r.size();
        let kbps = match (size, r.duration_ms) {
            (Some(s), Some(d)) if d > 0 => Some(s.saturating_mul(8) / d),
            _ => None,
        };
        let facts = json!({
            "format": r.tier.label, "mime": r.mime, "container": r.container, "codec": r.codec,
            "bitrate_kbps": kbps.unwrap_or(u64::from(r.tier.nominal_kbps)),
            "sample_rate": r.sample_rate, "channels": 2, "bit_depth": r.bit_depth,
            "duration_ms": r.duration_ms, "size": size,
        });
        let mut m = facts.as_object().cloned().unwrap_or_default();
        m.retain(|_, v| !v.is_null());
        if self.proxied || r.segmented {
            if size.is_none() {
                return Err(PluginError::new(
                    codes::UPSTREAM_SIZE_UNKNOWN,
                    "stream size unknown",
                    true,
                ));
            }
            return Ok(json!({ "proxied": m }));
        }
        let url = r.parts.first().map_or_else(String::new, |(u, _)| u.clone());
        m.insert("url".into(), json!(url));
        m.insert("headers".into(), json!({}));
        m.insert("variant".into(), json!(r.tier.label));
        m.insert("expires_at_ms".into(), json!(r.expires_at_ms));
        Ok(json!({ "http": m }))
    }

    fn cached(&self, acct: &str, id: &str, label: &'static str) -> Option<Resolved> {
        self.lock()
            .get(&(acct.to_owned(), id.to_owned(), label))
            .filter(|r| r.expires_at_ms > crate::token::now_ms() + 60_000)
            .filter(|r| r.parts.iter().all(|(_, s)| s.is_some()))
            .cloned()
    }

    fn sized(
        &self,
        api: &Api<'_>,
        id: &str,
        tier: Tier,
        exact: bool,
        reuse: bool,
    ) -> Result<Resolved, PluginError> {
        let acct = account_of(api);
        if reuse && let Some(r) = self.cached(acct, id, tier.label) {
            return Ok(r);
        }
        let mut r = self.resolve(api, id, tier, exact)?;
        for (url, size) in &mut r.parts {
            if size.is_none() {
                *size = api.client.probe_size(url)?;
            }
        }
        self.remember(acct, id, r.tier.label, &r);
        self.remember(acct, id, tier.label, &r);
        Ok(r)
    }

    pub(crate) fn read(
        &self,
        api: &Api<'_>,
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
        let mut r = self.sized(api, &id, tier, want.is_some(), true)?;
        let size = r.size().ok_or_else(|| {
            PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "stream size unknown", true)
        })?;
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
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
        let agent = api.client.media_agent();
        let mut ranges = plan(&r, offset, len);
        let (url, start, end) = ranges
            .first()
            .cloned()
            .ok_or_else(|| PluginError::internal("empty plan"))?;
        let mut first = range(&agent, &url, start, end)?;
        if matches!(first.status().as_u16(), 401 | 403 | 410) {
            let fresh = self.sized(api, &id, r.tier, true, false)?;
            if fresh.size() != r.size() {
                return Err(closed(
                    codes::FORMAT_MISMATCH,
                    "stream changed size on refresh",
                    409,
                ));
            }
            r = fresh;
            ranges = plan(&r, offset, len);
            let (url, start, end) = ranges
                .first()
                .cloned()
                .ok_or_else(|| PluginError::internal("empty plan"))?;
            first = range(&agent, &url, start, end)?;
        }
        Ok(ResponseOutcome::stream(None, move |mut writer| {
            let mut opened = Some(first);
            for (url, start, end) in ranges {
                let resp = match opened.take() {
                    Some(resp) => resp,
                    None => range(&agent, &url, start, end)?,
                };
                let skip = match resp.status().as_u16() {
                    206 => 0,
                    200 => start,
                    s => return Err(media_status(s)),
                };
                pump(resp, skip, end - start + 1, &mut writer)?;
            }
            writer.finish()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_and_plans() {
        assert_eq!(wanted_tier(&json!({})).label, "hi_res_lossless");
        let cd = json!({ "accept": [{ "codec": "flac", "max_bitrate_kbps": 2000 }] });
        assert_eq!(wanted_tier(&cd).label, "lossless");
        assert_eq!(
            wanted_tier(&json!({ "accept": [{ "codec": "aac" }] })).label,
            "high"
        );
        let r = Resolved {
            tier: LOW,
            parts: vec![
                ("a".into(), Some(10)),
                ("b".into(), Some(5)),
                ("c".into(), Some(7)),
            ],
            segmented: true,
            codec: "flac".into(),
            container: "mp4".into(),
            mime: "audio/mp4".into(),
            bit_depth: None,
            sample_rate: None,
            duration_ms: None,
            expires_at_ms: 0,
        };
        assert_eq!(r.size(), Some(22));
        assert_eq!(
            plan(&r, 8, 10),
            vec![("a".into(), 8, 9), ("b".into(), 0, 4), ("c".into(), 0, 2)]
        );
        assert_eq!(plan(&r, 0, 22).len(), 3);

        let s = Streamer::new(true);
        let fresh = Resolved {
            expires_at_ms: crate::token::now_ms() + URL_TTL_MS,
            ..r
        };
        s.remember("tidal-1", "2001", "low", &fresh);
        assert!(s.cached("tidal-1", "2001", "low").is_some());
        assert!(s.cached("tidal-2", "2001", "low").is_none());
        assert!(s.cached("", "2001", "low").is_none());
        for i in 0..capped::CAP + 50 {
            s.remember("tidal-1", &i.to_string(), "low", &fresh);
        }
        assert_eq!(s.lock().len(), capped::CAP);
    }
}
