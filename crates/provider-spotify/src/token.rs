//! Credential blob, transparent access-token refresh, and `CredentialsUpdated`
//! publication honouring the host's CAS answer.

use crate::bounded::{MAX_ACCOUNTS, make_room};
use crate::client::TokenResponse;
use crate::codes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{AccountContext, PluginError, RequestCtx};

const REFRESH_SKEW_MS: u64 = 60_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Credential {
    pub(crate) access_token: String,
    pub(crate) refresh_token: String,
    pub(crate) expires_at_ms: u64,
    #[serde(default)]
    pub(crate) scope: Option<String>,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("scope", &self.scope)
            .finish()
    }
}

impl Credential {
    pub(crate) fn from_grant(
        grant: TokenResponse,
        prev_refresh: Option<&str>,
    ) -> Result<Self, PluginError> {
        let refresh_token = grant
            .refresh_token
            .or_else(|| prev_refresh.map(str::to_owned))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_NO_REFRESH_TOKEN,
                    "grant had no refresh token",
                    false,
                )
                .with_status(502)
            })?;
        Ok(Self {
            access_token: grant.access_token,
            refresh_token,
            expires_at_ms: now_ms().saturating_add(grant.expires_in.unwrap_or(3_600) * 1_000),
            scope: grant.scope,
        })
    }

    pub(crate) fn parse(blob: &str) -> Result<Self, PluginError> {
        serde_json::from_str(blob).map_err(|_| {
            PluginError::new(
                codes::AUTH_UNAUTHORIZED,
                "stored Spotify credential is unreadable",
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

/// Where rotated credentials go: the host via `CredentialsUpdated`.
pub(crate) trait CredentialSink: Sync {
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

#[derive(Default)]
pub(crate) struct TokenManager {
    cache: Mutex<HashMap<String, (u64, Credential)>>,
    refresh_locks: Mutex<HashMap<String, RefreshLock>>,
}

/// The lock and when it was last handed out.
type RefreshLock = (Arc<Mutex<()>>, Instant);

impl TokenManager {
    /// Current access token for `acct`, refreshing when near expiry or when
    /// `force` (after an upstream `401`).
    pub(crate) fn access_token(
        &self,
        acct: &AccountContext,
        refresher: &dyn Refresher,
        sink: &dyn CredentialSink,
        force: bool,
    ) -> Result<String, PluginError> {
        let (generation, cred) = self.current(acct)?;
        if !force && cred.fresh(now_ms()) {
            return Ok(cred.access_token);
        }
        let refresh_lock = self.refresh_lock(&acct.id);
        let _guard = refresh_lock.lock().unwrap_or_else(PoisonError::into_inner);
        // Another worker may have refreshed while we waited.
        let (generation_now, cred_now) = self.current(acct)?;
        if generation_now > generation && cred_now.fresh(now_ms()) {
            return Ok(cred_now.access_token);
        }
        let grant = refresher.refresh(&cred_now.refresh_token)?;
        let next = Credential::from_grant(grant, Some(&cred_now.refresh_token))?;
        let next_gen = generation_now.saturating_add(1);
        let accepted = sink.publish(&acct.id, next_gen, next.encode()?)?;
        let mut cache = self.lock();
        if accepted {
            let now = now_ms();
            make_room(
                &mut cache,
                &acct.id,
                MAX_ACCOUNTS,
                |(_, c)| !c.fresh(now),
                |(_, c)| c.expires_at_ms,
            );
            cache.insert(acct.id.clone(), (next_gen, next.clone()));
        } else {
            // The host holds a newer generation; the next request carries it.
            cache.remove(&acct.id);
        }
        Ok(next.access_token)
    }

    /// One refresh at a time per account; other accounts refresh alongside.
    fn refresh_lock(&self, account: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .refresh_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let key = account.to_owned();
        make_room(
            &mut locks,
            &key,
            MAX_ACCOUNTS,
            |(l, _)| Arc::strong_count(l) == 1,
            |(_, at)| *at,
        );
        let (lock, at) = locks
            .entry(key)
            .or_insert_with(|| (Arc::default(), Instant::now()));
        *at = Instant::now();
        Arc::clone(lock)
    }

    fn current(&self, acct: &AccountContext) -> Result<(u64, Credential), PluginError> {
        if let Some((generation, cred)) = self.lock().get(&acct.id)
            && *generation >= acct.version
        {
            return Ok((*generation, cred.clone()));
        }
        Ok((acct.version, Credential::parse(&acct.credential)?))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, Credential)>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    use std::cell::Cell;
    use std::sync::{Mutex, PoisonError};

    struct FakeRefresher(Cell<u32>);
    impl Refresher for FakeRefresher {
        fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, PluginError> {
            self.0.set(self.0.get() + 1);
            if refresh_token == "revoked" {
                return Err(PluginError::new("auth.unauthorized", "x", false).with_status(401));
            }
            Ok(TokenResponse {
                access_token: format!("at-{}", self.0.get()),
                refresh_token: None,
                expires_in: Some(3_600),
                scope: None,
            })
        }
    }

    struct FakeSink {
        accept: bool,
        seen: Mutex<Vec<(String, u64, String)>>,
    }
    impl CredentialSink for FakeSink {
        fn publish(
            &self,
            account: &str,
            generation: u64,
            credential: String,
        ) -> Result<bool, PluginError> {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((account.to_owned(), generation, credential));
            Ok(self.accept)
        }
    }

    fn acct(
        expires_at_ms: u64,
        refresh: &str,
        version: u64,
    ) -> Result<AccountContext, PluginError> {
        let cred = Credential {
            access_token: "at-0".into(),
            refresh_token: refresh.into(),
            expires_at_ms,
            scope: None,
        };
        Ok(AccountContext {
            id: "sp-1".into(),
            version,
            credential: cred.encode()?,
        })
    }

    #[test]
    fn credential_debug_is_redacted() {
        let cred = Credential {
            access_token: "secret-at".into(),
            refresh_token: "secret-rt".into(),
            expires_at_ms: 1,
            scope: None,
        };
        let shown = format!("{cred:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn fresh_token_is_used_without_refresh() -> Result<(), PluginError> {
        let (r, s) = (
            FakeRefresher(Cell::new(0)),
            FakeSink {
                accept: true,
                seen: Mutex::default(),
            },
        );
        let tm = TokenManager::default();
        let tok = tm.access_token(&acct(now_ms() + 3_600_000, "rt", 3)?, &r, &s, false)?;
        assert_eq!((tok.as_str(), r.0.get()), ("at-0", 0));
        assert!(
            s.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn expired_token_rotates_and_publishes_next_generation() -> Result<(), PluginError> {
        let (r, s) = (
            FakeRefresher(Cell::new(0)),
            FakeSink {
                accept: true,
                seen: Mutex::default(),
            },
        );
        let tm = TokenManager::default();
        let a = acct(1, "rt", 3)?;
        assert_eq!(tm.access_token(&a, &r, &s, false)?, "at-1");
        let seen = s.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let (account, generation, blob) = seen
            .first()
            .ok_or_else(|| PluginError::internal("no publish"))?;
        assert_eq!((account.as_str(), *generation), ("sp-1", 4));
        let rotated = Credential::parse(blob)?;
        assert_eq!(
            (
                rotated.access_token.as_str(),
                rotated.refresh_token.as_str()
            ),
            ("at-1", "rt")
        );
        drop(seen);
        // Accepted: the cached generation 4 is reused for the stale host context (v3).
        assert_eq!(tm.access_token(&a, &r, &s, false)?, "at-1");
        assert_eq!(r.0.get(), 1);
        Ok(())
    }

    #[test]
    fn rejected_cas_drops_cache_and_forced_refresh_on_401() -> Result<(), PluginError> {
        let (r, s) = (
            FakeRefresher(Cell::new(0)),
            FakeSink {
                accept: false,
                seen: Mutex::default(),
            },
        );
        let tm = TokenManager::default();
        let a = acct(now_ms() + 3_600_000, "rt", 7)?;
        assert_eq!(tm.access_token(&a, &r, &s, true)?, "at-1");
        assert_eq!(
            s.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .first()
                .map(|x| x.1),
            Some(8)
        );
        // CAS lost -> nothing cached, the host's credential is used again.
        assert_eq!(tm.access_token(&a, &r, &s, false)?, "at-0");
        Ok(())
    }

    #[test]
    fn refresh_of_one_account_does_not_wait_for_another() -> Result<(), PluginError> {
        let (r, s) = (
            FakeRefresher(Cell::new(0)),
            FakeSink {
                accept: true,
                seen: Mutex::default(),
            },
        );
        let tm = TokenManager::default();
        let busy = tm.refresh_lock("sp-other");
        let _held = busy.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(tm.access_token(&acct(1, "rt", 1)?, &r, &s, false)?, "at-1");
        Ok(())
    }

    #[test]
    fn revoked_refresh_token_maps_to_401() -> Result<(), PluginError> {
        let (r, s) = (
            FakeRefresher(Cell::new(0)),
            FakeSink {
                accept: true,
                seen: Mutex::default(),
            },
        );
        let err = TokenManager::default().access_token(&acct(1, "revoked", 1)?, &r, &s, false);
        assert_eq!(err.err().map(|e| e.status), Some(401));
        assert!(Credential::parse("not json").is_err());
        Ok(())
    }
}
