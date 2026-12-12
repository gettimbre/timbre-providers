//! Request context plus `search` and `fetch` over `WEB_REMIX` endpoints.

use crate::auth::Session;
use crate::client::{Client, WebClient, logged_in};
use crate::codes;
use crate::discovery::watch;
use crate::header::{Header, header};
use crate::model::{LIKED_ID, Native, is_catalog_playlist};
use crate::pager::Pager;
use crate::parse::{Item, Kind, items};
use crate::wire::{PRIVATE, PUBLIC, header_to_wire, item_to_wire, liked_wire, set};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const SEARCH_MAX: usize = 50;

/// Per-request view: shared client, optional linked session.
pub(crate) struct Api<'a> {
    pub(crate) web: &'a WebClient,
    pub(crate) session: Option<Session>,
    pub(crate) account: Option<String>,
}

pub(crate) fn auth_required(what: &str) -> PluginError {
    PluginError::new(
        codes::AUTH_REQUIRED,
        format!("link YouTube Music browser cookies to {what}"),
        false,
    )
    .with_status(401)
}

impl Api<'_> {
    /// Cache scope: the linked account, `""` when anonymous.
    pub(crate) fn account_id(&self) -> &str {
        self.account.as_deref().unwrap_or_default()
    }

    pub(crate) fn post(
        &self,
        endpoint: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<Value, PluginError> {
        let query: Vec<(&str, &str)> =
            token.map_or_default(|t| vec![("ctoken", t), ("continuation", t), ("type", "next")]);
        let resp = self.web.post(
            endpoint,
            &query,
            body,
            Client::WebRemix,
            self.session.as_ref(),
        )?;
        if self.session.is_some() && logged_in(&resp) == Some(false) {
            return Err(PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "YouTube Music treated the linked cookies as signed out; re-link them",
                false,
            )
            .with_status(401));
        }
        Ok(resp)
    }

    pub(crate) fn browse(
        &self,
        browse_id: &str,
        token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let body = if token.is_some() {
            json!({})
        } else {
            json!({ "browseId": browse_id })
        };
        self.post("browse", token, body)
    }

    pub(crate) fn require_session(&self, what: &str) -> Result<&Session, PluginError> {
        self.session.as_ref().ok_or_else(|| auth_required(what))
    }

    /// Personal unless anonymous access or a catalog prefix proves otherwise;
    /// the owner's own playlists carry their privacy in the editable header.
    pub(crate) fn playlist_scope(&self, id: &str, h: Option<&Header>) -> &'static str {
        if id == LIKED_ID {
            return PRIVATE;
        }
        if is_catalog_playlist(id) || self.session.is_none() {
            return PUBLIC;
        }
        match h {
            Some(h) if h.editable => match h.privacy.as_deref() {
                Some("PUBLIC") => PUBLIC,
                _ => PRIVATE,
            },
            Some(_) => PUBLIC,
            None => PRIVATE,
        }
    }

    pub(crate) fn origin(&self) -> &str {
        &self.web.cfg.origin
    }
}

fn search_params(kind: &str) -> Option<&'static str> {
    match kind {
        "track" => Some("EgWKAQIIAWoMEA4QChADEAQQCRAF"),
        "album" => Some("EgWKAQIYAWoMEA4QChADEAQQCRAF"),
        "artist" => Some("EgWKAQIgAWoMEA4QChADEAQQCRAF"),
        "playlist" => Some("EgeKAQQoAEABagwQDhAKEAMQBBAJEAU="),
        _ => None,
    }
}

pub(crate) fn page_args(params: &Value, default: usize, max: usize) -> (usize, usize) {
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or(default)
        .clamp(1, max);
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .and_then(|o| usize::try_from(o).ok())
        .unwrap_or(0);
    (offset, limit)
}

pub(crate) fn search(api: &Api<'_>, pager: &Pager, params: &Value) -> Result<Value, PluginError> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Ok(json!({ "items": [], "total": 0, "has_more": false, "degraded": null }));
    }
    let (offset, limit) = page_args(params, 20, SEARCH_MAX);
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
    kinds.retain(|k| search_params(k).is_some());
    kinds.sort_unstable();
    kinds.dedup();
    let kind = match kinds.as_slice() {
        [one] => *one,
        [] => params.get("type").and_then(Value::as_str).unwrap_or("all"),
        _ => "all",
    };
    let filter = search_params(kind);
    let wanted = |i: &Item| {
        kinds.len() < 2
            || kinds.contains(&match i.kind {
                Kind::Track => "track",
                Kind::Album => "album",
                Kind::Artist => "artist",
                Kind::Playlist => "playlist",
            })
    };
    let key = format!("s|{}|{kind}|{}|{query}", api.account_id(), kinds.join(","));
    let load = |token: Option<&str>| {
        let mut body = json!({ "query": query });
        if let (Some(f), Some(m)) = (filter, body.as_object_mut()) {
            m.insert("params".into(), json!(f));
        }
        if token.is_some() {
            body = json!({});
        }
        api.post("search", token, body)
    };
    let page = pager.page(&key, offset, limit, &wanted, &load)?;
    let out: Vec<Value> = page
        .items
        .iter()
        .map(|i| item_to_wire(i, PUBLIC, None, api.origin()))
        .collect();
    Ok(json!({
        "items": out,
        "total": null,
        "has_more": page.has_more,
        "degraded": if filter.is_none() && offset == 0 { Some("unfiltered_top_results") } else { None }
    }))
}

fn skip_missing<T>(r: Result<T, PluginError>) -> Result<Option<T>, PluginError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.status, 400 | 404) => Ok(None),
        Err(e) => Err(e),
    }
}

fn entity(api: &Api<'_>, native: &Native) -> Result<Option<Value>, PluginError> {
    Ok(match native {
        Native::Track(id) => skip_missing(watch(api, id))?.and_then(|w| {
            let mut v = item_to_wire(w.item.as_ref()?, PUBLIC, None, api.origin());
            set(&mut v, "has_lyrics", json!(w.lyrics.is_some()));
            Some(v)
        }),
        Native::Playlist(id) if id == LIKED_ID => Some(liked_wire()),
        Native::Album(id) | Native::Artist(id) | Native::Playlist(id) => {
            let browse_id = match native {
                Native::Playlist(_) => format!("VL{id}"),
                _ => id.clone(),
            };
            let Some(resp) = skip_missing(api.browse(&browse_id, None))? else {
                return Ok(None);
            };
            let Some(h) = header(&resp) else {
                return Ok(None);
            };
            let (scope, tracks) = match native {
                Native::Playlist(id) => (api.playlist_scope(id, Some(&h)), None),
                Native::Album(_) => {
                    let n = items(&resp)
                        .iter()
                        .filter(|i| i.kind == Kind::Track)
                        .count();
                    (PUBLIC, u64::try_from(n).ok().filter(|n| *n > 0))
                }
                _ => (PUBLIC, None),
            };
            Some(header_to_wire(native, &h, scope, tracks, api.origin()))
        }
    })
}

pub(crate) fn fetch(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let refs = params
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
    let mut out = Vec::with_capacity(refs.len());
    for r in refs.iter().take(100) {
        let raw = r.as_str().or_else(|| {
            r.get("native")
                .or_else(|| r.get("id"))
                .and_then(Value::as_str)
        });
        if let Some(native) = raw.and_then(Native::parse)
            && let Some(v) = entity(api, &native)?
        {
            out.push(v);
        }
    }
    Ok(json!({ "items": out }))
}
