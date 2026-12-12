//! `SoundCloud` API v2 JSON models, native entity ID encoding (preserving
//! private `secret_token`s), and artwork key normalization.

use serde::Deserialize;
use std::fmt;
use url::Url;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScUser {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) username: String,
    #[serde(default)]
    pub(crate) avatar_url: Option<String>,
    #[serde(default)]
    pub(crate) full_name: Option<String>,
    #[serde(default)]
    pub(crate) permalink_url: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) followers_count: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScMediaFormat {
    #[serde(default)]
    pub(crate) protocol: String,
    #[serde(default)]
    pub(crate) mime_type: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScTranscoding {
    #[serde(default)]
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) preset: String,
    #[serde(default)]
    pub(crate) snipped: bool,
    pub(crate) format: ScMediaFormat,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ScMedia {
    #[serde(default)]
    pub(crate) transcodings: Vec<ScTranscoding>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScPublisherMeta {
    #[serde(default)]
    pub(crate) isrc: Option<String>,
    #[serde(default)]
    pub(crate) explicit: Option<bool>,
    #[serde(default)]
    pub(crate) album_title: Option<String>,
    #[serde(default)]
    pub(crate) artist: Option<String>,
    #[serde(default)]
    pub(crate) release_date: Option<String>,
    #[serde(default)]
    pub(crate) upc_or_ean: Option<String>,
    #[serde(default)]
    pub(crate) publisher: Option<String>,
}

/// Catalog fields shared by tracks and sets.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ScExtra {
    #[serde(default)]
    pub(crate) genre: Option<String>,
    #[serde(default)]
    pub(crate) tag_list: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) permalink_url: Option<String>,
    #[serde(default)]
    pub(crate) likes_count: Option<u64>,
    #[serde(default)]
    pub(crate) playback_count: Option<u64>,
    #[serde(default)]
    pub(crate) label_name: Option<String>,
    #[serde(default)]
    pub(crate) bpm: Option<f64>,
}

#[derive(Clone, Deserialize)]
pub(crate) struct ScTrack {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) duration: Option<u64>,
    #[serde(default)]
    pub(crate) full_duration: Option<u64>,
    #[serde(default)]
    pub(crate) artwork_url: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<ScUser>,
    #[serde(default)]
    pub(crate) media: ScMedia,
    #[serde(default)]
    pub(crate) streamable: Option<bool>,
    #[serde(default)]
    pub(crate) policy: Option<String>,
    #[serde(default)]
    pub(crate) access: Option<String>,
    #[serde(default)]
    pub(crate) track_authorization: Option<String>,
    #[serde(default)]
    pub(crate) secret_token: Option<String>,
    #[serde(default)]
    pub(crate) created_at: Option<String>,
    #[serde(default)]
    pub(crate) release_date: Option<String>,
    #[serde(default)]
    pub(crate) display_date: Option<String>,
    #[serde(default)]
    pub(crate) sharing: Option<String>,
    #[serde(default)]
    pub(crate) publisher_metadata: Option<ScPublisherMeta>,
    #[serde(flatten)]
    pub(crate) extra: ScExtra,
}

impl ScTrack {
    pub(crate) fn is_stub(&self) -> bool {
        self.title.is_none()
    }

    /// Go+ / label previews: the API serves a 30 s snippet and reports the
    /// real length in `full_duration`.
    pub(crate) fn is_preview(&self) -> bool {
        self.policy
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("SNIP"))
            || self
                .access
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case("preview"))
    }

    pub(crate) fn is_private(&self) -> bool {
        self.secret_token.is_some() || is_private_sharing(self.sharing.as_deref())
    }
}

/// Anything but an explicit `"public"` is treated as private once the field is present.
pub(crate) fn is_private_sharing(sharing: Option<&str>) -> bool {
    sharing.is_some_and(|s| !s.eq_ignore_ascii_case("public"))
}

#[derive(Clone, Deserialize)]
pub(crate) struct ScPlaylist {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) artwork_url: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<ScUser>,
    #[serde(default)]
    pub(crate) tracks: Vec<ScTrack>,
    #[serde(default)]
    pub(crate) secret_token: Option<String>,
    #[serde(default)]
    pub(crate) is_album: Option<bool>,
    #[serde(default)]
    pub(crate) duration: Option<u64>,
    #[serde(default)]
    pub(crate) created_at: Option<String>,
    #[serde(default)]
    pub(crate) release_date: Option<String>,
    #[serde(default)]
    pub(crate) display_date: Option<String>,
    #[serde(default)]
    pub(crate) sharing: Option<String>,
    #[serde(default)]
    pub(crate) set_type: Option<String>,
    #[serde(default)]
    pub(crate) track_count: Option<u64>,
    #[serde(default)]
    pub(crate) published_at: Option<String>,
    #[serde(flatten)]
    pub(crate) extra: ScExtra,
}

impl ScPlaylist {
    pub(crate) fn is_private(&self) -> bool {
        self.secret_token.is_some() || is_private_sharing(self.sharing.as_deref())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScCollectionResp<T> {
    #[serde(default = "Vec::new")]
    pub(crate) collection: Vec<T>,
    #[serde(default)]
    pub(crate) total_results: Option<u64>,
    #[serde(default)]
    pub(crate) next_href: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ScLikeEntry {
    #[serde(default)]
    pub(crate) track: Option<ScTrack>,
    #[serde(default)]
    pub(crate) playlist: Option<ScPlaylist>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TrackKey {
    pub(crate) id: u64,
    pub(crate) secret_token: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CollectionKey {
    Likes,
    Playlist {
        id: u64,
        secret_token: Option<String>,
    },
}

const REDACTED: &str = "[REDACTED]";

fn redact(secret: Option<&String>) -> Option<&'static str> {
    secret.map(|_| REDACTED)
}

impl fmt::Debug for ScTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScTrack")
            .field("id", &self.id)
            .field("title", &self.title)
            .field(
                "track_authorization",
                &redact(self.track_authorization.as_ref()),
            )
            .field("secret_token", &redact(self.secret_token.as_ref()))
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ScPlaylist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScPlaylist")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("secret_token", &redact(self.secret_token.as_ref()))
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TrackKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackKey")
            .field("id", &self.id)
            .field("secret_token", &redact(self.secret_token.as_ref()))
            .finish()
    }
}

impl fmt::Debug for CollectionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Likes => f.write_str("Likes"),
            Self::Playlist { id, secret_token } => f
                .debug_struct("Playlist")
                .field("id", id)
                .field("secret_token", &redact(secret_token.as_ref()))
                .finish(),
        }
    }
}

pub(crate) fn strip_provider_prefix(raw: &str) -> &str {
    raw.strip_prefix("soundcloud~").unwrap_or(raw)
}

fn valid_secret_token(secret: &str) -> bool {
    !secret.is_empty()
        && secret.len() <= 64
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(crate) fn encode_track_native(id: u64, secret_token: Option<&str>) -> String {
    match secret_token.filter(|s| valid_secret_token(s)) {
        Some(secret) => format!("t.{id}.{secret}"),
        None => format!("t.{id}"),
    }
}

pub(crate) fn parse_track_key(raw: &str) -> Option<TrackKey> {
    let trimmed = strip_provider_prefix(raw.trim());
    let rest = trimmed.strip_prefix("t.").unwrap_or(trimmed);
    let (id_part, secret) = match rest.split_once('.') {
        Some((id_s, sec)) if valid_secret_token(sec) => (id_s, Some(sec.to_owned())),
        Some((id_s, "")) => (id_s, None),
        Some(_) => return None,
        None => (rest, None),
    };
    let id = id_part.parse::<u64>().ok()?;
    Some(TrackKey {
        id,
        secret_token: secret,
    })
}

pub(crate) fn encode_playlist_native(id: u64, secret_token: Option<&str>) -> String {
    match secret_token.filter(|s| valid_secret_token(s)) {
        Some(secret) => format!("pl.{id}.{secret}"),
        None => format!("pl.{id}"),
    }
}

pub(crate) fn parse_collection_key(raw: &str) -> Option<CollectionKey> {
    let trimmed = strip_provider_prefix(raw.trim());
    if trimmed == "pl.likes" || trimmed == "likes" {
        return Some(CollectionKey::Likes);
    }
    let rest = trimmed.strip_prefix("pl.")?;
    let (id_part, secret) = match rest.split_once('.') {
        Some((id_s, sec)) if valid_secret_token(sec) => (id_s, Some(sec.to_owned())),
        Some((id_s, "")) => (id_s, None),
        Some(_) => return None,
        None => (rest, None),
    };
    let id = id_part.parse::<u64>().ok()?;
    Some(CollectionKey::Playlist {
        id,
        secret_token: secret,
    })
}

/// Normalize a `SoundCloud` artwork or avatar URL into a host-independent,
/// size-independent `art_key` (for example `artworks-000123-abcd`).
///
/// Drops `i1`..`i4` hosts, strips size suffixes (`-large`, `-t500x500`, etc.),
/// and returns `None` for `SoundCloud`'s placeholder `default_avatar*` images.
pub(crate) fn extract_art_key(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let path = parsed.path().trim_start_matches('/');
    if path.is_empty() || path.contains("default_avatar") {
        return None;
    }
    let without_ext = match path.rsplit_once('.') {
        Some((stem, ext))
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp"
            ) =>
        {
            stem
        }
        _ => path,
    };
    let normalized = strip_size_suffix(without_ext);
    (!normalized.is_empty()).then(|| normalized.to_owned())
}

fn strip_size_suffix(stem: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "-t500x500",
        "-t300x300",
        "-t200x200",
        "-t120x120",
        "-t67x67",
        "-t50x50",
        "-original",
        "-large",
        "-small",
        "-badge",
        "-tiny",
        "-mini",
        "-crop",
    ];
    for suffix in SUFFIXES {
        if let Some(stripped) = stem.strip_suffix(suffix) {
            return stripped;
        }
    }
    stem
}

/// Validate and build the `-t500x500.jpg` artwork URL for a normalized `art_key`.
pub(crate) fn resolve_art_url(art_base: &str, art_key: &str) -> Option<String> {
    let clean = art_key.trim().trim_start_matches('/');
    if clean.is_empty()
        || clean.contains("..")
        || clean.contains('/')
        || !clean
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(format!(
        "{}/{clean}-t500x500.jpg",
        art_base.trim_end_matches('/')
    ))
}

/// `aac_160k` -> 160, `aac_96k` -> 96; presets like `mp3_0_1` carry no rate.
pub(crate) fn preset_kbps(preset: &str) -> Option<u32> {
    let tail = preset.rsplit('_').next()?.strip_suffix('k')?;
    tail.parse().ok().filter(|k| (8..=1024).contains(k))
}

pub(crate) fn is_he_aac_mime(mime_lower: &str) -> bool {
    mime_lower.contains("mp4a.40.5") || mime_lower.contains("mp4a.40.29")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_secret_tokens() -> Result<(), String> {
        let key = parse_track_key("t.7.s-hidden42");
        let printed = format!("{key:?}");
        assert!(printed.contains("[REDACTED]"));
        assert!(!printed.contains("s-hidden42"));

        let track: ScTrack = serde_json::from_value(serde_json::json!({
            "id": 7,
            "track_authorization": "auth-hidden-77",
            "secret_token": "s-hidden42"
        }))
        .map_err(|e| e.to_string())?;
        let printed = format!("{track:?}");
        assert!(!printed.contains("auth-hidden-77"));
        assert!(!printed.contains("s-hidden42"));
        Ok(())
    }
}
