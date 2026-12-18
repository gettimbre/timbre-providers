//! `SoundCloud` track stream resolution (`locate`): fresh `/tracks/{id}` fetch,
//! DRM/preview/geo filtering, HLS AAC-LC / progressive MP3 / HLS MP3 selection
//! with variant pinning, HLS manifest fetch/validation, and `CloudFront`
//! `Policy=`/`Expires=` expiry parsing.

use crate::client::ScHttpClient;
use crate::codes;
use crate::expiry::parse_cdn_expiry_ms;
use crate::hls::{HlsContainer, HlsPlaylist};
use crate::model::{ScTrack, ScTranscoding, TrackKey, is_he_aac_mime, preset_kbps};
use crate::stream::fetch_and_parse_manifest;
use serde::Deserialize;
use std::fmt;
use std::io::Write as _;
use timbre_provider_sdk::PluginError;
use url::Url;

#[derive(Deserialize)]
struct MediaResolveResp {
    url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateKind {
    HlsAacLc,
    ProgressiveMp3,
    HlsMp3,
}

impl CandidateKind {
    /// Prefer higher-quality AAC-LC 160 kbps over MP3 128 kbps, and prefer
    /// single-file progressive MP3 over segmented HLS MP3 for the same codec.
    const fn rank(self) -> u8 {
        match self {
            Self::HlsAacLc => 0,
            Self::ProgressiveMp3 => 1,
            Self::HlsMp3 => 2,
        }
    }

    const fn is_hls(self) -> bool {
        matches!(self, Self::HlsAacLc | Self::HlsMp3)
    }

    const fn mime(self) -> &'static str {
        match self {
            Self::HlsAacLc => "audio/mp4",
            Self::HlsMp3 | Self::ProgressiveMp3 => "audio/mpeg",
        }
    }

    const fn hls_container(self) -> HlsContainer {
        match self {
            Self::HlsAacLc => HlsContainer::Fmp4,
            Self::HlsMp3 | Self::ProgressiveMp3 => HlsContainer::Mp3,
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

/// Parsed and validated HLS stream ready for cached `timed` delivery.
#[derive(Clone)]
pub(crate) struct ResolvedHls {
    pub(crate) variant: String,
    pub(crate) format: String,
    pub(crate) mime: &'static str,
    pub(crate) container: HlsContainer,
    pub(crate) codec: &'static str,
    pub(crate) kbps: u32,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) expires_at_ms: u64,
    pub(crate) playlist: HlsPlaylist,
}

impl fmt::Debug for ResolvedHls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedHls")
            .field("variant", &self.variant)
            .field("format", &self.format)
            .field("container", &self.container)
            .field("kbps", &self.kbps)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("playlist", &self.playlist)
            .finish_non_exhaustive()
    }
}

/// Resolved playback target returned by [`resolve_track_stream`].
pub(crate) enum ResolvedStream {
    Http {
        url: String,
        format: String,
        variant: String,
        mime: &'static str,
        container: &'static str,
        codec: &'static str,
        kbps: u32,
        duration_ms: Option<u64>,
        expires_at_ms: u64,
    },
    Hls(ResolvedHls),
}

/// Delivery class (`"bytes"` vs `"timed"`) matching the highest-ranked
/// transcoding that `locate` will select for a track.
pub(crate) fn preferred_delivery(transcodings: &[ScTranscoding]) -> &'static str {
    let mut best: Option<(u8, std::cmp::Reverse<u32>, CandidateKind)> = None;
    for tc in transcodings {
        if tc.snipped || tc.format.protocol.contains("encrypted") {
            continue;
        }
        let Some(kind) = classify_transcoding(tc) else {
            continue;
        };
        let kbps = preset_kbps(&tc.preset).unwrap_or_else(|| kind.default_kbps());
        let key = (kind.rank(), std::cmp::Reverse(kbps));
        if best.is_none_or(|(r, k, _)| key < (r, k)) {
            best = Some((key.0, key.1, kind));
        }
    }
    match best {
        Some((_, _, CandidateKind::ProgressiveMp3)) => "bytes",
        _ => "timed",
    }
}

/// Resolve the best (or variant-pinned) stream for `key`.
///
/// When `variant_pin` is `None` and the top HLS candidate turns out to be
/// encrypted or malformed at manifest time, falls back to the next playable
/// candidate in rank order.
pub(crate) fn resolve_track_stream(
    client: &ScHttpClient,
    key: &TrackKey,
    variant_pin: Option<&str>,
    oauth_token: Option<&str>,
) -> Result<ResolvedStream, PluginError> {
    let track = fetch_fresh_track(client, key, oauth_token)?;
    check_track_availability(&track)?;
    let (candidates, mut saw_encrypted, saw_snipped) = collect_candidates(&track);

    if let Some(pin) = variant_pin {
        let pick = candidates
            .into_iter()
            .find(|c| c.variant_id() == pin)
            .ok_or_else(|| {
                PluginError::new(
                    codes::FORMAT_MISMATCH,
                    format!("pinned variant `{pin}` is no longer available"),
                    false,
                )
                .with_status(409)
            })?;
        return resolve_candidate(client, key, &track, pick, oauth_token);
    }

    if candidates.is_empty() {
        return Err(no_candidates_error(saw_encrypted, saw_snipped));
    }

    let mut last_err: Option<PluginError> = None;
    let total = candidates.len();
    for (idx, pick) in candidates.into_iter().enumerate() {
        match resolve_candidate(client, key, &track, pick, oauth_token) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                if err.code == codes::UNAVAILABLE_DRM {
                    saw_encrypted = true;
                }
                let fallback_allowed = idx + 1 < total
                    && matches!(
                        err.code.as_str(),
                        codes::UNAVAILABLE_DRM
                            | codes::DECODE
                            | codes::FORMAT_MISMATCH
                            | codes::EMPTY_MEDIA_URL
                            | "not_found"
                    );
                if fallback_allowed {
                    let _ = writeln!(
                        std::io::stderr(),
                        "provider-soundcloud: level=warn event=locate_candidate_fallback track={} variant={} code={}",
                        track.id,
                        pick.variant_id(),
                        err.code
                    );
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }

    if saw_encrypted {
        return Err(no_candidates_error(true, saw_snipped));
    }
    Err(last_err.unwrap_or_else(|| no_candidates_error(false, saw_snipped)))
}

/// Resolve an HLS candidate specifically (used by `timed` on cache miss or
/// mid-stream manifest refresh).
pub(crate) fn resolve_hls_variant(
    client: &ScHttpClient,
    key: &TrackKey,
    variant_pin: Option<&str>,
    oauth_token: Option<&str>,
) -> Result<ResolvedHls, PluginError> {
    let track = fetch_fresh_track(client, key, oauth_token)?;
    check_track_availability(&track)?;
    let (candidates, mut saw_encrypted, saw_snipped) = collect_candidates(&track);
    let hls_candidates: Vec<Candidate<'_>> =
        candidates.into_iter().filter(|c| c.kind.is_hls()).collect();

    if let Some(pin) = variant_pin {
        let pick = hls_candidates
            .into_iter()
            .find(|c| c.variant_id() == pin)
            .ok_or_else(|| {
                PluginError::new(
                    codes::FORMAT_MISMATCH,
                    format!("pinned HLS variant `{pin}` is no longer available"),
                    false,
                )
                .with_status(409)
            })?;
        return resolve_hls_candidate(client, key, &track, pick, oauth_token);
    }

    if hls_candidates.is_empty() {
        return Err(no_candidates_error(saw_encrypted, saw_snipped));
    }

    let mut last_err: Option<PluginError> = None;
    let total = hls_candidates.len();
    for (idx, pick) in hls_candidates.into_iter().enumerate() {
        match resolve_hls_candidate(client, key, &track, pick, oauth_token) {
            Ok(resolved) => return Ok(resolved),
            Err(err) => {
                if err.code == codes::UNAVAILABLE_DRM {
                    saw_encrypted = true;
                }
                if idx + 1 < total
                    && matches!(
                        err.code.as_str(),
                        codes::UNAVAILABLE_DRM
                            | codes::DECODE
                            | codes::FORMAT_MISMATCH
                            | codes::EMPTY_MEDIA_URL
                            | "not_found"
                    )
                {
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }
    if saw_encrypted {
        return Err(no_candidates_error(true, saw_snipped));
    }
    Err(last_err.unwrap_or_else(|| no_candidates_error(false, saw_snipped)))
}

fn fetch_fresh_track(
    client: &ScHttpClient,
    key: &TrackKey,
    oauth_token: Option<&str>,
) -> Result<ScTrack, PluginError> {
    // Always fetch track JSON fresh so `track_authorization` is never stale.
    let mut query: Vec<(&str, &str)> = Vec::new();
    if let Some(secret) = key.secret_token.as_deref() {
        query.push(("secret_token", secret));
    }
    client.get_api_json(&format!("/tracks/{}", key.id), &query, oauth_token)
}

fn resolve_candidate(
    client: &ScHttpClient,
    key: &TrackKey,
    track: &ScTrack,
    pick: Candidate<'_>,
    oauth_token: Option<&str>,
) -> Result<ResolvedStream, PluginError> {
    if pick.kind.is_hls() {
        return resolve_hls_candidate(client, key, track, pick, oauth_token)
            .map(ResolvedStream::Hls);
    }
    let resolved_url = resolve_media_url(client, key, track, pick.tc, oauth_token)?;
    let expires_at_ms = parse_cdn_expiry_ms(&resolved_url);
    let duration_ms = track.full_duration.or(track.duration);
    Ok(ResolvedStream::Http {
        url: resolved_url,
        format: pick.format_id(),
        variant: pick.variant_id(),
        mime: pick.kind.mime(),
        container: "mp3",
        codec: pick.kind.codec(),
        kbps: pick.kbps,
        duration_ms,
        expires_at_ms,
    })
}

fn resolve_hls_candidate(
    client: &ScHttpClient,
    key: &TrackKey,
    track: &ScTrack,
    pick: Candidate<'_>,
    oauth_token: Option<&str>,
) -> Result<ResolvedHls, PluginError> {
    let manifest_url = resolve_media_url(client, key, track, pick.tc, oauth_token)?;
    let expires_at_ms = parse_cdn_expiry_ms(&manifest_url);
    let playlist = fetch_and_parse_manifest(client, track.id, &manifest_url)?;
    let effective = playlist.effective_container(pick.kind.hls_container())?;
    let duration_ms = track.full_duration.or(track.duration);
    Ok(ResolvedHls {
        variant: pick.variant_id(),
        format: pick.format_id(),
        mime: pick.kind.mime(),
        container: effective,
        codec: pick.kind.codec(),
        kbps: pick.kbps,
        duration_ms,
        expires_at_ms,
        playlist,
    })
}

fn resolve_media_url(
    client: &ScHttpClient,
    key: &TrackKey,
    track: &ScTrack,
    tc: &ScTranscoding,
    oauth_token: Option<&str>,
) -> Result<String, PluginError> {
    let resolve_url = build_media_resolve_url(
        &tc.url,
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
    Ok(resolved.url)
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

fn collect_candidates(track: &ScTrack) -> (Vec<Candidate<'_>>, bool, bool) {
    let mut saw_encrypted = false;
    let mut saw_snipped = false;
    let mut candidates: Vec<Candidate<'_>> = Vec::new();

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
    (candidates, saw_encrypted, saw_snipped)
}

fn no_candidates_error(saw_encrypted: bool, saw_snipped: bool) -> PluginError {
    if saw_encrypted {
        return PluginError::new(
            codes::UNAVAILABLE_DRM,
            "only encrypted HLS transcodings are offered for this track",
            false,
        )
        .with_status(409);
    }
    if saw_snipped {
        return PluginError::new(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "only snipped preview transcodings are available",
            false,
        )
        .with_status(409);
    }
    PluginError::new(
        codes::UNAVAILABLE_REMOVED,
        "no playable stream formats found",
        false,
    )
    .with_status(409)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ScMediaFormat;

    fn tc(protocol: &str, mime: &str, preset: &str) -> ScTranscoding {
        ScTranscoding {
            url: "https://api-v2.soundcloud.com/media/x".to_owned(),
            preset: preset.to_owned(),
            snipped: false,
            format: ScMediaFormat {
                protocol: protocol.to_owned(),
                mime_type: mime.to_owned(),
            },
        }
    }

    #[test]
    fn ranking_prefers_aac_160_then_progressive_mp3_then_hls_mp3() {
        let mp3_pair = vec![
            tc("hls", "audio/mpeg", "mp3_1_0"),
            tc("progressive", "audio/mpeg", "mp3_1_0"),
        ];
        assert_eq!(preferred_delivery(&mp3_pair), "bytes");

        let with_aac = vec![
            tc("hls", "audio/mpeg", "mp3_1_0"),
            tc("progressive", "audio/mpeg", "mp3_1_0"),
            tc("hls", "audio/mp4; codecs=\"mp4a.40.2\"", "aac_160k"),
        ];
        assert_eq!(preferred_delivery(&with_aac), "timed");

        let hls_mp3_only = vec![tc("hls", "audio/mpeg", "mp3_1_0")];
        assert_eq!(preferred_delivery(&hls_mp3_only), "timed");
    }
}
