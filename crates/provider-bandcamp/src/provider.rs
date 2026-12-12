//! `ProviderHandler` for Bandcamp: public catalog without login, optional
//! BYOC `identity` cookie for the fan collection, `mp3-128` streaming.

use crate::catalog;
use crate::client::{BcClient, Config};
use crate::library::Library;
use crate::model::{PROVIDER_ID, art_url};
use crate::stream::Streamer;
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

pub(crate) struct BandcampProvider {
    client: BcClient,
    streamer: Streamer,
    library: Library,
}

impl BandcampProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let cfg = Config::from_env();
        let proxied = cfg.proxied;
        Ok(Self {
            client: BcClient::new(cfg)?,
            streamer: Streamer::new(proxied),
            library: Library::default(),
        })
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let raw = params
            .get("secret")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let cookie = raw.strip_prefix("identity=").unwrap_or(raw);
        let ok = !cookie.is_empty()
            && cookie.len() <= 1024
            && cookie.bytes().all(|b| b.is_ascii_graphic() && b != b';');
        if !ok {
            return Err(PluginError::invalid_request(
                "paste the value of the bandcamp.com `identity` cookie",
            ));
        }
        let fan = Library::summary(&self.client, cookie)?;
        let display = fan.name.unwrap_or_else(|| format!("bandcamp-{}", fan.id));
        Ok(json!({
            "account_id": format!("bandcamp-{}", fan.id),
            "display": display,
            "generation": 1,
            "credential": cookie
        }))
    }
}

impl ProviderHandler for BandcampProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: Vec::new(),
            auth_hints: crate::setup::auth_hints(),
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "Bandcamp".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::TokenPaste,
            deliveries: vec![Delivery::Bytes],
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::Locate,
                Capability::Read,
                Capability::Album,
                Capability::Artist,
                Capability::TypedCollections,
            ],
            fetch_hosts: vec![
                "f4.bcbits.com".to_owned(),
                "*.bcbits.com".to_owned(),
                "bandcamp.com".to_owned(),
                "*.bandcamp.com".to_owned(),
            ],
            account_optional: true,
        }
    }

    fn handle_request(
        &self,
        _ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let p = &req.params;
        let c = &self.client;
        let cookie = req
            .account
            .as_ref()
            .map(|a| a.credential.trim())
            .filter(|s| !s.is_empty());
        let account = req.account.as_ref().map_or("", |a| a.id.as_str());
        let value = match req.op.as_str() {
            "account.begin_link" => json!({
                "kind": "token_prompt",
                "instructions": "Optional. Sign in at bandcamp.com and paste the value of its `identity` cookie to list your purchases, wishlist and followed artists. Search and streaming work without it."
            }),
            "account.complete_link" => self.complete_link(p)?,
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or("");
                let url =
                    art_url(key).ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                json!({ "url": url, "expires_at_ms": null })
            }
            "search" => catalog::search(c, p)?,
            "fetch" => catalog::fetch(c, p)?,
            "album" => catalog::album(c, p)?,
            "artist" => catalog::artist(c, p)?,
            "collections" => self.library.collections(c, account, cookie, p)?,
            "collection_items" => self.library.collection_items(c, account, cookie, p)?,
            "locate" => self.streamer.locate(c, p)?,
            "read" => return self.streamer.read(c, p),
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        };
        Ok(ResponseOutcome::json(value))
    }
}
