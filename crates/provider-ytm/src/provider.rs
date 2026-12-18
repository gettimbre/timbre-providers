//! `ProviderHandler` for `YouTube` Music: dispatch, BYOC cookie linking via
//! `account/account_menu`, `art.url`.

use crate::auth::Session;
use crate::catalog::{Api, fetch, search};
use crate::client::{Config, WebClient, logged_in};
use crate::codes;
use crate::library::{LibraryCache, collection_items, collections};
use crate::model::{PROVIDER_ID, art_url};
use crate::pager::Pager;
use crate::parse::text;
use crate::stream::Streamer;
use crate::ytdlp::YtDlp;
use crate::{discovery, mixes, station};
use serde_json::{Value, json};
use timbre_provider_sdk::{
    AccountContext, AuthKind, Capability, Delivery, PROTOCOL_VERSION, PluginError, PluginHello,
    ProviderHandler, Request, RequestCtx, ResponseOutcome,
};

pub(crate) struct YtmProvider {
    web: WebClient,
    streamer: Streamer,
    pager: Pager,
    library: LibraryCache,
}

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|c| find(c, key))),
        Value::Array(a) => a.iter().find_map(|c| find(c, key)),
        _ => None,
    }
}

impl YtmProvider {
    pub(crate) fn from_env() -> Result<Self, String> {
        let cfg = Config::from_env();
        let proxied = match std::env::var("TIMBRE_YTM_DELIVERY")
            .as_deref()
            .map(str::trim)
        {
            Ok("proxied") => true,
            Ok("http") => false,
            _ => cfg.proxy.is_some(),
        };
        let ytdlp = YtDlp::from_env(cfg.proxy.clone(), cfg.po_token.clone(), &cfg.origin);
        Ok(Self {
            streamer: Streamer::new(proxied, ytdlp),
            web: WebClient::new(cfg)?,
            pager: Pager::default(),
            library: LibraryCache::default(),
        })
    }

    fn api(&self, req: &Request) -> Result<Api<'_>, PluginError> {
        let session = match req.account.as_ref().map(|a| a.credential.trim()) {
            Some(c) if !c.is_empty() => Some(Session::parse(c).map_err(|_| {
                PluginError::new(
                    codes::AUTH_UNAUTHORIZED,
                    "stored YouTube Music cookies are unusable; re-link",
                    false,
                )
                .with_status(401)
            })?),
            _ => None,
        };
        Ok(Api {
            web: &self.web,
            session,
            account: req.account.as_ref().map(|a| a.id.clone()),
        })
    }

    /// Runs `op` and hands rotated cookies back to the vault whatever the
    /// outcome, so the next request starts from the jar Google expects.
    fn with_api(
        &self,
        sink: &dyn CredentialSink,
        req: &Request,
        op: impl FnOnce(&Api<'_>) -> Result<Value, PluginError>,
    ) -> Result<Value, PluginError> {
        let api = self.api(req)?;
        let out = op(&api);
        if let (Some(account), Some(session)) = (req.account.as_ref(), api.session.as_ref()) {
            persist_rotation(sink, account, session);
        }
        out
    }

    fn complete_link(&self, params: &Value) -> Result<Value, PluginError> {
        let raw = params
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("paste the Cookie header"))?;
        let session = Session::parse(raw)?;
        let api = Api {
            web: &self.web,
            session: Some(session.clone()),
            account: None,
        };
        let menu = api.post("account/account_menu", None, json!({}))?;
        let header = find(&menu, "activeAccountHeaderRenderer");
        if header.is_none() || logged_in(&menu) == Some(false) {
            return Err(PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "YouTube Music did not accept these cookies as a signed-in session",
                false,
            )
            .with_status(401));
        }
        let name = text(header.and_then(|h| h.get("accountName")));
        let handle = text(header.and_then(|h| h.get("channelHandle")));
        let slug: String = handle
            .trim_start_matches('@')
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        let account_id = if slug.is_empty() {
            format!("ytm-{}", session.fingerprint())
        } else {
            format!("ytm-{slug}")
        };
        let display = [name, handle, account_id.clone()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        Ok(json!({
            "account_id": account_id,
            "display": display,
            "generation": 1,
            "credential": session.cookie()
        }))
    }
}

fn account_id(req: &Request) -> &str {
    req.account.as_ref().map_or("", |a| a.id.as_str())
}

pub(crate) trait CredentialSink {
    fn publish(
        &self,
        account: &str,
        generation: u64,
        credential: String,
    ) -> Result<bool, PluginError>;
}

impl CredentialSink for RequestCtx {
    fn publish(
        &self,
        account: &str,
        generation: u64,
        credential: String,
    ) -> Result<bool, PluginError> {
        self.emit_credentials_updated(account, generation, credential)
    }
}

/// A lost CAS race or a failed ack only costs this rotation; the host still
/// holds a session that worked a moment ago.
fn persist_rotation(sink: &dyn CredentialSink, account: &AccountContext, session: &Session) {
    if let Some(cookie) = session.rotated()
        && cookie != account.credential.trim()
    {
        let _ = sink.publish(&account.id, account.version.saturating_add(1), cookie);
    }
}

impl ProviderHandler for YtmProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            config_fields: crate::setup::config_fields(),
            auth_hints: crate::setup::auth_hints(),
            protocol: PROTOCOL_VERSION,
            provider_id: PROVIDER_ID.to_owned(),
            display_name: "YouTube Music".to_owned(),
            plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
            auth_kind: AuthKind::Cookies,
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
                Capability::Mixes,
            ],
            fetch_hosts: vec![
                "*.googlevideo.com".to_owned(),
                "lh3.googleusercontent.com".to_owned(),
                "yt3.googleusercontent.com".to_owned(),
                "yt3.ggpht.com".to_owned(),
                "i.ytimg.com".to_owned(),
            ],
            account_optional: true,
        }
    }

    fn handle_request(
        &self,
        ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        let p = &req.params;
        let value = match req.op.as_str() {
            "account.begin_link" => json!({
                "kind": "token_prompt",
                "instructions": crate::setup::PASTE_STEPS
            }),
            "account.complete_link" => self.complete_link(p)?,
            "art.url" => {
                let key = p.get("art_key").and_then(Value::as_str).unwrap_or("");
                let url =
                    art_url(key).ok_or_else(|| PluginError::invalid_request("invalid art_key"))?;
                json!({ "url": url, "expires_at_ms": null })
            }
            "search" => self.with_api(ctx, &req, |a| search(a, &self.pager, p))?,
            "fetch" => self.with_api(ctx, &req, |a| fetch(a, p))?,
            "collections" => {
                self.with_api(ctx, &req, |a| collections(a, &self.library, &self.pager, p))?
            }
            "lyrics" => self.with_api(ctx, &req, |a| discovery::lyrics(a, p))?,
            "album" => self.with_api(ctx, &req, |a| discovery::album(a, p))?,
            "artist" => self.with_api(ctx, &req, |a| discovery::artist(a, p))?,
            "related" => self.with_api(ctx, &req, |a| discovery::related(a, p))?,
            "station" => self.with_api(ctx, &req, |a| station::station(a, p))?,
            "mixes" => self.with_api(ctx, &req, mixes::mixes)?,
            "collection_items" => {
                self.with_api(ctx, &req, |a| collection_items(a, &self.pager, p))?
            }
            "locate" => self.streamer.locate(&self.web, account_id(&req), p)?,
            "read" => return self.streamer.read(&self.web, account_id(&req), p),
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unknown op `{other}`"
                )));
            }
        };
        Ok(ResponseOutcome::json(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Sink(RefCell<Vec<(String, u64, String)>>);

    impl CredentialSink for Sink {
        fn publish(&self, a: &str, g: u64, c: String) -> Result<bool, PluginError> {
            self.0.borrow_mut().push((a.to_owned(), g, c));
            Ok(true)
        }
    }

    fn account(cookie: &str) -> AccountContext {
        AccountContext {
            id: "acct".into(),
            version: 4,
            credential: cookie.into(),
        }
    }

    #[test]
    fn rotated_cookies_are_published_with_next_generation() -> Result<(), PluginError> {
        let acct = account("SIDCC=old; SAPISID=k");
        let session = Session::parse(&acct.credential)?;
        let sink = Sink::default();
        persist_rotation(&sink, &acct, &session);
        assert!(sink.0.borrow().is_empty());
        session.absorb(["SIDCC=new; path=/; domain=.youtube.com"]);
        persist_rotation(&sink, &acct, &session);
        assert_eq!(
            sink.0.borrow().as_slice(),
            [("acct".to_owned(), 5, "SIDCC=new; SAPISID=k".to_owned())]
        );
        Ok(())
    }
}
