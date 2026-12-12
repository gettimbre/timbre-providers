//! `search` (Development Mode caps `limit` at 10) and `fetch` with batch
//! endpoints first and per-id fallback once a batch call is refused
//! (`GET /tracks|albums|artists?ids=` were removed for Dev Mode apps in Feb 2026).

use crate::api::{Authed, page_args};
use crate::audio::AudioSource;
use crate::model::{Album, Artist, Native, Paging, Playlist, Track};
use crate::wire::{
    PRIVATE, PUBLIC, album_to_wire, artist_to_wire, liked_wire, playlist_to_wire, track_to_wire,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use timbre_provider_sdk::PluginError;

const SEARCH_MAX: u64 = 10;

#[derive(Default)]
/// Each flag turns `true` once the batch endpoint was refused.
pub(crate) struct BatchSupport {
    tracks: AtomicBool,
    albums: AtomicBool,
    artists: AtomicBool,
}

#[derive(Default, Deserialize)]
struct SearchResp {
    #[serde(default)]
    tracks: Option<Paging<Option<Track>>>,
    #[serde(default)]
    albums: Option<Paging<Option<Album>>>,
    #[serde(default)]
    artists: Option<Paging<Option<Artist>>>,
    #[serde(default)]
    playlists: Option<Paging<Option<Playlist>>>,
}

fn market() -> (&'static str, String) {
    ("market", "from_token".to_owned())
}

/// Host `kinds` list first, then a single legacy `type`; none means all four.
fn search_types(params: &Value) -> String {
    const KNOWN: [&str; 4] = ["track", "album", "artist", "playlist"];
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
    if kinds.is_empty() {
        kinds.extend(params.get("type").and_then(Value::as_str));
    }
    let picked: Vec<&str> = KNOWN.into_iter().filter(|k| kinds.contains(k)).collect();
    if picked.is_empty() {
        KNOWN.join(",")
    } else {
        picked.join(",")
    }
}

pub(crate) fn search(api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Ok(json!({ "items": [], "total": 0, "has_more": false, "degraded": null }));
    }
    let (offset, limit) = page_args(params, SEARCH_MAX, SEARCH_MAX);
    let types = search_types(params);
    let r: SearchResp = api.catalog_get(
        "/search",
        &[
            ("q", query.to_owned()),
            ("type", types),
            ("limit", limit.to_string()),
            ("offset", offset.to_string()),
            market(),
        ],
    )?;
    let mut items = Vec::new();
    let (mut total, mut has_more) = (0_u64, false);
    let mut tally = |t: Option<u64>, next: bool| {
        total = total.saturating_add(t.unwrap_or(0));
        has_more |= next;
    };
    if let Some(p) = r.tracks {
        tally(p.total, p.next.is_some());
        items.extend(
            p.items
                .iter()
                .flatten()
                .filter_map(|t| track_to_wire(t, PUBLIC, None)),
        );
    }
    if let Some(p) = r.albums {
        tally(p.total, p.next.is_some());
        items.extend(
            p.items
                .iter()
                .flatten()
                .filter_map(|a| album_to_wire(a, PUBLIC)),
        );
    }
    if let Some(p) = r.artists {
        tally(p.total, p.next.is_some());
        items.extend(
            p.items
                .iter()
                .flatten()
                .filter_map(|a| artist_to_wire(a, PUBLIC)),
        );
    }
    if let Some(p) = r.playlists {
        tally(p.total, p.next.is_some());
        items.extend(
            p.items
                .iter()
                .flatten()
                .filter_map(|pl| playlist_to_wire(pl, PUBLIC)),
        );
    }
    let degraded = (limit < page_args(params, SEARCH_MAX, 50).1).then_some("limit_capped_at_10");
    Ok(json!({ "items": items, "total": total, "has_more": has_more, "degraded": degraded }))
}

/// Batch `GET {path}?ids=` returning `{key: [T|null]}`; on refusal flips
/// `flag` and falls back to `GET {path}/{id}` per id.
fn hydrate<T: DeserializeOwned + Clone>(
    api: &Authed<'_>,
    path: &str,
    key: &str,
    ids: &[String],
    chunk: usize,
    flag: &AtomicBool,
    id_of: fn(&T) -> Option<String>,
) -> Result<HashMap<String, T>, PluginError> {
    let mut out = HashMap::new();
    for group in ids.chunks(chunk) {
        if group.is_empty() {
            continue;
        }
        if !flag.load(Ordering::Relaxed) {
            let batch: Result<HashMap<String, Vec<Option<T>>>, PluginError> =
                api.catalog_get(path, &[("ids", group.join(",")), market()]);
            match batch {
                Ok(mut map) => {
                    for item in map.remove(key).unwrap_or_default().into_iter().flatten() {
                        if let Some(id) = id_of(&item) {
                            out.insert(id, item);
                        }
                    }
                    continue;
                }
                Err(e) if matches!(e.status, 403 | 404 | 400) || e.code == "invalid_request" => {
                    flag.store(true, Ordering::Relaxed);
                }
                Err(e) => return Err(e),
            }
        }
        for id in group {
            match api.catalog_get::<T>(&format!("{path}/{id}"), &[market()]) {
                Ok(item) => {
                    out.insert(id.clone(), item);
                }
                Err(e) if e.status == 404 || e.status == 400 => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(out)
}

/// Track metadata from librespot (spclient) when the Web API refuses with
/// 429 or 5xx, so cross-source matching still gets title, artists,
/// duration and ISRC.
fn tracks_from_librespot(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    ids: &[String],
    cause: &PluginError,
) -> Result<HashMap<String, Track>, PluginError> {
    let _ = writeln!(
        std::io::stderr(),
        "fetch: Web API tracks failed ({}); using librespot metadata",
        cause.code
    );
    let token = api.token(false)?;
    let mut out = HashMap::new();
    for id in ids {
        match source.track_meta(&api.acct.id, &token, id) {
            Ok(t) => {
                out.insert(id.clone(), t);
            }
            Err(e) if matches!(e.status, 400 | 404 | 409) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

pub(crate) fn fetch(
    api: &Authed<'_>,
    batch: &BatchSupport,
    source: &dyn AudioSource,
    params: &Value,
) -> Result<Value, PluginError> {
    let refs = params
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
    let keys: Vec<Native> = refs
        .iter()
        .filter_map(|e| {
            e.as_str().or_else(|| {
                e.get("native")
                    .or_else(|| e.get("id"))
                    .and_then(Value::as_str)
            })
        })
        .filter_map(Native::parse)
        .collect();
    let pick =
        |f: fn(&Native) -> Option<&String>| keys.iter().filter_map(f).cloned().collect::<Vec<_>>();
    let track_ids = pick(|k| {
        if let Native::Track(i) = k {
            Some(i)
        } else {
            None
        }
    });
    let tracks = match hydrate::<Track>(
        api,
        "/tracks",
        "tracks",
        &track_ids,
        50,
        &batch.tracks,
        |t| t.id.clone(),
    ) {
        Ok(tracks) => tracks,
        Err(e) if e.status == 429 || e.status >= 500 => {
            tracks_from_librespot(api, source, &track_ids, &e)?
        }
        Err(e) => return Err(e),
    };
    let albums = hydrate::<Album>(
        api,
        "/albums",
        "albums",
        &pick(|k| {
            if let Native::Album(i) = k {
                Some(i)
            } else {
                None
            }
        }),
        20,
        &batch.albums,
        |a| a.id.clone(),
    )?;
    let artists = hydrate::<Artist>(
        api,
        "/artists",
        "artists",
        &pick(|k| {
            if let Native::Artist(i) = k {
                Some(i)
            } else {
                None
            }
        }),
        50,
        &batch.artists,
        |a| a.id.clone(),
    )?;
    let mut items = Vec::with_capacity(keys.len());
    for key in &keys {
        let item = match key {
            Native::Track(id) => tracks.get(id).and_then(|t| track_to_wire(t, PUBLIC, None)),
            Native::Album(id) => albums.get(id).and_then(|a| album_to_wire(a, PUBLIC)),
            Native::Artist(id) => artists.get(id).and_then(|a| artist_to_wire(a, PUBLIC)),
            Native::Playlist(id) => {
                match api.get::<Playlist>(&format!("/playlists/{id}"), &[market()]) {
                    Ok(p) => {
                        let scope = if p.public == Some(true) {
                            PUBLIC
                        } else {
                            PRIVATE
                        };
                        playlist_to_wire(&p, scope)
                    }
                    Err(e) if e.status == 404 || e.status == 403 => None,
                    Err(e) => return Err(e),
                }
            }
            Native::Liked => {
                let p: Paging<Value> = api.get("/me/tracks", &[("limit", "1".to_owned())])?;
                Some(liked_wire(p.total))
            }
        };
        items.extend(item);
    }
    Ok(json!({ "items": items }))
}
