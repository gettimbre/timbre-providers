//! «Моя волна» and seeded rotor stations: `start`, `next`, and listening
//! `feedback` reported back to the rotor so the wave adapts.

use crate::client::YmHttpClient;
use crate::collections::{account_uid, auth_required};
use crate::discovery::{target, want_track};
use crate::fileinfo::now_ms;
use crate::library::rate;
use crate::model::{Native, YmTrack};
use crate::wire::{PRIVATE, track_to_wire};
use serde::Deserialize;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const MY_WAVE: &str = "user:onyourwave";
const FROM: &str = "timbre";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Batch {
    #[serde(default)]
    sequence: Vec<Slot>,
    #[serde(default)]
    batch_id: Option<String>,
}

#[derive(Deserialize)]
struct Slot {
    #[serde(default)]
    track: Option<YmTrack>,
}

/// `station|batch|last track`; rotor ids are `type:tag`.
struct Session {
    station: String,
    batch: String,
    last: Option<String>,
}

fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
}

impl Session {
    fn encode(&self) -> String {
        format!(
            "{}|{}|{}",
            self.station,
            self.batch,
            self.last.as_deref().unwrap_or("")
        )
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let mut parts = raw.split('|');
        let (station, batch, last) = (parts.next(), parts.next(), parts.next());
        let (Some(station), Some(batch), Some(last), None) = (station, batch, last, parts.next())
        else {
            return Err(bad());
        };
        if !safe(station) || !(batch.is_empty() || safe(batch)) || !(last.is_empty() || safe(last))
        {
            return Err(bad());
        }
        Ok(Self {
            station: station.to_owned(),
            batch: batch.to_owned(),
            last: Some(last.to_owned()).filter(|l| !l.is_empty()),
        })
    }
}

fn seed_station(params: &Value) -> Result<String, PluginError> {
    if params.get("seed").is_none() {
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
    let mut body = json!({
        "type": kind,
        "timestamp": now_ms() / 1000,
        "from": FROM,
    });
    if let Some(map) = body.as_object_mut() {
        if let Some(t) = track {
            map.insert("trackId".into(), json!(t));
        }
        if let Some(ms) = played_ms {
            map.insert("totalPlayedSeconds".into(), json!(ms / 1000));
        }
    }
    let query: Vec<(&str, String)> = if s.batch.is_empty() {
        Vec::new()
    } else {
        vec![("batch-id", s.batch.clone())]
    };
    let path = format!("/rotor/station/{}/feedback", s.station);
    let _: Value = client.post_json_body(&path, &query, &body, Some(token))?;
    Ok(())
}

fn batch(
    client: &YmHttpClient,
    station: &str,
    last: Option<&str>,
    token: &str,
) -> Result<(Session, Vec<Value>), PluginError> {
    let mut query = vec![("settings2", "true".to_owned())];
    if let Some(l) = last {
        query.push(("queue", l.to_owned()));
    }
    let b: Batch = client.get_json(
        &format!("/rotor/station/{station}/tracks"),
        &query,
        Some(token),
    )?;
    let tracks: Vec<YmTrack> = b.sequence.into_iter().filter_map(|s| s.track).collect();
    let session = Session {
        station: station.to_owned(),
        batch: b.batch_id.filter(|id| safe(id)).unwrap_or_default(),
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
    Ok((session, items))
}

pub(crate) fn station(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let token = token.ok_or_else(|| auth_required("play «Моя волна»"))?;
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
            if !safe(&station) {
                return Err(PluginError::invalid_request("invalid station seed"));
            }
            let (s, items) = batch(client, &station, None, token)?;
            feedback(client, &s, "radioStarted", None, None, token)?;
            Ok(json!({ "session": s.encode(), "items": items }))
        }
        "next" => {
            let s = session()?;
            let (next, items) = batch(client, &s.station, s.last.as_deref(), token)?;
            Ok(json!({ "session": next.encode(), "items": items }))
        }
        "feedback" => {
            let s = session()?;
            let track = params
                .get("track")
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
                        played,
                        token,
                    )?;
                }
                "skip" => feedback(client, &s, "skip", Some(&need_track()?), played, token)?,
                "like" | "dislike" => {
                    let uid = account_uid(client, token)?;
                    let list = if event == "like" { "likes" } else { "dislikes" };
                    rate(
                        client,
                        &uid,
                        list,
                        &Native::Track(need_track()?),
                        true,
                        token,
                    )?;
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
