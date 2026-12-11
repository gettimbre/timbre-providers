//! Discovery operations: `album`, `artist`, `related` and `lyrics`.

use crate::client::YmHttpClient;
use crate::collections::{flatten_volumes, page_json, page_params};
use crate::fileinfo::now_ms;
use crate::model::{Native, YmAlbum, YmArtist, YmTrack};
use crate::sign::lyrics_sign;
use crate::wire::{PUBLIC, album_to_wire, artist_to_wire, track_to_wire};
use serde::Deserialize;
use serde_json::{Value, json};
use timbre_provider_sdk::{PluginError, parse_lrc};

/// `native` / `id` of the target, or of `params[key]` when given.
pub(crate) fn target(params: &Value, key: Option<&str>) -> Result<Native, PluginError> {
    let src = key.and_then(|k| params.get(k)).unwrap_or(params);
    let raw = src
        .get("native")
        .or_else(|| src.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing target id"))?;
    Native::parse(raw).ok_or_else(|| PluginError::invalid_request(format!("invalid id `{raw}`")))
}

fn want_album(n: Native) -> Result<String, PluginError> {
    match n {
        Native::Album(id) => Ok(id),
        _ => Err(PluginError::invalid_request("expected an album id")),
    }
}

pub(crate) fn want_track(n: Native) -> Result<String, PluginError> {
    match n {
        Native::Track(id) => Ok(id),
        _ => Err(PluginError::invalid_request("expected a track id")),
    }
}

pub(crate) fn album(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let id = want_album(target(params, None)?)?;
    let mut album: YmAlbum = client.get_json(&format!("/albums/{id}/with-tracks"), &[], token)?;
    let tracks = flatten_volumes(std::mem::take(&mut album.volumes));
    if album.track_count.is_none() {
        album.track_count = u64::try_from(tracks.len()).ok();
    }
    let art = client.art_base();
    let tracks: Vec<Value> = tracks
        .iter()
        .map(|t| track_to_wire(t, art, PUBLIC))
        .collect();
    Ok(json!({ "album": album_to_wire(&album, art, PUBLIC), "tracks": tracks }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BriefInfo {
    artist: YmArtist,
    #[serde(default)]
    popular_tracks: Vec<YmTrack>,
    #[serde(default)]
    albums: Vec<YmAlbum>,
    #[serde(default)]
    also_albums: Vec<YmAlbum>,
    #[serde(default)]
    similar_artists: Vec<YmArtist>,
}

pub(crate) fn artist(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let Native::Artist(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("expected an artist id"));
    };
    let brief: BriefInfo = client.get_json(&format!("/artists/{id}/brief-info"), &[], token)?;
    let art = client.art_base();
    let top: Vec<Value> = brief
        .popular_tracks
        .iter()
        .map(|t| track_to_wire(t, art, PUBLIC))
        .collect();
    let albums: Vec<Value> = brief
        .albums
        .iter()
        .chain(&brief.also_albums)
        .map(|a| album_to_wire(a, art, PUBLIC))
        .collect();
    let similar: Vec<Value> = brief
        .similar_artists
        .iter()
        .map(|a| artist_to_wire(a, art))
        .collect();
    Ok(json!({
        "artist": artist_to_wire(&brief.artist, art),
        "top_tracks": top,
        "albums": albums,
        "similar": similar
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Similar {
    #[serde(default)]
    similar_tracks: Vec<YmTrack>,
}

pub(crate) fn related(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let id = want_track(target(params, None)?)?;
    let resp: Similar = client.get_json(&format!("/tracks/{id}/similar"), &[], token)?;
    let (offset, limit) = page_params(params, 25);
    let total = resp.similar_tracks.len();
    let art = client.art_base();
    let items: Vec<Value> = resp
        .similar_tracks
        .iter()
        .skip(offset)
        .take(limit)
        .map(|t| track_to_wire(t, art, PUBLIC))
        .collect();
    Ok(page_json(&items, total, offset, limit))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricsRef {
    download_url: String,
    #[serde(default)]
    writers: Vec<String>,
}

fn lyrics_ref(
    client: &YmHttpClient,
    id: &str,
    format: &str,
    key: &[u8],
    token: Option<&str>,
) -> Result<Option<LyricsRef>, PluginError> {
    let ts = now_ms() / 1000;
    let sign = lyrics_sign(key, id, ts).ok_or_else(|| PluginError::internal("bad sign key"))?;
    let query = [
        ("format", format.to_owned()),
        ("timeStamp", ts.to_string()),
        ("sign", sign),
    ];
    match client.get_json(&format!("/tracks/{id}/lyrics"), &query, token) {
        Ok(r) => Ok(Some(r)),
        Err(e) if matches!(e.status, 400 | 404) => Ok(None),
        Err(e) => Err(e),
    }
}

fn writers(r: &LyricsRef) -> Option<String> {
    (!r.writers.is_empty()).then(|| format!("Writers: {}", r.writers.join(", ")))
}

/// Synced LRC first, then plain text; `{"lyrics": []}` when neither exists.
pub(crate) fn lyrics(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let id = want_track(target(params, None)?)?;
    let key = client.sign_key().ok_or_else(|| {
        PluginError::new(
            "config.sign_key_missing",
            "set TIMBRE_YM_SIGN_KEY to enable Yandex lyrics",
            false,
        )
        .with_status(503)
    })?;
    if let Some(r) = lyrics_ref(client, &id, "LRC", key, token)? {
        let lines = parse_lrc(&client.get_text(&r.download_url)?);
        if !lines.is_empty() {
            let entry = json!({ "lines": lines, "description": writers(&r) });
            return Ok(json!({ "lyrics": [crate::meta::compact(entry)] }));
        }
    }
    if let Some(r) = lyrics_ref(client, &id, "TEXT", key, token)? {
        let text = client.get_text(&r.download_url)?;
        if !text.trim().is_empty() {
            let entry = json!({ "text": text, "description": writers(&r) });
            return Ok(json!({ "lyrics": [crate::meta::compact(entry)] }));
        }
    }
    Ok(json!({ "lyrics": [] }))
}
