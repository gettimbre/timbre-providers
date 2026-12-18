//! `search` (`/search`, honouring the host `kinds` array) and `fetch` over
//! `/tracks`, `/albums`, `/artists` and `/playlists`.

use crate::api::{Api, page_args};
use crate::meta::{self, PUBLIC, favorites_wire, playlist_scope};
use crate::model::Native;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

impl Api<'_> {
    pub(crate) fn item(&self, section: &str, raw: &Value, scope: &str) -> Option<Value> {
        match section {
            "tracks" => meta::track(raw, None, scope, &self.art),
            "albums" => meta::album(raw, scope, &self.art),
            "artists" => meta::artist(raw, scope, &self.art),
            "playlists" => meta::playlist(raw, scope, &self.art),
            _ => None,
        }
    }
}

const SECTIONS: [(&str, &str, &str); 4] = [
    ("track", "tracks", "TRACKS"),
    ("album", "albums", "ALBUMS"),
    ("artist", "artists", "ARTISTS"),
    ("playlist", "playlists", "PLAYLISTS"),
];

fn sections(params: &Value) -> Vec<(&'static str, &'static str)> {
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect());
    if kinds.is_empty()
        && let Some(t) = params.get("type").and_then(Value::as_str)
    {
        kinds.push(t);
    }
    let picked: Vec<(&str, &str)> = SECTIONS
        .iter()
        .filter(|(k, _, _)| kinds.contains(k))
        .map(|(_, s, t)| (*s, *t))
        .collect();
    if picked.is_empty() {
        SECTIONS.iter().map(|(_, s, t)| (*s, *t)).collect()
    } else {
        picked
    }
}

pub(crate) fn search(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.cred(false)?;
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    }
    let (offset, limit) = page_args(params, 20, 50);
    let wanted = sections(params);
    let types: Vec<&str> = wanted.iter().map(|(_, t)| *t).collect();
    let resp = api.page(
        "/search",
        offset,
        limit,
        &[("query", query.to_owned()), ("types", types.join(","))],
    )?;
    let (mut items, mut total, mut more) = (Vec::new(), 0_u64, false);
    for (section, _) in &wanted {
        let Some(block) = resp.get(*section) else {
            continue;
        };
        let raw = block
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let t = block
            .get("totalNumberOfItems")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        total += t;
        more |= offset + (raw.len() as u64) < t;
        items.extend(raw.iter().filter_map(|r| {
            let scope = if *section == "playlists" {
                playlist_scope(r)
            } else {
                PUBLIC
            };
            api.item(section, r, scope)
        }));
    }
    Ok(json!({ "items": items, "total": total, "has_more": more }))
}

fn skip_missing(r: Result<Value, PluginError>) -> Result<Option<Value>, PluginError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.status, 400 | 404) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn fetch_one(api: &Api<'_>, native: &Native) -> Result<Option<Value>, PluginError> {
    let found = match native {
        Native::Track(id) => skip_missing(api.get(&format!("/tracks/{id}"), &[]))?
            .and_then(|t| meta::track(&t, None, PUBLIC, &api.art)),
        Native::Album(id) => skip_missing(api.get(&format!("/albums/{id}"), &[]))?
            .and_then(|a| meta::album(&a, PUBLIC, &api.art)),
        Native::Artist(id) => skip_missing(api.get(&format!("/artists/{id}"), &[]))?
            .and_then(|a| meta::artist(&a, PUBLIC, &api.art)),
        Native::Playlist(id) => skip_missing(api.get(&format!("/playlists/{id}"), &[]))?
            .and_then(|p| meta::playlist(&p, playlist_scope(&p), &api.art)),
        Native::Favorites => Some(favorites_wire()),
        Native::Mix(_) => None,
    };
    Ok(found)
}

pub(crate) fn fetch(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.cred(false)?;
    let refs = params
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
    let mut items = Vec::new();
    for raw in refs.iter().take(100) {
        let id = raw
            .as_str()
            .or_else(|| raw.get("native").and_then(Value::as_str))
            .or_else(|| raw.get("id").and_then(Value::as_str));
        if let Some(native) = id.and_then(Native::parse)
            && let Some(item) = fetch_one(api, &native)?
        {
            items.push(item);
        }
    }
    Ok(json!({ "items": items }))
}
