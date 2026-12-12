//! Synthetic TIDAL catalog: tracks, albums, artists, playlists, playback
//! manifests and deterministic media bytes. No real ids or URLs.

use serde_json::{Value, json};

pub(crate) const CLIENT_ID: &str = "byoc-client-test";
pub(crate) const GOOD_ACCESS: &str = "at-good";
pub(crate) const REFRESHED_ACCESS: &str = "at-2";
/// Valid token of a second account whose plan has no streaming rights.
pub(crate) const UNENTITLED_ACCESS: &str = "at-unentitled";
pub(crate) const GOOD_REFRESH: &str = "rt-good";
pub(crate) const USER: u64 = 77;
pub(crate) const PL_PUBLIC: &str = "aaaaaaaa-1111-2222-3333-444444444444";
pub(crate) const PL_MINE: &str = "bbbbbbbb-1111-2222-3333-444444444444";
pub(crate) const COVER: &str = "ab12cd34-0000-1111-2222-333344445555";
pub(crate) const SEG_INIT: usize = 1_000;
pub(crate) const SEG_LEN: usize = 120_000;

pub(crate) fn media_size(q: &str) -> usize {
    match q {
        "HI_RES_LOSSLESS" => 330_000,
        "LOSSLESS" => 310_000,
        _ => 300_000,
    }
}

pub(crate) fn media(tid: u64, q: &str) -> Vec<u8> {
    let salt = usize::try_from(tid).unwrap_or(0) + q.len();
    (0..media_size(q))
        .map(|i| u8::try_from((i * 7 + i / 251 + salt) % 256).unwrap_or(0))
        .collect()
}

/// `[start, end)` of a DASH part inside the full blob.
pub(crate) fn segment(part: &str, total: usize) -> Option<(usize, usize)> {
    if part == "init" {
        return Some((0, SEG_INIT));
    }
    let n: usize = part.parse().ok().filter(|n| (1..=3).contains(n))?;
    let start = SEG_INIT + (n - 1) * SEG_LEN;
    let end = if n == 3 { total } else { start + SEG_LEN };
    Some((start, end))
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                let idx = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                out.push(char::from(A.get(idx).copied().unwrap_or(b'A')));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn artist_ref(id: u64, kind: &str) -> Value {
    json!({ "id": id, "name": artist_name(id), "type": kind })
}

fn artist_name(id: u64) -> &'static str {
    match id {
        4001 => "Synth Artist",
        4002 => "Similar Synth",
        _ => "Guest Voice",
    }
}

/// Best quality each synthetic track advertises.
pub(crate) fn track_max(id: u64) -> Option<&'static str> {
    match id {
        2001 | 2003 | 2004 | 2005 | 2006 => Some("HI_RES_LOSSLESS"),
        2002 => Some("LOSSLESS"),
        2007 => Some("HIGH"),
        _ => None,
    }
}

pub(crate) fn track(id: u64) -> Value {
    let Some(max) = track_max(id) else {
        return Value::Null;
    };
    let tags = match max {
        "HI_RES_LOSSLESS" => json!(["LOSSLESS", "HIRES_LOSSLESS"]),
        "LOSSLESS" => json!(["LOSSLESS"]),
        _ => json!([]),
    };
    let (vol, num) = match id {
        2003 => (2, 1),
        2002 => (1, 2),
        _ => (1, 1),
    };
    let mut t = json!({
        "id": id, "title": format!("Synth Track {id}"), "version": null, "duration": 200,
        "trackNumber": num, "volumeNumber": vol, "isrc": format!("TDSYN24{id:05}"),
        "explicit": id == 2002, "audioQuality": if max == "HI_RES_LOSSLESS" { "LOSSLESS" } else { max },
        "mediaMetadata": { "tags": tags }, "replayGain": -9.5, "peak": 0.98,
        "bpm": null, "key": null, "keyScale": null, "copyright": "\u{2117} 2024 Synth Label",
        "allowStreaming": true, "streamReady": true,
        "artists": [artist_ref(4001, "MAIN")],
        "album": { "id": 3001, "title": "Synth Album", "cover": COVER },
        "url": format!("http://www.tidal.invalid/track/{id}")
    });
    if id == 2001
        && let Some(m) = t.as_object_mut()
    {
        m.insert("title".into(), json!("Hi Res Opener"));
        m.insert("version".into(), json!("Extended Mix"));
        m.insert("bpm".into(), json!(124));
        m.insert("key".into(), json!("FSharp"));
        m.insert("keyScale".into(), json!("MINOR"));
        m.insert(
            "artists".into(),
            json!([artist_ref(4001, "MAIN"), artist_ref(4003, "FEATURED")]),
        );
    }
    t
}

pub(crate) fn album() -> Value {
    json!({
        "id": 3001, "title": "Synth Album", "duration": 600, "numberOfTracks": 3,
        "numberOfVolumes": 2, "releaseDate": "2024-03-15", "copyright": "\u{2117} 2024 Synth Label",
        "type": "ALBUM", "upc": "0600000000099", "cover": COVER, "explicit": false,
        "audioQuality": "LOSSLESS", "mediaMetadata": { "tags": ["LOSSLESS", "HIRES_LOSSLESS"] },
        "artists": [artist_ref(4001, "MAIN")], "artist": artist_ref(4001, "MAIN")
    })
}

pub(crate) fn artist(id: u64) -> Value {
    json!({ "id": id, "name": artist_name(id), "picture": "cd34ef56-aaaa-bbbb-cccc-ddddeeeeffff" })
}

pub(crate) fn playlist(uuid: &str) -> Value {
    let public = uuid == PL_PUBLIC;
    json!({
        "uuid": uuid, "title": if public { "Editorial Synth" } else { "My Mix" },
        "description": if public { "Hand picked" } else { "" },
        "numberOfTracks": if public { 2 } else { 3 }, "duration": 400,
        "squareImage": "ef560000-1111-2222-3333-444455556666",
        "publicPlaylist": public, "type": if public { "EDITORIAL" } else { "USER" },
        "creator": { "id": if public { 0 } else { USER } }
    })
}

pub(crate) fn playlist_tracks(uuid: &str) -> Vec<u64> {
    if uuid == PL_PUBLIC {
        vec![2001, 2002]
    } else {
        vec![2002, 2007, 2001]
    }
}

/// `{items: [{item, type}], totalNumberOfItems}` over a slice.
pub(crate) fn page(all: &[Value], offset: usize, limit: usize, wrap: bool) -> Value {
    let items: Vec<Value> = all
        .iter()
        .skip(offset)
        .take(limit)
        .map(|v| {
            if wrap {
                json!({ "type": "track", "item": v, "created": "2024-05-01T00:00:00.000+0000" })
            } else {
                v.clone()
            }
        })
        .collect();
    json!({ "items": items, "totalNumberOfItems": all.len(), "offset": offset, "limit": limit })
}

pub(crate) fn search(types: &str, offset: usize, limit: usize) -> Value {
    let mut out = serde_json::Map::new();
    let tracks: Vec<Value> = (2001..=2007).map(track).collect();
    for (name, list) in [
        ("TRACKS", tracks),
        ("ALBUMS", vec![album()]),
        ("ARTISTS", vec![artist(4001)]),
        ("PLAYLISTS", vec![playlist(PL_PUBLIC)]),
    ] {
        if types.split(',').any(|t| t == name) {
            out.insert(name.to_ascii_lowercase(), page(&list, offset, limit, false));
        }
    }
    Value::Object(out)
}

fn bts(mime: &str, codecs: &str, enc: &str, url: &str) -> (String, String) {
    let m = json!({ "mimeType": mime, "codecs": codecs, "encryptionType": enc, "urls": [url] });
    (
        "application/vnd.tidal.bts".into(),
        b64(m.to_string().as_bytes()),
    )
}

fn mpd(body: &str) -> (String, String) {
    let xml = format!(
        "<?xml version='1.0'?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" mediaPresentationDuration=\"PT3M20S\"><Period><AdaptationSet mimeType=\"audio/mp4\">{body}</AdaptationSet></Period></MPD>"
    );
    ("application/dash+xml".into(), b64(xml.as_bytes()))
}

/// `playbackinfo` for `tid` at quality `want`, capped at the track's best.
pub(crate) fn playback(base: &str, tid: u64, want: &str) -> Option<Value> {
    let order = ["LOW", "HIGH", "LOSSLESS", "HI_RES_LOSSLESS"];
    let rank = |q: &str| order.iter().position(|x| *x == q).unwrap_or(0);
    let max = track_max(tid)?;
    let got = if rank(want) > rank(max) { max } else { want };
    let url = format!("{base}/media/{tid}/{got}/full?token=synthetic");
    let (mime, manifest) = match (tid, got) {
        (2005, _) => bts("audio/flac", "flac", "OLD_AES", &url),
        (2006, _) => mpd(
            "<ContentProtection schemeIdUri=\"urn:mpeg:dash:mp4protection:2011\" value=\"cenc\"/><Representation id=\"a\" codecs=\"flac\"/>",
        ),
        (2001, "HI_RES_LOSSLESS") => mpd(&format!(
            "<Representation id=\"FLAC,96000,24\" codecs=\"flac\" bandwidth=\"2500000\" audioSamplingRate=\"96000\"><SegmentTemplate timescale=\"96000\" initialization=\"{base}/media/{tid}/{got}/init?token=a&amp;x=1\" media=\"{base}/media/{tid}/{got}/$Number$?token=a\" startNumber=\"1\"><SegmentTimeline><S d=\"384000\" r=\"1\"/><S d=\"200000\"/></SegmentTimeline></SegmentTemplate></Representation>"
        )),
        (2002, "LOSSLESS") => mpd(&format!(
            "<Representation id=\"FLAC,44100,16\" codecs=\"flac\" audioSamplingRate=\"44100\"><BaseURL>{url}</BaseURL></Representation>"
        )),
        (_, "HIGH" | "LOW") => bts("audio/mp4", "mp4a.40.2", "NONE", &url),
        _ => bts("audio/flac", "flac", "NONE", &url),
    };
    let (depth, rate) = match got {
        "HI_RES_LOSSLESS" if tid == 2003 => (Some(24), Some(192_000)),
        "HI_RES_LOSSLESS" => (Some(24), Some(96_000)),
        "LOSSLESS" => (Some(16), Some(44_100)),
        _ => (None, Some(44_100)),
    };
    Some(json!({
        "trackId": tid, "assetPresentation": if tid == 2004 { "PREVIEW" } else { "FULL" },
        "audioMode": "STEREO", "audioQuality": got, "manifestMimeType": mime,
        "manifestHash": "synthetic", "manifest": manifest, "bitDepth": depth, "sampleRate": rate
    }))
}
