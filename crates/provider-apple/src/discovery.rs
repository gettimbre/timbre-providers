//! Discovery operations: `album` (full multi-page tracklist), `artist`
//! (bio, top tracks, discography, similar artists), `related` (seed-track
//! recommendations via artist top songs and similar artists), and `lyrics`
//! (Apple Music TTML syllable-synced, line-synced, and plain lyrics).

use crate::catalog::Api;
use crate::codes;
use crate::meta::{self, PRIVATE, PUBLIC, catalog_id_of};
use crate::model::{Native, id_of, page_args, target, text};
use crate::ttml::{TtmlTiming, parse_ttml};
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;

const MAX_TRACK_PAGES: usize = 20;

fn collect_paginated_tracks(
    api: &Api<'_>,
    initial_rel: Option<&Value>,
    user_token: Option<&str>,
) -> Result<Vec<Value>, PluginError> {
    let Some(rel) = initial_rel else {
        return Ok(Vec::new());
    };
    let mut tracks: Vec<Value> = rel
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut next = text(rel, "/next").map(str::to_owned);
    for _ in 0..MAX_TRACK_PAGES {
        let Some(cursor) = next.take() else { break };
        if !seen.insert(cursor.clone()) {
            break;
        }
        let page = api.client.get_next_json(&cursor, user_token)?;
        if let Some(data) = page.get("data").and_then(Value::as_array) {
            if data.is_empty() {
                break;
            }
            tracks.extend(data.iter().cloned());
        } else {
            break;
        }
        next = text(&page, "/next").map(str::to_owned);
    }
    Ok(tracks)
}

pub(crate) fn album(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    match target(params, None)? {
        Native::Album(id) => {
            let resp = api.catalog_get(
                &format!("/albums/{id}"),
                &[("include", "tracks,artists".to_owned())],
            )?;
            let raw = resp
                .pointer("/data/0")
                .ok_or_else(|| PluginError::not_found("Apple Music album was not found"))?;
            let album_item = meta::album(raw, PUBLIC, sf, art_base).ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_DECODE,
                    "Apple Music album missing id or title",
                    true,
                )
                .with_status(502)
            })?;
            let raw_tracks =
                collect_paginated_tracks(api, raw.pointer("/relationships/tracks"), None)?;
            let tracks: Vec<Value> = raw_tracks
                .iter()
                .filter_map(|t| meta::track(t, Some(raw), PUBLIC, sf, art_base))
                .collect();
            Ok(json!({ "album": album_item, "tracks": tracks }))
        }
        Native::LibraryAlbum(id) => {
            let tok = api.require_user_token("view a library album")?;
            let resp = api.me_get(
                &format!("/library/albums/{id}"),
                &[
                    ("include", "tracks,catalog".to_owned()),
                    ("include[library-songs]", "catalog".to_owned()),
                    ("include[songs]", "artists,albums".to_owned()),
                    ("include[albums]", "artists".to_owned()),
                ],
                "view a library album",
            )?;
            let raw = resp
                .pointer("/data/0")
                .ok_or_else(|| PluginError::not_found("Apple Music library album was not found"))?;
            let album_item = meta::album(raw, PRIVATE, sf, art_base).ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_DECODE,
                    "Apple Music library album missing id or title",
                    true,
                )
                .with_status(502)
            })?;
            let raw_tracks =
                collect_paginated_tracks(api, raw.pointer("/relationships/tracks"), Some(tok))?;
            let tracks: Vec<Value> = raw_tracks
                .iter()
                .filter_map(|t| meta::track(t, Some(raw), PRIVATE, sf, art_base))
                .collect();
            Ok(json!({ "album": album_item, "tracks": tracks }))
        }
        _ => Err(PluginError::invalid_request("album op needs an album id")),
    }
}

fn catalog_artist_page(api: &Api<'_>, id: &str) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    let resp = api.catalog_get(
        &format!("/artists/{id}"),
        &[
            (
                "views",
                "top-songs,similar-artists,full-albums,singles,live-albums,compilation-albums"
                    .to_owned(),
            ),
            ("include", "albums".to_owned()),
            ("include[songs]", "artists,albums".to_owned()),
            ("extend", "artistBio".to_owned()),
        ],
    )?;
    let raw = resp
        .pointer("/data/0")
        .ok_or_else(|| PluginError::not_found("Apple Music artist was not found"))?;
    let artist_item = meta::artist(raw, PUBLIC, sf, art_base).ok_or_else(|| {
        PluginError::new(
            codes::UPSTREAM_DECODE,
            "Apple Music artist missing id or name",
            true,
        )
        .with_status(502)
    })?;

    let top_tracks: Vec<Value> = raw
        .pointer("/views/top-songs/data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| meta::track(t, None, PUBLIC, sf, art_base))
        .collect();

    let similar: Vec<Value> = raw
        .pointer("/views/similar-artists/data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| meta::artist(a, PUBLIC, sf, art_base))
        .collect();

    let mut seen_albums = HashSet::new();
    let mut albums = Vec::new();
    for path in [
        "/views/full-albums/data",
        "/views/singles/data",
        "/views/live-albums/data",
        "/views/compilation-albums/data",
        "/relationships/albums/data",
    ] {
        for a in raw
            .pointer(path)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(aid) = id_of(a)
                && seen_albums.insert(aid)
                && let Some(item) = meta::album(a, PUBLIC, sf, art_base)
            {
                albums.push(item);
            }
        }
    }

    Ok(json!({
        "artist": artist_item,
        "top_tracks": top_tracks,
        "albums": albums,
        "similar": similar,
    }))
}

pub(crate) fn artist(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let sf = api.storefront();
    let art_base = api.art_base();
    match target(params, None)? {
        Native::Artist(id) => catalog_artist_page(api, &id),
        Native::LibraryArtist(id) => {
            let resp = api.me_get(
                &format!("/library/artists/{id}"),
                &[("include", "catalog,albums".to_owned())],
                "view a library artist",
            )?;
            let raw = resp.pointer("/data/0").ok_or_else(|| {
                PluginError::not_found("Apple Music library artist was not found")
            })?;
            if let Some(cid) = catalog_id_of(raw)
                && matches!(Native::parse(&format!("ar.{cid}")), Some(Native::Artist(_)))
                && let Ok(page) = catalog_artist_page(api, &cid)
            {
                return Ok(page);
            }
            let artist_item = meta::artist(raw, PRIVATE, sf, art_base).ok_or_else(|| {
                PluginError::new(
                    codes::UPSTREAM_DECODE,
                    "Apple Music library artist missing id or name",
                    true,
                )
                .with_status(502)
            })?;
            let albums: Vec<Value> = raw
                .pointer("/relationships/albums/data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|a| meta::album(a, PRIVATE, sf, art_base))
                .collect();
            Ok(json!({
                "artist": artist_item,
                "top_tracks": [],
                "albums": albums,
                "similar": [],
            }))
        }
        _ => Err(PluginError::invalid_request("artist op needs an artist id")),
    }
}

fn resolve_catalog_song_id(api: &Api<'_>, native: Native) -> Result<Option<String>, PluginError> {
    match native {
        Native::Track(id) => Ok(Some(id)),
        Native::LibraryTrack(id) => {
            let resp = api.me_get(
                &format!("/library/songs/{id}"),
                &[("include", "catalog".to_owned())],
                "resolve a library song",
            )?;
            Ok(resp.pointer("/data/0").and_then(catalog_id_of))
        }
        _ => Err(PluginError::invalid_request("op needs a track id")),
    }
}

pub(crate) fn related(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 20, 50);
    let Some(seed_id) = resolve_catalog_song_id(api, target(params, None)?)? else {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    };

    let song_resp = api.catalog_get(
        &format!("/songs/{seed_id}"),
        &[("include", "artists".to_owned())],
    )?;
    let Some(artist_id) = song_resp
        .pointer("/data/0/relationships/artists/data/0")
        .and_then(id_of)
    else {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    };

    let sf = api.storefront();
    let art_base = api.art_base();
    let artist_resp = api.catalog_get(
        &format!("/artists/{artist_id}"),
        &[
            ("views", "top-songs,similar-artists".to_owned()),
            ("include[songs]", "artists,albums".to_owned()),
        ],
    )?;

    let mut seen = HashSet::new();
    seen.insert(seed_id);
    let mut pool = Vec::new();
    let want_total = usize::try_from(offset.saturating_add(limit)).unwrap_or(usize::MAX);

    let absorb_tracks =
        |arr: Option<&Vec<Value>>, seen: &mut HashSet<String>, pool: &mut Vec<Value>| {
            for t in arr.into_iter().flatten() {
                if let Some(tid) = id_of(t)
                    && seen.insert(tid)
                    && let Some(item) = meta::track(t, None, PUBLIC, sf, art_base)
                {
                    pool.push(item);
                }
            }
        };

    absorb_tracks(
        artist_resp
            .pointer("/data/0/views/top-songs/data")
            .and_then(Value::as_array),
        &mut seen,
        &mut pool,
    );

    if pool.len() < want_total {
        let similar_ids: Vec<String> = artist_resp
            .pointer("/data/0/views/similar-artists/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(id_of)
            .take(2)
            .collect();
        for sim_id in similar_ids {
            if let Ok(sim_resp) = api.catalog_get(
                &format!("/artists/{sim_id}"),
                &[
                    ("views", "top-songs".to_owned()),
                    ("include[songs]", "artists,albums".to_owned()),
                ],
            ) {
                absorb_tracks(
                    sim_resp
                        .pointer("/data/0/views/top-songs/data")
                        .and_then(Value::as_array),
                    &mut seen,
                    &mut pool,
                );
            }
            if pool.len() >= want_total {
                break;
            }
        }
    }

    let total = pool.len() as u64;
    let items: Vec<Value> = pool
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(usize::try_from(limit).unwrap_or(50))
        .collect();
    let has_more = offset.saturating_add(items.len() as u64) < total;
    Ok(json!({ "items": items, "total": total, "has_more": has_more }))
}

fn fetch_ttml_endpoint(api: &Api<'_>, path: &str) -> Result<Option<String>, PluginError> {
    match api.catalog_get_with_user(path, &[]) {
        Ok(resp) => Ok(text(&resp, "/data/0/attributes/ttml").map(str::to_owned)),
        Err(e) if e.status == 404 => Ok(None),
        Err(e) if api.user_token.is_none() && matches!(e.status, 401 | 403 | 502) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn lyrics(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let Some(song_id) = resolve_catalog_song_id(api, target(params, None)?)? else {
        return Ok(json!({ "lyrics": [] }));
    };

    let ttml = match fetch_ttml_endpoint(api, &format!("/songs/{song_id}/syllable-lyrics"))? {
        Some(xml) => Some(xml),
        None => fetch_ttml_endpoint(api, &format!("/songs/{song_id}/lyrics"))?,
    };

    let Some(parsed) = ttml.as_deref().and_then(parse_ttml) else {
        return Ok(json!({ "lyrics": [] }));
    };

    let kind_label = match parsed.timing {
        TtmlTiming::Word => "syllable-synced",
        TtmlTiming::Line => "synced",
        TtmlTiming::Plain => "plain",
    };
    let description = if parsed.songwriters.is_empty() {
        format!("{kind_label} (Apple Music)")
    } else {
        format!(
            "{kind_label} (Apple Music; writers: {})",
            parsed.songwriters.join(", ")
        )
    };

    let mut entry = serde_json::Map::new();
    if let Some(lang) = parsed.language {
        entry.insert("language".into(), json!(lang));
    }
    entry.insert("description".into(), json!(description));
    if !parsed.plain_text.is_empty() {
        entry.insert("text".into(), json!(parsed.plain_text));
    }
    if !parsed.lines.is_empty() {
        let lines: Vec<Value> = parsed
            .lines
            .iter()
            .map(|l| json!({ "start_ms": l.start_ms, "text": l.text }))
            .collect();
        entry.insert("lines".into(), Value::Array(lines));
    }

    Ok(json!({ "lyrics": [Value::Object(entry)] }))
}
