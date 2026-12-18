//! `search` paged over Yandex's fixed server page size. Yandex ignores the
//! caller's limit and returns `perPage` results per section, so a host offset
//! is mapped onto `(page, skip)` from the section totals of page 0.

use crate::client::YmHttpClient;
use crate::model::{YmAlbum, YmArtist, YmTrack};
use crate::wire::{PUBLIC, album_to_wire, artist_to_wire, track_to_wire};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use timbre_provider_sdk::PluginError;

const MAX_PAGES_PER_CALL: u64 = 10;
const MAX_OFFSET_SCAN_PAGES: u64 = 1_000;
const MAX_CACHED_QUERIES: usize = 64;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Section<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    per_page: u64,
}

#[derive(Default, Deserialize)]
struct SearchResult {
    #[serde(default)]
    tracks: Option<Section<YmTrack>>,
    #[serde(default)]
    albums: Option<Section<YmAlbum>>,
    #[serde(default)]
    artists: Option<Section<YmArtist>>,
}

/// `(per_page, total)` of each section present in the response.
type Shape = Vec<(u64, u64)>;

fn shape_of<T>(s: Option<&Section<T>>, out: &mut Shape) {
    if let Some(s) = s {
        let per = if s.per_page > 0 {
            s.per_page
        } else {
            u64::try_from(s.results.len()).unwrap_or(0)
        };
        out.push((per, s.total));
    }
}

fn page_len(shape: &Shape, page: u64) -> u64 {
    shape
        .iter()
        .map(|(per, total)| (*per).min(total.saturating_sub(page.saturating_mul(*per))))
        .sum()
}

/// Host `kinds` (one kind narrows, several or none mean `all`), legacy `type`
/// as a fallback. `None` when only playlists are asked for: not searched here.
fn search_kind(params: &Value) -> Option<&'static str> {
    let one = |k: &str| match k {
        "track" => Some("track"),
        "album" => Some("album"),
        "artist" => Some("artist"),
        _ => None,
    };
    let kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
    match kinds.as_slice() {
        [] => Some(
            params
                .get("type")
                .and_then(Value::as_str)
                .and_then(one)
                .unwrap_or("all"),
        ),
        ["playlist"] => None,
        [k] => Some(one(k).unwrap_or("all")),
        _ => Some("all"),
    }
}

#[derive(Default)]
pub(crate) struct SearchPager {
    shapes: Mutex<HashMap<(String, String), Shape>>,
}

impl SearchPager {
    fn cached(&self, key: &(String, String)) -> Option<Shape> {
        self.shapes.lock().ok()?.get(key).cloned()
    }

    fn store(&self, key: (String, String), shape: Shape) {
        if let Ok(mut m) = self.shapes.lock() {
            if m.len() >= MAX_CACHED_QUERIES {
                m.clear();
            }
            m.insert(key, shape);
        }
    }

    pub(crate) fn search(
        &self,
        client: &YmHttpClient,
        params: &Value,
        token: Option<&str>,
    ) -> Result<Value, PluginError> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return Ok(json!({ "items": [], "total": 0, "has_more": false, "degraded": null }));
        }
        let limit = usize::try_from(
            params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 50),
        )
        .unwrap_or(20);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let Some(kind) = search_kind(params) else {
            return Ok(json!({ "items": [], "total": 0, "has_more": false }));
        };
        let key = (query.to_owned(), kind.to_owned());
        let mut first: Option<Vec<Value>> = None;
        let shape = if let Some(s) = self.cached(&key) {
            s
        } else {
            let (items, shape) = fetch_page(client, query, kind, 0, token)?;
            self.store(key, shape.clone());
            first = Some(items);
            shape
        };
        let total: u64 = shape
            .iter()
            .fold(0_u64, |acc, (_, t)| acc.saturating_add(*t));

        let Some((mut page, mut skip)) = locate_offset(&shape, offset) else {
            return Ok(json!({
                "items": [],
                "total": total,
                "has_more": false,
                "degraded": null
            }));
        };
        let mut out = Vec::with_capacity(limit);
        for _ in 0..MAX_PAGES_PER_CALL {
            if out.len() >= limit || page_len(&shape, page) == 0 {
                break;
            }
            let items = match first.take().filter(|_| page == 0) {
                Some(items) => items,
                None => fetch_page(client, query, kind, page, token)?.0,
            };
            if items.is_empty() {
                break;
            }
            let take = limit - out.len();
            out.extend(
                items
                    .into_iter()
                    .skip(usize::try_from(skip).unwrap_or(usize::MAX))
                    .take(take),
            );
            skip = 0;
            page += 1;
        }
        let served = offset.saturating_add(u64::try_from(out.len()).unwrap_or(0));
        Ok(json!({
            "items": out,
            "total": total,
            "has_more": served < total,
            "degraded": null
        }))
    }
}

fn locate_offset(shape: &Shape, offset: u64) -> Option<(u64, u64)> {
    let (mut page, mut skip) = (0_u64, offset);
    loop {
        if page >= MAX_OFFSET_SCAN_PAGES {
            return None;
        }
        let len = page_len(shape, page);
        if len == 0 || skip < len {
            return Some((page, skip));
        }
        skip -= len;
        page += 1;
    }
}

fn fetch_page(
    client: &YmHttpClient,
    query: &str,
    kind: &str,
    page: u64,
    token: Option<&str>,
) -> Result<(Vec<Value>, Shape), PluginError> {
    let res: SearchResult = client.get_json(
        "/search",
        &[
            ("text", query.to_owned()),
            ("nocorrect", "false".to_owned()),
            ("type", kind.to_owned()),
            ("page", page.to_string()),
            ("playlist-in-best", "false".to_owned()),
        ],
        token,
    )?;
    let mut shape = Shape::new();
    shape_of(res.tracks.as_ref(), &mut shape);
    shape_of(res.albums.as_ref(), &mut shape);
    shape_of(res.artists.as_ref(), &mut shape);
    let art = client.art_base();
    let mut items = Vec::new();
    if let Some(s) = res.tracks {
        items.extend(s.results.iter().map(|t| track_to_wire(t, art, PUBLIC)));
    }
    if let Some(s) = res.albums {
        items.extend(s.results.iter().map(|a| album_to_wire(a, art, PUBLIC)));
    }
    if let Some(s) = res.artists {
        items.extend(s.results.iter().map(|a| artist_to_wire(a, art)));
    }
    Ok((items, shape))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_lengths_follow_section_totals() {
        let shape = vec![(2, 5), (10, 1)];
        assert_eq!(page_len(&shape, 0), 3);
        assert_eq!(page_len(&shape, 1), 2);
        assert_eq!(page_len(&shape, 2), 1);
        assert_eq!(page_len(&shape, 3), 0);
        assert_eq!(locate_offset(&vec![(20, u64::MAX)], u64::MAX), None);
        assert_eq!(locate_offset(&shape, 4), Some((1, 1)));
    }

    #[test]
    fn desktop_client_cover_host_still_yields_art() -> Result<(), serde_json::Error> {
        let cover =
            "music-avatars.music.yandex.net/get-music-content/16485602/e7e6f357.a.36678425-1/%%";
        let res: SearchResult = serde_json::from_value(json!({
            "tracks": { "total": 1, "perPage": 10, "results": [{
                "id": 101, "title": "Proof", "coverUri": cover, "ogImage": cover,
                "artists": [{ "id": 7, "name": "A", "cover": { "type": "from-artist-photos",
                    "uri": "music-avatars.music.yandex.net/get-music-content/1/ar.7/%%" } }],
                "albums": [{ "id": 36_678_425, "title": "Proof", "coverUri": cover }]
            }]},
            "albums": { "total": 1, "perPage": 10, "results": [
                { "id": 36_678_425, "title": "Proof", "coverUri": cover, "ogImage": cover }
            ]},
            "artists": { "total": 1, "perPage": 10, "results": [{ "id": 7, "name": "A",
                "cover": { "type": "from-artist-photos",
                    "uri": "music-avatars.music.yandex.net/get-music-content/1/ar.7/%%" } }]}
        }))?;
        let base = "https://avatars.yandex.net";
        let mut items = Vec::new();
        items.extend(
            res.tracks
                .iter()
                .flat_map(|s| &s.results)
                .map(|t| track_to_wire(t, base, PUBLIC)),
        );
        items.extend(
            res.albums
                .iter()
                .flat_map(|s| &s.results)
                .map(|a| album_to_wire(a, base, PUBLIC)),
        );
        items.extend(
            res.artists
                .iter()
                .flat_map(|s| &s.results)
                .map(|a| artist_to_wire(a, base)),
        );
        let key = "get-music-content/16485602/e7e6f357.a.36678425-1";
        let url = format!("{base}/{key}/1000x1000");
        let art: Vec<(Option<&str>, Option<&str>)> = items
            .iter()
            .map(|i| {
                (
                    i.get("art_key").and_then(Value::as_str),
                    i.get("art_url").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            art,
            [
                (Some(key), Some(url.as_str())),
                (Some(key), Some(url.as_str())),
                (
                    Some("get-music-content/1/ar.7"),
                    Some("https://avatars.yandex.net/get-music-content/1/ar.7/1000x1000")
                ),
            ]
        );
        Ok(())
    }
}
