//! Personal mixes feed for Yandex Music: My Wave first, then generated
//! playlists from `/landing3?blocks=personalplaylists` and dashboard stations
//! from `/rotor/stations/dashboard`.

use crate::client::YmHttpClient;
use crate::model::{Native, YmPlaylist, extract_art_key, null_to_default, resolve_art_url};
use crate::station::{MY_WAVE, station_native, station_of_native};
use crate::wire::{PRIVATE, playlist_to_wire};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_MIXES: usize = 100;

#[derive(Default, Deserialize)]
struct LandingResponse {
    #[serde(default, deserialize_with = "null_to_default")]
    blocks: Vec<LandingBlock>,
}

#[derive(Deserialize)]
struct LandingBlock {
    #[serde(default, deserialize_with = "null_to_default")]
    entities: Vec<LandingEntity>,
}

#[derive(Deserialize)]
struct LandingEntity {
    #[serde(default)]
    data: Value,
}

#[derive(Default, Deserialize)]
struct DashboardResponse {
    #[serde(default, deserialize_with = "null_to_default")]
    stations: Vec<DashboardEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DashboardEntry {
    #[serde(default)]
    station: Option<DashboardStation>,
    #[serde(default)]
    rup_title: Option<String>,
    #[serde(default)]
    rup_description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DashboardStation {
    #[serde(default)]
    id: Option<StationId>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    icon: Option<StationIcon>,
    #[serde(default)]
    full_image_url: Option<String>,
}

#[derive(Deserialize)]
struct StationId {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    tag: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StationIcon {
    #[serde(default)]
    image_url: Option<String>,
}

fn is_valid_native(raw: &str) -> bool {
    (1..=128).contains(&raw.len())
        && !matches!(raw, "." | "..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn optional<T: DeserializeOwned + Default>(
    client: &YmHttpClient,
    path: &str,
    query: &[(&str, String)],
    token: &str,
) -> Result<T, PluginError> {
    match client.get_json(path, query, Some(token)) {
        Ok(v) => Ok(v),
        // The account has no such shelf. After any other error the feed would
        // be incomplete, and an `ok` feed replaces the client's stored one.
        Err(e) if matches!(e.status, 403 | 404) => Ok(T::default()),
        Err(e) => Err(e),
    }
}

fn station_item(
    native: &str,
    title: &str,
    description: Option<&str>,
    art_urls: &[Option<&str>],
    art_base: &str,
) -> Value {
    let mut item = json!({
        "native": native,
        "kind": "playlist",
        "title": title,
        "scope": PRIVATE,
    });
    if let Some(map) = item.as_object_mut() {
        if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
            map.insert("description".into(), json!(desc));
        }
        if let Some(key) = art_urls.iter().flatten().find_map(|u| extract_art_key(u)) {
            if let Some(url) = resolve_art_url(art_base, &key) {
                map.insert("art_url".into(), json!(url));
            }
            map.insert("art_key".into(), json!(key));
        }
    }
    item
}

fn push_generated_playlists(
    out: &mut Vec<Mix>,
    seen: &mut HashSet<String>,
    landing: LandingResponse,
    art_base: &str,
) {
    for block in landing.blocks {
        for entity in block.entities {
            if out.len() >= MAX_MIXES {
                return;
            }
            if entity.data.get("ready").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let pl_val = entity
                .data
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&entity.data);
            let Ok(pl) = serde_json::from_value::<YmPlaylist>(pl_val.clone()) else {
                continue;
            };
            let Some(mut wire) = playlist_to_wire(&pl, art_base, PRIVATE) else {
                continue;
            };
            let Some(native) = wire
                .get("native")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if !is_valid_native(&native)
                || !matches!(Native::parse(&native), Some(Native::Playlist { .. }))
            {
                continue;
            }
            if !seen.insert(native) {
                continue;
            }
            if let Some(map) = wire.as_object_mut() {
                map.insert("scope".into(), json!(PRIVATE));
            }
            out.push(Mix::Playlist(wire));
        }
    }
}

fn push_dashboard_stations(
    out: &mut Vec<Mix>,
    seen: &mut HashSet<String>,
    dashboard: DashboardResponse,
    art_base: &str,
) {
    for entry in dashboard.stations {
        if out.len() >= MAX_MIXES {
            return;
        }
        let Some(st) = entry.station else { continue };
        let Some(id) = st.id else { continue };
        let (Some(kind), Some(tag)) = (
            id.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            id.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        let raw_station = format!("{kind}:{tag}");
        let native = station_native(&raw_station);
        if !is_valid_native(&native) || station_of_native(&native).is_none() {
            continue;
        }
        if !seen.insert(native.clone()) {
            continue;
        }
        let Some(title) = entry
            .rup_title
            .or(st.name)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let icon_url = st.icon.as_ref().and_then(|i| i.image_url.as_deref());
        let item = station_item(
            &native,
            &title,
            entry.rup_description.as_deref(),
            &[st.full_image_url.as_deref(), icon_url],
            art_base,
        );
        out.push(Mix::Station(item));
    }
}

pub(crate) fn mixes(client: &YmHttpClient, token: Option<&str>) -> Result<Value, PluginError> {
    let Some(token) = token else {
        return Ok(mixes_response(&[]));
    };
    let art_base = client.art_base();
    let wave_native = station_native(MY_WAVE);
    let mut seen = HashSet::new();
    seen.insert(wave_native.clone());
    let mut out = vec![Mix::Station(station_item(
        &wave_native,
        "My Wave",
        None,
        &[],
        art_base,
    ))];

    let landing: LandingResponse = optional(
        client,
        "/landing3",
        &[("blocks", "personalplaylists".to_owned())],
        token,
    )?;
    push_generated_playlists(&mut out, &mut seen, landing, art_base);

    let dashboard: DashboardResponse = optional(client, "/rotor/stations/dashboard", &[], token)?;
    push_dashboard_stations(&mut out, &mut seen, dashboard, art_base);

    Ok(mixes_response(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_and_dashboard_parse_leniently_and_keep_wave_first() -> Result<(), serde_json::Error>
    {
        let landing: LandingResponse = serde_json::from_str(
            r#"{
                "blocks": [{
                    "entities": [
                        { "data": { "ready": true, "data": { "kind": 9001, "title": "Playlist of the Day", "owner": { "uid": 503 } } } },
                        { "data": { "ready": false, "data": { "kind": 9002, "title": "Not ready", "owner": { "uid": 503 } } } },
                        { "data": { "kind": 9003, "title": "Deja Vu", "owner": { "uid": 503 } } },
                        { "data": null }
                    ]
                }]
            }"#,
        )?;
        let dashboard: DashboardResponse = serde_json::from_str(
            r#"{
                "stations": [
                    { "station": { "id": { "type": "user", "tag": "onyourwave" }, "name": "Dup Wave" } },
                    { "station": { "id": { "type": "mood", "tag": "calm" }, "name": "Calm" }, "rupDescription": "Quiet tracks" },
                    { "station": { "id": { "type": "bad/type", "tag": "x" }, "name": "Bad" } }
                ]
            }"#,
        )?;
        let mut seen = HashSet::new();
        seen.insert("st.user.onyourwave".to_owned());
        let mut out = vec![Mix::Station(station_item(
            "st.user.onyourwave",
            "My Wave",
            None,
            &[],
            "https://avatars.yandex.net",
        ))];
        push_generated_playlists(&mut out, &mut seen, landing, "https://avatars.yandex.net");
        push_dashboard_stations(&mut out, &mut seen, dashboard, "https://avatars.yandex.net");
        let v = mixes_response(&out);
        let natives: Vec<&str> = v
            .get("mixes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.pointer("/item/native").and_then(Value::as_str))
            .collect();
        assert_eq!(
            natives,
            [
                "st.user.onyourwave",
                "pl.503.9001",
                "pl.503.9003",
                "st.mood.calm"
            ]
        );
        Ok(())
    }
}
