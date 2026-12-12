//! Optional app-only token (`client_credentials`) for public catalog reads:
//! with a Developer Dashboard id and secret, search and catalog pages get
//! their own rate limit instead of the shared librespot client id's.

use crate::client::{Config, TokenResponse, WebClient};
use crate::codes;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const EARLY_REFRESH: Duration = Duration::from_mins(1);
pub(crate) const AUTH_FAILED: &str = codes::UPSTREAM_CATALOG_AUTH;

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
        if !force
            && let Some((token, until)) = self.lock().as_ref()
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
        if !(200..300).contains(&status) {
            return Err(failed(&describe(status, &body)));
        }
        let grant: TokenResponse = serde_json::from_str(&body)
            .map_err(|e| failed(&format!("HTTP {status}: unreadable grant: {e}")))?;
        let ttl = Duration::from_secs(grant.expires_in.unwrap_or(3600));
        let until = Instant::now() + ttl.saturating_sub(EARLY_REFRESH);
        *self.lock() = Some((grant.access_token.clone(), until));
        Ok(grant.access_token)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(String, Instant)>> {
        self.cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Spotify's own `error` / `error_description`; the body never echoes the
/// secret.
fn describe(status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct OauthError {
        error: Option<String>,
        error_description: Option<String>,
    }
    match serde_json::from_str::<OauthError>(body) {
        Ok(e) => {
            let what = e.error.unwrap_or_else(|| "-".into());
            let why: String = e
                .error_description
                .unwrap_or_else(|| "-".into())
                .chars()
                .take(200)
                .collect();
            format!("HTTP {status}: {what}: {why}")
        }
        Err(_) => format!("HTTP {status}: non-JSON body ({} bytes)", body.len()),
    }
}

fn failed(detail: &str) -> PluginError {
    let _ = writeln!(
        std::io::stderr(),
        "catalog client credentials refused: {detail}"
    );
    PluginError::new(AUTH_FAILED, "catalog client credentials refused", true).with_status(502)
}

#[cfg(test)]
mod tests {
    use super::describe;

    #[test]
    fn spotify_oauth_errors_are_spelled_out() {
        assert_eq!(
            describe(
                400,
                r#"{"error":"invalid_client","error_description":"Invalid client secret"}"#
            ),
            "HTTP 400: invalid_client: Invalid client secret"
        );
        assert_eq!(describe(400, "<html>"), "HTTP 400: non-JSON body (6 bytes)");
    }
}
