//! `search` (`catalog/search`, honouring the host `kinds` array) and `fetch`
//! over `track/get`, `album/get`, `artist/get` and `playlist/get`.

use crate::client::QobuzClient;
use crate::codes;
use crate::model::Native;
use crate::wire::{self, Art, PUBLIC, favorites_wire, playlist_scope};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

pub(crate) struct Api<'a> {
    pub(crate) client: &'a QobuzClient,
    pub(crate) token: Option<&'a str>,
    pub(crate) art: Art<'a>,
}

impl Api<'_> {
    pub(crate) fn get(
        &self,
        endpoint: &str,
        pairs: &[(&str, String)],
    ) -> Result<Value, PluginError> {
        self.client.get(endpoint, pairs, self.token)
    }

    pub(crate) fn post(
        &self,
        endpoint: &str,
        pairs: &[(&str, String)],
    ) -> Result<Value, PluginError> {
        self.client.call(endpoint, pairs, self.token, true)
    }

    pub(crate) fn token(&self) -> Result<&str, PluginError> {
        self.token.ok_or_else(|| {
            PluginError::new(
                codes::AUTH_REQUIRED,
                "link a Qobuz account for your library",
                false,
            )
            .with_status(401)
        })
    }

    pub(crate) fn item(&self, section: &str, raw: &Value, scope: &str) -> Option<Value> {
        match section {
            "tracks" => wire::track(raw, None, scope, &self.art),
            "albums" => wire::album(raw, scope, &self.art),
            "artists" => wire::artist(raw, scope, &self.art),
            "playlists" => wire::playlist(raw, playlist_scope(raw), &self.art),
            _ => None,
        }
    }
}

pub(crate) fn page_args(params: &Value, default: u64, max: u64) -> (u64, u64) {
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max);
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(10_000);
    (offset, limit)
}

fn sections(params: &Value) -> Vec<&'static str> {
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect());
    if kinds.is_empty()
        && let Some(t) = params.get("type").and_then(Value::as_str)
    {
        kinds.push(t);
    }
    let all = [
        ("track", "tracks"),
        ("album", "albums"),
        ("artist", "artists"),
        ("playlist", "playlists"),
    ];
    let picked: Vec<&'static str> = all
        .iter()
        .filter(|(k, _)| kinds.contains(k))
        .map(|(_, s)| *s)
        .collect();
    if picked.is_empty() {
        all.iter().map(|(_, s)| *s).collect()
    } else {
        picked
    }
}

pub(crate) fn search(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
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
    let mut pairs = vec![
        ("query", query.to_owned()),
        ("limit", limit.to_string()),
        ("offset", offset.to_string()),
    ];
    if let [single] = wanted.as_slice() {
        pairs.push(("type", (*single).to_owned()));
    }
    let resp = api.get("catalog/search", &pairs)?;
    let (mut items, mut total, mut more) = (Vec::new(), 0_u64, false);
    for section in &wanted {
        let Some(block) = resp.get(*section) else {
            continue;
        };
        let raw = block
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let t = block.get("total").and_then(Value::as_u64).unwrap_or(0);
        total += t;
        more |= offset + (raw.len() as u64) < t;
        items.extend(raw.iter().filter_map(|r| api.item(section, r, PUBLIC)));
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
        Native::Track(id) => skip_missing(api.get("track/get", &[("track_id", id.clone())]))?
            .and_then(|t| wire::track(&t, None, PUBLIC, &api.art)),
        Native::Album(id) => skip_missing(api.get(
            "album/get",
            &[("album_id", id.clone()), ("limit", "1".into())],
        ))?
        .and_then(|a| wire::album(&a, PUBLIC, &api.art)),
        Native::Artist(id) => skip_missing(api.get("artist/get", &[("artist_id", id.clone())]))?
            .and_then(|a| wire::artist(&a, PUBLIC, &api.art)),
        Native::Playlist(id) => skip_missing(api.get(
            "playlist/get",
            &[("playlist_id", id.clone()), ("limit", "1".into())],
        ))?
        .and_then(|p| wire::playlist(&p, playlist_scope(&p), &api.art)),
        Native::Favorites => api.token.map(|_| favorites_wire()),
    };
    Ok(found)
}

pub(crate) fn fetch(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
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
