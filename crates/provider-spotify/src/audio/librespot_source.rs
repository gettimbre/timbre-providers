//! librespot-backed audio: one AP session per linked account (librespot client id,
//! OAuth access token with the `streaming` scope), Ogg Vorbis file selection
//! (320 > 160 > 96 kbps), and AES-CTR decrypted random access through
//! `AudioDecrypt<AudioFile>`. Downloads are spooled by librespot into temp
//! files, never whole-track buffers.

use super::{AudioHandle, AudioSource};
use crate::bounded::MAX_ACCOUNTS;
use crate::codes;
use librespot_audio::{AudioDecrypt, AudioFile};
use librespot_core::authentication::Credentials;
use librespot_core::error::ErrorKind;
use librespot_core::{Session, SessionConfig, SpotifyId, SpotifyUri};
use librespot_metadata::Metadata;
use librespot_metadata::audio::{AudioFileFormat, AudioItem};
use librespot_metadata::availability::UnavailabilityReason;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;
use tokio::runtime::Runtime;

const VORBIS_PREFERENCE: [(AudioFileFormat, &str, u32); 3] = [
    (AudioFileFormat::OGG_VORBIS_320, "ogg_vorbis_320", 320),
    (AudioFileFormat::OGG_VORBIS_160, "ogg_vorbis_160", 160),
    (AudioFileFormat::OGG_VORBIS_96, "ogg_vorbis_96", 96),
];

const AP_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) struct LibrespotSource {
    rt: Runtime,
    client_id: String,
    proxy: Option<url::Url>,
    sessions: Mutex<Sessions>,
}

/// Cached sessions with the time of their last use.
type Sessions = HashMap<String, (Arc<Lease>, Instant)>;

/// A session shared by the cache, running requests and open streams. It shuts
/// down with its last user, so leaving the cache does not cut a stream.
struct Lease(Session);

impl Deref for Lease {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

struct LibrespotHandle {
    _session: Arc<Lease>,
    file: Mutex<AudioDecrypt<AudioFile>>,
    size: u64,
    format: &'static str,
    kbps: u32,
    duration_ms: u64,
}

impl LibrespotSource {
    pub(crate) fn new(client_id: String, proxy: Option<&str>) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("librespot")
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?;
        let proxy = proxy
            .map(url::Url::parse)
            .transpose()
            .map_err(|e| format!("invalid TIMBRE_PROXY_URL: {e}"))?;
        Ok(Self {
            rt,
            client_id,
            proxy,
            sessions: Mutex::new(HashMap::new()),
        })
    }

    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Two first requests for one account may both connect; the later
    /// session replaces the earlier.
    fn session(&self, account_id: &str, token: &str) -> Result<Arc<Lease>, PluginError> {
        if let Some((s, used_at)) = self.sessions().get_mut(account_id)
            && !s.is_invalid()
        {
            *used_at = Instant::now();
            return Ok(Arc::clone(s));
        }
        let session = self.connect(token)?;
        self.keep(account_id.to_owned(), Arc::clone(&session));
        Ok(session)
    }

    fn keep(&self, account: String, session: Arc<Lease>) {
        let evicted = keep(&mut self.sessions(), account, session);
        // Dropped after the map lock is released: the last user shuts down.
        drop(evicted);
    }

    fn drop_session(&self, account_id: &str, stale: &Arc<Lease>) {
        let evicted = {
            let mut sessions = self.sessions();
            if sessions
                .get(account_id)
                .is_some_and(|(cur, _)| Arc::ptr_eq(cur, stale))
            {
                sessions.remove(account_id).map(|(s, _)| s)
            } else {
                None
            }
        };
        drop(evicted);
    }

    fn open_on_session(
        &self,
        session: Arc<Lease>,
        track_id: &str,
        id: SpotifyId,
    ) -> Result<LibrespotHandle, OpenAttemptError> {
        let track_id_owned = track_id.to_owned();
        self.block_on("audio open", async move {
            let item = AudioItem::get_file(&session, SpotifyUri::Track { id })
                .await
                .map_err(|e| OpenAttemptError::Other(fail("track metadata", &e)))?;
            item.availability.map_err(|reason| {
                log(&format!(
                    "librespot track {track_id_owned} unavailable: {reason:?}"
                ));
                OpenAttemptError::Other(unavailability(reason))
            })?;
            let duration_ms = u64::from(item.duration_ms);
            let Some((format, file_id, kbps)) = VORBIS_PREFERENCE
                .iter()
                .find_map(|(f, name, kbps)| item.files.get(f).map(|id| ((*name), *id, *kbps)))
            else {
                let mut formats: Vec<String> =
                    item.files.keys().map(|f| format!("{f:?}")).collect();
                formats.sort();
                log(&format!(
                    "librespot track {track_id_owned}: no Vorbis file in [{}]",
                    formats.join(",")
                ));
                return Err(OpenAttemptError::Other(if item.files.is_empty() {
                    unavailable(codes::UNAVAILABLE_REMOVED, "track has no audio files", 409)
                } else {
                    unavailable(
                        codes::UNAVAILABLE_DRM,
                        "only non-Vorbis protected formats are offered",
                        409,
                    )
                }));
            };
            let bytes_per_second = usize::try_from(kbps * 125).unwrap_or(40_000);
            // A refused key drops the CDN open still in flight.
            let key = async {
                session.audio_key().request(id, file_id).await.map_err(|e| {
                    log(&format!("librespot audio key failed: {:?}: {e}", e.kind));
                    let err = key_error(e.kind, &e.to_string());
                    if e.kind == ErrorKind::Unavailable {
                        OpenAttemptError::KeyUnavailable(err)
                    } else {
                        OpenAttemptError::Other(err)
                    }
                })
            };
            let file = async {
                AudioFile::open(&session, file_id, bytes_per_second)
                    .await
                    .map_err(|e| OpenAttemptError::Other(fail("AudioFile::open", &e)))
            };
            let (key, file) = tokio::try_join!(key, file)?;
            let controller = file
                .get_stream_loader_controller()
                .map_err(|e| OpenAttemptError::Other(fail("stream loader", &e)))?;
            controller.set_random_access_mode();
            let size = u64::try_from(controller.len()).unwrap_or(0);
            Ok(LibrespotHandle {
                _session: session,
                file: Mutex::new(AudioDecrypt::new(Some(key), file)),
                size,
                format,
                kbps,
                duration_ms,
            })
        })
        .map_err(OpenAttemptError::Other)?
    }

    fn connect(&self, token: &str) -> Result<Arc<Lease>, PluginError> {
        let mut cfg = SessionConfig::default();
        cfg.client_id.clone_from(&self.client_id);
        cfg.proxy.clone_from(&self.proxy);
        let creds = Credentials::with_access_token(token);
        let session = self.block_on("AP login", async move {
            let session = Session::new(cfg, None);
            session.connect(creds, false).await.map(|()| session)
        })?;
        let session = session.map_err(|e| fail("AP login", &e))?;
        Ok(Arc::new(Lease(session)))
    }

    fn block_on<F: Future>(&self, step: &str, fut: F) -> Result<F::Output, PluginError> {
        self.rt
            .block_on(async { tokio::time::timeout(AP_TIMEOUT, fut).await })
            .map_err(|_| {
                log(&format!("librespot {step} timed out"));
                PluginError::new(
                    codes::UPSTREAM_TIMEOUT,
                    "Spotify access point did not answer in time",
                    true,
                )
                .with_status(504)
            })
    }
}

enum OpenAttemptError {
    KeyUnavailable(PluginError),
    Other(PluginError),
}

impl AudioSource for LibrespotSource {
    fn open(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Arc<dyn AudioHandle>, PluginError> {
        let id = SpotifyId::from_base62(track_id)
            .map_err(|_| PluginError::invalid_request("bad track id"))?;
        let session = self.session(account_id, access_token)?;
        let handle = match self.open_on_session(Arc::clone(&session), track_id, id) {
            Ok(handle) => handle,
            // An AP audio key refusal can be a transient glitch on a stale
            // session; reconnect once and retry. If the retry also refuses the
            // key, return `unavailable.key` (409) so the server triggers Smart
            // Source Fallback without tripping Spotify's circuit breaker or
            // reporting a scary unsupported-DRM error.
            Err(OpenAttemptError::KeyUnavailable(first_err)) => {
                log(&format!(
                    "librespot audio key unavailable for {track_id} (account {account_id}): {} {}; reconnecting and retrying once",
                    first_err.code, first_err.message
                ));
                self.drop_session(account_id, &session);
                let fresh = self.connect(access_token)?;
                self.keep(account_id.to_owned(), Arc::clone(&fresh));
                match self.open_on_session(fresh, track_id, id) {
                    Ok(handle) => handle,
                    Err(OpenAttemptError::KeyUnavailable(retry_err)) => {
                        log(&format!(
                            "librespot audio key still unavailable after retry for {track_id} (account {account_id}): {} {}; isolating as unavailable.key",
                            retry_err.code, retry_err.message
                        ));
                        return Err(key_unavailable_after_retry());
                    }
                    Err(OpenAttemptError::Other(e)) => return Err(e),
                }
            }
            Err(OpenAttemptError::Other(e)) => return Err(e),
        };
        Ok(Arc::new(handle))
    }

    fn track_meta(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<crate::model::Track, PluginError> {
        let session = self.session(account_id, access_token)?;
        let id = SpotifyId::from_base62(track_id)
            .map_err(|_| PluginError::invalid_request("bad track id"))?;
        let track = self
            .block_on(
                "track metadata",
                librespot_metadata::Track::get(&session, &SpotifyUri::Track { id }),
            )?
            .map_err(|e| fail("track metadata", &e))?;
        Ok(super::librespot_meta::to_model(track_id, &track))
    }

    /// AP login answers with the canonical username, which is the Web API
    /// user id; the session is kept for the first playback.
    fn user_id(&self, access_token: &str) -> Result<String, PluginError> {
        let session = self.connect(access_token)?;
        let user = session.username();
        if user.is_empty() {
            return Err(PluginError::new(
                codes::UPSTREAM_LIBRESPOT,
                "access point returned no username",
                true,
            )
            .with_status(502));
        }
        self.keep(format!("sp-{user}"), session);
        Ok(user)
    }

    fn apollo_station(
        &self,
        account_id: &str,
        access_token: &str,
        context_uri: &str,
        count: usize,
        prev_tracks: &[String],
    ) -> Result<super::RadioBatch, PluginError> {
        let session = self.session(account_id, access_token)?;
        let prev_ids: Vec<SpotifyId> = prev_tracks
            .iter()
            .filter_map(|id| SpotifyId::from_base62(id).ok())
            .collect();
        let ctx = context_uri.to_owned();
        let bytes = self
            .block_on("apollo station", async move {
                session
                    .spclient()
                    .get_apollo_station("stations", &ctx, Some(count), prev_ids, true)
                    .await
            })?
            .map_err(|e| fail("apollo station", &e))?;
        let val: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
            codes::upstream(
                codes::UPSTREAM_DECODE,
                "invalid apollo station JSON",
                e,
                false,
            )
        })?;
        Ok(super::parse_radio_batch(&val))
    }

    fn radio_next_page(
        &self,
        account_id: &str,
        access_token: &str,
        next_page_uri: &str,
    ) -> Result<super::RadioBatch, PluginError> {
        if !super::is_safe_radio_next(next_page_uri) {
            return Err(PluginError::invalid_request("invalid radio next_page_uri"));
        }
        let session = self.session(account_id, access_token)?;
        let uri = next_page_uri.to_owned();
        let bytes = self
            .block_on("radio next page", async move {
                session.spclient().get_next_page(&uri).await
            })?
            .map_err(|e| fail("radio next page", &e))?;
        let val: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
            codes::upstream(codes::UPSTREAM_DECODE, "invalid radio page JSON", e, false)
        })?;
        Ok(super::parse_radio_batch(&val))
    }

    fn radio_for_track(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Option<String>, PluginError> {
        let session = self.session(account_id, access_token)?;
        let id = SpotifyId::from_base62(track_id)
            .map_err(|_| PluginError::invalid_request("bad track id"))?;
        let uri = SpotifyUri::Track { id };
        let bytes = self
            .block_on("radio for track", async move {
                session.spclient().get_radio_for_track(&uri).await
            })?
            .map_err(|e| fail("radio for track", &e))?;
        let val: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
            codes::upstream(
                codes::UPSTREAM_DECODE,
                "invalid radio playlist JSON",
                e,
                false,
            )
        })?;
        let playlist_id = val
            .pointer("/mediaItems/0/uri")
            .and_then(serde_json::Value::as_str)
            .and_then(|u| u.strip_prefix("spotify:playlist:"))
            .map(str::to_owned);
        Ok(playlist_id)
    }

    fn playlist_track_ids(
        &self,
        account_id: &str,
        access_token: &str,
        playlist_id: &str,
    ) -> Result<Vec<String>, PluginError> {
        let session = self.session(account_id, access_token)?;
        let id = SpotifyId::from_base62(playlist_id)
            .map_err(|_| PluginError::invalid_request("bad playlist id"))?;
        let uri = SpotifyUri::Playlist { user: None, id };
        let playlist = self
            .block_on(
                "spclient playlist",
                librespot_metadata::playlist::Playlist::get(&session, &uri),
            )?
            .map_err(|e| fail("spclient playlist", &e))?;
        let ids = playlist
            .tracks()
            .filter_map(|t| match t {
                SpotifyUri::Track { id } => id.to_base62().ok(),
                _ => None,
            })
            .collect();
        Ok(ids)
    }
}

impl AudioHandle for LibrespotHandle {
    fn file_size(&self) -> u64 {
        self.size
    }

    fn format_id(&self) -> &'static str {
        self.format
    }

    fn bitrate_kbps(&self) -> u32 {
        self.kbps
    }

    fn duration_ms(&self) -> Option<u64> {
        (self.duration_ms > 0).then_some(self.duration_ms)
    }

    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, PluginError> {
        let io_err = |e: std::io::Error| {
            codes::upstream(codes::UPSTREAM_AUDIO_IO, "audio read failed", e, true)
        };
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        file.seek(SeekFrom::Start(pos)).map_err(io_err)?;
        let mut filled = 0;
        while filled < buf.len() {
            let n = file
                .read(buf.get_mut(filled..).unwrap_or_default())
                .map_err(io_err)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }
}

/// Store `session` and return the ones that had to go, least recently used
/// first.
fn keep(sessions: &mut Sessions, account: String, session: Arc<Lease>) -> Vec<Arc<Lease>> {
    let mut evicted = Vec::new();
    if sessions.len() >= MAX_ACCOUNTS && !sessions.contains_key(&account) {
        let dead: Vec<String> = sessions
            .iter()
            .filter(|(_, (s, _))| s.is_invalid())
            .map(|(k, _)| k.clone())
            .collect();
        for k in dead {
            if let Some((s, _)) = sessions.remove(&k) {
                evicted.push(s);
            }
        }
        while sessions.len() >= MAX_ACCOUNTS {
            let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((s, _)) = sessions.remove(&oldest) {
                evicted.push(s);
            }
        }
    }
    if let Some((old, _)) = sessions.insert(account, (session, Instant::now())) {
        evicted.push(old);
    }
    evicted
}

fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// The host hides 4xx reasons, so the raw librespot error goes to stderr.
fn fail(step: &str, e: &librespot_core::Error) -> PluginError {
    log(&format!("librespot {step} failed: {:?}: {e}", e.kind));
    classify_error(e.kind, &e.to_string())
}

fn unavailable(code: &str, msg: &str, status: u16) -> PluginError {
    PluginError::new(code, msg.to_owned(), false).with_status(status)
}

fn unavailability(reason: UnavailabilityReason) -> PluginError {
    match reason {
        UnavailabilityReason::Blacklisted | UnavailabilityReason::NotWhitelisted => unavailable(
            codes::UNAVAILABLE_GEO,
            "track is not licensed in the account's country",
            451,
        ),
        UnavailabilityReason::Embargo | UnavailabilityReason::NoData => unavailable(
            codes::UNAVAILABLE_REMOVED,
            "track is not released or has no data",
            409,
        ),
    }
}

/// AP audio key errors (`ErrorKind::Unavailable`) can be transient AP
/// glitches or per-track refusals, so they stay `upstream.librespot` (502,
/// retryable) instead of `unavailable.preview_only`, which would suppress the
/// whole account for 10 minutes. Non-Premium accounts are caught at AP login.
pub(crate) fn key_error(kind: ErrorKind, msg: &str) -> PluginError {
    classify_error(kind, msg)
}

/// After retrying `ErrorKind::Unavailable` once on a fresh session, isolate the
/// track as `unavailable.key` (409) instead of 502 so Smart Source Fallback runs
/// without tripping Spotify's circuit breaker or mislabeling the error as DRM.
pub(crate) fn key_unavailable_after_retry() -> PluginError {
    unavailable(
        codes::UNAVAILABLE_KEY,
        "Spotify refused audio key for this track",
        409,
    )
}

pub(crate) fn classify_error(kind: ErrorKind, msg: &str) -> PluginError {
    let m = msg.to_ascii_lowercase();
    if m.contains("premium account required") {
        return unavailable(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "Spotify Premium is required for librespot playback",
            409,
        );
    }
    if m.contains("travel restriction") {
        return unavailable(
            codes::UNAVAILABLE_GEO,
            "Spotify travel restriction on this account",
            451,
        );
    }
    if m.contains("bad credentials") || m.contains("could not validate credentials") {
        return unavailable(
            codes::AUTH_UNAUTHORIZED,
            "access point rejected the token (needs the `streaming` scope)",
            401,
        );
    }
    if m.contains("application banned") || m.contains("invalid app key") {
        return unavailable(
            codes::AUTH_FORBIDDEN,
            "Spotify refused this client id for playback",
            403,
        );
    }
    match kind {
        ErrorKind::NotFound => unavailable(codes::UNAVAILABLE_REMOVED, "track not found", 409),
        ErrorKind::PermissionDenied | ErrorKind::Unauthenticated => unavailable(
            codes::AUTH_UNAUTHORIZED,
            "Spotify session not authorized",
            401,
        ),
        ErrorKind::ResourceExhausted => PluginError::new(
            codes::UPSTREAM_RATE_LIMITED,
            "Spotify access point rate limit",
            true,
        )
        .with_status(429),
        _ => PluginError::new(
            codes::UPSTREAM_LIBRESPOT,
            "Spotify access point request failed",
            true,
        )
        .with_status(502),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_cache_drops_the_idle_account_and_spares_open_streams() -> Result<(), String> {
        let source = LibrespotSource::new("test".to_owned(), None)?;
        let _rt = source.rt.enter();
        let lease = || Arc::new(Lease(Session::new(SessionConfig::default(), None)));
        let idle = lease();
        let idle_session = idle.0.clone();
        source.keep("idle".to_owned(), idle);
        let streaming = lease();
        source.keep("streaming".to_owned(), Arc::clone(&streaming));
        source.keep("active".to_owned(), lease());
        for i in 3..MAX_ACCOUNTS {
            source.keep(format!("a{i}"), lease());
        }
        let connected = |e: PluginError| e.message;
        source.session("active", "token").map_err(connected)?;

        source.keep("new-1".to_owned(), lease());
        assert!(idle_session.is_invalid(), "nobody uses it any more");
        source.keep("new-2".to_owned(), lease());
        source.keep("new-3".to_owned(), lease());
        let cached = |id: &str| source.sessions().contains_key(id);
        assert!(!cached("streaming"));
        assert!(cached("active"), "recently used");
        assert!(!streaming.is_invalid(), "its stream is still open");
        let session = streaming.0.clone();
        drop(streaming);
        assert!(session.is_invalid());
        Ok(())
    }

    #[test]
    fn login_and_availability_errors_map_to_closed_codes() {
        let code = |k, m: &str| classify_error(k, m).code;
        let perm = ErrorKind::PermissionDenied;
        assert_eq!(
            code(perm, "Login failed with reason: Premium account required"),
            "unavailable.preview_only"
        );
        assert_eq!(
            code(perm, "Login failed with reason: Bad credentials"),
            "auth.unauthorized"
        );
        assert_eq!(
            code(perm, "Login failed with reason: Travel restriction"),
            "unavailable.geo"
        );
        assert_eq!(
            code(perm, "Login failed with reason: Application banned"),
            "auth.forbidden"
        );
        assert_eq!(code(ErrorKind::NotFound, "x"), "unavailable.removed");
        assert_eq!(code(ErrorKind::Unavailable, "x"), "upstream.librespot");
        let key_unavail = key_error(ErrorKind::Unavailable, "audio key error");
        assert_eq!(key_unavail.code, "upstream.librespot");
        assert_eq!(key_unavail.status, 502);
        assert!(key_unavail.retryable);
        let isolated = key_unavailable_after_retry();
        assert_eq!(isolated.code, "unavailable.key");
        assert_eq!(isolated.status, 409);
        assert!(!isolated.retryable);
        assert_eq!(key_error(ErrorKind::Unauthenticated, "x").status, 401);
        assert!(key_error(ErrorKind::Aborted, "audio key response timeout").retryable);
        assert_eq!(
            unavailability(UnavailabilityReason::NotWhitelisted).code,
            "unavailable.geo"
        );
        assert_eq!(
            unavailability(UnavailabilityReason::Embargo).code,
            "unavailable.removed"
        );
    }
}
