//! Per-request authenticated view of the Web API: resolves the access token
//! through [`TokenManager`] and retries once with a forced refresh on `401`.

use crate::client::{Method, TokenResponse, WebClient};
use crate::token::{CredentialSink, Refresher, TokenManager};
use serde::de::DeserializeOwned;
use timbre_provider_sdk::{AccountContext, PluginError};

impl Refresher for WebClient {
    fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, PluginError> {
        let client_id = self.cfg.require_client_id()?;
        self.token_request(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ])
    }
}

pub(crate) fn auth_required() -> PluginError {
    PluginError::new(
        "auth.required",
        "link a Spotify account (your own app client id + OAuth PKCE) first",
        false,
    )
    .with_status(401)
}

pub(crate) struct Authed<'a> {
    pub(crate) web: &'a WebClient,
    pub(crate) tokens: &'a TokenManager,
    pub(crate) acct: &'a AccountContext,
    pub(crate) sink: &'a dyn CredentialSink,
}

impl Authed<'_> {
    pub(crate) fn token(&self, force: bool) -> Result<String, PluginError> {
        self.tokens
            .access_token(self.acct, self.web, self.sink, force)
    }

    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, PluginError> {
        let token = self.token(false)?;
        match self.web.get_json(path, query, &token) {
            Err(e) if e.status == 401 => {
                let token = self.token(true)?;
                self.web.get_json(path, query, &token)
            }
            other => other,
        }
    }

    pub(crate) fn write(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<(), PluginError> {
        let token = self.token(false)?;
        match self.web.write(method, path, query, body, &token) {
            Err(e) if e.status == 401 => {
                let token = self.token(true)?;
                self.web.write(method, path, query, body, &token)
            }
            other => other,
        }
    }
}

pub(crate) fn page_args(params: &serde_json::Value, default_limit: u64, max: u64) -> (u64, u64) {
    let limit = params
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(default_limit)
        .clamp(1, max);
    let offset = params
        .get("offset")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    (offset, limit)
}
