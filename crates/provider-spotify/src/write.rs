//! `library.write`: like / unlike tracks, albums, artists and playlists, and
//! add / remove playlist tracks (Liked Songs maps to like / unlike).

use crate::api::Authed;
use crate::client::Method;
use crate::discovery::target;
use crate::model::Native;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const IDS_PER_CALL: usize = 50;
const URIS_PER_CALL: usize = 100;

fn like(api: &Authed<'_>, method: Method, item: &Native) -> Result<(), PluginError> {
    let ids = |id: &str| vec![("ids", id.to_owned())];
    match item {
        Native::Track(id) => api.write(method, "/me/tracks", &ids(id), None),
        Native::Album(id) => api.write(method, "/me/albums", &ids(id), None),
        Native::Artist(id) => {
            let mut q = ids(id);
            q.push(("type", "artist".to_owned()));
            api.write(method, "/me/following", &q, None)
        }
        Native::Playlist(id) => api.write(method, &format!("/playlists/{id}/followers"), &[], None),
        Native::Liked => Err(PluginError::invalid_request("Liked Songs cannot be liked")),
    }
}

fn track_ids(params: &Value) -> Result<Vec<String>, PluginError> {
    let raw = params
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing tracks array"))?;
    raw.iter()
        .map(|t| match target(t, None)? {
            Native::Track(id) => Ok(id),
            _ => Err(PluginError::invalid_request("playlists hold tracks only")),
        })
        .collect()
}

/// `/playlists/{id}/items` replaced `/tracks` in 2026; older deployments 404.
fn playlist_call(
    api: &Authed<'_>,
    method: Method,
    id: &str,
    body: &Value,
) -> Result<(), PluginError> {
    match api.write(method, &format!("/playlists/{id}/items"), &[], Some(body)) {
        Err(e) if e.status == 404 => {
            api.write(method, &format!("/playlists/{id}/tracks"), &[], Some(body))
        }
        other => other,
    }
}

pub(crate) fn library_write(api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match action {
        "like" | "unlike" => {
            let method = if action == "like" {
                Method::Put
            } else {
                Method::Delete
            };
            like(api, method, &target(params, Some("target"))?)?;
        }
        "playlist_add" | "playlist_remove" => {
            let add = action == "playlist_add";
            let ids = track_ids(params)?;
            match target(params, Some("playlist"))? {
                Native::Liked => {
                    let method = if add { Method::Put } else { Method::Delete };
                    for chunk in ids.chunks(IDS_PER_CALL) {
                        api.write(method, "/me/tracks", &[("ids", chunk.join(","))], None)?;
                    }
                }
                Native::Playlist(id) => {
                    for chunk in ids.chunks(URIS_PER_CALL) {
                        let uris: Vec<String> =
                            chunk.iter().map(|t| format!("spotify:track:{t}")).collect();
                        if add {
                            playlist_call(api, Method::Post, &id, &json!({ "uris": uris }))?;
                        } else {
                            let tracks: Vec<Value> =
                                uris.iter().map(|u| json!({ "uri": u })).collect();
                            playlist_call(api, Method::Delete, &id, &json!({ "tracks": tracks }))?;
                        }
                    }
                }
                _ => return Err(PluginError::invalid_request("target is not a playlist")),
            }
        }
        other => {
            return Err(PluginError::invalid_request(format!(
                "unknown library action `{other}`"
            )));
        }
    }
    Ok(json!({}))
}
