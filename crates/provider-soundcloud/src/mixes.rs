//! Personalized mixes from `/mixed-selections`, keeping `SoundCloud` system
//! playlists (`soundcloud:system-playlists:{slug}:{id}`) encoded without `:`
//! as `st.{slug}.{id}` so `station` can start them by id.

use crate::client::ScHttpClient;
use crate::model::{extract_art_key, resolve_art_url};
use crate::wire::PRIVATE;
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_MIXES: usize = 100;
const URN_PREFIX: &str = "soundcloud:system-playlists:";

pub(crate) fn safe_slug(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn safe_urn_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn station_native_from_urn(urn: &str) -> Option<String> {
    let rest = urn.strip_prefix(URN_PREFIX)?;
    let (slug, id) = rest.split_once(':')?;
    if !safe_slug(slug) || !safe_urn_id(id) {
        return None;
    }
    let native = format!("st.{slug}.{id}");
    (native.len() <= 128).then_some(native)
}

pub(crate) fn urn_from_station_native(native: &str) -> Option<String> {
    let rest = native.strip_prefix("st.")?;
    let (slug, id) = rest.split_once('.')?;
    (safe_slug(slug) && safe_urn_id(id)).then(|| format!("{URN_PREFIX}{slug}:{id}"))
}

fn entry_from_item(item: &Value, art_base: &str) -> Option<(String, Mix)> {
    let urn = item.get("urn").and_then(Value::as_str)?;
    let native = station_native_from_urn(urn)?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mut wire = json!({
        "id": format!("soundcloud~{native}"),
        "native": native,
        "kind": "playlist",
        "title": title,
        "scope": PRIVATE,
    });
    if let Some(map) = wire.as_object_mut() {
        if let Some(desc) = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            map.insert("description".into(), json!(desc));
        }
        if let Some(art) = item
            .get("artwork_url")
            .or_else(|| item.get("calculated_artwork_url"))
            .and_then(Value::as_str)
            .and_then(extract_art_key)
        {
            if let Some(url) = resolve_art_url(art_base, &art) {
                map.insert("art_url".into(), json!(url));
            }
            map.insert("art_key".into(), json!(art));
        }
    }
    Some((native, Mix::Station(wire)))
}

fn parse_mixed_selections(resp: &Value, art_base: &str) -> (Vec<Mix>, Option<String>) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut first_native = None;
    let shelves = resp
        .get("collection")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for shelf in shelves {
        let items = shelf
            .pointer("/items/collection")
            .or_else(|| shelf.get("items"))
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for item in items {
            if out.len() >= MAX_MIXES {
                return (out, first_native);
            }
            if let Some((native, mix)) = entry_from_item(item, art_base)
                && seen.insert(native.clone())
            {
                first_native.get_or_insert(native);
                out.push(mix);
            }
        }
    }
    (out, first_native)
}

pub(crate) fn first_station_native(
    client: &ScHttpClient,
    token: &str,
) -> Result<Option<String>, PluginError> {
    let resp: Value = client.get_api_json("/mixed-selections", &[("limit", "25")], Some(token))?;
    let (_, first) = parse_mixed_selections(&resp, client.art_base());
    Ok(first)
}

pub(crate) fn mixes(client: &ScHttpClient, token: Option<&str>) -> Result<Value, PluginError> {
    let Some(token) = token else {
        return Ok(mixes_response(&[]));
    };
    let resp: Value = client.get_api_json("/mixed-selections", &[("limit", "25")], Some(token))?;
    let (items, _) = parse_mixed_selections(&resp, client.art_base());
    Ok(mixes_response(&items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_system_playlist_urns() {
        let urn = "soundcloud:system-playlists:track-stations:101";
        let native = station_native_from_urn(urn);
        assert_eq!(native.as_deref(), Some("st.track-stations.101"));
        assert_eq!(
            urn_from_station_native("st.track-stations.101").as_deref(),
            Some(urn)
        );
        assert_eq!(station_native_from_urn("soundcloud:playlists:101"), None);
        assert_eq!(urn_from_station_native("st.bad/../x"), None);
    }
}
