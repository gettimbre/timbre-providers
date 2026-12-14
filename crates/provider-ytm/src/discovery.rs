//! Optional discovery ops: `lyrics`, `album`, `artist` and `related`, built
//! on the watch-page tabs of `next` and on `browse` pages.

use crate::catalog::{Api, page_args};
use crate::header::header;
use crate::model::Native;
use crate::parse::{Item, Kind, find_key, items, text};
use crate::wire::{AlbumCtx, PUBLIC, header_to_wire, item_to_wire};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const RELATED_MAX: usize = 100;

/// Watch-page view of one video: its own row plus the lyrics and related tabs.
pub(crate) struct Watch {
    pub(crate) item: Option<Item>,
    pub(crate) lyrics: Option<String>,
    pub(crate) related: Option<String>,
}

fn browse_id_with(v: &Value, prefix: &str, depth: usize) -> Option<String> {
    if depth > 64 {
        return None;
    }
    match v {
        Value::Object(m) => {
            if let Some(id) = m.get("browseId").and_then(Value::as_str)
                && id.starts_with(prefix)
            {
                return Some(id.to_owned());
            }
            m.values()
                .find_map(|c| browse_id_with(c, prefix, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|c| browse_id_with(c, prefix, depth + 1)),
        _ => None,
    }
}

pub(crate) fn watch(api: &Api<'_>, video_id: &str) -> Result<Watch, PluginError> {
    let resp = api.post(
        "next",
        None,
        json!({ "videoId": video_id, "isAudioOnly": true }),
    )?;
    Ok(Watch {
        item: items(&resp)
            .into_iter()
            .find(|i| i.kind == Kind::Track && i.id == video_id),
        lyrics: browse_id_with(&resp, "MPLYt", 0),
        related: browse_id_with(&resp, "MPTRt", 0),
    })
}

fn target(params: &Value) -> Result<Native, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing target id"))?;
    Native::parse(raw).ok_or_else(|| PluginError::not_found(format!("unknown entity `{raw}`")))
}

fn video_of(params: &Value) -> Result<String, PluginError> {
    match target(params)? {
        Native::Track(id) => Ok(id),
        _ => Err(PluginError::invalid_request("expected a track")),
    }
}

pub(crate) fn lyrics(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let video = video_of(params)?;
    let Some(browse_id) = watch(api, &video)?.lyrics else {
        return Ok(json!({ "lyrics": [] }));
    };
    let timed = crate::lyrics::timed(api, &browse_id);
    if let Some(timed) = timed {
        return Ok(timed);
    }
    let resp = api.browse(&browse_id, None)?;
    let Some(shelf) = find_key(&resp, "musicDescriptionShelfRenderer", 0) else {
        return Ok(json!({ "lyrics": [] }));
    };
    let body = text(shelf.get("description"));
    if body.trim().is_empty() {
        return Ok(json!({ "lyrics": [] }));
    }
    let source = text(shelf.get("footer"));
    let source = source.trim();
    Ok(json!({ "lyrics": [{
        "text": body,
        "description": if source.is_empty() { None } else { Some(source) }
    }] }))
}

fn album_ctx(id: &str, resp: &Value) -> AlbumCtx {
    let h = header(resp).unwrap_or_default();
    AlbumCtx {
        id: id.to_owned(),
        title: h.title,
        year: h.year,
        artists: h.artists,
        art_key: h.art_key,
    }
}

/// Album tracklist with album context and 1-based positions.
pub(crate) fn album_tracks(api: &Api<'_>, id: &str, resp: &Value) -> Vec<Value> {
    let ctx = album_ctx(id, resp);
    items(resp)
        .into_iter()
        .filter(|i| i.kind == Kind::Track)
        .enumerate()
        .map(|(n, mut i)| {
            i.index = i.index.or_else(|| u32::try_from(n + 1).ok());
            item_to_wire(&i, PUBLIC, Some(&ctx), api.origin())
        })
        .collect()
}

pub(crate) fn album(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let native = target(params)?;
    let Native::Album(id) = &native else {
        return Err(PluginError::invalid_request("expected an album"));
    };
    let resp = api.browse(id, None)?;
    let h = header(&resp).ok_or_else(|| PluginError::not_found(format!("album {id}")))?;
    let tracks = album_tracks(api, id, &resp);
    let count = u64::try_from(tracks.len()).ok().filter(|n| *n > 0);
    Ok(json!({
        "album": header_to_wire(&native, &h, PUBLIC, count, api.origin()),
        "tracks": tracks
    }))
}

pub(crate) fn artist(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let native = target(params)?;
    let Native::Artist(id) = &native else {
        return Err(PluginError::invalid_request("expected an artist"));
    };
    let resp = api.browse(id, None)?;
    let h = header(&resp).ok_or_else(|| PluginError::not_found(format!("artist {id}")))?;
    let all = items(&resp);
    let pick = |k: Kind| -> Vec<Value> {
        all.iter()
            .filter(|i| i.kind == k && !(k == Kind::Artist && i.id == *id))
            .map(|i| item_to_wire(i, PUBLIC, None, api.origin()))
            .collect()
    };
    Ok(json!({
        "artist": header_to_wire(&native, &h, PUBLIC, None, api.origin()),
        "top_tracks": pick(Kind::Track),
        "albums": pick(Kind::Album),
        "similar": pick(Kind::Artist)
    }))
}

/// Related tab when the watch page offers one, else the automix radio queue.
pub(crate) fn related(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let video = video_of(params)?;
    let (offset, limit) = page_args(params, 20, RELATED_MAX);
    let resp = match watch(api, &video)?.related {
        Some(browse_id) => api.browse(&browse_id, None)?,
        None => api.post(
            "next",
            None,
            json!({ "videoId": video, "playlistId": format!("RDAMVM{video}"), "isAudioOnly": true }),
        )?,
    };
    let all: Vec<Item> = items(&resp)
        .into_iter()
        .filter(|i| i.kind == Kind::Track && i.id != video)
        .take(RELATED_MAX)
        .collect();
    let total = all.len();
    let out: Vec<Value> = all
        .iter()
        .skip(offset)
        .take(limit)
        .map(|i| item_to_wire(i, PUBLIC, None, api.origin()))
        .collect();
    Ok(json!({
        "items": out,
        "total": total,
        "has_more": offset.saturating_add(limit) < total
    }))
}
