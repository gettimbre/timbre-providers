//! `ProviderHandler` for Yandex Music: `search`, `fetch`, `collections`,
//! `collection_items`, `locate`, `read`, BYOC `TokenPrompt` linking, `art.url`.

use crate::client::YmHttpClient;
use crate::collections::{collection_items, hydrate_tracks, list_collections};
use crate::fileinfo::FileInfoResolver;
use crate::locate::Streamer;
use crate::model::{Native, YmAlbum, YmArtist, YmPlaylist, YmStatus, YmTrack, resolve_art_url};
use crate::wire::{
    PROVIDER_ID, album_to_wire, artist_to_wire, likes_collection_wire, playlist_to_wire,
    track_to_wire,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchSection<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    per_page: u64,
}

#[derive(Default, Deserialize)]
struct SearchResult {
    #[serde(default)]
    tracks: Option<SearchSection<YmTrack>>,
    #[serde(default)]
    albums: Option<SearchSection<YmAlbum>>,
    #[serde(default)]
    artists: Option<SearchSection<YmArtist>>,
}

#[derive(Deserialize)]
struct ArtistBrief {
    artist: YmArtist,
}

pub(crate) struct YandexProvider {
    client: Arc<YmHttpClient>,
    streamer: Streamer,
}

impl YandexProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let client = Arc::new(YmHttpClient::from_env()?);
        Ok(Self {
            streamer: Streamer {
                client: Arc::clone(&client),
                resolver: FileInfoResolver::from_env(),
            },
            client,
        })
    }

    fn search(&self, params: &Value, token: Option<&str>) -> Result<Value, PluginError> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return Ok(json!({ "items": [], "total": 0, "has_more": false, "degraded": null }));
        }
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 50);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let page = offset / limit;
        let kind = params
            .get("type")
            .and_then(Value::as_str)
            .filter(|k| matches!(*k, "track" | "album" | "artist"))
            .unwrap_or("all");
        let res: SearchResult = self.client.get_json(
            "/search",
            &[
                ("text", query.to_owned()),
                ("nocorrect", "false".to_owned()),
                ("type", kind.to_owned()),
                ("page", page.to_string()),
                ("playlist-in-best", "false".to_owned()),
            ],
            token,
        )?;
        let art = self.client.art_base();
        let mut items = Vec::new();
        let mut total = 0_u64;
        let mut has_more = false;
        let mut account = |total_n: u64, per_page: u64, shown: usize| {
            total = total.saturating_add(total_n);
            let per = Some(per_page)
                .filter(|p| *p > 0)
                .unwrap_or_else(|| u64::try_from(shown).unwrap_or(0));
            has_more |= (page + 1).saturating_mul(per) < total_n;
        };
        if let Some(s) = res.tracks {
            account(s.total, s.per_page, s.results.len());
            items.extend(s.results.iter().map(|t| track_to_wire(t, art, "public")));
        }
        if let Some(s) = res.albums {
            account(s.total, s.per_page, s.results.len());
            items.extend(s.results.iter().map(|a| album_to_wire(a, art, "public")));
        }
        if let Some(s) = res.artists {
            account(s.total, s.per_page, s.results.len());
            items.extend(s.results.iter().map(|a| artist_to_wire(a, art)));
        }
        Ok(json!({ "items": items, "total": total, "has_more": has_more, "degraded": null }))
    }

    fn fetch(&self, params: &Value, token: Option<&str>) -> Result<Value, PluginError> {
        let refs = params
            .get("refs")
            .and_then(Value::as_array)
            .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
        let keys: Vec<Native> = refs
            .iter()
            .filter_map(|e| {
                e.as_str().or_else(|| {
                    e.get("native")
                        .or_else(|| e.get("id"))
                        .and_then(Value::as_str)
                })
            })
            .filter_map(Native::parse)
            .collect();
        let track_ids: Vec<String> = keys
            .iter()
            .filter_map(|k| match k {
                Native::Track(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        let tracks = hydrate_tracks(&self.client, &track_ids, token)?;
        let art = self.client.art_base();
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let item = match key {
                Native::Track(id) => tracks.get(&id).map(|t| track_to_wire(t, art, "public")),
                Native::Album(id) => self
                    .client
                    .get_json::<YmAlbum>(&format!("/albums/{id}"), &[], token)
                    .ok()
                    .map(|a| album_to_wire(&a, art, "public")),
                Native::Artist(id) => self
                    .client
                    .get_json::<ArtistBrief>(&format!("/artists/{id}/brief-info"), &[], token)
                    .ok()
                    .map(|b| artist_to_wire(&b.artist, art)),
                Native::Playlist { uid, kind } => self
                    .client
                    .get_json::<YmPlaylist>(&format!("/users/{uid}/playlists/{kind}"), &[], token)
                    .ok()
                    .and_then(|p| playlist_to_wire(&p, art, "public")),
                Native::Likes => Some(likes_collection_wire(None)),
            };
            items.extend(item);
        }
        Ok(json!({ "items": items }))
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let token = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing OAuth token"))?;
        let status: YmStatus = self.client.get_json("/account/status", &[], Some(token))?;
        let uid = status.account.uid.clone().ok_or_else(|| {
            PluginError::new(
                "auth.unauthorized",
                "Yandex did not accept the OAuth token",
                false,
            )
            .with_status(401)
        })?;
        let display = status
            .account
            .display_name
            .or(status.account.login)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("ym-{uid}"));
        Ok(json!({
            "account_id": format!("ym-{uid}"),
            "display": display,
            "generation": 1,
            "credential": token
        }))
    }

    fn art_url(&self, params: &Value) -> Result<Value, PluginError> {
        let key = params
            .get("art_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing art_key"))?;
        let url = resolve_art_url(self.client.art_base(), key)
            .ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
        Ok(json!({ "url": url, "expires_at_ms": null }))
    }
}

impl ProviderHandler for YandexProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "Yandex Music".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::TokenPaste,
            deliveries: vec![Delivery::Bytes],
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::Locate,
                Capability::Read,
            ],
            fetch_hosts: vec![
                "avatars.yandex.net".to_owned(),
                "*.strm.yandex.net".to_owned(),
                "*.music.yandex.net".to_owned(),
            ],
        }
    }

    fn handle_request(
        &self,
        _ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let token = req
            .account
            .as_ref()
            .map(|a| a.credential.as_str())
            .filter(|s| !s.is_empty());
        let p = &req.params;
        let json = match req.op.as_str() {
            "search" => self.search(p, token),
            "fetch" => self.fetch(p, token),
            "collections" => list_collections(&self.client, p, token),
            "collection_items" => collection_items(&self.client, p, token),
            "locate" => self.streamer.locate(p, token),
            "read" => return self.streamer.read(p, token),
            "account.begin_link" => Ok(json!({
                "kind": "token_prompt",
                "instructions": "Paste your personal Yandex Music OAuth token. Lossless playback needs an active Yandex Plus subscription."
            })),
            "account.complete_link" => self.complete_link(p),
            "art.url" => self.art_url(p),
            other => Err(PluginError::invalid_request(format!(
                "unknown op `{other}`"
            ))),
        };
        json.map(ResponseOutcome::json)
    }
}
