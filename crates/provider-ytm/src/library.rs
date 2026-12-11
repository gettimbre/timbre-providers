//! Library collections (Liked Music, saved playlists, albums, artists) and
//! paged `collection_items` for playlists, albums and artists.

use crate::catalog::{Api, page_args};
use crate::header::header;
use crate::model::{LIKED_ID, Native};
use crate::pager::Pager;
use crate::parse::{Item, Kind, items};
use crate::wire::{AlbumCtx, PRIVATE, PUBLIC, item_to_wire, liked_wire};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const SECTION_PAGES: usize = 40;
const LIBRARY_TTL: Duration = Duration::from_secs(60);
const SECTIONS: [(&str, Kind); 3] = [
    ("FEmusic_liked_playlists", Kind::Playlist),
    ("FEmusic_liked_albums", Kind::Album),
    ("FEmusic_library_corpus_artists", Kind::Artist),
];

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

pub(crate) fn collections(
    api: &Api<'_>,
    cache: &LibraryCache,
    params: &Value,
) -> Result<Value, PluginError> {
    api.require_session("browse your library")?;
    let fingerprint = api.session.as_ref().map(crate::auth::Session::fingerprint);
    let account = format!(
        "{}|{}",
        api.account.clone().unwrap_or_default(),
        fingerprint.unwrap_or_default()
    );
    let (offset, limit) = page_args(params, 50, 200);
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
        let mut all = vec![liked_wire()];
        for (browse_id, kind) in SECTIONS {
            for item in walk_section(api, browse_id, kind)? {
                all.push(item_to_wire(&item, PRIVATE, None, api.origin()));
            }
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
                .map(|i| item_to_wire(i, scope, None, api.origin()))
                .collect();
            Ok(json!({ "items": out, "total": null, "has_more": page.has_more }))
        }
        Native::Album(id) => {
            let resp = api.browse(&id, None)?;
            let ctx = album_ctx(&id, &resp);
            let all: Vec<Item> = items(&resp).into_iter().filter(tracks).collect();
            let total = all.len();
            let out: Vec<Value> = all
                .iter()
                .enumerate()
                .skip(offset)
                .take(limit)
                .map(|(n, i)| {
                    let mut i = i.clone();
                    i.index = i.index.or_else(|| u32::try_from(n + 1).ok());
                    item_to_wire(&i, PUBLIC, Some(&ctx), api.origin())
                })
                .collect();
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
