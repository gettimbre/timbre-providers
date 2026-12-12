//! `locate` -> `proxied` Ogg Vorbis (size = file size - 167) and `read`
//! streaming of exact logical byte ranges through [`SlicedReader`].

use crate::api::Authed;
use crate::audio::{AudioSource, SlicedReader};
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
const REFUSED: &str = "unavailable.preview_only";

struct Refusal {
    token: String,
    until: Instant,
    error: PluginError,
}

pub(crate) struct Streamer {
    pub(crate) source: Box<dyn AudioSource>,
    open: Mutex<VecDeque<(String, Instant, Arc<SlicedReader>)>>,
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
            "unavailable.geo",
            "track is not available in the account's market",
            451,
        )),
        Some("product") => Err(unavailable(
            "unavailable.preview_only",
            "track needs Spotify Premium on the linked account",
            409,
        )),
        _ => Err(unavailable(
            "unavailable.removed",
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
            self.refusals().insert(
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

    fn cached_reader(&self, id: &str) -> Option<Arc<SlicedReader>> {
        let mut open = self.lock();
        open.retain(|(_, at, _)| at.elapsed() < OPEN_TTL);
        open.iter()
            .find(|(t, _, _)| t == id)
            .map(|(_, _, r)| Arc::clone(r))
    }

    fn reader(&self, api: &Authed<'_>, id: &str) -> Result<Arc<SlicedReader>, PluginError> {
        if let Some(r) = self.cached_reader(id) {
            return Ok(r);
        }
        self.known_refusal(api)?;
        let handle = self.open_handle(api, id)?;
        let reader = Arc::new(SlicedReader::new(handle).map_err(log_upstream)?);
        let mut open = self.lock();
        if open.len() >= OPEN_FILES {
            open.pop_front();
        }
        open.push_back((id.to_owned(), Instant::now(), Arc::clone(&reader)));
        Ok(reader)
    }

    pub(crate) fn locate(&self, api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
        let id = track_id(params)?;
        if self.cached_reader(&id).is_none() {
            self.known_refusal(api)?;
        }
        let track = match api.get::<Track>(
            &format!("/tracks/{id}"),
            &[("market", "from_token".to_owned())],
        ) {
            Ok(track) => {
                check_playable(&track)?;
                Some(track)
            }
            Err(e) if e.status == 404 => {
                return Err(unavailable("unavailable.removed", "track not found", 409));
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
                "format.mismatch",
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

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, Instant, Arc<SlicedReader>)>> {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Restrictions;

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
}
