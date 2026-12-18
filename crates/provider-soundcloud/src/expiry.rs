//! Signed CDN URL expiry extraction (`Expires=` and `CloudFront` `Policy=`).

use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

/// Conservative fallback TTL (5 minutes) when CDN URL carries no expiry claim.
const FALLBACK_TTL_MS: u64 = 300_000;
/// Cap reported expiry to 24 hours so clock skew never produces absurd values.
const MAX_TTL_MS: u64 = 24 * 3_600 * 1_000;

/// Parse `CloudFront` `Expires=` or URL-safe base64 `Policy=` epoch seconds into
/// Unix milliseconds, falling back to `now + 5 min` and clamping to `<= 24 h`.
pub(crate) fn parse_cdn_expiry_ms(raw_url: &str) -> u64 {
    parse_cdn_expiry_ms_at(raw_url, now_unix_ms())
}

pub(crate) fn parse_cdn_expiry_ms_at(raw_url: &str, now_ms: u64) -> u64 {
    let fallback = now_ms.saturating_add(FALLBACK_TTL_MS);
    let Ok(parsed) = Url::parse(raw_url) else {
        return fallback;
    };
    let mut earliest_ms: Option<u64> = None;
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("expires")
            && let Ok(secs) = v.parse::<u64>()
        {
            let ms = secs.saturating_mul(1_000);
            earliest_ms = Some(earliest_ms.map_or(ms, |cur| cur.min(ms)));
        } else if k.eq_ignore_ascii_case("policy")
            && let Some(secs) = parse_cloudfront_policy_epoch(&v)
        {
            let ms = secs.saturating_mul(1_000);
            earliest_ms = Some(earliest_ms.map_or(ms, |cur| cur.min(ms)));
        }
    }
    let Some(exp_ms) = earliest_ms else {
        return fallback;
    };
    if exp_ms <= now_ms {
        return fallback;
    }
    exp_ms.min(now_ms.saturating_add(MAX_TTL_MS))
}

fn parse_cloudfront_policy_epoch(encoded: &str) -> Option<u64> {
    let standard: String = encoded
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '=',
            '~' => '/',
            other => other,
        })
        .collect();
    let bytes = decode_base64(&standard)?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.get("Statement")?
        .as_array()?
        .first()?
        .get("Condition")?
        .get("DateLessThan")?
        .get("AWS:EpochTime")?
        .as_u64()
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (chunks, rem) = bytes.as_chunks::<4>();
    if !rem.is_empty() {
        return None;
    }
    for &[c0, c1, c2, c3] in chunks {
        let v0 = b64_val(c0)?;
        let v1 = b64_val(c1)?;
        out.push((v0 << 2) | (v1 >> 4));
        if c2 != b'=' {
            let v2 = b64_val(c2)?;
            out.push((v1 << 4) | (v2 >> 2));
            if c3 != b'=' {
                let v3 = b64_val(c3)?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Some(out)
}

const fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
