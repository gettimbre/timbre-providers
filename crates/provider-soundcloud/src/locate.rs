//! `SoundCloud` track stream resolution (`locate`): fresh `/tracks/{id}` fetch,
//! DRM/preview/geo filtering, HLS AAC-LC / HLS MP3 / progressive MP3 selection
//! with variant pinning, and `CloudFront` `Policy=`/`Expires=` expiry parsing.

use crate::client::ScHttpClient;
use crate::codes;
use crate::expiry::parse_cdn_expiry_ms;
use crate::model::{ScTrack, ScTranscoding, is_he_aac_mime, parse_track_key, preset_kbps};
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

    const fn default_kbps(self) -> u32 {
        match self {
            Self::HlsAacLc => 160,
            Self::HlsMp3 | Self::ProgressiveMp3 => 128,
        }
    }
}

/// One playable transcoding with the bitrate its preset declares.
#[derive(Clone, Copy)]
struct Candidate<'a> {
    kind: CandidateKind,
    kbps: u32,
    tc: &'a ScTranscoding,
}

impl Candidate<'_> {
    fn variant_id(&self) -> String {
        match self.kind {
            CandidateKind::HlsAacLc => format!("hls_aac_{}", self.kbps),
            CandidateKind::HlsMp3 => format!("hls_mp3_{}", self.kbps),
            CandidateKind::ProgressiveMp3 => format!("prog_mp3_{}", self.kbps),
        }
    }

    fn format_id(&self) -> String {
        match self.kind {
            CandidateKind::HlsAacLc => format!("aac_hls_{}", self.kbps),
            CandidateKind::HlsMp3 => format!("mp3_hls_{}", self.kbps),
            CandidateKind::ProgressiveMp3 => format!("mp3_prog_{}", self.kbps),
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

    let pick = select_transcoding(&track, variant_pin)?;
    let kind = pick.kind;
    let resolve_url = build_media_resolve_url(
        &pick.tc.url,
        track.track_authorization.as_deref(),
        key.secret_token
            .as_deref()
            .or(track.secret_token.as_deref()),
    )?;
    let resolved: MediaResolveResp = client.get_url_json(&resolve_url, oauth_token)?;
    if resolved.url.is_empty() {
        return Err(
            PluginError::new(codes::EMPTY_MEDIA_URL, "empty resolved stream URL", true)
                .with_status(502),
        );
    }

    let expires_at_ms = parse_cdn_expiry_ms(&resolved.url);
    let duration_ms = track.full_duration.or(track.duration);

    match kind {
        CandidateKind::HlsAacLc | CandidateKind::HlsMp3 => Ok(json!({
            "hls": {
                "manifest_url": resolved.url,
                "format": pick.format_id(),
                "variant": pick.variant_id(),
                "mime": kind.mime(),
                "container": kind.container(),
                "codec": kind.codec(),
                "bitrate_kbps": pick.kbps,
                "duration_ms": duration_ms,
                "seekable": true,
                "expires_at_ms": expires_at_ms
            }
        })),
        CandidateKind::ProgressiveMp3 => Ok(json!({
            "http": {
                "url": resolved.url,
                "format": pick.format_id(),
                "variant": pick.variant_id(),
                "mime": kind.mime(),
                "container": kind.container(),
                "codec": kind.codec(),
                "bitrate_kbps": pick.kbps,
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
        return Err(PluginError::new(
            codes::UNAVAILABLE_GEO,
            "track is blocked in this region",
            false,
        )
        .with_status(451));
    }
    if track.streamable == Some(false) {
        return Err(
            PluginError::new(codes::UNAVAILABLE_REMOVED, "track is not streamable", false)
                .with_status(409),
        );
    }
    if policy.eq_ignore_ascii_case("SNIP") || access.eq_ignore_ascii_case("preview") {
        return Err(PluginError::new(
            codes::UNAVAILABLE_PREVIEW_ONLY,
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
) -> Result<Candidate<'a>, PluginError> {
    let mut saw_encrypted = false;
    let mut saw_snipped = false;
    let mut candidates: Vec<Candidate<'a>> = Vec::new();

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
            let kbps = preset_kbps(&tc.preset).unwrap_or_else(|| kind.default_kbps());
            candidates.push(Candidate { kind, kbps, tc });
        }
    }

    candidates.sort_by_key(|c| (c.kind.rank(), std::cmp::Reverse(c.kbps)));

    if let Some(pin) = variant_pin {
        return candidates
            .into_iter()
            .find(|c| c.variant_id() == pin)
            .ok_or_else(|| {
                PluginError::new(
                    codes::FORMAT_MISMATCH,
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
            codes::UNAVAILABLE_DRM,
            "only encrypted HLS transcodings are offered for this track",
            false,
        )
        .with_status(409));
    }
    if saw_snipped {
        return Err(PluginError::new(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "only snipped preview transcodings are available",
            false,
        )
        .with_status(409));
    }
    Err(PluginError::new(
        codes::UNAVAILABLE_REMOVED,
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
