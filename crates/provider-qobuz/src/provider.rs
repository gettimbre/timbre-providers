//! `ProviderHandler` for Qobuz: BYOC app credentials, `user_auth_token`
//! linking, catalog, discovery, library and Hi-Res streaming ops.

use crate::catalog::{Api, fetch, search};
use crate::client::{Config, QobuzClient};
use crate::codes;
use crate::discovery;
use crate::library::{collection_items, collections, library_write};
use crate::model::{PROVIDER_ID, art_url, id_of, text};
use crate::stream::Streamer;
use crate::wire::Art;
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

pub(crate) struct QobuzProvider {
    client: QobuzClient,
    streamer: Streamer,
    art_base: String,
}

impl QobuzProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let cfg = Config::from_env();
        let proxied = cfg.proxied;
        let art_base = std::env::var("TIMBRE_QOBUZ_ART_BASE")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://static.qobuz.com/images".to_owned());
        Ok(Self {
            client: QobuzClient::new(cfg)?,
            streamer: Streamer::new(proxied),
            art_base,
        })
    }

    fn api<'a>(&'a self, req: &'a Request) -> Api<'a> {
        Api {
            client: &self.client,
            token: req
                .account
                .as_ref()
                .map(|a| a.credential.trim())
                .filter(|s| !s.is_empty()),
            art: Art {
                base: &self.art_base,
            },
        }
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let token = params
            .get("secret")
            .and_then(Value::as_str)
            .map(|s| {
                let s = s.trim();
                s.split_once(':')
                    .filter(|(k, _)| k.trim().eq_ignore_ascii_case("x-user-auth-token"))
                    .map_or(s, |(_, v)| v.trim())
            })
            .filter(|s| !s.is_empty() && s.len() <= 512 && !s.contains(char::is_whitespace))
            .ok_or_else(|| PluginError::invalid_request("paste the Qobuz user_auth_token"))?;
        let resp = self.client.call(
            "user/login",
            &[("user_auth_token", token.to_owned())],
            Some(token),
            true,
        )?;
        let user = resp.get("user").unwrap_or(&resp);
        let id = id_of(user).ok_or_else(|| {
            PluginError::new(codes::UPSTREAM_DECODE, "Qobuz returned no user id", true)
                .with_status(502)
        })?;
        let display = text(user, "/display_name")
            .or_else(|| text(user, "/login"))
            .map_or_else(|| format!("qobuz-{id}"), str::to_owned);
        Ok(json!({
            "account_id": format!("qobuz-{id}"),
            "display": display,
            "generation": 1,
            "credential": token
        }))
    }
}

impl ProviderHandler for QobuzProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "Qobuz".to_owned(),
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
                Capability::LibraryWrite,
            ],
            fetch_hosts: vec![
                "static.qobuz.com".to_owned(),
                "*.qobuz.com".to_owned(),
                "streaming-qobuz-std.akamaized.net".to_owned(),
                "streaming-qobuz-sec.akamaized.net".to_owned(),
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
        let api = self.api(&req);
        let account = req.account.as_ref().map_or("", |a| a.id.as_str());
        let value = match req.op.as_str() {
            "account.begin_link" => json!({
                "kind": "token_prompt",
                "instructions": "Paste your Qobuz user_auth_token. The server needs its own Qobuz app id (TIMBRE_QOBUZ_APP_ID) and, for streaming, its app secret (TIMBRE_QOBUZ_APP_SECRET)."
            }),
            "account.complete_link" => self.complete_link(p)?,
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or("");
                let url = art_url(&self.art_base, key)
                    .ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                json!({ "url": url, "expires_at_ms": null })
            }
            "search" => search(&api, p)?,
            "fetch" => fetch(&api, p)?,
            "collections" => collections(&api, p)?,
            "collection_items" => collection_items(&api, p)?,
            "album" => discovery::album(&api, p)?,
            "artist" => discovery::artist(&api, p)?,
            "library.write" => library_write(&api, p)?,
            "locate" => self.streamer.locate(&self.client, account, api.token, p)?,
            "read" => return self.streamer.read(&self.client, account, api.token, p),
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        };
        Ok(ResponseOutcome::json(value))
    }
}
