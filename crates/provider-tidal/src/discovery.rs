//! `album` (every disc), `artist` (bio, top tracks, discography, similar),
//! `related` (track radio) and `lyrics` (synced subtitles or plain text).

use crate::api::{Api, optional, page_args, paged, raw_items};
use crate::codes;
use crate::meta::{self, PUBLIC, strip_markup};
use crate::model::{Native, id_of, target, text};
use serde_json::{Value, json};
use timbre_provider_sdk::{PluginError, parse_lrc};

const TRACK_PAGE: u64 = 100;
const MAX_TRACK_PAGES: u64 = 20;

/// Album tracks from `/albums/{id}/items`, `want` entries starting at `start`.
pub(crate) fn album_items(
    api: &Api<'_>,
    id: &str,
    start: u64,
    want: u64,
) -> Result<(Vec<Value>, Option<u64>), PluginError> {
    let mut all = Vec::new();
    let mut total = None;
    let mut cursor = start;
    for _ in 0..MAX_TRACK_PAGES {
        let block = api.page(
            &format!("/albums/{id}/items"),
            cursor,
            (want - all.len() as u64).min(TRACK_PAGE),
            &[],
        )?;
        total = block.get("totalNumberOfItems").and_then(Value::as_u64);
        let raw_len = block
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, Vec::len) as u64;
        all.extend(raw_items(&block));
        cursor += raw_len;
        if raw_len == 0 || all.len() as u64 >= want || total.is_some_and(|t| cursor >= t) {
            break;
        }
    }
    Ok((all, total))
}

pub(crate) fn album_tracks(api: &Api<'_>, album: &Value, raw: &[Value], scope: &str) -> Vec<Value> {
    raw.iter()
        .filter_map(|t| meta::track(t, Some(album), scope, &api.art))
        .collect()
}

pub(crate) fn album(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Album(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("album op needs an album id"));
    };
    let raw = api.get(&format!("/albums/{id}"), &[])?;
    let item = meta::album(&raw, PUBLIC, &api.art).ok_or_else(|| {
        PluginError::new(codes::UPSTREAM_DECODE, "album without id or title", true).with_status(502)
    })?;
    let (tracks, _) = album_items(api, &id, 0, TRACK_PAGE * MAX_TRACK_PAGES)?;
    Ok(json!({ "album": item, "tracks": album_tracks(api, &raw, &tracks, PUBLIC) }))
}

fn list(api: &Api<'_>, path: &str, limit: u64) -> Result<Vec<Value>, PluginError> {
    Ok(raw_items(&optional(api.page(path, 0, limit, &[]))?))
}

pub(crate) fn artist(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Artist(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("artist op needs an artist id"));
    };
    let raw = api.get(&format!("/artists/{id}"), &[])?;
    let mut artist = meta::artist(&raw, PUBLIC, &api.art).ok_or_else(|| {
        PluginError::new(codes::UPSTREAM_DECODE, "artist without id or name", true).with_status(502)
    })?;
    let bio = optional(api.get(&format!("/artists/{id}/bio"), &[]))?;
    if let Some(b) = text(&bio, "/text")
        .map(strip_markup)
        .filter(|b| !b.is_empty())
        && let Some(m) = artist.as_object_mut()
    {
        m.insert("description".into(), json!(b));
    }
    let top = list(api, &format!("/artists/{id}/toptracks"), 10)?;
    let albums = list(api, &format!("/artists/{id}/albums"), 50)?;
    let similar = list(api, &format!("/artists/{id}/similar"), 10)?;
    Ok(json!({
        "artist": artist,
        "top_tracks": top.iter().filter_map(|t| meta::track(t, None, PUBLIC, &api.art)).collect::<Vec<_>>(),
        "albums": albums.iter().filter_map(|a| meta::album(a, PUBLIC, &api.art)).collect::<Vec<_>>(),
        "similar": similar.iter().filter_map(|a| meta::artist(a, PUBLIC, &api.art)).collect::<Vec<_>>(),
    }))
}

pub(crate) fn related(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Track(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("related needs a track id"));
    };
    let (offset, limit) = page_args(params, 20, 100);
    let block = optional(api.page(&format!("/tracks/{id}/radio"), offset, limit, &[]))?;
    let items: Vec<Value> = raw_items(&block)
        .iter()
        .filter(|t| id_of(t).as_deref() != Some(id.as_str()))
        .filter_map(|t| meta::track(t, None, PUBLIC, &api.art))
        .collect();
    Ok(paged(&block, offset, &items))
}

pub(crate) fn lyrics(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Native::Track(id) = target(params, None)? else {
        return Err(PluginError::invalid_request("lyrics needs a track id"));
    };
    let raw = optional(api.get(&format!("/tracks/{id}/lyrics"), &[]))?;
    let provider = text(&raw, "/lyricsProvider");
    let mut out = Vec::new();
    if let Some(sub) = text(&raw, "/subtitles") {
        let mut lines = parse_lrc(sub);
        lines.sort_by_key(|l| l.start_ms);
        if !lines.is_empty() {
            let lines: Vec<Value> = lines
                .iter()
                .map(|l| json!({ "start_ms": l.start_ms, "text": l.text }))
                .collect();
            out.push(entry(provider, "synced", json!({ "lines": lines })));
        }
    }
    if let Some(plain) = text(&raw, "/lyrics") {
        out.push(entry(provider, "plain", json!({ "text": plain })));
    }
    Ok(json!({ "lyrics": out }))
}

fn entry(provider: Option<&str>, kind: &str, body: Value) -> Value {
    let mut v = body;
    if let Some(m) = v.as_object_mut() {
        let desc = provider.map_or_else(|| kind.to_owned(), |p| format!("{kind} ({p})"));
        m.insert("description".into(), json!(desc));
    }
    v
}
