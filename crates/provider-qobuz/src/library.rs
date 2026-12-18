//! Account library: typed `collections`, `collection_items` and
//! `library.write` (favorites and playlist edits).

use crate::catalog::{Api, page_args};
use crate::discovery::{album_tracks, album_with_tracks};
use crate::model::{Native, id_of, target};
use crate::wire::{self, PRIVATE, PUBLIC, favorites_wire, liked, playlist_scope};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

fn page(block: Option<&Value>, offset: u64, items: &[Value]) -> Value {
    let raw_len = block
        .and_then(|b| b.get("items"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as u64;
    let total = block.and_then(|b| b.get("total")).and_then(Value::as_u64);
    let has_more = raw_len > 0 && total.is_some_and(|t| offset + raw_len < t);
    json!({ "items": items, "total": total, "has_more": has_more })
}

fn favorites(api: &Api<'_>, section: &str, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let resp = api.get(
        "favorite/getUserFavorites",
        &[
            ("type", section.to_owned()),
            ("limit", limit.to_string()),
            ("offset", offset.to_string()),
        ],
    )?;
    let block = resp.get(section);
    let items: Vec<Value> = block
        .and_then(|b| b.get("items"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| api.item(section, r, PRIVATE))
        .map(liked)
        .collect();
    Ok(page(block, offset, &items))
}

pub(crate) fn collections(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.token()?;
    let (offset, limit) = page_args(params, 50, 500);
    match params
        .get("collection_kind")
        .and_then(Value::as_str)
        .unwrap_or("playlists")
    {
        "liked_tracks" => favorites(api, "tracks", offset, limit),
        "saved_albums" => favorites(api, "albums", offset, limit),
        "followed_artists" => favorites(api, "artists", offset, limit),
        "playlists" => {
            let (skip, take) = if offset == 0 {
                (0, limit - 1)
            } else {
                (offset - 1, limit)
            };
            let resp = api.get(
                "playlist/getUserPlaylists",
                &[
                    ("limit", take.max(1).to_string()),
                    ("offset", skip.to_string()),
                ],
            )?;
            let block = resp.get("playlists");
            let mut items = if offset == 0 {
                vec![favorites_wire()]
            } else {
                Vec::new()
            };
            items.extend(
                block
                    .and_then(|b| b.get("items"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(usize::try_from(take).unwrap_or(usize::MAX))
                    .filter_map(|p| wire::playlist(p, PRIVATE, &api.art)),
            );
            let mut out = page(block, skip, &items);
            if offset == 0 && limit == 1 {
                let raw_total = block.and_then(|b| b.get("total")).and_then(Value::as_u64);
                if let Some(m) = out.as_object_mut() {
                    m.insert("has_more".into(), json!(raw_total.is_some_and(|t| t > 0)));
                }
            }
            if let (Some(t), Some(m)) = (
                out.get("total").and_then(Value::as_u64),
                out.as_object_mut(),
            ) {
                m.insert("total".into(), json!(t + 1));
            }
            Ok(out)
        }
        other => Err(PluginError::invalid_request(format!(
            "unknown collection kind `{other}`"
        ))),
    }
}

pub(crate) fn collection_items(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 100, 500);
    match target(params, None)? {
        Native::Favorites => {
            api.token()?;
            favorites(api, "tracks", offset, limit)
        }
        Native::Playlist(id) => {
            let resp = api.get(
                "playlist/get",
                &[
                    ("playlist_id", id),
                    ("extra", "tracks".into()),
                    ("limit", limit.to_string()),
                    ("offset", offset.to_string()),
                ],
            )?;
            let scope = playlist_scope(&resp);
            let block = resp.get("tracks");
            let items: Vec<Value> = block
                .and_then(|b| b.get("items"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| wire::track(t, None, scope, &api.art))
                .collect();
            Ok(page(block, offset, &items))
        }
        Native::Album(id) => {
            let raw = album_with_tracks(api, &id, offset, limit)?;
            Ok(page(
                raw.get("tracks"),
                offset,
                &album_tracks(api, &raw, PUBLIC),
            ))
        }
        _ => Err(PluginError::invalid_request("not a collection id")),
    }
}

fn ids_of(params: &Value, key: &str) -> Vec<Native> {
    params
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| target(t, None).ok())
        .collect()
}

fn track_ids(list: &[Native]) -> Result<String, PluginError> {
    let ids: Vec<&str> = list
        .iter()
        .map(|n| match n {
            Native::Track(id) => Ok(id.as_str()),
            _ => Err(PluginError::invalid_request("playlists only hold tracks")),
        })
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Err(PluginError::invalid_request("no tracks given"));
    }
    Ok(ids.join(","))
}

fn favorite(api: &Api<'_>, target: &Native, add: bool) -> Result<(), PluginError> {
    let endpoint = if add {
        "favorite/create"
    } else {
        "favorite/delete"
    };
    let (key, id) = match target {
        Native::Track(id) => ("track_ids", id),
        Native::Album(id) => ("album_ids", id),
        Native::Artist(id) => ("artist_ids", id),
        Native::Playlist(id) => {
            let op = if add {
                "playlist/subscribe"
            } else {
                "playlist/unsubscribe"
            };
            api.post(op, &[("playlist_id", id.clone())])?;
            return Ok(());
        }
        Native::Favorites => {
            return Err(PluginError::invalid_request(
                "cannot like the favorites list",
            ));
        }
    };
    api.post(endpoint, &[(key, id.clone())])?;
    Ok(())
}

/// `playlist/deleteTracks` takes `playlist_track_id`s, so the list is read first.
fn playlist_entry_ids(api: &Api<'_>, id: &str, tracks: &str) -> Result<String, PluginError> {
    let wanted: Vec<&str> = tracks.split(',').collect();
    let mut found = Vec::new();
    let mut offset = 0_u64;
    for _ in 0..20 {
        let resp = api.get(
            "playlist/get",
            &[
                ("playlist_id", id.to_owned()),
                ("extra", "tracks".into()),
                ("limit", "500".into()),
                ("offset", offset.to_string()),
            ],
        )?;
        let list = resp
            .pointer("/tracks/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for t in &list {
            if id_of(t).is_some_and(|tid| wanted.contains(&tid.as_str()))
                && let Some(entry) = t
                    .get("playlist_track_id")
                    .map(|v| v.to_string().trim_matches('"').to_owned())
            {
                found.push(entry);
            }
        }
        offset += list.len() as u64;
        let total = resp
            .pointer("/tracks/total")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if list.is_empty() || offset >= total {
            break;
        }
    }
    if found.is_empty() {
        return Err(PluginError::not_found(
            "none of the tracks are in this playlist",
        ));
    }
    Ok(found.join(","))
}

pub(crate) fn library_write(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.token()?;
    match params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        action @ ("like" | "unlike") => {
            favorite(api, &target(params, Some("target"))?, action == "like")?;
        }
        action @ ("playlist_add" | "playlist_remove") => {
            let add = action == "playlist_add";
            let tracks = ids_of(params, "tracks");
            match target(params, Some("playlist"))? {
                Native::Favorites => {
                    for t in &tracks {
                        favorite(api, t, add)?;
                    }
                }
                Native::Playlist(id) => {
                    let ids = track_ids(&tracks)?;
                    if add {
                        api.post(
                            "playlist/addTracks",
                            &[
                                ("playlist_id", id),
                                ("track_ids", ids),
                                ("no_duplicate", "true".into()),
                            ],
                        )?;
                    } else {
                        let entries = playlist_entry_ids(api, &id, &ids)?;
                        api.post(
                            "playlist/deleteTracks",
                            &[("playlist_id", id), ("playlist_track_ids", entries)],
                        )?;
                    }
                }
                _ => {
                    return Err(PluginError::invalid_request(
                        "playlist target must be a playlist",
                    ));
                }
            }
        }
        other => {
            return Err(PluginError::invalid_request(format!(
                "unknown library action `{other}`"
            )));
        }
    }
    Ok(json!({}))
}
