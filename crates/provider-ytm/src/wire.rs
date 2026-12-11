//! `Item` / `Header` -> `timbre-provider-v1` wire JSON.

use crate::header::{Header, approx_count, leading_count};
use crate::model::{LIKED_ID, Native, PROVIDER_ID, art_url};
use crate::parse::{Item, Kind};
use serde_json::{Map, Value, json};

pub(crate) const PRIVATE: &str = "account";
pub(crate) const PUBLIC: &str = "public";
pub(crate) const FORMATS: [&str; 2] = ["opus_webm_160", "aac_m4a_128"];

fn put(m: &mut Map<String, Value>, k: &str, v: Value) {
    if !v.is_null() {
        m.insert(k.to_owned(), v);
    }
}

/// Insert `k` into a wire item object.
pub(crate) fn set(v: &mut Value, k: &str, val: Value) {
    if let Some(m) = v.as_object_mut() {
        put(m, k, val);
    }
}

/// Nominal `WEB_REMIX` audio ladder behind `FORMATS`: itag 251 and 140.
fn formats() -> Value {
    json!([
        { "codec": "opus", "bitrate_kbps": 160, "sample_rate_hz": 48_000, "lossless": false },
        { "codec": "aac", "bitrate_kbps": 128, "sample_rate_hz": 44_100, "lossless": false }
    ])
}

fn album_type(label: Option<&str>) -> Option<String> {
    match label? {
        "Album" => Some("album".into()),
        "Single" => Some("single".into()),
        "EP" => Some("ep".into()),
        "Audiobook" => Some("audiobook".into()),
        _ => None,
    }
}

pub(crate) fn permalink(origin: &str, native: &Native) -> String {
    match native {
        Native::Track(id) => format!("{origin}/watch?v={id}"),
        Native::Album(id) => format!("{origin}/browse/{id}"),
        Native::Artist(id) => format!("{origin}/channel/{id}"),
        Native::Playlist(id) => format!("{origin}/playlist?list={id}"),
    }
}

/// Host credits need an id; plain-text names get a stable synthetic one.
fn credits(artists: &[(Option<String>, String)]) -> Vec<Value> {
    artists
        .iter()
        .filter(|(_, n)| !n.trim().is_empty())
        .enumerate()
        .map(|(n, (id, name))| {
            let id = if let Some(id) = id {
                Native::Artist(id.clone()).wire_id()
            } else {
                let slug: String = name
                    .to_lowercase()
                    .chars()
                    .map(|c| if c.is_alphanumeric() { c } else { '-' })
                    .collect();
                format!("{PROVIDER_ID}~a.{}", slug.trim_matches('-'))
            };
            let role = if n == 0 { "main" } else { "featured" };
            json!({ "id": id, "name": name, "role": role })
        })
        .collect()
}

fn native_of(item: &Item) -> Native {
    match item.kind {
        Kind::Track => Native::Track(item.id.clone()),
        Kind::Album => Native::Album(item.id.clone()),
        Kind::Artist => Native::Artist(item.id.clone()),
        Kind::Playlist => Native::Playlist(item.id.clone()),
    }
}

/// Album context injected into tracks listed on an album page.
#[derive(Clone, Default)]
pub(crate) struct AlbumCtx {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) year: Option<u32>,
    pub(crate) artists: Vec<(Option<String>, String)>,
    pub(crate) art_key: Option<String>,
}

pub(crate) fn item_to_wire(
    item: &Item,
    scope: &str,
    album: Option<&AlbumCtx>,
    origin: &str,
) -> Value {
    let native = native_of(item);
    let mut m = Map::new();
    put(&mut m, "id", json!(native.wire_id()));
    put(&mut m, "native", json!(native.encode()));
    let kind = match item.kind {
        Kind::Track => "track",
        Kind::Album => "album",
        Kind::Artist => "artist",
        Kind::Playlist => "playlist",
    };
    put(&mut m, "kind", json!(kind));
    put(&mut m, "title", json!(item.title));
    let artists = match album {
        Some(a) if item.artists.is_empty() => &a.artists,
        _ => &item.artists,
    };
    let credits = credits(artists);
    let art = item
        .art_key
        .clone()
        .or_else(|| album.and_then(|a| a.art_key.clone()));
    put(&mut m, "art_url", json!(art.as_deref().and_then(art_url)));
    put(&mut m, "art_key", json!(art));
    put(&mut m, "explicit", json!(item.explicit));
    put(&mut m, "scope", json!(scope));
    if !origin.is_empty() {
        put(&mut m, "permalink_url", json!(permalink(origin, &native)));
    }
    let year = item.year.or_else(|| album.and_then(|a| a.year));
    put(
        &mut m,
        "release_date",
        json!(year.map(|y| format!("{y:04}"))),
    );
    match item.kind {
        Kind::Track => {
            let album_ref = item
                .album
                .as_ref()
                .map(|(id, name)| (id.clone(), name.clone()))
                .or_else(|| album.map(|a| (a.id.clone(), a.title.clone())));
            put(&mut m, "artists", json!(credits));
            if let Some((id, name)) = album_ref {
                put(&mut m, "album_ref", json!(Native::Album(id).wire_id()));
                put(&mut m, "album_name", json!(name));
            }
            put(&mut m, "duration_ms", json!(item.duration_ms));
            put(&mut m, "track_number", json!(item.index));
            put(&mut m, "year", json!(year));
            put(&mut m, "playable_formats", json!(FORMATS));
            put(&mut m, "formats", formats());
            put(&mut m, "delivery", json!("bytes"));
            put(&mut m, "content_type", json!(item.type_label));
            let plays = item
                .extra
                .iter()
                .find_map(|t| approx_count(t, &["play", "view"]));
            put(&mut m, "play_count", json!(plays));
        }
        Kind::Album => {
            put(&mut m, "artists", json!(credits));
            put(&mut m, "year", json!(item.year));
            put(
                &mut m,
                "album_type",
                json!(album_type(item.type_label.as_deref())),
            );
        }
        Kind::Artist => {
            put(&mut m, "artists", json!([]));
            let subs = item
                .extra
                .iter()
                .find_map(|t| approx_count(t, &["subscriber", "monthly"]));
            put(&mut m, "like_count", json!(subs));
        }
        Kind::Playlist => {
            put(&mut m, "artists", json!(credits));
            put(&mut m, "track_count", json!(leading_count(&item.extra)));
        }
    }
    Value::Object(m)
}

/// Album / artist / playlist entity from its browse header.
pub(crate) fn header_to_wire(
    native: &Native,
    h: &Header,
    scope: &str,
    tracks: Option<u64>,
    origin: &str,
) -> Value {
    let kind = match native {
        Native::Album(_) => Kind::Album,
        Native::Artist(_) => Kind::Artist,
        Native::Playlist(_) | Native::Track(_) => Kind::Playlist,
    };
    let id = match native {
        Native::Album(i) | Native::Artist(i) | Native::Playlist(i) | Native::Track(i) => i.clone(),
    };
    let item = Item {
        kind,
        id,
        title: h.title.clone(),
        artists: h.artists.clone(),
        album: None,
        duration_ms: None,
        year: h.year,
        art_key: h.art_key.clone(),
        explicit: false,
        index: None,
        type_label: h.type_label.clone(),
        extra: h.counts.clone(),
    };
    let mut v = item_to_wire(&item, scope, None, origin);
    if let Some(m) = v.as_object_mut() {
        put(m, "description", json!(h.description));
        put(
            m,
            "track_count",
            json!(tracks.or_else(|| leading_count(&h.counts))),
        );
        if matches!(native, Native::Artist(_)) {
            put(m, "like_count", json!(h.subscribers));
        }
        if matches!(native, Native::Playlist(_)) {
            put(m, "privacy", json!(h.privacy));
        }
    }
    v
}

pub(crate) fn liked_wire() -> Value {
    let native = Native::Playlist(LIKED_ID.to_owned());
    json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "playlist",
        "title": "Liked Music",
        "artists": [],
        "delivery": "bytes",
        "scope": PRIVATE,
        "description": "Songs you liked on YouTube Music"
    })
}
