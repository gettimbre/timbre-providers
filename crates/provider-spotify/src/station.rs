//! Spotify track/artist radio stations and `related` through `AudioSource`
//! (`SpClient::get_apollo_station`, `get_next_page`, `get_radio_for_track`,
//! and `Playlist::get` in librespot builds; mock HTTP routes in mock builds).

use crate::api::Authed;
use crate::audio::{AudioSource, RadioBatch, is_safe_radio_next};
use crate::model::{Native, Track};
use crate::wire::{PUBLIC, track_to_wire};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

const RADIO_COUNT: usize = 20;
const MAX_PREV: usize = 20;
const HYDRATE_PARALLEL: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeedKind {
    Track,
    Artist,
}

impl SeedKind {
    fn code(self) -> &'static str {
        match self {
            Self::Track => "t",
            Self::Artist => "a",
        }
    }

    fn from_code(raw: &str) -> Option<Self> {
        match raw {
            "t" => Some(Self::Track),
            "a" => Some(Self::Artist),
            _ => None,
        }
    }

    fn uri(self, id: &str) -> String {
        match self {
            Self::Track => format!("spotify:track:{id}"),
            Self::Artist => format!("spotify:artist:{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    kind: SeedKind,
    id: String,
    next_page_uri: Option<String>,
    prev: Vec<String>,
}

fn is_base62(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Session {
    fn encode(&self) -> String {
        let next = self.next_page_uri.as_deref().unwrap_or("");
        let prev = self.prev.join(",");
        format!("sp|{}|{}|{next}|{prev}", self.kind.code(), self.id)
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (kind_raw, id, next_raw, prev_raw) = match parts.as_slice() {
            ["sp", k, id, next, prev] => (*k, *id, *next, *prev),
            _ => return Err(bad()),
        };
        let kind = SeedKind::from_code(kind_raw).ok_or_else(bad)?;
        if !is_base62(id) {
            return Err(bad());
        }
        let next_page_uri = if next_raw.is_empty() {
            None
        } else if is_safe_radio_next(next_raw) {
            Some(next_raw.to_owned())
        } else {
            return Err(bad());
        };
        let mut prev = Vec::new();
        if !prev_raw.is_empty() {
            for item in prev_raw.split(',') {
                if !is_base62(item) {
                    return Err(bad());
                }
                prev.push(item.to_owned());
            }
            if prev.len() > MAX_PREV {
                return Err(bad());
            }
        }
        Ok(Self {
            kind,
            id: id.to_owned(),
            next_page_uri,
            prev,
        })
    }
}

fn parse_seed(api: &Authed<'_>, params: &Value) -> Result<(SeedKind, String), PluginError> {
    if let Some(native) = requested_station(params) {
        if let Some(id) = native.strip_prefix("st.track.")
            && is_base62(id)
        {
            return Ok((SeedKind::Track, id.to_owned()));
        }
        if let Some(id) = native.strip_prefix("st.artist.")
            && is_base62(id)
        {
            return Ok((SeedKind::Artist, id.to_owned()));
        }
        return Err(PluginError::invalid_request(format!(
            "invalid station `{native}`"
        )));
    }
    let Some(seed) = params.get("seed").filter(|v| !v.is_null()) else {
        let likes: crate::model::Paging<crate::model::SavedTrack> = api.get(
            "/me/tracks",
            &[("limit", "1".to_owned()), ("offset", "0".to_owned())],
        )?;
        let first_id = likes
            .items
            .first()
            .and_then(|s| s.track.as_ref())
            .and_then(|t| t.id.as_deref())
            .filter(|id| is_base62(id))
            .ok_or_else(|| {
                PluginError::invalid_request("no liked track available to seed a station")
            })?;
        return Ok((SeedKind::Track, first_id.to_owned()));
    };
    let raw = seed
        .get("native")
        .or_else(|| seed.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing seed id"))?;
    match Native::parse(raw) {
        Some(Native::Track(id)) if is_base62(&id) => Ok((SeedKind::Track, id)),
        Some(Native::Artist(id)) if is_base62(&id) => Ok((SeedKind::Artist, id)),
        _ => Err(PluginError::invalid_request(format!(
            "invalid seed `{raw}`"
        ))),
    }
}

fn hydrate_one(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    token: &str,
    id: &str,
    scope: &str,
) -> Result<Option<Value>, PluginError> {
    // Without a dedicated catalog app key, prefer librespot metadata over the
    // globally throttled shared Web API client id.
    let track = if cfg!(feature = "librespot") && !api.has_catalog_auth() {
        match source.track_meta(&api.acct.id, token, id) {
            Ok(t) => Some(t),
            Err(e) if e.code.starts_with("auth.") => return Err(e),
            Err(_) => api.catalog_get::<Track>(&format!("/tracks/{id}"), &[]).ok(),
        }
    } else {
        match api.catalog_get::<Track>(&format!("/tracks/{id}"), &[]) {
            Ok(t) => Some(t),
            Err(e) if e.code.starts_with("auth.") => return Err(e),
            Err(_) => source.track_meta(&api.acct.id, token, id).ok(),
        }
    };
    Ok(track.and_then(|t| track_to_wire(&t, scope, None)))
}

/// The Web API has no batch lookup any more, and a batch fetched one by one
/// does not fit the host's deadline on a slow link.
pub(crate) fn hydrate_tracks(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    track_ids: &[String],
    scope: &str,
) -> Result<Vec<Value>, PluginError> {
    let token = api.token(false)?;
    let token = token.as_str();
    let mut items = Vec::with_capacity(track_ids.len());
    for chunk in track_ids.chunks(HYDRATE_PARALLEL) {
        let found: Vec<Result<Option<Value>, PluginError>> = std::thread::scope(|s| {
            let running: Vec<_> = chunk
                .iter()
                .map(|id| s.spawn(move || hydrate_one(api, source, token, id, scope)))
                .collect();
            running
                .into_iter()
                .map(|t| t.join().unwrap_or(Ok(None)))
                .collect()
        });
        for item in found {
            items.extend(item?);
        }
    }
    Ok(items)
}

/// The finite playlist behind a track radio, read on from the last track
/// served so a later batch does not repeat the first one.
fn playlist_batch(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    token: &str,
    id: &str,
    prev: &[String],
) -> Option<RadioBatch> {
    let pl_id = source
        .radio_for_track(&api.acct.id, token, id)
        .ok()
        .flatten()?;
    let all = source
        .playlist_track_ids(&api.acct.id, token, &pl_id)
        .ok()?;
    Some(RadioBatch {
        track_ids: after_last_served(all, prev),
        next_page_uri: None,
    })
}

fn after_last_served(all: Vec<String>, prev: &[String]) -> Vec<String> {
    let served = prev
        .last()
        .and_then(|last| all.iter().rposition(|t| t == last))
        .map_or(0, |i| i + 1);
    all.into_iter()
        .skip(served)
        .filter(|t| !prev.contains(t))
        .take(RADIO_COUNT)
        .collect()
}

fn fetch_radio_batch(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    kind: SeedKind,
    id: &str,
    prev: &[String],
) -> Result<RadioBatch, PluginError> {
    let token = api.token(false)?;
    let uri = kind.uri(id);
    let first = source.apollo_station(&api.acct.id, &token, &uri, RADIO_COUNT, prev);
    if first.as_ref().is_ok_and(|b| !b.track_ids.is_empty()) || kind != SeedKind::Track {
        return first;
    }
    playlist_batch(api, source, &token, id, prev).map_or(first, Ok)
}

fn next_prev(mut old: Vec<String>, batch: &[String]) -> Vec<String> {
    for id in batch {
        if is_base62(id) && !old.contains(id) {
            old.push(id.clone());
        }
    }
    if old.len() > MAX_PREV {
        let drop = old.len() - MAX_PREV;
        old.drain(..drop);
    }
    old
}

pub(crate) fn station(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    params: &Value,
) -> Result<Value, PluginError> {
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    let decode = || {
        params
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_request("missing session"))
            .and_then(Session::decode)
    };
    match action {
        "start" => {
            let (kind, id) = parse_seed(api, params)?;
            let batch = fetch_radio_batch(api, source, kind, &id, &[])?;
            let items = hydrate_tracks(api, source, &batch.track_ids, PUBLIC)?;
            let session = Session {
                kind,
                id,
                next_page_uri: batch.next_page_uri,
                prev: next_prev(Vec::new(), &batch.track_ids),
            };
            Ok(json!({ "session": session.encode(), "items": items }))
        }
        "next" => {
            let current = decode()?;
            let token = api.token(false)?;
            let batch = if let Some(uri) = current.next_page_uri.as_deref() {
                source.radio_next_page(&api.acct.id, &token, uri)?
            } else {
                fetch_radio_batch(api, source, current.kind, &current.id, &current.prev)?
            };
            let items = hydrate_tracks(api, source, &batch.track_ids, PUBLIC)?;
            let session = Session {
                kind: current.kind,
                id: current.id,
                next_page_uri: batch.next_page_uri,
                prev: next_prev(current.prev, &batch.track_ids),
            };
            Ok(json!({ "session": session.encode(), "items": items }))
        }
        "feedback" => {
            let current = decode()?;
            Ok(json!({ "session": current.encode(), "items": [] }))
        }
        other => Err(PluginError::invalid_request(format!(
            "unknown station action `{other}`"
        ))),
    }
}

pub(crate) fn related(
    api: &Authed<'_>,
    source: &dyn AudioSource,
    params: &Value,
) -> Result<Value, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing target id"))?;
    let Some(Native::Track(id)) = Native::parse(raw) else {
        return Err(PluginError::invalid_request("expected a track"));
    };
    let batch = fetch_radio_batch(api, source, SeedKind::Track, &id, &[])?;
    let ids: Vec<String> = batch
        .track_ids
        .into_iter()
        .filter(|tid| tid != &id)
        .collect();
    let items = hydrate_tracks(api, source, &ids, PUBLIC)?;
    let total = items.len();
    Ok(json!({ "items": items, "total": total, "has_more": false }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_fallback_reads_on_and_then_ends() {
        let all: Vec<String> = (0..50).map(|i| format!("Track{i}")).collect();
        let mut prev = Vec::new();
        let mut served = Vec::new();
        for _ in 0..4 {
            let batch = after_last_served(all.clone(), &prev);
            prev = next_prev(prev, &batch);
            served.extend(batch);
        }
        assert_eq!(served, all);
    }

    #[test]
    fn session_roundtrips_and_rejects_forged_inputs() {
        let s = Session {
            kind: SeedKind::Track,
            id: "TrackPlayable000000001".into(),
            next_page_uri: Some("hm://radio-apollo/v3/stations/next?page=2".into()),
            prev: vec!["TrackPlayable000000002".into()],
        };
        assert_eq!(Session::decode(&s.encode()).ok(), Some(s));
        for bad in [
            "sp|x|Track1||",
            "sp|t|../bad||",
            "sp|t|Track1|https://evil.example/x|",
            "sp|t|Track1||bad!id",
        ] {
            assert!(Session::decode(bad).is_err(), "{bad}");
        }
    }
}
