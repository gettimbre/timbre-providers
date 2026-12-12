//! `album` and `artist` pages: album metadata with its whole tracklist, and
//! artist profile with top tracks, discography and related artists.

use crate::api::Authed;
use crate::model::{Album, Artist, Native, Paging, Track};
use crate::wire::{PUBLIC, album_to_wire, artist_to_wire, track_to_wire};
use serde::Deserialize;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const ALBUM_TRACK_PAGES: usize = 20;
const DISCOGRAPHY_PAGES: usize = 2;

#[derive(Default, Deserialize)]
struct TopTracks {
    #[serde(default)]
    tracks: Vec<Track>,
}

#[derive(Default, Deserialize)]
struct Related {
    #[serde(default)]
    artists: Vec<Artist>,
}

fn market() -> (&'static str, String) {
    ("market", "from_token".to_owned())
}

pub(crate) fn target(params: &Value, key: Option<&str>) -> Result<Native, PluginError> {
    let src = key.and_then(|k| params.get(k)).unwrap_or(params);
    let raw = src
        .get("native")
        .or_else(|| src.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing target id"))?;
    Native::parse(raw).ok_or_else(|| PluginError::invalid_request(format!("invalid id `{raw}`")))
}

/// Endpoints Spotify closed for new apps answer 403/404; they become empty.
fn optional<T: Default>(r: Result<T, PluginError>) -> Result<T, PluginError> {
    match r {
        Err(e) if matches!(e.status, 403 | 404) => Ok(T::default()),
        other => other,
    }
}

pub(crate) fn album(api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Album(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("album op needs an album id"));
    };
    let mut album: Album = api.catalog_get(&format!("/albums/{id}"), &[market()])?;
    let mut page = album.tracks.take().unwrap_or_default();
    let mut tracks = std::mem::take(&mut page.items);
    let mut pages = 1;
    while page.next.is_some()
        && pages < ALBUM_TRACK_PAGES
        && page.total.is_none_or(|t| (tracks.len() as u64) < t)
    {
        page = api.catalog_get(
            &format!("/albums/{id}/tracks"),
            &[
                ("limit", "50".to_owned()),
                ("offset", tracks.len().to_string()),
                market(),
            ],
        )?;
        if page.items.is_empty() {
            break;
        }
        tracks.append(&mut page.items);
        pages += 1;
    }
    let tracks: Vec<Value> = tracks
        .into_iter()
        .filter_map(|mut t| {
            t.album = Some(album.clone());
            track_to_wire(&t, PUBLIC, None)
        })
        .collect();
    let head = album_to_wire(&album, PUBLIC).ok_or_else(|| PluginError::not_found("album"))?;
    Ok(json!({ "album": head, "tracks": tracks }))
}

pub(crate) fn artist(api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Artist(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("artist op needs an artist id"));
    };
    let profile: Artist = api.catalog_get(&format!("/artists/{id}"), &[])?;
    let top: TopTracks = optional(api.get(&format!("/artists/{id}/top-tracks"), &[market()]))?;
    let mut albums = Vec::new();
    for n in 0..DISCOGRAPHY_PAGES {
        let p: Paging<Album> = optional(api.catalog_get(
            &format!("/artists/{id}/albums"),
            &[
                ("include_groups", "album,single,compilation".to_owned()),
                ("limit", "50".to_owned()),
                ("offset", (n * 50).to_string()),
                market(),
            ],
        ))?;
        albums.extend(p.items.iter().filter_map(|a| album_to_wire(a, PUBLIC)));
        if p.next.is_none() {
            break;
        }
    }
    let related: Related =
        optional(api.catalog_get(&format!("/artists/{id}/related-artists"), &[]))?;
    let head = artist_to_wire(&profile, PUBLIC).ok_or_else(|| PluginError::not_found("artist"))?;
    Ok(json!({
        "artist": head,
        "top_tracks": top.tracks.iter().filter_map(|t| track_to_wire(t, PUBLIC, None)).collect::<Vec<_>>(),
        "albums": albums,
        "similar": related.artists.iter().filter_map(|a| artist_to_wire(a, PUBLIC)).collect::<Vec<_>>(),
    }))
}
