//! `library.write`: likes / unlikes and relative playlist edits on the
//! linked account.

use crate::client::YmHttpClient;
use crate::codes;
use crate::collections::{account_uid, auth_required, hydrate_tracks};
use crate::discovery::{target, want_track};
use crate::model::{Native, YmPlaylist};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

/// `likes` or `dislikes` list, add or remove.
pub(crate) fn rate(
    client: &YmHttpClient,
    uid: &str,
    list: &str,
    target: &Native,
    add: bool,
    token: &str,
) -> Result<(), PluginError> {
    let (section, field, id) = match target {
        Native::Track(id) => ("tracks", "track-ids", id.clone()),
        Native::Album(id) => ("albums", "album-ids", id.clone()),
        Native::Artist(id) => ("artists", "artist-ids", id.clone()),
        Native::Playlist { uid, kind } => ("playlists", "playlist-ids", format!("{uid}:{kind}")),
        Native::Likes => return Err(PluginError::invalid_request("cannot like «Мне нравится»")),
    };
    let verb = if add { "add-multiple" } else { "remove" };
    let path = format!("/users/{uid}/{list}/{section}/{verb}");
    let _: Value = client.post_form_json(&path, &[(field, id)], Some(token))?;
    Ok(())
}

fn track_list(params: &Value) -> Result<Vec<String>, PluginError> {
    let raw = params
        .get("tracks")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= 200)
        .ok_or_else(|| PluginError::invalid_request("tracks must hold 1..=200 refs"))?;
    raw.iter()
        .map(|t| {
            if let Some(s) = t.as_str() {
                return Native::parse(s)
                    .ok_or_else(|| PluginError::invalid_request("invalid track id"))
                    .and_then(want_track);
            }
            target(t, None).and_then(want_track)
        })
        .collect()
}

fn edit_playlist(
    client: &YmHttpClient,
    me: &str,
    params: &Value,
    add: bool,
    token: &str,
) -> Result<(), PluginError> {
    let Native::Playlist { uid, kind } = target(params, Some("playlist"))? else {
        return Err(PluginError::invalid_request("expected a playlist id"));
    };
    if uid != me {
        return Err(
            PluginError::new(codes::AUTH_FORBIDDEN, "playlist is not yours", false)
                .with_status(403),
        );
    }
    let ids = track_list(params)?;
    let pl: YmPlaylist =
        client.get_json(&format!("/users/{uid}/playlists/{kind}"), &[], Some(token))?;
    let revision = pl
        .revision
        .ok_or_else(|| PluginError::new(codes::UPSTREAM_DECODE, "no playlist revision", false))?;
    let diff = if add {
        let hydrated = hydrate_tracks(client, &ids, Some(token))?;
        let tracks: Vec<Value> = ids
            .iter()
            .filter_map(|id| hydrated.get(id))
            .map(|t| json!({ "id": t.id, "albumId": t.albums.first().map(|a| a.id.clone()) }))
            .collect();
        if tracks.is_empty() {
            return Err(PluginError::not_found("none of the tracks exist"));
        }
        let at = pl.track_count.unwrap_or(pl.tracks.len() as u64);
        vec![json!({ "op": "insert", "at": at, "tracks": tracks })]
    } else {
        let mut ops: Vec<(usize, Value)> = pl
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, s)| ids.contains(&s.id))
            .map(|(i, s)| {
                let album = s
                    .album_id
                    .clone()
                    .or_else(|| s.track.as_ref()?.albums.first().map(|a| a.id.clone()));
                let op = json!({ "op": "delete", "from": i, "to": i + 1,
                    "tracks": [{ "id": s.id, "albumId": album }] });
                (i, op)
            })
            .collect();
        if ops.is_empty() {
            return Ok(());
        }
        ops.sort_by_key(|(i, _)| std::cmp::Reverse(*i));
        ops.into_iter().map(|(_, op)| op).collect()
    };
    let form = [
        ("diff", Value::Array(diff).to_string()),
        ("revision", revision.to_string()),
    ];
    let _: Value = client.post_form_json(
        &format!("/users/{uid}/playlists/{kind}/change-relative"),
        &form,
        Some(token),
    )?;
    Ok(())
}

pub(crate) fn library_write(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let token = token.ok_or_else(|| auth_required("change your library"))?;
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    let uid = account_uid(client, token)?;
    match action {
        "like" | "unlike" => {
            let t = target(params, Some("target"))?;
            rate(client, &uid, "likes", &t, action == "like", token)?;
        }
        "playlist_add" | "playlist_remove" => {
            edit_playlist(client, &uid, params, action == "playlist_add", token)?;
        }
        other => {
            return Err(PluginError::invalid_request(format!(
                "unknown library action `{other}`"
            )));
        }
    }
    Ok(json!({}))
}
