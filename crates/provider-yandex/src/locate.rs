//! `locate` (direct `http` for `raw` transport, `proxied` for `encraw`) and the
//! ranged `read` stream that decrypts `encraw` media on the fly.

use crate::client::{YmHttpClient, media_status_err};
use crate::codes;
use crate::crypto::EncrawDecryptor;
use crate::fileinfo::{
    ALL_CODECS, FileInfoResolver, Resolved, Transport, URL_TTL_MS, codec_spec, geo_blocked, now_ms,
    removed,
};
use crate::model::{Native, YmTrack};
use serde_json::{Map, Value, json};
use std::io::Read;
use std::sync::Arc;
use timbre_provider_sdk::{DataWriter, PluginError, ResponseOutcome};
use ureq::Body;
use ureq::http::Response;

const CHUNK: usize = 16_384;

pub(crate) struct Streamer {
    pub(crate) client: Arc<YmHttpClient>,
    pub(crate) resolver: FileInfoResolver,
}

/// Codec variant behind a `format_id` from `locate`, so `read` re-resolves the
/// same quality the host pinned. Longest label wins (`flac_mp4` over `flac`).
fn codec_for_format(format: &str) -> Option<&'static str> {
    ALL_CODECS
        .iter()
        .filter_map(|c| codec_spec(c))
        .filter(|s| format == s.label || format.starts_with(&format!("{}_", s.label)))
        .max_by_key(|s| s.label.len())
        .map(|s| s.codec_id)
}

fn track_id_param(params: &Value) -> Result<String, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
    match Native::parse(raw) {
        Some(Native::Track(id)) => Ok(id),
        _ => Err(PluginError::invalid_request(format!(
            "invalid track id `{raw}`"
        ))),
    }
}

/// `available: false` with premium availability means the account lacks Plus;
/// plain `available: false` is how the catalog hides region-locked tracks.
pub(crate) fn check_availability(track: &YmTrack) -> Result<(), PluginError> {
    if track.error.is_some() {
        return Err(removed("track was removed from the catalog"));
    }
    match (track.available, track.available_for_premium_users) {
        (Some(false), Some(true)) => Err(PluginError::new(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "track requires a Yandex Plus subscription",
            false,
        )
        .with_status(409)),
        (Some(false), _) => Err(geo_blocked()),
        _ => Ok(()),
    }
}

impl Streamer {
    pub(crate) fn locate(
        &self,
        params: &Value,
        account: &str,
        token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let track_id = track_id_param(params)?;
        let pin = params.get("variant").and_then(Value::as_str);
        let tracks: Vec<YmTrack> = self
            .client
            .get_json(&format!("/tracks/{track_id}"), &[], token)
            .map_err(|e| {
                if e.status == 404 {
                    removed("track not found")
                } else {
                    e
                }
            })?;
        let track = tracks
            .into_iter()
            .next()
            .ok_or_else(|| removed("track not found"))?;
        check_availability(&track)?;

        let resolved = self
            .resolver
            .resolve(&self.client, account, &track_id, pin, token, true)?;
        let mut meta = Map::new();
        meta.insert("format".into(), json!(resolved.format_id()));
        meta.insert("mime".into(), json!(resolved.spec.mime));
        meta.insert("container".into(), json!(resolved.spec.container));
        meta.insert("codec".into(), json!(resolved.spec.codec));
        meta.insert("bitrate_kbps".into(), json!(resolved.bitrate_kbps));
        meta.insert("duration_ms".into(), json!(track.duration_ms));
        if resolved.spec.codec == "flac" {
            meta.insert("bit_depth".into(), json!(16));
            meta.insert("sample_rate".into(), json!(44_100));
        }
        match resolved.transport {
            Transport::Raw => {
                meta.insert("url".into(), json!(resolved.url));
                meta.insert("size".into(), json!(resolved.size));
                meta.insert("variant".into(), json!(resolved.spec.codec_id));
                let expires = now_ms().saturating_add(URL_TTL_MS);
                meta.insert("expires_at_ms".into(), json!(expires));
                Ok(json!({ "http": meta }))
            }
            Transport::Encraw(_) => {
                let size = resolved.size.ok_or_else(|| {
                    PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "media size unknown", true)
                        .with_status(502)
                })?;
                meta.insert("size".into(), json!(size));
                Ok(json!({ "proxied": meta }))
            }
        }
    }

    pub(crate) fn read(
        &self,
        params: &Value,
        account: &str,
        token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let track_id = track_id_param(params)?;
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let want_format = params.get("format").and_then(Value::as_str);

        let mut resolved = self.resolve_for_read(account, &track_id, want_format, token)?;
        let size = resolved.size.ok_or_else(|| {
            PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "media size unknown", true)
        })?;
        if offset > size {
            return Err(PluginError::invalid_request("offset exceeds track size"));
        }
        let len = params
            .get("len")
            .and_then(Value::as_u64)
            .unwrap_or(size - offset)
            .min(size - offset);
        if len == 0 {
            return Ok(ResponseOutcome::stream(None, DataWriter::finish));
        }
        let end = offset + len - 1;

        let mut resp = self.client.open_range(&resolved.url, offset, end)?;
        if matches!(resp.status().as_u16(), 401 | 403 | 410) {
            self.resolver.invalidate(account, &track_id);
            resolved = self.resolve_for_read(account, &track_id, want_format, token)?;
            resp = self.client.open_range(&resolved.url, offset, end)?;
        }
        let skip = match resp.status().as_u16() {
            206 => 0,
            200 => offset,
            other => return Err(media_status_err(other)),
        };
        let decryptor = match resolved.transport {
            Transport::Encraw(key) => Some(EncrawDecryptor::at_offset(&key, offset)),
            Transport::Raw => None,
        };
        Ok(ResponseOutcome::stream(None, move |writer| {
            pump(resp, skip, len, decryptor, writer)
        }))
    }

    fn resolve_for_read(
        &self,
        account: &str,
        track_id: &str,
        want_format: Option<&str>,
        token: Option<&str>,
    ) -> Result<Resolved, PluginError> {
        let pin = want_format.and_then(codec_for_format);
        let resolved = self
            .resolver
            .resolve(&self.client, account, track_id, pin, token, true)?;
        match want_format {
            Some(f) if f != resolved.format_id() => Err(PluginError::new(
                codes::FORMAT_MISMATCH,
                format!("format `{f}` is no longer offered"),
                false,
            )
            .with_status(409)),
            _ => Ok(resolved),
        }
    }
}

fn pump(
    resp: Response<Body>,
    skip: u64,
    len: u64,
    mut decryptor: Option<EncrawDecryptor>,
    mut writer: DataWriter,
) -> Result<(), PluginError> {
    let mut reader = resp.into_body().into_reader();
    if skip > 0 {
        let skipped = std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink())
            .map_err(|e| body_err(&e))?;
        if skipped < skip {
            return Err(short_body());
        }
    }
    let mut buf = vec![0_u8; CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        if writer.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let want = usize::try_from(remaining).unwrap_or(CHUNK).min(CHUNK);
        let slot = buf
            .get_mut(..want)
            .ok_or_else(|| PluginError::internal("chunk bounds"))?;
        let n = reader.read(slot).map_err(|e| body_err(&e))?;
        if n == 0 {
            return Err(short_body());
        }
        let piece = slot
            .get_mut(..n)
            .ok_or_else(|| PluginError::internal("chunk bounds"))?;
        if let Some(dec) = decryptor.as_mut() {
            dec.apply(piece);
        }
        writer.write_chunk(piece)?;
        remaining = remaining.saturating_sub(u64::try_from(n).unwrap_or(remaining));
    }
    writer.finish()
}

fn body_err(_err: &std::io::Error) -> PluginError {
    PluginError::new(codes::UPSTREAM_BODY, "media read failed", true).with_status(502)
}

fn short_body() -> PluginError {
    PluginError::new(codes::UPSTREAM_SHORT_BODY, "media body ended early", true).with_status(502)
}

#[cfg(test)]
mod tests {
    use super::codec_for_format;

    #[test]
    fn format_ids_map_back_to_their_codec() {
        assert_eq!(codec_for_format("flac_lossless"), Some("flac"));
        assert_eq!(codec_for_format("flac_mp4_lossless"), Some("flac-mp4"));
        assert_eq!(codec_for_format("he_aac_mp4_64"), Some("he-aac-mp4"));
        assert_eq!(codec_for_format("aac_mp4_256"), Some("aac-mp4"));
        assert_eq!(codec_for_format("mp3_320"), Some("mp3"));
        assert_eq!(codec_for_format("opus_160"), None);
    }
}
