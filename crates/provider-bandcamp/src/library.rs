//! Account side: `identity` cookie linking, the purchased collection, the
//! wishlist and followed bands. Purchases expose availability flags only;
//! redownload links from the fan API never leave this module.

use crate::catalog::{native_param, page_args, release};
use crate::client::BcClient;
use crate::codes::{AUTH_REQUIRED, AUTH_UNAUTHORIZED};
use crate::model::{Native, art_key, art_url, native_of_url, permalink, subdomain, wire_id};
use crate::wire::{ACCOUNT, finish};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::PluginError;

const MAX_WALK: u64 = 500;
const CURSOR_CAP: usize = 512;
const FAN_CAP: usize = 256;
const FAN_TTL_SECS: u64 = 10 * 60;
const DOWNLOAD_FORMATS: [&str; 8] = [
    "mp3-v0",
    "mp3-320",
    "flac",
    "aac-hi",
    "vorbis",
    "alac",
    "wav",
    "aiff-lossless",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum List {
    Purchased,
    PurchasedTracks,
    PurchasedAlbums,
    Wishlist,
    Following,
}

impl List {
    fn path(self) -> &'static str {
        match self {
            Self::Purchased | Self::PurchasedTracks | Self::PurchasedAlbums => {
                "/api/fancollection/1/collection_items"
            }
            Self::Wishlist => "/api/fancollection/1/wishlist_items",
            Self::Following => "/api/fancollection/1/following_bands",
        }
    }
}

pub(crate) fn auth_required() -> PluginError {
    PluginError::new(
        AUTH_REQUIRED,
        "link a Bandcamp account (identity cookie) first",
        false,
    )
    .with_status(401)
}

fn unauthorized() -> PluginError {
    PluginError::new(
        AUTH_UNAUTHORIZED,
        "Bandcamp rejected the identity cookie; link the account again",
        false,
    )
    .with_status(401)
}

pub(crate) struct Fan {
    pub(crate) id: u64,
    pub(crate) name: Option<String>,
}

type CursorKey = (u64, List, u64);

/// `(account, cookie hash)`; the cookie itself is never kept.
type FanKey = (String, u64);

struct FanEntry {
    id: u64,
    stored_at: u64,
}

fn fan_key(account: &str, cookie: &str) -> FanKey {
    let mut h = DefaultHasher::new();
    cookie.hash(&mut h);
    (account.to_owned(), h.finish())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Fan ids per linked cookie, plus token cursors keyed by `(fan, list, offset)`.
#[derive(Default)]
pub(crate) struct Library {
    fans: Mutex<HashMap<FanKey, FanEntry>>,
    cursors: Mutex<HashMap<CursorKey, (String, u64)>>,
}

impl Library {
    pub(crate) fn summary(c: &BcClient, cookie: &str) -> Result<Fan, PluginError> {
        let resp = match c.api("/api/fan/2/collection_summary", None, Some(cookie)) {
            Err(e) if matches!(e.status, 401 | 403) => return Err(unauthorized()),
            other => other?,
        };
        let id = resp
            .get("fan_id")
            .or_else(|| resp.pointer("/collection_summary/fan_id"))
            .and_then(Value::as_u64)
            .filter(|i| *i > 0)
            .ok_or_else(unauthorized)?;
        let name = resp
            .pointer("/collection_summary/username")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(Fan { id, name })
    }

    fn fan(&self, c: &BcClient, account: &str, cookie: Option<&str>) -> Result<u64, PluginError> {
        let cookie = cookie.ok_or_else(auth_required)?;
        let key = fan_key(account, cookie);
        let now = now_secs();
        if let Some(id) = self.cached_fan(&key, now) {
            return Ok(id);
        }
        let fan = Self::summary(c, cookie)?;
        self.remember_fan(key, fan.id, now);
        Ok(fan.id)
    }

    fn cached_fan(&self, key: &FanKey, now: u64) -> Option<u64> {
        let fans = self.fans.lock().unwrap_or_else(PoisonError::into_inner);
        fans.get(key)
            .filter(|e| now < e.stored_at.saturating_add(FAN_TTL_SECS))
            .map(|e| e.id)
    }

    fn remember_fan(&self, key: FanKey, id: u64, now: u64) {
        let mut fans = self.fans.lock().unwrap_or_else(PoisonError::into_inner);
        crate::cap::make_room(
            &mut fans,
            &key,
            FAN_CAP,
            |e| now >= e.stored_at.saturating_add(FAN_TTL_SECS),
            |e| e.stored_at,
        );
        fans.insert(key, FanEntry { id, stored_at: now });
    }

    /// Walks the token-paged list from the nearest cached cursor; entries are
    /// filtered per list and the cursor of the last emitted one is kept.
    fn page(
        &self,
        c: &BcClient,
        account: &str,
        cookie: Option<&str>,
        list: List,
        offset: u64,
        limit: u64,
    ) -> Result<Value, PluginError> {
        let fan = self.fan(c, account, cookie)?;
        let now = now_secs();
        let start = format!("{now}::a::");
        let (mut pos, mut token) = match self
            .cursors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(fan, list, offset))
            .map(|(t, _)| t.clone())
        {
            Some(t) => (offset, t),
            None if offset > MAX_WALK => {
                return Err(PluginError::invalid_request(
                    "offset too deep; page sequentially",
                ));
            }
            None => (0, start),
        };
        let mut items = Vec::new();
        let mut more = true;
        let mut leftover = false;
        let mut last_token = token.clone();
        let mut rounds = 0_u8;
        while more && (items.len() as u64) < limit && rounds < 20 {
            rounds += 1;
            let count = (limit - items.len() as u64 + offset.saturating_sub(pos)).clamp(1, 100);
            let body = json!({ "fan_id": fan, "older_than_token": token, "count": count });
            let resp = match c.api(list.path(), Some(&body), cookie) {
                Err(e) if matches!(e.status, 401 | 403) => return Err(unauthorized()),
                other => other?,
            };
            if resp.get("error").and_then(Value::as_bool) == Some(true) {
                return Err(unauthorized());
            }
            let raw = resp
                .get("items")
                .or_else(|| resp.get("followeers"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            more = resp
                .get("more_available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && !raw.is_empty();
            let links = resp.get("redownload_urls").and_then(Value::as_object);
            for (i, entry) in raw.iter().enumerate() {
                let Some(t) = entry.get("token").and_then(Value::as_str) else {
                    continue;
                };
                t.clone_into(&mut token);
                let Some(item) = to_item(entry, list, links) else {
                    continue;
                };
                if pos >= offset {
                    items.push(item);
                    last_token.clone_from(&token);
                }
                pos += 1;
                if (items.len() as u64) == limit {
                    leftover = raw.len() > i + 1;
                    break;
                }
            }
            if pos > offset + MAX_WALK {
                break;
            }
        }
        let has_more = more || leftover;
        if has_more {
            self.remember_cursor((fan, list, offset + items.len() as u64), last_token, now);
        }
        Ok(json!({ "items": items, "has_more": has_more }))
    }

    fn remember_cursor(&self, key: CursorKey, token: String, now: u64) {
        let mut m = self.cursors.lock().unwrap_or_else(PoisonError::into_inner);
        crate::cap::make_room(&mut m, &key, CURSOR_CAP, |_| false, |v| v.1);
        m.insert(key, (token, now));
    }

    pub(crate) fn collections(
        &self,
        c: &BcClient,
        account: &str,
        cookie: Option<&str>,
        params: &Value,
    ) -> Result<Value, PluginError> {
        let (offset, limit) = page_args(params, 50, 200);
        match params
            .get("collection_kind")
            .and_then(Value::as_str)
            .unwrap_or("playlists")
        {
            "liked_tracks" => self.page(c, account, cookie, List::PurchasedTracks, offset, limit),
            "saved_albums" => self.page(c, account, cookie, List::PurchasedAlbums, offset, limit),
            "followed_artists" => self.page(c, account, cookie, List::Following, offset, limit),
            "playlists" => {
                self.fan(c, account, cookie)?;
                let all = [
                    (Native::Collection, "Purchased collection"),
                    (Native::Wishlist, "Wishlist"),
                ];
                let items: Vec<Value> = all
                    .iter()
                    .skip(usize::try_from(offset).unwrap_or(2))
                    .take(usize::try_from(limit).unwrap_or(2))
                    .map(|(n, title)| json!({ "kind": "playlist", "id": wire_id(n), "native": n.encode(), "title": title, "scope": ACCOUNT }))
                    .collect();
                Ok(
                    json!({ "items": items, "total": 2, "has_more": offset + (items.len() as u64) < 2 }),
                )
            }
            other => Err(PluginError::invalid_request(format!(
                "unknown collection kind `{other}`"
            ))),
        }
    }

    pub(crate) fn collection_items(
        &self,
        c: &BcClient,
        account: &str,
        cookie: Option<&str>,
        params: &Value,
    ) -> Result<Value, PluginError> {
        let (offset, limit) = page_args(params, 50, 200);
        let native = params
            .get("native")
            .or_else(|| params.get("collection"))
            .and_then(Value::as_str)
            .and_then(Native::parse)
            .map_or_else(|| native_param(params), Ok)?;
        match native {
            Native::Collection => self.page(c, account, cookie, List::Purchased, offset, limit),
            Native::Wishlist => self.page(c, account, cookie, List::Wishlist, offset, limit),
            n @ Native::Album(..) => {
                let tracks = release(c, &n)?.track_items();
                let total = tracks.len() as u64;
                let items: Vec<Value> = tracks
                    .into_iter()
                    .skip(usize::try_from(offset).unwrap_or(usize::MAX))
                    .take(usize::try_from(limit).unwrap_or(200))
                    .collect();
                let has_more = offset + (items.len() as u64) < total;
                Ok(json!({ "items": items, "total": total, "has_more": has_more }))
            }
            _ => Err(PluginError::not_found("no such collection")),
        }
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn to_item(e: &Value, list: List, links: Option<&Map<String, Value>>) -> Option<Value> {
    if list == List::Following {
        let sub = e
            .pointer("/url_hints/subdomain")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| text(e, "url").and_then(subdomain))?;
        let n = Native::parse(&format!("ar.{sub}"))?;
        let art = art_key(e.get("image_id").and_then(Value::as_u64), false);
        return Some(finish(json!({
            "kind": "artist", "id": wire_id(&n), "native": n.encode(), "title": text(e, "name")?,
            "art_key": art, "art_url": art.as_deref().and_then(art_url), "permalink_url": permalink(&n),
            "provider_liked": true, "scope": ACCOUNT,
        })));
    }
    let n = native_of_url(text(e, "item_url")?, None)?;
    let kind = match (&n, e.get("tralbum_type").and_then(Value::as_str)) {
        (Native::Track(..), _) | (_, Some("t")) => "track",
        (Native::Album(..), _) => "album",
        _ => return None,
    };
    let keep = match list {
        List::PurchasedTracks => kind == "track",
        List::PurchasedAlbums => kind == "album",
        _ => true,
    };
    if !keep {
        return None;
    }
    let sub = match &n {
        Native::Album(s, _) | Native::Track(s, _) => s.clone(),
        _ => return None,
    };
    let art = art_key(e.get("item_art_id").and_then(Value::as_u64), true);
    let artist = text(e, "band_name").unwrap_or(&sub);
    let mut m = Map::new();
    m.insert("kind".into(), json!(kind));
    m.insert("id".into(), json!(wire_id(&n)));
    m.insert("native".into(), json!(n.encode()));
    m.insert(
        "title".into(),
        json!(text(e, "item_title").or_else(|| text(e, "album_title"))?),
    );
    m.insert(
        "artists".into(),
        json!([{ "id": wire_id(&Native::Artist(sub.clone())), "name": artist, "role": "main" }]),
    );
    m.insert(
        "album_name".into(),
        json!(if kind == "track" {
            text(e, "album_title")
        } else {
            None
        }),
    );
    m.insert("art_key".into(), json!(art));
    m.insert("art_url".into(), json!(art.as_deref().and_then(art_url)));
    m.insert("permalink_url".into(), json!(permalink(&n)));
    m.insert("scope".into(), json!(ACCOUNT));
    if list == List::Wishlist {
        m.insert("provider_liked".into(), json!(true));
        m.insert(
            "ext".into(),
            json!({ "wishlisted": true, "purchased": false }),
        );
    } else {
        let sale = match (
            text(e, "sale_item_type"),
            e.get("sale_item_id").and_then(Value::as_u64),
        ) {
            (Some(t), Some(id)) => Some(format!("{t}{id}")),
            _ => None,
        };
        let downloadable = sale
            .as_ref()
            .is_some_and(|k| links.is_some_and(|l| l.contains_key(k)))
            || e.get("download_available").and_then(Value::as_bool) == Some(true);
        let physical = text(e, "item_type") == Some("package");
        m.insert("ext".into(), finish(json!({
            "purchased": true,
            "archivable": downloadable,
            "download_available": downloadable,
            "purchase_format": if physical { "package" } else { "digital" },
            "download_formats": if downloadable { json!(DOWNLOAD_FORMATS) } else { Value::Null },
            "purchased_at": text(e, "purchased"),
        })));
    }
    Some(finish(Value::Object(m)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_cache_is_capped() {
        let lib = Library::default();
        for i in 0..CURSOR_CAP as u64 + 10 {
            lib.remember_cursor((7, List::Wishlist, i), format!("tok{i}"), i);
        }
        let m = lib.cursors.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(m.len(), CURSOR_CAP);
        assert!(!m.contains_key(&(7, List::Wishlist, 0)));
        assert!(m.contains_key(&(7, List::Wishlist, CURSOR_CAP as u64 + 9)));
    }

    #[test]
    fn fan_cache_is_per_account_hashed_and_expires() {
        let lib = Library::default();
        let now = 1_700_000_000;
        lib.remember_fan(fan_key("bandcamp-1", "cookie-a"), 1, now);
        assert_eq!(
            lib.cached_fan(&fan_key("bandcamp-1", "cookie-a"), now),
            Some(1)
        );
        assert_eq!(
            lib.cached_fan(&fan_key("bandcamp-2", "cookie-a"), now),
            None
        );
        assert_eq!(
            lib.cached_fan(&fan_key("bandcamp-1", "cookie-b"), now),
            None
        );
        assert_eq!(
            lib.cached_fan(&fan_key("bandcamp-1", "cookie-a"), now + FAN_TTL_SECS),
            None
        );
        assert!(!fan_key("bandcamp-1", "cookie-a").0.contains("cookie"));
    }

    #[test]
    fn fan_cache_is_capped() {
        let lib = Library::default();
        for i in 0..FAN_CAP as u64 + 5 {
            lib.remember_fan(fan_key(&format!("bandcamp-{i}"), "c"), i, 1_000 + i);
        }
        let fans = lib.fans.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(fans.len(), FAN_CAP);
        assert!(!fans.contains_key(&fan_key("bandcamp-0", "c")));
    }
}
