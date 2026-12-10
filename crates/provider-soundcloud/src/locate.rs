//! `SoundCloud` track stream resolution (`locate`): fresh `/tracks/{id}` fetch,
//! DRM/preview/geo filtering, HLS AAC-LC / HLS MP3 / progressive MP3 selection
//! with variant pinning, and `CloudFront` `Policy=`/`Expires=` expiry parsing.

use crate::client::ScHttpClient;
use crate::expiry::parse_cdn_expiry_ms;
use crate::model::{ScTrack, ScTranscoding, is_he_aac_mime, parse_track_key};
use serde::Deserialize;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use url::Url;

#[derive(Deserialize)]
struct MediaResolveResp {
    url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateKind {
    HlsAacLc,
    HlsMp3,
    ProgressiveMp3,
}

impl CandidateKind {
    const fn rank(self) -> u8 {
        match self {
            Self::HlsAacLc => 0,
            Self::HlsMp3 => 1,
            Self::ProgressiveMp3 => 2,
        }
    }

    const fn variant_id(self) -> &'static str {
        match self {
            Self::HlsAacLc => "hls_aac_160",
            Self::HlsMp3 => "hls_mp3_128",
            Self::ProgressiveMp3 => "prog_mp3_128",
        }
    }

    const fn format_id(self) -> &'static str {
        match self {
            Self::HlsAacLc => "aac_hls_160",
            Self::HlsMp3 => "mp3_hls_128",
            Self::ProgressiveMp3 => "mp3_prog_128",
        }
    }

    const fn mime(self) -> &'static str {
        match self {
            Self::HlsAacLc => "audio/mp4",
            Self::HlsMp3 | Self::ProgressiveMp3 => "audio/mpeg",
        }
    }

    const fn container(self) -> &'static str {
        match self {
            Self::HlsAacLc => "fmp4",
            Self::HlsMp3 | Self::ProgressiveMp3 => "mp3",
        }
    }

    const fn codec(self) -> &'static str {
        match self {
            Self::HlsAacLc => "aac",
            Self::HlsMp3 | Self::ProgressiveMp3 => "mp3",
        }
    }

    const fn bitrate_kbps(self) -> u32 {
        match self {
            Self::HlsAacLc => 160,
            Self::HlsMp3 | Self::ProgressiveMp3 => 128,
        }
    }
}

pub(crate) fn handle_locate(
    client: &ScHttpClient,
    params: &Value,
    oauth_token: Option<&str>,
) -> Result<Value, PluginError> {
    let raw_id = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
    let key = parse_track_key(raw_id)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid track id `{raw_id}`")))?;
    let variant_pin = params.get("variant").and_then(Value::as_str);

    // Always fetch track JSON fresh so `track_authorization` is never stale.
    let mut query: Vec<(&str, &str)> = Vec::new();
    if let Some(secret) = key.secret_token.as_deref() {
        query.push(("secret_token", secret));
    }
    let track: ScTrack =
        client.get_api_json(&format!("/tracks/{}", key.id), &query, oauth_token)?;
    check_track_availability(&track)?;

    let (kind, transcoding) = select_transcoding(&track, variant_pin)?;
    let resolve_url = build_media_resolve_url(
        &transcoding.url,
        track.track_authorization.as_deref(),
        key.secret_token
            .as_deref()
            .or(track.secret_token.as_deref()),
    )?;
    let resolved: MediaResolveResp = client.get_url_json(&resolve_url, oauth_token)?;
    if resolved.url.is_empty() {
        return Err(PluginError::new(
            "upstream.empty_media_url",
            "empty resolved stream URL",
            true,
        )
        .with_status(502));
    }

    let expires_at_ms = parse_cdn_expiry_ms(&resolved.url);
    let duration_ms = track.full_duration.or(track.duration);

    match kind {
        CandidateKind::HlsAacLc | CandidateKind::HlsMp3 => Ok(json!({
            "hls": {
                "manifest_url": resolved.url,
                "format": kind.format_id(),
                "variant": kind.variant_id(),
                "mime": kind.mime(),
                "container": kind.container(),
                "codec": kind.codec(),
                "bitrate_kbps": kind.bitrate_kbps(),
                "duration_ms": duration_ms,
                "seekable": true,
                "expires_at_ms": expires_at_ms
            }
        })),
        CandidateKind::ProgressiveMp3 => Ok(json!({
            "http": {
                "url": resolved.url,
                "format": kind.format_id(),
                "variant": kind.variant_id(),
                "mime": kind.mime(),
                "container": kind.container(),
                "codec": kind.codec(),
                "bitrate_kbps": kind.bitrate_kbps(),
                "duration_ms": duration_ms,
                "expires_at_ms": expires_at_ms
            }
        })),
    }
}

fn check_track_availability(track: &ScTrack) -> Result<(), PluginError> {
    let policy = track.policy.as_deref().unwrap_or("");
    let access = track.access.as_deref().unwrap_or("");
    if policy.eq_ignore_ascii_case("BLOCK") || access.eq_ignore_ascii_case("blocked") {
        return Err(
            PluginError::new("unavailable.geo", "track is blocked in this region", false)
                .with_status(451),
        );
    }
    if track.streamable == Some(false) {
        return Err(
            PluginError::new("unavailable.removed", "track is not streamable", false)
                .with_status(409),
        );
    }
    if policy.eq_ignore_ascii_case("SNIP") || access.eq_ignore_ascii_case("preview") {
        return Err(PluginError::new(
            "unavailable.preview_only",
            "only a 30-second preview is available without a subscriber token",
            false,
        )
        .with_status(409));
    }
    Ok(())
}

fn select_transcoding<'a>(
    track: &'a ScTrack,
    variant_pin: Option<&str>,
) -> Result<(CandidateKind, &'a ScTranscoding), PluginError> {
    let mut saw_encrypted = false;
    let mut saw_snipped = false;
    let mut candidates: Vec<(CandidateKind, &'a ScTranscoding)> = Vec::new();

    for tc in &track.media.transcodings {
        if tc.url.is_empty() {
            continue;
        }
        if tc.format.protocol.contains("encrypted") {
            saw_encrypted = true;
            continue;
        }
        if tc.snipped {
            saw_snipped = true;
            continue;
        }
        if let Some(kind) = classify_transcoding(tc) {
            candidates.push((kind, tc));
        }
    }

    candidates.sort_by_key(|(kind, _)| kind.rank());

    if let Some(pin) = variant_pin {
        return candidates
            .into_iter()
            .find(|(kind, _)| kind.variant_id() == pin)
            .ok_or_else(|| {
                PluginError::new(
                    "format.mismatch",
                    format!("pinned variant `{pin}` is no longer available"),
                    false,
                )
                .with_status(409)
            });
    }

    if let Some(best) = candidates.into_iter().next() {
        return Ok(best);
    }
    if saw_encrypted {
        return Err(PluginError::new(
            "unavailable.drm",
            "only encrypted HLS transcodings are offered for this track",
            false,
        )
        .with_status(409));
    }
    if saw_snipped {
        return Err(PluginError::new(
            "unavailable.preview_only",
            "only snipped preview transcodings are available",
            false,
        )
        .with_status(409));
    }
    Err(PluginError::new(
        "unavailable.removed",
        "no playable stream formats found",
        false,
    )
    .with_status(409))
}

fn classify_transcoding(tc: &ScTranscoding) -> Option<CandidateKind> {
    let mime = tc.format.mime_type.to_ascii_lowercase();
    let base_mime = mime.split(';').next().unwrap_or("").trim();
    let codecs = extract_codecs_param(&mime);
    if codecs.is_some_and(|c| c.contains("opus"))
        || base_mime == "audio/ogg"
        || tc.preset.to_ascii_lowercase().contains("opus")
    {
        return None;
    }
    match tc.format.protocol.as_str() {
        "hls" if base_mime == "audio/mp4" => {
            if is_he_aac_mime(&mime) {
                return None;
            }
            if codecs.is_none_or(|c| c.contains("mp4a.40.2") || c == "mp4a") {
                Some(CandidateKind::HlsAacLc)
            } else {
                None
            }
        }
        "hls" if base_mime == "audio/mpeg" => Some(CandidateKind::HlsMp3),
        "progressive" if base_mime == "audio/mpeg" => Some(CandidateKind::ProgressiveMp3),
        _ => None,
    }
}

fn extract_codecs_param(mime_lower: &str) -> Option<&str> {
    for part in mime_lower.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("codecs=") {
            return Some(val.trim().trim_matches('"'));
        }
    }
    None
}

fn build_media_resolve_url(
    base: &str,
    track_auth: Option<&str>,
    secret_token: Option<&str>,
) -> Result<String, PluginError> {
    let mut parsed =
        Url::parse(base).map_err(|_| PluginError::internal("invalid transcoding resolver URL"))?;
    {
        let mut qp = parsed.query_pairs_mut();
        if let Some(auth) = track_auth.filter(|s| !s.is_empty()) {
            qp.append_pair("track_authorization", auth);
        }
        if let Some(secret) = secret_token.filter(|s| !s.is_empty()) {
            qp.append_pair("secret_token", secret);
        }
    }
    Ok(parsed.into())
}
