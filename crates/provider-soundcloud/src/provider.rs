//! `ProviderHandler` implementation for `SoundCloud` (`search`, `fetch`,
//! `collections`, `collection_items`, `locate`, BYOC `TokenPrompt`, `art.url`).

use crate::artist::artist;
use crate::client::ScHttpClient;
use crate::codes;
use crate::discovery::{album, related, set_tracks};
use crate::fetch::handle_fetch;
use crate::likes::{AccountList, LikesCursors, likes_page};
use crate::model::{
    CollectionKey, ScCollectionResp, ScPlaylist, ScTrack, ScUser, parse_collection_key,
    resolve_art_url,
};
use crate::search::search;
use crate::stream::ScStreamer;
use crate::wire::{PRIVATE, likes_collection_wire, playlist_to_wire};
use std::sync::Arc;

fn require(token: Option<&str>, what: &str) -> Result<String, PluginError> {
    token.map(str::to_owned).ok_or_else(|| {
        PluginError::new(
            codes::AUTH_REQUIRED,
            format!("link a SoundCloud OAuth token to {what}"),
            false,
        )
        .with_status(401)
    })
}
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

pub(crate) struct SoundCloudProvider {
    client: Arc<ScHttpClient>,
    streamer: ScStreamer,
    likes: LikesCursors,
}

impl SoundCloudProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let client = Arc::new(ScHttpClient::from_env()?);
        Ok(Self {
            streamer: ScStreamer::new(Arc::clone(&client)),
            client,
            likes: LikesCursors::default(),
        })
    }

    fn handle_collections(
        &self,
        params: &Value,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let token = require(oauth_token, "browse your library")?;
        let token = token.as_str();
        let list = match params
            .get("collection_kind")
            .and_then(Value::as_str)
            .unwrap_or("playlists")
        {
            "playlists" => None,
            "liked_tracks" => Some(AccountList::LikedTracks),
            "saved_albums" => Some(AccountList::LikedSets),
            "followed_artists" => Some(AccountList::Followings),
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown collection kind `{other}`"
                )));
            }
        };
        let me: ScUser = self.client.get_api_json("/me", &[], Some(token))?;
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(25)
            .clamp(1, 200);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        if let Some(list) = list {
            let (offset, limit) = (
                usize::try_from(offset).unwrap_or(usize::MAX),
                usize::try_from(limit).unwrap_or(200),
            );
            return likes_page(
                &self.client,
                &self.likes,
                list,
                (me.id, token),
                offset,
                limit,
            )
            .map(ResponseOutcome::json);
        }

        let (skip, take) = if offset == 0 {
            (0, limit.saturating_sub(1))
        } else {
            (offset - 1, limit)
        };
        let mut items = Vec::with_capacity(usize::try_from(limit).unwrap_or(200));
        if offset == 0 {
            items.push(likes_collection_wire());
        }
        let mut at = skip;
        let mut total = None;
        let mut has_more = false;
        while take == 0 || (items.len() as u64) < limit {
            let batch_limit = (limit - items.len() as u64).min(50);
            let resp: ScCollectionResp<ScPlaylist> = self.client.get_api_json(
                &format!("/users/{}/playlists", me.id),
                &[
                    ("limit", &batch_limit.max(1).to_string()),
                    ("offset", &at.to_string()),
                    ("linked_partitioning", "1"),
                ],
                Some(token),
            )?;
            if total.is_none() {
                total = resp.total_results.map(|t| t.saturating_add(1));
            }
            if take == 0 {
                has_more = !resp.collection.is_empty() || resp.next_href.is_some();
                break;
            }
            let batch_len = resp.collection.len() as u64;
            at = at.saturating_add(batch_len);
            for pl in &resp.collection {
                if (items.len() as u64) >= limit {
                    break;
                }
                items.push(playlist_to_wire(pl, self.client.art_base(), PRIVATE));
            }
            has_more = batch_len > 0 && resp.next_href.is_some();
            if !has_more || batch_len == 0 {
                break;
            }
        }
        Ok(ResponseOutcome::json(json!({
            "items": items,
            "total": total,
            "has_more": has_more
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
                let token = require(oauth_token, "read likes")?;
                let me: ScUser = self.client.get_api_json("/me", &[], Some(&token))?;
                likes_page(
                    &self.client,
                    &self.likes,
                    AccountList::LikedTracks,
                    (me.id, &token),
                    offset,
                    limit,
                )
                .map(ResponseOutcome::json)
            }
            CollectionKey::Playlist { id, secret_token } => {
                let q: Vec<(&str, &str)> = secret_token
                    .as_deref()
                    .map(|s| ("secret_token", s))
                    .into_iter()
                    .collect();
                let pl: ScPlaylist =
                    self.client
                        .get_api_json(&format!("/playlists/{id}"), &q, oauth_token)?;
                let total = pl.tracks.len();
                let private_list = pl.is_private();
                let page: Vec<ScTrack> = pl.tracks.into_iter().skip(offset).take(limit).collect();
                let mut items = set_tracks(&self.client, &page, oauth_token, private_list)?;
                for item in &mut items {
                    if let Some(m) = item.as_object_mut() {
                        m.remove("track_number");
                    }
                }
                Ok(ResponseOutcome::json(json!({
                    "items": items,
                    "total": total,
                    "has_more": offset.saturating_add(limit) < total
                })))
            }
        }
    }

    fn handle_complete_link(&self, params: &Value) -> Result<ResponseOutcome, PluginError> {
        let token = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            // A browser-session capture arrives as `oauth_token=<value>`.
            .map(|s| s.strip_prefix("oauth_token=").unwrap_or(s).trim())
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

impl ProviderHandler for SoundCloudProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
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
                Capability::Timed,
                Capability::Album,
                Capability::Artist,
                Capability::Related,
                Capability::Station,
                Capability::TypedCollections,
                Capability::Mixes,
            ],
            fetch_hosts: vec!["*.sndcdn.com".to_owned(), "*.soundcloud.cloud".to_owned()],
            account_optional: true,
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
        let account_id = req.account.as_ref().map_or("", |a| a.id.as_str());
        match req.op.as_str() {
            "search" => search(&self.client, &req.params, oauth).map(ResponseOutcome::json),
            "fetch" => handle_fetch(&self.client, &req.params, oauth),
            "collections" => self.handle_collections(&req.params, oauth),
            "collection_items" => self.handle_collection_items(&req.params, oauth),
            "album" => album(&self.client, &req.params, oauth).map(ResponseOutcome::json),
            "artist" => artist(&self.client, &req.params, oauth).map(ResponseOutcome::json),
            "related" => related(&self.client, &req.params, oauth).map(ResponseOutcome::json),
            "station" => {
                crate::station::station(&self.client, &req.params, oauth).map(ResponseOutcome::json)
            }
            "mixes" => crate::mixes::mixes(&self.client, oauth).map(ResponseOutcome::json),
            "locate" => self
                .streamer
                .locate(&req.params, account_id, oauth)
                .map(ResponseOutcome::json),
            "timed" => self.streamer.timed(&req.params, account_id, oauth),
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
