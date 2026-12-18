//! `ProviderHandler` for Spotify: OAuth PKCE linking, Web API catalog and
//! library, librespot-backed `locate` / `read`, `art.url`.

use crate::api::{Authed, auth_required};
use crate::audio::AudioSource;
use crate::audio::http_source::HttpSource;
use crate::catalog::{BatchSupport, fetch, search};
use crate::client::{Config, WebClient};
use crate::discovery::{album, artist};
use crate::library::{collection_items, collections};
use crate::model::{Me, art_url};
use crate::pkce::PendingLinks;
use crate::stream::Streamer;
use crate::token::{Credential, TokenManager};
use crate::typed::FollowCursors;
use crate::wire::PROVIDER_ID;
use crate::write::library_write;
use serde_json::{Value, json};
use std::io::Write;
use timbre_provider_sdk::{
    AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello, ProviderHandler,
    Request, RequestCtx, ResponseOutcome,
};

pub(crate) const SCOPES: &str = "streaming user-read-private user-read-email user-library-read \
playlist-read-private playlist-read-collaborative user-follow-read user-library-modify \
user-follow-modify playlist-modify-public playlist-modify-private";

pub(crate) struct SpotifyProvider {
    web: WebClient,
    tokens: TokenManager,
    links: PendingLinks,
    batch: BatchSupport,
    streamer: Streamer,
    follow: FollowCursors,
}

fn audio_source(cfg: &Config, web: &WebClient) -> Result<Box<dyn AudioSource>, String> {
    if let Some(base) = cfg.audio_base.clone() {
        return Ok(Box::new(HttpSource::new(web.media_agent().clone(), base)));
    }
    #[cfg(feature = "librespot")]
    {
        let client_id = cfg.client_id.clone().unwrap_or_default();
        Ok(Box::new(
            crate::audio::librespot_source::LibrespotSource::new(
                client_id,
                cfg.proxy_url.as_deref(),
            )?,
        ))
    }
    #[cfg(not(feature = "librespot"))]
    {
        Err("built without librespot; use mock-endpoints and TIMBRE_SPOTIFY_AUDIO_BASE".to_owned())
    }
}

impl SpotifyProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let web = WebClient::new(Config::from_env())?;
        let source = audio_source(&web.cfg, &web)?;
        Ok(Self {
            web,
            tokens: TokenManager::default(),
            links: PendingLinks::default(),
            batch: BatchSupport::default(),
            streamer: Streamer::new(source),
            follow: FollowCursors::default(),
        })
    }

    fn begin_link(&self, params: &Value) -> Result<Value, PluginError> {
        let client_id = self.web.cfg.require_client_id()?;
        let redirect = params
            .get("redirect_uri")
            .and_then(Value::as_str)
            .filter(|u| crate::callback::is_login_redirect(u))
            .unwrap_or(crate::callback::DEFAULT_REDIRECT_URI);
        let (state, challenge) = self.links.begin(redirect)?;
        let mut url = url::Url::parse(&format!("{}/authorize", self.web.cfg.accounts_base))
            .map_err(|_| PluginError::internal("bad accounts base"))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("scope", SCOPES)
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        Ok(json!({ "kind": "oauth_url", "url": url.as_str(), "state": state }))
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let secret = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing authorization code"))?;
        let pasted = crate::callback::Pasted::parse(secret)?;
        let state = params
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or(pasted.state.as_deref())
            .ok_or_else(|| PluginError::invalid_request("missing OAuth state"))?;
        let (verifier, redirect) = self.links.take(state)?;
        let client_id = self.web.cfg.require_client_id()?;
        let grant = self
            .web
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", &pasted.code),
                ("redirect_uri", &redirect),
                ("client_id", client_id),
                ("code_verifier", &verifier),
            ])
            .map_err(|e| link_log("token exchange", e))?;
        let cred = Credential::from_grant(grant, None)?;
        // The shared librespot client id is often rate limited on the Web
        // API; the token is valid, so take the user id from the AP login.
        let (id, display) = match self.web.get_json::<Me>("/me", &[], &cred.access_token) {
            Ok(me) => {
                let display = me.display_name.filter(|d| !d.is_empty());
                (me.id.clone(), display.unwrap_or(me.id))
            }
            Err(e) if e.status == 429 || e.status >= 500 => {
                link_log("GET /v1/me", e);
                let id = self
                    .streamer
                    .source
                    .user_id(&cred.access_token)
                    .map_err(|e| link_log("AP username", e))?;
                (id.clone(), id)
            }
            Err(e) => return Err(link_log("GET /v1/me", e)),
        };
        Ok(json!({
            "account_id": format!("sp-{id}"),
            "display": display,
            "generation": 1,
            "credential": cred.encode()?
        }))
    }
}

/// The host reports link failures without saying which upstream call broke.
fn link_log(step: &str, e: PluginError) -> PluginError {
    let _ = writeln!(
        std::io::stderr(),
        "link: {step} failed: {}: {} (HTTP {})",
        e.code,
        e.message,
        e.status
    );
    e
}

impl ProviderHandler for SpotifyProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "Spotify".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::OAuthPkce,
            deliveries: vec![Delivery::Bytes],
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::Locate,
                Capability::Read,
                Capability::Album,
                Capability::Artist,
                Capability::Related,
                Capability::Station,
                Capability::TypedCollections,
                Capability::LibraryWrite,
                Capability::Mixes,
            ],
            fetch_hosts: vec![
                "i.scdn.co".to_owned(),
                "mosaic.scdn.co".to_owned(),
                "image-cdn-ak.spotifycdn.com".to_owned(),
                "image-cdn-fa.spotifycdn.com".to_owned(),
            ],
            account_optional: false,
        }
    }

    fn handle_request(
        &self,
        ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let p = &req.params;
        match req.op.as_str() {
            "account.begin_link" => return self.begin_link(p).map(ResponseOutcome::json),
            "account.complete_link" => return self.complete_link(p).map(ResponseOutcome::json),
            "mixes" if req.account.as_ref().is_none_or(|a| a.credential.is_empty()) => {
                return Ok(ResponseOutcome::json(
                    timbre_provider_sdk::mixes::mixes_response(&[]),
                ));
            }
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or_default();
                let url =
                    art_url(key).ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                return Ok(ResponseOutcome::json(
                    json!({ "url": url, "expires_at_ms": null }),
                ));
            }
            "search" | "fetch" | "collections" | "collection_items" | "locate" | "read"
            | "album" | "artist" | "related" | "station" | "mixes" | "library.write" => {}
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        }
        let acct = req
            .account
            .as_ref()
            .filter(|a| !a.credential.is_empty())
            .ok_or_else(auth_required)?;
        let api = Authed {
            web: &self.web,
            tokens: &self.tokens,
            acct,
            sink: ctx,
        };
        let json = match req.op.as_str() {
            "search" => search(&api, p),
            "fetch" => fetch(&api, &self.batch, self.streamer.source.as_ref(), p),
            "collections" => match p.get("collection_kind").and_then(Value::as_str) {
                Some(kind) => crate::typed::collections(&api, &self.follow, kind, p),
                None => collections(&api, p),
            },
            "album" => album(&api, p),
            "artist" => artist(&api, p),
            "related" => crate::station::related(&api, self.streamer.source.as_ref(), p),
            "station" => crate::station::station(&api, self.streamer.source.as_ref(), p),
            "mixes" => crate::mixes::mixes(&api),
            "library.write" => library_write(&api, p),
            "collection_items" => collection_items(&api, self.streamer.source.as_ref(), p),
            "locate" => self.streamer.locate(&api, p),
            _ => return self.streamer.read(&api, p),
        };
        json.map(ResponseOutcome::json)
    }
}
