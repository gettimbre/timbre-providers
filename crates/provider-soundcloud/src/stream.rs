//! Resilient HLS segment downloader, per-account playlist cache, mid-stream
//! manifest refresh, and `timed` streaming RPC for `SoundCloud`.
//!
//! Every HLS segment (and `#EXT-X-MAP` init segment) is downloaded completely
//! into a bounded buffer and verified for byte completeness (`Content-Length` /
//! `#EXT-X-BYTERANGE`) and container framing (`fmp4` ISO-BMFF boxes, `mp3` /
//! `adts` sync after `ID3v2` stripping) before a single byte is handed to the
//! host `DataWriter`. While the host exerts `WINDOW` flow-control backpressure
//! (such as browser read-ahead buffering or pause), no upstream CDN socket is
//! held open.

use crate::client::{ScHttpClient, is_transient_http_status, parse_retry_after};
use crate::codes;
use crate::expiry::now_unix_ms;
use crate::hls::{
    ByteRange, FramingError, HlsContainer, HlsPlaylist, parse_media_playlist, seek_segment,
    strip_and_validate_packed_audio, validate_fmp4_init, validate_fmp4_media_segment,
    verify_playlist_compatible,
};
use crate::locate::{ResolvedHls, ResolvedStream, resolve_hls_variant, resolve_track_stream};
use crate::model::{TrackKey, encode_track_native, parse_track_key};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use timbre_provider_sdk::{DataWriter, MAX_DATA_FRAME, PluginError, ResponseOutcome};
use ureq::Body;
use ureq::http::Response;

const CACHE_CAP: usize = 256;
const CACHE_EXPIRY_MARGIN_MS: u64 = 30_000;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_INIT_MAP_BYTES: u64 = 1024 * 1024;
const MAX_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MANIFEST_ATTEMPTS: u8 = 3;
const MAX_SEGMENT_ATTEMPTS: u8 = 4;
const MAX_MANIFEST_REFRESHES: u8 = 3;
const MAX_RETRY_AFTER_SECS: u64 = 5;
const READ_CHUNK: usize = 16_384;
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(50);

/// `(account_id, canonical_track_native, variant_id)`.
type PlaylistKey = (String, String, String);
/// `(account_id, canonical_track_native)` -> last located variant id.
type LastVariantKey = (String, String);

#[derive(Default)]
struct HlsCache {
    playlists: HashMap<PlaylistKey, (Instant, ResolvedHls)>,
    last_variant: HashMap<LastVariantKey, (Instant, String)>,
}

impl HlsCache {
    fn get(&self, account: &str, track_native: &str, pin: Option<&str>) -> Option<ResolvedHls> {
        let now_ms = now_unix_ms();
        let variant = match pin {
            Some(v) => v.to_owned(),
            None => self
                .last_variant
                .get(&(account.to_owned(), track_native.to_owned()))?
                .1
                .clone(),
        };
        let (_, entry) =
            self.playlists
                .get(&(account.to_owned(), track_native.to_owned(), variant))?;
        (entry.expires_at_ms > now_ms.saturating_add(CACHE_EXPIRY_MARGIN_MS)).then(|| entry.clone())
    }

    fn insert(&mut self, account: &str, track_native: &str, resolved: &ResolvedHls) {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let pkey = (
            account.to_owned(),
            track_native.to_owned(),
            resolved.variant.clone(),
        );
        if self.playlists.len() >= CACHE_CAP && !self.playlists.contains_key(&pkey) {
            self.playlists.retain(|_, (_, v)| {
                v.expires_at_ms > now_ms.saturating_add(CACHE_EXPIRY_MARGIN_MS)
            });
            while self.playlists.len() >= CACHE_CAP {
                let Some(oldest) = self
                    .playlists
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.playlists.remove(&oldest);
            }
        }
        self.playlists.insert(pkey, (now, resolved.clone()));

        let vkey = (account.to_owned(), track_native.to_owned());
        if self.last_variant.len() >= CACHE_CAP && !self.last_variant.contains_key(&vkey) {
            while self.last_variant.len() >= CACHE_CAP {
                let Some(oldest) = self
                    .last_variant
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.last_variant.remove(&oldest);
            }
        }
        self.last_variant
            .insert(vkey, (now, resolved.variant.clone()));
    }

    fn invalidate(&mut self, account: &str, track_native: &str) {
        self.playlists
            .retain(|(a, t, _), _| a != account || t != track_native);
        self.last_variant
            .retain(|(a, t), _| a != account || t != track_native);
    }
}

pub(crate) struct ScStreamer {
    client: Arc<ScHttpClient>,
    cache: Mutex<HlsCache>,
}

impl ScStreamer {
    pub(crate) fn new(client: Arc<ScHttpClient>) -> Self {
        Self {
            client,
            cache: Mutex::new(HlsCache::default()),
        }
    }

    fn lock_cache(&self) -> MutexGuard<'_, HlsCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn locate(
        &self,
        params: &Value,
        account_id: &str,
        oauth_token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let key = parse_track_param(params)?;
        let variant_pin = params.get("variant").and_then(Value::as_str);
        match resolve_track_stream(&self.client, &key, variant_pin, oauth_token)? {
            ResolvedStream::Http {
                url,
                format,
                variant,
                mime,
                container,
                codec,
                kbps,
                duration_ms,
                expires_at_ms,
            } => Ok(json!({
                "http": {
                    "url": url,
                    "format": format,
                    "variant": variant,
                    "mime": mime,
                    "container": container,
                    "codec": codec,
                    "bitrate_kbps": kbps,
                    "duration_ms": duration_ms,
                    "expires_at_ms": expires_at_ms
                }
            })),
            ResolvedStream::Hls(resolved) => {
                let canonical = encode_track_native(key.id, key.secret_token.as_deref());
                self.lock_cache().insert(account_id, &canonical, &resolved);
                let duration_ms = resolved
                    .duration_ms
                    .or_else(|| Some(resolved.playlist.total_duration_ms()));
                Ok(json!({
                    "timed": {
                        "mime": resolved.mime,
                        "container": resolved.container.as_str(),
                        "codec": resolved.codec,
                        "format": resolved.format,
                        "variant": resolved.variant,
                        "bitrate_kbps": resolved.kbps,
                        "duration_ms": duration_ms,
                        "seekable": true,
                        "expires_at_ms": resolved.expires_at_ms
                    }
                }))
            }
        }
    }

    pub(crate) fn timed(
        &self,
        params: &Value,
        account_id: &str,
        oauth_token: Option<&str>,
    ) -> Result<ResponseOutcome, PluginError> {
        let key = parse_track_param(params)?;
        let canonical = encode_track_native(key.id, key.secret_token.as_deref());
        let offset_ms = params.get("offset_ms").and_then(Value::as_u64).unwrap_or(0);
        let variant_pin = params.get("variant").and_then(Value::as_str);

        let cached = self.lock_cache().get(account_id, &canonical, variant_pin);
        let active = if let Some(hit) = cached {
            hit
        } else {
            let fresh = resolve_hls_variant(&self.client, &key, variant_pin, oauth_token)?;
            self.lock_cache().insert(account_id, &canonical, &fresh);
            fresh
        };

        let (start_segment, actual_start_ms) = seek_segment(&active.playlist, offset_ms);
        let mut session = HlsStreamSession {
            client: Arc::clone(&self.client),
            key,
            oauth_token: oauth_token.map(str::to_owned),
            active,
            refreshes_used: 0,
        };

        // Pre-fetch and verify the init map (for fMP4) and the starting media
        // segment before committing TimedOpenHeader, so any immediate upstream
        // failure returns a clean RPC ERR instead of a broken 200 stream.
        let init_bytes = if session.active.container == HlsContainer::Fmp4 {
            match session.download_step(start_segment, true, None) {
                Ok(bytes) => Some(bytes),
                Err(err) => {
                    self.lock_cache().invalidate(account_id, &canonical);
                    return Err(err);
                }
            }
        } else {
            None
        };
        let first_seg_bytes = match session.download_step(start_segment, false, None) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.lock_cache().invalidate(account_id, &canonical);
                return Err(err);
            }
        };

        // Update cache if manifest refreshed during open.
        if session.refreshes_used > 0 {
            self.lock_cache()
                .insert(account_id, &canonical, &session.active);
        }

        let header = json!({
            "mime": session.active.mime,
            "container": session.active.container.as_str(),
            "codec": session.active.codec,
            "actual_start_ms": actual_start_ms,
            "duration_ms": session
                .active
                .duration_ms
                .or_else(|| Some(session.active.playlist.total_duration_ms())),
            "seekable": true
        });

        Ok(ResponseOutcome::stream(Some(header), move |mut writer| {
            if let Some(init) = init_bytes.as_deref() {
                write_all_chunks(&mut writer, init)?;
            }
            write_all_chunks(&mut writer, &first_seg_bytes)?;
            let total = session.active.playlist.segments.len();
            for seg_idx in (start_segment + 1)..total {
                if writer.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let seg_bytes = session.download_step(seg_idx, false, Some(&writer))?;
                write_all_chunks(&mut writer, &seg_bytes)?;
            }
            writer.finish()
        }))
    }
}

/// Fetch and parse a VOD HLS media playlist from `manifest_url` with bounded
/// retries on transient transport/HTTP/body errors.
pub(crate) fn fetch_and_parse_manifest(
    client: &ScHttpClient,
    track_id: u64,
    manifest_url: &str,
) -> Result<HlsPlaylist, PluginError> {
    let mut last_err: Option<PluginError> = None;
    for attempt in 0_u8..MAX_MANIFEST_ATTEMPTS {
        let resp = match client.media_get(manifest_url, None) {
            Ok(r) => r,
            Err(err) => {
                if err.retryable && attempt + 1 < MAX_MANIFEST_ATTEMPTS {
                    log_hls_retry(track_id, None, 0, attempt + 1, "manifest_transport", None);
                    std::thread::sleep(segment_backoff(attempt));
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        };
        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(&resp);
        if (status == 429 || is_transient_http_status(status))
            && attempt + 1 < MAX_MANIFEST_ATTEMPTS
        {
            let delay = retry_delay(status, retry_after, attempt);
            log_hls_retry(
                track_id,
                None,
                0,
                attempt + 1,
                "manifest_http",
                Some(status),
            );
            std::thread::sleep(delay);
            last_err = Some(manifest_status_error(status, retry_after));
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(manifest_status_error(status, retry_after));
        }
        let bytes = match read_checked_body(resp, None, MAX_MANIFEST_BYTES, None) {
            Ok(b) => b,
            Err(BodyFail::Cancelled) => return Err(PluginError::cancelled()),
            Err(fail) => {
                if fail.retryable() && attempt + 1 < MAX_MANIFEST_ATTEMPTS {
                    log_hls_retry(track_id, None, 0, attempt + 1, fail.reason(), None);
                    std::thread::sleep(segment_backoff(attempt));
                    last_err = Some(fail.into_error("HLS manifest"));
                    continue;
                }
                return Err(fail.into_error("HLS manifest"));
            }
        };
        let text = String::from_utf8(bytes).map_err(|_| {
            PluginError::new(codes::DECODE, "HLS manifest is not valid UTF-8", false)
                .with_status(502)
        })?;
        return parse_media_playlist(manifest_url, &text);
    }
    Err(last_err.unwrap_or_else(|| {
        PluginError::new(codes::TRANSPORT, "HLS manifest download failed", true).with_status(502)
    }))
}

struct HlsStreamSession {
    client: Arc<ScHttpClient>,
    key: TrackKey,
    oauth_token: Option<String>,
    active: ResolvedHls,
    refreshes_used: u8,
}

impl HlsStreamSession {
    fn target(
        &self,
        seg_idx: usize,
        is_init_map: bool,
    ) -> Result<(String, Option<ByteRange>), PluginError> {
        let seg = self.active.playlist.segments.get(seg_idx).ok_or_else(|| {
            PluginError::new(
                codes::FORMAT_MISMATCH,
                "HLS segment index out of range",
                false,
            )
            .with_status(409)
        })?;
        if is_init_map {
            let uri = seg
                .init_map_uri
                .as_deref()
                .or(self.active.playlist.init_map_uri.as_deref())
                .ok_or_else(|| {
                    PluginError::new(
                        codes::FORMAT_MISMATCH,
                        "fMP4 HLS stream is missing #EXT-X-MAP init segment",
                        false,
                    )
                    .with_status(409)
                })?;
            let range = seg
                .init_map_byte_range
                .or(self.active.playlist.init_map_byte_range);
            Ok((uri.to_owned(), range))
        } else {
            Ok((seg.uri.clone(), seg.byte_range))
        }
    }

    fn refresh_manifest(&mut self, seg_idx: usize, trigger_status: u16) -> Result<(), PluginError> {
        if self.refreshes_used >= MAX_MANIFEST_REFRESHES {
            return Err(PluginError::new(
                codes::HTTP,
                format!("HLS segment rejected with HTTP {trigger_status} after manifest refreshes"),
                true,
            )
            .with_status(502));
        }
        self.refreshes_used = self.refreshes_used.saturating_add(1);
        let total = self.active.playlist.segments.len();
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=info event=hls_manifest_refresh track={} segment={}/{} trigger_status={} refresh={}/{}",
            self.key.id,
            seg_idx,
            total,
            trigger_status,
            self.refreshes_used,
            MAX_MANIFEST_REFRESHES
        );
        let fresh = resolve_hls_variant(
            &self.client,
            &self.key,
            Some(&self.active.variant),
            self.oauth_token.as_deref(),
        )?;
        verify_playlist_compatible(
            &self.active.playlist,
            &fresh.playlist,
            self.active.container,
            fresh.container,
        )?;
        self.active = fresh;
        Ok(())
    }

    /// Download and fully validate one HLS init map or media segment.
    /// Never returns partial or malformed audio bytes.
    fn download_step(
        &mut self,
        seg_idx: usize,
        is_init_map: bool,
        writer: Option<&DataWriter>,
    ) -> Result<Vec<u8>, PluginError> {
        let mut attempt = 0_u8;
        let mut last_err: Option<PluginError> = None;

        while attempt < MAX_SEGMENT_ATTEMPTS {
            if is_cancelled(writer) {
                return Err(PluginError::cancelled());
            }
            let total = self.active.playlist.segments.len();
            match self.attempt_step_once(seg_idx, is_init_map, attempt, writer)? {
                StepOutcome::Ready(bytes) => return Ok(bytes),
                StepOutcome::Refreshed => {}
                StepOutcome::Retry { delay, err } => {
                    attempt += 1;
                    if attempt >= MAX_SEGMENT_ATTEMPTS {
                        log_hls_failure(self.key.id, seg_idx, total, attempt, "exhausted", None);
                        return Err(err);
                    }
                    sleep_cancellable(delay, writer)?;
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            PluginError::new(codes::TRANSPORT, "HLS segment download failed", true).with_status(502)
        }))
    }

    fn attempt_step_once(
        &mut self,
        seg_idx: usize,
        is_init_map: bool,
        attempt_zero_based: u8,
        writer: Option<&DataWriter>,
    ) -> Result<StepOutcome, PluginError> {
        let kind_label = if is_init_map {
            "HLS init segment"
        } else {
            "HLS media segment"
        };
        let total = self.active.playlist.segments.len();
        let next_attempt = attempt_zero_based + 1;
        let (uri, byte_range) = self.target(seg_idx, is_init_map)?;

        let resp = match self
            .client
            .media_get(&uri, byte_range.map(|r| (r.start, r.end)))
        {
            Ok(r) => r,
            Err(err) if err.retryable => {
                log_hls_retry(
                    self.key.id,
                    Some(seg_idx),
                    total,
                    next_attempt,
                    "segment_transport",
                    None,
                );
                return Ok(StepOutcome::Retry {
                    delay: segment_backoff(attempt_zero_based),
                    err,
                });
            }
            Err(err) => {
                log_hls_failure(
                    self.key.id,
                    seg_idx,
                    total,
                    next_attempt,
                    "segment_transport",
                    None,
                );
                return Err(err);
            }
        };

        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(&resp);
        if matches!(status, 401 | 403 | 410) {
            drop(resp);
            return self.handle_expired_segment(seg_idx, total, next_attempt, kind_label, status);
        }
        if status == 429 || is_transient_http_status(status) {
            drop(resp);
            log_hls_retry(
                self.key.id,
                Some(seg_idx),
                total,
                next_attempt,
                "segment_http",
                Some(status),
            );
            return Ok(StepOutcome::Retry {
                delay: retry_delay(status, retry_after, attempt_zero_based),
                err: segment_status_error(kind_label, status, retry_after),
            });
        }
        if !matches!(status, 200 | 206) {
            log_hls_failure(
                self.key.id,
                seg_idx,
                total,
                next_attempt,
                "segment_status",
                Some(status),
            );
            return Err(segment_status_error(kind_label, status, retry_after));
        }

        self.read_and_validate_segment(
            resp,
            byte_range,
            seg_idx,
            is_init_map,
            attempt_zero_based,
            writer,
        )
    }

    fn handle_expired_segment(
        &mut self,
        seg_idx: usize,
        total: usize,
        next_attempt: u8,
        kind_label: &str,
        status: u16,
    ) -> Result<StepOutcome, PluginError> {
        if self.refreshes_used < MAX_MANIFEST_REFRESHES {
            self.refresh_manifest(seg_idx, status)?;
            return Ok(StepOutcome::Refreshed);
        }
        log_hls_failure(
            self.key.id,
            seg_idx,
            total,
            next_attempt,
            "segment_expired",
            Some(status),
        );
        Err(PluginError::new(
            codes::HTTP,
            format!("{kind_label} expired (HTTP {status}) after manifest refreshes"),
            true,
        )
        .with_status(502))
    }

    fn read_and_validate_segment(
        &self,
        resp: Response<Body>,
        byte_range: Option<ByteRange>,
        seg_idx: usize,
        is_init_map: bool,
        attempt_zero_based: u8,
        writer: Option<&DataWriter>,
    ) -> Result<StepOutcome, PluginError> {
        let max_bytes = if is_init_map {
            MAX_INIT_MAP_BYTES
        } else {
            MAX_SEGMENT_BYTES
        };
        let kind_label = if is_init_map {
            "HLS init segment"
        } else {
            "HLS media segment"
        };
        let total = self.active.playlist.segments.len();
        let next_attempt = attempt_zero_based + 1;

        let raw_bytes = match read_checked_body(resp, byte_range, max_bytes, writer) {
            Ok(b) => b,
            Err(BodyFail::Cancelled) => return Err(PluginError::cancelled()),
            Err(fail) if fail.retryable() => {
                log_hls_body_retry(self.key.id, seg_idx, total, next_attempt, &fail);
                return Ok(StepOutcome::Retry {
                    delay: segment_backoff(attempt_zero_based),
                    err: fail.into_error(kind_label),
                });
            }
            Err(fail) => {
                log_hls_failure(
                    self.key.id,
                    seg_idx,
                    total,
                    next_attempt,
                    fail.reason(),
                    None,
                );
                return Err(fail.into_error(kind_label));
            }
        };

        match validate_segment_bytes(raw_bytes, self.active.container, is_init_map) {
            Ok(clean) => Ok(StepOutcome::Ready(clean)),
            Err(framing) if framing.retryable() => {
                log_hls_retry(
                    self.key.id,
                    Some(seg_idx),
                    total,
                    next_attempt,
                    framing.label(),
                    None,
                );
                Ok(StepOutcome::Retry {
                    delay: segment_backoff(attempt_zero_based),
                    err: framing_to_error(kind_label, framing),
                })
            }
            Err(framing) => {
                log_hls_failure(
                    self.key.id,
                    seg_idx,
                    total,
                    next_attempt,
                    framing.label(),
                    None,
                );
                Err(framing_to_error(kind_label, framing))
            }
        }
    }
}

enum StepOutcome {
    Ready(Vec<u8>),
    Refreshed,
    Retry { delay: Duration, err: PluginError },
}

fn validate_segment_bytes(
    bytes: Vec<u8>,
    container: HlsContainer,
    is_init_map: bool,
) -> Result<Vec<u8>, FramingError> {
    match (container, is_init_map) {
        (HlsContainer::Fmp4, true) => {
            validate_fmp4_init(&bytes)?;
            Ok(bytes)
        }
        (HlsContainer::Fmp4, false) => {
            validate_fmp4_media_segment(&bytes)?;
            Ok(bytes)
        }
        (HlsContainer::Mp3 | HlsContainer::Adts, false) => {
            strip_and_validate_packed_audio(&bytes, container)
        }
        _ => Err(FramingError::Malformed),
    }
}

fn framing_to_error(kind_label: &str, framing: FramingError) -> PluginError {
    match framing {
        FramingError::Truncated => PluginError::new(
            codes::SHORT_BODY,
            format!("{kind_label} was truncated before box/frame boundary"),
            true,
        )
        .with_status(502),
        FramingError::Malformed => PluginError::new(
            codes::DECODE,
            format!("{kind_label} had invalid audio container framing"),
            true,
        )
        .with_status(502),
        FramingError::UnsupportedHeAac => PluginError::new(
            codes::FORMAT_MISMATCH,
            "HLS fMP4 stream uses unsupported HE-AAC encoding",
            false,
        )
        .with_status(409),
        FramingError::UnsupportedMpegTs => PluginError::new(
            codes::FORMAT_MISMATCH,
            "HLS segment is MPEG-TS, which is unsupported for raw copy",
            false,
        )
        .with_status(409),
    }
}

enum BodyFail {
    Cancelled,
    Io,
    Empty,
    TooLarge,
    Truncated { received: u64, expected: u64 },
}

impl BodyFail {
    const fn retryable(&self) -> bool {
        matches!(self, Self::Io | Self::Empty | Self::Truncated { .. })
    }

    const fn reason(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Io => "body_read_error",
            Self::Empty => "empty_body",
            Self::TooLarge => "body_too_large",
            Self::Truncated { .. } => "truncated_body",
        }
    }

    fn into_error(self, kind_label: &str) -> PluginError {
        match self {
            Self::Cancelled => PluginError::cancelled(),
            Self::Io => {
                PluginError::new(codes::BODY, format!("{kind_label} read interrupted"), true)
                    .with_status(502)
            }
            Self::Empty => PluginError::new(
                codes::SHORT_BODY,
                format!("{kind_label} returned an empty body"),
                true,
            )
            .with_status(502),
            Self::TooLarge => PluginError::new(
                codes::BODY,
                format!("{kind_label} exceeded safety size cap"),
                false,
            )
            .with_status(502),
            Self::Truncated { received, expected } => PluginError::new(
                codes::SHORT_BODY,
                format!("{kind_label} truncated ({received} of {expected} bytes)"),
                true,
            )
            .with_status(502),
        }
    }
}

fn read_checked_body(
    resp: Response<Body>,
    byte_range: Option<ByteRange>,
    max_bytes: u64,
    writer: Option<&DataWriter>,
) -> Result<Vec<u8>, BodyFail> {
    let status = resp.status().as_u16();
    let declared_len = parse_content_length(&resp);
    let expected_range_len = match byte_range {
        Some(br) => Some(br.len().ok_or(BodyFail::TooLarge)?),
        None => None,
    };
    check_declared_bounds(expected_range_len, declared_len, max_bytes)?;

    let skip = match (byte_range, status) {
        (Some(br), 200) => br.start,
        _ => 0,
    };
    let mut reader = resp.into_body().into_reader();
    if skip > 0 {
        let skipped = std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink())
            .map_err(|_| BodyFail::Io)?;
        if skipped < skip {
            return Err(BodyFail::Truncated {
                received: skipped,
                expected: skip,
            });
        }
    }

    let cap_limit = expected_range_len.unwrap_or(max_bytes);
    let initial_cap = usize::try_from(
        expected_range_len
            .or(declared_len)
            .unwrap_or(READ_CHUNK as u64)
            .min(cap_limit)
            .min(512 * 1024),
    )
    .unwrap_or(READ_CHUNK);
    let mut out = Vec::with_capacity(initial_cap);
    let mut buf = [0_u8; READ_CHUNK];

    loop {
        if is_cancelled(writer) {
            return Err(BodyFail::Cancelled);
        }
        let Some(to_read) = next_read_len(out.len(), expected_range_len) else {
            break;
        };
        let slot = buf.get_mut(..to_read).ok_or(BodyFail::Io)?;
        let n = match reader.read(slot) {
            Ok(n) => n,
            Err(io_err) if io_err.kind() == std::io::ErrorKind::UnexpectedEof => {
                if let Some(expected) = expected_range_len.or(declared_len) {
                    return Err(BodyFail::Truncated {
                        received: u64::try_from(out.len()).unwrap_or(u64::MAX),
                        expected,
                    });
                }
                return Err(BodyFail::Io);
            }
            Err(_) => return Err(BodyFail::Io),
        };
        if n == 0 {
            break;
        }
        if u64::try_from(out.len().saturating_add(n)).unwrap_or(u64::MAX) > max_bytes {
            return Err(BodyFail::TooLarge);
        }
        out.extend_from_slice(slot.get(..n).ok_or(BodyFail::Io)?);
    }

    verify_complete_len(&out, expected_range_len, declared_len)?;
    Ok(out)
}

fn check_declared_bounds(
    expected_range_len: Option<u64>,
    declared_len: Option<u64>,
    max_bytes: u64,
) -> Result<(), BodyFail> {
    if expected_range_len.is_some_and(|exp| exp > max_bytes) {
        return Err(BodyFail::TooLarge);
    }
    if expected_range_len.is_none() && declared_len.is_some_and(|decl| decl > max_bytes) {
        return Err(BodyFail::TooLarge);
    }
    Ok(())
}

fn next_read_len(have: usize, expected_range_len: Option<u64>) -> Option<usize> {
    let Some(exp) = expected_range_len else {
        return Some(READ_CHUNK);
    };
    let got = u64::try_from(have).unwrap_or(u64::MAX);
    if got >= exp {
        return None;
    }
    Some(
        usize::try_from(exp - got)
            .unwrap_or(READ_CHUNK)
            .min(READ_CHUNK),
    )
}

fn verify_complete_len(
    out: &[u8],
    expected_range_len: Option<u64>,
    declared_len: Option<u64>,
) -> Result<(), BodyFail> {
    let got = u64::try_from(out.len()).unwrap_or(u64::MAX);
    if let Some(expected) = expected_range_len.or(declared_len)
        && got != expected
    {
        return Err(BodyFail::Truncated {
            received: got,
            expected,
        });
    }
    if out.is_empty() {
        return Err(BodyFail::Empty);
    }
    Ok(())
}

fn write_all_chunks(writer: &mut DataWriter, bytes: &[u8]) -> Result<(), PluginError> {
    let max_frame = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384);
    for chunk in bytes.chunks(max_frame) {
        if writer.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        writer.write_chunk(chunk)?;
    }
    Ok(())
}

fn parse_track_param(params: &Value) -> Result<TrackKey, PluginError> {
    let raw_id = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
    parse_track_key(raw_id)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid track id `{raw_id}`")))
}

fn parse_content_length(resp: &Response<Body>) -> Option<u64> {
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
}

const fn segment_backoff(attempt_zero_based: u8) -> Duration {
    match attempt_zero_based {
        0 => Duration::from_millis(150),
        1 => Duration::from_millis(400),
        _ => Duration::from_millis(1_000),
    }
}

fn retry_delay(status: u16, retry_after: Option<u64>, attempt_zero_based: u8) -> Duration {
    if status == 429
        && let Some(secs) = retry_after
    {
        return Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS));
    }
    segment_backoff(attempt_zero_based)
}

fn is_cancelled(writer: Option<&DataWriter>) -> bool {
    writer.is_some_and(DataWriter::is_cancelled)
}

fn sleep_cancellable(total: Duration, writer: Option<&DataWriter>) -> Result<(), PluginError> {
    let deadline = Instant::now() + total;
    loop {
        if is_cancelled(writer) {
            return Err(PluginError::cancelled());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(());
        }
        std::thread::sleep(rem.min(CANCEL_POLL_SLICE));
    }
}

fn manifest_status_error(status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        404 => PluginError::not_found("HLS manifest was not found on CDN"),
        429 => PluginError::new(
            codes::RATE_LIMITED,
            match retry_after {
                Some(s) => format!("SoundCloud CDN rate limited manifest; retry after {s}s"),
                None => "SoundCloud CDN rate limited manifest".to_owned(),
            },
            true,
        )
        .with_status(429),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "stream blocked in this region",
            false,
        )
        .with_status(451),
        other => PluginError::new(
            codes::HTTP,
            format!("SoundCloud CDN returned HTTP {other} for HLS manifest"),
            other >= 500 || other == 408 || matches!(other, 401 | 403 | 410),
        )
        .with_status(502),
    }
}

fn segment_status_error(kind_label: &str, status: u16, retry_after: Option<u64>) -> PluginError {
    match status {
        404 => PluginError::not_found(format!("{kind_label} was not found on CDN")),
        429 => PluginError::new(
            codes::RATE_LIMITED,
            match retry_after {
                Some(s) => format!("SoundCloud CDN rate limited {kind_label}; retry after {s}s"),
                None => format!("SoundCloud CDN rate limited {kind_label}"),
            },
            true,
        )
        .with_status(429),
        451 => PluginError::new(
            codes::UNAVAILABLE_GEO,
            "stream blocked in this region",
            false,
        )
        .with_status(451),
        other => PluginError::new(
            codes::HTTP,
            format!("{kind_label} returned HTTP {other}"),
            other >= 500 || other == 408,
        )
        .with_status(502),
    }
}

fn log_hls_retry(
    track_id: u64,
    seg_idx: Option<usize>,
    total: usize,
    attempt: u8,
    reason: &str,
    status: Option<u16>,
) {
    match (seg_idx, status) {
        (Some(idx), Some(code)) => {
            let _ = writeln!(
                std::io::stderr(),
                "provider-soundcloud: level=warn event=hls_segment_retry track={track_id} segment={idx}/{total} attempt={attempt}/{MAX_SEGMENT_ATTEMPTS} status={code} reason={reason}"
            );
        }
        (Some(idx), None) => {
            let _ = writeln!(
                std::io::stderr(),
                "provider-soundcloud: level=warn event=hls_segment_retry track={track_id} segment={idx}/{total} attempt={attempt}/{MAX_SEGMENT_ATTEMPTS} reason={reason}"
            );
        }
        (None, Some(code)) => {
            let _ = writeln!(
                std::io::stderr(),
                "provider-soundcloud: level=warn event=hls_manifest_retry track={track_id} attempt={attempt}/{MAX_MANIFEST_ATTEMPTS} status={code} reason={reason}"
            );
        }
        (None, None) => {
            let _ = writeln!(
                std::io::stderr(),
                "provider-soundcloud: level=warn event=hls_manifest_retry track={track_id} attempt={attempt}/{MAX_MANIFEST_ATTEMPTS} reason={reason}"
            );
        }
    }
}

fn log_hls_body_retry(track_id: u64, seg_idx: usize, total: usize, attempt: u8, fail: &BodyFail) {
    match fail {
        BodyFail::Truncated { received, expected } => {
            let _ = writeln!(
                std::io::stderr(),
                "provider-soundcloud: level=warn event=hls_segment_retry track={track_id} segment={seg_idx}/{total} attempt={attempt}/{MAX_SEGMENT_ATTEMPTS} reason=truncated_body received={received} expected={expected}"
            );
        }
        other => {
            log_hls_retry(
                track_id,
                Some(seg_idx),
                total,
                attempt,
                other.reason(),
                None,
            );
        }
    }
}

fn log_hls_failure(
    track_id: u64,
    seg_idx: usize,
    total: usize,
    attempts: u8,
    reason: &str,
    status: Option<u16>,
) {
    if let Some(code) = status {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=error event=hls_segment_failed track={track_id} segment={seg_idx}/{total} attempts={attempts} status={code} reason={reason}"
        );
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "provider-soundcloud: level=error event=hls_segment_failed track={track_id} segment={seg_idx}/{total} attempts={attempts} reason={reason}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hls::HlsSegment;

    fn sample_resolved(variant: &str, expires_at_ms: u64) -> ResolvedHls {
        ResolvedHls {
            variant: variant.to_owned(),
            format: format!("fmt_{variant}"),
            mime: "audio/mp4",
            container: HlsContainer::Fmp4,
            codec: "aac",
            kbps: 160,
            duration_ms: Some(20_000),
            expires_at_ms,
            playlist: HlsPlaylist {
                media_sequence: 0,
                target_duration: Some(Duration::from_secs(10)),
                init_map_uri: Some("https://cdn.sndcdn.com/init.mp4?Signature=secret".to_owned()),
                init_map_byte_range: None,
                segments: vec![HlsSegment {
                    uri: "https://cdn.sndcdn.com/data000.m4s?Signature=secret".to_owned(),
                    duration: Duration::from_secs(10),
                    byte_range: None,
                    init_map_uri: Some(
                        "https://cdn.sndcdn.com/init.mp4?Signature=secret".to_owned(),
                    ),
                    init_map_byte_range: None,
                }],
                container: HlsContainer::Fmp4,
                total_duration: Duration::from_secs(10),
            },
        }
    }

    #[test]
    fn hls_cache_is_account_isolated_expiry_checked_and_capped() {
        let mut cache = HlsCache::default();
        let fresh = now_unix_ms() + 120_000;
        let resolved = sample_resolved("hls_aac_160", fresh);
        cache.insert("acct-1", "t.101", &resolved);

        assert!(cache.get("acct-1", "t.101", None).is_some());
        assert!(cache.get("acct-1", "t.101", Some("hls_aac_160")).is_some());
        assert!(cache.get("acct-2", "t.101", None).is_none());
        assert!(cache.get("", "t.101", None).is_none());

        // Almost-expired entry is treated as stale.
        let expiring = sample_resolved("hls_aac_160", now_unix_ms() + 1_000);
        cache.insert("acct-1", "t.102", &expiring);
        assert!(cache.get("acct-1", "t.102", None).is_none());

        // Cap enforcement.
        for i in 0..(CACHE_CAP + 20) {
            cache.insert("acct-1", &format!("t.{i}"), &resolved);
        }
        assert!(cache.playlists.len() <= CACHE_CAP);
        assert!(cache.last_variant.len() <= CACHE_CAP);
    }
}
