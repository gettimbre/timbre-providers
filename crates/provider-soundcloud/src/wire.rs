//! Mapping `SoundCloud` API v2 track/playlist models into `timbre-provider-v1`
//! wire JSON items.

use crate::model::{
    ScPlaylist, ScTrack, ScTranscoding, encode_playlist_native, encode_track_native,
    extract_art_key, is_he_aac_mime, resolve_art_url,
};
use serde_json::{Value, json};

pub(crate) const PRIVATE: &str = "account";
pub(crate) const PUBLIC: &str = "public";

pub(crate) fn track_scope(track: &ScTrack) -> &'static str {
    if track.is_private() { PRIVATE } else { PUBLIC }
}

pub(crate) fn playlist_scope(pl: &ScPlaylist) -> &'static str {
    if pl.is_private() { PRIVATE } else { PUBLIC }
}

fn parse_year(date: Option<&str>) -> Option<u32> {
    date?.get(..4)?.parse::<u32>().ok().filter(|y| *y > 0)
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Label release date first; `display_date` is the public release date the
/// uploader set and falls back to the upload time on `SoundCloud`'s side.
fn release_date(track: &ScTrack) -> Option<&str> {
    non_empty(
        track
            .publisher_metadata
            .as_ref()
            .and_then(|m| m.release_date.as_deref()),
    )
    .or_else(|| non_empty(track.release_date.as_deref()))
    .or_else(|| non_empty(track.display_date.as_deref()))
    .or_else(|| non_empty(track.created_at.as_deref()))
}

/// `2018-11-30T00:00:00Z` and `2018/11/30 00:00:00 +0000` both become
/// `2018-11-30`; anything else is dropped.
fn calendar_date(raw: &str) -> Option<String> {
    let head = raw.get(..10)?.replace('/', "-");
    let parts: Vec<&str> = head.split('-').collect();
    let ok = parts.len() == 3
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then_some(head)
}

/// Stable credit id for a publisher artist string that has no `SoundCloud` user.
fn publisher_artist_id(name: &str) -> String {
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    format!("soundcloud~a.{}", slug.trim_matches('-'))
}

fn track_artists(track: &ScTrack) -> Vec<Value> {
    let publisher = non_empty(
        track
            .publisher_metadata
            .as_ref()
            .and_then(|m| m.artist.as_deref()),
    );
    match (publisher, &track.user) {
        (Some(name), _) => vec![json!({ "id": publisher_artist_id(name), "name": name })],
        (None, Some(u)) if !u.username.is_empty() => {
            vec![json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username })]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn track_to_wire(track: &ScTrack, art_base: &str, scope: &str) -> Value {
    let native = encode_track_native(track.id, track.secret_token.as_deref());
    let title = track
        .title
        .clone()
        .unwrap_or_else(|| format!("Track {}", track.id));
    let artists = track_artists(track);
    let uploader = track
        .user
        .as_ref()
        .filter(|u| !u.username.is_empty())
        .map(|u| json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username }));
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

    let is_preview = track.is_preview();
    let duration_ms = track.full_duration.or(track.duration);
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
        "year": parse_year(release_date(track)),
        "release_date": release_date(track).and_then(calendar_date),
        "uploader": uploader,
        "delivery": delivery,
        "scope": scope,
        "preview_only": is_preview,
        "preview_duration_ms": if is_preview { track.duration } else { None },
        "restriction": if is_preview { Some("preview_only") } else { None },
        "playable_formats": if is_preview {
            Vec::new()
        } else {
            playable_format_labels(&track.media.transcodings)
        }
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
        "year": parse_year(
            non_empty(pl.release_date.as_deref())
                .or_else(|| non_empty(pl.display_date.as_deref()))
                .or_else(|| non_empty(pl.created_at.as_deref()))
        ),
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
