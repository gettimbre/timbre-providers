//! `SoundCloud` system-playlist stations (`track-stations:{id}`,
//! `artist-stations:{id}`, and personalized mixes from `/mixed-selections`),
//! continuing from `/tracks/{last}/related` once the station playlist ends.

use crate::client::ScHttpClient;
use crate::discovery::set_tracks;
use crate::mixes::{first_station_native, safe_slug, safe_urn_id, urn_from_station_native};
use crate::model::{ScCollectionResp, ScPlaylist, ScTrack, parse_track_key, strip_provider_prefix};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::requested_station;

const BATCH_SIZE: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Mode {
    Playlist { slug: String, id: String },
    Related { seed_track: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    mode: Mode,
    offset: usize,
    last_track: Option<u64>,
}

impl Session {
    fn encode(&self) -> String {
        let last = self
            .last_track
            .map_or_else(String::new, |id| id.to_string());
        match &self.mode {
            Mode::Playlist { slug, id } => {
                format!("sc|p|{slug}.{id}|{}|{last}", self.offset)
            }
            Mode::Related { seed_track } => {
                format!("sc|r|{seed_track}|{}|{last}", self.offset)
            }
        }
    }

    fn decode(raw: &str) -> Result<Self, PluginError> {
        let bad = || PluginError::invalid_request("invalid station session");
        let parts: Vec<&str> = raw.split('|').collect();
        let (mode_code, key, off_raw, last_raw) = match parts.as_slice() {
            ["sc", m, k, off, last] => (*m, *k, *off, *last),
            _ => return Err(bad()),
        };
        let mode = match mode_code {
            "p" => {
                let (slug, id) = key.split_once('.').ok_or_else(bad)?;
                if !safe_slug(slug) || !safe_urn_id(id) {
                    return Err(bad());
                }
                Mode::Playlist {
                    slug: slug.to_owned(),
                    id: id.to_owned(),
                }
            }
            "r" => Mode::Related {
                seed_track: key.parse::<u64>().map_err(|_| bad())?,
            },
            _ => return Err(bad()),
        };
        let offset = off_raw.parse::<usize>().map_err(|_| bad())?;
        let last_track = if last_raw.is_empty() {
            None
        } else {
            Some(last_raw.parse::<u64>().map_err(|_| bad())?)
        };
        Ok(Self {
            mode,
            offset,
            last_track,
        })
    }
}

fn parse_start_mode(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Mode, PluginError> {
    if let Some(native) = requested_station(params) {
        let urn = urn_from_station_native(native)
            .ok_or_else(|| PluginError::invalid_request(format!("invalid station `{native}`")))?;
        let rest = urn
            .strip_prefix("soundcloud:system-playlists:")
            .ok_or_else(|| PluginError::invalid_request("invalid station"))?;
        let (slug, id) = rest
            .split_once(':')
            .ok_or_else(|| PluginError::invalid_request("invalid station"))?;
        return Ok(Mode::Playlist {
            slug: slug.to_owned(),
            id: id.to_owned(),
        });
    }
    let Some(seed) = params.get("seed").filter(|v| !v.is_null()) else {
        let Some(tok) = token else {
            return Err(PluginError::invalid_request(
                "pass a track/artist seed or link an account for personal stations",
            ));
        };
        let native = first_station_native(client, tok)?.ok_or_else(|| {
            PluginError::invalid_request("no personal station available; pass a seed or station")
        })?;
        let urn = urn_from_station_native(&native)
            .ok_or_else(|| PluginError::invalid_request("invalid station"))?;
        let rest = urn
            .strip_prefix("soundcloud:system-playlists:")
            .ok_or_else(|| PluginError::invalid_request("invalid station"))?;
        let (slug, id) = rest
            .split_once(':')
            .ok_or_else(|| PluginError::invalid_request("invalid station"))?;
        return Ok(Mode::Playlist {
            slug: slug.to_owned(),
            id: id.to_owned(),
        });
    };
    let raw = seed
        .get("native")
        .or_else(|| seed.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing seed id"))?;
    let trimmed = strip_provider_prefix(raw.trim());
    if let Some(tk) = parse_track_key(trimmed) {
        return Ok(Mode::Playlist {
            slug: "track-stations".to_owned(),
            id: tk.id.to_string(),
        });
    }
    if let Some(artist_id) = trimmed
        .strip_prefix("ar.")
        .or_else(|| trimmed.strip_prefix("u."))
        && artist_id.bytes().all(|b| b.is_ascii_digit())
        && !artist_id.is_empty()
    {
        return Ok(Mode::Playlist {
            slug: "artist-stations".to_owned(),
            id: artist_id.to_owned(),
        });
    }
    Err(PluginError::invalid_request(format!(
        "invalid seed `{raw}`"
    )))
}

fn fetch_related_batch(
    client: &ScHttpClient,
    seed_track: u64,
    offset: usize,
    token: Option<&str>,
) -> Result<(Session, Vec<Value>), PluginError> {
    let off_s = offset.to_string();
    let lim_s = BATCH_SIZE.to_string();
    let resp: ScCollectionResp<ScTrack> = client.get_api_json(
        &format!("/tracks/{seed_track}/related"),
        &[("offset", &off_s), ("limit", &lim_s)],
        token,
    )?;
    let last_track = resp.collection.last().map(|t| t.id).or(Some(seed_track));
    let next_offset = offset.saturating_add(resp.collection.len());
    let items = set_tracks(client, &resp.collection, token, false)?;
    let session = Session {
        mode: Mode::Related { seed_track },
        offset: next_offset,
        last_track,
    };
    Ok((session, items))
}

fn fetch_playlist_batch(
    client: &ScHttpClient,
    slug: &str,
    id: &str,
    offset: usize,
    last_track: Option<u64>,
    token: Option<&str>,
) -> Result<(Session, Vec<Value>), PluginError> {
    let path = format!("/playlists/soundcloud:system-playlists:{slug}:{id}");
    let pl: ScPlaylist = client.get_api_json(&path, &[], token)?;
    let is_private = pl.is_private();
    let page: Vec<ScTrack> = pl
        .tracks
        .into_iter()
        .skip(offset)
        .take(BATCH_SIZE)
        .collect();
    if page.is_empty()
        && let Some(seed_track) = last_track
    {
        return fetch_related_batch(client, seed_track, 0, token);
    }
    let next_last = page.last().map(|t| t.id).or(last_track);
    let next_offset = offset.saturating_add(page.len());
    let items = set_tracks(client, &page, token, is_private)?;
    let session = Session {
        mode: Mode::Playlist {
            slug: slug.to_owned(),
            id: id.to_owned(),
        },
        offset: next_offset,
        last_track: next_last,
    };
    Ok((session, items))
}

pub(crate) fn station(
    client: &ScHttpClient,
    params: &Value,
    token: Option<&str>,
) -> Result<Value, PluginError> {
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
            let mode = parse_start_mode(client, params, token)?;
            let (session, items) = match mode {
                Mode::Playlist { slug, id } => {
                    fetch_playlist_batch(client, &slug, &id, 0, None, token)?
                }
                Mode::Related { seed_track } => fetch_related_batch(client, seed_track, 0, token)?,
            };
            Ok(json!({ "session": session.encode(), "items": items }))
        }
        "next" => {
            let current = decode()?;
            let (session, items) = match current.mode {
                Mode::Playlist { slug, id } => fetch_playlist_batch(
                    client,
                    &slug,
                    &id,
                    current.offset,
                    current.last_track,
                    token,
                )?,
                Mode::Related { seed_track } => {
                    fetch_related_batch(client, seed_track, current.offset, token)?
                }
            };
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
            mode: Mode::Playlist {
                slug: "track-stations".into(),
                id: "101".into(),
            },
            offset: 20,
            last_track: Some(103),
        };
        assert_eq!(Session::decode(&s.encode()).ok(), Some(s));
        for bad in [
            "sc|x|track-stations.101|0|",
            "sc|p|../bad.1|0|",
            "sc|r|notnum|0|",
            "sc|p|track-stations.1|abc|",
        ] {
            assert!(Session::decode(bad).is_err(), "{bad}");
        }
    }
}
