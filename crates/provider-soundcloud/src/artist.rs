//! `artist` pages. Users come from `/users/{id}` with `toptracks`, sets and
//! `relatedartists`; label artists (`a.{slug}`) are matched to the account
//! that carries their name when one exists. Empty sections fall back to
//! playlists and to the artists behind related tracks.

use crate::client::ScHttpClient;
use crate::discovery::{optional, target};
use crate::meta::{slug, track_credits};
use crate::model::{ScCollectionResp, ScPlaylist, ScTrack, ScUser};
use crate::wire::{
    label_artist_wire, playlist_scope, playlist_to_wire, track_scope, track_to_wire, user_to_wire,
};
use serde_json::{Map, Value, json};
use timbre_provider_sdk::PluginError;

const MAX_SIMILAR: usize = 10;

struct Sections {
    top: Vec<ScTrack>,
    sets: Vec<ScPlaylist>,
    similar: Vec<Value>,
}

fn first_non_empty<T>(
    client: &ScHttpClient,
    paths: &[String],
    token: Option<&str>,
) -> Result<Vec<T>, PluginError>
where
    T: serde::de::DeserializeOwned,
{
    for path in paths {
        let found: Vec<T> = optional(client, path, token)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// Artists credited on tracks related to `seed`, minus `skip`.
fn similar_from_related(
    client: &ScHttpClient,
    seed: Option<u64>,
    skip: &str,
    token: Option<&str>,
) -> Result<Vec<Value>, PluginError> {
    let Some(seed) = seed else {
        return Ok(Vec::new());
    };
    let related: Vec<ScTrack> = optional(client, &format!("/tracks/{seed}/related"), token)?;
    let mut out: Vec<Value> = Vec::new();
    for t in &related {
        let Some(credit) = track_credits(t).into_iter().next() else {
            continue;
        };
        let id = credit.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = credit
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let item = match (id.strip_prefix("soundcloud~a."), &t.user) {
            (Some(label), _) => label_artist_wire(label, name),
            (None, Some(u)) => user_to_wire(u, client.art_base()),
            _ => continue,
        };
        let new_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
        if new_id != skip
            && out
                .iter()
                .all(|o| o.get("id").and_then(Value::as_str) != Some(new_id))
        {
            out.push(item);
        }
        if out.len() == MAX_SIMILAR {
            break;
        }
    }
    Ok(out)
}

fn user_sections(
    client: &ScHttpClient,
    id: u64,
    token: Option<&str>,
) -> Result<Sections, PluginError> {
    let top: Vec<ScTrack> = first_non_empty(
        client,
        &[
            format!("/users/{id}/toptracks"),
            format!("/users/{id}/tracks"),
        ],
        token,
    )?;
    let sets: Vec<ScPlaylist> = first_non_empty(
        client,
        &[
            format!("/users/{id}/albums"),
            format!("/users/{id}/playlists_without_albums"),
            format!("/users/{id}/playlists"),
        ],
        token,
    )?;
    let related: Vec<ScUser> = optional(client, &format!("/users/{id}/relatedartists"), token)?;
    let similar = if related.is_empty() {
        let skip = format!("soundcloud~u.{id}");
        similar_from_related(client, top.first().map(|t| t.id), &skip, token)?
    } else {
        related
            .iter()
            .map(|u| user_to_wire(u, client.art_base()))
            .collect()
    };
    Ok(Sections { top, sets, similar })
}

fn page(client: &ScHttpClient, artist: &Value, s: &Sections, lead: &[&ScTrack]) -> Value {
    let art = client.art_base();
    let mut tracks: Vec<Value> = Vec::new();
    for t in lead.iter().copied().chain(s.top.iter()) {
        let w = track_to_wire(t, art, track_scope(t));
        if tracks.iter().all(|x| x.get("id") != w.get("id")) {
            tracks.push(w);
        }
    }
    json!({
        "artist": artist,
        "top_tracks": tracks,
        "albums": s.sets.iter().map(|p| playlist_to_wire(p, art, playlist_scope(p))).collect::<Vec<_>>(),
        "similar": s.similar,
    })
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
    let sections = user_sections(client, id, token)?;
    Ok(page(
        client,
        &user_to_wire(&user, client.art_base()),
        &sections,
        &[],
    ))
}

/// The account whose name is the label credit: exact slug match, the most
/// followed one first.
fn matching_account(
    client: &ScHttpClient,
    label: &str,
    name: &str,
    token: Option<&str>,
) -> Result<Option<ScUser>, PluginError> {
    let found: ScCollectionResp<ScUser> =
        client.get_api_json("/search/users", &[("q", name), ("limit", "10")], token)?;
    Ok(found
        .collection
        .into_iter()
        .filter(|u| slug(&u.username) == label)
        .max_by_key(|u| u.followers_count.unwrap_or(0)))
}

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
    let credited: Vec<&ScTrack> = found
        .collection
        .iter()
        .filter(|t| {
            track_credits(t)
                .first()
                .and_then(|c| c.get("id").and_then(Value::as_str))
                == Some(format!("soundcloud~a.{label}").as_str())
        })
        .collect();
    let name = credited
        .first()
        .and_then(|t| track_credits(t).into_iter().next())
        .and_then(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| query.clone());
    let account = matching_account(client, label, &name, token)?;
    if credited.is_empty() && account.is_none() {
        return Err(PluginError::not_found(format!(
            "no tracks credit `{label}`"
        )));
    }
    let skip = format!("soundcloud~a.{label}");
    let (artist, sections) = if let Some(u) = account {
        let mut sections = user_sections(client, u.id, token)?;
        sections
            .similar
            .retain(|s| s.get("id").and_then(Value::as_str) != Some(&skip));
        (
            with_profile(
                label_artist_wire(label, &name),
                &user_to_wire(&u, client.art_base()),
            ),
            sections,
        )
    } else {
        let sets: ScCollectionResp<ScPlaylist> =
            client.get_api_json("/search/albums", &[("q", &name), ("limit", "20")], token)?;
        let sets = sets
            .collection
            .into_iter()
            .filter(|p| {
                p.user.as_ref().is_some_and(|u| slug(&u.username) == label)
                    || slug(&p.title).starts_with(label)
            })
            .collect();
        let similar = similar_from_related(client, credited.first().map(|t| t.id), &skip, token)?;
        (
            label_artist_wire(label, &name),
            Sections {
                top: Vec::new(),
                sets,
                similar,
            },
        )
    };
    Ok(page(client, &artist, &sections, &credited))
}

/// Profile fields of the matched account on the label artist item.
fn with_profile(mut artist: Value, profile: &Value) -> Value {
    let keys = [
        "art_key",
        "art_url",
        "description",
        "permalink_url",
        "like_count",
    ];
    let extra: Map<String, Value> = keys
        .iter()
        .filter_map(|k| profile.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect();
    if let Some(m) = artist.as_object_mut() {
        m.extend(extra);
    }
    artist
}
