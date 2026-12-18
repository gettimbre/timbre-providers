//! Account linking (`media-user-token` via `/v1/me/storefront`), public
//! catalog charts, and personal Apple Music library (`collections`,
//! `collection_items`).

use crate::catalog::Api;
use crate::client::{AppleClient, derive_account_id, parse_user_token_value};
use crate::meta::{self, PRIVATE, PUBLIC, liked};
use crate::model::{Native, page_args, target, text};
use crate::setup::PASTE_INSTRUCTIONS;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

pub(crate) fn begin_link() -> Value {
    json!({
        "kind": "token_prompt",
        "instructions": PASTE_INSTRUCTIONS,
    })
}

pub(crate) fn complete_link(client: &AppleClient, params: &Value) -> Result<Value, PluginError> {
    let token = params
        .get("secret")
        .and_then(parse_user_token_value)
        .ok_or_else(|| {
            PluginError::invalid_request(
                "paste a valid Apple Music media-user-token (raw value, Cookie/Media-User-Token header, or JSON)",
            )
        })?;
    let (storefront, name) = client.me_storefront(&token)?;
    let account_id = derive_account_id(&storefront, &token);
    Ok(json!({
        "account_id": account_id,
        "display": format!("Apple Music ({name})"),
        "generation": 1,
        "credential": token,
    }))
}

fn has_next(resp: &Value) -> bool {
    text(resp, "/next").is_some()
}

const MAX_UPSTREAM_LIMIT: u64 = 100;

fn me_window(
    api: &Api<'_>,
    subpath: &str,
    offset: u64,
    limit: u64,
    extra: &[(&str, String)],
    what: &str,
) -> Result<(Vec<Value>, Option<u64>, bool), PluginError> {
    let mut raw = Vec::new();
    let mut at = offset;
    let mut total = None;
    let mut more = false;
    while (raw.len() as u64) < limit {
        let take = (limit - raw.len() as u64).min(MAX_UPSTREAM_LIMIT);
        let mut q = vec![("limit", take.to_string()), ("offset", at.to_string())];
        q.extend_from_slice(extra);
        let resp = api.me_get(subpath, &q, what)?;
        if total.is_none() {
            total = resp.pointer("/meta/total").and_then(Value::as_u64);
        }
        let batch = resp
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let batch_len = batch.len() as u64;
        at = at.saturating_add(batch_len);
        more = has_next(&resp) && batch_len > 0;
        raw.extend(batch);
        if !more || batch_len == 0 {
            break;
        }
    }
    Ok((raw, total, more))
}

fn library_songs(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let (raw, total, has_more) = me_window(
        api,
        "/library/songs",
        offset,
        limit,
        &[
            ("include", "catalog".to_owned()),
            ("include[songs]", "artists,albums".to_owned()),
        ],
        "browse your Apple Music library songs",
    )?;
    let sf = api.storefront();
    let art_base = api.art_base();
    let items: Vec<Value> = raw
        .iter()
        .filter_map(|s| meta::track(s, None, PRIVATE, sf, art_base))
        .map(liked)
        .collect();
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

fn library_albums(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let (raw, total, has_more) = me_window(
        api,
        "/library/albums",
        offset,
        limit,
        &[
            ("include", "catalog".to_owned()),
            ("include[albums]", "artists".to_owned()),
        ],
        "browse your saved Apple Music albums",
    )?;
    let sf = api.storefront();
    let art_base = api.art_base();
    let items: Vec<Value> = raw
        .iter()
        .filter_map(|a| meta::album(a, PRIVATE, sf, art_base))
        .map(liked)
        .collect();
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

fn library_artists(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let (raw, total, has_more) = me_window(
        api,
        "/library/artists",
        offset,
        limit,
        &[("include", "catalog".to_owned())],
        "browse your Apple Music library artists",
    )?;
    let sf = api.storefront();
    let art_base = api.art_base();
    let items: Vec<Value> = raw
        .iter()
        .filter_map(|a| meta::artist(a, PRIVATE, sf, art_base))
        .map(liked)
        .collect();
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

fn library_playlists(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    let (skip, take) = if offset == 0 {
        (0, limit.saturating_sub(1).max(1))
    } else {
        (offset - 1, limit)
    };
    let (raw, raw_total, has_more) = me_window(
        api,
        "/library/playlists",
        skip,
        take,
        &[("include", "catalog".to_owned())],
        "browse your Apple Music playlists",
    )?;
    let total = raw_total.map(|t| t.saturating_add(1));
    if offset == 0 && limit == 1 {
        return Ok(json!({
            "items": [meta::favorites_wire()],
            "total": total,
            "has_more": !raw.is_empty(),
        }));
    }
    let mut items = if offset == 0 {
        vec![meta::favorites_wire()]
    } else {
        Vec::new()
    };
    items.extend(
        raw.iter()
            .filter_map(|p| meta::playlist(p, PRIVATE, sf, art_base)),
    );
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

/// Public Apple Music charts playlists when no account is linked.
fn public_chart_playlists(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    let (skip, take) = if offset == 0 {
        (0, limit.saturating_sub(1).max(1))
    } else {
        (offset - 1, limit)
    };
    let mut qs = vec![
        ("types", "playlists".to_owned()),
        ("limit", take.min(50).to_string()),
    ];
    if skip > 0 {
        qs.push(("offset", skip.to_string()));
    }
    let resp = api.catalog_get("/charts", &qs)?;
    let block = resp.pointer("/results/playlists/0").unwrap_or(&Value::Null);
    let raw: Vec<&Value> = block
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    if offset == 0 && limit == 1 {
        return Ok(json!({
            "items": [meta::charts_wire(sf)],
            "has_more": !raw.is_empty(),
        }));
    }
    let mut items = if offset == 0 {
        vec![meta::charts_wire(sf)]
    } else {
        Vec::new()
    };
    items.extend(
        raw.into_iter()
            .filter_map(|p| meta::playlist(p, PUBLIC, sf, art_base)),
    );
    Ok(json!({ "items": items, "has_more": text(block, "/next").is_some() }))
}

fn chart_songs(api: &Api<'_>, offset: u64, limit: u64) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    let mut qs = vec![
        ("types", "songs".to_owned()),
        ("limit", limit.min(50).to_string()),
        ("include[songs]", "artists,albums".to_owned()),
    ];
    if offset > 0 {
        qs.push(("offset", offset.to_string()));
    }
    let resp = api.catalog_get("/charts", &qs)?;
    let block = resp.pointer("/results/songs/0").unwrap_or(&Value::Null);
    let items: Vec<Value> = block
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| meta::track(s, None, PUBLIC, sf, art_base))
        .collect();
    Ok(json!({ "items": items, "has_more": text(block, "/next").is_some() }))
}

pub(crate) fn collections(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 50, 200);
    match params
        .get("collection_kind")
        .and_then(Value::as_str)
        .unwrap_or("playlists")
    {
        "playlists" => {
            if api.user_token.is_some() {
                library_playlists(api, offset, limit)
            } else {
                public_chart_playlists(api, offset, limit)
            }
        }
        "liked_tracks" => library_songs(api, offset, limit),
        "saved_albums" => library_albums(api, offset, limit),
        "followed_artists" => library_artists(api, offset, limit),
        other => Err(PluginError::invalid_request(format!(
            "unknown collection kind `{other}`"
        ))),
    }
}

pub(crate) fn collection_items(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 100, 100);
    let sf = api.storefront();
    let art_base = api.art_base();
    match target(params, None)? {
        Native::Favorites => library_songs(api, offset, limit),
        Native::Charts => chart_songs(api, offset, limit),
        Native::Playlist(id) => {
            let mut qs = vec![
                ("limit", limit.to_string()),
                ("include", "artists,albums".to_owned()),
            ];
            if offset > 0 {
                qs.push(("offset", offset.to_string()));
            }
            let resp = api.catalog_get(&format!("/playlists/{id}/tracks"), &qs)?;
            let items: Vec<Value> = resp
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| meta::track(t, None, PUBLIC, sf, art_base))
                .collect();
            let total = resp.pointer("/meta/total").and_then(Value::as_u64);
            Ok(json!({ "items": items, "total": total, "has_more": has_next(&resp) }))
        }
        Native::LibraryPlaylist(id) => {
            let mut qs = vec![
                ("limit", limit.to_string()),
                ("include", "catalog".to_owned()),
                ("include[songs]", "artists,albums".to_owned()),
            ];
            if offset > 0 {
                qs.push(("offset", offset.to_string()));
            }
            let resp = api.me_get(
                &format!("/library/playlists/{id}/tracks"),
                &qs,
                "browse a library playlist",
            )?;
            let items: Vec<Value> = resp
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| meta::track(t, None, PRIVATE, sf, art_base))
                .collect();
            let total = resp.pointer("/meta/total").and_then(Value::as_u64);
            Ok(json!({ "items": items, "total": total, "has_more": has_next(&resp) }))
        }
        Native::Album(id) => {
            let mut qs = vec![
                ("limit", limit.to_string()),
                ("include", "artists".to_owned()),
            ];
            if offset > 0 {
                qs.push(("offset", offset.to_string()));
            }
            let resp = api.catalog_get(&format!("/albums/{id}/tracks"), &qs)?;
            let items: Vec<Value> = resp
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| meta::track(t, None, PUBLIC, sf, art_base))
                .collect();
            let total = resp.pointer("/meta/total").and_then(Value::as_u64);
            Ok(json!({ "items": items, "total": total, "has_more": has_next(&resp) }))
        }
        Native::LibraryAlbum(id) => {
            let mut qs = vec![
                ("limit", limit.to_string()),
                ("include", "catalog".to_owned()),
                ("include[songs]", "artists,albums".to_owned()),
            ];
            if offset > 0 {
                qs.push(("offset", offset.to_string()));
            }
            let resp = api.me_get(
                &format!("/library/albums/{id}/tracks"),
                &qs,
                "browse a library album",
            )?;
            let items: Vec<Value> = resp
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| meta::track(t, None, PRIVATE, sf, art_base))
                .collect();
            let total = resp.pointer("/meta/total").and_then(Value::as_u64);
            Ok(json!({ "items": items, "total": total, "has_more": has_next(&resp) }))
        }
        _ => Err(PluginError::invalid_request("not a collection id")),
    }
}
