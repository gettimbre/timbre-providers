//! The `playlists` collection: own lists, liked lists of other users and the
//! personal lists Yandex generates in `/feed`.

use crate::client::YmHttpClient;
use crate::model::YmPlaylist;
use crate::wire::{PRIVATE, likes_collection_wire, playlist_scope, playlist_to_wire};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;

#[derive(Deserialize)]
#[serde(untagged)]
enum LikedPlaylist {
    Wrapped { playlist: YmPlaylist },
    Bare(YmPlaylist),
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Feed {
    #[serde(default)]
    generated_playlists: Vec<Generated>,
}

#[derive(Deserialize)]
struct Generated {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    ready: Option<bool>,
    #[serde(default)]
    data: Option<YmPlaylist>,
}

/// Extra sources must not take the own lists down; an expired token still
/// surfaces as an error.
fn optional<T: DeserializeOwned + Default>(
    client: &YmHttpClient,
    path: &str,
    token: &str,
) -> Result<T, PluginError> {
    match client.get_json(path, &[], Some(token)) {
        Ok(v) => Ok(v),
        Err(e) if e.code.starts_with("auth.") => Err(e),
        Err(_) => Ok(T::default()),
    }
}

pub(crate) fn all_playlists(
    client: &YmHttpClient,
    uid: &str,
    token: &str,
) -> Result<Vec<Value>, PluginError> {
    let own: Vec<YmPlaylist> =
        client.get_json(&format!("/users/{uid}/playlists/list"), &[], Some(token))?;
    let liked: Vec<LikedPlaylist> =
        optional(client, &format!("/users/{uid}/likes/playlists"), token)?;
    let feed: Feed = optional(client, "/feed", token)?;

    let generated = feed
        .generated_playlists
        .into_iter()
        .filter(|g| g.ready != Some(false))
        .filter_map(|g| g.data.map(|pl| (pl, g.kind)));
    let liked = liked.into_iter().map(|l| match l {
        LikedPlaylist::Wrapped { playlist } | LikedPlaylist::Bare(playlist) => playlist,
    });

    let art = client.art_base();
    let mut seen = HashSet::new();
    let mut out = vec![likes_collection_wire(None)];
    let mut push = |pl: &YmPlaylist, scope: &str, generated: Option<String>, liked: bool| {
        let Some(owner) = pl.owner_uid() else { return };
        if !seen.insert((owner.to_owned(), pl.kind.clone())) {
            return;
        }
        let Some(mut v) = playlist_to_wire(pl, art, scope) else {
            return;
        };
        if let Some(m) = v.as_object_mut() {
            if let Some(g) = generated {
                m.insert("generated".into(), json!(g));
            }
            if liked {
                m.insert("provider_liked".into(), json!(true));
            }
        }
        out.push(v);
    };
    for pl in &own {
        push(pl, PRIVATE, None, false);
    }
    for (pl, kind) in generated {
        push(
            &pl,
            PRIVATE,
            Some(kind.unwrap_or_else(|| "generated".into())),
            false,
        );
    }
    for pl in liked {
        push(&pl, playlist_scope(&pl), None, true);
    }
    Ok(out)
}
