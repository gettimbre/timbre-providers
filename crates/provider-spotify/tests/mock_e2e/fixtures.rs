//! Synthetic Spotify Web API objects (February 2026 shapes) and a synthetic
//! Spotify Ogg file: 167-byte prefix, `OggS`, deterministic payload.

use serde_json::{Value, json};

pub(crate) const T_OK: &str = "TrackPlayable000000001";
pub(crate) const T_TWO: &str = "TrackPlayable000000002";
pub(crate) const T_GEO: &str = "TrackGeoBlocked0000003";
pub(crate) const T_PREMIUM: &str = "TrackPremiumOnly000004";
pub(crate) const T_GONE: &str = "TrackDoesNotExist00005";
pub(crate) const T_FREE_AUDIO: &str = "TrackFreeAccount000006";
pub(crate) const T_DRM: &str = "TrackOnlyDrmFiles00007";
pub(crate) const AL: &str = "AlbumSynthetic00000001";
pub(crate) const AL_LONG: &str = "AlbumSynthetic00000002";
pub(crate) const AR: &str = "ArtistSynthetic0000001";
pub(crate) const AR2: &str = "ArtistSynthetic0000002";
pub(crate) const PL_PRIVATE: &str = "PlaylistPrivate0000001";
pub(crate) const PL_PUBLIC: &str = "PlaylistPublic00000002";
pub(crate) const AUDIO_SIZE: usize = 700_000;

pub(crate) fn audio_file() -> Vec<u8> {
    let mut d: Vec<u8> = (0..AUDIO_SIZE)
        .map(|i| u8::try_from((i * 13 + i / 509) % 256).unwrap_or(0))
        .collect();
    if let Some(p) = d.get_mut(167..171) {
        p.copy_from_slice(b"OggS");
    }
    d
}

fn image(tag: &str, w: u32) -> Value {
    json!({ "url": format!("https://i.scdn.co/image/ab67616d{w:08}{tag}"), "width": w, "height": w })
}

pub(crate) fn artist(id: &str) -> Value {
    json!({
        "id": id, "name": format!("Artist {}", id.chars().last().unwrap_or('0')), "type": "artist",
        "genres": ["ambient", "drone"],
        "images": [image("ar", 160), image("ar", 640)],
        "external_urls": { "spotify": format!("https://open.spotify.com/artist/{id}") }
    })
}

fn album_simple() -> Value {
    json!({
        "id": AL, "name": "Synthetic Album", "album_type": "album", "total_tracks": 3,
        "release_date": "2024-05-17", "release_date_precision": "day",
        "images": [image("aa", 64), image("aa", 640), image("aa", 300)],
        "artists": [artist(AR)],
        "external_urls": { "spotify": format!("https://open.spotify.com/album/{AL}") }
    })
}

pub(crate) fn track(id: &str) -> Value {
    let n = u32::from(id.as_bytes().last().copied().unwrap_or(b'0') - b'0');
    let mut t = json!({
        "id": id, "type": "track", "name": format!("Synthetic Track {n}"),
        "artists": [artist(AR), artist(AR2)],
        "album": album_simple(),
        "duration_ms": 200_000 + n, "explicit": n == 1,
        "track_number": n, "disc_number": 1,
        "external_ids": { "isrc": format!("QZSYN26000{n:02}") },
        "external_urls": { "spotify": format!("https://open.spotify.com/track/{id}") },
        "is_playable": true, "is_local": false
    });
    let restrict = match id {
        T_GEO => Some("market"),
        T_PREMIUM => Some("product"),
        _ => None,
    };
    if let (Some(reason), Some(m)) = (restrict, t.as_object_mut()) {
        m.insert("is_playable".into(), json!(false));
        m.insert("restrictions".into(), json!({ "reason": reason }));
    }
    t
}

pub(crate) fn album_full() -> Value {
    let mut a = album_simple();
    if let Some(m) = a.as_object_mut() {
        m.insert("genres".into(), json!(["ambient"]));
        m.insert("external_ids".into(), json!({ "upc": "000000000017" }));
        m.insert(
            "copyrights".into(),
            json!([{ "text": "(P) 2024 Synthetic", "type": "P" }]),
        );
        let tracks: Vec<Value> = [T_OK, T_TWO, T_GEO]
            .iter()
            .map(|id| {
                let mut t = track(id);
                if let Some(o) = t.as_object_mut() {
                    o.remove("album");
                }
                t
            })
            .collect();
        m.insert(
            "tracks".into(),
            json!({ "items": tracks, "total": 3, "next": null }),
        );
    }
    a
}

pub(crate) fn playlist(id: &str) -> Value {
    let public = id == PL_PUBLIC;
    json!({
        "id": id, "name": if public { "Public Mix" } else { "Private Mix" },
        "description": "synthetic", "public": public, "collaborative": false,
        "owner": { "id": "mockuser", "display_name": "Mock User" },
        "images": [{ "url": "https://mosaic.scdn.co/640/aa/bb", "width": 640 }],
        "items": { "total": 2 },
        "external_urls": { "spotify": format!("https://open.spotify.com/playlist/{id}") }
    })
}

pub(crate) fn paging(items: &[Value], total: usize, next: bool) -> Value {
    json!({ "items": items, "total": total, "next": if next { json!("https://api.spotify.com/v1/next") } else { Value::Null } })
}

/// Album whose embedded first track page is short, so the rest is paged.
pub(crate) fn album_long() -> Value {
    let mut a = album_full();
    if let Some(m) = a.as_object_mut() {
        m.insert("id".into(), json!(AL_LONG));
        m.insert("album_type".into(), json!("single"));
        m.insert("release_date".into(), json!("1999-01-01"));
        m.insert("release_date_precision".into(), json!("year"));
        m.insert("label".into(), json!("Synthetic Records"));
        if let Some(t) = m.get_mut("tracks").and_then(Value::as_object_mut) {
            if let Some(items) = t.get_mut("items").and_then(Value::as_array_mut) {
                items.truncate(2);
            }
            t.insert("next".into(), json!("https://api.spotify.com/v1/next"));
        }
    }
    a
}
