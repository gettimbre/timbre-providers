//! Signed `/get-file-info` resolution, short-lived per-track cache, codec ->
//! container mapping, and closed `unavailable.*` classification.

use crate::client::{YmHttpClient, decode_result, error_name};
use crate::codes;
use crate::crypto::{KEY_LEN, parse_hex_key};
use crate::sign::FileInfoQuery;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::PluginError;

pub(crate) const ALL_CODECS: [&str; 7] = [
    "flac",
    "flac-mp4",
    "aac-mp4",
    "he-aac-mp4",
    "aac",
    "he-aac",
    "mp3",
];
const CACHE_TTL: Duration = Duration::from_secs(240);
const CACHE_CAP: usize = 256;
pub(crate) const URL_TTL_MS: u64 = 300_000;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDownloadInfo {
    #[serde(default)]
    quality: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate: u32,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireFileInfo {
    download_info: WireDownloadInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodecSpec {
    pub(crate) codec_id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) mime: &'static str,
    pub(crate) container: &'static str,
    pub(crate) codec: &'static str,
}

pub(crate) fn codec_spec(codec: &str) -> Option<CodecSpec> {
    let (codec_id, label, mime, container, family) = match codec {
        "flac" => ("flac", "flac", "audio/flac", "flac", "flac"),
        "flac-mp4" => ("flac-mp4", "flac_mp4", "audio/mp4", "mp4", "flac"),
        "aac-mp4" => ("aac-mp4", "aac_mp4", "audio/mp4", "mp4", "aac"),
        "he-aac-mp4" => ("he-aac-mp4", "he_aac_mp4", "audio/mp4", "mp4", "aac"),
        "aac" => ("aac", "aac", "audio/aac", "adts", "aac"),
        "he-aac" => ("he-aac", "he_aac", "audio/aac", "adts", "aac"),
        "mp3" => ("mp3", "mp3", "audio/mpeg", "mp3", "mp3"),
        _ => return None,
    };
    Some(CodecSpec {
        codec_id,
        label,
        mime,
        container,
        codec: family,
    })
}

#[derive(Clone)]
pub(crate) enum Transport {
    Raw,
    Encraw([u8; KEY_LEN]),
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raw => f.write_str("Raw"),
            Self::Encraw(_) => f.write_str("Encraw([REDACTED])"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Resolved {
    pub(crate) url: String,
    pub(crate) spec: CodecSpec,
    pub(crate) bitrate_kbps: Option<u32>,
    pub(crate) lossless: bool,
    pub(crate) transport: Transport,
    pub(crate) size: Option<u64>,
}

impl fmt::Debug for Resolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolved")
            .field("url", &"[REDACTED]")
            .field("spec", &self.spec)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("lossless", &self.lossless)
            .field("transport", &self.transport)
            .field("size", &self.size)
            .finish()
    }
}

impl Resolved {
    pub(crate) fn format_id(&self) -> String {
        match self.bitrate_kbps {
            _ if self.lossless => format!("{}_lossless", self.spec.label),
            Some(kbps) => format!("{}_{kbps}", self.spec.label),
            None => self.spec.label.to_owned(),
        }
    }
}

/// `(account id, track id, variant pin)`; the account id is `""` when unlinked.
type CacheKey = (String, String, String);
type Cache = HashMap<CacheKey, (Instant, Resolved)>;

pub(crate) struct FileInfoResolver {
    quality: String,
    transport: String,
    cache: Mutex<Cache>,
}

impl FileInfoResolver {
    pub(crate) fn from_env() -> Self {
        let quality = match std::env::var("TIMBRE_YM_QUALITY").as_deref().map(str::trim) {
            Ok(q @ ("lossless" | "hq" | "nq")) => q.to_owned(),
            _ => "lossless".to_owned(),
        };
        let transport = match std::env::var("TIMBRE_YM_TRANSPORT")
            .as_deref()
            .map(str::trim)
        {
            Ok("raw") => "raw".to_owned(),
            _ => "encraw".to_owned(),
        };
        Self {
            quality,
            transport,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn invalidate(&self, account: &str, track_id: &str) {
        self.lock()
            .retain(|(acct, id, _), _| acct != account || id != track_id);
    }

    /// Cached resolution keyed by `(account, track, variant pin)`: the signed URL
    /// and the encraw key are entitlement-bound. `need_size` probes the media
    /// object once so `proxied` locators can advertise an exact length.
    pub(crate) fn resolve(
        &self,
        client: &YmHttpClient,
        account: &str,
        track_id: &str,
        pin: Option<&str>,
        token: Option<&str>,
        need_size: bool,
    ) -> Result<Resolved, PluginError> {
        let key = |pin: &str| (account.to_owned(), track_id.to_owned(), pin.to_owned());
        let cache_key = key(pin.unwrap_or(""));
        let unpinned = key("");
        let fresh = |hit: &Resolved| pin.is_none_or(|p| hit.spec.codec_id == p);
        for key in [&cache_key, &unpinned] {
            if let Some((at, hit)) = self.lock().get(key)
                && at.elapsed() < CACHE_TTL
                && (hit.size.is_some() || !need_size)
                && fresh(hit)
            {
                return Ok(hit.clone());
            }
        }
        let mut resolved = self.fetch(client, track_id, pin, token)?;
        if need_size {
            resolved.size = client.probe_size(&resolved.url)?;
        }
        insert_capped(
            &mut self.lock(),
            cache_key,
            resolved.clone(),
            CACHE_CAP,
            CACHE_TTL,
        );
        Ok(resolved)
    }

    fn fetch(
        &self,
        client: &YmHttpClient,
        track_id: &str,
        pin: Option<&str>,
        token: Option<&str>,
    ) -> Result<Resolved, PluginError> {
        let key = client
            .sign_key()
            .ok_or_else(|| PluginError::config_missing("TIMBRE_YM_SIGN_KEY"))?;
        let codecs: Vec<&str> = match pin {
            Some(p) => vec![codec_spec(p).map(|s| s.codec_id).ok_or_else(|| {
                PluginError::new(
                    codes::FORMAT_MISMATCH,
                    format!("unknown variant `{p}`"),
                    false,
                )
                .with_status(409)
            })?],
            None => ALL_CODECS.to_vec(),
        };
        let query = FileInfoQuery {
            ts: now_secs(),
            track_id,
            quality: &self.quality,
            codecs: &codecs,
            transport: &self.transport,
        };
        let sign = query
            .sign(key)
            .ok_or_else(|| PluginError::internal("invalid signing key"))?;
        let pairs = query.query_pairs(&sign);
        let params: Vec<(&str, String)> = pairs.iter().map(|(k, v)| (*k, v.clone())).collect();
        let raw = client.get_raw("/get-file-info", &params, token)?;
        if !(200..300).contains(&raw.status) {
            return Err(classify_file_info_error(raw.status, &raw.body));
        }
        let info: WireFileInfo = decode_result(raw.status, &raw.body)?;
        into_resolved(info.download_info, pin)
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// At `cap`, expired entries go first, then the oldest.
fn insert_capped<K: Eq + Hash + Clone, V>(
    map: &mut HashMap<K, (Instant, V)>,
    key: K,
    value: V,
    cap: usize,
    ttl: Duration,
) {
    if map.len() >= cap && !map.contains_key(&key) {
        map.retain(|_, (at, _)| at.elapsed() < ttl);
        while map.len() >= cap {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
    }
    map.insert(key, (Instant::now(), value));
}

fn into_resolved(info: WireDownloadInfo, pin: Option<&str>) -> Result<Resolved, PluginError> {
    if info.quality == "preview" {
        return Err(preview_only());
    }
    let spec = codec_spec(&info.codec).ok_or_else(|| {
        PluginError::new(
            codes::UNAVAILABLE_REMOVED,
            format!("unsupported codec `{}`", info.codec),
            false,
        )
        .with_status(409)
    })?;
    if let Some(p) = pin
        && p != spec.codec_id
    {
        return Err(PluginError::new(
            codes::FORMAT_MISMATCH,
            format!("pinned variant `{p}` gone"),
            false,
        )
        .with_status(409));
    }
    let url = info
        .url
        .filter(|u| !u.is_empty())
        .or_else(|| info.urls.into_iter().find(|u| !u.is_empty()))
        .ok_or_else(|| {
            PluginError::new(
                codes::UPSTREAM_EMPTY_MEDIA_URL,
                "no media URL returned",
                true,
            )
            .with_status(502)
        })?;
    let transport = match info.transport.as_str() {
        "raw" => Transport::Raw,
        "encraw" => {
            Transport::Encraw(info.key.as_deref().and_then(parse_hex_key).ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_BAD_KEY,
                    "missing or malformed encraw key",
                    true,
                )
                .with_status(502)
            })?)
        }
        other => {
            return Err(PluginError::new(
                codes::UPSTREAM_TRANSPORT_UNSUPPORTED,
                format!("unsupported transport `{other}`"),
                false,
            )
            .with_status(502));
        }
    };
    Ok(Resolved {
        url,
        spec,
        bitrate_kbps: (info.bitrate > 0).then_some(info.bitrate),
        lossless: info.quality == "lossless" || spec.codec == "flac",
        transport,
        size: None,
    })
}

fn preview_only() -> PluginError {
    PluginError::new(
        codes::UNAVAILABLE_PREVIEW_ONLY,
        "full track needs an active Yandex Plus subscription on the linked account",
        false,
    )
    .with_status(409)
}

pub(crate) fn geo_blocked() -> PluginError {
    PluginError::new(
        codes::UNAVAILABLE_GEO,
        "track is unavailable from this egress region (set TIMBRE_PROXY_URL to a CIS exit)",
        false,
    )
    .with_status(451)
}

pub(crate) fn removed(msg: &str) -> PluginError {
    PluginError::new(codes::UNAVAILABLE_REMOVED, msg.to_owned(), false).with_status(409)
}

pub(crate) fn classify_file_info_error(status: u16, body: &str) -> PluginError {
    let name = error_name(body).unwrap_or_default().to_ascii_lowercase();
    if status == 451 || name.contains("region") || name.contains("geo") {
        return geo_blocked();
    }
    if name.contains("sign") {
        return PluginError::new(
            codes::UPSTREAM_SIGN_REJECTED,
            "get-file-info signature rejected; check TIMBRE_YM_SIGN_KEY / TIMBRE_YM_CLIENT",
            false,
        )
        .with_status(502);
    }
    if name.contains("subscription") || name.contains("preview") || name.contains("not-allowed") {
        return preview_only();
    }
    if status == 404 || name.contains("not-found") || name.contains("no-rights") {
        return removed("track has no downloadable files");
    }
    match decode_result::<serde_json::Value>(status, body) {
        Err(err) => err,
        Ok(_) => PluginError::internal("unexpected file-info status"),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(json: &str) -> Result<WireDownloadInfo, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn encraw_flac_resolves_with_key_and_lossless_format() -> Result<(), String> {
        let wire = info(
            r#"{"quality":"lossless","codec":"flac","bitrate":0,"transport":"encraw",
                "urls":["https://strm.example/a"],"key":"30313233343536373839616263646566"}"#,
        )
        .map_err(|e| e.to_string())?;
        let r = into_resolved(wire, None).map_err(|e| e.to_string())?;
        assert_eq!(r.format_id(), "flac_lossless");
        assert_eq!(r.spec.container, "flac");
        assert!(matches!(r.transport, Transport::Encraw(k) if &k == b"0123456789abcdef"));
        let shown = format!("{r:?}");
        assert!(!shown.contains("strm.example"), "{shown}");
        assert!(
            !shown.contains("48, 49, 50") && !shown.contains("0123"),
            "{shown}"
        );
        assert!(shown.contains("[REDACTED]"));
        Ok(())
    }

    #[test]
    fn raw_mp3_pin_mismatch_preview_and_bad_key() -> Result<(), String> {
        let mp3 =
            r#"{"quality":"hq","codec":"mp3","bitrate":320,"transport":"raw","url":"https://x/a"}"#;
        let r = into_resolved(info(mp3).map_err(|e| e.to_string())?, Some("mp3"))
            .map_err(|e| e.to_string())?;
        assert_eq!(r.format_id(), "mp3_320");
        assert!(matches!(r.transport, Transport::Raw));
        let mismatch = into_resolved(info(mp3).map_err(|e| e.to_string())?, Some("flac"));
        assert_eq!(
            mismatch.err().map(|e| e.code),
            Some("format.mismatch".into())
        );
        let preview = r#"{"quality":"preview","codec":"mp3","transport":"raw","url":"https://x"}"#;
        let p = into_resolved(info(preview).map_err(|e| e.to_string())?, None);
        assert_eq!(
            p.err().map(|e| e.code),
            Some("unavailable.preview_only".into())
        );
        let bad = r#"{"quality":"lossless","codec":"flac","transport":"encraw","url":"https://x","key":"zz"}"#;
        let b = into_resolved(info(bad).map_err(|e| e.to_string())?, None);
        assert_eq!(b.err().map(|e| e.code), Some("upstream.bad_key".into()));
        Ok(())
    }

    #[test]
    fn capped_cache_drops_expired_then_oldest() {
        let mut map: HashMap<u32, (Instant, u32)> = HashMap::new();
        let ttl = Duration::from_secs(60);
        for i in 0..4 {
            insert_capped(&mut map, i, i, 4, ttl);
            std::thread::sleep(Duration::from_millis(2));
        }
        insert_capped(&mut map, 4, 4, 4, ttl);
        assert_eq!(map.len(), 4);
        assert!(!map.contains_key(&0));
        insert_capped(&mut map, 2, 22, 4, ttl);
        assert_eq!(map.len(), 4);
        assert_eq!(map.get(&2).map(|(_, v)| *v), Some(22));

        let mut stale: HashMap<u32, (Instant, u32)> = HashMap::new();
        for i in 0..4 {
            insert_capped(&mut stale, i, i, 4, Duration::ZERO);
        }
        insert_capped(&mut stale, 9, 9, 4, Duration::ZERO);
        assert_eq!(stale.len(), 1);
        for i in 0..300 {
            insert_capped(&mut map, 100 + i, i, CACHE_CAP, ttl);
        }
        assert!(map.len() <= CACHE_CAP);
    }

    #[test]
    fn file_info_error_classification() {
        let code = |s, b| classify_file_info_error(s, b).code;
        assert_eq!(code(451, "{}"), "unavailable.geo");
        assert_eq!(
            code(403, r#"{"error":{"name":"unavailable-in-region"}}"#),
            "unavailable.geo"
        );
        assert_eq!(
            code(403, r#"{"error":{"name":"bad-sign"}}"#),
            "upstream.sign_rejected"
        );
        assert_eq!(
            code(403, r#"{"error":{"name":"no-subscription"}}"#),
            "unavailable.preview_only"
        );
        assert_eq!(code(404, "{}"), "unavailable.removed");
        assert_eq!(code(401, "{}"), "auth.unauthorized");
        assert_eq!(code(429, "{}"), "upstream.rate_limited");
    }
}
