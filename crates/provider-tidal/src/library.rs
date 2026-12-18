//! Account library: typed `collections`, `collection_items` and
//! `library.write` (favorites and ETag-guarded playlist edits).

use crate::api::{Api, page_args, paged, raw_items};
use crate::client::Method;
use crate::discovery::{album_items, album_tracks};
use crate::meta::{self, PRIVATE, PUBLIC, favorites_wire, liked, playlist_scope};
use crate::model::{Native, id_of, target};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const UPSTREAM_MAX: u64 = 100;

fn window(
    api: &Api<'_>,
    path: &str,
    offset: u64,
    limit: u64,
    extra: &[(&str, String)],
) -> Result<(Vec<Value>, Option<u64>, bool), PluginError> {
    let mut collected = Vec::new();
    let mut at = offset;
    let mut total = None;
    let mut has_more = false;
    while (collected.len() as u64) < limit {
        let take = (limit - collected.len() as u64).min(UPSTREAM_MAX);
        let block = api.page(path, at, take, extra)?;
        if total.is_none() {
            total = block.get("totalNumberOfItems").and_then(Value::as_u64);
        }
        let batch = block
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let batch_len = batch.len() as u64;
        at = at.saturating_add(batch_len);
        has_more = batch_len > 0 && total.is_some_and(|t| at < t);
        collected.extend(batch);
        if !has_more || batch_len == 0 {
            break;
        }
    }
    Ok((collected, total, has_more))
}

fn favorites(api: &Api<'_>, section: &str, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let uid = api.user_id()?;
    let (raw, total, has_more) = window(
        api,
        &format!("/users/{uid}/favorites/{section}"),
        offset,
        limit,
        &[
            ("order", "DATE".to_owned()),
            ("orderDirection", "DESC".to_owned()),
        ],
    )?;
    let block = json!({ "items": raw });
    let items: Vec<Value> = raw_items(&block)
        .iter()
        .filter_map(|r| api.item(section, r, PRIVATE))
        .map(liked)
        .collect();
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

/// Own and followed playlists; older API versions only offer `/playlists`.
fn playlists(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let uid = api.user_id()?;
    let (skip, take) = if offset == 0 {
        (0, limit.saturating_sub(1).max(1))
    } else {
        (offset - 1, limit)
    };
    let (raw, raw_total, has_more) = match window(
        api,
        &format!("/users/{uid}/playlistsAndFavoritePlaylists"),
        skip,
        take,
        &[],
    ) {
        Err(e) if e.status == 404 => {
            window(api, &format!("/users/{uid}/playlists"), skip, take, &[])?
        }
        other => other?,
    };
    let total = raw_total.map(|t| t + 1);
    if offset == 0 && limit == 1 {
        return Ok(json!({
            "items": [favorites_wire()],
            "total": total,
            "has_more": !raw.is_empty(),
        }));
    }
    let mut items = if offset == 0 {
        vec![favorites_wire()]
    } else {
        Vec::new()
    };
    items.extend(
        raw.iter()
            .map(|e| e.get("playlist").unwrap_or(e))
            .take(usize::try_from(take).unwrap_or(usize::MAX))
            .filter_map(|p| meta::playlist(p, PRIVATE, &api.art)),
    );
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

pub(crate) fn collections(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 50, 200);
    match params
        .get("collection_kind")
        .and_then(Value::as_str)
        .unwrap_or("playlists")
    {
        "liked_tracks" => favorites(api, "tracks", offset, limit),
        "saved_albums" => favorites(api, "albums", offset, limit),
        "followed_artists" => favorites(api, "artists", offset, limit),
        "playlists" => playlists(api, offset, limit),
        other => Err(PluginError::invalid_request(format!(
            "unknown collection kind `{other}`"
        ))),
    }
}

pub(crate) fn collection_items(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 100, 100);
    match target(params, None)? {
        Native::Favorites => favorites(api, "tracks", offset, limit),
        Native::Playlist(id) => {
            let head = api.get(&format!("/playlists/{id}"), &[])?;
            let scope = playlist_scope(&head);
            let block = api.page(&format!("/playlists/{id}/items"), offset, limit, &[])?;
            let items: Vec<Value> = raw_items(&block)
                .iter()
                .filter_map(|t| meta::track(t, None, scope, &api.art))
                .collect();
            Ok(paged(&block, offset, &items))
        }
        Native::Mix(id) => {
            let block = api.page(&format!("/mixes/{id}/items"), offset, limit, &[])?;
            let items: Vec<Value> = raw_items(&block)
                .iter()
                .filter_map(|t| meta::track(t, None, PRIVATE, &api.art))
                .collect();
            Ok(paged(&block, offset, &items))
        }
        Native::Album(id) => {
            let album = api.get(&format!("/albums/{id}"), &[])?;
            let (raw, total) = album_items(api, &id, offset, limit)?;
            let items = album_tracks(api, &album, &raw, PUBLIC);
            let has_more = total.is_some_and(|t| offset + (raw.len() as u64) < t);
            Ok(json!({ "items": items, "total": total, "has_more": has_more }))
        }
        _ => Err(PluginError::invalid_request("not a collection id")),
    }
}

fn track_ids(params: &Value) -> Result<Vec<String>, PluginError> {
    let ids: Vec<String> = params
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|t| match target(t, None)? {
            Native::Track(id) => Ok(id),
            _ => Err(PluginError::invalid_request("playlists only hold tracks")),
        })
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Err(PluginError::invalid_request("no tracks given"));
    }
    Ok(ids)
}

fn favorite(api: &Api<'_>, target: &Native, add: bool) -> Result<(), PluginError> {
    let (section, key, id) = match target {
        Native::Track(id) => ("tracks", "trackIds", id),
        Native::Album(id) => ("albums", "albumIds", id),
        Native::Artist(id) => ("artists", "artistIds", id),
        Native::Playlist(id) => ("playlists", "uuids", id),
        Native::Favorites | Native::Mix(_) => {
            return Err(PluginError::invalid_request("cannot like this collection"));
        }
    };
    let uid = api.user_id()?;
    let base = format!("/users/{uid}/favorites/{section}");
    if add {
        let form = [(key, id.clone()), ("onArtifactNotFound", "FAIL".to_owned())];
        api.send(Method::Post, &base, &[], &form, &[])?;
    } else {
        api.send(Method::Delete, &format!("{base}/{id}"), &[], &[], &[])?;
    }
    Ok(())
}

fn etag(api: &Api<'_>, id: &str) -> Result<Vec<(&'static str, String)>, PluginError> {
    let reply = api.send(Method::Get, &format!("/playlists/{id}"), &[], &[], &[])?;
    Ok(reply
        .etag
        .map_or_else(Vec::new, |e| vec![("If-None-Match", e)]))
}

/// Positions of the wanted tracks, read page by page.
fn indices_of(api: &Api<'_>, id: &str, wanted: &[String]) -> Result<Vec<u64>, PluginError> {
    let mut found = Vec::new();
    let mut offset = 0_u64;
    for _ in 0..50 {
        let block = api.page(&format!("/playlists/{id}/items"), offset, 100, &[])?;
        let list: Vec<Value> = block
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (i, entry) in list.iter().enumerate() {
            let item = entry.get("item").unwrap_or(entry);
            if id_of(item).is_some_and(|t| wanted.contains(&t)) {
                found.push(offset + i as u64);
            }
        }
        offset += list.len() as u64;
        let total = block
            .get("totalNumberOfItems")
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
    Ok(found)
}

fn edit_playlist(api: &Api<'_>, id: &str, tracks: &[String], add: bool) -> Result<(), PluginError> {
    if add {
        let headers = etag(api, id)?;
        let form = [
            ("trackIds", tracks.join(",")),
            ("onDupes", "SKIP".to_owned()),
            ("onArtifactNotFound", "FAIL".to_owned()),
        ];
        api.send(
            Method::Post,
            &format!("/playlists/{id}/items"),
            &[],
            &form,
            &headers,
        )?;
    } else {
        let indices = indices_of(api, id, tracks)?;
        let headers = etag(api, id)?;
        let list: Vec<String> = indices.iter().map(u64::to_string).collect();
        let path = format!("/playlists/{id}/items/{}", list.join(","));
        api.send(Method::Delete, &path, &[], &[], &headers)?;
    }
    Ok(())
}

pub(crate) fn library_write(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.user_id()?;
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
            let tracks = track_ids(params)?;
            match target(params, Some("playlist"))? {
                Native::Favorites => {
                    for t in tracks {
                        favorite(api, &Native::Track(t), add)?;
                    }
                }
                Native::Playlist(id) => edit_playlist(api, &id, &tracks, add)?,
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
