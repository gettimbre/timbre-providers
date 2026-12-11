//! OAuth 2.0 PKCE (RFC 7636, S256) verifier/challenge generation and the
//! pending-link table that keeps verifiers in plugin memory between
//! `account.begin_link` and `account.complete_link`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const VERIFIER_LEN: usize = 64;
const UNRESERVED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
const PENDING_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 32;

pub(crate) fn random_token(len: usize) -> Result<String, PluginError> {
    let mut raw = vec![0_u8; len];
    getrandom::fill(&mut raw).map_err(|e| PluginError::internal(format!("rng: {e}")))?;
    Ok(raw
        .iter()
        .map(|b| {
            let idx = usize::from(*b) % UNRESERVED.len();
            char::from(UNRESERVED.get(idx).copied().unwrap_or(b'A'))
        })
        .collect())
}

pub(crate) fn challenge_s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Default)]
pub(crate) struct PendingLinks {
    inner: Mutex<HashMap<String, (Instant, String)>>,
}

impl PendingLinks {
    /// Returns `(state, challenge)` and remembers the verifier under `state`.
    pub(crate) fn begin(&self) -> Result<(String, String), PluginError> {
        let verifier = random_token(VERIFIER_LEN)?;
        let state = random_token(24)?;
        let challenge = challenge_s256(&verifier);
        let mut map = self.lock();
        map.retain(|_, (at, _)| at.elapsed() < PENDING_TTL);
        if map.len() >= MAX_PENDING
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(state.clone(), (Instant::now(), verifier));
        Ok((state, challenge))
    }

    /// One-shot: the verifier is removed whether or not the exchange succeeds.
    pub(crate) fn take(&self, state: &str) -> Result<String, PluginError> {
        match self.lock().remove(state) {
            Some((at, verifier)) if at.elapsed() < PENDING_TTL => Ok(verifier),
            _ => Err(PluginError::new(
                "link.state_unknown",
                "link state expired or unknown; start linking again",
                false,
            )
            .with_status(400)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, String)>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_appendix_b_vector() {
        assert_eq!(
            challenge_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_is_unreserved_and_long_enough() -> Result<(), PluginError> {
        let v = random_token(VERIFIER_LEN)?;
        assert_eq!(v.len(), VERIFIER_LEN);
        assert!(v.bytes().all(|b| UNRESERVED.contains(&b)));
        assert_ne!(v, random_token(VERIFIER_LEN)?);
        Ok(())
    }

    #[test]
    fn pending_state_is_one_shot() -> Result<(), PluginError> {
        let links = PendingLinks::default();
        let (state, challenge) = links.begin()?;
        let verifier = links.take(&state)?;
        assert_eq!(challenge_s256(&verifier), challenge);
        assert_eq!(
            links.take(&state).err().map(|e| e.code),
            Some("link.state_unknown".to_owned())
        );
        Ok(())
    }
}
