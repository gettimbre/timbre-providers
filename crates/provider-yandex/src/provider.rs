//! `ProviderHandler` for Yandex Music: `search`, `fetch`, `collections`,
//! `collection_items`, `locate`, `read`, BYOC `TokenPrompt` linking, `art.url`.

use crate::client::YmHttpClient;
use crate::codes;
use crate::collections::{collection_items, hydrate_tracks, list_collections};
use crate::fileinfo::FileInfoResolver;
use crate::locate::Streamer;
use crate::meta::{download_ladder, merge};
use crate::model::{Native, YmAlbum, YmArtist, YmPlaylist, YmStatus, resolve_art_url};
use crate::search::SearchPager;
use crate::wire::{
    PROVIDER_ID, PUBLIC, album_to_wire, artist_to_wire, likes_collection_wire, playlist_scope,
    playlist_to_wire, track_to_wire,
};
use crate::{discovery, library, mixes, station};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

#[derive(Deserialize)]
struct ArtistBrief {
    artist: YmArtist,
}

const LADDER_MAX_TRACKS: usize = 8;

pub(crate) struct YandexProvider {
    client: Arc<YmHttpClient>,
    streamer: Streamer,
    pager: SearchPager,
}

/// Missing entities drop out of `fetch`; auth and upstream failures surface.
fn skip_missing<T>(r: Result<T, PluginError>) -> Result<Option<T>, PluginError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.status, 400 | 404) => Ok(None),
        Err(e) => Err(e),
    }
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
            pager: SearchPager::default(),
        })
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
                Native::Track(id) => match tracks.get(&id) {
                    Some(t) => Some(self.track_with_formats(t, track_ids.len(), token)?),
                    None => None,
                },
                Native::Album(id) => skip_missing(self.client.get_json::<YmAlbum>(
                    &format!("/albums/{id}"),
                    &[],
                    token,
                ))?
                .map(|a| album_to_wire(&a, art, PUBLIC)),
                Native::Artist(id) => skip_missing(self.client.get_json::<ArtistBrief>(
                    &format!("/artists/{id}/brief-info"),
                    &[],
                    token,
                ))?
                .map(|b| artist_to_wire(&b.artist, art)),
                Native::Playlist { uid, kind } => {
                    skip_missing(self.client.get_json::<YmPlaylist>(
                        &format!("/users/{uid}/playlists/{kind}"),
                        &[],
                        token,
                    ))?
                    .and_then(|p| playlist_to_wire(&p, art, playlist_scope(&p)))
                }
                Native::Likes => Some(likes_collection_wire(None)),
            };
            items.extend(item);
        }
        Ok(json!({ "items": items }))
    }

    /// Small fetches also carry the codec ladder (one extra call per track).
    fn track_with_formats(
        &self,
        t: &crate::model::YmTrack,
        batch: usize,
        token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let mut item = track_to_wire(t, self.client.art_base(), PUBLIC);
        if batch > LADDER_MAX_TRACKS {
            return Ok(item);
        }
        if let Some(l) = download_ladder(&self.client, &t.id, token)? {
            let mut extra = serde_json::Map::new();
            extra.insert("formats".into(), json!(l.formats));
            if l.preview_only {
                let full = json!({ "is_preview": true, "full_duration_ms": t.duration_ms });
                extra.insert("preview".into(), crate::meta::compact(full));
            }
            merge(&mut item, extra);
        }
        Ok(item)
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let token = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(token_from_paste)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing OAuth token"))?;
        let status: YmStatus = self.client.get_json("/account/status", &[], Some(token))?;
        let uid = status.account.uid.clone().ok_or_else(|| {
            PluginError::new(
                codes::AUTH_UNAUTHORIZED,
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
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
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
                Capability::Lyrics,
                Capability::Album,
                Capability::Artist,
                Capability::Related,
                Capability::Station,
                Capability::LibraryWrite,
                Capability::TypedCollections,
                Capability::Mixes,
            ],
            fetch_hosts: vec![
                "avatars.yandex.net".to_owned(),
                "*.strm.yandex.net".to_owned(),
                "*.music.yandex.net".to_owned(),
            ],
            account_optional: true,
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
        let account = req.account.as_ref().map_or("", |a| a.id.as_str());
        let p = &req.params;
        let json = match req.op.as_str() {
            "search" => self.pager.search(&self.client, p, token),
            "fetch" => self.fetch(p, token),
            "collections" => list_collections(&self.client, p, token),
            "collection_items" => collection_items(&self.client, p, token),
            "locate" => self.streamer.locate(p, account, token),
            "read" => return self.streamer.read(p, account, token),
            "lyrics" => discovery::lyrics(&self.client, p, token),
            "album" => discovery::album(&self.client, p, token),
            "artist" => discovery::artist(&self.client, p, token),
            "related" => discovery::related(&self.client, p, token),
            "station" => station::station(&self.client, p, token),
            "mixes" => mixes::mixes(&self.client, token),
            "library.write" => library::library_write(&self.client, p, token),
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

/// A bare token, or the address the OAuth page lands on
/// (`...#access_token=<token>&token_type=bearer&...`).
fn token_from_paste(secret: &str) -> &str {
    secret
        .split_once("access_token=")
        .map_or(secret, |(_, rest)| {
            rest.split(['&', '#']).next().unwrap_or_default()
        })
        .trim()
}

#[cfg(test)]
mod paste_tests {
    use super::token_from_paste;

    #[test]
    fn token_or_landing_address() {
        assert_eq!(token_from_paste("y0_abc"), "y0_abc");
        assert_eq!(
            token_from_paste(
                "https://music.yandex.ru/#access_token=y0_abc&token_type=bearer&expires_in=31536000"
            ),
            "y0_abc"
        );
        assert_eq!(token_from_paste("#access_token=y0_abc"), "y0_abc");
    }
}
