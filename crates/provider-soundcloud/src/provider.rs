//! `ProviderHandler` implementation for `SoundCloud` (`search`, `fetch`,
//! `collections`, `collection_items`, `locate`, BYOC `TokenPrompt`, `art.url`).

use crate::client::ScHttpClient;
use crate::locate::handle_locate;
use crate::model::{
    CollectionKey, ScCollectionResp, ScLikeEntry, ScPlaylist, ScTrack, ScUser,
    parse_collection_key, parse_track_key, resolve_art_url,
};
use crate::wire::{likes_collection_wire, playlist_to_wire, track_to_wire};
use serde_json::{Value, json};
use std::collections::HashMap;
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

const MAX_BATCH_IDS: usize = 50;

pub(crate) struct SoundCloudProvider {
    client: ScHttpClient,
}

impl SoundCloudProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        Ok(Self {
            client: ScHttpClient::from_env()?,
        })
    }

    fn handle_search(
        &self,
        params: &Value,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return Ok(ResponseOutcome::json(json!({
                "items": [], "total": 0, "has_more": false, "degraded": null
            })));
        }
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 50)
            .to_string();
        let offset = params
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .to_string();
        let resp: ScCollectionResp<ScTrack> = self.client.get_api_json(
            "/search/tracks",
            &[
                ("q", query),
                ("limit", &limit),
                ("offset", &offset),
                ("linked_partitioning", "1"),
            ],
            oauth_token,
        )?;
        let items: Vec<Value> = resp
            .collection
            .iter()
            .map(|t| track_to_wire(t, self.client.art_base(), "public"))
            .collect();
        Ok(ResponseOutcome::json(json!({
            "items": items,
            "total": resp.total_results,
            "has_more": resp.next_href.is_some(),
            "degraded": null
        })))
    }

    fn handle_fetch(
        &self,
        params: &Value,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let Some(refs) = params.get("refs").and_then(Value::as_array) else {
            return Err(PluginError::invalid_request("missing refs array"));
        };
        let mut track_ids = Vec::new();
        let mut ordered_keys: Vec<FetchKey> = Vec::with_capacity(refs.len());
        for entry in refs {
            let Some(raw) = entry.as_str().or_else(|| {
                entry
                    .get("native")
                    .or_else(|| entry.get("id"))
                    .and_then(Value::as_str)
            }) else {
                continue;
            };
            if let Some(ck) = parse_collection_key(raw) {
                ordered_keys.push(FetchKey::Collection(ck));
            } else if let Some(tk) = parse_track_key(raw) {
                if tk.secret_token.is_none() {
                    track_ids.push(tk.id);
                }
                ordered_keys.push(FetchKey::Track(tk));
            }
        }

        let hydrated = self.fetch_tracks_batched(&track_ids, oauth_token)?;
        let mut items = Vec::with_capacity(ordered_keys.len());
        for key in ordered_keys {
            match key {
                FetchKey::Track(tk) => {
                    if let Some(secret) = tk.secret_token.as_deref() {
                        if let Ok(track) = self.client.get_api_json::<ScTrack>(
                            &format!("/tracks/{}", tk.id),
                            &[("secret_token", secret)],
                            oauth_token,
                        ) {
                            items.push(track_to_wire(&track, self.client.art_base(), "account"));
                        }
                    } else if let Some(track) = hydrated.get(&tk.id) {
                        items.push(track_to_wire(track, self.client.art_base(), "public"));
                    }
                }
                FetchKey::Collection(CollectionKey::Playlist { id, secret_token }) => {
                    let mut q = Vec::new();
                    if let Some(sec) = secret_token.as_deref() {
                        q.push(("secret_token", sec));
                    }
                    if let Ok(pl) = self.client.get_api_json::<ScPlaylist>(
                        &format!("/playlists/{id}"),
                        &q,
                        oauth_token,
                    ) {
                        items.push(playlist_to_wire(&pl, self.client.art_base(), "public"));
                    }
                }
                FetchKey::Collection(CollectionKey::Likes) => {
                    items.push(likes_collection_wire());
                }
            }
        }
        Ok(ResponseOutcome::json(json!({ "items": items })))
    }

    fn handle_collections(
        &self,
        params: &Value,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let Some(token) = oauth_token else {
            return Err(PluginError::new(
                "auth.required",
                "link a SoundCloud OAuth token to browse your playlists and likes",
                false,
            )
            .with_status(401));
        };
        let me: ScUser = self.client.get_api_json("/me", &[], Some(token))?;
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(25)
            .clamp(1, 50);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);

        let resp: ScCollectionResp<ScPlaylist> = self.client.get_api_json(
            &format!("/users/{}/playlists", me.id),
            &[
                ("limit", &limit.to_string()),
                ("offset", &offset.to_string()),
                ("linked_partitioning", "1"),
            ],
            Some(token),
        )?;
        let mut items = Vec::with_capacity(resp.collection.len() + 1);
        if offset == 0 {
            items.push(likes_collection_wire());
        }
        for pl in &resp.collection {
            items.push(playlist_to_wire(pl, self.client.art_base(), "account"));
        }
        Ok(ResponseOutcome::json(json!({
            "items": items,
            "total": resp.total_results.map(|t| t.saturating_add(1)),
            "has_more": resp.next_href.is_some()
        })))
    }

    fn handle_collection_items(
        &self,
        params: &Value,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let raw = params
            .get("native")
            .or_else(|| params.get("collection"))
            .or_else(|| params.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_request("missing collection id"))?;
        let key = parse_collection_key(raw)
            .ok_or_else(|| PluginError::invalid_request(format!("invalid collection `{raw}`")))?;
        let limit = usize::try_from(params.get("limit").and_then(Value::as_u64).unwrap_or(50))
            .unwrap_or(50)
            .clamp(1, 200);
        let offset =
            usize::try_from(params.get("offset").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);

        match key {
            CollectionKey::Likes => {
                let Some(token) = oauth_token else {
                    return Err(PluginError::new(
                        "auth.required",
                        "link a SoundCloud OAuth token to read likes",
                        false,
                    )
                    .with_status(401));
                };
                let me: ScUser = self.client.get_api_json("/me", &[], Some(token))?;
                let resp: ScCollectionResp<ScLikeEntry> = self.client.get_api_json(
                    &format!("/users/{}/likes", me.id),
                    &[
                        ("limit", &limit.min(50).to_string()),
                        ("offset", &offset.to_string()),
                        ("linked_partitioning", "1"),
                    ],
                    Some(token),
                )?;
                let items: Vec<Value> = resp
                    .collection
                    .iter()
                    .filter_map(|e| e.track.as_ref())
                    .map(|t| track_to_wire(t, self.client.art_base(), "account"))
                    .collect();
                Ok(ResponseOutcome::json(json!({
                    "items": items,
                    "total": resp.total_results,
                    "has_more": resp.next_href.is_some()
                })))
            }
            CollectionKey::Playlist { id, secret_token } => {
                let mut q = Vec::new();
                if let Some(sec) = secret_token.as_deref() {
                    q.push(("secret_token", sec));
                }
                let pl: ScPlaylist =
                    self.client
                        .get_api_json(&format!("/playlists/{id}"), &q, oauth_token)?;
                let total = pl.tracks.len();
                let page_slice: Vec<ScTrack> =
                    pl.tracks.into_iter().skip(offset).take(limit).collect();
                let stub_ids: Vec<u64> = page_slice
                    .iter()
                    .filter(|t| t.is_stub())
                    .map(|t| t.id)
                    .collect();
                let hydrated = self.fetch_tracks_batched(&stub_ids, oauth_token)?;
                let mut items = Vec::with_capacity(page_slice.len());
                for entry in page_slice {
                    if !entry.is_stub() {
                        items.push(track_to_wire(&entry, self.client.art_base(), "public"));
                    } else if let Some(full) = hydrated.get(&entry.id) {
                        items.push(track_to_wire(full, self.client.art_base(), "public"));
                    }
                }
                let has_more = offset.saturating_add(limit) < total;
                Ok(ResponseOutcome::json(json!({
                    "items": items,
                    "total": total,
                    "has_more": has_more
                })))
            }
        }
    }

    fn fetch_tracks_batched(
        &self,
        ids: &[u64],
        oauth_token: Option<&str>,
    ) -> Result<HashMap<u64, ScTrack>, PluginError> {
        let mut map = HashMap::new();
        for chunk in ids.chunks(MAX_BATCH_IDS) {
            if chunk.is_empty() {
                continue;
            }
            let joined = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let batch: Vec<ScTrack> =
                self.client
                    .get_api_json("/tracks", &[("ids", &joined)], oauth_token)?;
            for track in batch {
                map.insert(track.id, track);
            }
        }
        Ok(map)
    }

    fn handle_complete_link(&self, params: &Value) -> Result<ResponseOutcome, PluginError> {
        let token = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing OAuth token"))?;
        let me: ScUser = self.client.get_api_json("/me", &[], Some(token))?;
        let display = if me.username.is_empty() {
            format!("sc-{}", me.id)
        } else {
            me.username
        };
        Ok(ResponseOutcome::json(json!({
            "account_id": format!("sc-{}", me.id),
            "display": display,
            "generation": 1,
            "credential": token
        })))
    }

    fn handle_art_url(&self, params: &Value) -> Result<ResponseOutcome, PluginError> {
        let art_key = params
            .get("art_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing art_key"))?;
        let url = resolve_art_url(self.client.art_base(), art_key)
            .ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
        Ok(ResponseOutcome::json(json!({
            "url": url,
            "expires_at_ms": Value::Null
        })))
    }
}

enum FetchKey {
    Track(crate::model::TrackKey),
    Collection(CollectionKey),
}

impl ProviderHandler for SoundCloudProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: "soundcloud".to_owned(),
            display_name: "SoundCloud".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::TokenPaste,
            deliveries: vec![Delivery::Timed, Delivery::Bytes],
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::Locate,
            ],
            fetch_hosts: vec!["*.sndcdn.com".to_owned(), "*.soundcloud.cloud".to_owned()],
        }
    }

    fn handle_request(
        &self,
        _ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let oauth = req
            .account
            .as_ref()
            .map(|a| a.credential.as_str())
            .filter(|s| !s.is_empty());
        match req.op.as_str() {
            "search" => self.handle_search(&req.params, oauth),
            "fetch" => self.handle_fetch(&req.params, oauth),
            "collections" => self.handle_collections(&req.params, oauth),
            "collection_items" => self.handle_collection_items(&req.params, oauth),
            "locate" => handle_locate(&self.client, &req.params, oauth).map(ResponseOutcome::json),
            "account.begin_link" => Ok(ResponseOutcome::json(json!({
                "kind": "token_prompt",
                "instructions": "Paste your personal SoundCloud OAuth token (optional: public search and playback work without linking)."
            }))),
            "account.complete_link" => self.handle_complete_link(&req.params),
            "art.url" => self.handle_art_url(&req.params),
            other => Err(PluginError::invalid_request(format!(
                "unknown op `{other}`"
            ))),
        }
    }
}
