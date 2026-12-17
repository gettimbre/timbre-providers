//! Yandex Music JSON models, native entity id encoding, and `avatars.yandex.net`
//! cover key normalization.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// Track ids come as strings, album/artist ids as numbers; accept both.
fn flex_id<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    match Value::deserialize(de)? {
        Value::String(s) => Ok(s),
        Value::Number(n) => Ok(n.to_string()),
        _ => Ok(String::new()),
    }
}

fn flex_id_opt<'de, D: Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    flex_id(de).map(|s| Some(s).filter(|s| !s.is_empty()))
}

/// Treat JSON `null` identically to a missing field for collections.
pub(crate) fn null_to_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct YmArtist {
    #[serde(default, deserialize_with = "flex_id")]
    pub(crate) id: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) cover: Option<YmCover>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) genres: Vec<String>,
    #[serde(default, rename = "likesCount")]
    pub(crate) likes_count: Option<u64>,
    #[serde(default)]
    pub(crate) description: Option<YmText>,
    #[serde(default, rename = "ogImage")]
    pub(crate) og_image: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct YmText {
    #[serde(default)]
    pub(crate) text: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct YmCover {
    #[serde(default)]
    pub(crate) uri: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmAlbum {
    #[serde(default, deserialize_with = "flex_id")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) year: Option<u32>,
    #[serde(default)]
    pub(crate) cover_uri: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) artists: Vec<YmArtist>,
    #[serde(default)]
    pub(crate) track_count: Option<u64>,
    #[serde(default)]
    pub(crate) content_warning: Option<String>,
    #[serde(default)]
    pub(crate) genre: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) labels: Vec<YmLabel>,
    #[serde(default)]
    pub(crate) release_date: Option<String>,
    #[serde(default, rename = "type")]
    pub(crate) album_type: Option<String>,
    #[serde(default)]
    pub(crate) likes_count: Option<u64>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    /// Set on `track.albums[]`: where this track sits on that album.
    #[serde(default)]
    pub(crate) track_position: Option<YmTrackPosition>,
    /// Present on `/albums/{id}/with-tracks`: discs of tracks.
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) volumes: Vec<Vec<YmTrack>>,
}

/// Labels come as `{"id", "name"}` objects (sometimes with null/missing name) or bare strings.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum YmLabel {
    Named {
        #[serde(default)]
        name: Option<String>,
    },
    Plain(String),
}

impl YmLabel {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Named { name } => name.as_deref().unwrap_or(""),
            Self::Plain(name) => name,
        }
    }
}

/// EBU R128 integrated loudness (`i`, LUFS) and true peak (`tp`).
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub(crate) struct YmR128 {
    #[serde(default)]
    pub(crate) i: Option<f64>,
    #[serde(default)]
    pub(crate) tp: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmLyricsInfo {
    #[serde(default)]
    pub(crate) has_available_sync_lyrics: bool,
    #[serde(default)]
    pub(crate) has_available_text_lyrics: bool,
}

/// 1-based disc (`volume`) and track (`index`) numbers.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub(crate) struct YmTrackPosition {
    #[serde(default)]
    pub(crate) volume: Option<u32>,
    #[serde(default)]
    pub(crate) index: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmTrack {
    #[serde(deserialize_with = "flex_id")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) available: Option<bool>,
    #[serde(default)]
    pub(crate) available_for_premium_users: Option<bool>,
    #[serde(default)]
    pub(crate) error: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) artists: Vec<YmArtist>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub(crate) albums: Vec<YmAlbum>,
    #[serde(default)]
    pub(crate) cover_uri: Option<String>,
    #[serde(default)]
    pub(crate) og_image: Option<String>,
    #[serde(default)]
    pub(crate) content_warning: Option<String>,
    #[serde(default)]
    pub(crate) r128: Option<YmR128>,
    #[serde(default)]
    pub(crate) lyrics_info: Option<YmLyricsInfo>,
    #[serde(default)]
    pub(crate) preview_duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) available_full_without_permission: Option<bool>,
}

/// Playlist / likes entry: either a full `track` or an id-only stub.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmTrackShort {
    #[serde(deserialize_with = "flex_id")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) track: Option<YmTrack>,
    #[serde(default, deserialize_with = "flex_id_opt")]
    pub(crate) album_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct YmOwner {
    #[serde(deserialize_with = "flex_id")]
    pub(crate) uid: String,
    #[serde(default)]
    pub(crate) login: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmPlaylist {
    #[serde(deserialize_with = "flex_id")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) owner: Option<YmOwner>,
    #[serde(default, deserialize_with = "flex_id_opt")]
    pub(crate) uid: Option<String>,
    #[serde(default)]
    pub(crate) track_count: Option<u64>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) cover: Option<YmCover>,
    #[serde(default)]
    pub(crate) og_image: Option<String>,
    #[serde(default)]
    pub(crate) tracks: Vec<YmTrackShort>,
    #[serde(default)]
    pub(crate) visibility: Option<String>,
    #[serde(default)]
    pub(crate) revision: Option<u64>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) likes_count: Option<u64>,
}

impl YmPlaylist {
    /// Only an explicit `"public"` visibility may enter the shared cache.
    pub(crate) fn is_public(&self) -> bool {
        self.visibility
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("public"))
    }

    pub(crate) fn owner_uid(&self) -> Option<&str> {
        self.owner
            .as_ref()
            .map(|o| o.uid.as_str())
            .or(self.uid.as_deref())
            .filter(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct YmAccount {
    #[serde(default, deserialize_with = "flex_id_opt")]
    pub(crate) uid: Option<String>,
    #[serde(default)]
    pub(crate) login: Option<String>,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct YmStatus {
    #[serde(default)]
    pub(crate) account: YmAccount,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct YmLikesLibrary {
    #[serde(default)]
    pub(crate) tracks: Vec<YmTrackShort>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct YmLikes {
    #[serde(default)]
    pub(crate) library: YmLikesLibrary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Track(String),
    Album(String),
    Artist(String),
    Playlist { uid: String, kind: String },
    Likes,
}

pub(crate) fn is_id_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Native {
    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Track(id) => format!("t.{id}"),
            Self::Album(id) => format!("al.{id}"),
            Self::Artist(id) => format!("ar.{id}"),
            Self::Playlist { uid, kind } => format!("pl.{uid}.{kind}"),
            Self::Likes => "pl.likes".to_owned(),
        }
    }

    /// Accepts `t.1`, `yandex~t.1`, and `al.2` / `ar.3` / `pl.<uid>.<kind>` / `pl.likes`.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.split_once('~').map_or(s, |(_, rest)| rest);
        if s == "pl.likes" {
            return Some(Self::Likes);
        }
        let (prefix, rest) = s.split_once('.')?;
        match prefix {
            "t" if is_id_token(rest) => Some(Self::Track(rest.to_owned())),
            "al" if is_id_token(rest) => Some(Self::Album(rest.to_owned())),
            "ar" if is_id_token(rest) => Some(Self::Artist(rest.to_owned())),
            "pl" => {
                let (uid, kind) = rest.split_once('.')?;
                (is_id_token(uid) && is_id_token(kind)).then(|| Self::Playlist {
                    uid: uid.to_owned(),
                    kind: kind.to_owned(),
                })
            }
            _ => None,
        }
    }
}

/// Hosts the API puts in `coverUri`; each serves the same path. Requests sent
/// with the desktop client header get `music-avatars.music.yandex.net`.
const ART_HOSTS: &[&str] = &[
    "avatars.yandex.net",
    "music-avatars.music.yandex.net",
    "avatars.mds.yandex.net",
];

/// `<art host>/get-music-content/123/abc/%%` -> `get-music-content/123/abc`.
/// The key drops the host so it always resolves against `art_base`.
pub(crate) fn extract_art_key(cover_uri: &str) -> Option<String> {
    let s = cover_uri.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let (host, path) = s.split_once('/')?;
    if !ART_HOSTS.iter().any(|h| host.eq_ignore_ascii_case(h)) {
        return None;
    }
    let key = path
        .strip_suffix("/%%")
        .or_else(|| path.strip_suffix("%%"))?;
    is_safe_art_key(key).then(|| key.to_owned())
}

pub(crate) fn is_safe_art_key(key: &str) -> bool {
    key.starts_with("get-")
        && key.len() <= 200
        && !key.contains("..")
        && !key.contains("//")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

pub(crate) const ART_SIZE: &str = "1000x1000";

pub(crate) fn resolve_art_url(art_base: &str, key: &str) -> Option<String> {
    is_safe_art_key(key).then(|| format!("{}/{key}/{ART_SIZE}", art_base.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_roundtrip_and_rejects() {
        for n in [
            Native::Track("12345".into()),
            Native::Album("77".into()),
            Native::Artist("9".into()),
            Native::Playlist {
                uid: "42".into(),
                kind: "1003".into(),
            },
            Native::Likes,
        ] {
            assert_eq!(Native::parse(&n.encode()), Some(n.clone()));
            assert!(!n.encode().contains(':'));
        }
        assert_eq!(Native::parse("yandex~t.5"), Some(Native::Track("5".into())));
        for bad in ["t.", "t.1:2", "x.1", "pl.42", "t.../etc", "al.1/2"] {
            assert_eq!(Native::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn art_key_extraction_and_resolution() {
        let key = extract_art_key("avatars.yandex.net/get-music-content/49876/abc.a.1-1/%%");
        assert_eq!(key.as_deref(), Some("get-music-content/49876/abc.a.1-1"));
        assert_eq!(
            resolve_art_url(
                "https://avatars.yandex.net",
                "get-music-content/49876/abc.a.1-1"
            )
            .as_deref(),
            Some("https://avatars.yandex.net/get-music-content/49876/abc.a.1-1/1000x1000")
        );
        for uri in [
            "music-avatars.music.yandex.net/get-music-content/49876/abc.a.1-1/%%",
            "https://music-avatars.music.yandex.net/get-music-content/49876/abc.a.1-1/%%",
            "avatars.mds.yandex.net/get-music-content/49876/abc.a.1-1/%%",
        ] {
            assert_eq!(extract_art_key(uri), key, "{uri}");
        }
        assert_eq!(extract_art_key("evil.example/get-x/%%"), None);
        assert_eq!(
            extract_art_key("avatars.yandex.net.evil.example/get-x/%%"),
            None
        );
        assert_eq!(extract_art_key("evil.music.yandex.net/get-x/%%"), None);
        assert_eq!(extract_art_key("avatars.yandex.net/get-a/../b/%%"), None);
        assert_eq!(resolve_art_url("https://a", "../evil"), None);
        assert_eq!(resolve_art_url("https://a", "get-x/a?b"), None);
    }

    #[test]
    fn track_parses_string_and_numeric_ids() -> Result<(), serde_json::Error> {
        let t: YmTrack = serde_json::from_str(
            r#"{"id":"101","durationMs":1000,"artists":[{"id":7,"name":"A"}],
                "albums":[{"id":55,"title":"Al","year":2020}],"contentWarning":"explicit"}"#,
        )?;
        assert_eq!(t.id, "101");
        assert_eq!(t.artists.first().map(|a| a.id.as_str()), Some("7"));
        assert_eq!(t.albums.first().map(|a| a.id.as_str()), Some("55"));
        let short: YmTrackShort = serde_json::from_str(r#"{"id":5,"albumId":9}"#)?;
        assert_eq!(short.id, "5");
        Ok(())
    }
}
