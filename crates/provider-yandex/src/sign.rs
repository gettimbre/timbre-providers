//! `get-file-info` request signing: HMAC-SHA256 over
//! `{ts}{trackId}{quality}{codecs joined without separator}{transports}`,
//! standard base64 with the trailing `=` padding char dropped.
//!
//! The signing key is never shipped with the plugin: the operator supplies it
//! through `TIMBRE_YM_SIGN_KEY`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub(crate) struct FileInfoQuery<'a> {
    pub(crate) ts: u64,
    pub(crate) track_id: &'a str,
    pub(crate) quality: &'a str,
    pub(crate) codecs: &'a [&'a str],
    pub(crate) transport: &'a str,
}

impl FileInfoQuery<'_> {
    pub(crate) fn sign_message(&self) -> String {
        format!(
            "{}{}{}{}{}",
            self.ts,
            self.track_id,
            self.quality,
            self.codecs.concat(),
            self.transport
        )
    }

    pub(crate) fn sign(&self, key: &[u8]) -> Option<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
        mac.update(self.sign_message().as_bytes());
        let mut encoded = STANDARD.encode(mac.finalize().into_bytes());
        encoded.pop();
        Some(encoded)
    }

    pub(crate) fn query_pairs(&self, sign: &str) -> Vec<(&'static str, String)> {
        vec![
            ("ts", self.ts.to_string()),
            ("trackId", self.track_id.to_owned()),
            ("quality", self.quality.to_owned()),
            ("codecs", self.codecs.join(",")),
            ("transports", self.transport.to_owned()),
            ("sign", sign.to_owned()),
        ]
    }
}

/// `/tracks/{id}/lyrics` signature: HMAC-SHA256 over `{trackId}{timeStamp}`,
/// standard padded base64.
pub(crate) fn lyrics_sign(key: &[u8], track_id: &str, ts: u64) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(format!("{track_id}{ts}").as_bytes());
    Some(STANDARD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn sample() -> FileInfoQuery<'static> {
        FileInfoQuery {
            ts: 1_700_000_000,
            track_id: "12345",
            quality: "lossless",
            codecs: &["flac", "aac", "mp3"],
            transport: "encraw",
        }
    }

    #[test]
    fn message_concatenates_codecs_without_commas() {
        assert_eq!(
            sample().sign_message(),
            "170000000012345losslessflacaacmp3encraw"
        );
    }

    #[test]
    fn signature_matches_python_reference_vector() {
        // python: base64.b64encode(hmac.new(b"test-sign-key", msg, sha256).digest())[:-1]
        assert_eq!(
            sample().sign(b"test-sign-key").as_deref(),
            Some("dy4DCwj92yXSMUUCbVgzRYVq1bOuzg1S8ZfZxEqWjU8")
        );
    }

    #[test]
    fn hmac_sha256_rfc4231_case_2() -> Result<(), hmac::digest::InvalidLength> {
        let mut mac = Hmac::<Sha256>::new_from_slice(b"Jefe")?;
        mac.update(b"what do ya want for nothing?");
        let hex = mac
            .finalize()
            .into_bytes()
            .iter()
            .fold(String::new(), |mut acc, b| {
                let _ = write!(acc, "{b:02x}");
                acc
            });
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        Ok(())
    }

    #[test]
    fn query_pairs_keep_wire_order_and_comma_join() {
        let pairs = sample().query_pairs("sig");
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            keys,
            ["ts", "trackId", "quality", "codecs", "transports", "sign"]
        );
        assert_eq!(pairs.get(3).map(|(_, v)| v.as_str()), Some("flac,aac,mp3"));
    }
}
