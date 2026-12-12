//! `album` (tracklist over every disc) and `artist` (biography, top tracks,
//! discography, similar artists) pages.

use crate::catalog::Api;
use crate::codes;
use crate::model::{Native, target};
use crate::wire::{self, PUBLIC};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const TRACK_PAGE: u64 = 500;
const MAX_TRACK_PAGES: u64 = 10;

fn items(v: &Value, path: &str) -> Vec<Value> {
    v.pointer(path)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Optional sections: a missing or refused endpoint is an empty list.
fn optional(r: Result<Value, PluginError>) -> Result<Value, PluginError> {
    match r {
        Ok(v) => Ok(v),
        Err(e) if matches!(e.status, 400 | 403 | 404) => Ok(Value::Null),
        Err(e) => Err(e),
    }
}

/// Album JSON with every track page merged into `tracks.items`.
pub(crate) fn album_with_tracks(
    api: &Api<'_>,
    id: &str,
    start: u64,
    want: u64,
) -> Result<Value, PluginError> {
    let mut album = api.get(
        "album/get",
        &[
            ("album_id", id.to_owned()),
            ("limit", want.min(TRACK_PAGE).to_string()),
            ("offset", start.to_string()),
        ],
    )?;
    let total = album
        .pointer("/tracks/total")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut all = items(&album, "/tracks/items");
    for _ in 1..MAX_TRACK_PAGES {
        let got = all.len() as u64;
        if got >= want || start + got >= total {
            break;
        }
        let more = api.get(
            "album/get",
            &[
                ("album_id", id.to_owned()),
                ("limit", (want - got).min(TRACK_PAGE).to_string()),
                ("offset", (start + got).to_string()),
            ],
        )?;
        let page = items(&more, "/tracks/items");
        if page.is_empty() {
            break;
        }
        all.extend(page);
    }
    if let Some(t) = album.pointer_mut("/tracks").and_then(Value::as_object_mut) {
        t.insert("items".into(), Value::Array(all));
    }
    Ok(album)
}

pub(crate) fn album_tracks(api: &Api<'_>, album: &Value, scope: &str) -> Vec<Value> {
    let ctx = album.clone();
    items(album, "/tracks/items")
        .iter()
        .filter_map(|t| wire::track(t, Some(&ctx), scope, &api.art))
        .collect()
}

pub(crate) fn album(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Album(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("album op needs an album id"));
    };
    let raw = album_with_tracks(api, &id, 0, TRACK_PAGE * MAX_TRACK_PAGES)?;
    let item = wire::album(&raw, PUBLIC, &api.art).ok_or_else(|| {
        PluginError::new(codes::UPSTREAM_DECODE, "album without id or title", true).with_status(502)
    })?;
    Ok(json!({ "album": item, "tracks": album_tracks(api, &raw, PUBLIC) }))
}

pub(crate) fn artist(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Artist(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("artist op needs an artist id"));
    };
    let raw = api.get(
        "artist/get",
        &[
            ("artist_id", id.clone()),
            ("extra", "albums,tracks".into()),
            ("limit", "50".into()),
        ],
    )?;
    let artist = wire::artist(&raw, PUBLIC, &api.art).ok_or_else(|| {
        PluginError::new(codes::UPSTREAM_DECODE, "artist without id or name", true).with_status(502)
    })?;
    let mut top = items(&raw, "/tracks/items");
    if top.is_empty() {
        top = items(&raw, "/tracks_appears_on/items");
    }
    let similar = optional(api.get(
        "artist/getSimilarArtists",
        &[("artist_id", id), ("limit", "10".into())],
    ))?;
    Ok(json!({
        "artist": artist,
        "top_tracks": top.iter().filter_map(|t| wire::track(t, None, PUBLIC, &api.art)).collect::<Vec<_>>(),
        "albums": items(&raw, "/albums/items").iter().filter_map(|a| wire::album(a, PUBLIC, &api.art)).collect::<Vec<_>>(),
        "similar": items(&similar, "/artists/items").iter().filter_map(|a| wire::artist(a, PUBLIC, &api.art)).collect::<Vec<_>>(),
    }))
}
