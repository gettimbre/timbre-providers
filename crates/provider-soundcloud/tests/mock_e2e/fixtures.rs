//! Synthetic API v2 JSON fixture payloads and `CloudFront` policy encoder.

use crate::mock_server::PRIVATE_SECRET;
use serde_json::{Value, json};

const CF_B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-~";

pub(crate) fn playlist_501_json(base: &str) -> String {
    let mut tracks = Vec::with_capacity(60);
    for id in 1_000_u64..1_005 {
        tracks.push(track_json(id, &format!("Full Track {id}"), base));
    }
    for id in 1_005_u64..1_059 {
        tracks.push(json!({ "id": id }));
    }
    tracks.push(json!({ "id": 9999 }));
    json!({
        "id": 501,
        "title": "Large Stub Playlist",
        "user": { "id": 42, "username": "demo_user" },
        "tracks": tracks
    })
    .to_string()
}

pub(crate) fn track_json(id: u64, title: &str, base: &str) -> Value {
    let art = if id == 102 {
        "https://a1.sndcdn.com/images/default_avatar_large.png"
    } else {
        "https://i3.sndcdn.com/artworks-00012345-abcd-large.jpg"
    };
    json!({
        "kind": "track",
        "id": id,
        "title": title,
        "duration": 180_000,
        "full_duration": 180_000,
        "artwork_url": art,
        "created_at": "2025-05-01T00:00:00Z",
        "policy": "ALLOW",
        "access": "playable",
        "streamable": true,
        "track_authorization": "auth-tok-fresh",
        "user": { "id": 7, "username": "Demo Artist" },
        "genre": "Ambient",
        "tag_list": "drone \"field recording\" ambient",
        "playback_count": 1_000 + id,
        "likes_count": 10 + id,
        "permalink_url": format!("https://soundcloud.invalid/demo/track-{id}"),
        "description": "Synthetic description",
        "label_name": "Synthetic Records",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/encrypted"),
                    "preset": "aac_160k",
                    "snipped": false,
                    "format": { "protocol": "encrypted-hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
                },
                {
                    "url": format!("{base}/media/he_aac"),
                    "preset": "aac_96k",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.5\"" }
                },
                {
                    "url": format!("{base}/media/prog_mp3"),
                    "preset": "mp3_0_1",
                    "snipped": false,
                    "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                },
                {
                    "url": format!("{base}/media/hls_mp3"),
                    "preset": "mp3_0_1",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mpeg" }
                },
                {
                    "url": format!("{base}/media/hls_aac"),
                    "preset": "aac_160k",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
                }
            ]
        }
    })
}

pub(crate) fn hls_mp3_only_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "HLS MP3 Fallback",
        "duration": 120_000,
        "policy": "ALLOW",
        "streamable": true,
        "track_authorization": "auth-tok-mp3",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/hls_mp3"),
                    "preset": "mp3_0_1",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mpeg" }
                }
            ]
        }
    })
}

pub(crate) fn prog_mp3_only_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "Prog MP3 Fallback",
        "duration": 150_000,
        "policy": "ALLOW",
        "streamable": true,
        "track_authorization": "auth-tok-prog",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/prog_mp3"),
                    "preset": "mp3_0_1",
                    "snipped": false,
                    "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                }
            ]
        }
    })
}

pub(crate) fn private_track_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "Private Track",
        "duration": 90_000,
        "policy": "ALLOW",
        "streamable": true,
        "secret_token": PRIVATE_SECRET,
        "track_authorization": "auth-tok-priv",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/private_aac"),
                    "preset": "aac_160k",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
                }
            ]
        }
    })
}

pub(crate) fn policy_track_json(id: u64, policy: &str, access: &str) -> Value {
    json!({
        "id": id,
        "title": "Policy Track",
        "duration": 30_000,
        "policy": policy,
        "access": access,
        "streamable": true,
        "media": { "transcodings": [] }
    })
}

pub(crate) fn encrypted_only_track_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "Encrypted Only",
        "duration": 200_000,
        "policy": "ALLOW",
        "streamable": true,
        "track_authorization": "auth-tok-enc",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/encrypted"),
                    "preset": "aac_160k",
                    "snipped": false,
                    "format": { "protocol": "encrypted-hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
                }
            ]
        }
    })
}

pub(crate) fn encode_cf_policy(epoch_secs: u64) -> String {
    let json = format!(
        "{{\"Statement\":[{{\"Condition\":{{\"DateLessThan\":{{\"AWS:EpochTime\":{epoch_secs}}}}}}}]}}"
    );
    let bytes = json.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes.get(i).copied().unwrap_or(0);
        let b1 = bytes.get(i + 1).copied();
        let b2 = bytes.get(i + 2).copied();
        let n0 = usize::from(b0 >> 2);
        let n1 = usize::from(((b0 & 0x03) << 4) | (b1.unwrap_or(0) >> 4));
        if let Some(&c) = CF_B64_TABLE.get(n0) {
            out.push(char::from(c));
        }
        if let Some(&c) = CF_B64_TABLE.get(n1) {
            out.push(char::from(c));
        }
        match (b1, b2) {
            (Some(v1), Some(v2)) => {
                let n2 = usize::from(((v1 & 0x0f) << 2) | (v2 >> 6));
                let n3 = usize::from(v2 & 0x3f);
                if let Some(&c) = CF_B64_TABLE.get(n2) {
                    out.push(char::from(c));
                }
                if let Some(&c) = CF_B64_TABLE.get(n3) {
                    out.push(char::from(c));
                }
            }
            (Some(v1), None) => {
                let n2 = usize::from((v1 & 0x0f) << 2);
                if let Some(&c) = CF_B64_TABLE.get(n2) {
                    out.push(char::from(c));
                }
                out.push('_');
            }
            (None, _) => {
                out.push('_');
                out.push('_');
            }
        }
        i += 3;
    }
    out
}

fn set(v: &mut Value, key: &str, val: Value) {
    if let Some(m) = v.as_object_mut() {
        m.insert(key.to_owned(), val);
    }
}

/// Go+ label preview: 30 s snippet, real length in `full_duration`.
pub(crate) fn snip_track_json(id: u64, base: &str) -> Value {
    let mut t = track_json(id, "Label Preview", base);
    set(&mut t, "duration", json!(30_000));
    set(&mut t, "full_duration", json!(245_000));
    set(&mut t, "policy", json!("SNIP"));
    set(&mut t, "access", json!("preview"));
    if let Some(tcs) = t
        .pointer_mut("/media/transcodings")
        .and_then(Value::as_array_mut)
    {
        for tc in tcs {
            set(tc, "snipped", json!(true));
        }
    }
    t
}

/// Upload by a label account crediting the real performer.
pub(crate) fn label_track_json(id: u64, base: &str) -> Value {
    let mut t = track_json(id, "Label Single", base);
    set(&mut t, "created_at", json!("2025-05-01T00:00:00Z"));
    set(&mut t, "display_date", json!("2019-03-01T00:00:00Z"));
    set(
        &mut t,
        "user",
        json!({ "id": 900, "username": "Big Label Uploads" }),
    );
    set(
        &mut t,
        "publisher_metadata",
        json!({ "artist": "Real Performer feat. Guest Star", "isrc": "QZSYN1900001", "release_date": "2018-11-30T00:00:00Z", "upc_or_ean": "0600000000017", "publisher": "Big Label Records" }),
    );
    set(&mut t, "label_name", Value::Null);
    t
}

pub(crate) fn private_playlist_json(base: &str) -> Value {
    json!({
        "id": 502,
        "title": "Private Drafts",
        "sharing": "private",
        "user": { "id": 42, "username": "demo_user" },
        "tracks": [track_json(101, "Draft One", base)]
    })
}

/// Likes paged by opaque `offset=cur-N` cursors two entries at a time; a
/// numeric offset is ignored like the real API does.
pub(crate) fn likes_page_json(
    query: &std::collections::HashMap<String, String>,
    base: &str,
) -> Value {
    let entries: Vec<Value> = [201_u64, 0, 202, 203, 0, 204, 205]
        .iter()
        .map(|id| {
            if *id == 0 {
                json!({ "playlist": { "id": 888, "title": "Ignored Liked Playlist" } })
            } else {
                json!({ "track": track_json(*id, &format!("Liked Track {id}"), base) })
            }
        })
        .collect();
    let start: usize = query
        .get("offset")
        .and_then(|o| o.strip_prefix("cur-"))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let page: Vec<Value> = entries.iter().skip(start).take(2).cloned().collect();
    let next = (start + 2 < entries.len()).then(|| {
        format!(
            "{base}/users/42/likes?offset=cur-{}&limit=2&linked_partitioning=1",
            start + 2
        )
    });
    json!({ "collection": page, "next_href": next })
}
