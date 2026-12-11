//! Personal collections («Мне нравится», user playlists) plus album / artist /
//! playlist item paging with order-preserving batch hydration of track stubs.

use crate::client::YmHttpClient;
use crate::model::YmTrackPosition;
use crate::model::{
    Native, YmAlbum, YmArtist, YmLikes, YmPlaylist, YmStatus, YmTrack, YmTrackShort,
};
use crate::wire::{
    PRIVATE, PUBLIC, album_to_wire, artist_to_wire, likes_collection_wire, playlist_scope,
    playlist_to_wire, track_to_wire,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use timbre_provider_sdk::PluginError;

const HYDRATE_CHUNK: usize = 100;

pub(crate) fn auth_required(what: &str) -> PluginError {
    PluginError::new(
        "auth.required",
        format!("link a Yandex Music OAuth token to {what}"),
        false,
    )
    .with_status(401)
}

pub(crate) fn account_uid(client: &YmHttpClient, token: &str) -> Result<String, PluginError> {
    let status: YmStatus = client.get_json("/account/status", &[], Some(token))?;
    status.account.uid.ok_or_else(|| {
        PluginError::new(
            "auth.unauthorized",
            "Yandex did not accept the OAuth token",
            false,
        )
        .with_status(401)
    })
}

/// `POST /tracks` in chunks; result keyed by track id.
pub(crate) fn hydrate_tracks(
    client: &YmHttpClient,
    ids: &[String],
    token: Option<&str>,
) -> Result<HashMap<String, YmTrack>, PluginError> {
    let mut map = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(HYDRATE_CHUNK) {
        if chunk.is_empty() {
            continue;
        }
        let batch: Vec<YmTrack> = client.post_form_json(
            "/tracks",
            &[
                ("track-ids", chunk.join(",")),
                ("with-positions", "false".to_owned()),
            ],
            token,
        )?;
        for t in batch {
            map.insert(t.id.clone(), t);
        }
    }
    Ok(map)
}

pub(crate) fn page_params(params: &Value, default_limit: u64) -> (usize, usize) {
    let limit = usize::try_from(
        params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(default_limit)
            .clamp(1, 200),
    )
    .unwrap_or(50);
    let offset =
        usize::try_from(params.get("offset").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);
    (offset, limit)
}

fn hydrate_shorts(
    client: &YmHttpClient,
    shorts: Vec<YmTrackShort>,
    token: Option<&str>,
    scope: &str,
) -> Result<Vec<Value>, PluginError> {
    let stub_ids: Vec<String> = shorts
        .iter()
        .filter(|s| s.track.is_none())
        .map(|s| s.id.clone())
        .collect();
    let hydrated = hydrate_tracks(client, &stub_ids, token)?;
    let art = client.art_base();
    Ok(shorts
        .into_iter()
        .filter_map(|s| match s.track {
            Some(full) => Some(track_to_wire(&full, art, scope)),
            None => hydrated.get(&s.id).map(|t| track_to_wire(t, art, scope)),
        })
        .collect())
}

pub(crate) fn page_json(items: &[Value], total: usize, offset: usize, limit: usize) -> Value {
    json!({
        "items": items,
        "total": total,
        "has_more": offset.saturating_add(limit) < total
    })
}

pub(crate) fn list_collections(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let token = token.ok_or_else(|| auth_required("browse your playlists and likes"))?;
    let uid = account_uid(client, token)?;
    let (offset, limit) = page_params(params, 25);
    match params.get("collection_kind").and_then(Value::as_str) {
        None | Some("playlists") => {}
        Some("liked_tracks") => return liked_tracks(client, &uid, token, offset, limit),
        Some("saved_albums") => return saved_albums(client, &uid, token, offset, limit),
        Some("followed_artists") => return followed_artists(client, &uid, token, offset, limit),
        Some(other) => {
            return Err(PluginError::invalid_request(format!(
                "unknown collection kind `{other}`"
            )));
        }
    }
    let playlists: Vec<YmPlaylist> =
        client.get_json(&format!("/users/{uid}/playlists/list"), &[], Some(token))?;
    let mut all = Vec::with_capacity(playlists.len() + 1);
    all.push(likes_collection_wire(None));
    all.extend(
        playlists
            .iter()
            .filter_map(|pl| playlist_to_wire(pl, client.art_base(), PRIVATE)),
    );
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
    Ok(page_json(&items, total, offset, limit))
}

fn liked_tracks(
    client: &YmHttpClient,
    uid: &str,
    token: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let likes: YmLikes =
        client.get_json(&format!("/users/{uid}/likes/tracks"), &[], Some(token))?;
    let total = likes.library.tracks.len();
    let page: Vec<YmTrackShort> = likes
        .library
        .tracks
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();
    let items = hydrate_shorts(client, page, Some(token), PRIVATE)?;
    Ok(page_json(&items, total, offset, limit))
}

/// Liked albums / artists come bare or wrapped with a `timestamp`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Liked<T> {
    Album { album: T },
    Artist { artist: T },
    Bare(T),
}

impl<T> Liked<T> {
    fn into_inner(self) -> T {
        match self {
            Self::Album { album: v } | Self::Artist { artist: v } | Self::Bare(v) => v,
        }
    }
}

fn saved_albums(
    client: &YmHttpClient,
    uid: &str,
    token: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let all: Vec<Liked<YmAlbum>> = client.get_json(
        &format!("/users/{uid}/likes/albums"),
        &[("rich", "true".to_owned())],
        Some(token),
    )?;
    let total = all.len();
    let items: Vec<Value> = all
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|a| album_to_wire(&a.into_inner(), client.art_base(), PRIVATE))
        .collect();
    Ok(page_json(&items, total, offset, limit))
}

fn followed_artists(
    client: &YmHttpClient,
    uid: &str,
    token: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, PluginError> {
    let all: Vec<Liked<YmArtist>> = client.get_json(
        &format!("/users/{uid}/likes/artists"),
        &[("with-timestamps", "false".to_owned())],
        Some(token),
    )?;
    let total = all.len();
    let items: Vec<Value> = all
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|a| {
            let mut v = artist_to_wire(&a.into_inner(), client.art_base());
            if let Some(m) = v.as_object_mut() {
                m.insert("scope".into(), json!(PRIVATE));
            }
            v
        })
        .collect();
    Ok(page_json(&items, total, offset, limit))
}

pub(crate) fn flatten_volumes(volumes: Vec<Vec<YmTrack>>) -> Vec<YmTrack> {
    volumes
        .into_iter()
        .enumerate()
        .flat_map(|(disc, tracks)| {
            tracks
                .into_iter()
                .enumerate()
                .map(move |(i, t)| with_position(t, disc, i))
        })
        .collect()
}

/// Album volumes carry order but tracks may lack `albums[].trackPosition`.
fn with_position(mut t: YmTrack, disc: usize, index: usize) -> YmTrack {
    if let Some(a) = t.albums.first_mut()
        && a.track_position.is_none()
    {
        a.track_position = Some(YmTrackPosition {
            volume: u32::try_from(disc + 1).ok(),
            index: u32::try_from(index + 1).ok(),
        });
    }
    t
}

#[derive(Deserialize)]
struct ArtistTracks {
    #[serde(default)]
    tracks: Vec<YmTrack>,
}

pub(crate) fn collection_items(
    client: &YmHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("collection"))
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing collection id"))?;
    let key = Native::parse(raw)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid collection `{raw}`")))?;
    let (offset, limit) = page_params(params, 50);
    let art = client.art_base();
    match key {
        Native::Likes => {
            let token = token.ok_or_else(|| auth_required("read «Мне нравится»"))?;
            let uid = account_uid(client, token)?;
            liked_tracks(client, &uid, token, offset, limit)
        }
        Native::Playlist { uid, kind } => {
            let pl: YmPlaylist =
                client.get_json(&format!("/users/{uid}/playlists/{kind}"), &[], token)?;
            let total = pl.tracks.len();
            let scope = playlist_scope(&pl);
            let page: Vec<YmTrackShort> = pl.tracks.into_iter().skip(offset).take(limit).collect();
            let items = hydrate_shorts(client, page, token, scope)?;
            Ok(page_json(&items, total, offset, limit))
        }
        Native::Album(id) => {
            let album: YmAlbum =
                client.get_json(&format!("/albums/{id}/with-tracks"), &[], token)?;
            let all = flatten_volumes(album.volumes);
            let total = all.len();
            let items: Vec<Value> = all
                .iter()
                .skip(offset)
                .take(limit)
                .map(|t| track_to_wire(t, art, PUBLIC))
                .collect();
            Ok(page_json(&items, total, offset, limit))
        }
        Native::Artist(id) => {
            let resp: ArtistTracks = client.get_json(
                &format!("/artists/{id}/tracks"),
                &[
                    ("page", (offset / limit).to_string()),
                    ("page-size", limit.to_string()),
                ],
                token,
            )?;
            let count = resp.tracks.len();
            let items: Vec<Value> = resp
                .tracks
                .iter()
                .map(|t| track_to_wire(t, art, PUBLIC))
                .collect();
            Ok(json!({ "items": items, "total": null, "has_more": count >= limit }))
        }
        Native::Track(_) => Err(PluginError::invalid_request("a track is not a collection")),
    }
}
