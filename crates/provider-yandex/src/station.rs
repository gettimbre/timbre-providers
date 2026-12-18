//! Personal "My Wave" (`user:onyourwave`) and seeded rotor stations: `start`,
//! `next`, and listening `feedback` reported back to the rotor so the wave
//! adapts. Supports both the classic `/rotor/station/{station}/*` endpoints
//! and automatic fallback to the newer `/rotor/session/*` endpoints.

use crate::client::YmHttpClient;
use crate::collections::{account_uid, auth_required};
use crate::discovery::{target, want_track};
use crate::fileinfo::now_ms;
use crate::library::rate;
use crate::model::{Native, YmTrack, is_id_token, null_to_default};
use crate::wire::{PRIVATE, track_to_wire};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

pub(crate) const MY_WAVE: &str = "user:onyourwave";
const FROM: &str = "timbre";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RotorBatch {
    #[serde(default, deserialize_with = "null_to_default")]
    sequence: Vec<Slot>,
    #[serde(default)]
    batch_id: Option<String>,
    #[serde(default)]
    radio_session_id: Option<String>,
}

#[derive(Deserialize)]
struct Slot {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    track: Option<YmTrack>,
}

/// Session state carried opaquely across `start` / `next` / `feedback` calls.
///
/// Encoded either as `station|batch|last` (classic `/rotor/station/{station}`)
/// or `s|radio_session_id|station|batch|last` (session `/rotor/session/{id}`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    radio_session_id: Option<String>,
    station: String,
    batch: String,
    last: Option<String>,
}

fn safe_path_seg(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
}

fn safe_batch(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && !s.contains("..")
        && !s.contains('|')
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'\\'))
}

fn safe_last(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'))
}

impl Session {
    fn encode(&self) -> String {
        let last = self.last.as_deref().unwrap_or("");
        match &self.radio_session_id {
            Some(rid) => format!("s|{rid}|{}|{}|{last}", self.station, self.batch),
            None => format!("{}|{}|{last}", self.station, self.batch),
        }
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (radio_session_id, station, batch, last) = match parts.as_slice() {
            [station, batch, last] => (None, *station, *batch, *last),
            ["s", rid, station, batch, last] => {
                if !safe_path_seg(rid) {
                    return Err(bad());
                }
                (Some((*rid).to_owned()), *station, *batch, *last)
            }
            _ => return Err(bad()),
        };
        if !safe_path_seg(station)
            || !(batch.is_empty() || safe_batch(batch))
            || !(last.is_empty() || safe_last(last))
        {
            return Err(bad());
        }
        Ok(Self {
            radio_session_id,
            station: station.to_owned(),
            batch: batch.to_owned(),
            last: Some(last.to_owned()).filter(|l| !l.is_empty()),
        })
    }
}

/// Format Unix epoch milliseconds as RFC 3339 / ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS.sssZ`).
fn iso8601_utc(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let millis = ms % 1_000;
    let sec = total_secs % 60;
    let total_mins = total_secs / 60;
    let min = total_mins % 60;
    let total_hours = total_mins / 60;
    let hour = total_hours % 24;
    let days = i64::try_from(total_hours / 24).unwrap_or(0);

    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar).
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// `user:onyourwave` as the feed id `st.user.onyourwave`; host ids have no `:`.
pub(crate) fn station_native(station: &str) -> String {
    format!("st.{}", station.replacen(':', ".", 1))
}

pub(crate) fn station_of_native(native: &str) -> Option<String> {
    let (kind, tag) = native.strip_prefix("st.")?.split_once('.')?;
    (is_id_token(kind) && safe_path_seg(tag)).then(|| format!("{kind}:{tag}"))
}

fn seed_station(params: &Value) -> Result<String, PluginError> {
    if let Some(native) = requested_station(params) {
        return station_of_native(native)
            .ok_or_else(|| PluginError::invalid_request(format!("invalid station `{native}`")));
    }
    if params.get("seed").is_none_or(Value::is_null) {
        return Ok(MY_WAVE.to_owned());
    }
    Ok(match target(params, Some("seed"))? {
        Native::Track(id) => format!("track:{id}"),
        Native::Album(id) => format!("album:{id}"),
        Native::Artist(id) => format!("artist:{id}"),
        Native::Playlist { .. } | Native::Likes => MY_WAVE.to_owned(),
    })
}

fn feedback(
    client: &YmHttpClient,
    s: &Session,
    kind: &str,
    track: Option<&str>,
    played_ms: Option<u64>,
    token: &str,
) -> Result<(), PluginError> {
    let ts = iso8601_utc(now_ms());
    let mut event = json!({
        "type": kind,
        "timestamp": ts,
        "from": FROM,
    });
    if let Some(map) = event.as_object_mut() {
        if let Some(t) = track {
            map.insert("trackId".into(), json!(t));
        }
        if let Some(ms) = played_ms {
            map.insert("totalPlayedSeconds".into(), json!(ms / 1_000));
        }
    }
    // Yandex rejects `batch-id` on `radioStarted`; attach it only to track events.
    let use_batch = kind != "radioStarted" && !s.batch.is_empty();
    if let Some(rid) = &s.radio_session_id {
        let mut payload = json!({ "event": event });
        if use_batch && let Some(map) = payload.as_object_mut() {
            map.insert("batchId".into(), json!(s.batch));
        }
        let path = format!("/rotor/session/{rid}/feedback");
        return client.post_json_ok(&path, &[], &payload, Some(token));
    }
    let query: Vec<(&str, String)> = if use_batch {
        vec![("batch-id", s.batch.clone())]
    } else {
        Vec::new()
    };
    let path = format!("/rotor/station/{}/feedback", s.station);
    client.post_json_ok(&path, &query, &event, Some(token))
}

fn collect_tracks(slots: Vec<Slot>) -> Vec<YmTrack> {
    let mut seen = HashSet::new();
    let mut tracks = Vec::with_capacity(slots.len());
    for slot in slots {
        if let Some(kind) = slot.kind.as_deref()
            && !kind.eq_ignore_ascii_case("track")
        {
            continue;
        }
        let Some(track) = slot.track else {
            continue;
        };
        if !is_id_token(&track.id) || track.error.is_some() {
            continue;
        }
        if seen.insert(track.id.clone()) {
            tracks.push(track);
        }
    }
    tracks
}

fn build_batch(
    client: &YmHttpClient,
    station: &str,
    radio_session_id: Option<String>,
    last: Option<&str>,
    b: RotorBatch,
) -> (Session, Vec<Value>) {
    let tracks = collect_tracks(b.sequence);
    let session = Session {
        radio_session_id: radio_session_id
            .or(b.radio_session_id)
            .filter(|id| safe_path_seg(id)),
        station: station.to_owned(),
        batch: b.batch_id.filter(|id| safe_batch(id)).unwrap_or_default(),
        last: tracks
            .last()
            .map(|t| t.id.clone())
            .or_else(|| last.map(str::to_owned)),
    };
    let art = client.art_base();
    let items = tracks
        .iter()
        .map(|t| track_to_wire(t, art, PRIVATE))
        .collect();
    (session, items)
}

fn station_batch(
    client: &YmHttpClient,
    station: &str,
    last: Option<&str>,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    let mut query = vec![("settings2", "true".to_owned())];
    if let Some(l) = last {
        query.push(("queue", l.to_owned()));
    }
    let b: RotorBatch = client.get_json(
        &format!("/rotor/station/{station}/tracks"),
        &query,
        Some(token),
    )?;
    Ok(build_batch(client, station, None, last, b))
}

fn session_new_batch(
    client: &YmHttpClient,
    station: &str,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    let body = json!({
        "seeds": [station],
        "includeTracksInResponse": true,
    });
    let b: RotorBatch = client.post_json_body("/rotor/session/new", &[], &body, Some(token))?;
    Ok(build_batch(client, station, None, None, b))
}

fn session_next_batch(
    client: &YmHttpClient,
    s: &Session,
    rid: &str,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    let queue: Vec<&str> = s.last.as_deref().into_iter().collect();
    let body = json!({ "queue": queue });
    let path = format!("/rotor/session/{rid}/tracks");
    let b: RotorBatch = client.post_json_body(&path, &[], &body, Some(token))?;
    Ok(build_batch(
        client,
        &s.station,
        Some(rid.to_owned()),
        s.last.as_deref(),
        b,
    ))
}

fn should_try_session_api(err: &PluginError) -> bool {
    matches!(err.status, 400 | 404 | 410)
}

fn fallback_or(
    res: Result<(Session, Vec<Value>), PluginError>,
    fallback: Result<(Session, Vec<Value>), PluginError>,
) -> Result<(Session, Vec<Value>), PluginError> {
    match res {
        Err(err) if matches!(err.status, 401 | 403) => Err(err),
        Ok(val) => Ok(val),
        Err(_) => fallback,
    }
}

fn start_station(
    client: &YmHttpClient,
    station: &str,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    match station_batch(client, station, None, token) {
        Ok((s, items)) if !items.is_empty() => Ok((s, items)),
        Ok(empty) => fallback_or(session_new_batch(client, station, token), Ok(empty)),
        Err(err) if should_try_session_api(&err) => {
            fallback_or(session_new_batch(client, station, token), Err(err))
        }
        Err(err) => Err(err),
    }
}

fn next_station(
    client: &YmHttpClient,
    s: &Session,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    if let Some(rid) = &s.radio_session_id {
        return match session_next_batch(client, s, rid, token) {
            Ok((next, items)) if !items.is_empty() => Ok((next, items)),
            Ok(empty) => fallback_or(session_new_batch(client, &s.station, token), Ok(empty)),
            Err(err) if should_try_session_api(&err) => {
                fallback_or(session_new_batch(client, &s.station, token), Err(err))
            }
            Err(err) => Err(err),
        };
    }
    match station_batch(client, &s.station, s.last.as_deref(), token) {
        Ok((next, items)) if !items.is_empty() => Ok((next, items)),
        Ok(empty) => fallback_or(session_new_batch(client, &s.station, token), Ok(empty)),
        Err(err) if should_try_session_api(&err) => {
            fallback_or(session_new_batch(client, &s.station, token), Err(err))
        }
        Err(err) => Err(err),
    }
}

pub(crate) fn station(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let token = token.ok_or_else(|| auth_required("play My Wave"))?;
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    let session = || {
        params
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_request("missing session"))
            .and_then(Session::decode)
    };
    match action {
        "start" => {
            let station = seed_station(params)?;
            if !safe_path_seg(&station) {
                return Err(PluginError::invalid_request("invalid station seed"));
            }
            let (s, items) = start_station(client, &station, token)?;
            // Telemetry failure must not discard a valid track batch, except auth errors.
            if let Err(err) = feedback(client, &s, "radioStarted", None, None, token)
                && matches!(err.status, 401 | 403)
            {
                return Err(err);
            }
            Ok(json!({ "session": s.encode(), "items": items }))
        }
        "next" => {
            let s = session()?;
            let (next, items) = next_station(client, &s, token)?;
            Ok(json!({ "session": next.encode(), "items": items }))
        }
        "feedback" => {
            let s = session()?;
            let track = params
                .get("track")
                .filter(|v| !v.is_null())
                .map(|_| target(params, Some("track")).and_then(want_track))
                .transpose()?;
            let played = params.get("position_ms").and_then(Value::as_u64);
            let event = params.get("event").and_then(Value::as_str).unwrap_or("");
            let need_track = || {
                track
                    .clone()
                    .ok_or_else(|| PluginError::invalid_request("feedback needs a track"))
            };
            match event {
                "started" => feedback(
                    client,
                    &s,
                    "trackStarted",
                    Some(&need_track()?),
                    None,
                    token,
                )?,
                "finished" => {
                    feedback(
                        client,
                        &s,
                        "trackFinished",
                        Some(&need_track()?),
                        Some(played.unwrap_or(0)),
                        token,
                    )?;
                }
                "skip" => feedback(
                    client,
                    &s,
                    "skip",
                    Some(&need_track()?),
                    Some(played.unwrap_or(0)),
                    token,
                )?,
                "like" | "dislike" => {
                    let tid = need_track()?;
                    let uid = account_uid(client, token)?;
                    let list = if event == "like" { "likes" } else { "dislikes" };
                    rate(client, &uid, list, &Native::Track(tid.clone()), true, token)?;
                    let _ = feedback(client, &s, event, Some(&tid), played, token);
                }
                other => {
                    return Err(PluginError::invalid_request(format!(
                        "unknown station event `{other}`"
                    )));
                }
            }
            Ok(json!({ "session": s.encode(), "items": [] }))
        }
        other => Err(PluginError::invalid_request(format!(
            "unknown station action `{other}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_formats_known_epochs() {
        assert_eq!(iso8601_utc(0), "1970-01-01T00:00:00.000Z");
        // 2024-02-29T12:34:56.789Z (leap day)
        assert_eq!(iso8601_utc(1_709_210_096_789), "2024-02-29T12:34:56.789Z");
        // 2026-12-17T00:00:00.000Z
        assert_eq!(iso8601_utc(1_797_465_600_000), "2026-12-17T00:00:00.000Z");
    }

    #[test]
    fn session_roundtrips_classic_and_rotor_modes_and_rejects_traversal() {
        let classic = Session {
            radio_session_id: None,
            station: "user:onyourwave".to_owned(),
            batch: "1734432000123456-7890.abc+def/gh=".to_owned(),
            last: Some("102".to_owned()),
        };
        assert_eq!(Session::decode(&classic.encode()).ok(), Some(classic));

        let modern = Session {
            radio_session_id: Some("rs-abc123_45".to_owned()),
            station: "user:onyourwave".to_owned(),
            batch: "batch-99".to_owned(),
            last: Some("106".to_owned()),
        };
        assert_eq!(Session::decode(&modern.encode()).ok(), Some(modern));

        assert!(Session::decode("user:onyourwave|../x|").is_err());
        assert!(Session::decode("../evil|batch|101").is_err());
        assert!(Session::decode("s|../evil|user:onyourwave|batch|101").is_err());
    }

    #[test]
    fn collect_tracks_skips_ads_errors_and_invalid_ids_and_handles_nulls()
    -> Result<(), serde_json::Error> {
        let b: RotorBatch = serde_json::from_str(
            r#"{
                "batchId": "b-1",
                "sequence": [
                    { "type": "ad", "track": { "id": "999", "title": "Ad" } },
                    { "type": "track", "track": { "id": "", "title": "Empty" } },
                    { "type": "track", "track": { "id": "101", "title": "Good", "artists": null, "albums": null } },
                    { "type": "track", "track": { "id": "101", "title": "Dup" } },
                    { "type": "track", "track": { "id": "105", "title": "Bad", "error": "not-available" } }
                ]
            }"#,
        )?;
        let tracks = collect_tracks(b.sequence);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks.first().map(|t| t.id.as_str()), Some("101"));
        Ok(())
    }

    #[test]
    fn fallback_or_propagates_auth_errors() {
        let orig = PluginError::new("upstream.http", "missing", false).with_status(404);
        let unauth = PluginError::new("auth.unauthorized", "expired", false).with_status(401);
        let forbid = PluginError::new("auth.forbidden", "denied", false).with_status(403);
        let transient = PluginError::new("upstream.http", "boom", true).with_status(502);
        assert_eq!(
            fallback_or(Err(unauth), Err(orig.clone()))
                .err()
                .map(|e| e.status),
            Some(401)
        );
        assert_eq!(
            fallback_or(Err(forbid), Err(orig.clone()))
                .err()
                .map(|e| e.status),
            Some(403)
        );
        assert_eq!(
            fallback_or(Err(transient), Err(orig))
                .err()
                .map(|e| e.status),
            Some(404)
        );
    }
}
