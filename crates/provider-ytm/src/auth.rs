//! BYOC browser session: the user's own `Cookie` header from
//! `music.youtube.com`, signed per request with `SAPISIDHASH`.

use sha1::{Digest, Sha1};
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::PluginError;

#[derive(Clone, Debug)]
pub(crate) struct Session {
    pub(crate) cookie: String,
    sapisid: String,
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
            if matches!(k, "SAPISID" | "__Secure-3PAPISID") && sapisid.is_none() {
                sapisid = Some(v.to_owned());
            }
            pairs.push(format!("{k}={v}"));
        }
        let sapisid = sapisid.filter(|s| !s.is_empty()).ok_or_else(|| {
            PluginError::invalid_request(
                "the cookie header has no SAPISID; copy it from a signed-in music.youtube.com tab",
            )
        })?;
        Ok(Self {
            cookie: pairs.join("; "),
            sapisid,
        })
    }

    pub(crate) fn authorization(&self, origin: &str) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        sapisid_hash(ts, &self.sapisid, origin)
    }

    /// Stable short fingerprint of the session owner, never the secret itself.
    pub(crate) fn fingerprint(&self) -> String {
        hex(&Sha1::digest(self.sapisid.as_bytes()))
            .get(..12)
            .unwrap_or_default()
            .to_owned()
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
        assert_eq!(s.cookie, "HSID=a; SAPISID=sec_ret; PREF=f6=1");
        let h = sapisid_hash(1_700_000_000, "abc", "https://music.youtube.com");
        assert!(h.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(h.len(), "SAPISIDHASH 1700000000_".len() + 40);
        assert!(Session::parse("HSID=a; SID=b").is_err());
        assert!(!s.fingerprint().contains("sec_ret"));
        Ok(())
    }
}
