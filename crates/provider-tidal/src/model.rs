//! Native ids (`t.`, `al.`, `ar.`, `pl.`), lenient JSON accessors, artwork
//! keys and the TIDAL audio quality ladder.

use serde_json::Value;
use timbre_provider_sdk::PluginError;

pub(crate) const PROVIDER_ID: &str = "tidal";
pub(crate) const FAVORITES: &str = "favorites";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Track(String),
    Album(String),
    Artist(String),
    Playlist(String),
    Mix(String),
    Favorites,
}

fn mix_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

fn uuid_like(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

impl Native {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("tidal~").unwrap_or(raw);
        let (kind, id) = raw.split_once('.')?;
        match kind {
            "t" if digits(id) => Some(Self::Track(id.to_owned())),
            "al" if digits(id) => Some(Self::Album(id.to_owned())),
            "ar" if digits(id) => Some(Self::Artist(id.to_owned())),
            "pl" if id == FAVORITES => Some(Self::Favorites),
            "pl" if uuid_like(id) => Some(Self::Playlist(id.to_ascii_lowercase())),
            "mix" if mix_id(id) => Some(Self::Mix(id.to_owned())),
            _ => None,
        }
    }
}

pub(crate) fn target(params: &Value, key: Option<&str>) -> Result<Native, PluginError> {
    let src = key.and_then(|k| params.get(k)).unwrap_or(params);
    let raw = ["native", "collection", "id"]
        .iter()
        .find_map(|k| src.get(*k).and_then(Value::as_str))
        .or_else(|| src.as_str())
        .ok_or_else(|| PluginError::invalid_request("missing target id"))?;
    Native::parse(raw).ok_or_else(|| PluginError::invalid_request(format!("invalid id `{raw}`")))
}

pub(crate) fn text<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    v.pointer(path)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn num(v: &Value, path: &str) -> Option<u64> {
    let x = v.pointer(path)?;
    x.as_u64()
        .or_else(|| x.as_f64().and_then(whole))
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(crate) fn float(v: &Value, path: &str) -> Option<f64> {
    let x = v.pointer(path)?;
    x.as_f64()
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|f| f.is_finite())
}

pub(crate) fn whole(f: f64) -> Option<u64> {
    (f.is_finite() && f >= 0.0)
        .then(|| format!("{:.0}", f.round()).parse().ok())
        .flatten()
}

pub(crate) fn id_of(v: &Value) -> Option<String> {
    match v.get("id").or_else(|| v.get("uuid"))? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Image uuid `ab12-cd34` plus a size into the key `ab12/cd34/1280x1280`.
pub(crate) fn art_key(uuid: &str, size: &str) -> Option<String> {
    uuid_like(uuid).then(|| format!("{}/{size}", uuid.to_ascii_lowercase().replace('-', "/")))
}

fn valid_art_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 120
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b'/' | b'x'))
}

pub(crate) fn art_url(base: &str, key: &str) -> Option<String> {
    valid_art_key(key).then(|| format!("{}/{key}.jpg", base.trim_end_matches('/')))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tier {
    pub(crate) api: &'static str,
    pub(crate) label: &'static str,
    pub(crate) lossless: bool,
    pub(crate) nominal_kbps: u32,
}

pub(crate) const LADDER: [Tier; 4] = [
    Tier {
        api: "HI_RES_LOSSLESS",
        label: "hi_res_lossless",
        lossless: true,
        nominal_kbps: 9216,
    },
    Tier {
        api: "LOSSLESS",
        label: "lossless",
        lossless: true,
        nominal_kbps: 1411,
    },
    Tier {
        api: "HIGH",
        label: "high",
        lossless: false,
        nominal_kbps: 320,
    },
    Tier {
        api: "LOW",
        label: "low",
        lossless: false,
        nominal_kbps: 96,
    },
];

pub(crate) const LOW: Tier = LADDER[3];

/// `HI_RES` is the older name of the 24-bit tier.
pub(crate) fn tier_by_api(q: &str) -> Option<Tier> {
    let q = if q == "HI_RES" { "HI_RES_LOSSLESS" } else { q };
    LADDER.iter().copied().find(|t| t.api == q)
}

pub(crate) fn tier_by_label(label: &str) -> Option<Tier> {
    LADDER
        .iter()
        .copied()
        .find(|t| t.label == label || t.api == label)
}

/// Best tier the catalog entry advertises: `audioQuality` plus `mediaMetadata` tags.
pub(crate) fn max_tier(v: &Value) -> Tier {
    let tags: Vec<&str> = v
        .pointer("/mediaMetadata/tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if tags.contains(&"HIRES_LOSSLESS") {
        return LADDER[0];
    }
    let base = text(v, "/audioQuality")
        .and_then(tier_by_api)
        .unwrap_or(LADDER[1]);
    if tags.contains(&"LOSSLESS") && !base.lossless {
        LADDER[1]
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_art_and_tiers() {
        assert_eq!(
            Native::parse("tidal~t.123"),
            Some(Native::Track("123".into()))
        );
        assert_eq!(
            Native::parse("pl.ABCD-0123"),
            Some(Native::Playlist("abcd-0123".into()))
        );
        assert_eq!(Native::parse("pl.favorites"), Some(Native::Favorites));
        assert_eq!(Native::parse("al.x1"), None);
        assert_eq!(
            art_key("ab12-cd34", "1280x1280").as_deref(),
            Some("ab12/cd34/1280x1280")
        );
        assert_eq!(
            art_url("https://img.invalid/images", "ab12/cd34/1280x1280").as_deref(),
            Some("https://img.invalid/images/ab12/cd34/1280x1280.jpg")
        );
        assert_eq!(art_url("b", "../x"), None);
        let hires = json!({ "audioQuality": "LOSSLESS", "mediaMetadata": { "tags": ["LOSSLESS", "HIRES_LOSSLESS"] } });
        assert_eq!(max_tier(&hires).label, "hi_res_lossless");
        assert_eq!(max_tier(&json!({ "audioQuality": "HIGH" })).label, "high");
        assert_eq!(
            tier_by_api("HI_RES").map(|t| t.label),
            Some("hi_res_lossless")
        );
        assert_eq!(num(&json!({ "bpm": 128.4 }), "/bpm"), Some(128));
    }
}
