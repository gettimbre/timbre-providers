//! Personal mixes feed from `FEmusic_home`: My Supermix as a `station`
//! (`st.<id>`) and My Mix 1-7, Discover, New Release, Archive and Replay
//! mixes as `playlist` (`pl.<id>`).

use crate::catalog::Api;
use crate::model::{Native, PROVIDER_ID, art_url};
use crate::parse::{best_art, continuation, text};
use crate::wire::PRIVATE;
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_MIXES: usize = 100;
const MAX_DEPTH: usize = 96;
/// The "Mixed for you" shelf is not always on the first page of Home.
const HOME_PAGES: usize = 3;

#[derive(Clone)]
pub(crate) struct MixEntry {
    pub(crate) is_station: bool,
    pub(crate) playlist_id: String,
    pub(crate) native: String,
    title: String,
    description: Option<String>,
    art_key: Option<String>,
}

fn is_valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_valid_native(raw: &str) -> bool {
    (1..=128).contains(&raw.len())
        && !matches!(raw, "." | "..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_supermix(title: &str) -> bool {
    title.to_ascii_lowercase().contains("supermix")
}

/// Titles are free text: anybody can publish a playlist named "Discover Mix".
fn is_personal_mix(id: &str) -> bool {
    id.starts_with("RDTMAK")
}

fn extract_playlist_id(r: &Value) -> Option<String> {
    let raw = r
        .pointer("/navigationEndpoint/watchPlaylistEndpoint/playlistId")
        .or_else(|| r.pointer("/navigationEndpoint/watchEndpoint/playlistId"))
        .or_else(|| r.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchPlaylistEndpoint/playlistId"))
        .or_else(|| r.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/playlistId"))
        .or_else(|| r.pointer("/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)?;
    let stripped = raw.strip_prefix("VL").unwrap_or(raw);
    is_valid_id(stripped).then(|| stripped.to_owned())
}

fn extract_entry(r: &Value) -> Option<MixEntry> {
    let id = extract_playlist_id(r)?;
    let title = text(r.get("title")).trim().to_owned();
    if title.is_empty() || !is_personal_mix(&id) {
        return None;
    }
    let is_station = is_supermix(&title);
    let native = if is_station {
        format!("st.{id}")
    } else {
        let candidate = format!("pl.{id}");
        Native::parse(&candidate)?;
        candidate
    };
    if !is_valid_native(&native) {
        return None;
    }
    let subtitle = text(r.get("subtitle")).trim().to_owned();
    let description = (!subtitle.is_empty()).then_some(subtitle);
    let art_key = best_art(r.get("thumbnail").or_else(|| r.get("thumbnailRenderer")));
    Some(MixEntry {
        is_station,
        playlist_id: id,
        native,
        title,
        description,
        art_key,
    })
}

fn walk(v: &Value, depth: usize, out: &mut Vec<MixEntry>) {
    if depth > MAX_DEPTH || out.len() >= MAX_MIXES {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if matches!(
                    k.as_str(),
                    "musicTwoRowItemRenderer" | "musicResponsiveListItemRenderer"
                ) {
                    if let Some(entry) = extract_entry(child) {
                        out.push(entry);
                    }
                } else if !matches!(k.as_str(), "menu" | "header" | "frameworkUpdates") {
                    walk(child, depth + 1, out);
                }
            }
        }
        Value::Array(arr) => {
            for child in arr {
                walk(child, depth + 1, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn home_entries(api: &Api<'_>) -> Result<Vec<MixEntry>, PluginError> {
    if api.session.is_none() {
        return Ok(Vec::new());
    }
    let mut resp = api.browse("FEmusic_home", None)?;
    for _ in 1..HOME_PAGES {
        let entries = parse_home_entries(&resp);
        if !entries.is_empty() {
            return Ok(entries);
        }
        let Some(token) = continuation(&resp) else {
            break;
        };
        resp = api.browse("FEmusic_home", Some(&token))?;
    }
    Ok(parse_home_entries(&resp))
}

fn parse_home_entries(resp: &Value) -> Vec<MixEntry> {
    let mut found = Vec::new();
    walk(resp, 0, &mut found);
    let mut seen = HashSet::new();
    found.retain(|e| seen.insert(e.native.clone()));
    found.sort_by_key(|e| !e.is_station);
    found.truncate(MAX_MIXES);
    found
}

fn to_mix(entry: &MixEntry) -> Mix {
    let mut item = json!({
        "id": format!("{PROVIDER_ID}~{}", entry.native),
        "native": entry.native,
        "kind": "playlist",
        "title": entry.title,
        "scope": PRIVATE,
    });
    if let Some(map) = item.as_object_mut() {
        if let Some(desc) = &entry.description {
            map.insert("description".into(), json!(desc));
        }
        if let Some(key) = &entry.art_key {
            map.insert("art_key".into(), json!(key));
            if let Some(url) = art_url(key) {
                map.insert("art_url".into(), json!(url));
            }
        }
    }
    if entry.is_station {
        Mix::Station(item)
    } else {
        Mix::Playlist(item)
    }
}

pub(crate) fn mixes(api: &Api<'_>) -> Result<Value, PluginError> {
    if api.session.is_none() {
        return Ok(mixes_response(&[]));
    }
    let entries = home_entries(api)?;
    let out: Vec<Mix> = entries.iter().map(to_mix).collect();
    Ok(mixes_response(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supermix_as_station_and_mixes_as_playlists() {
        let resp = json!({
            "contents": {
                "sectionListRenderer": {
                    "contents": [{
                        "musicCarouselShelfRenderer": {
                            "contents": [
                                { "musicTwoRowItemRenderer": {
                                    "title": { "runs": [{ "text": "My Mix 1" }] },
                                    "subtitle": { "runs": [{ "text": "Synth" }] },
                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLRDTMAK5uy_mix1" } }
                                }},
                                { "musicTwoRowItemRenderer": {
                                    "title": { "runs": [{ "text": "My Supermix" }] },
                                    "subtitle": { "runs": [{ "text": "For you" }] },
                                    "navigationEndpoint": { "watchPlaylistEndpoint": { "playlistId": "RDTMAK5uy_super" } }
                                }},
                                { "musicTwoRowItemRenderer": {
                                    "title": { "runs": [{ "text": "Discover Mix 2024" }] },
                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPLsomebody_else" } }
                                }},
                                { "musicTwoRowItemRenderer": {
                                    "title": { "runs": [{ "text": "Random Album" }] },
                                    "navigationEndpoint": { "browseEndpoint": { "browseId": "MPREb_123" } }
                                }}
                            ]
                        }
                    }]
                }
            }
        });
        let entries = parse_home_entries(&resp);
        let summary: Vec<(bool, &str)> = entries
            .iter()
            .map(|e| (e.is_station, e.native.as_str()))
            .collect();
        assert_eq!(
            summary,
            [(true, "st.RDTMAK5uy_super"), (false, "pl.RDTMAK5uy_mix1"),]
        );
    }
}
