//! `locate` -> `proxied` Ogg Vorbis (size = file size - 167) and `read`
//! streaming of exact logical byte ranges through [`SlicedReader`].

use crate::api::Authed;
use crate::audio::{AudioSource, SlicedReader};
use crate::bounded::{MAX_ACCOUNTS, make_room};
use crate::codes;
use crate::model::{Native, Track};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use timbre_provider_sdk::{PluginError, ResponseOutcome};

const OPEN_FILES: usize = 4;
const OPEN_TTL: Duration = Duration::from_mins(15);
/// The audio source refuses a whole account (no Premium, or the access
/// point withholds every audio key), so one refusal answers the next tracks
/// too until the token changes or this passes.
const REFUSAL_TTL: Duration = Duration::from_mins(10);
const REFUSED: &str = codes::UNAVAILABLE_PREVIEW_ONLY;

struct Refusal {
    token: String,
    until: Instant,
    error: PluginError,
}

/// Account id, track id, opened at, reader.
type OpenFile = (String, String, Instant, Arc<SlicedReader>);

pub(crate) struct Streamer {
    pub(crate) source: Box<dyn AudioSource>,
    open: Mutex<VecDeque<OpenFile>>,
    refused: Mutex<HashMap<String, Refusal>>,
}

fn track_id(params: &Value) -> Result<String, PluginError> {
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

/// The host reports plugin 5xx failures as a bare `plugin.rpc_error`; stderr
/// keeps the librespot reason in `plugin.stderr`.
fn log_upstream(e: PluginError) -> PluginError {
    if e.status >= 500 {
        let _ = writeln!(io::stderr(), "audio open failed: {}: {}", e.code, e.message);
    }
    e
}

fn unavailable(code: &str, msg: &str, status: u16) -> PluginError {
    PluginError::new(code, msg.to_owned(), false).with_status(status)
}

/// Web API `is_playable` / `restrictions.reason` (`market`, `product`, `explicit`).
pub(crate) fn check_playable(t: &Track) -> Result<(), PluginError> {
    if t.is_playable != Some(false) {
        return Ok(());
    }
    match t.restrictions.as_ref().and_then(|r| r.reason.as_deref()) {
        Some("market") => Err(unavailable(
            codes::UNAVAILABLE_GEO,
            "track is not available in the account's market",
            451,
        )),
        Some("product") => Err(unavailable(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "track needs Spotify Premium on the linked account",
            409,
        )),
        _ => Err(unavailable(
            codes::UNAVAILABLE_REMOVED,
            "track is not playable",
            409,
        )),
    }
}

impl Streamer {
    pub(crate) fn new(source: Box<dyn AudioSource>) -> Self {
        Self {
            source,
            open: Mutex::new(VecDeque::new()),
            refused: Mutex::new(HashMap::new()),
        }
    }

    fn refusals(&self) -> MutexGuard<'_, HashMap<String, Refusal>> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The refusal still standing for this account and its current token.
    fn known_refusal(&self, api: &Authed<'_>) -> Result<(), PluginError> {
        let token = api.token(false)?;
        let mut refused = self.refusals();
        match refused.get(&api.acct.id) {
            Some(r) if r.token == token && Instant::now() < r.until => Err(r.error.clone()),
            Some(_) => {
                refused.remove(&api.acct.id);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn open_handle(
        &self,
        api: &Authed<'_>,
        id: &str,
    ) -> Result<Arc<dyn crate::audio::AudioHandle>, PluginError> {
        let mut token = api.token(false)?;
        let mut opened = self.source.open(&api.acct.id, &token, id);
        if matches!(&opened, Err(e) if e.status == 401) {
            token = api.token(true)?;
            opened = self.source.open(&api.acct.id, &token, id);
        }
        if let Err(e) = &opened
            && e.code == REFUSED
        {
            let mut refused = self.refusals();
            let now = Instant::now();
            make_room(
                &mut refused,
                &api.acct.id,
                MAX_ACCOUNTS,
                |r| r.until <= now,
                |r| r.until,
            );
            refused.insert(
                api.acct.id.clone(),
                Refusal {
                    token,
                    until: Instant::now() + REFUSAL_TTL,
                    error: e.clone(),
                },
            );
        }
        opened.map_err(log_upstream)
    }

    /// Handles hold one account's decrypted audio, so only that account
    /// gets them back.
    fn cached_reader(&self, account: &str, id: &str) -> Option<Arc<SlicedReader>> {
        let mut open = self.lock();
        open.retain(|(_, _, at, _)| at.elapsed() < OPEN_TTL);
        open.iter()
            .find(|(a, t, _, _)| a == account && t == id)
            .map(|(_, _, _, r)| Arc::clone(r))
    }

    fn reader(&self, api: &Authed<'_>, id: &str) -> Result<Arc<SlicedReader>, PluginError> {
        if let Some(r) = self.cached_reader(&api.acct.id, id) {
            return Ok(r);
        }
        self.known_refusal(api)?;
        let handle = self.open_handle(api, id)?;
        let reader = Arc::new(SlicedReader::new(handle).map_err(log_upstream)?);
        let mut open = self.lock();
        if open.len() >= OPEN_FILES {
            open.pop_front();
        }
        open.push_back((
            api.acct.id.clone(),
            id.to_owned(),
            Instant::now(),
            Arc::clone(&reader),
        ));
        Ok(reader)
    }

    pub(crate) fn locate(&self, api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
        let id = track_id(params)?;
        if self.cached_reader(&api.acct.id, &id).is_none() {
            self.known_refusal(api)?;
        }
        let track = match api.catalog_get::<Track>(
            &format!("/tracks/{id}"),
            &[("market", "from_token".to_owned())],
        ) {
            Ok(track) => {
                check_playable(&track)?;
                Some(track)
            }
            Err(e) if e.status == 404 => {
                return Err(unavailable(
                    codes::UNAVAILABLE_REMOVED,
                    "track not found",
                    409,
                ));
            }
            // The shared client id is often rate limited on the Web API;
            // librespot checks availability on its own.
            Err(e) if e.status == 429 || e.status >= 500 => {
                let _ = writeln!(
                    io::stderr(),
                    "locate: Web API track lookup skipped: {}: {}",
                    e.code,
                    e.message
                );
                None
            }
            Err(e) => return Err(e),
        };
        let reader = self.reader(api, &id)?;
        let h = reader.handle();
        let duration_ms = track.and_then(|t| t.duration_ms).or(h.duration_ms());
        Ok(json!({
            "proxied": {
                "size": reader.logical_size(),
                "format": h.format_id(),
                "mime": "audio/ogg",
                "container": "ogg",
                "codec": "vorbis",
                "bitrate_kbps": h.bitrate_kbps(),
                "sample_rate": 44_100,
                "channels": 2,
                "duration_ms": duration_ms
            }
        }))
    }

    pub(crate) fn read(
        &self,
        api: &Authed<'_>,
        params: &Value,
    ) -> Result<ResponseOutcome, PluginError> {
        let id = track_id(params)?;
        let reader = self.reader(api, &id)?;
        if let Some(fmt) = params.get("format").and_then(Value::as_str)
            && fmt != reader.handle().format_id()
        {
            return Err(unavailable(
                codes::FORMAT_MISMATCH,
                "pinned format is no longer offered",
                409,
            ));
        }
        let size = reader.logical_size();
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        if offset > size {
            return Err(PluginError::invalid_request("offset exceeds track size"));
        }
        let len = params
            .get("len")
            .and_then(Value::as_u64)
            .unwrap_or(size - offset)
            .min(size - offset);
        Ok(ResponseOutcome::stream(None, move |mut writer| {
            reader.read_logical(offset, len, |piece| {
                if writer.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                writer.write_chunk(piece)
            })?;
            writer.finish()
        }))
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<OpenFile>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioHandle;
    use crate::client::{Config, WebClient};
    use crate::model::Restrictions;
    use crate::token::{Credential, CredentialSink, TokenManager, now_ms};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use timbre_provider_sdk::AccountContext;

    struct Ogg;
    impl AudioHandle for Ogg {
        fn file_size(&self) -> u64 {
            1_000
        }
        fn format_id(&self) -> &'static str {
            "ogg_vorbis_320"
        }
        fn bitrate_kbps(&self) -> u32 {
            320
        }
        fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, PluginError> {
            let mut data = vec![0_u8; 1_000];
            if let Some(p) = data.get_mut(167..171) {
                p.copy_from_slice(b"OggS");
            }
            let src = data
                .get(usize::try_from(pos).unwrap_or(usize::MAX)..)
                .unwrap_or_default();
            let n = src.len().min(buf.len());
            buf.get_mut(..n)
                .unwrap_or_default()
                .copy_from_slice(src.get(..n).unwrap_or_default());
            Ok(n)
        }
    }

    /// Serves `sp-a` and refuses every other account.
    #[derive(Default)]
    struct OnlyA {
        opens: Arc<AtomicUsize>,
    }
    impl AudioSource for OnlyA {
        fn open(
            &self,
            account_id: &str,
            _token: &str,
            _track: &str,
        ) -> Result<Arc<dyn AudioHandle>, PluginError> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            if account_id == "sp-a" {
                Ok(Arc::new(Ogg))
            } else {
                Err(unavailable(REFUSED, "refused", 409))
            }
        }
        fn user_id(&self, _token: &str) -> Result<String, PluginError> {
            Err(PluginError::internal("unused"))
        }
        fn track_meta(&self, _: &str, _: &str, _: &str) -> Result<Track, PluginError> {
            Err(PluginError::internal("unused"))
        }
        fn apollo_station(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: usize,
            _: &[String],
        ) -> Result<crate::audio::RadioBatch, PluginError> {
            Err(PluginError::internal("unused"))
        }
        fn radio_next_page(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<crate::audio::RadioBatch, PluginError> {
            Err(PluginError::internal("unused"))
        }
        fn radio_for_track(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Option<String>, PluginError> {
            Err(PluginError::internal("unused"))
        }
        fn playlist_track_ids(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<String>, PluginError> {
            Err(PluginError::internal("unused"))
        }
    }

    struct NoSink;
    impl CredentialSink for NoSink {
        fn publish(&self, _: &str, _: u64, _: String) -> Result<bool, PluginError> {
            Ok(true)
        }
    }

    fn web() -> Result<WebClient, PluginError> {
        WebClient::new(Config {
            client_id: Some("cid".into()),
            catalog_id: None,
            catalog_secret: None,
            api_base: "http://127.0.0.1:9".into(),
            accounts_base: "http://127.0.0.1:9".into(),
            audio_base: None,
            proxy_url: None,
        })
        .map_err(PluginError::internal)
    }

    fn account(id: &str) -> Result<AccountContext, PluginError> {
        let cred = Credential {
            access_token: format!("at-{id}"),
            refresh_token: "rt".into(),
            expires_at_ms: now_ms() + 3_600_000,
            scope: None,
        };
        Ok(AccountContext {
            id: id.into(),
            version: 1,
            credential: cred.encode()?,
        })
    }

    #[test]
    fn another_account_never_gets_an_open_handle() -> Result<(), PluginError> {
        let (web, tokens) = (web()?, TokenManager::default());
        let source = OnlyA::default();
        let opens = Arc::clone(&source.opens);
        let streamer = Streamer::new(Box::new(source));
        let (a, b) = (account("sp-a")?, account("sp-b")?);
        let authed = |acct| Authed {
            web: &web,
            tokens: &tokens,
            acct,
            sink: &NoSink,
        };
        streamer.reader(&authed(&a), "track1")?;
        streamer.reader(&authed(&a), "track1")?;
        let err = streamer.reader(&authed(&b), "track1").err();
        assert_eq!(err.map(|e| e.code), Some(REFUSED.to_owned()));
        // The second B call is answered by B's stored refusal.
        assert!(streamer.reader(&authed(&b), "track1").is_err());
        assert_eq!(opens.load(Ordering::Relaxed), 2);
        assert_eq!(streamer.lock().len(), 1);
        Ok(())
    }

    #[test]
    fn refusals_are_capped() -> Result<(), PluginError> {
        let (web, tokens) = (web()?, TokenManager::default());
        let streamer = Streamer::new(Box::new(OnlyA::default()));
        for i in 0..MAX_ACCOUNTS + 5 {
            let b = account(&format!("sp-b{i}"))?;
            let api = Authed {
                web: &web,
                tokens: &tokens,
                acct: &b,
                sink: &NoSink,
            };
            assert!(streamer.reader(&api, "t").is_err());
        }
        assert_eq!(streamer.refusals().len(), MAX_ACCOUNTS);
        Ok(())
    }

    fn t(playable: Option<bool>, reason: Option<&str>) -> Track {
        Track {
            is_playable: playable,
            restrictions: reason.map(|r| Restrictions {
                reason: Some(r.to_owned()),
            }),
            ..Track::default()
        }
    }

    #[test]
    fn web_api_restrictions_map_to_closed_codes() {
        let code = |tr: Track| check_playable(&tr).err().map(|e| e.code);
        assert_eq!(code(t(Some(true), None)), None);
        assert_eq!(code(t(None, None)), None);
        assert_eq!(
            code(t(Some(false), Some("market"))),
            Some("unavailable.geo".into())
        );
        assert_eq!(
            code(t(Some(false), Some("product"))),
            Some("unavailable.preview_only".into())
        );
        assert_eq!(
            code(t(Some(false), Some("explicit"))),
            Some("unavailable.removed".into())
        );
        assert_eq!(
            code(t(Some(false), None)),
            Some("unavailable.removed".into())
        );
    }

    #[test]
    fn locate_uses_catalog_auth_even_when_user_scope_is_rate_limited() -> Result<(), PluginError> {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| PluginError::internal(e.to_string()))?;
        let addr = listener
            .local_addr()
            .map_err(|e| PluginError::internal(e.to_string()))?;
        let saw_app_token = Arc::new(AtomicBool::new(false));
        let saw_market_from_token = Arc::new(AtomicBool::new(false));
        let app_flag = Arc::clone(&saw_app_token);
        let market_flag = Arc::clone(&saw_market_from_token);

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(3) {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    headers.push(line.trim().to_ascii_lowercase());
                    line.clear();
                }
                let mut s = reader.into_inner();
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                if path.starts_with("/api/token") {
                    let body = r#"{"access_token":"app-tok","expires_in":3600}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else if path.starts_with("/tracks/") {
                    if headers.iter().any(|h| h == "authorization: bearer app-tok") {
                        app_flag.store(true, Ordering::SeqCst);
                    }
                    if path.contains("market=from_token") {
                        market_flag.store(true, Ordering::SeqCst);
                    }
                    let body = r#"{"id":"0000000000000000000001","duration_ms":123000}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    let _ = write!(
                        s,
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                }
                let _ = s.flush();
            }
        });

        let web = WebClient::new(Config {
            client_id: Some("cid".into()),
            catalog_id: Some("cat-id".into()),
            catalog_secret: Some("cat-secret".into()),
            api_base: format!("http://{addr}"),
            accounts_base: format!("http://{addr}"),
            audio_base: None,
            proxy_url: None,
        })
        .map_err(PluginError::internal)?;
        // Put the user token scope in 429 cooldown before calling locate.
        let user_err = web
            .get_json::<serde_json::Value>("/me/playlists", &[], "usr-tok")
            .err()
            .ok_or_else(|| PluginError::internal("expected 429"))?;
        assert_eq!(user_err.status, 429);
        assert!(!user_err.message.contains("TIMBRE_SPOTIFY_CLIENT_ID"));

        let tokens = TokenManager::default();
        let acct = account("sp-a")?;
        let api = Authed {
            web: &web,
            tokens: &tokens,
            acct: &acct,
            sink: &NoSink,
        };
        let streamer = Streamer::new(Box::new(OnlyA::default()));
        let located = streamer.locate(&api, &json!({ "native": "t.0000000000000000000001" }))?;
        assert_eq!(
            located
                .pointer("/proxied/duration_ms")
                .and_then(Value::as_u64),
            Some(123_000)
        );
        assert!(saw_app_token.load(Ordering::SeqCst));
        assert!(!saw_market_from_token.load(Ordering::SeqCst));
        Ok(())
    }
}
