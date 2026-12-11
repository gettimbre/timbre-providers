//! `collections` with `collection_kind`: playlists (Liked Songs first),
//! liked tracks, saved albums and followed artists. Followed artists are
//! cursor paged upstream; the cursor reaching each position is cached so a
//! numeric offset costs one request when the previous page was served.

use crate::api::{Authed, page_args};
use crate::model::{FollowedArtists, Paging, SavedAlbum, SavedTrack};
use crate::wire::{
    PRIVATE, album_to_wire, artist_to_wire, liked_wire, playlist_to_wire, track_to_wire,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use timbre_provider_sdk::PluginError;

const PAGE: u64 = 50;
const MAX_PAGES: usize = 40;
const MAX_CURSORS: usize = 512;

#[derive(Default)]
pub(crate) struct FollowCursors(Mutex<HashMap<(String, u64), String>>);

impl FollowCursors {
    fn nearest(&self, account: &str, offset: u64) -> (u64, Option<String>) {
        let g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.iter()
            .filter(|((a, pos), _)| a == account && *pos <= offset)
            .max_by_key(|((_, pos), _)| *pos)
            .map_or((0, None), |((_, pos), c)| (*pos, Some(c.clone())))
    }

    fn remember(&self, account: &str, pos: u64, cursor: &str) {
        let mut g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.len() >= MAX_CURSORS {
            g.clear();
        }
        g.insert((account.to_owned(), pos), cursor.to_owned());
    }
}

struct Window {
    items: Vec<Value>,
    total: u64,
}

/// `[offset, offset+limit)` of an offset-paged list, in pages of 50.
fn offset_window<T: DeserializeOwned>(
    api: &Authed<'_>,
    path: &str,
    offset: u64,
    limit: u64,
    map: &dyn Fn(&T) -> Option<Value>,
) -> Result<Window, PluginError> {
    let mut items = Vec::new();
    let mut at = offset;
    let mut total = 0;
    for _ in 0..MAX_PAGES {
        let want = (offset + limit - at).min(PAGE);
        let p: Paging<T> = api.get(
            path,
            &[
                ("limit", want.max(1).to_string()),
                ("offset", at.to_string()),
                ("market", "from_token".to_owned()),
            ],
        )?;
        total = p.total.unwrap_or(at + p.items.len() as u64);
        at += p.items.len() as u64;
        items.extend(p.items.iter().filter_map(map));
        if p.items.is_empty() || p.next.is_none() || at >= offset + limit {
            break;
        }
    }
    Ok(Window { items, total })
}

fn followed(
    api: &Authed<'_>,
    cursors: &FollowCursors,
    offset: u64,
    limit: u64,
) -> Result<Window, PluginError> {
    let account = api.acct.id.as_str();
    let (mut pos, mut after) = cursors.nearest(account, offset);
    let mut items = Vec::new();
    let mut total = 0;
    for _ in 0..MAX_PAGES {
        let mut q = vec![("type", "artist".to_owned()), ("limit", PAGE.to_string())];
        if let Some(a) = after.take() {
            q.push(("after", a));
        }
        let page: FollowedArtists = api.get("/me/following", &q)?;
        let page = page.artists;
        total = page.total.unwrap_or(total);
        for artist in &page.items {
            if pos >= offset && (items.len() as u64) < limit {
                items.extend(artist_to_wire(artist, PRIVATE));
            }
            pos += 1;
        }
        after = page.cursors.and_then(|c| c.after);
        if let Some(c) = after.as_deref() {
            cursors.remember(account, pos, c);
        }
        if items.len() as u64 >= limit || after.is_none() || page.items.is_empty() {
            break;
        }
    }
    Ok(Window {
        items,
        total: total.max(pos),
    })
}

fn playlists(api: &Authed<'_>, offset: u64, limit: u64) -> Result<Window, PluginError> {
    let liked: Paging<Value> = api.get("/me/tracks", &[("limit", "1".to_owned())])?;
    let mut items = Vec::new();
    if offset == 0 {
        items.push(liked_wire(liked.total));
    }
    let (skip, want) = (offset.saturating_sub(1), limit - items.len() as u64);
    let mut total = 1;
    if want > 0 {
        let w = offset_window(api, "/me/playlists", skip, want, &|p| {
            playlist_to_wire(p, PRIVATE)
        })?;
        items.extend(w.items);
        total += w.total;
    } else {
        let w = offset_window(api, "/me/playlists", 0, 1, &|p| {
            playlist_to_wire(p, PRIVATE)
        })?;
        total += w.total;
    }
    Ok(Window { items, total })
}

pub(crate) fn collections(
    api: &Authed<'_>,
    cursors: &FollowCursors,
    kind: &str,
    params: &Value,
) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 25, 200);
    let w = match kind {
        "playlists" => playlists(api, offset, limit)?,
        "liked_tracks" => offset_window(api, "/me/tracks", offset, limit, &|s: &SavedTrack| {
            track_to_wire(s.track.as_ref()?, PRIVATE, Some(true))
        })?,
        "saved_albums" => offset_window(api, "/me/albums", offset, limit, &|s: &SavedAlbum| {
            album_to_wire(s.album.as_ref()?, PRIVATE)
        })?,
        "followed_artists" => followed(api, cursors, offset, limit)?,
        other => {
            return Err(PluginError::invalid_request(format!(
                "unknown collection_kind `{other}`"
            )));
        }
    };
    let served = offset + w.items.len() as u64;
    Ok(json!({ "items": w.items, "total": w.total, "has_more": served < w.total }))
}
