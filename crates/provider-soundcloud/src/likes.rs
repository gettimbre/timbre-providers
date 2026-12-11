//! Liked tracks paged by `SoundCloud`'s opaque `next_href` cursors. The host
//! pages by numeric offset, so the cursor reaching each served offset is
//! remembered and later pages resume from it.

use crate::client::ScHttpClient;
use crate::model::{ScCollectionResp, ScLikeEntry};
use crate::wire::{PRIVATE, track_to_wire};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use timbre_provider_sdk::PluginError;

const PAGE_SIZE: usize = 50;
const MAX_PAGES_PER_CALL: usize = 400;
const MAX_CURSORS: usize = 512;

/// `(user id, item offset)` -> `(page url, tracks to skip on that page)`.
#[derive(Default)]
pub(crate) struct LikesCursors {
    map: Mutex<HashMap<(u64, usize), (String, usize)>>,
}

impl LikesCursors {
    fn nearest(&self, user: u64, offset: usize) -> Option<(usize, String, usize)> {
        let map = self.map.lock().ok()?;
        map.iter()
            .filter(|((u, o), _)| *u == user && *o <= offset)
            .max_by_key(|((_, o), _)| *o)
            .map(|((_, o), (url, skip))| (*o, url.clone(), *skip))
    }

    fn remember(&self, user: u64, offset: usize, url: &str, skip: usize) {
        if let Ok(mut map) = self.map.lock() {
            if map.len() >= MAX_CURSORS {
                map.clear();
            }
            map.insert((user, offset), (url.to_owned(), skip));
        }
    }
}

pub(crate) fn likes_page(
    client: &ScHttpClient,
    cursors: &LikesCursors,
    user: u64,
    token: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let first = format!(
        "{}/users/{user}/likes?limit={PAGE_SIZE}&linked_partitioning=1",
        client.api_base()
    );
    let (mut pos, mut url, mut skip) = cursors.nearest(user, offset).unwrap_or((0, first, 0));
    let mut out = Vec::with_capacity(limit);
    let mut total = None;
    for _ in 0..MAX_PAGES_PER_CALL {
        let page: ScCollectionResp<ScLikeEntry> = client.get_url_json(&url, Some(token))?;
        total = total.or(page.total_results);
        let tracks = page.collection.iter().filter_map(|e| e.track.as_ref());
        for (i, t) in tracks.enumerate().skip(skip) {
            if pos >= offset {
                if out.len() == limit {
                    cursors.remember(user, pos, &url, i);
                    return Ok(json!({ "items": out, "total": total, "has_more": true }));
                }
                out.push(track_to_wire(t, client.art_base(), PRIVATE));
            }
            pos += 1;
        }
        let Some(next) = page.next_href.filter(|n| !n.is_empty()) else {
            return Ok(json!({ "items": out, "total": total, "has_more": false }));
        };
        if !client.is_api_url(&next) {
            return Err(PluginError::new(
                "upstream.bad_cursor",
                "likes cursor points outside the API origin",
                false,
            )
            .with_status(502));
        }
        cursors.remember(user, pos, &next, 0);
        url = next;
        skip = 0;
    }
    Err(
        PluginError::new("upstream.cursor_loop", "likes cursor chain too long", true)
            .with_status(502),
    )
}
