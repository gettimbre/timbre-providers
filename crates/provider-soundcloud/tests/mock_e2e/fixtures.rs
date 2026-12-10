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
