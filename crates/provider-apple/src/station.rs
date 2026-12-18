//! Apple Music stations: personal/discovery stations by id, song/artist
//! seeded stations via `/v1/catalog/{sf}/{songs,artists}/{id}/station`, and
//! next batches from `POST /v1/me/stations/next-tracks/{id}`. Tracks carry
//! ISRC and duration so Smart Source Resolver can play them while `locate`
//! keeps answering `unavailable.drm`.

use crate::catalog::Api;
use crate::meta::{self, PRIVATE};
use crate::mixes::{first_station_id, safe_station_id};
use crate::model::{Native, id_of, target};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    station_id: String,
    page: u32,
}

impl Session {
    fn encode(&self) -> String {
        format!("apple|{}|{}", self.station_id, self.page)
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (station_id, page_raw) = match parts.as_slice() {
            ["apple", st, page] => (*st, *page),
            _ => return Err(bad()),
        };
        if !safe_station_id(station_id) {
            return Err(bad());
        }
        let page = page_raw.parse::<u32>().map_err(|_| bad())?;
        Ok(Self {
            station_id: station_id.to_owned(),
            page,
        })
    }
}

fn resolve_station_id(api: &Api<'_>, params: &Value) -> Result<String, PluginError> {
    if let Some(native) = requested_station(params) {
        let Some(id) = native.strip_prefix("st.") else {
            return Err(PluginError::invalid_request(format!(
                "invalid station `{native}`"
            )));
        };
        if !safe_station_id(id) {
            return Err(PluginError::invalid_request(format!(
                "invalid station `{native}`"
            )));
        }
        return Ok(id.to_owned());
    }
    if params.get("seed").is_none_or(Value::is_null) {
        return first_station_id(api)?.ok_or_else(|| {
            PluginError::invalid_request("no personal station available; pass a seed or station")
        });
    }
    let resp = match target(params, Some("seed"))? {
        Native::Track(id) => api.catalog_get_with_user(&format!("/songs/{id}/station"), &[])?,
        Native::Artist(id) => api.catalog_get_with_user(&format!("/artists/{id}/station"), &[])?,
        _ => {
            return Err(PluginError::invalid_request(
                "Apple Music stations support track or artist seeds",
            ));
        }
    };
    let station_id = resp
        .pointer("/data/0")
        .and_then(id_of)
        .filter(|id| safe_station_id(id))
        .ok_or_else(|| PluginError::not_found("Apple Music returned no station for this seed"))?;
    Ok(station_id)
}

fn next_tracks(api: &Api<'_>, station_id: &str) -> Result<Vec<Value>, PluginError> {
    let resp = api.me_post(
        &format!("/stations/next-tracks/{station_id}"),
        &[("limit", "25".to_owned())],
        &json!({}),
        "play Apple Music stations",
    )?;
    let sf = api.storefront();
    let art = api.art_base();
    let items = resp
        .get("data")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|raw| meta::track(raw, None, PRIVATE, sf, art))
        .collect();
    Ok(items)
}

pub(crate) fn station(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    api.require_user_token("play Apple Music stations")?;
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    let decode = || {
        params
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_request("missing session"))
            .and_then(Session::decode)
    };
    match action {
        "start" => {
            let station_id = resolve_station_id(api, params)?;
            let items = next_tracks(api, &station_id)?;
            let session = Session {
                station_id,
                page: 1,
            };
            Ok(json!({ "session": session.encode(), "items": items }))
        }
        "next" => {
            let current = decode()?;
            let items = next_tracks(api, &current.station_id)?;
            let next = Session {
                station_id: current.station_id,
                page: current.page.saturating_add(1),
            };
            Ok(json!({ "session": next.encode(), "items": items }))
        }
        "feedback" => {
            let current = decode()?;
            Ok(json!({ "session": current.encode(), "items": [] }))
        }
        other => Err(PluginError::invalid_request(format!(
            "unknown station action `{other}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrips_and_rejects_forged_inputs() {
        let s = Session {
            station_id: "ra.u-personal1".into(),
            page: 2,
        };
        assert_eq!(Session::decode(&s.encode()).ok(), Some(s));
        for bad in ["apple|../bad|1", "apple|ra.1|abc", "other|ra.1|1"] {
            assert!(Session::decode(bad).is_err(), "{bad}");
        }
    }
}
