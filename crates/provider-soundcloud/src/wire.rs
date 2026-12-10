//! Mapping `SoundCloud` API v2 track/playlist models into `timbre-provider-v1`
//! wire JSON items.

use crate::model::{
    ScPlaylist, ScTrack, ScTranscoding, encode_playlist_native, encode_track_native,
    extract_art_key, is_he_aac_mime, resolve_art_url,
};
use serde_json::{Value, json};

fn parse_year(created_at: Option<&str>) -> Option<u32> {
    let s = created_at?;
    s.get(..4)?.parse::<u32>().ok()
}

pub(crate) fn track_to_wire(track: &ScTrack, art_base: &str, scope: &str) -> Value {
    let native = encode_track_native(track.id, track.secret_token.as_deref());
    let title = track
        .title
        .clone()
        .unwrap_or_else(|| format!("Track {}", track.id));
    let artists = match &track.user {
        Some(u) if !u.username.is_empty() => {
            vec![json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username })]
        }
        _ => Vec::new(),
    };
    let art_key = track
        .artwork_url
        .as_deref()
        .and_then(extract_art_key)
        .or_else(|| {
            track
                .user
                .as_ref()
                .and_then(|u| u.avatar_url.as_deref())
                .and_then(extract_art_key)
        });
    let art_url = art_key
        .as_deref()
        .and_then(|k| resolve_art_url(art_base, k));

    let is_preview =
        track.policy.as_deref() == Some("SNIP") || track.access.as_deref() == Some("preview");
    let duration_ms = if is_preview {
        track.duration
    } else {
        track.full_duration.or(track.duration)
    };
    let has_hls = track
        .media
        .transcodings
        .iter()
        .any(|t| !t.snipped && t.format.protocol == "hls");
    let has_prog = track
        .media
        .transcodings
        .iter()
        .any(|t| !t.snipped && t.format.protocol == "progressive");
    let delivery = if has_hls || !has_prog {
        "timed"
    } else {
        "bytes"
    };

    let isrc = track
        .publisher_metadata
        .as_ref()
        .and_then(|m| m.isrc.as_deref())
        .filter(|s| !s.is_empty());
    let explicit = track.publisher_metadata.as_ref().and_then(|m| m.explicit);
    let album_name = track
        .publisher_metadata
        .as_ref()
        .and_then(|m| m.album_title.as_deref())
        .filter(|s| !s.is_empty());

    json!({
        "id": format!("soundcloud~{native}"),
        "native": native,
        "kind": "track",
        "title": title,
        "artists": artists,
        "album_name": album_name,
        "duration_ms": duration_ms,
        "isrc": isrc,
        "art_key": art_key,
        "art_url": art_url,
        "explicit": explicit,
        "year": parse_year(track.created_at.as_deref()),
        "delivery": delivery,
        "scope": scope,
        "playable_formats": playable_format_labels(&track.media.transcodings)
    })
}

pub(crate) fn playlist_to_wire(pl: &ScPlaylist, art_base: &str, scope: &str) -> Value {
    let native = encode_playlist_native(pl.id, pl.secret_token.as_deref());
    let kind = if pl.is_album == Some(true) {
        "album"
    } else {
        "playlist"
    };
    let artists = match &pl.user {
        Some(u) if !u.username.is_empty() => {
            vec![json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username })]
        }
        _ => Vec::new(),
    };
    let art_key = pl
        .artwork_url
        .as_deref()
        .and_then(extract_art_key)
        .or_else(|| {
            pl.tracks
                .first()
                .and_then(|t| t.artwork_url.as_deref())
                .and_then(extract_art_key)
        })
        .or_else(|| {
            pl.user
                .as_ref()
                .and_then(|u| u.avatar_url.as_deref())
                .and_then(extract_art_key)
        });
    let art_url = art_key
        .as_deref()
        .and_then(|k| resolve_art_url(art_base, k));

    json!({
        "id": format!("soundcloud~{native}"),
        "native": native,
        "kind": kind,
        "title": pl.title,
        "artists": artists,
        "duration_ms": pl.duration,
        "art_key": art_key,
        "art_url": art_url,
        "year": parse_year(pl.created_at.as_deref()),
        "delivery": "timed",
        "scope": scope
    })
}

pub(crate) fn likes_collection_wire() -> Value {
    json!({
        "id": "soundcloud~pl.likes",
        "native": "pl.likes",
        "kind": "playlist",
        "title": "Liked Tracks",
        "artists": [],
        "delivery": "timed",
        "scope": "account"
    })
}

fn playable_format_labels(transcodings: &[ScTranscoding]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for tc in transcodings {
        if tc.snipped {
            continue;
        }
        let mime = tc.format.mime_type.to_ascii_lowercase();
        let label = match tc.format.protocol.as_str() {
            "hls" if mime.starts_with("audio/mp4") && !is_he_aac_mime(&mime) => "aac_hls_160",
            "hls" if mime.starts_with("audio/mpeg") => "mp3_hls_128",
            "progressive" if mime.starts_with("audio/mpeg") => "mp3_prog_128",
            _ => continue,
        };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}
