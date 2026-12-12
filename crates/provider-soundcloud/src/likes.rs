//! Account lists paged by `SoundCloud`'s opaque `next_href` cursors (likes,
//! liked sets, followings). The host pages by numeric offset, so the cursor
//! reaching each served offset is remembered and later pages resume from it.

use crate::client::ScHttpClient;
use crate::codes;
use crate::model::{ScCollectionResp, ScLikeEntry, ScUser};
use crate::wire::{PRIVATE, playlist_to_wire, track_to_wire, user_to_wire};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use timbre_provider_sdk::PluginError;

const PAGE_SIZE: usize = 50;
const MAX_PAGES_PER_CALL: usize = 400;
const MAX_CURSORS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AccountList {
    LikedTracks,
    LikedSets,
    Followings,
}

type CursorMap = HashMap<(AccountList, u64, usize), (String, usize)>;

/// `(list, user id, item offset)` -> `(page url, entries to skip on that page)`.
#[derive(Default)]
pub(crate) struct LikesCursors {
    map: Mutex<CursorMap>,
}

impl LikesCursors {
    fn nearest(
        &self,
        list: AccountList,
        user: u64,
        offset: usize,
    ) -> Option<(usize, String, usize)> {
        let map = self.map.lock().ok()?;
        map.iter()
            .filter(|((l, u, o), _)| *l == list && *u == user && *o <= offset)
            .max_by_key(|((_, _, o), _)| *o)
            .map(|((_, _, o), (url, skip))| (*o, url.clone(), *skip))
    }

    fn remember(&self, list: AccountList, user: u64, offset: usize, url: &str, skip: usize) {
        if let Ok(mut map) = self.map.lock() {
            if map.len() >= MAX_CURSORS {
                map.clear();
            }
            map.insert((list, user, offset), (url.to_owned(), skip));
        }
    }
}

fn entries(client: &ScHttpClient, list: AccountList, page: &[Value]) -> Vec<Value> {
    let art = client.art_base();
    page.iter()
        .filter_map(|raw| match list {
            AccountList::Followings => serde_json::from_value::<ScUser>(raw.clone())
                .ok()
                .map(|u| user_to_wire(&u, art)),
            AccountList::LikedTracks | AccountList::LikedSets => {
                let e: ScLikeEntry = serde_json::from_value(raw.clone()).ok()?;
                match (list, e.track, e.playlist) {
                    (AccountList::LikedTracks, Some(t), _) => {
                        let mut w = track_to_wire(&t, art, PRIVATE);
                        if let Some(m) = w.as_object_mut() {
                            m.insert("provider_liked".into(), json!(true));
                        }
                        Some(w)
                    }
                    (AccountList::LikedSets, _, Some(p)) => {
                        Some(playlist_to_wire(&p, art, PRIVATE))
                    }
                    _ => None,
                }
            }
        })
        .collect()
}

pub(crate) fn likes_page(
    client: &ScHttpClient,
    cursors: &LikesCursors,
    list: AccountList,
    (user, token): (u64, &str),
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let path = match list {
        AccountList::Followings => "followings",
        AccountList::LikedTracks | AccountList::LikedSets => "likes",
    };
    let first = format!(
        "{}/users/{user}/{path}?limit={PAGE_SIZE}&linked_partitioning=1",
        client.api_base()
    );
    let (mut pos, mut url, mut skip) = cursors.nearest(list, user, offset).unwrap_or((0, first, 0));
    let mut out = Vec::with_capacity(limit);
    let mut total = None;
    for _ in 0..MAX_PAGES_PER_CALL {
        let page: ScCollectionResp<Value> = client.get_url_json(&url, Some(token))?;
        if list == AccountList::Followings {
            total = total.or(page.total_results);
        }
        for (i, item) in entries(client, list, &page.collection)
            .into_iter()
            .enumerate()
            .skip(skip)
        {
            if pos >= offset {
                if out.len() == limit {
                    cursors.remember(list, user, pos, &url, i);
                    return Ok(json!({ "items": out, "total": total, "has_more": true }));
                }
                out.push(item);
            }
            pos += 1;
        }
        let Some(next) = page.next_href.filter(|n| !n.is_empty()) else {
            let total = total.or(u64::try_from(pos).ok());
            return Ok(json!({ "items": out, "total": total, "has_more": false }));
        };
        if !client.is_api_url(&next) {
            return Err(PluginError::new(
                codes::BAD_CURSOR,
                "account list cursor points outside the API origin",
                false,
            )
            .with_status(502));
        }
        cursors.remember(list, user, pos, &next, 0);
        url = next;
        skip = 0;
    }
    Err(PluginError::new(
        codes::CURSOR_LOOP,
        "account list cursor chain too long",
        true,
    )
    .with_status(502))
}
