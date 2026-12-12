//! Synthetic Yandex Music JSON payloads and an `encraw` media object
//! (deterministic plaintext, AES-128-CTR with a zero counter block).

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use serde_json::{Value, json};
use std::fmt::Write as _;

pub(crate) const MEDIA_KEY: [u8; 16] = *b"mock-media-key-1";
pub(crate) const MEDIA_SIZE: usize = 400_000;

pub(crate) fn media_key_hex() -> String {
    MEDIA_KEY.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

pub(crate) fn plain_byte(pos: usize) -> u8 {
    u8::try_from((pos.wrapping_mul(131) ^ (pos >> 7)) % 251).unwrap_or(0)
}

pub(crate) fn plain_media() -> Vec<u8> {
    let mut out: Vec<u8> = (0..MEDIA_SIZE).map(plain_byte).collect();
    if let Some(head) = out.get_mut(..4) {
        head.copy_from_slice(b"fLaC");
    }
    out
}

pub(crate) fn encrypted_media() -> Vec<u8> {
    let mut data = plain_media();
    let mut cipher = ctr::Ctr128BE::<Aes128>::new(&MEDIA_KEY.into(), &[0_u8; 16].into());
    cipher.apply_keystream(&mut data);
    data
}

fn set(v: &mut Value, key: &str, val: Value) {
    if let Some(map) = v.as_object_mut() {
        map.insert(key.to_owned(), val);
    }
}

fn cover(tag: &str) -> String {
    format!("music-avatars.music.yandex.net/get-music-content/1000/{tag}/%%")
}

pub(crate) fn album_json(id: u64) -> Value {
    json!({
        "id": id,
        "title": format!("Synthetic Album {id}"),
        "year": 2021,
        "coverUri": cover(&format!("al{id}")),
        "trackCount": 3,
        "artists": [{ "id": 7, "name": "Synthetic Artist" }],
        "genre": "ambient",
        "labels": [{ "id": 1, "name": "Synthetic Records" }, "Second Label"],
        "releaseDate": "2021-03-05T00:00:00+03:00",
        "type": "single",
        "likesCount": 321
    })
}

pub(crate) fn track_json(id: u64) -> Value {
    let mut t = json!({
        "id": id.to_string(),
        "title": format!("Synthetic Track {id}"),
        "durationMs": 180_000 + id,
        "available": true,
        "availableForPremiumUsers": true,
        "artists": [{ "id": 7, "name": "Synthetic Artist" }],
        "albums": [album_json(55)],
        "coverUri": cover(&format!("t{id}")),
    });
    if let Some(a) = t.get_mut("albums").and_then(|a| a.get_mut(0)) {
        set(
            a,
            "trackPosition",
            json!({ "volume": 1, "index": id % 100 }),
        );
    }
    match id {
        101 => {
            set(&mut t, "contentWarning", json!("explicit"));
            set(&mut t, "r128", json!({ "i": -8.5, "tp": 0.97 }));
            let lyrics = json!({ "hasAvailableSyncLyrics": true, "hasAvailableTextLyrics": true });
            set(&mut t, "lyricsInfo", lyrics);
        }
        107 => {
            set(&mut t, "previewDurationMs", json!(30_000));
            set(&mut t, "availableFullWithoutPermission", json!(false));
        }
        103 | 104 => set(&mut t, "available", json!(false)),
        105 => {
            set(&mut t, "available", json!(false));
            set(&mut t, "availableForPremiumUsers", json!(false));
            set(&mut t, "error", json!("not-available"));
        }
        _ => {}
    }
    if id == 103 {
        set(&mut t, "availableForPremiumUsers", json!(false));
    }
    t
}

pub(crate) fn envelope(result: &Value) -> String {
    json!({ "invocationInfo": { "req-id": "mock" }, "result": result }).to_string()
}

pub(crate) fn search_json() -> Value {
    json!({
        "tracks": {
            "results": [track_json(101), track_json(102), track_json(103)],
            "total": 3, "perPage": 10
        },
        "albums": { "results": [album_json(55)], "total": 1, "perPage": 10 },
        "artists": {
            "results": [{ "id": 7, "name": "Synthetic Artist", "cover": { "uri": cover("ar7") } }],
            "total": 1, "perPage": 10
        }
    })
}

pub(crate) fn playlist_json(with_tracks: bool) -> Value {
    let mut pl = json!({
        "kind": 1003,
        "title": "Synthetic Mix",
        "owner": { "uid": 42, "login": "demo", "name": "Demo User" },
        "trackCount": 4,
        "durationMs": 720_000,
        "visibility": "private",
        "revision": 7,
        "description": "Synthetic mix description",
        "cover": { "uri": cover("pl1003") }
    });
    if with_tracks {
        set(
            &mut pl,
            "tracks",
            json!([
                { "id": 101, "track": track_json(101) },
                { "id": "102", "albumId": 55 },
                { "id": 9999 },
                { "id": 103 }
            ]),
        );
    }
    pl
}

/// Tracks section of `perPage` 2 over 5 results, honouring `page`.
pub(crate) fn paged_search_json(page: u64) -> Value {
    let ids: Vec<Value> = (0..2)
        .map(|i| 101 + page * 2 + i)
        .filter(|id| *id <= 105)
        .map(track_json)
        .collect();
    json!({ "tracks": { "results": ids, "total": 5, "perPage": 2 } })
}

pub(crate) fn album_with_tracks_json() -> Value {
    let mut al = album_json(55);
    set(
        &mut al,
        "volumes",
        json!([[track_json(101), track_json(102)], [track_json(106)]]),
    );
    al
}

pub(crate) fn likes_json() -> Value {
    json!({ "library": { "uid": 42, "revision": 9, "tracks": [
        { "id": "102", "albumId": "55", "timestamp": "2026-01-01T00:00:00+00:00" },
        { "id": "101", "albumId": "55", "timestamp": "2025-01-01T00:00:00+00:00" }
    ] } })
}

pub(crate) fn download_info(track_id: &str, base: &str) -> Option<Value> {
    let info = match track_id {
        "101" => json!({
            "trackId": track_id, "quality": "lossless", "codec": "flac", "bitrate": 0,
            "transport": "encraw", "key": media_key_hex(),
            "urls": [format!("{base}/media/{track_id}.flac")], "gain": false
        }),
        "102" => json!({
            "trackId": "102", "quality": "hq", "codec": "mp3", "bitrate": 320,
            "transport": "raw", "url": format!("{base}/media/102.mp3")
        }),
        "107" => json!({
            "trackId": "107", "quality": "preview", "codec": "mp3", "bitrate": 128,
            "transport": "raw", "url": format!("{base}/media/107.mp3")
        }),
        _ => return None,
    };
    Some(json!({ "downloadInfo": info }))
}
