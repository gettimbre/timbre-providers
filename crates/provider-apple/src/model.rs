//! Native ids (`t.`, `lt.`, `al.`, `lal.`, `ar.`, `lar.`, `pl.`, `lpl.`),
//! storefront/language validation, safe `mzstatic.com` artwork keys, and
//! lenient JSON accessors.

use serde_json::Value;
use timbre_provider_sdk::PluginError;
use url::Url;

pub(crate) const PROVIDER_ID: &str = "apple";
pub(crate) const FAVORITES: &str = "favorites";
pub(crate) const CHARTS: &str = "charts";
pub(crate) const DEFAULT_STOREFRONT: &str = "us";
const MAX_ART_DIM: u64 = 1200;
const MAX_ART_KEY_LEN: usize = 384;
const GEN_ART_QUERY_KEYS: [&str; 9] = ["c1", "c2", "c3", "c4", "tc", "t", "vkey", "signature", "l"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Native {
    Track(String),
    LibraryTrack(String),
    Album(String),
    LibraryAlbum(String),
    Artist(String),
    LibraryArtist(String),
    Playlist(String),
    LibraryPlaylist(String),
    Favorites,
    Charts,
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && !s.contains("..")
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

impl Native {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("apple~").unwrap_or(raw);
        if raw == format!("pl.{FAVORITES}") {
            return Some(Self::Favorites);
        }
        if raw == format!("pl.{CHARTS}") {
            return Some(Self::Charts);
        }
        let (kind, id) = raw.split_once('.')?;
        match kind {
            "t" if digits(id) => Some(Self::Track(id.to_owned())),
            "lt" if safe_id(id) => Some(Self::LibraryTrack(id.to_owned())),
            "al" if digits(id) => Some(Self::Album(id.to_owned())),
            "lal" if safe_id(id) => Some(Self::LibraryAlbum(id.to_owned())),
            "ar" if digits(id) => Some(Self::Artist(id.to_owned())),
            "lar" if safe_id(id) => Some(Self::LibraryArtist(id.to_owned())),
            "pl" if safe_id(id) => Some(Self::Playlist(raw.to_owned())),
            "catpl" if safe_id(id) => Some(Self::Playlist(id.to_owned())),
            "lpl" if safe_id(id) => Some(Self::LibraryPlaylist(id.to_owned())),
            _ => None,
        }
    }

    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Track(id) => format!("t.{id}"),
            Self::LibraryTrack(id) => format!("lt.{id}"),
            Self::Album(id) => format!("al.{id}"),
            Self::LibraryAlbum(id) => format!("lal.{id}"),
            Self::Artist(id) => format!("ar.{id}"),
            Self::LibraryArtist(id) => format!("lar.{id}"),
            Self::Playlist(id) => {
                if id.starts_with("pl.")
                    && id != &format!("pl.{FAVORITES}")
                    && id != &format!("pl.{CHARTS}")
                {
                    id.clone()
                } else {
                    format!("catpl.{id}")
                }
            }
            Self::LibraryPlaylist(id) => format!("lpl.{id}"),
            Self::Favorites => format!("pl.{FAVORITES}"),
            Self::Charts => format!("pl.{CHARTS}"),
        }
    }

    pub(crate) fn wire_id(&self) -> String {
        format!("{PROVIDER_ID}~{}", self.encode())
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

pub(crate) fn page_args(params: &Value, default_limit: u64, max_limit: u64) -> (u64, u64) {
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default_limit)
        .clamp(1, max_limit);
    (offset, limit)
}

/// Two-letter ISO storefront code (for example `us`, `kz`, `gb`).
pub(crate) fn normalize_storefront(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    (trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_lowercase())).then_some(trimmed)
}

/// Optional BCP-47 language tag (for example `en-US`, `ru-RU`).
pub(crate) fn normalize_lang(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let ok = (2..=16).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-');
    ok.then(|| trimmed.to_owned())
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
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(crate) fn id_of(v: &Value) -> Option<String> {
    match v.get("id")? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn valid_art_sub(sub: &str) -> bool {
    let bytes = sub.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_art_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_ART_KEY_LEN
        && !path.starts_with('/')
        && !path.contains("..")
        && !path.contains("//")
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b'%' | b'+')
        })
}

fn valid_gen_art_query(query: &str) -> bool {
    !query.is_empty()
        && query.len() <= 256
        && query.split('&').all(|pair| {
            let Some((k, v)) = pair.split_once('=') else {
                return false;
            };
            GEN_ART_QUERY_KEYS.contains(&k)
                && !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'%'))
        })
}

fn valid_art_path_and_query(path_and_query: &str) -> bool {
    if path_and_query.len() > MAX_ART_KEY_LEN {
        return false;
    }
    match path_and_query.split_once('?') {
        Some((path, query)) => {
            path.starts_with("image/thumb/gen/")
                && valid_art_path(path)
                && valid_gen_art_query(query)
        }
        None => valid_art_path(path_and_query),
    }
}

/// Extract a safe, bounded `art_key` (`<subdomain>/<resolved_path>`) from an
/// Apple Music `artwork` object (`{ url, width, height }`).
///
/// Only `https://<sub >.mzstatic.com/<path>` URLs (or the mock `art_base` when
/// `mock-endpoints` is active) are accepted so `art.url` never becomes an SSRF
/// vector.
pub(crate) fn art_key_from_value(artwork: &Value, art_base: Option<&str>) -> Option<String> {
    let raw_url = text(artwork, "/url")?;
    let w = num(artwork, "/width")
        .filter(|v| *v > 0)
        .map_or(MAX_ART_DIM, |v| v.min(MAX_ART_DIM));
    let h = num(artwork, "/height")
        .filter(|v| *v > 0)
        .map_or(MAX_ART_DIM, |v| v.min(MAX_ART_DIM));
    let resolved = raw_url
        .replace("{w}", &w.to_string())
        .replace("{h}", &h.to_string())
        .replace("{f}", "jpg")
        .replace("{c}", "bb");

    if resolved.contains("..") {
        return None;
    }
    let parsed = Url::parse(&resolved).ok()?;
    if parsed.fragment().is_some() || !parsed.username().is_empty() {
        return None;
    }

    let raw_path = parsed.path().trim_start_matches('/');
    // Editorial playlist artwork carries `?l=en-US` (safe to strip); generated
    // user playlist covers under `/image/thumb/gen/` carry allowlisted palette
    // query params that must be preserved verbatim.
    let kept_query: Option<&str> = match parsed.query() {
        None => None,
        Some(_)
            if parsed
                .query_pairs()
                .all(|(k, v)| k == "l" && normalize_lang(&v).is_some()) =>
        {
            None
        }
        Some(q) if raw_path.starts_with("image/thumb/gen/") && valid_gen_art_query(q) => Some(q),
        Some(_) => return None,
    };

    let format_key = |sub: &str, path: &str| -> Option<String> {
        let suffix = match kept_query {
            Some(q) => format!("{path}?{q}"),
            None => path.to_owned(),
        };
        if valid_art_sub(sub) && valid_art_path_and_query(&suffix) {
            Some(format!("{sub}/{suffix}"))
        } else {
            None
        }
    };

    if let Some(base) = art_base
        && cfg!(feature = "mock-endpoints")
        && let Ok(base_url) = Url::parse(base)
        && parsed.origin() == base_url.origin()
    {
        let base_path = base_url.path().trim_end_matches('/');
        let rel = parsed
            .path()
            .strip_prefix(base_path)
            .unwrap_or(parsed.path())
            .trim_start_matches('/');
        let (sub, path) = rel.split_once('/')?;
        let sub_lc = sub.to_ascii_lowercase();
        return format_key(&sub_lc, path);
    }

    if parsed.scheme() != "https" || parsed.port().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let sub = host.strip_suffix(".mzstatic.com")?;
    format_key(sub, raw_path)
}

/// Reconstruct a verified high-resolution `mzstatic.com` URL from `art_key`.
pub(crate) fn art_url(art_base: Option<&str>, key: &str) -> Option<String> {
    let (sub, path_and_query) = key.split_once('/')?;
    if !valid_art_sub(sub) || !valid_art_path_and_query(path_and_query) {
        return None;
    }
    if let Some(base) = art_base
        && cfg!(feature = "mock-endpoints")
    {
        return Some(format!(
            "{}/{sub}/{path_and_query}",
            base.trim_end_matches('/')
        ));
    }
    Some(format!("https://{sub}.mzstatic.com/{path_and_query}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_ids_roundtrip_and_reject_invalid() {
        let cases = [
            ("apple~t.1440857781", Native::Track("1440857781".into())),
            ("lt.i.abc123_X", Native::LibraryTrack("i.abc123_X".into())),
            ("al.1440857780", Native::Album("1440857780".into())),
            ("lal.l.album1", Native::LibraryAlbum("l.album1".into())),
            ("ar.262836961", Native::Artist("262836961".into())),
            ("lar.r.artist1", Native::LibraryArtist("r.artist1".into())),
            (
                "pl.f4d106fed2bd41149aaacabb233eb5eb",
                Native::Playlist("pl.f4d106fed2bd41149aaacabb233eb5eb".into()),
            ),
            ("catpl.custom-pl", Native::Playlist("custom-pl".into())),
            (
                "lpl.p.V7VYV9ZCr3k9P8",
                Native::LibraryPlaylist("p.V7VYV9ZCr3k9P8".into()),
            ),
            ("pl.favorites", Native::Favorites),
            ("pl.charts", Native::Charts),
        ];
        for (raw, expected) in cases {
            let parsed = Native::parse(raw);
            assert_eq!(parsed, Some(expected.clone()), "{raw}");
            assert_eq!(Native::parse(&expected.encode()), Some(expected));
        }

        for bad in [
            "",
            "t.abc",
            "al.12x",
            "ar.",
            "pl.../evil",
            "lpl.a..b",
            "unknown.123",
            "t.123456789012345678901",
        ] {
            assert_eq!(Native::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn storefront_and_lang_validation() {
        assert_eq!(normalize_storefront("KZ").as_deref(), Some("kz"));
        assert_eq!(normalize_storefront(" us ").as_deref(), Some("us"));
        assert_eq!(normalize_storefront("usa"), None);
        assert_eq!(normalize_storefront("../"), None);
        assert_eq!(normalize_lang("en-US").as_deref(), Some("en-US"));
        assert_eq!(normalize_lang("ru").as_deref(), Some("ru"));
        assert_eq!(normalize_lang("en/US"), None);
        assert_eq!(normalize_lang("-en"), None);
    }

    #[test]
    fn art_keys_stay_on_mzstatic_and_block_traversal() {
        let art = json!({
            "width": 3000,
            "height": 3000,
            "url": "https://is1-ssl.mzstatic.com/image/thumb/Music125/v4/aa/bb/cc/cover/{w}x{h}bb.jpg"
        });
        let key = art_key_from_value(&art, None);
        assert_eq!(
            key.as_deref(),
            Some("is1-ssl/image/thumb/Music125/v4/aa/bb/cc/cover/1200x1200bb.jpg")
        );
        assert_eq!(
            art_url(None, key.as_deref().unwrap_or("")).as_deref(),
            Some(
                "https://is1-ssl.mzstatic.com/image/thumb/Music125/v4/aa/bb/cc/cover/1200x1200bb.jpg"
            )
        );

        let small = json!({
            "width": 600,
            "height": 600,
            "url": "https://is2-ssl.mzstatic.com/image/thumb/a/{w}x{h}.{f}"
        });
        assert_eq!(
            art_key_from_value(&small, None).as_deref(),
            Some("is2-ssl/image/thumb/a/600x600.jpg")
        );

        let editorial = json!({
            "width": 1080,
            "height": 1080,
            "url": "https://is1-ssl.mzstatic.com/image/thumb/Features/v4/7c/51/2a/cover.png/{w}x{h}SC.DN02.jpg?l=en-US"
        });
        assert_eq!(
            art_key_from_value(&editorial, None).as_deref(),
            Some("is1-ssl/image/thumb/Features/v4/7c/51/2a/cover.png/1080x1080SC.DN02.jpg")
        );

        let generated = json!({
            "width": 1200,
            "height": 1200,
            "url": "https://is1-ssl.mzstatic.com/image/thumb/gen/{w}x{h}AM.TEST.jpg?c1=AAAAAA&c2=BBBBBB&tc=000000&vkey=1&signature=0123456789abcdef"
        });
        let gen_key = art_key_from_value(&generated, None);
        assert_eq!(
            gen_key.as_deref(),
            Some(
                "is1-ssl/image/thumb/gen/1200x1200AM.TEST.jpg?c1=AAAAAA&c2=BBBBBB&tc=000000&vkey=1&signature=0123456789abcdef"
            )
        );
        assert_eq!(
            art_url(None, gen_key.as_deref().unwrap_or("")).as_deref(),
            Some(
                "https://is1-ssl.mzstatic.com/image/thumb/gen/1200x1200AM.TEST.jpg?c1=AAAAAA&c2=BBBBBB&tc=000000&vkey=1&signature=0123456789abcdef"
            )
        );

        for foreign in [
            json!({ "url": "https://evil.example/image/{w}x{h}.jpg" }),
            json!({ "url": "http://is1-ssl.mzstatic.com/image/{w}x{h}.jpg" }),
            json!({ "url": "https://is1-ssl.mzstatic.com:8443/image/{w}x{h}.jpg" }),
            json!({ "url": "https://is1-ssl.mzstatic.com/image/../secret.jpg" }),
            json!({ "url": "https://is1-ssl.mzstatic.com/image/a.jpg?token=1" }),
        ] {
            assert_eq!(art_key_from_value(&foreign, None), None, "{foreign}");
        }

        for bad_key in [
            "../evil/a.jpg",
            "is1-ssl/../secret.jpg",
            "is1.evil.com/a.jpg",
            "is1-ssl/a.jpg?x=1",
            "-bad/a.jpg",
        ] {
            assert_eq!(art_url(None, bad_key), None, "{bad_key}");
        }
    }
}
