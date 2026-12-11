//! Mapping `SoundCloud` API v2 track/playlist models into `timbre-provider-v1`
//! wire JSON items.

use crate::meta::{calendar_date, extra_fields, formats, non_empty, track_credits, user_credit};
use crate::model::{
    ScPlaylist, ScTrack, ScTranscoding, ScUser, encode_playlist_native, encode_track_native,
    extract_art_key, is_he_aac_mime, preset_kbps, resolve_art_url,
};
use serde_json::{Map, Value, json};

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

fn set_release_date(pl: &ScPlaylist) -> Option<&str> {
    non_empty(pl.release_date.as_deref())
        .or_else(|| non_empty(pl.published_at.as_deref()))
        .or_else(|| non_empty(pl.display_date.as_deref()))
        .or_else(|| non_empty(pl.created_at.as_deref()))
}

fn art_of(
    primary: Option<&str>,
    user: Option<&ScUser>,
    art_base: &str,
) -> (Option<String>, Option<String>) {
    let key = primary.and_then(extract_art_key).or_else(|| {
        user.and_then(|u| u.avatar_url.as_deref())
            .and_then(extract_art_key)
    });
    let url = key.as_deref().and_then(|k| resolve_art_url(art_base, k));
    (key, url)
}

/// Typed metadata keys must never be `null`, so absent values are dropped.
fn merge(mut base: Value, extra: Map<String, Value>) -> Value {
    if let Some(m) = base.as_object_mut() {
        m.extend(extra);
        m.retain(|_, v| !v.is_null());
    }
    base
}

pub(crate) fn track_to_wire(track: &ScTrack, art_base: &str, scope: &str) -> Value {
    let native = encode_track_native(track.id, track.secret_token.as_deref());
    let title = track
        .title
        .clone()
        .unwrap_or_else(|| format!("Track {}", track.id));
    let uploader = track
        .user
        .as_ref()
        .filter(|u| !u.username.is_empty())
        .map(|u| json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username }));
    let (art_key, art_url) = art_of(track.artwork_url.as_deref(), track.user.as_ref(), art_base);
    let is_preview = track.is_preview();
    let full_duration_ms = track.full_duration.or(track.duration);
    // A preview plays only the snippet, so its own length is `duration`.
    let duration_ms = if is_preview {
        track.duration.or(full_duration_ms)
    } else {
        full_duration_ms
    };
    let playable = |p: &str| {
        track
            .media
            .transcodings
            .iter()
            .any(|t| !t.snipped && t.format.protocol == p)
    };
    let delivery = if playable("hls") || !playable("progressive") {
        "timed"
    } else {
        "bytes"
    };
    let publisher = track.publisher_metadata.as_ref();
    let text = |f: fn(&crate::model::ScPublisherMeta) -> Option<&String>| {
        publisher
            .and_then(f)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let date = release_date(track);
    let mut extra = Map::new();
    extra_fields(&track.extra, &mut extra);
    if !extra.contains_key("label")
        && let Some(publisher) = text(|m| m.publisher.as_ref())
    {
        extra.insert("label".into(), json!(publisher));
    }
    if let Some(upc) = text(|m| m.upc_or_ean.as_ref()) {
        extra.insert("upc".into(), json!(upc));
    }
    let base = json!({
        "id": format!("soundcloud~{native}"),
        "native": native,
        "kind": "track",
        "title": title,
        "artists": track_credits(track),
        "album_name": text(|m| m.album_title.as_ref()),
        "duration_ms": duration_ms,
        "isrc": text(|m| m.isrc.as_ref()),
        "art_key": art_key,
        "art_url": art_url,
        "explicit": publisher.and_then(|m| m.explicit),
        "year": parse_year(date),
        "release_date": date.and_then(calendar_date),
        "uploader": uploader,
        "delivery": delivery,
        "scope": scope,
        "preview": { "is_preview": is_preview, "full_duration_ms": full_duration_ms },
        "restriction": if is_preview { Some("preview_only") } else { None },
        "formats": if is_preview { Vec::new() } else { formats(&track.media.transcodings) },
        "playable_formats": if is_preview {
            Vec::new()
        } else {
            playable_format_labels(&track.media.transcodings)
        }
    });
    merge(base, extra)
}

fn album_type(pl: &ScPlaylist) -> Option<String> {
    let t = pl.set_type.as_deref()?.trim().to_ascii_lowercase();
    matches!(t.as_str(), "album" | "ep" | "single" | "compilation").then_some(t)
}

pub(crate) fn playlist_to_wire(pl: &ScPlaylist, art_base: &str, scope: &str) -> Value {
    let native = encode_playlist_native(pl.id, pl.secret_token.as_deref());
    let album_type = album_type(pl);
    let kind = if pl.is_album == Some(true) || album_type.is_some() {
        "album"
    } else {
        "playlist"
    };
    let artists: Vec<Value> = pl
        .user
        .iter()
        .filter(|u| !u.username.is_empty())
        .map(|u| user_credit(u, "main"))
        .collect();
    let first_art = pl.tracks.first().and_then(|t| t.artwork_url.as_deref());
    let (art_key, art_url) = art_of(
        pl.artwork_url.as_deref().or(first_art),
        pl.user.as_ref(),
        art_base,
    );
    let date = set_release_date(pl);
    let mut extra = Map::new();
    extra_fields(&pl.extra, &mut extra);
    let base = json!({
        "id": format!("soundcloud~{native}"),
        "native": native,
        "kind": kind,
        "title": pl.title,
        "artists": artists,
        "duration_ms": pl.duration,
        "art_key": art_key,
        "art_url": art_url,
        "year": parse_year(date),
        "release_date": if kind == "album" { date.and_then(calendar_date) } else { None },
        "album_type": album_type,
        "track_count": pl.track_count.or_else(|| u64::try_from(pl.tracks.len()).ok().filter(|n| *n > 0)),
        "delivery": "timed",
        "scope": scope
    });
    merge(base, extra)
}

pub(crate) fn user_to_wire(u: &ScUser, art_base: &str) -> Value {
    let (art_key, art_url) = art_of(None, Some(u), art_base);
    let title = non_empty(u.full_name.as_deref())
        .filter(|_| u.username.is_empty())
        .unwrap_or(&u.username);
    let base = json!({
        "id": format!("soundcloud~u.{}", u.id),
        "native": format!("u.{}", u.id),
        "kind": "artist",
        "title": title,
        "artists": [],
        "art_key": art_key,
        "art_url": art_url,
        "description": non_empty(u.description.as_deref()),
        "permalink_url": non_empty(u.permalink_url.as_deref()),
        "like_count": u.followers_count,
        "delivery": "timed",
        "scope": PUBLIC
    });
    merge(base, Map::new())
}

/// Label artist with no `SoundCloud` account; `name` comes from track metadata.
pub(crate) fn label_artist_wire(slug: &str, name: &str) -> Value {
    json!({
        "id": format!("soundcloud~a.{slug}"),
        "native": format!("a.{slug}"),
        "kind": "artist",
        "title": name,
        "artists": [],
        "delivery": "timed",
        "scope": PUBLIC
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
        "scope": PRIVATE
    })
}

fn playable_format_labels(transcodings: &[ScTranscoding]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tc in transcodings.iter().filter(|t| !t.snipped) {
        let mime = tc.format.mime_type.to_ascii_lowercase();
        let base = mime.split(';').next().unwrap_or("").trim();
        let (stem, default) = match tc.format.protocol.as_str() {
            "hls" if base == "audio/mp4" && !is_he_aac_mime(&mime) => ("aac_hls", 160),
            "hls" if base == "audio/mpeg" => ("mp3_hls", 128),
            "progressive" if base == "audio/mpeg" => ("mp3_prog", 128),
            _ => continue,
        };
        let label = format!("{stem}_{}", preset_kbps(&tc.preset).unwrap_or(default));
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_keep_snippet_length_and_label_falls_back_to_publisher() -> serde_json::Result<()> {
        let snip: ScTrack = serde_json::from_value(json!({
            "id": 1, "title": "Go+ Track", "duration": 30_000, "full_duration": 214_000,
            "policy": "SNIP", "publisher_metadata": { "publisher": "Label Co" }
        }))?;
        let w = track_to_wire(&snip, "https://i1.sndcdn.com", PUBLIC);
        assert_eq!(w.get("duration_ms"), Some(&json!(30_000)));
        assert_eq!(
            w.get("preview"),
            Some(&json!({ "is_preview": true, "full_duration_ms": 214_000 }))
        );
        assert_eq!(w.get("label"), Some(&json!("Label Co")));

        let full: ScTrack = serde_json::from_value(json!({
            "id": 2, "title": "Free Track", "duration": 214_000, "full_duration": 214_000,
            "label_name": "Own Label", "publisher_metadata": { "publisher": "Label Co" }
        }))?;
        let w = track_to_wire(&full, "https://i1.sndcdn.com", PUBLIC);
        assert_eq!(w.get("duration_ms"), Some(&json!(214_000)));
        assert_eq!(w.pointer("/preview/is_preview"), Some(&json!(false)));
        assert_eq!(w.get("label"), Some(&json!("Own Label")));
        Ok(())
    }
}
