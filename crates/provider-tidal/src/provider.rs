//! `ProviderHandler` for TIDAL: BYOC client id, device-code linking with
//! refresh + `CredentialsUpdated`, catalog, discovery, library and streaming.

use crate::api::Api;
use crate::catalog::{fetch, search};
use crate::client::{Config, TidalClient};
use crate::library::{collection_items, collections, library_write};
use crate::meta::Art;
use crate::model::{PROVIDER_ID, art_url};
use crate::stream::Streamer;
use crate::token::TokenManager;
use crate::{auth, discovery, mixes, station};
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

pub(crate) struct TidalProvider {
    client: TidalClient,
    tokens: TokenManager,
    streamer: Streamer,
}

impl TidalProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let cfg = Config::from_env();
        let proxied = cfg.proxied;
        Ok(Self {
            client: TidalClient::new(cfg)?,
            tokens: TokenManager::default(),
            streamer: Streamer::new(proxied),
        })
    }
}

impl ProviderHandler for TidalProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "TIDAL".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::DeviceCode,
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
                Capability::TypedCollections,
                Capability::LibraryWrite,
                Capability::Mixes,
            ],
            fetch_hosts: vec!["resources.tidal.com".to_owned(), "*.tidal.com".to_owned()],
            account_optional: false,
        }
    }

    fn handle_request(
        &self,
        ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let p = &req.params;
        let api = Api {
            client: &self.client,
            tokens: &self.tokens,
            acct: req.account.as_ref(),
            sink: ctx,
            art: Art {
                base: &self.client.cfg.art_base,
            },
        };
        let value = match req.op.as_str() {
            "account.begin_link" => auth::begin_link(&self.client)?,
            "account.complete_link" => auth::complete_link(&self.client, p)?,
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or("");
                let url = art_url(&self.client.cfg.art_base, key)
                    .ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                json!({ "url": url, "expires_at_ms": null })
            }
            "search" => search(&api, p)?,
            "fetch" => fetch(&api, p)?,
            "collections" => collections(&api, p)?,
            "collection_items" => collection_items(&api, p)?,
            "album" => discovery::album(&api, p)?,
            "artist" => discovery::artist(&api, p)?,
            "related" => discovery::related(&api, p)?,
            "station" => station::station(&api, p)?,
            "mixes" => mixes::mixes(&api)?,
            "lyrics" => discovery::lyrics(&api, p)?,
            "library.write" => library_write(&api, p)?,
            "locate" => self.streamer.locate(&api, p)?,
            "read" => return self.streamer.read(&api, p),
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        };
        Ok(ResponseOutcome::json(value))
    }
}
