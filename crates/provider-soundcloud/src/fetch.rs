//! `fetch`: order-preserving hydration of tracks (batched `/tracks?ids=`) and
//! playlists, with private entities scoped to the account.

use crate::client::ScHttpClient;
use crate::model::{
    CollectionKey, ScPlaylist, ScTrack, TrackKey, parse_collection_key, parse_track_key,
};
use crate::wire::{
    PRIVATE, likes_collection_wire, playlist_scope, playlist_to_wire, track_scope, track_to_wire,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use timbre_provider_sdk::{PluginError, ResponseOutcome};

const MAX_BATCH_IDS: usize = 50;

/// Unknown or inaccessible entities drop out of `fetch`; auth and upstream
/// failures surface.
fn skip_missing<T>(r: Result<T, PluginError>) -> Result<Option<T>, PluginError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.status, 403 | 404) => Ok(None),
        Err(e) => Err(e),
    }
}

enum FetchKey {
    Track(TrackKey),
    Collection(CollectionKey),
}

pub(crate) fn handle_fetch(
    client: &ScHttpClient,
    params: &Value,
    oauth_token: Option<&str>,
) -> Result<ResponseOutcome, PluginError> {
    let Some(refs) = params.get("refs").and_then(Value::as_array) else {
        return Err(PluginError::invalid_request("missing refs array"));
    };
    let mut track_ids = Vec::new();
    let mut ordered_keys: Vec<FetchKey> = Vec::with_capacity(refs.len());
    for entry in refs {
        let Some(raw) = entry.as_str().or_else(|| {
            entry
                .get("native")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
        }) else {
            continue;
        };
        if let Some(ck) = parse_collection_key(raw) {
            ordered_keys.push(FetchKey::Collection(ck));
        } else if let Some(tk) = parse_track_key(raw) {
            if tk.secret_token.is_none() {
                track_ids.push(tk.id);
            }
            ordered_keys.push(FetchKey::Track(tk));
        }
    }

    let hydrated = fetch_tracks_batched(client, &track_ids, oauth_token)?;
    let mut items = Vec::with_capacity(ordered_keys.len());
    for key in ordered_keys {
        match key {
            FetchKey::Track(tk) => {
                if let Some(secret) = tk.secret_token.as_deref() {
                    if let Some(track) = skip_missing(client.get_api_json::<ScTrack>(
                        &format!("/tracks/{}", tk.id),
                        &[("secret_token", secret)],
                        oauth_token,
                    ))? {
                        items.push(track_to_wire(&track, client.art_base(), PRIVATE));
                    }
                } else if let Some(track) = hydrated.get(&tk.id) {
                    items.push(track_to_wire(track, client.art_base(), track_scope(track)));
                }
            }
            FetchKey::Collection(CollectionKey::Playlist { id, secret_token }) => {
                let mut q = Vec::new();
                if let Some(sec) = secret_token.as_deref() {
                    q.push(("secret_token", sec));
                }
                if let Some(pl) = skip_missing(client.get_api_json::<ScPlaylist>(
                    &format!("/playlists/{id}"),
                    &q,
                    oauth_token,
                ))? {
                    items.push(playlist_to_wire(
                        &pl,
                        client.art_base(),
                        playlist_scope(&pl),
                    ));
                }
            }
            FetchKey::Collection(CollectionKey::Likes) => {
                items.push(likes_collection_wire());
            }
        }
    }
    Ok(ResponseOutcome::json(json!({ "items": items })))
}

pub(crate) fn fetch_tracks_batched(
    client: &ScHttpClient,
    ids: &[u64],
    oauth_token: Option<&str>,
) -> Result<HashMap<u64, ScTrack>, PluginError> {
    let mut map = HashMap::new();
    for chunk in ids.chunks(MAX_BATCH_IDS) {
        if chunk.is_empty() {
            continue;
        }
        let joined = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let batch: Vec<ScTrack> =
            client.get_api_json("/tracks", &[("ids", &joined)], oauth_token)?;
        for track in batch {
            map.insert(track.id, track);
        }
    }
    Ok(map)
}
