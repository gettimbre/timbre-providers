//! Typed library collections (playlists with Liked Music, liked tracks,
//! saved albums, followed artists) and paged `collection_items`.

use crate::catalog::{Api, page_args};
use crate::discovery::album_tracks;
use crate::model::{LIKED_ID, Native};
use crate::pager::Pager;
use crate::parse::{Item, Kind, items};
use crate::wire::{PRIVATE, PUBLIC, item_to_wire, liked_wire, set};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const SECTION_PAGES: usize = 40;
const LIBRARY_TTL: Duration = Duration::from_secs(60);

fn section(kind: &str) -> Result<(&'static str, Kind), PluginError> {
    match kind {
        "playlists" => Ok(("FEmusic_liked_playlists", Kind::Playlist)),
        "saved_albums" => Ok(("FEmusic_liked_albums", Kind::Album)),
        "followed_artists" => Ok(("FEmusic_library_corpus_artists", Kind::Artist)),
        other => Err(PluginError::invalid_request(format!(
            "unknown collection kind `{other}`"
        ))),
    }
}

/// Whole library listing per account, kept briefly so offset pages agree.
#[derive(Default)]
pub(crate) struct LibraryCache {
    lists: Mutex<HashMap<String, (Instant, Vec<Value>)>>,
}

fn walk_section(api: &Api<'_>, browse_id: &str, kind: Kind) -> Result<Vec<Item>, PluginError> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..SECTION_PAGES {
        let resp = api.browse(browse_id, token.as_deref())?;
        out.extend(
            items(&resp)
                .into_iter()
                .filter(|i| i.kind == kind && !(kind == Kind::Playlist && i.id == LIKED_ID)),
        );
        match crate::parse::continuation(&resp) {
            Some(next) if token.as_deref() != Some(next.as_str()) => token = Some(next),
            _ => break,
        }
    }
    Ok(out)
}

fn account_key(api: &Api<'_>) -> String {
    let fingerprint = api.session.as_ref().map(crate::auth::Session::fingerprint);
    format!(
        "{}|{}",
        api.account.clone().unwrap_or_default(),
        fingerprint.unwrap_or_default()
    )
}

fn liked_tracks(
    api: &Api<'_>,
    pager: &Pager,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let key = format!("pl|{}|{LIKED_ID}", account_key(api));
    let browse_id = format!("VL{LIKED_ID}");
    let tracks = |i: &Item| i.kind == Kind::Track;
    let page = pager.page(&key, offset, limit, &tracks, &|t| api.browse(&browse_id, t))?;
    let out: Vec<Value> = page
        .items
        .iter()
        .map(|i| {
            let mut v = item_to_wire(i, PRIVATE, None, api.origin());
            set(&mut v, "provider_liked", json!(true));
            v
        })
        .collect();
    Ok(json!({ "items": out, "total": null, "has_more": page.has_more }))
}

pub(crate) fn collections(
    api: &Api<'_>,
    cache: &LibraryCache,
    pager: &Pager,
    params: &Value,
) -> Result<Value, PluginError> {
    api.require_session("browse your library")?;
    let (offset, limit) = page_args(params, 50, 200);
    let kind = params
        .get("collection_kind")
        .and_then(Value::as_str)
        .unwrap_or("playlists");
    if kind == "liked_tracks" {
        return liked_tracks(api, pager, offset, limit);
    }
    let (browse_id, item_kind) = section(kind)?;
    let account = format!("{}|{kind}", account_key(api));
    let cached = cache
        .lists
        .lock()
        .ok()
        .and_then(|m| m.get(&account).cloned())
        .filter(|(at, _)| at.elapsed() < LIBRARY_TTL)
        .map(|(_, v)| v);
    let all = if let Some(all) = cached {
        all
    } else {
        let mut all = if item_kind == Kind::Playlist {
            vec![liked_wire()]
        } else {
            Vec::new()
        };
        for item in walk_section(api, browse_id, item_kind)? {
            all.push(item_to_wire(&item, PRIVATE, None, api.origin()));
        }
        if let Ok(mut m) = cache.lists.lock() {
            m.insert(account, (Instant::now(), all.clone()));
        }
        all
    };
    let total = all.len();
    let page: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
    Ok(json!({
        "items": page,
        "total": total,
        "has_more": offset.saturating_add(limit) < total
    }))
}

pub(crate) fn collection_items(
    api: &Api<'_>,
    pager: &Pager,
    params: &Value,
) -> Result<Value, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("collection"))
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing collection id"))?;
    let native = Native::parse(raw)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid collection `{raw}`")))?;
    let (offset, limit) = page_args(params, 50, 200);
    let account = api.account.clone().unwrap_or_default();
    let tracks = |i: &Item| i.kind == Kind::Track;
    match native {
        Native::Playlist(id) => {
            if id == LIKED_ID {
                api.require_session("read Liked Music")?;
            }
            let scope = api.playlist_scope(&id, None);
            let key = format!("pl|{account}|{id}");
            let browse_id = format!("VL{id}");
            let page = pager.page(&key, offset, limit, &tracks, &|t| api.browse(&browse_id, t))?;
            let out: Vec<Value> = page
                .items
                .iter()
                .map(|i| {
                    let mut v = item_to_wire(i, scope, None, api.origin());
                    if id == LIKED_ID {
                        set(&mut v, "provider_liked", json!(true));
                    }
                    v
                })
                .collect();
            Ok(json!({ "items": out, "total": null, "has_more": page.has_more }))
        }
        Native::Album(id) => {
            let resp = api.browse(&id, None)?;
            let all = album_tracks(api, &id, &resp);
            let total = all.len();
            let out: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
            Ok(json!({
                "items": out,
                "total": total,
                "has_more": offset.saturating_add(limit) < total
            }))
        }
        Native::Artist(id) => {
            let resp = api.browse(&id, None)?;
            let all: Vec<Item> = items(&resp)
                .into_iter()
                .filter(|i| i.kind == Kind::Album)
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
        Native::Track(_) => Err(PluginError::invalid_request("a track is not a collection")),
    }
}
