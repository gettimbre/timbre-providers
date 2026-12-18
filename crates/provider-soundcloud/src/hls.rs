//! Pure HLS (RFC 8216) media-playlist parser, `O(segments)` time seeker,
//! mid-stream playlist compatibility checker, and byte-level segment framing
//! validators (`fmp4`, `mp3`, `adts`).

use crate::codes;
use std::time::Duration;
use timbre_provider_sdk::PluginError;
use url::Url;

/// Hard upper bound on segments accepted in one VOD HLS playlist.
pub(crate) const MAX_HLS_SEGMENTS: usize = 100_000;
/// Maximum single segment duration accepted (24 hours), guarding sum overflow.
const MAX_SEGMENT_SECS: u64 = 86_400;
/// Maximum cumulative timestamp drift tolerated across a refreshed manifest.
const CUMULATIVE_DRIFT_TOLERANCE: Duration = Duration::from_millis(2);
/// Maximum leading `ID3v2` tag size stripped per packed-audio segment (2 MiB).
const MAX_ID3_TAG_BYTES: usize = 2 * 1024 * 1024;
/// Maximum ISO-BMFF recursion depth when inspecting `moov -> ... -> esds`.
const MAX_BOX_DEPTH: usize = 8;

/// Inclusive byte range `[start, end]` from `#EXT-X-BYTERANGE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ByteRange {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl ByteRange {
    pub(crate) fn new(start: u64, end: u64) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    pub(crate) fn len(self) -> Option<u64> {
        self.end.checked_sub(self.start)?.checked_add(1)
    }
}

/// Audio container family detected for an HLS media playlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HlsContainer {
    Mp3,
    Adts,
    Fmp4,
    MpegTs,
    Unknown,
}

impl HlsContainer {
    pub(crate) const fn allows_raw_copy(self) -> bool {
        matches!(self, Self::Mp3 | Self::Adts | Self::Fmp4)
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Adts => "adts",
            Self::Fmp4 => "fmp4",
            Self::MpegTs => "mpegts",
            Self::Unknown => "unknown",
        }
    }
}

/// One media segment entry in a parsed HLS VOD playlist.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HlsSegment {
    pub(crate) uri: String,
    pub(crate) duration: Duration,
    pub(crate) byte_range: Option<ByteRange>,
    pub(crate) init_map_uri: Option<String>,
    pub(crate) init_map_byte_range: Option<ByteRange>,
}

/// Parsed VOD HLS media playlist ready for seeking and segment streaming.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HlsPlaylist {
    pub(crate) media_sequence: u64,
    pub(crate) target_duration: Option<Duration>,
    pub(crate) init_map_uri: Option<String>,
    pub(crate) init_map_byte_range: Option<ByteRange>,
    pub(crate) segments: Vec<HlsSegment>,
    pub(crate) container: HlsContainer,
    pub(crate) total_duration: Duration,
}

impl std::fmt::Debug for HlsPlaylist {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HlsPlaylist")
            .field("media_sequence", &self.media_sequence)
            .field("target_duration", &self.target_duration)
            .field("has_init_map", &self.init_map_uri.is_some())
            .field("segments", &self.segments.len())
            .field("container", &self.container)
            .field("total_duration", &self.total_duration)
            .finish_non_exhaustive()
    }
}

impl HlsPlaylist {
    /// Resolve the effective container by cross-checking URL-detected container
    /// against the transcoding's declared container hint.
    pub(crate) fn effective_container(
        &self,
        declared: HlsContainer,
    ) -> Result<HlsContainer, PluginError> {
        let resolved = match (self.container, declared) {
            (HlsContainer::MpegTs, _) | (_, HlsContainer::MpegTs) => {
                return Err(playlist_err("MPEG-TS HLS segments are not supported"));
            }
            (HlsContainer::Unknown, hint) if hint.allows_raw_copy() => hint,
            (HlsContainer::Unknown, _) => {
                return Err(playlist_err(
                    "HLS playlist container could not be determined",
                ));
            }
            (detected, hint) if hint != HlsContainer::Unknown && detected != hint => {
                return Err(PluginError::new(
                    codes::FORMAT_MISMATCH,
                    "HLS playlist container disagreed with declared format",
                    false,
                )
                .with_status(409));
            }
            (detected, _) => detected,
        };
        if resolved == HlsContainer::Fmp4 && self.init_map_uri.is_none() {
            return Err(playlist_err(
                "fMP4 HLS playlist is missing required #EXT-X-MAP init segment",
            ));
        }
        Ok(resolved)
    }

    pub(crate) fn total_duration_ms(&self) -> u64 {
        u64::try_from(self.total_duration.as_millis()).unwrap_or(u64::MAX)
    }
}

/// Result of validating one downloaded segment payload before emitting it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FramingError {
    /// Payload was empty or incomplete (truncated box / partial ID3 / partial ADTS frame).
    Truncated,
    /// Payload did not look like valid audio for the container (for example HTML error page).
    Malformed,
    /// fMP4 init segment declared HE-AAC (SBR/PS), which is unsupported.
    UnsupportedHeAac,
    /// Segment sniffed as MPEG-TS instead of raw audio.
    UnsupportedMpegTs,
}

impl FramingError {
    pub(crate) const fn retryable(self) -> bool {
        matches!(self, Self::Truncated | Self::Malformed)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Truncated => "truncated_framing",
            Self::Malformed => "malformed_framing",
            Self::UnsupportedHeAac => "unsupported_he_aac",
            Self::UnsupportedMpegTs => "unsupported_mpegts",
        }
    }
}

/// Parse an HLS VOD media playlist, resolving segment and `#EXT-X-MAP` URIs
/// against `manifest_url`.
pub(crate) fn parse_media_playlist(
    manifest_url: &str,
    body: &str,
) -> Result<HlsPlaylist, PluginError> {
    let base_url =
        Url::parse(manifest_url).map_err(|_| playlist_err("invalid HLS manifest URL"))?;
    let stripped = body.strip_prefix('\u{feff}').unwrap_or(body);
    let mut state = ParserState::new(base_url);

    for raw_line in stripped.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if !line.is_empty() {
            state.process_line(line)?;
        }
    }
    state.finish()
}

/// Locate the segment covering `offset_ms` in `O(segments)` time, returning
/// `(segment_index, actual_start_ms)` with `actual_start_ms <= offset_ms`.
pub(crate) fn seek_segment(playlist: &HlsPlaylist, offset_ms: u64) -> (usize, u64) {
    if playlist.segments.is_empty() || offset_ms == 0 {
        return (0, 0);
    }
    let target = Duration::from_millis(offset_ms);
    let last_idx = playlist.segments.len() - 1;
    let mut elapsed = Duration::ZERO;
    for (idx, seg) in playlist.segments.iter().enumerate() {
        let next = elapsed.saturating_add(seg.duration);
        if target < next || idx == last_idx {
            let start_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            return (idx, start_ms);
        }
        elapsed = next;
    }
    (0, 0)
}

/// Verify that a refreshed HLS playlist still matches the active stream's
/// container, init-map presence, segment count and cumulative timestamps.
pub(crate) fn verify_playlist_compatible(
    expected: &HlsPlaylist,
    refreshed: &HlsPlaylist,
    expected_container: HlsContainer,
    refreshed_container: HlsContainer,
) -> Result<(), PluginError> {
    if expected_container == HlsContainer::Unknown
        || refreshed_container == HlsContainer::Unknown
        || expected_container != refreshed_container
    {
        return Err(format_changed("refreshed HLS container changed"));
    }
    if expected.init_map_uri.is_some() != refreshed.init_map_uri.is_some() {
        return Err(format_changed("refreshed HLS init map presence changed"));
    }
    if expected.segments.len() != refreshed.segments.len() {
        return Err(format_changed("refreshed HLS segment count changed"));
    }
    let mut expected_cum = Duration::ZERO;
    let mut refreshed_cum = Duration::ZERO;
    for (orig, next) in expected.segments.iter().zip(&refreshed.segments) {
        expected_cum = expected_cum.saturating_add(orig.duration);
        refreshed_cum = refreshed_cum.saturating_add(next.duration);
        if expected_cum.abs_diff(refreshed_cum) > CUMULATIVE_DRIFT_TOLERANCE {
            return Err(format_changed("refreshed HLS segment timeline diverged"));
        }
    }
    Ok(())
}

/// Validate a downloaded fMP4 `#EXT-X-MAP` init segment: exact ISO-BMFF box
/// boundaries, presence of `ftyp` and `moov`, and absence of HE-AAC (`esds`).
pub(crate) fn validate_fmp4_init(bytes: &[u8]) -> Result<(), FramingError> {
    if bytes.len() < 16 {
        return Err(FramingError::Truncated);
    }
    let mut saw_ftyp = false;
    let mut saw_moov = false;
    let mut pos = 0_usize;
    while pos < bytes.len() {
        let (kind, box_len) = parse_top_level_box(bytes, pos)?;
        if kind == *b"ftyp" {
            saw_ftyp = true;
        } else if kind == *b"moov" {
            saw_moov = true;
        }
        pos = pos.checked_add(box_len).ok_or(FramingError::Malformed)?;
    }
    if !saw_ftyp || !saw_moov {
        return Err(FramingError::Malformed);
    }
    if detect_he_aac_fmp4(bytes) {
        return Err(FramingError::UnsupportedHeAac);
    }
    Ok(())
}

/// Validate a downloaded fMP4 media segment: every top-level ISO-BMFF box
/// header must align cleanly to `bytes.len()`, with at least one `moof` and
/// one `mdat` box (catching truncated `mdat` payloads and HTML error pages).
pub(crate) fn validate_fmp4_media_segment(bytes: &[u8]) -> Result<(), FramingError> {
    if bytes.len() < 16 {
        return Err(FramingError::Truncated);
    }
    let mut saw_moof = false;
    let mut saw_mdat = false;
    let mut pos = 0_usize;
    while pos < bytes.len() {
        let (kind, box_len) = parse_top_level_box(bytes, pos)?;
        if kind == *b"moof" {
            saw_moof = true;
        } else if kind == *b"mdat" {
            saw_mdat = true;
        }
        pos = pos.checked_add(box_len).ok_or(FramingError::Malformed)?;
    }
    if !saw_moof || !saw_mdat {
        return Err(FramingError::Malformed);
    }
    Ok(())
}

/// Strip RFC 8216 section 3.4 leading `ID3v2` tags from a packed-audio (`Mp3`
/// or `Adts`) HLS segment and verify the audio payload starts with a valid
/// frame sync (and is not MPEG-TS or an HTML error document).
pub(crate) fn strip_and_validate_packed_audio(
    bytes: &[u8],
    container: HlsContainer,
) -> Result<Vec<u8>, FramingError> {
    if bytes.is_empty() {
        return Err(FramingError::Truncated);
    }
    let mut slice = bytes;
    while slice.get(..3) == Some(b"ID3".as_slice()) {
        let hdr = slice.get(..10).ok_or(FramingError::Truncated)?;
        let Some(body_len) = parse_id3v2_body_len(hdr) else {
            break;
        };
        let total = 10_usize
            .checked_add(body_len)
            .ok_or(FramingError::Malformed)?;
        slice = slice.get(total..).ok_or(FramingError::Truncated)?;
    }
    if slice.is_empty() {
        return Err(FramingError::Truncated);
    }
    if is_mpeg_ts(slice) {
        return Err(FramingError::UnsupportedMpegTs);
    }
    match container {
        HlsContainer::Mp3 => {
            if !is_mp3_frame(slice) {
                return Err(FramingError::Malformed);
            }
        }
        HlsContainer::Adts => {
            validate_adts_frames(slice)?;
        }
        _ => return Err(FramingError::Malformed),
    }
    Ok(slice.to_vec())
}

fn validate_adts_frames(data: &[u8]) -> Result<(), FramingError> {
    if !is_adts_frame(data) {
        return Err(FramingError::Malformed);
    }
    let mut pos = 0_usize;
    let mut frames = 0_usize;
    while pos < data.len() {
        let rest = data.get(pos..).ok_or(FramingError::Truncated)?;
        if rest.len() < 7 {
            return Err(FramingError::Truncated);
        }
        if !is_adts_frame(rest) {
            return Err(FramingError::Malformed);
        }
        let b3 = usize::from(*rest.get(3).ok_or(FramingError::Truncated)?);
        let b4 = usize::from(*rest.get(4).ok_or(FramingError::Truncated)?);
        let b5 = usize::from(*rest.get(5).ok_or(FramingError::Truncated)?);
        let frame_len = ((b3 & 0x03) << 11) | (b4 << 3) | (b5 >> 5);
        if frame_len < 7 {
            return Err(FramingError::Malformed);
        }
        let next = pos.checked_add(frame_len).ok_or(FramingError::Malformed)?;
        if next > data.len() {
            return Err(FramingError::Truncated);
        }
        pos = next;
        frames += 1;
    }
    if frames == 0 {
        return Err(FramingError::Truncated);
    }
    Ok(())
}

fn parse_top_level_box(buf: &[u8], pos: usize) -> Result<([u8; 4], usize), FramingError> {
    let head = buf.get(pos..pos + 8).ok_or(FramingError::Truncated)?;
    let raw_size = u32::from_be_bytes([
        *head.first().ok_or(FramingError::Truncated)?,
        *head.get(1).ok_or(FramingError::Truncated)?,
        *head.get(2).ok_or(FramingError::Truncated)?,
        *head.get(3).ok_or(FramingError::Truncated)?,
    ]);
    let kind = [
        *head.get(4).ok_or(FramingError::Truncated)?,
        *head.get(5).ok_or(FramingError::Truncated)?,
        *head.get(6).ok_or(FramingError::Truncated)?,
        *head.get(7).ok_or(FramingError::Truncated)?,
    ];
    // FourCC characters in standard ISO-BMFF top-level boxes are ASCII
    // alphanumeric, space, or underscore (rejects HTML/JSON error bodies).
    if !kind
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b' ' || *b == b'_')
    {
        return Err(FramingError::Malformed);
    }
    let (hdr_len, box_len) = if raw_size == 0 {
        (8_usize, buf.len().saturating_sub(pos))
    } else if raw_size == 1 {
        let ext = buf.get(pos + 8..pos + 16).ok_or(FramingError::Truncated)?;
        let ext_size = u64::from_be_bytes([
            *ext.first().ok_or(FramingError::Truncated)?,
            *ext.get(1).ok_or(FramingError::Truncated)?,
            *ext.get(2).ok_or(FramingError::Truncated)?,
            *ext.get(3).ok_or(FramingError::Truncated)?,
            *ext.get(4).ok_or(FramingError::Truncated)?,
            *ext.get(5).ok_or(FramingError::Truncated)?,
            *ext.get(6).ok_or(FramingError::Truncated)?,
            *ext.get(7).ok_or(FramingError::Truncated)?,
        ]);
        let len = usize::try_from(ext_size).map_err(|_| FramingError::Malformed)?;
        (16_usize, len)
    } else {
        (
            8_usize,
            usize::try_from(raw_size).map_err(|_| FramingError::Malformed)?,
        )
    };
    if box_len < hdr_len {
        return Err(FramingError::Malformed);
    }
    let end = pos.checked_add(box_len).ok_or(FramingError::Malformed)?;
    if end > buf.len() {
        return Err(FramingError::Truncated);
    }
    Ok((kind, box_len))
}

fn detect_he_aac_fmp4(init_bytes: &[u8]) -> bool {
    scan_boxes_for_he_aac(init_bytes, 0)
}

fn scan_boxes_for_he_aac(buf: &[u8], depth: usize) -> bool {
    if depth >= MAX_BOX_DEPTH {
        return false;
    }
    let mut pos = 0_usize;
    while pos + 8 <= buf.len() {
        let Ok((kind, box_len)) = parse_top_level_box(buf, pos) else {
            break;
        };
        let hdr_len = if buf.get(pos..pos + 4) == Some(&[0, 0, 0, 1]) {
            16_usize
        } else {
            8_usize
        };
        let Some(payload) = buf.get(pos + hdr_len..pos + box_len) else {
            break;
        };
        let found = match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                scan_boxes_for_he_aac(payload, depth + 1)
            }
            b"stsd" => payload
                .get(8..)
                .is_some_and(|entries| scan_boxes_for_he_aac(entries, depth + 1)),
            b"mp4a" | b"enca" => payload
                .get(28..)
                .is_some_and(|children| scan_boxes_for_he_aac(children, depth + 1)),
            b"esds" => payload.get(4..).is_some_and(esds_declares_he_aac),
            _ => false,
        };
        if found {
            return true;
        }
        pos = pos.saturating_add(box_len);
    }
    false
}

fn esds_declares_he_aac(data: &[u8]) -> bool {
    let mut pos = 0_usize;
    while let Some(&tag) = data.get(pos) {
        pos += 1;
        let Some((len, next_pos)) = read_esds_len(data, pos) else {
            return false;
        };
        pos = next_pos;
        let Some(body) = data.get(pos..pos.saturating_add(len)) else {
            return false;
        };
        match tag {
            0x03 => {
                let Some(&flags) = body.get(2) else {
                    return false;
                };
                let mut inner = 3_usize;
                if (flags & 0x80) != 0 {
                    inner += 2;
                }
                if (flags & 0x40) != 0 {
                    let url_len = usize::from(body.get(inner).copied().unwrap_or(0));
                    inner += 1 + url_len;
                }
                if (flags & 0x20) != 0 {
                    inner += 2;
                }
                if body.get(inner..).is_some_and(esds_declares_he_aac) {
                    return true;
                }
            }
            0x04 => {
                if body.get(13..).is_some_and(esds_declares_he_aac) {
                    return true;
                }
            }
            0x05 => return audio_specific_config_is_he_aac(body),
            _ => {}
        }
        pos = pos.saturating_add(len);
    }
    false
}

fn read_esds_len(data: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut len: usize = 0;
    let mut pos = start;
    for _ in 0..4 {
        let &byte = data.get(pos)?;
        pos += 1;
        len = (len << 7) | usize::from(byte & 0x7F);
        if (byte & 0x80) == 0 {
            return Some((len, pos));
        }
    }
    Some((len, pos))
}

fn audio_specific_config_is_he_aac(asc: &[u8]) -> bool {
    let Some(&b0) = asc.first() else {
        return false;
    };
    let obj_type = b0 >> 3;
    if matches!(obj_type, 5 | 29) {
        return true;
    }
    if obj_type == 2 && asc.len() >= 5 {
        let b2 = u16::from(asc.get(2).copied().unwrap_or(0));
        let b3 = u16::from(asc.get(3).copied().unwrap_or(0));
        let sync_ext = (b2 << 3) | (b3 >> 5);
        let ext_obj = b3 & 0x1F;
        let sbr_present = asc.get(4).is_some_and(|&b4| (b4 & 0x80) != 0);
        if sync_ext == 0x02B7 && ext_obj == 5 && sbr_present {
            return true;
        }
    }
    false
}

fn is_mpeg_ts(data: &[u8]) -> bool {
    if data.first() != Some(&0x47) {
        return false;
    }
    if data.len() >= 189 {
        return data.get(188) == Some(&0x47);
    }
    data.len() >= 4 && data.get(1).is_some_and(|b| (b & 0x80) == 0)
}

fn is_adts_frame(data: &[u8]) -> bool {
    let (Some(&b0), Some(&b1), Some(&b2)) = (data.first(), data.get(1), data.get(2)) else {
        return false;
    };
    b0 == 0xFF && (b1 & 0xF6) == 0xF0 && ((b2 >> 2) & 0x0F) != 0x0F
}

fn is_mp3_frame(data: &[u8]) -> bool {
    let (Some(&b0), Some(&b1), Some(&b2)) = (data.first(), data.get(1), data.get(2)) else {
        return false;
    };
    let version_bits = (b1 >> 3) & 0x03;
    let layer_bits = (b1 >> 1) & 0x03;
    let bitrate_idx = (b2 >> 4) & 0x0F;
    let sample_rate_idx = (b2 >> 2) & 0x03;
    b0 == 0xFF
        && (b1 & 0xE0) == 0xE0
        && version_bits != 0x01
        && layer_bits != 0x00
        && bitrate_idx != 0x0F
        && sample_rate_idx != 0x03
}

fn parse_id3v2_body_len(header: &[u8]) -> Option<usize> {
    if header.get(..3) != Some(b"ID3".as_slice()) {
        return None;
    }
    let ver_major = *header.get(3)?;
    let ver_minor = *header.get(4)?;
    let flags = *header.get(5)?;
    if ver_major == 0xFF || ver_minor == 0xFF {
        return None;
    }
    let s0 = *header.get(6)?;
    let s1 = *header.get(7)?;
    let s2 = *header.get(8)?;
    let s3 = *header.get(9)?;
    if ((s0 | s1 | s2 | s3) & 0x80) != 0 {
        return None;
    }
    let syncsafe = (usize::from(s0) << 21)
        | (usize::from(s1) << 14)
        | (usize::from(s2) << 7)
        | usize::from(s3);
    let footer = if (flags & 0x10) != 0 { 10 } else { 0 };
    let body_len = syncsafe.checked_add(footer)?;
    (body_len <= MAX_ID3_TAG_BYTES).then_some(body_len)
}

fn canonical_init_map_key(uri: &str, range: Option<ByteRange>) -> (String, Option<ByteRange>) {
    let base = Url::parse(uri).map_or_else(
        |_| uri.split('?').next().unwrap_or(uri).to_owned(),
        |mut parsed| {
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.into()
        },
    );
    (base, range)
}

struct ParserState {
    base_url: Url,
    saw_header: bool,
    has_endlist: bool,
    media_sequence: u64,
    target_duration: Option<Duration>,
    first_init_map: Option<(String, Option<ByteRange>)>,
    current_init_map: Option<(String, Option<ByteRange>)>,
    pending_duration: Option<Duration>,
    pending_byte_range: Option<ByteRange>,
    last_byte_range_end: Option<u64>,
    segments: Vec<HlsSegment>,
    parsed_seg_urls: Vec<Url>,
    total_duration: Duration,
}

impl ParserState {
    fn new(base_url: Url) -> Self {
        Self {
            base_url,
            saw_header: false,
            has_endlist: false,
            media_sequence: 0,
            target_duration: None,
            first_init_map: None,
            current_init_map: None,
            pending_duration: None,
            pending_byte_range: None,
            last_byte_range_end: None,
            segments: Vec::new(),
            parsed_seg_urls: Vec::new(),
            total_duration: Duration::ZERO,
        }
    }

    fn process_line(&mut self, line: &str) -> Result<(), PluginError> {
        if !self.saw_header {
            if line != "#EXTM3U" {
                return Err(playlist_err("HLS playlist must begin with #EXTM3U"));
            }
            self.saw_header = true;
            return Ok(());
        }
        if line.starts_with('#') {
            self.process_tag(line)
        } else {
            self.push_segment(line)
        }
    }

    fn process_tag(&mut self, line: &str) -> Result<(), PluginError> {
        if line.starts_with("#EXT-X-STREAM-INF:") || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
        {
            return Err(playlist_err("master HLS playlists are not supported"));
        }
        if let Some(attrs) = line
            .strip_prefix("#EXT-X-KEY:")
            .or_else(|| line.strip_prefix("#EXT-X-SESSION-KEY:"))
        {
            return check_encryption_tag(attrs);
        }
        if line == "#EXT-X-DISCONTINUITY" {
            return Err(playlist_err(
                "#EXT-X-DISCONTINUITY is not supported in raw-copy HLS streams",
            ));
        }
        if line == "#EXT-X-ENDLIST" {
            self.has_endlist = true;
        } else if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            self.media_sequence = val
                .trim()
                .parse::<u64>()
                .map_err(|_| playlist_err("invalid #EXT-X-MEDIA-SEQUENCE"))?;
        } else if let Some(val) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            let secs = val
                .trim()
                .parse::<u64>()
                .map_err(|_| playlist_err("invalid #EXT-X-TARGETDURATION"))?;
            self.target_duration = Some(Duration::from_secs(secs));
        } else if let Some(attrs) = line.strip_prefix("#EXT-X-MAP:") {
            let entry = parse_map_tag(&self.base_url, attrs)?;
            if let Some(first) = &self.first_init_map {
                let first_key = canonical_init_map_key(&first.0, first.1);
                let next_key = canonical_init_map_key(&entry.0, entry.1);
                if first_key != next_key {
                    return Err(playlist_err(
                        "multiple distinct #EXT-X-MAP init segments are not supported",
                    ));
                }
            } else {
                self.first_init_map = Some(entry.clone());
            }
            self.current_init_map = Some(entry);
        } else if let Some(val) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            let span = parse_byte_range(val.trim(), self.last_byte_range_end)?;
            self.last_byte_range_end = span.end.checked_add(1);
            self.pending_byte_range = Some(span);
        } else if let Some(val) = line.strip_prefix("#EXTINF:") {
            let dur_str = val.split(',').next().unwrap_or("").trim();
            self.pending_duration = Some(parse_extinf_duration(dur_str)?);
        }
        Ok(())
    }

    fn push_segment(&mut self, uri_line: &str) -> Result<(), PluginError> {
        let Some(duration) = self.pending_duration.take() else {
            return Err(playlist_err("segment URI encountered without #EXTINF"));
        };
        if self.segments.len() >= MAX_HLS_SEGMENTS {
            return Err(playlist_err("HLS playlist exceeds maximum segment count"));
        }
        let resolved = self
            .base_url
            .join(uri_line)
            .map_err(|_| playlist_err("invalid segment URI in HLS playlist"))?;
        let (init_map_uri, init_map_byte_range) = match &self.current_init_map {
            Some((uri, span)) => (Some(uri.clone()), *span),
            None => (None, None),
        };
        self.total_duration = self.total_duration.saturating_add(duration);
        self.segments.push(HlsSegment {
            uri: resolved.to_string(),
            duration,
            byte_range: self.pending_byte_range.take(),
            init_map_uri,
            init_map_byte_range,
        });
        self.parsed_seg_urls.push(resolved);
        Ok(())
    }

    fn finish(self) -> Result<HlsPlaylist, PluginError> {
        if !self.saw_header {
            return Err(playlist_err("HLS playlist is empty"));
        }
        if !self.has_endlist {
            return Err(playlist_err(
                "live HLS playlists without #EXT-X-ENDLIST are not supported",
            ));
        }
        if self.segments.is_empty() {
            return Err(playlist_err("HLS playlist contains no segments"));
        }
        let (init_map_uri, init_map_byte_range) = match self.first_init_map {
            Some((uri, span)) => (Some(uri), span),
            None => (None, None),
        };
        let container = detect_container(&self.parsed_seg_urls, init_map_uri.is_some());
        Ok(HlsPlaylist {
            media_sequence: self.media_sequence,
            target_duration: self.target_duration,
            init_map_uri,
            init_map_byte_range,
            segments: self.segments,
            container,
            total_duration: self.total_duration,
        })
    }
}

fn check_encryption_tag(attrs_raw: &str) -> Result<(), PluginError> {
    let attrs = parse_attr_list(attrs_raw)?;
    let method = attrs
        .iter()
        .find(|(k, _)| *k == "METHOD")
        .map_or("", |(_, v)| *v);
    if method == "NONE" {
        return Ok(());
    }
    Err(PluginError::new(
        codes::UNAVAILABLE_DRM,
        "HLS playlist is encrypted and cannot be streamed",
        false,
    )
    .with_status(409))
}

fn parse_map_tag(base: &Url, attrs_raw: &str) -> Result<(String, Option<ByteRange>), PluginError> {
    let attrs = parse_attr_list(attrs_raw)?;
    let Some((_, uri_raw)) = attrs.iter().find(|(k, _)| *k == "URI") else {
        return Err(playlist_err("#EXT-X-MAP is missing required URI attribute"));
    };
    if uri_raw.is_empty() {
        return Err(playlist_err("#EXT-X-MAP URI attribute is empty"));
    }
    let resolved = base
        .join(uri_raw)
        .map_err(|_| playlist_err("invalid #EXT-X-MAP URI"))?;
    let byte_range = match attrs.iter().find(|(k, _)| *k == "BYTERANGE") {
        Some((_, br)) => Some(parse_byte_range(br, Some(0))?),
        None => None,
    };
    Ok((resolved.into(), byte_range))
}

fn parse_byte_range(spec: &str, default_offset: Option<u64>) -> Result<ByteRange, PluginError> {
    let (len_str, offset) = if let Some((len_part, off_part)) = spec.split_once('@') {
        let off = off_part
            .parse::<u64>()
            .map_err(|_| playlist_err("invalid #EXT-X-BYTERANGE offset"))?;
        (len_part, off)
    } else {
        let Some(off) = default_offset else {
            return Err(playlist_err(
                "#EXT-X-BYTERANGE omitted offset without preceding range",
            ));
        };
        (spec, off)
    };
    let length = len_str
        .parse::<u64>()
        .map_err(|_| playlist_err("invalid #EXT-X-BYTERANGE length"))?;
    if length == 0 {
        return Err(playlist_err("#EXT-X-BYTERANGE length must be positive"));
    }
    let end = offset
        .checked_add(length - 1)
        .ok_or_else(|| playlist_err("#EXT-X-BYTERANGE end overflows u64"))?;
    ByteRange::new(offset, end).ok_or_else(|| playlist_err("#EXT-X-BYTERANGE bounds are invalid"))
}

fn parse_extinf_duration(text: &str) -> Result<Duration, PluginError> {
    if text.is_empty() {
        return Err(playlist_err("#EXTINF duration is empty"));
    }
    let (whole_str, frac_str) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text, None),
    };
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err(playlist_err("#EXTINF duration has no digits"));
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(playlist_err("#EXTINF duration contains non-digit bytes"));
    }
    let secs: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| playlist_err("#EXTINF seconds value overflows"))?
    };
    if secs > MAX_SEGMENT_SECS {
        return Err(playlist_err("#EXTINF duration exceeds maximum length"));
    }
    let nanos: u32 = match frac_str {
        None | Some("") => 0,
        Some(frac) => {
            if !frac.bytes().all(|b| b.is_ascii_digit()) {
                return Err(playlist_err("#EXTINF fractional duration is not digits"));
            }
            let mut acc: u32 = 0;
            let mut scale: u32 = 100_000_000;
            for byte in frac.bytes().take(9) {
                let digit = u32::from(byte - b'0');
                acc = acc.saturating_add(digit.saturating_mul(scale));
                scale /= 10;
            }
            acc
        }
    };
    Ok(Duration::new(secs, nanos))
}

fn parse_attr_list(input: &str) -> Result<Vec<(&str, &str)>, PluginError> {
    let bytes = input.as_bytes();
    let mut pos: usize = 0;
    let mut out = Vec::new();
    while pos < bytes.len() {
        while bytes
            .get(pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b','))
        {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let key_start = pos;
        while bytes.get(pos).is_some_and(|b| *b != b'=' && *b != b',') {
            pos += 1;
        }
        let key = input.get(key_start..pos).unwrap_or("").trim();
        if key.is_empty() || bytes.get(pos) != Some(&b'=') {
            return Err(playlist_err("malformed HLS attribute list"));
        }
        pos += 1;
        let val = if bytes.get(pos) == Some(&b'"') {
            pos += 1;
            let val_start = pos;
            while bytes.get(pos).is_some_and(|b| *b != b'"') {
                pos += 1;
            }
            if bytes.get(pos) != Some(&b'"') {
                return Err(playlist_err("unterminated quoted string in HLS tag"));
            }
            let slice = input.get(val_start..pos).unwrap_or("");
            pos += 1;
            slice
        } else {
            let val_start = pos;
            while bytes.get(pos).is_some_and(|b| *b != b',') {
                pos += 1;
            }
            input.get(val_start..pos).unwrap_or("").trim()
        };
        out.push((key, val));
    }
    Ok(out)
}

fn detect_container(urls: &[Url], has_init_map: bool) -> HlsContainer {
    let mut detected: Option<HlsContainer> = None;
    let mut saw_unrecognized = false;
    for url in urls {
        let ext = url
            .path()
            .rsplit('/')
            .next()
            .and_then(|seg| seg.rsplit_once('.'))
            .map(|(_, ext)| ext);
        match (detected, ext.and_then(container_from_ext)) {
            (_, None) => saw_unrecognized = true,
            (None, Some(kind)) => detected = Some(kind),
            (Some(prev), Some(kind)) if prev != kind => return HlsContainer::Unknown,
            (Some(_), Some(_)) => {}
        }
    }
    match (detected, saw_unrecognized, has_init_map) {
        (Some(kind), false, _) => kind,
        (None | Some(HlsContainer::Fmp4), true, true) => HlsContainer::Fmp4,
        _ => HlsContainer::Unknown,
    }
}

fn container_from_ext(ext: &str) -> Option<HlsContainer> {
    if ext.eq_ignore_ascii_case("mp3") {
        Some(HlsContainer::Mp3)
    } else if ext.eq_ignore_ascii_case("aac") || ext.eq_ignore_ascii_case("adts") {
        Some(HlsContainer::Adts)
    } else if ext.eq_ignore_ascii_case("m4s")
        || ext.eq_ignore_ascii_case("mp4")
        || ext.eq_ignore_ascii_case("m4a")
        || ext.eq_ignore_ascii_case("cmfa")
    {
        Some(HlsContainer::Fmp4)
    } else if ext.eq_ignore_ascii_case("ts") || ext.eq_ignore_ascii_case("m2ts") {
        Some(HlsContainer::MpegTs)
    } else {
        None
    }
}

fn playlist_err(msg: &str) -> PluginError {
    PluginError::new(codes::DECODE, msg, false).with_status(502)
}

fn format_changed(msg: &str) -> PluginError {
    PluginError::new(codes::FORMAT_MISMATCH, msg, false).with_status(409)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: [u8; 4], body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(8 + body.len()).unwrap_or(8);
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn parses_fmp4_playlist_seeks_and_checks_compatibility() -> Result<(), PluginError> {
        let body = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-MAP:URI=\"init.mp4?Policy=a&Signature=1\"
#EXTINF:10.007800,
data000.m4s?Policy=a&Signature=1
#EXTINF:10.007800,
data001.m4s?Policy=a&Signature=1
#EXTINF:9.984580,
data002.m4s?Policy=a&Signature=1
#EXT-X-ENDLIST
";
        let pl = parse_media_playlist(
            "https://playback.media-streaming.soundcloud.cloud/x/playlist.m3u8?Signature=old",
            body,
        )?;
        assert_eq!(pl.container, HlsContainer::Fmp4);
        assert_eq!(
            pl.effective_container(HlsContainer::Fmp4)?,
            HlsContainer::Fmp4
        );
        assert_eq!(pl.segments.len(), 3);
        assert_eq!(seek_segment(&pl, 0), (0, 0));
        assert_eq!(seek_segment(&pl, 15_000), (1, 10_007));
        assert_eq!(seek_segment(&pl, 25_000), (2, 20_015));
        assert_eq!(seek_segment(&pl, 999_000), (2, 20_015));

        let refreshed_body = body.replace("Signature=1", "Signature=2");
        let refreshed = parse_media_playlist(
            "https://playback.media-streaming.soundcloud.cloud/x/playlist.m3u8?Signature=new",
            &refreshed_body,
        )?;
        verify_playlist_compatible(&pl, &refreshed, HlsContainer::Fmp4, HlsContainer::Fmp4)?;
        Ok(())
    }

    #[test]
    fn rejects_encrypted_master_and_live_playlists() {
        let base = "https://cf-hls-media.sndcdn.com/playlist/demo.m3u8";
        let enc =
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:5.0,\nseg.mp3\n#EXT-X-ENDLIST\n";
        assert_eq!(
            parse_media_playlist(base, enc).err().map(|e| e.code),
            Some(codes::UNAVAILABLE_DRM.to_owned())
        );

        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=160000\naac.m3u8\n";
        assert!(parse_media_playlist(base, master).is_err());

        let live = "#EXTM3U\n#EXTINF:5.0,\nseg.mp3\n";
        assert!(parse_media_playlist(base, live).is_err());
    }

    #[test]
    fn validates_fmp4_init_and_media_segment_box_completeness() {
        let mut init = mp4_box(*b"ftyp", b"iso5\x00\x00\x02\x00iso5");
        init.extend_from_slice(&mp4_box(*b"moov", b"dummy-moov"));
        assert_eq!(validate_fmp4_init(&init), Ok(()));

        // Truncated init box fails with Truncated.
        let truncated_init = init.get(..init.len() - 3).unwrap_or(&[]);
        assert_eq!(
            validate_fmp4_init(truncated_init),
            Err(FramingError::Truncated)
        );

        let mut seg = mp4_box(*b"styp", b"msdh");
        seg.extend_from_slice(&mp4_box(*b"moof", b"hdr"));
        seg.extend_from_slice(&mp4_box(*b"mdat", &[0xAA; 64]));
        assert_eq!(validate_fmp4_media_segment(&seg), Ok(()));

        // Truncated mdat box fails with Truncated (catches mid-segment cutoffs).
        let truncated_seg = seg.get(..seg.len() - 10).unwrap_or(&[]);
        assert_eq!(
            validate_fmp4_media_segment(truncated_seg),
            Err(FramingError::Truncated)
        );

        // HTML error page served with 200 fails with Malformed.
        assert_eq!(
            validate_fmp4_media_segment(b"<html><body>503 Service Unavailable</body></html>"),
            Err(FramingError::Malformed)
        );
    }

    #[test]
    fn strips_id3_and_validates_mp3_and_adts_segments() {
        // ID3v2 header (10 bytes) + 5 byte payload + valid MP3 frame sync.
        let mut mp3_seg = vec![b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 5, 1, 2, 3, 4, 5];
        mp3_seg.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64, 0x00, 0x00]);
        let stripped = strip_and_validate_packed_audio(&mp3_seg, HlsContainer::Mp3);
        assert_eq!(stripped, Ok(vec![0xFF, 0xFB, 0x90, 0x64, 0x00, 0x00]));

        // Truncated ID3 tag fails with Truncated.
        let bad_id3 = vec![b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 20, 1, 2];
        assert_eq!(
            strip_and_validate_packed_audio(&bad_id3, HlsContainer::Mp3),
            Err(FramingError::Truncated)
        );

        // MPEG-TS packet is rejected as UnsupportedMpegTs.
        let mut ts = vec![0_u8; 200];
        if let Some(b) = ts.first_mut() {
            *b = 0x47;
        }
        if let Some(b) = ts.get_mut(188) {
            *b = 0x47;
        }
        assert_eq!(
            strip_and_validate_packed_audio(&ts, HlsContainer::Mp3),
            Err(FramingError::UnsupportedMpegTs)
        );

        // Valid 10-byte ADTS frame: sync 0xFFF1, profile/freq 0x50, len=10 -> b3=0x80, b4=0x01, b5=0x5F.
        let adts = vec![0xFF, 0xF1, 0x50, 0x80, 0x01, 0x5F, 0xFC, 0x11, 0x22, 0x33];
        assert_eq!(
            strip_and_validate_packed_audio(&adts, HlsContainer::Adts),
            Ok(adts.clone())
        );
        let truncated_adts = adts.get(..adts.len() - 2).unwrap_or(&[]);
        assert_eq!(
            strip_and_validate_packed_audio(truncated_adts, HlsContainer::Adts),
            Err(FramingError::Truncated)
        );
    }

    #[test]
    fn playlist_debug_never_leaks_signed_urls() -> Result<(), PluginError> {
        let body = "#EXTM3U\n#EXT-X-MAP:URI=\"https://cdn.sndcdn.com/init.mp4?Signature=secret-sig\"\n#EXTINF:5.0,\nhttps://cdn.sndcdn.com/seg.m4s?Signature=secret-sig\n#EXT-X-ENDLIST\n";
        let pl = parse_media_playlist("https://cdn.sndcdn.com/p.m3u8?Signature=secret-sig", body)?;
        let dbg = format!("{pl:?}");
        assert!(!dbg.contains("secret-sig"), "{dbg}");
        Ok(())
    }
}
