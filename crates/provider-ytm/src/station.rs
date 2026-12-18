//! Radio stations over `InnerTube` `next`: Supermix (from `FEmusic_home`),
//! track radio (`RDAMVM<videoId>`), artist radio (from the artist page), and
//! continuation-token paging carried inside the opaque `session`.

use crate::catalog::Api;
use crate::mixes::home_entries;
use crate::model::Native;
use crate::parse::{Kind, find_key, items, radio_continuation};
use crate::wire::{PRIVATE, PUBLIC, item_to_wire};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    playlist_id: String,
    continuation: Option<String>,
    personal: bool,
}

fn safe_playlist_id(raw: &str) -> bool {
    (2..=80).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn safe_continuation(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 4096
        && !raw.contains("..")
        && !raw.contains('|')
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'-' | b'=' | b'.' | b'%' | b'+' | b':' | b'/')
        })
}

impl Session {
    fn encode(&self) -> String {
        let mode = if self.personal { "p" } else { "c" };
        let cont = self.continuation.as_deref().unwrap_or("");
        format!("ytm|{mode}|{}|{cont}", self.playlist_id)
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (mode, playlist_id, cont) = match parts.as_slice() {
            ["ytm", mode, pl, cont] => (*mode, *pl, *cont),
            _ => return Err(bad()),
        };
        let personal = match mode {
            "p" => true,
            "c" => false,
            _ => return Err(bad()),
        };
        if !safe_playlist_id(playlist_id) || !(cont.is_empty() || safe_continuation(cont)) {
            return Err(bad());
        }
        Ok(Self {
            playlist_id: playlist_id.to_owned(),
            continuation: (!cont.is_empty()).then(|| cont.to_owned()),
            personal,
        })
    }
}

fn find_playlist(v: &Value, prefix: &str, depth: usize) -> Option<String> {
    if depth > 64 {
        return None;
    }
    match v {
        Value::Object(m) => {
            if let Some(id) = m.get("playlistId").and_then(Value::as_str)
                && id.starts_with(prefix)
                && safe_playlist_id(id)
            {
                return Some(id.to_owned());
            }
            m.values().find_map(|c| find_playlist(c, prefix, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|c| find_playlist(c, prefix, depth + 1)),
        _ => None,
    }
}

/// The artist's own radio. Song menus on the same page carry `RDAMVM` ids and
/// featured playlists `RDCLAK` ids; neither is the artist radio.
fn artist_radio(page: &Value) -> Option<String> {
    find_key(page, "startRadioButton", 0)
        .and_then(|b| find_playlist(b, "RD", 0))
        .or_else(|| find_playlist(page, "RDEM", 0))
}

fn resolve_start(
    api: &Api<'_>,
    params: &Value,
) -> Result<(String, Option<String>, bool), PluginError> {
    if let Some(native) = requested_station(params) {
        let Some(id) = native.strip_prefix("st.") else {
            return Err(PluginError::invalid_request(format!(
                "invalid station `{native}`"
            )));
        };
        if !safe_playlist_id(id) {
            return Err(PluginError::invalid_request(format!(
                "invalid station `{native}`"
            )));
        }
        return Ok((id.to_owned(), None, api.session.is_some()));
    }
    let seed = params.get("seed").filter(|v| !v.is_null());
    let Some(seed) = seed else {
        let entries = home_entries(api)?;
        let Some(first) = entries.into_iter().find(|e| e.is_station) else {
            return Err(PluginError::invalid_request(
                "no personal station available; pass a seed or station",
            ));
        };
        return Ok((first.playlist_id, None, true));
    };
    let raw = seed
        .get("native")
        .or_else(|| seed.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing seed id"))?;
    let key = Native::parse(raw)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid seed `{raw}`")))?;
    match key {
        Native::Track(video_id) => Ok((format!("RDAMVM{video_id}"), Some(video_id), false)),
        Native::Artist(artist_id) => {
            let page = api.browse(&artist_id, None)?;
            let radio = artist_radio(&page).ok_or_else(|| {
                PluginError::invalid_request(format!("artist `{artist_id}` has no radio station"))
            })?;
            Ok((radio, None, false))
        }
        Native::Playlist(pl_id) => {
            if !safe_playlist_id(&pl_id) {
                return Err(PluginError::invalid_request("invalid playlist seed"));
            }
            Ok((pl_id, None, api.session.is_some()))
        }
        Native::Album(_) => Err(PluginError::invalid_request(
            "YouTube Music stations support track, artist or playlist seeds",
        )),
    }
}

fn fetch_batch(
    api: &Api<'_>,
    playlist_id: &str,
    video_id: Option<&str>,
    token: Option<&str>,
    personal: bool,
) -> Result<(Session, Vec<Value>), PluginError> {
    let mut body = json!({ "playlistId": playlist_id, "isAudioOnly": true });
    if let (Some(v), Some(map)) = (video_id, body.as_object_mut()) {
        map.insert("videoId".into(), json!(v));
    }
    let resp = api.post("next", token, body)?;
    let scope = if personal { PRIVATE } else { PUBLIC };
    let tracks: Vec<Value> = items(&resp)
        .into_iter()
        .filter(|i| i.kind == Kind::Track)
        .map(|i| item_to_wire(&i, scope, None, api.origin()))
        .collect();
    let next_token =
        radio_continuation(&resp).filter(|t| safe_continuation(t) && Some(t.as_str()) != token);
    let session = Session {
        playlist_id: playlist_id.to_owned(),
        continuation: next_token,
        personal,
    };
    Ok((session, tracks))
}

pub(crate) fn station(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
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
            let (playlist_id, video_id, personal) = resolve_start(api, params)?;
            let (session, tracks) =
                fetch_batch(api, &playlist_id, video_id.as_deref(), None, personal)?;
            Ok(json!({ "session": session.encode(), "items": tracks }))
        }
        "next" => {
            let current = decode()?;
            let Some(token) = current.continuation.as_deref() else {
                return Ok(json!({ "session": current.encode(), "items": [] }));
            };
            let (next, tracks) = fetch_batch(
                api,
                &current.playlist_id,
                None,
                Some(token),
                current.personal,
            )?;
            Ok(json!({ "session": next.encode(), "items": tracks }))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artist_radio_ignores_song_and_featured_playlists() {
        let menu = |id: &str| json!({ "watchEndpoint": { "playlistId": id } });
        let page = json!({
            "contents": [menu("RDAMVMTrackOne001"), menu("RDCLAK5uy_featured"), menu("RDEMartist2")],
            "header": { "startRadioButton": menu("RDEMartist1") }
        });
        assert_eq!(artist_radio(&page).as_deref(), Some("RDEMartist1"));
        let no_button = json!({ "contents": [menu("RDAMVMTrackOne001"), menu("RDEMartist2")] });
        assert_eq!(artist_radio(&no_button).as_deref(), Some("RDEMartist2"));
        let none = json!({ "contents": [menu("RDAMVMTrackOne001")] });
        assert_eq!(artist_radio(&none), None);
    }

    #[test]
    fn session_roundtrips_and_rejects_forged_values() {
        let s = Session {
            playlist_id: "RDAMVMTrackOne001".into(),
            continuation: Some("CAAQAA==".into()),
            personal: false,
        };
        assert_eq!(Session::decode(&s.encode()).ok(), Some(s));
        for bad in [
            "ytm|x|RD1|",
            "ytm|c|../bad|",
            "ytm|c|RD1|../bad",
            "ytm|c|RD1|a|b",
            "not-a-session",
        ] {
            assert!(Session::decode(bad).is_err(), "{bad}");
        }
    }
}
