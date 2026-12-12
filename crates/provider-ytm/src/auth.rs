//! BYOC browser session: the user's own `Cookie` header from
//! `music.youtube.com`, signed per request with `SAPISIDHASH`.
//!
//! Google rotates the session cookies (`SIDCC`, `__Secure-1PSIDCC`,
//! `__Secure-3PSIDCC`, `__Secure-*PSIDTS`) through `Set-Cookie`; a jar that
//! keeps sending the pasted values falls out of sync and gets signed out.

use sha1::{Digest, Sha1};
use std::fmt::Write as _;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::PluginError;

pub(crate) struct Session {
    jar: Mutex<Jar>,
}

#[derive(Clone)]
struct Jar {
    pairs: Vec<(String, String)>,
    sapisid: String,
    rotated: bool,
}

impl Jar {
    fn header(&self) -> String {
        self.pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn valid_pair(k: &str, v: &str) -> bool {
    !k.is_empty() && !k.contains(['\r', '\n', ';', ' ', '=']) && !v.contains(['\r', '\n', ';'])
}

fn is_sapisid(name: &str) -> bool {
    matches!(name, "SAPISID" | "__Secure-3PAPISID")
}

impl Session {
    /// Accepts a raw `Cookie:` header value (with or without the name).
    pub(crate) fn parse(raw: &str) -> Result<Self, PluginError> {
        let raw = raw.trim();
        let value = raw
            .strip_prefix("Cookie:")
            .or_else(|| raw.strip_prefix("cookie:"))
            .unwrap_or(raw)
            .trim();
        let mut sapisid = None;
        let mut pairs = Vec::new();
        for part in value.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if k.is_empty() || k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
                continue;
            }
            if is_sapisid(k) && sapisid.is_none() {
                sapisid = Some(v.to_owned());
            }
            pairs.push((k.to_owned(), v.to_owned()));
        }
        let sapisid = sapisid.filter(|s| !s.is_empty()).ok_or_else(|| {
            PluginError::invalid_request(
                "the cookie header has no SAPISID; copy it from a signed-in music.youtube.com tab",
            )
        })?;
        Ok(Self {
            jar: Mutex::new(Jar {
                pairs,
                sapisid,
                rotated: false,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Jar> {
        self.jar.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn cookie(&self) -> String {
        self.lock().header()
    }

    pub(crate) fn authorization(&self, origin: &str) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        sapisid_hash(ts, &self.lock().sapisid, origin)
    }

    /// Stable short fingerprint of the session owner, never the secret itself.
    pub(crate) fn fingerprint(&self) -> String {
        hex(&Sha1::digest(self.lock().sapisid.as_bytes()))
            .get(..12)
            .unwrap_or_default()
            .to_owned()
    }

    /// Merges `Set-Cookie` values from a `*.youtube.com` response. Deletions
    /// are skipped: a signed-out jar is caught by `logged_in` anyway, and
    /// keeping the old value leaves the user a working session longer.
    pub(crate) fn absorb<'a>(&self, set_cookies: impl IntoIterator<Item = &'a str>) {
        let mut jar = self.lock();
        for line in set_cookies {
            let mut parts = line.split(';');
            let Some((k, v)) = parts.next().and_then(|p| p.split_once('=')) else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if v.is_empty() || !valid_pair(k, v) {
                continue;
            }
            let deleting = parts.any(|a| {
                let a = a.trim().to_ascii_lowercase();
                a == "max-age=0" || a.starts_with("max-age=-") || a.contains("1970")
            });
            if deleting {
                continue;
            }
            match jar.pairs.iter_mut().find(|(name, _)| name == k) {
                Some((_, old)) if old == v => continue,
                Some((_, old)) => v.clone_into(old),
                None => jar.pairs.push((k.to_owned(), v.to_owned())),
            }
            if k == "SAPISID" || (is_sapisid(k) && !jar.pairs.iter().any(|(n, _)| n == "SAPISID")) {
                v.clone_into(&mut jar.sapisid);
            }
            jar.rotated = true;
        }
    }

    /// The current `Cookie` header when any value changed since `parse`.
    pub(crate) fn rotated(&self) -> Option<String> {
        let jar = self.lock();
        jar.rotated.then(|| jar.header())
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let jar = self.lock();
        f.debug_struct("Session")
            .field("cookies", &jar.pairs.len())
            .field("jar", &"[REDACTED]")
            .field("rotated", &jar.rotated)
            .finish()
    }
}

impl Clone for Session {
    fn clone(&self) -> Self {
        Self {
            jar: Mutex::new(self.lock().clone()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

pub(crate) fn sapisid_hash(ts: u64, sapisid: &str, origin: &str) -> String {
    let digest = Sha1::digest(format!("{ts} {sapisid} {origin}").as_bytes());
    format!("SAPISIDHASH {ts}_{}", hex(&digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cookie_header_and_signs() -> Result<(), PluginError> {
        let s = Session::parse("Cookie: HSID=a; SAPISID=sec_ret; PREF=f6=1")?;
        assert_eq!(s.cookie(), "HSID=a; SAPISID=sec_ret; PREF=f6=1");
        let h = sapisid_hash(1_700_000_000, "abc", "https://music.youtube.com");
        assert!(h.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(h.len(), "SAPISIDHASH 1700000000_".len() + 40);
        assert!(Session::parse("HSID=a; SID=b").is_err());
        assert!(!s.fingerprint().contains("sec_ret"));
        let dbg = format!("{s:?}");
        assert!(
            !dbg.contains("sec_ret") && dbg.contains("[REDACTED]"),
            "{dbg}"
        );
        assert_eq!(s.rotated(), None);
        Ok(())
    }

    #[test]
    fn sapisidhash_matches_known_vector() {
        // sha1("1700000000 abc https://music.youtube.com")
        let h = sapisid_hash(1_700_000_000, "abc", "https://music.youtube.com");
        let want = hex(&Sha1::digest(b"1700000000 abc https://music.youtube.com"));
        assert_eq!(h, format!("SAPISIDHASH 1700000000_{want}"));
    }

    #[test]
    fn set_cookie_rotation_updates_the_jar() -> Result<(), PluginError> {
        let s = Session::parse("SID=a; SIDCC=old; __Secure-3PSIDCC=old3; SAPISID=k")?;
        s.absorb([
            "SIDCC=new; expires=Sat, 12-Dec-2027 10:00:00 GMT; path=/; domain=.youtube.com; priority=high",
            "__Secure-3PSIDCC=new3; expires=Sat, 12-Dec-2027 10:00:00 GMT; path=/; domain=.youtube.com; Secure; HttpOnly; SameSite=none",
            "YSC=fresh; path=/; domain=.youtube.com; Secure; HttpOnly",
        ]);
        assert_eq!(
            s.rotated().as_deref(),
            Some("SID=a; SIDCC=new; __Secure-3PSIDCC=new3; SAPISID=k; YSC=fresh")
        );
        assert_eq!(s.cookie(), s.rotated().unwrap_or_default());
        Ok(())
    }

    #[test]
    fn unchanged_or_deleted_cookies_are_not_a_rotation() -> Result<(), PluginError> {
        let s = Session::parse("SID=a; SIDCC=same; SAPISID=k")?;
        s.absorb([
            "SIDCC=same; path=/; domain=.youtube.com",
            "SID=EXPIRED; Domain=.youtube.com; Expires=Thu, 01 Jan 1970 00:00:01 GMT",
            "SID=gone; Max-Age=0",
            "bad cookie=x",
            "=nameless",
        ]);
        assert_eq!(s.rotated(), None);
        assert_eq!(s.cookie(), "SID=a; SIDCC=same; SAPISID=k");
        Ok(())
    }

    #[test]
    fn rotated_sapisid_re_signs() -> Result<(), PluginError> {
        let s = Session::parse("SAPISID=k1; __Secure-3PAPISID=k1")?;
        let before = s.fingerprint();
        s.absorb(["SAPISID=k2; Secure"]);
        assert_ne!(s.fingerprint(), before);
        Ok(())
    }
}
