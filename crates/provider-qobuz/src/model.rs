//! Native ids (`t.`, `al.`, `ar.`, `pl.`), lenient JSON accessors for Qobuz
//! payloads, artwork keys and the streaming format ladder.

use serde_json::Value;
use timbre_provider_sdk::PluginError;

pub(crate) const PROVIDER_ID: &str = "qobuz";
pub(crate) const FAVORITES: &str = "favorites";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Track(String),
    Album(String),
    Artist(String),
    Playlist(String),
    Favorites,
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

impl Native {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("qobuz~").unwrap_or(raw);
        let (kind, id) = raw.split_once('.')?;
        match kind {
            "t" if digits(id) => Some(Self::Track(id.to_owned())),
            "ar" if digits(id) => Some(Self::Artist(id.to_owned())),
            "pl" if id == FAVORITES => Some(Self::Favorites),
            "pl" if digits(id) => Some(Self::Playlist(id.to_owned())),
            "al" if !id.is_empty()
                && id.len() <= 40
                && id.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                Some(Self::Album(id.to_owned()))
            }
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

/// Numbers arrive as JSON numbers or numeric strings.
pub(crate) fn num(v: &Value, path: &str) -> Option<u64> {
    let x = v.pointer(path)?;
    x.as_u64()
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(crate) fn float(v: &Value, path: &str) -> Option<f64> {
    let x = v.pointer(path)?;
    x.as_f64()
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(crate) fn id_of(v: &Value) -> Option<String> {
    match v.get("id")? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn whole(f: f64) -> Option<u64> {
    (f.is_finite() && f >= 0.0)
        .then(|| format!("{:.0}", f.round()).parse().ok())
        .flatten()
}

/// Sampling rates come in kHz (`44.1`, `96`, `192`).
pub(crate) fn khz_to_hz(khz: f64) -> Option<u32> {
    whole(khz * 1000.0).and_then(|v| u32::try_from(v).ok())
}

/// `https://static.qobuz.com/images/covers/ab/cd/xyz_600.jpg` -> `covers/ab/cd/xyz_max`.
pub(crate) fn art_key(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let path = parsed.path().strip_prefix("/images/")?;
    let stem = path.rsplit_once('.').map_or(path, |(s, _)| s);
    let stem = match stem.rsplit_once('_') {
        Some((head, size))
            if stem.starts_with("covers/") && size.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            format!("{head}_max")
        }
        _ => stem.to_owned(),
    };
    valid_art_key(&stem).then_some(stem)
}

fn valid_art_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 200
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-'))
}

pub(crate) fn art_url(base: &str, key: &str) -> Option<String> {
    valid_art_key(key).then(|| format!("{}/{key}.jpg", base.trim_end_matches('/')))
}

/// Largest image among the sizes Qobuz returns for covers and portraits.
pub(crate) fn best_image(v: &Value) -> Option<&str> {
    let img = v.get("image").filter(|i| i.is_object());
    [
        "mega",
        "extralarge",
        "large",
        "medium",
        "thumbnail",
        "small",
    ]
    .iter()
    .find_map(|k| img.and_then(|i| text(i, &format!("/{k}"))))
    .or_else(|| text(v, "/picture"))
    .or_else(|| v.pointer("/images300/0").and_then(Value::as_str))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tier {
    pub(crate) id: u32,
    pub(crate) label: &'static str,
    pub(crate) lossless: bool,
    pub(crate) nominal_kbps: u32,
}

pub(crate) const MP3: Tier = Tier {
    id: 5,
    label: "mp3_320",
    lossless: false,
    nominal_kbps: 320,
};

pub(crate) const LADDER: [Tier; 4] = [
    Tier {
        id: 27,
        label: "flac_24_192",
        lossless: true,
        nominal_kbps: 9216,
    },
    Tier {
        id: 7,
        label: "flac_24_96",
        lossless: true,
        nominal_kbps: 4608,
    },
    Tier {
        id: 6,
        label: "flac_16_44",
        lossless: true,
        nominal_kbps: 1411,
    },
    Tier {
        id: 5,
        label: "mp3_320",
        lossless: false,
        nominal_kbps: 320,
    },
];

pub(crate) fn tier_by_id(id: u32) -> Option<Tier> {
    LADDER.iter().copied().find(|t| t.id == id)
}

pub(crate) fn tier_by_label(label: &str) -> Option<Tier> {
    LADDER
        .iter()
        .copied()
        .find(|t| t.label == label || t.id.to_string() == label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_art_and_rates() {
        assert_eq!(
            Native::parse("qobuz~t.123"),
            Some(Native::Track("123".into()))
        );
        assert_eq!(
            Native::parse("al.abc0xyz"),
            Some(Native::Album("abc0xyz".into()))
        );
        assert_eq!(Native::parse("pl.favorites"), Some(Native::Favorites));
        assert_eq!(Native::parse("ar.x-y"), None);
        assert_eq!(
            art_key("https://static.qobuz.com/images/covers/ab/cd/xyz_600.jpg").as_deref(),
            Some("covers/ab/cd/xyz_max")
        );
        assert_eq!(
            art_url("https://static.invalid/images", "covers/ab/cd/xyz_max").as_deref(),
            Some("https://static.invalid/images/covers/ab/cd/xyz_max.jpg")
        );
        assert_eq!(art_url("b", "../x"), None);
        assert_eq!(khz_to_hz(44.1), Some(44_100));
        assert_eq!(khz_to_hz(192.0), Some(192_000));
        assert_eq!(tier_by_label("7").map(|t| t.label), Some("flac_24_96"));
    }
}
