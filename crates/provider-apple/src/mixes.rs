//! Personal recommendations feed from `/v1/me/recommendations`:
//! generated mixes (Favorites, Chill, New Music, Get Up) as `playlist` and
//! personal/discovery stations as `station`.

use crate::catalog::Api;
use crate::meta::{self, PRIVATE};
use crate::model::{Native, PROVIDER_ID, art_key_from_value, art_url, id_of, text};
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_MIXES: usize = 100;

fn is_valid_native(raw: &str) -> bool {
    (1..=128).contains(&raw.len())
        && !matches!(raw, "." | "..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(crate) fn safe_station_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && !id.contains("..")
        && !id.starts_with('.')
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn station_mix(raw: &Value, art_base: Option<&str>) -> Option<(String, Mix)> {
    let id = id_of(raw)?;
    if !safe_station_id(&id) {
        return None;
    }
    let native = format!("st.{id}");
    if !is_valid_native(&native) {
        return None;
    }
    let attrs = raw.get("attributes").unwrap_or(&Value::Null);
    let title = text(attrs, "/name")?;
    let mut item = json!({
        "id": format!("{PROVIDER_ID}~{native}"),
        "native": native,
        "kind": "playlist",
        "title": title,
        "scope": PRIVATE,
    });
    if let Some(map) = item.as_object_mut() {
        if let Some(desc) = text(attrs, "/editorialNotes/short")
            .or_else(|| text(attrs, "/shortDescription"))
            .or_else(|| text(attrs, "/editorialNotes/standard"))
        {
            map.insert("description".into(), json!(meta::strip_html(desc)));
        }
        if let Some(artwork) = attrs.get("artwork")
            && let Some(key) = art_key_from_value(artwork, art_base)
        {
            if let Some(url) = art_url(art_base, &key) {
                map.insert("art_url".into(), json!(url));
            }
            map.insert("art_key".into(), json!(key));
        }
    }
    Some((id, Mix::Station(item)))
}

fn parse_recommendations(
    resp: &Value,
    storefront: &str,
    art_base: Option<&str>,
) -> (Vec<Mix>, Option<String>) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut first_station_id = None;
    let groups = resp
        .get("data")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for group in groups {
        let items = group
            .pointer("/relationships/contents/data")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for raw in items {
            if out.len() >= MAX_MIXES {
                return (out, first_station_id);
            }
            match text(raw, "/type") {
                Some("stations") => {
                    if let Some((st_id, mix)) = station_mix(raw, art_base) {
                        let native = format!("st.{st_id}");
                        if seen.insert(native) {
                            first_station_id.get_or_insert(st_id);
                            out.push(mix);
                        }
                    }
                }
                Some("playlists") => {
                    let Some(wire) = meta::playlist(raw, PRIVATE, storefront, art_base) else {
                        continue;
                    };
                    let Some(native) = wire
                        .get("native")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                    else {
                        continue;
                    };
                    if !is_valid_native(&native) || Native::parse(&native).is_none() {
                        continue;
                    }
                    if seen.insert(native) {
                        out.push(Mix::Playlist(wire));
                    }
                }
                _ => {}
            }
        }
    }
    (out, first_station_id)
}

pub(crate) fn first_station_id(api: &Api<'_>) -> Result<Option<String>, PluginError> {
    if api.user_token.is_none() {
        return Ok(None);
    }
    let resp = api.me_get(
        "/recommendations",
        &[("limit", "25".to_owned())],
        "load recommendations",
    )?;
    let (_, first) = parse_recommendations(&resp, api.storefront(), api.art_base());
    Ok(first)
}

pub(crate) fn mixes(api: &Api<'_>) -> Result<Value, PluginError> {
    if api.user_token.is_none() {
        return Ok(mixes_response(&[]));
    }
    let resp = api.me_get(
        "/recommendations",
        &[("limit", "25".to_owned())],
        "load recommendations",
    )?;
    let (items, _) = parse_recommendations(&resp, api.storefront(), api.art_base());
    Ok(mixes_response(&items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stations_and_playlists_from_recommendations() {
        let resp = json!({
            "data": [{
                "type": "personal-recommendation",
                "relationships": {
                    "contents": {
                        "data": [
                            { "id": "ra.u-personal1", "type": "stations", "attributes": { "name": "My Station" } },
                            { "id": "pl.pm-fav1", "type": "playlists", "attributes": { "name": "Favorites Mix" } },
                            { "id": "12345", "type": "albums", "attributes": { "name": "Skip Album" } }
                        ]
                    }
                }
            }]
        });
        let (items, first) = parse_recommendations(&resp, "us", None);
        assert_eq!(first.as_deref(), Some("ra.u-personal1"));
        assert_eq!(items.len(), 2);
    }
}
