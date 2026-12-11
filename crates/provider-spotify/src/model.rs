//! Spotify Web API JSON models (post February 2026 field set), native entity
//! ids, and `i.scdn.co` / `mosaic.scdn.co` artwork keys.

use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Image {
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) width: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ExternalUrls {
    #[serde(default)]
    pub(crate) spotify: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ExternalIds {
    #[serde(default)]
    pub(crate) isrc: Option<String>,
    #[serde(default)]
    pub(crate) upc: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Restrictions {
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Followers {
    #[serde(default)]
    pub(crate) total: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Artist {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) genres: Vec<String>,
    #[serde(default)]
    pub(crate) images: Option<Vec<Image>>,
    #[serde(default)]
    pub(crate) followers: Option<Followers>,
    #[serde(default)]
    pub(crate) popularity: Option<u32>,
    #[serde(default)]
    pub(crate) external_urls: ExternalUrls,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Copyright {
    #[serde(default)]
    pub(crate) text: String,
    #[serde(default, rename = "type")]
    pub(crate) kind: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[expect(clippy::struct_field_names, reason = "mirrors Spotify JSON keys")]
pub(crate) struct Album {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) album_type: Option<String>,
    #[serde(default)]
    pub(crate) total_tracks: Option<u32>,
    #[serde(default)]
    pub(crate) release_date: Option<String>,
    #[serde(default)]
    pub(crate) release_date_precision: Option<String>,
    #[serde(default)]
    pub(crate) images: Option<Vec<Image>>,
    #[serde(default)]
    pub(crate) artists: Vec<Artist>,
    #[serde(default)]
    pub(crate) external_urls: ExternalUrls,
    #[serde(default)]
    pub(crate) external_ids: Option<ExternalIds>,
    #[serde(default)]
    pub(crate) genres: Vec<String>,
    #[serde(default)]
    pub(crate) label: Option<String>,
    #[serde(default)]
    pub(crate) popularity: Option<u32>,
    #[serde(default)]
    pub(crate) copyrights: Vec<Copyright>,
    #[serde(default)]
    pub(crate) restrictions: Option<Restrictions>,
    #[serde(default)]
    pub(crate) tracks: Option<Paging<Track>>,
}

impl Album {
    pub(crate) fn year(&self) -> Option<u32> {
        self.release_date.as_deref()?.get(..4)?.parse().ok()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[expect(clippy::struct_field_names, reason = "mirrors Spotify JSON keys")]
pub(crate) struct Track {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default, rename = "type")]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) artists: Vec<Artist>,
    #[serde(default)]
    pub(crate) album: Option<Album>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) explicit: Option<bool>,
    #[serde(default)]
    pub(crate) track_number: Option<u32>,
    #[serde(default)]
    pub(crate) disc_number: Option<u32>,
    #[serde(default)]
    pub(crate) external_ids: Option<ExternalIds>,
    #[serde(default)]
    pub(crate) external_urls: ExternalUrls,
    #[serde(default)]
    pub(crate) is_playable: Option<bool>,
    #[serde(default)]
    pub(crate) restrictions: Option<Restrictions>,
    #[serde(default)]
    pub(crate) is_local: Option<bool>,
    #[serde(default)]
    pub(crate) popularity: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Paging<T> {
    #[serde(default = "Vec::new")]
    pub(crate) items: Vec<T>,
    #[serde(default)]
    pub(crate) total: Option<u64>,
    #[serde(default)]
    pub(crate) next: Option<String>,
}

impl<T> Default for Paging<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: None,
            next: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Owner {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct CountOnly {
    #[serde(default)]
    pub(crate) total: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Playlist {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) owner: Option<Owner>,
    #[serde(default)]
    pub(crate) images: Option<Vec<Image>>,
    /// `items` since February 2026, `tracks` before; both carry `total`.
    #[serde(default, alias = "tracks")]
    pub(crate) items: Option<CountOnly>,
    #[serde(default)]
    pub(crate) collaborative: Option<bool>,
    #[serde(default)]
    pub(crate) public: Option<bool>,
    #[serde(default)]
    pub(crate) external_urls: ExternalUrls,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct PlaylistEntry {
    #[serde(default, alias = "track")]
    pub(crate) item: Option<Track>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SavedTrack {
    #[serde(default)]
    pub(crate) track: Option<Track>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SavedAlbum {
    #[serde(default)]
    pub(crate) album: Option<Album>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Cursors {
    #[serde(default)]
    pub(crate) after: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct CursorPaging<T> {
    #[serde(default = "Vec::new")]
    pub(crate) items: Vec<T>,
    #[serde(default)]
    pub(crate) total: Option<u64>,
    #[serde(default)]
    pub(crate) cursors: Option<Cursors>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct FollowedArtists {
    pub(crate) artists: CursorPaging<Artist>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Me {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Track(String),
    Album(String),
    Artist(String),
    Playlist(String),
    Liked,
}

pub(crate) fn is_base62_id(s: &str) -> bool {
    (16..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Native {
    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Track(id) => format!("t.{id}"),
            Self::Album(id) => format!("al.{id}"),
            Self::Artist(id) => format!("ar.{id}"),
            Self::Playlist(id) => format!("pl.{id}"),
            Self::Liked => "pl.liked".to_owned(),
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.split_once('~').map_or(s, |(_, rest)| rest);
        if s == "pl.liked" {
            return Some(Self::Liked);
        }
        let (prefix, id) = s.split_once('.')?;
        if !is_base62_id(id) {
            return None;
        }
        let id = id.to_owned();
        match prefix {
            "t" => Some(Self::Track(id)),
            "al" => Some(Self::Album(id)),
            "ar" => Some(Self::Artist(id)),
            "pl" => Some(Self::Playlist(id)),
            _ => None,
        }
    }
}

/// Largest image by width (Spotify lists them largest first, but not always).
pub(crate) fn best_image(images: Option<&Vec<Image>>) -> Option<&Image> {
    images?.iter().max_by_key(|i| i.width.unwrap_or(0))
}

/// `https://i.scdn.co/image/<hex>` -> `i/<hex>`; `https://mosaic.scdn.co/640/<..>` -> `mosaic/640/<..>`.
pub(crate) fn art_key(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    let key = match host {
        "i.scdn.co" | "image-cdn-ak.spotifycdn.com" | "image-cdn-fa.spotifycdn.com" => {
            format!("i/{}", path.strip_prefix("image/")?)
        }
        "mosaic.scdn.co" => format!("mosaic/{path}"),
        _ => return None,
    };
    is_safe_key(&key).then_some(key)
}

fn is_safe_key(key: &str) -> bool {
    key.len() <= 300
        && !key.contains("..")
        && !key.contains("//")
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'/')
}

pub(crate) fn art_url(key: &str) -> Option<String> {
    if !is_safe_key(key) {
        return None;
    }
    if let Some(id) = key.strip_prefix("i/") {
        return (!id.is_empty() && !id.contains('/'))
            .then(|| format!("https://i.scdn.co/image/{id}"));
    }
    key.strip_prefix("mosaic/")
        .filter(|p| !p.is_empty())
        .map(|p| format!("https://mosaic.scdn.co/{p}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_roundtrip() {
        let id = "4uLU6hMCjMI75M1A2tKUQC".to_owned();
        for n in [
            Native::Track(id.clone()),
            Native::Album(id.clone()),
            Native::Artist(id.clone()),
            Native::Playlist(id.clone()),
            Native::Liked,
        ] {
            assert_eq!(Native::parse(&n.encode()), Some(n.clone()));
        }
        assert_eq!(
            Native::parse(&format!("spotify~t.{id}")),
            Some(Native::Track(id))
        );
        for bad in [
            "t.short",
            "t.../../x",
            "x.4uLU6hMCjMI75M1A2tKUQC",
            "t.4uLU6hMCjMI75M1A2tKUQ!",
        ] {
            assert_eq!(Native::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn art_keys_pick_largest_and_round_trip() {
        let imgs = vec![
            Image {
                url: "https://i.scdn.co/image/ab67616d00004851aa".into(),
                width: Some(64),
            },
            Image {
                url: "https://i.scdn.co/image/ab67616d0000b273aa".into(),
                width: Some(640),
            },
        ];
        let best = best_image(Some(&imgs)).map(|i| i.url.as_str());
        assert_eq!(best, Some("https://i.scdn.co/image/ab67616d0000b273aa"));
        let key = art_key("https://i.scdn.co/image/ab67616d0000b273aa");
        assert_eq!(key.as_deref(), Some("i/ab67616d0000b273aa"));
        assert_eq!(
            art_url("i/ab67616d0000b273aa").as_deref(),
            Some("https://i.scdn.co/image/ab67616d0000b273aa")
        );
        let mosaic = art_key("https://mosaic.scdn.co/640/aa/bb");
        assert_eq!(
            art_url(mosaic.as_deref().unwrap_or("")).as_deref(),
            Some("https://mosaic.scdn.co/640/aa/bb")
        );
        assert_eq!(art_key("https://evil.example/image/x"), None);
        assert_eq!(art_url("i/../x"), None);
        assert_eq!(art_url("other/x"), None);
    }

    #[test]
    fn playlist_items_rename_is_accepted() -> Result<(), serde_json::Error> {
        let new: PlaylistEntry = serde_json::from_str(r#"{"item":{"id":"a","name":"n"}}"#)?;
        let old: PlaylistEntry = serde_json::from_str(r#"{"track":{"id":"a","name":"n"}}"#)?;
        assert!(new.item.is_some() && old.item.is_some());
        let pl: Playlist = serde_json::from_str(r#"{"id":"p","name":"x","tracks":{"total":3}}"#)?;
        assert_eq!(pl.items.and_then(|i| i.total), Some(3));
        Ok(())
    }
}
