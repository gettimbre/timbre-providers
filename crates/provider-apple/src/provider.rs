//! `ProviderHandler` for Apple Music: public catalog, personal library via
//! optional `media-user-token`, TTML synced lyrics, and honest `FairPlay` DRM
//! refusal on `locate` (zero DRM bypass) so Timbre's Smart Source Resolver
//! seamlessly plays matching recordings from another source.

use crate::catalog::{Api, fetch, search};
use crate::client::{AppleClient, Config, parse_user_token};
use crate::codes;
use crate::model::{Native, PROVIDER_ID, art_url, target};
use crate::{discovery, library, mixes, station};
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthKind, Capability, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler, Request,
    RequestCtx, ResponseOutcome,
};

pub(crate) struct AppleProvider {
    client: AppleClient,
}

impl AppleProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let cfg = Config::from_env();
        Ok(Self {
            client: AppleClient::new(cfg)?,
        })
    }

    fn locate(params: &Value) -> Result<Value, PluginError> {
        match target(params, None)? {
            Native::Track(_) | Native::LibraryTrack(_) => Err(PluginError::new(
                codes::UNAVAILABLE_DRM,
                "Apple Music audio is protected by FairPlay DRM and is not decrypted by this plugin",
                false,
            )
            .with_status(409)),
            _ => Err(PluginError::invalid_request("locate op needs a track id")),
        }
    }
}

impl ProviderHandler for AppleProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "Apple Music".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::TokenPaste,
            // No direct audio delivery: playback resolves via Timbre's Smart
            // Source Resolver using ISRC and track metadata, with zero DRM bypass.
            deliveries: Vec::new(),
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::TypedCollections,
                Capability::Locate,
                Capability::Lyrics,
                Capability::Album,
                Capability::Artist,
                Capability::Related,
                Capability::Station,
                Capability::Mixes,
            ],
            fetch_hosts: vec![
                "*.mzstatic.com".to_owned(),
                "is1-ssl.mzstatic.com".to_owned(),
                "music.apple.com".to_owned(),
            ],
            account_optional: true,
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
        }
    }

    fn handle_request(
        &self,
        _ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let p = &req.params;
        let normalized_token = req
            .account
            .as_ref()
            .map(|a| a.credential.trim())
            .filter(|s| !s.is_empty())
            .map(|raw| parse_user_token(raw).unwrap_or_else(|| raw.to_owned()));
        let user_token = normalized_token.as_deref();
        let account_id = req.account.as_ref().map(|a| a.id.as_str());
        let api = Api::new(&self.client, account_id, user_token);

        let value = match req.op.as_str() {
            "account.begin_link" => library::begin_link(),
            "account.complete_link" => library::complete_link(&self.client, p)?,
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or("");
                let url = art_url(self.client.art_base(), key)
                    .ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                json!({ "url": url, "expires_at_ms": null })
            }
            "search" => search(&api, p)?,
            "fetch" => fetch(&api, p)?,
            "collections" => library::collections(&api, p)?,
            "collection_items" => library::collection_items(&api, p)?,
            "album" => discovery::album(&api, p)?,
            "artist" => discovery::artist(&api, p)?,
            "related" => discovery::related(&api, p)?,
            "station" => station::station(&api, p)?,
            "mixes" => mixes::mixes(&api)?,
            "lyrics" => discovery::lyrics(&api, p)?,
            "locate" => Self::locate(p)?,
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        };
        Ok(ResponseOutcome::json(value))
    }
}
