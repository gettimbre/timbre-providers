//! Public catalog ops: `search` (with `kinds`), `fetch`, `album`, `artist`.

use crate::client::BcClient;
use crate::codes::{NOT_FOUND, UPSTREAM_DECODE};
use crate::model::{Native, art_key, image_id, native_of_url, permalink, wire_id};
use crate::page::{attr_json, element_text, grid, meta};
use crate::wire::{PUBLIC, Release, finish, search_hit};
use serde_json::{Map, Value, json};
use timbre_provider_sdk::PluginError;

pub(crate) fn page_args(params: &Value, default: u64, max: u64) -> (u64, u64) {
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max);
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(10_000);
    (offset, limit)
}

pub(crate) fn native_param(params: &Value) -> Result<Native, PluginError> {
    params
        .get("native")
        .and_then(Value::as_str)
        .or_else(|| params.get("id").and_then(Value::as_str))
        .filter(|s| s.len() <= 256)
        .and_then(Native::parse)
        .ok_or_else(|| PluginError::invalid_request("missing or malformed Bandcamp id"))
}

fn search_filter(params: &Value) -> Option<&'static str> {
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    match kinds.as_slice() {
        [] => Some(""),
        ["track"] => Some("t"),
        ["album"] => Some("a"),
        ["artist"] => Some("b"),
        k if k.iter().any(|x| matches!(*x, "track" | "album" | "artist")) => Some(""),
        _ => None,
    }
}

pub(crate) fn search(c: &BcClient, params: &Value) -> Result<Value, PluginError> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let (offset, limit) = page_args(params, 20, 50);
    let Some(filter) = search_filter(params).filter(|_| !query.is_empty()) else {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    };
    let wanted: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let body =
        json!({ "search_text": query, "search_filter": filter, "full_page": true, "fan_id": null });
    let resp = c.api(
        "/api/bcsearch_public_api/1/autocomplete_elastic",
        Some(&body),
        None,
    )?;
    let all: Vec<Value> = resp
        .pointer("/auto/results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(search_hit)
        .filter(|i| {
            wanted.is_empty()
                || i.get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| wanted.contains(&k))
        })
        .collect();
    let total = all.len() as u64;
    let items: Vec<Value> = all
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(usize::try_from(limit).unwrap_or(50))
        .collect();
    let has_more = offset + (items.len() as u64) < total;
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

pub(crate) fn release(c: &BcClient, native: &Native) -> Result<Release, PluginError> {
    let (sub, path) = native
        .page()
        .ok_or_else(|| PluginError::invalid_request("not a release id"))?;
    let html = c.page(&c.site(sub, &path))?;
    Release::parse(native.clone(), &html).ok_or_else(|| {
        PluginError::new(UPSTREAM_DECODE, "Bandcamp page has no release data", true)
            .with_status(502)
    })
}

pub(crate) struct ArtistPage {
    pub(crate) item: Value,
    pub(crate) releases: Vec<Value>,
}

pub(crate) fn artist_page(c: &BcClient, sub: &str) -> Result<ArtistPage, PluginError> {
    let html = c.page(&c.site(sub, "/music"))?;
    let band = attr_json(&html, "data-band").unwrap_or(Value::Null);
    let native = Native::Artist(sub.to_owned());
    let name = band
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| element_text(&html, "id=\"band-name-location\"", "</span>"))
        .or_else(|| meta(&html, "og:title"))
        .unwrap_or_else(|| sub.to_owned());
    let bio =
        element_text(&html, "id=\"bio-text\"", "</p>").or_else(|| meta(&html, "og:description"));
    let photo = band.get("image_id").and_then(Value::as_u64).or_else(|| {
        meta(&html, "og:image")
            .and_then(|u| image_id(&u))
            .filter(|(_, rel)| !rel)
            .map(|(i, _)| i)
    });
    let mut m = Map::new();
    m.insert("kind".into(), json!("artist"));
    m.insert("id".into(), json!(wire_id(&native)));
    m.insert("native".into(), json!(native.encode()));
    m.insert("title".into(), json!(name));
    m.insert("description".into(), json!(bio));
    m.insert("permalink_url".into(), json!(permalink(&native)));
    m.insert("scope".into(), json!(PUBLIC));
    if let Some(k) = art_key(photo, false) {
        m.insert("art_url".into(), json!(crate::model::art_url(&k)));
        m.insert("art_key".into(), json!(k));
    }
    let item = finish(Value::Object(m));
    let credit = json!([{ "id": wire_id(&native), "name": name, "role": "main" }]);
    let releases = grid(&html)
        .into_iter()
        .filter_map(|g| {
            let n = native_of_url(&g.href, Some(sub))?;
            let kind = match n {
                Native::Album(..) => "album",
                Native::Track(..) => "track",
                _ => return None,
            };
            let art = g.art.as_deref().and_then(image_id).and_then(|(i, r)| art_key(Some(i), r));
            let artists = g.artist.as_ref().map_or_else(|| credit.clone(), |a| json!([{ "id": wire_id(&native), "name": a, "role": "main" }]));
            Some(finish(json!({
                "kind": kind, "id": wire_id(&n), "native": n.encode(), "title": g.title,
                "artists": artists, "art_key": art, "art_url": art.as_deref().and_then(crate::model::art_url),
                "permalink_url": permalink(&n), "scope": PUBLIC,
            })))
        })
        .collect();
    Ok(ArtistPage { item, releases })
}

pub(crate) fn fetch_one(c: &BcClient, native: &Native) -> Result<Option<Value>, PluginError> {
    let found = match native {
        Native::Artist(sub) => Some(artist_page(c, sub)?.item),
        Native::Album(..) => release(c, native)?.album_item(),
        Native::Track(..) | Native::AlbumTrack(..) => {
            let r = release(c, native)?;
            r.find_track().and_then(|t| r.track_item(t))
        }
        Native::Collection | Native::Wishlist => None,
    };
    Ok(found)
}

pub(crate) fn fetch(c: &BcClient, params: &Value) -> Result<Value, PluginError> {
    let refs = params
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
    let mut items = Vec::new();
    for raw in refs.iter().take(50) {
        let id = raw
            .as_str()
            .or_else(|| raw.get("native").and_then(Value::as_str))
            .or_else(|| raw.get("id").and_then(Value::as_str));
        let Some(native) = id.filter(|s| s.len() <= 256).and_then(Native::parse) else {
            continue;
        };
        match fetch_one(c, &native) {
            Ok(Some(item)) => items.push(item),
            Ok(None) => {}
            Err(e) if e.code == NOT_FOUND => {}
            Err(e) => return Err(e),
        }
    }
    Ok(json!({ "items": items }))
}

pub(crate) fn album(c: &BcClient, params: &Value) -> Result<Value, PluginError> {
    let native = match native_param(params)? {
        Native::AlbumTrack(sub, slug, _) => Native::Album(sub, slug),
        n @ (Native::Album(..) | Native::Track(..)) => n,
        _ => return Err(PluginError::invalid_request("not an album id")),
    };
    let r = release(c, &native)?;
    let album = r
        .album_item()
        .or_else(|| r.find_track().and_then(|t| r.track_item(t)))
        .ok_or_else(|| PluginError::not_found("album not found"))?;
    Ok(json!({ "album": album, "tracks": r.track_items() }))
}

pub(crate) fn artist(c: &BcClient, params: &Value) -> Result<Value, PluginError> {
    let Native::Artist(sub) = native_param(params)? else {
        return Err(PluginError::invalid_request("not an artist id"));
    };
    let page = artist_page(c, &sub)?;
    let (albums, tracks): (Vec<Value>, Vec<Value>) = page
        .releases
        .into_iter()
        .partition(|i| i.get("kind").and_then(Value::as_str) == Some("album"));
    Ok(json!({ "artist": page.item, "top_tracks": tracks, "albums": albums, "similar": [] }))
}
