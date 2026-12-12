//! Typed library collections (playlists with Liked Music, liked tracks,
//! saved albums, followed artists) and paged `collection_items`.

use crate::cache::Capped;
use crate::catalog::{Api, page_args};
use crate::discovery::album_tracks;
use crate::model::{LIKED_ID, Native};
use crate::pager::Pager;
use crate::parse::{Item, Kind, items};
use crate::wire::{PRIVATE, PUBLIC, item_to_wire, liked_wire, set};
use serde_json::{Value, json};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const SECTION_PAGES: usize = 40;
const LIBRARY_TTL: Duration = Duration::from_secs(60);
const MAX_LISTS: usize = 256;

fn section(kind: &str) -> Result<(&'static str, Kind, &'static str), PluginError> {
    match kind {
        "playlists" => Ok(("FEmusic_liked_playlists", Kind::Playlist, "playlists")),
        "saved_albums" => Ok(("FEmusic_liked_albums", Kind::Album, "saved_albums")),
        "followed_artists" => Ok((
            "FEmusic_library_corpus_artists",
            Kind::Artist,
            "followed_artists",
        )),
        other => Err(PluginError::invalid_request(format!(
            "unknown collection kind `{other}`"
        ))),
    }
}

type Lists = Capped<(String, &'static str), (Instant, Vec<Value>)>;

/// Whole library listing per account, kept briefly so offset pages agree.
pub(crate) struct LibraryCache {
    lists: Mutex<Lists>,
}

impl Default for LibraryCache {
    fn default() -> Self {
        Self {
            lists: Mutex::new(Capped::new(MAX_LISTS)),
        }
    }
}

impl LibraryCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, account: &str, kind: &'static str) -> Option<Vec<Value>> {
        self.lock()
            .get(&(account.to_owned(), kind))
            .filter(|(at, _)| at.elapsed() < LIBRARY_TTL)
            .map(|(_, v)| v.clone())
    }

    fn put(&self, account: &str, kind: &'static str, all: Vec<Value>) {
        self.lock().insert(
            (account.to_owned(), kind),
            (Instant::now(), all),
            |(at, _)| at.elapsed() >= LIBRARY_TTL,
        );
    }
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

fn liked_tracks(
    api: &Api<'_>,
    pager: &Pager,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let key = format!("pl|{}|{LIKED_ID}", api.account_id());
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
    let (browse_id, item_kind, kind) = section(kind)?;
    let all = if let Some(all) = cache.get(api.account_id(), kind) {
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
        cache.put(api.account_id(), kind, all.clone());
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
    let account = api.account_id();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_scoped_per_account_and_capped() {
        let cache = LibraryCache::default();
        cache.put("ytm-a", "playlists", vec![json!("a-private")]);
        assert_eq!(
            cache.get("ytm-a", "playlists"),
            Some(vec![json!("a-private")])
        );
        assert_eq!(cache.get("ytm-b", "playlists"), None);
        assert_eq!(cache.get("", "playlists"), None);
        assert_eq!(cache.get("ytm-a", "saved_albums"), None);
        for i in 0..(MAX_LISTS * 3) {
            cache.put(&format!("ytm-{i}"), "playlists", Vec::new());
        }
        assert_eq!(cache.lock().len(), MAX_LISTS);
    }
}
