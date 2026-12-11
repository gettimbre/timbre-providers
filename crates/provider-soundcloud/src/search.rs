//! `search` over api-v2: one requested kind uses its dedicated endpoint,
//! several or none use the mixed `/search` results.

use crate::client::ScHttpClient;
use crate::model::{ScCollectionResp, ScPlaylist, ScTrack, ScUser};
use crate::wire::{playlist_scope, playlist_to_wire, track_scope, track_to_wire, user_to_wire};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

fn requested_kinds(params: &Value) -> Vec<String> {
    let mut kinds: Vec<String> =
        params
            .get("kinds")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
    if kinds.is_empty()
        && let Some(t) = params
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| *t != "all")
    {
        kinds.push(t.to_owned());
    }
    kinds.sort();
    kinds.dedup();
    kinds
}

fn to_wire(client: &ScHttpClient, raw: &Value, allowed: &[String]) -> Option<Value> {
    let art = client.art_base();
    let ok = |k: &str| allowed.is_empty() || allowed.iter().any(|a| a == k);
    match raw.get("kind").and_then(Value::as_str) {
        Some("track") if ok("track") => {
            let t: ScTrack = serde_json::from_value(raw.clone()).ok()?;
            Some(track_to_wire(&t, art, track_scope(&t)))
        }
        Some("playlist") => {
            let p: ScPlaylist = serde_json::from_value(raw.clone()).ok()?;
            let w = playlist_to_wire(&p, art, playlist_scope(&p));
            ok(w.get("kind").and_then(Value::as_str).unwrap_or("playlist")).then_some(w)
        }
        Some("user") if ok("artist") => {
            let u: ScUser = serde_json::from_value(raw.clone()).ok()?;
            Some(user_to_wire(&u, art))
        }
        _ => None,
    }
}

pub(crate) fn search(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    }
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 50)
        .to_string();
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .to_string();
    let kinds = requested_kinds(params);
    let path = match kinds.as_slice() {
        [k] if k == "track" => "/search/tracks",
        [k] if k == "album" => "/search/albums",
        [k] if k == "playlist" => "/search/playlists_without_albums",
        [k] if k == "artist" => "/search/users",
        _ => "/search",
    };
    let resp: ScCollectionResp<Value> = client.get_api_json(
        path,
        &[
            ("q", query),
            ("limit", &limit),
            ("offset", &offset),
            ("linked_partitioning", "1"),
        ],
        token,
    )?;
    let items: Vec<Value> = resp
        .collection
        .iter()
        .filter_map(|raw| to_wire(client, raw, &kinds))
        .collect();
    Ok(json!({
        "items": items,
        "total": resp.total_results,
        "has_more": resp.next_href.is_some_and(|n| !n.is_empty()),
        "degraded": null
    }))
}
