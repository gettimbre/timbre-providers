//! Mapping Yandex Music models into `timbre-provider-v1` wire JSON items.

use crate::meta::{
    WEB_BASE, album_label, album_type, compact, loudness, merge, preview, release_date,
};
use crate::model::{
    Native, YmAlbum, YmArtist, YmPlaylist, YmTrack, extract_art_key, resolve_art_url,
};
use serde_json::{Map, Value, json};

pub(crate) const PROVIDER_ID: &str = "yandex";
/// The host keeps only `"account"` out of the shared snapshot cache.
pub(crate) const PRIVATE: &str = "account";
pub(crate) const PUBLIC: &str = "public";

pub(crate) fn playlist_scope(pl: &YmPlaylist) -> &'static str {
    if pl.is_public() { PUBLIC } else { PRIVATE }
}

fn wire_id(native: &str) -> String {
    format!("{PROVIDER_ID}~{native}")
}

fn artists_wire(artists: &[YmArtist]) -> Vec<Value> {
    artists
        .iter()
        .filter(|a| !a.name.is_empty())
        .map(|a| {
            json!({
                "id": wire_id(&Native::Artist(a.id.clone()).encode()),
                "name": a.name,
                "role": "main"
            })
        })
        .collect()
}

fn text(s: Option<&str>) -> Value {
    s.map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or(Value::Null, |t| Value::String(t.to_owned()))
}

/// Album-level metadata shared by album items and the tracks on them.
fn album_meta(album: &YmAlbum) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("release_date".into(), json!(release_date(album)));
    let genres: Vec<&str> = album.genre.as_deref().into_iter().collect();
    m.insert("genres".into(), json!(genres));
    m.insert("label".into(), json!(album_label(album)));
    m
}

fn art_pair(art_base: &str, uris: &[Option<&str>]) -> (Option<String>, Option<String>) {
    let key = uris.iter().flatten().find_map(|u| extract_art_key(u));
    let url = key.as_deref().and_then(|k| resolve_art_url(art_base, k));
    (key, url)
}

pub(crate) fn track_to_wire(track: &YmTrack, art_base: &str, scope: &str) -> Value {
    let native = Native::Track(track.id.clone()).encode();
    let base_title = track
        .title
        .clone()
        .unwrap_or_else(|| format!("Track {}", track.id));
    let title = match track.version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => format!("{base_title} ({v})"),
        None => base_title,
    };
    let album = track.albums.first();
    let (art_key, art_url) = art_pair(
        art_base,
        &[
            track.cover_uri.as_deref(),
            album.and_then(|a| a.cover_uri.as_deref()),
            track.og_image.as_deref(),
        ],
    );
    let album_ref = album.map(|a| wire_id(&Native::Album(a.id.clone()).encode()));
    let position = album.and_then(|a| a.track_position);
    let lyrics = track.lyrics_info.unwrap_or_default();
    let mut item = json!({
        "id": wire_id(&native),
        "native": native,
        "kind": "track",
        "title": title,
        "artists": artists_wire(&track.artists),
        "album_ref": album_ref,
        "track_number": position.and_then(|p| p.index),
        "disc_number": position.and_then(|p| p.volume),
        "album_name": album.and_then(|a| a.title.clone()),
        "duration_ms": track.duration_ms,
        "art_key": art_key,
        "art_url": art_url,
        "explicit": track.content_warning.as_deref().map(|w| w == "explicit"),
        "year": album.and_then(|a| a.year),
        "delivery": "bytes",
        "scope": scope,
        "playable": track.error.is_none() && track.available != Some(false),
        "has_lyrics": lyrics.has_available_text_lyrics || lyrics.has_available_sync_lyrics,
        "has_synced_lyrics": lyrics.has_available_sync_lyrics,
        "permalink_url": album.map_or_else(
            || format!("{WEB_BASE}/track/{}", track.id),
            |a| format!("{WEB_BASE}/album/{}/track/{}", a.id, track.id)
        )
    });
    let mut extra = album.map_or_default(album_meta);
    extra.insert("loudness".into(), json!(track.r128.and_then(loudness)));
    extra.insert("preview".into(), json!(preview(track)));
    merge(&mut item, extra);
    compact(item)
}

pub(crate) fn album_to_wire(album: &YmAlbum, art_base: &str, scope: &str) -> Value {
    let native = Native::Album(album.id.clone()).encode();
    let (art_key, art_url) = art_pair(art_base, &[album.cover_uri.as_deref()]);
    let mut item = json!({
        "id": wire_id(&native),
        "native": native,
        "kind": "album",
        "title": album.title.clone().unwrap_or_else(|| format!("Album {}", album.id)),
        "artists": artists_wire(&album.artists),
        "track_count": album.track_count,
        "art_key": art_key,
        "art_url": art_url,
        "explicit": album.content_warning.as_deref().map(|w| w == "explicit"),
        "year": album.year,
        "album_type": album_type(album),
        "like_count": album.likes_count,
        "description": text(album.description.as_deref()),
        "permalink_url": format!("{WEB_BASE}/album/{}", album.id),
        "delivery": "bytes",
        "scope": scope
    });
    merge(&mut item, album_meta(album));
    compact(item)
}

pub(crate) fn artist_to_wire(artist: &YmArtist, art_base: &str) -> Value {
    let native = Native::Artist(artist.id.clone()).encode();
    let cover = artist.cover.as_ref().and_then(|c| c.uri.as_deref());
    let (art_key, art_url) = art_pair(art_base, &[cover, artist.og_image.as_deref()]);
    compact(json!({
        "id": wire_id(&native),
        "native": native,
        "kind": "artist",
        "title": artist.name,
        "artists": [],
        "art_key": art_key,
        "art_url": art_url,
        "genres": artist.genres,
        "like_count": artist.likes_count,
        "description": text(artist.description.as_ref().and_then(|d| d.text.as_deref())),
        "permalink_url": format!("{WEB_BASE}/artist/{}", artist.id),
        "delivery": "bytes",
        "scope": PUBLIC
    }))
}

pub(crate) fn playlist_to_wire(pl: &YmPlaylist, art_base: &str, scope: &str) -> Option<Value> {
    let uid = pl.owner_uid()?;
    let native = Native::Playlist {
        uid: uid.to_owned(),
        kind: pl.kind.clone(),
    }
    .encode();
    let cover = pl.cover.as_ref().and_then(|c| c.uri.as_deref());
    let (art_key, art_url) = art_pair(art_base, &[cover, pl.og_image.as_deref()]);
    let login = pl.owner.as_ref().and_then(|o| o.login.as_deref());
    let owner_name = pl
        .owner
        .as_ref()
        .and_then(|o| o.name.clone().or_else(|| o.login.clone()));
    let artists: Vec<Value> = owner_name.map_or_else(Vec::new, |name| {
        vec![json!({ "id": wire_id(&format!("u.{uid}")), "name": name })]
    });
    Some(compact(json!({
        "id": wire_id(&native),
        "native": native,
        "kind": "playlist",
        "title": pl.title.clone().unwrap_or_else(|| format!("Playlist {}", pl.kind)),
        "artists": artists,
        "track_count": pl.track_count,
        "duration_ms": pl.duration_ms,
        "art_key": art_key,
        "art_url": art_url,
        "like_count": pl.likes_count,
        "description": text(pl.description.as_deref()),
        "permalink_url": login.map(|l| format!("{WEB_BASE}/users/{l}/playlists/{}", pl.kind)),
        "delivery": "bytes",
        "scope": scope
    })))
}

pub(crate) fn likes_collection_wire(count: Option<usize>) -> Value {
    compact(json!({
        "id": wire_id("pl.likes"),
        "native": "pl.likes",
        "kind": "playlist",
        "title": "Мне нравится",
        "artists": [],
        "track_count": count,
        "delivery": "bytes",
        "scope": PRIVATE
    }))
}
