//! Optional app-only token (`client_credentials`) for public catalog reads:
//! with a Developer Dashboard id and secret, search and catalog pages get
//! their own rate limit instead of the shared librespot client id's.

use crate::client::{Config, TokenResponse, WebClient, decode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const EARLY_REFRESH: Duration = Duration::from_mins(1);
pub(crate) const AUTH_FAILED: &str = "upstream.catalog_auth";

pub(crate) struct CatalogAuth {
    basic: String,
    cached: Mutex<Option<(String, Instant)>>,
}

impl CatalogAuth {
    pub(crate) fn from_config(cfg: &Config) -> Option<Self> {
        let (id, secret) = (cfg.catalog_id.as_deref()?, cfg.catalog_secret.as_deref()?);
        Some(Self {
            basic: STANDARD.encode(format!("{id}:{secret}")),
            cached: Mutex::new(None),
        })
    }

    pub(crate) fn token(&self, web: &WebClient, force: bool) -> Result<String, PluginError> {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force
            && let Some((token, until)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let url = format!("{}/api/token", web.cfg.accounts_base);
        let mut resp = web
            .agent()
            .post(&url)
            .header("Authorization", &format!("Basic {}", self.basic))
            .send_form([("grant_type", "client_credentials")])
            .map_err(|e| failed(&format!("token request: {e}")))?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        let grant: TokenResponse = decode(status, None, &body)
            .map_err(|e| failed(&format!("HTTP {status}: {}", e.code)))?;
        let ttl = Duration::from_secs(grant.expires_in.unwrap_or(3600));
        let until = Instant::now() + ttl.saturating_sub(EARLY_REFRESH);
        *cached = Some((grant.access_token.clone(), until));
        Ok(grant.access_token)
    }
}

fn failed(detail: &str) -> PluginError {
    PluginError::new(
        AUTH_FAILED,
        format!("catalog client credentials refused: {detail}"),
        true,
    )
    .with_status(502)
}
