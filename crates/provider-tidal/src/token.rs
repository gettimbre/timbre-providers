//! Credential blob, transparent access-token refresh, and `CredentialsUpdated`
//! publication honouring the host's CAS answer.

use crate::client::{TidalClient, TokenResponse};
use crate::codes;
use crate::model::id_of;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{AccountContext, PluginError, RequestCtx};

const REFRESH_SKEW_MS: u64 = 60_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Credential {
    pub(crate) access: String,
    pub(crate) refresh: String,
    pub(crate) expires_at_ms: u64,
    pub(crate) user_id: String,
    #[serde(default)]
    pub(crate) country: Option<String>,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("access", &"[REDACTED]")
            .field("refresh", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("user_id", &self.user_id)
            .field("country", &self.country)
            .finish()
    }
}

fn user_of(grant: &TokenResponse) -> (Option<String>, Option<String>) {
    let user = grant.user.as_ref().unwrap_or(&Value::Null);
    let id = grant
        .user_id
        .as_ref()
        .and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .or_else(|| {
            user.get("userId")
                .map(|v| v.to_string().trim_matches('"').to_owned())
        })
        .or_else(|| id_of(user));
    let country = user
        .get("countryCode")
        .and_then(Value::as_str)
        .filter(|c| c.len() == 2)
        .map(str::to_ascii_uppercase);
    (id.filter(|s| !s.is_empty() && s != "null"), country)
}

impl Credential {
    /// `prev` carries the refresh token, user and country across a refresh grant.
    pub(crate) fn from_grant(
        grant: &TokenResponse,
        prev: Option<&Self>,
    ) -> Result<Self, PluginError> {
        let refresh = grant
            .refresh_token
            .clone()
            .or_else(|| prev.map(|p| p.refresh.clone()))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_NO_REFRESH_TOKEN,
                    "grant had no refresh token",
                    false,
                )
                .with_status(502)
            })?;
        let (uid, country) = user_of(grant);
        let user_id = uid
            .or_else(|| prev.map(|p| p.user_id.clone()))
            .unwrap_or_default();
        Ok(Self {
            access: grant.access_token.clone(),
            refresh,
            expires_at_ms: now_ms()
                .saturating_add(grant.expires_in.unwrap_or(3_600).saturating_mul(1_000)),
            user_id,
            country: country.or_else(|| prev.and_then(|p| p.country.clone())),
        })
    }

    pub(crate) fn parse(blob: &str) -> Result<Self, PluginError> {
        serde_json::from_str(blob).map_err(|_| {
            PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "stored TIDAL credential is unreadable",
                false,
            )
            .with_status(401)
        })
    }

    pub(crate) fn encode(&self) -> Result<String, PluginError> {
        serde_json::to_string(self).map_err(|e| PluginError::internal(e.to_string()))
    }

    fn fresh(&self, now: u64) -> bool {
        self.expires_at_ms > now.saturating_add(REFRESH_SKEW_MS)
    }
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

pub(crate) trait Refresher {
    fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, PluginError>;
}

fn grant_error(status: u16, body: &Value) -> PluginError {
    let code = body.get("error").and_then(Value::as_str).unwrap_or("");
    match (status, code) {
        (400 | 401, "invalid_grant" | "invalid_client" | "unauthorized_client" | "") => {
            PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "TIDAL refused the refresh token; link the account again",
                false,
            )
            .with_status(401)
        }
        (s, _) => crate::client::status_error(s, None),
    }
}

impl Refresher for TidalClient {
    fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, PluginError> {
        let (status, body) = self.auth_post(
            "token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("scope", crate::client::SCOPE),
            ],
        )?;
        if !(200..300).contains(&status) {
            return Err(grant_error(status, &body));
        }
        serde_json::from_value(body).map_err(|_| {
            PluginError::new(codes::UPSTREAM_DECODE, "TIDAL token reply unreadable", true)
                .with_status(502)
        })
    }
}

type Cache = HashMap<String, (u64, Credential)>;

#[derive(Default)]
pub(crate) struct TokenManager {
    cache: Mutex<Cache>,
    refresh_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl TokenManager {
    /// Current credential for `acct`, refreshing near expiry or when `force`.
    pub(crate) fn credential(
        &self,
        acct: &AccountContext,
        refresher: &dyn Refresher,
        sink: &dyn CredentialSink,
        force: bool,
    ) -> Result<Credential, PluginError> {
        let (generation, cred) = self.current(acct)?;
        if !force && cred.fresh(now_ms()) {
            return Ok(cred);
        }
        let lock = self.refresh_lock(&acct.id);
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (generation_now, cred_now) = self.current(acct)?;
        if generation_now > generation && cred_now.fresh(now_ms()) {
            return Ok(cred_now);
        }
        let grant = refresher.refresh(&cred_now.refresh)?;
        let next = Credential::from_grant(&grant, Some(&cred_now))?;
        let next_gen = generation_now.saturating_add(1);
        let accepted = sink.publish(&acct.id, next_gen, next.encode()?)?;
        let mut cache = self.lock();
        if accepted {
            let now = now_ms();
            crate::capped::insert(
                &mut cache,
                acct.id.clone(),
                (next_gen, next.clone()),
                crate::capped::CAP,
                |(_, c)| c.expires_at_ms <= now,
                |(_, c)| c.expires_at_ms,
            );
        } else {
            // The host holds a newer generation; the next request carries it.
            cache.remove(&acct.id);
        }
        Ok(next)
    }

    /// One refresh at a time per account; other accounts never wait on it.
    fn refresh_lock(&self, account: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .refresh_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if locks.len() >= crate::capped::CAP && !locks.contains_key(account) {
            locks.retain(|_, l| Arc::strong_count(l) > 1);
        }
        Arc::clone(locks.entry(account.to_owned()).or_default())
    }

    fn current(&self, acct: &AccountContext) -> Result<(u64, Credential), PluginError> {
        if let Some((generation, cred)) = self.lock().get(&acct.id)
            && *generation >= acct.version
        {
            return Ok((*generation, cred.clone()));
        }
        Ok((acct.version, Credential::parse(&acct.credential)?))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    struct FakeRefresher(Cell<u32>);
    impl Refresher for FakeRefresher {
        fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, PluginError> {
            self.0.set(self.0.get() + 1);
            if refresh_token == "revoked" {
                return Err(grant_error(400, &json!({ "error": "invalid_grant" })));
            }
            Ok(TokenResponse {
                access_token: format!("at-{}", self.0.get()),
                refresh_token: None,
                expires_in: Some(3_600),
                user_id: None,
                user: None,
            })
        }
    }

    struct FakeSink {
        accept: bool,
        seen: RefCell<Vec<(String, u64, String)>>,
    }
    impl CredentialSink for FakeSink {
        fn publish(
            &self,
            account: &str,
            generation: u64,
            cred: String,
        ) -> Result<bool, PluginError> {
            self.seen
                .borrow_mut()
                .push((account.to_owned(), generation, cred));
            Ok(self.accept)
        }
    }

    fn sink(accept: bool) -> FakeSink {
        FakeSink {
            accept,
            seen: RefCell::default(),
        }
    }

    fn acct(
        expires_at_ms: u64,
        refresh: &str,
        version: u64,
    ) -> Result<AccountContext, PluginError> {
        let cred = Credential {
            access: "at-0".into(),
            refresh: refresh.into(),
            expires_at_ms,
            user_id: "77".into(),
            country: Some("NO".into()),
        };
        Ok(AccountContext {
            id: "tidal-77".into(),
            version,
            credential: cred.encode()?,
        })
    }

    #[test]
    fn grant_parsing_keeps_user_and_country() -> Result<(), PluginError> {
        let grant: TokenResponse = serde_json::from_value(json!({
            "access_token": "a", "refresh_token": "r", "expires_in": 60,
            "user": { "userId": 99, "countryCode": "se" }
        }))
        .map_err(|e| PluginError::internal(e.to_string()))?;
        let c = Credential::from_grant(&grant, None)?;
        assert_eq!(
            (c.user_id.as_str(), c.country.as_deref()),
            ("99", Some("SE"))
        );
        assert!(Credential::parse("not json").is_err());
        let shown = format!("{c:?} {grant:?}");
        assert!(shown.contains("[REDACTED]") && shown.contains("99"));
        assert!(!shown.contains("\"a\"") && !shown.contains("\"r\""));
        Ok(())
    }

    #[test]
    fn fresh_token_is_used_without_refresh() -> Result<(), PluginError> {
        let (r, s) = (FakeRefresher(Cell::new(0)), sink(true));
        let c = TokenManager::default().credential(
            &acct(now_ms() + 3_600_000, "rt", 3)?,
            &r,
            &s,
            false,
        )?;
        assert_eq!((c.access.as_str(), r.0.get()), ("at-0", 0));
        assert!(s.seen.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn expired_token_rotates_and_publishes_next_generation() -> Result<(), PluginError> {
        let (r, s) = (FakeRefresher(Cell::new(0)), sink(true));
        let tm = TokenManager::default();
        let a = acct(1, "rt", 3)?;
        assert_eq!(tm.credential(&a, &r, &s, false)?.access, "at-1");
        let seen = s.seen.borrow();
        let (account, generation, blob) = seen
            .first()
            .ok_or_else(|| PluginError::internal("no publish"))?;
        assert_eq!((account.as_str(), *generation), ("tidal-77", 4));
        let rotated = Credential::parse(blob)?;
        assert_eq!(
            (
                rotated.refresh.as_str(),
                rotated.user_id.as_str(),
                rotated.country.as_deref()
            ),
            ("rt", "77", Some("NO"))
        );
        drop(seen);
        assert_eq!(tm.credential(&a, &r, &s, false)?.access, "at-1");
        assert_eq!(r.0.get(), 1);
        Ok(())
    }

    #[test]
    fn refreshed_credentials_stay_capped() -> Result<(), PluginError> {
        let (r, s) = (FakeRefresher(Cell::new(0)), sink(true));
        let tm = TokenManager::default();
        for i in 0..crate::capped::CAP + 20 {
            let a = AccountContext {
                id: format!("tidal-{i}"),
                ..acct(1, "rt", 1)?
            };
            tm.credential(&a, &r, &s, false)?;
        }
        assert_eq!(tm.lock().len(), crate::capped::CAP);
        Ok(())
    }

    #[test]
    fn refresh_of_one_account_does_not_block_another() -> Result<(), PluginError> {
        let (r, s) = (FakeRefresher(Cell::new(0)), sink(true));
        let tm = TokenManager::default();
        let held = tm.refresh_lock("tidal-other");
        let _busy = held.lock().map_err(|_| PluginError::internal("poisoned"))?;
        assert!(tm.refresh_lock("tidal-other").try_lock().is_err());
        assert_eq!(
            tm.credential(&acct(1, "rt", 1)?, &r, &s, false)?.access,
            "at-1"
        );
        Ok(())
    }

    #[test]
    fn rejected_cas_drops_cache_and_revoked_maps_to_401() -> Result<(), PluginError> {
        let (r, s) = (FakeRefresher(Cell::new(0)), sink(false));
        let tm = TokenManager::default();
        let a = acct(now_ms() + 3_600_000, "rt", 7)?;
        assert_eq!(tm.credential(&a, &r, &s, true)?.access, "at-1");
        assert_eq!(s.seen.borrow().first().map(|x| x.1), Some(8));
        assert_eq!(tm.credential(&a, &r, &s, false)?.access, "at-0");
        let err = TokenManager::default().credential(&acct(1, "revoked", 1)?, &r, &s, false);
        assert_eq!(err.err().map(|e| e.status), Some(401));
        Ok(())
    }
}
