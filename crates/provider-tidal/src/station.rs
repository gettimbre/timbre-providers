//! TIDAL track and artist radio stations (`/tracks/{id}/radio`,
//! `/artists/{id}/radio`) with the numeric offset carried inside `session`.

use crate::api::{Api, raw_items};
use crate::meta::{self, PUBLIC};
use crate::model::{Native, id_of, target};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

const RADIO_LIMIT: u64 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeedKind {
    Track,
    Artist,
}

impl SeedKind {
    fn code(self) -> &'static str {
        match self {
            Self::Track => "t",
            Self::Artist => "a",
        }
    }

    fn from_code(raw: &str) -> Option<Self> {
        match raw {
            "t" => Some(Self::Track),
            "a" => Some(Self::Artist),
            _ => None,
        }
    }

    fn path(self, id: &str) -> String {
        match self {
            Self::Track => format!("/tracks/{id}/radio"),
            Self::Artist => format!("/artists/{id}/radio"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    kind: SeedKind,
    id: String,
    offset: u64,
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

impl Session {
    fn encode(&self) -> String {
        format!("tidal|{}|{}|{}", self.kind.code(), self.id, self.offset)
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (kind_raw, id, off_raw) = match parts.as_slice() {
            ["tidal", k, id, off] => (*k, *id, *off),
            _ => return Err(bad()),
        };
        let kind = SeedKind::from_code(kind_raw).ok_or_else(bad)?;
        if !digits(id) {
            return Err(bad());
        }
        let offset = off_raw.parse::<u64>().map_err(|_| bad())?;
        Ok(Self {
            kind,
            id: id.to_owned(),
            offset,
        })
    }
}

fn parse_seed(api: &Api<'_>, params: &Value) -> Result<(SeedKind, String), PluginError> {
    if let Some(native) = requested_station(params) {
        if let Some(id) = native.strip_prefix("st.track.")
            && digits(id)
        {
            return Ok((SeedKind::Track, id.to_owned()));
        }
        if let Some(id) = native.strip_prefix("st.artist.")
            && digits(id)
        {
            return Ok((SeedKind::Artist, id.to_owned()));
        }
        return Err(PluginError::invalid_request(format!(
            "invalid station `{native}`"
        )));
    }
    if params.get("seed").is_none_or(Value::is_null) {
        let uid = api.user_id()?;
        let block = api.page(&format!("/users/{uid}/favorites/tracks"), 0, 1, &[])?;
        let first_id = raw_items(&block)
            .first()
            .and_then(id_of)
            .filter(|id| digits(id))
            .ok_or_else(|| {
                PluginError::invalid_request("no favorite track available to seed a station")
            })?;
        return Ok((SeedKind::Track, first_id));
    }
    match target(params, Some("seed"))? {
        Native::Track(id) => Ok((SeedKind::Track, id)),
        Native::Artist(id) => Ok((SeedKind::Artist, id)),
        _ => Err(PluginError::invalid_request(
            "TIDAL stations support track or artist seeds",
        )),
    }
}

fn fetch_batch(
    api: &Api<'_>,
    kind: SeedKind,
    id: &str,
    offset: u64,
) -> Result<(Session, Vec<Value>), PluginError> {
    let block = api.page(&kind.path(id), offset, RADIO_LIMIT, &[])?;
    let raw = raw_items(&block);
    let next_offset = offset.saturating_add(u64::try_from(raw.len()).unwrap_or(0));
    let items: Vec<Value> = raw
        .iter()
        .filter_map(|t| meta::track(t, None, PUBLIC, &api.art))
        .collect();
    let session = Session {
        kind,
        id: id.to_owned(),
        offset: next_offset,
    };
    Ok((session, items))
}

pub(crate) fn station(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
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
            let (kind, id) = parse_seed(api, params)?;
            let (session, items) = fetch_batch(api, kind, &id, 0)?;
            Ok(json!({ "session": session.encode(), "items": items }))
        }
        "next" => {
            let current = decode()?;
            let (session, items) = fetch_batch(api, current.kind, &current.id, current.offset)?;
            Ok(json!({ "session": session.encode(), "items": items }))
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
            kind: SeedKind::Track,
            id: "2001".into(),
            offset: 20,
        };
        assert_eq!(Session::decode(&s.encode()).ok(), Some(s));
        for bad in ["tidal|x|2001|0", "tidal|t|../1|0", "tidal|t|2001|abc"] {
            assert!(Session::decode(bad).is_err(), "{bad}");
        }
    }
}
