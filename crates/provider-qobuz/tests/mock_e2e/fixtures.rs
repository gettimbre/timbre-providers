//! Synthetic Qobuz catalog: ids, albums, tracks, artists, playlists and the
//! deterministic media bodies behind `track/getFileUrl`.

use serde_json::{Value, json};

pub(crate) const APP_ID: &str = "test-app-id";
pub(crate) const APP_SECRET: &str = "test-app-secret";
pub(crate) const GOOD_TOKEN: &str = "good-user-token";
/// A linked account without a streaming plan: every `getFileUrl` is a sample.
pub(crate) const FREE_TOKEN: &str = "free-user-token";
pub(crate) const ALBUM: &str = "alsynth01";

pub(crate) fn media_size(fid: u64) -> usize {
    300_000 + usize::try_from(fid).unwrap_or(0) * 1000
}

pub(crate) fn media(tid: u64, fid: u64) -> Vec<u8> {
    (0..media_size(fid))
        .map(|i| {
            u8::try_from((i * 13 + i / 97 + usize::try_from(tid + fid).unwrap_or(0)) % 256)
                .unwrap_or(0)
        })
        .collect()
}

fn image(tag: &str) -> Value {
    let url = |n: u32| format!("https://static.qobuz.invalid/images/covers/ab/cd/{tag}_{n}.jpg");
    json!({ "small": url(230), "thumbnail": url(50), "large": url(600) })
}

pub(crate) fn artist(id: u64) -> Value {
    let name = if id == 100 {
        "Synth Artist"
    } else {
        "Similar One"
    };
    json!({
        "id": id, "name": name, "albums_count": 1,
        "image": { "small": format!("https://static.qobuz.invalid/images/artists/covers/small/a{id}.jpg"),
                   "mega": format!("https://static.qobuz.invalid/images/artists/covers/mega/a{id}.jpg") },
        "biography": { "content": format!("<p>{name} makes <b>synthetic</b> music &amp; more.</p>") }
    })
}

fn album_summary() -> Value {
    json!({
        "id": ALBUM, "title": "Synth Album", "artist": { "id": 100, "name": "Synth Artist" },
        "artists": [{ "id": 100, "name": "Synth Artist", "roles": ["main-artist"] }],
        "label": { "id": 7, "name": "Synth Label" }, "genre": { "name": "Electronic" },
        "genres_list": ["Electronic", "Electronic\u{2192}Techno"], "upc": "0600000000099",
        "release_date_original": "2024-03-15", "release_type": "album", "tracks_count": 3,
        "media_count": 2, "duration": 600, "maximum_bit_depth": 24, "maximum_sampling_rate": 192,
        "parental_warning": false, "image": image(ALBUM),
        "description": "<p>Liner &amp; notes</p>"
    })
}

/// `(track id, title, bits, kHz, disc, number)`.
const TRACKS: [(u64, &str, u64, f64, u64, u64); 6] = [
    (1001, "Hi Res Opener", 24, 192.0, 1, 1),
    (1002, "Studio Master", 24, 96.0, 1, 2),
    (1003, "CD Quality", 16, 44.1, 2, 1),
    (1004, "Sample Only", 24, 96.0, 2, 2),
    (1005, "Region Locked", 16, 44.1, 2, 3),
    (1006, "Withdrawn", 16, 44.1, 2, 4),
];

pub(crate) fn track_max(tid: u64) -> Option<(u64, f64)> {
    TRACKS.iter().find(|t| t.0 == tid).map(|t| (t.2, t.3))
}

pub(crate) fn track(tid: u64, with_album: bool) -> Value {
    let Some(&(id, title, bits, khz, disc, n)) = TRACKS.iter().find(|t| t.0 == tid) else {
        return Value::Null;
    };
    let mut t = json!({
        "id": id, "title": title, "duration": 200, "track_number": n, "media_number": disc,
        "isrc": format!("QZSYN24{id:05}"), "parental_warning": id == 1002,
        "maximum_bit_depth": bits, "maximum_sampling_rate": khz,
        "streamable": id != 1004, "sampleable": true, "previewable": true,
        "performer": { "id": 100, "name": "Synth Artist" },
        "performers": "Synth Artist, MainArtist - Guest Voice, FeaturedArtist - Desk Person, Engineer"
    });
    if id == 1001
        && let Some(m) = t.as_object_mut()
    {
        m.insert("version".into(), json!("Extended Mix"));
    }
    if with_album && let Some(m) = t.as_object_mut() {
        m.insert("album".into(), album_summary());
    }
    t
}

pub(crate) fn album(offset: usize, limit: usize) -> Value {
    let items: Vec<Value> = [1001, 1002, 1003]
        .iter()
        .skip(offset)
        .take(limit)
        .map(|id| track(*id, false))
        .collect();
    let mut a = album_summary();
    if let Some(m) = a.as_object_mut() {
        m.insert(
            "tracks".into(),
            json!({ "items": items, "total": 3, "offset": offset, "limit": limit }),
        );
    }
    a
}

pub(crate) fn playlist(id: u64, offset: usize, limit: usize) -> Value {
    let ids: &[u64] = if id == 500 {
        &[1001, 1002, 1003]
    } else {
        &[1003, 1001, 1002, 1003, 1004]
    };
    let items: Vec<Value> = ids
        .iter()
        .enumerate()
        .skip(offset)
        .take(limit)
        .map(|(i, t)| {
            let mut v = track(*t, true);
            if let Some(m) = v.as_object_mut() {
                m.insert("playlist_track_id".into(), json!(9000 + i));
            }
            v
        })
        .collect();
    json!({
        "id": id, "name": if id == 500 { "Public Picks" } else { "My Drafts" },
        "description": "<p>Synthetic list</p>", "is_public": id == 500, "tracks_count": ids.len(),
        "duration": 1000, "owner": { "id": 4242, "name": "Mock Listener" },
        "images300": [format!("https://static.qobuz.invalid/images/covers/ab/cd/pl{id}_300.jpg")],
        "tracks": { "items": items, "total": ids.len(), "offset": offset, "limit": limit }
    })
}

fn block(all: &[Value], offset: usize, limit: usize) -> Value {
    let items: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
    json!({ "items": items, "total": all.len(), "offset": offset, "limit": limit })
}

pub(crate) fn search(kind: Option<&str>, offset: usize, limit: usize) -> Value {
    let tracks: Vec<Value> = [1001, 1002, 1003, 1004, 1005]
        .iter()
        .map(|t| track(*t, true))
        .collect();
    let sections = [
        ("tracks", tracks),
        ("albums", vec![album_summary()]),
        ("artists", vec![artist(100)]),
        ("playlists", vec![playlist(500, 0, 0)]),
    ];
    let mut out = serde_json::Map::new();
    for (name, all) in sections {
        if kind.is_none_or(|k| k == name) {
            out.insert(name.into(), block(&all, offset, limit));
        }
    }
    Value::Object(out)
}

pub(crate) fn favorites(kind: &str, offset: usize, limit: usize) -> Value {
    let all: Vec<Value> = match kind {
        "tracks" => [1001, 1002, 1003].iter().map(|t| track(*t, true)).collect(),
        "albums" => vec![album_summary()],
        "artists" => vec![artist(100), artist(101)],
        _ => Vec::new(),
    };
    json!({ kind: block(&all, offset, limit) })
}

pub(crate) fn user_playlists(offset: usize, limit: usize) -> Value {
    json!({ "playlists": block(&[playlist(501, 0, 0), playlist(500, 0, 0)], offset, limit) })
}
