//! `album`, `artist` and `related` operations over api-v2 sets, users,
//! `toptracks`, `relatedartists` and `/tracks/{id}/related`.

use crate::client::ScHttpClient;
use crate::fetch::fetch_tracks_batched;
use crate::meta::slug;
use crate::model::{
    CollectionKey, ScCollectionResp, ScPlaylist, ScTrack, ScUser, parse_collection_key,
    parse_track_key, strip_provider_prefix,
};
use crate::wire::{
    PRIVATE, label_artist_wire, playlist_scope, playlist_to_wire, track_scope, track_to_wire,
    user_to_wire,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const SECTION: &str = "20";

fn target(params: &Value) -> Result<&str, PluginError> {
    params
        .get("native")
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .map(|s| strip_provider_prefix(s.trim()))
        .ok_or_else(|| PluginError::invalid_request("missing target id"))
}

/// Optional page sections: a missing or forbidden endpoint is an empty list.
fn optional<T: DeserializeOwned>(
    client: &ScHttpClient,
    path: &str,
    token: Option<&str>,
) -> Result<Vec<T>, PluginError> {
    match client.get_api_json::<ScCollectionResp<T>>(path, &[("limit", SECTION)], token) {
        Ok(r) => Ok(r.collection),
        Err(e) if matches!(e.status, 403 | 404) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Set tracks come back partly as id-only stubs; hydrate them in batches.
pub(crate) fn set_tracks(
    client: &ScHttpClient,
    tracks: &[ScTrack],
    token: Option<&str>,
    private_set: bool,
) -> Result<Vec<Value>, PluginError> {
    let stubs: Vec<u64> = tracks
        .iter()
        .filter(|t| t.is_stub())
        .map(|t| t.id)
        .collect();
    let hydrated = fetch_tracks_batched(client, &stubs, token)?;
    let scope = |t: &ScTrack| if private_set { PRIVATE } else { track_scope(t) };
    Ok(tracks
        .iter()
        .filter_map(|t| {
            if t.is_stub() {
                hydrated.get(&t.id)
            } else {
                Some(t)
            }
        })
        .enumerate()
        .map(|(i, t)| {
            let mut w = track_to_wire(t, client.art_base(), scope(t));
            if let Some(m) = w.as_object_mut() {
                m.insert("track_number".into(), json!(i + 1));
            }
            w
        })
        .collect())
}

pub(crate) fn album(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let raw = target(params)?;
    let Some(CollectionKey::Playlist { id, secret_token }) = parse_collection_key(raw) else {
        return Err(PluginError::invalid_request(format!(
            "invalid album `{raw}`"
        )));
    };
    let q: Vec<(&str, &str)> = secret_token
        .as_deref()
        .map(|s| ("secret_token", s))
        .into_iter()
        .collect();
    let mut pl: ScPlaylist = client.get_api_json(&format!("/playlists/{id}"), &q, token)?;
    let tracks = std::mem::take(&mut pl.tracks);
    let mut album = playlist_to_wire(&pl, client.art_base(), playlist_scope(&pl));
    let tracks = set_tracks(client, &tracks, token, pl.is_private())?;
    if let Some(m) = album.as_object_mut()
        && m.get("track_count").is_none_or(Value::is_null)
        && !tracks.is_empty()
    {
        m.insert("track_count".into(), json!(tracks.len()));
    }
    Ok(json!({ "album": album, "tracks": tracks }))
}

pub(crate) fn artist(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let raw = target(params)?;
    if let Some(label) = raw.strip_prefix("a.") {
        return label_artist(client, label, token);
    }
    let id: u64 = raw
        .strip_prefix("u.")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| PluginError::invalid_request(format!("invalid artist `{raw}`")))?;
    let user: ScUser = client.get_api_json(&format!("/users/{id}"), &[], token)?;
    let art = client.art_base();
    let top: Vec<ScTrack> = optional(client, &format!("/users/{id}/toptracks"), token)?;
    let top = if top.is_empty() {
        optional(client, &format!("/users/{id}/tracks"), token)?
    } else {
        top
    };
    let sets: Vec<ScPlaylist> = optional(client, &format!("/users/{id}/albums"), token)?;
    let similar: Vec<ScUser> = optional(client, &format!("/users/{id}/relatedartists"), token)?;
    Ok(json!({
        "artist": user_to_wire(&user, art),
        "top_tracks": top.iter().map(|t| track_to_wire(t, art, track_scope(t))).collect::<Vec<_>>(),
        "albums": sets.iter().map(|p| playlist_to_wire(p, art, playlist_scope(p))).collect::<Vec<_>>(),
        "similar": similar.iter().map(|u| user_to_wire(u, art)).collect::<Vec<_>>(),
    }))
}

/// Label artists have no profile: the page is the catalog search for their
/// name narrowed to tracks whose publisher credit matches.
fn label_artist(
    client: &ScHttpClient,
    label: &str,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    if label.is_empty() || label.len() > 200 {
        return Err(PluginError::invalid_request("invalid label artist id"));
    }
    let query = label.replace('-', " ");
    let found: ScCollectionResp<ScTrack> =
        client.get_api_json("/search/tracks", &[("q", &query), ("limit", "50")], token)?;
    let credited = |t: &&ScTrack| {
        t.publisher_metadata
            .as_ref()
            .and_then(|m| m.artist.as_deref())
            .is_some_and(|a| slug(a) == label || slug(a).starts_with(&format!("{label}-feat")))
    };
    let tracks: Vec<&ScTrack> = found.collection.iter().filter(credited).collect();
    let Some(first) = tracks.first() else {
        return Err(PluginError::not_found(format!(
            "no tracks credit `{label}`"
        )));
    };
    let name = first
        .publisher_metadata
        .as_ref()
        .and_then(|m| m.artist.as_deref())
        .unwrap_or(&query);
    let name = crate::meta::track_credits(first)
        .first()
        .and_then(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| name.to_owned());
    let art = client.art_base();
    Ok(json!({
        "artist": label_artist_wire(label, &name),
        "top_tracks": tracks.iter().map(|t| track_to_wire(t, art, track_scope(t))).collect::<Vec<_>>(),
        "albums": [],
        "similar": [],
    }))
}

pub(crate) fn related(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let raw = target(params)?;
    let key = parse_track_key(raw)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid track `{raw}`")))?;
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 50);
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(1000);
    let (limit_s, offset_s) = (limit.to_string(), offset.to_string());
    let resp: ScCollectionResp<ScTrack> = client.get_api_json(
        &format!("/tracks/{}/related", key.id),
        &[
            ("limit", &limit_s),
            ("offset", &offset_s),
            ("linked_partitioning", "1"),
        ],
        token,
    )?;
    let art = client.art_base();
    let items: Vec<Value> = resp
        .collection
        .iter()
        .filter(|t| t.id != key.id)
        .map(|t| track_to_wire(t, art, track_scope(t)))
        .collect();
    Ok(json!({
        "items": items,
        "total": resp.total_results,
        "has_more": resp.next_href.is_some_and(|n| !n.is_empty())
    }))
}
