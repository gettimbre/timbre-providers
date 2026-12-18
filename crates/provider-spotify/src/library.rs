//! Personal library: Liked Songs (`/me/tracks`), playlists (`/me/playlists`),
//! saved albums (`/me/albums`) and followed artists (`/me/following`, cursor
//! paged) as one honestly paginated collection list, plus item paging for
//! liked songs, playlists (`/playlists/{id}/items`), albums and artists.

use crate::api::{Authed, page_args};
use crate::model::{
    Album, CursorPaging, FollowedArtists, Native, Paging, PlaylistEntry, SavedAlbum, SavedTrack,
    Track,
};
use crate::wire::{
    PRIVATE, PUBLIC, album_to_wire, artist_to_wire, liked_wire, playlist_to_wire, track_to_wire,
};
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const PAGE_MAX: u64 = 50;

fn market() -> (&'static str, String) {
    ("market", "from_token".to_owned())
}

/// One offset-paged section: fetch `[skip, skip+want)` (at least one row so
/// `total` is always learned) and advance the global cursor.
fn offset_section(
    api: &Authed<'_>,
    path: &str,
    skip: &mut u64,
    want: &mut u64,
    out: &mut Vec<Value>,
    map: &dyn Fn(&Value) -> Option<Value>,
) -> Result<u64, PluginError> {
    let page: Paging<Value> = api.get(
        path,
        &[
            ("limit", (*want).clamp(1, PAGE_MAX).to_string()),
            ("offset", skip.to_string()),
        ],
    )?;
    let total = page
        .total
        .unwrap_or(u64::try_from(page.items.len()).unwrap_or(0));
    if *skip >= total {
        *skip -= total;
        return Ok(total);
    }
    *skip = 0;
    for v in page.items.iter().take(usize::try_from(*want).unwrap_or(0)) {
        if let Some(item) = map(v) {
            out.push(item);
            *want -= 1;
        }
    }
    Ok(total)
}

fn followed_section(
    api: &Authed<'_>,
    skip: &mut u64,
    want: &mut u64,
    out: &mut Vec<Value>,
) -> Result<u64, PluginError> {
    let mut after: Option<String> = None;
    let mut total = 0;
    loop {
        let mut q = vec![
            ("type", "artist".to_owned()),
            ("limit", PAGE_MAX.to_string()),
        ];
        if let Some(a) = after.take() {
            q.push(("after", a));
        }
        let page: FollowedArtists = api.get("/me/following", &q)?;
        let CursorPaging {
            items,
            total: t,
            cursors,
        } = page.artists;
        total = t.unwrap_or(total);
        for artist in &items {
            if *skip > 0 {
                *skip -= 1;
            } else if *want > 0
                && let Some(w) = artist_to_wire(artist, PRIVATE)
            {
                out.push(w);
                *want -= 1;
            }
        }
        after = cursors.and_then(|c| c.after);
        if *want == 0 || after.is_none() || items.is_empty() {
            return Ok(total.max(u64::try_from(items.len()).unwrap_or(0)));
        }
    }
}

pub(crate) fn collections(api: &Authed<'_>, params: &Value) -> Result<Value, PluginError> {
    let (offset, limit) = page_args(params, 25, 200);
    let (mut skip, mut want) = (offset, limit);
    let mut out = Vec::new();
    let liked: Paging<Value> = api.get("/me/tracks", &[("limit", "1".to_owned())])?;
    if skip > 0 {
        skip -= 1;
    } else {
        out.push(liked_wire(liked.total));
        want -= 1;
    }
    let mut total = 1_u64;
    total += offset_section(api, "/me/playlists", &mut skip, &mut want, &mut out, &|v| {
        serde_json::from_value(v.clone())
            .ok()
            .and_then(|p| playlist_to_wire(&p, PRIVATE))
    })?;
    total += offset_section(api, "/me/albums", &mut skip, &mut want, &mut out, &|v| {
        let saved: SavedAlbum = serde_json::from_value(v.clone()).ok()?;
        album_to_wire(saved.album.as_ref()?, PRIVATE)
    })?;
    total += followed_section(api, &mut skip, &mut want, &mut out)?;
    let returned = u64::try_from(out.len()).unwrap_or(0);
    Ok(json!({ "items": out, "total": total, "has_more": offset + returned < total }))
}

fn page_json(items: &[Value], total: Option<u64>, next: bool) -> Value {
    json!({ "items": items, "total": total, "has_more": next })
}

pub(crate) fn collection_items(
    api: &Authed<'_>,
    source: &dyn crate::audio::AudioSource,
    params: &Value,
) -> Result<Value, PluginError> {
    let raw = params
        .get("native")
        .or_else(|| params.get("collection"))
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_request("missing collection id"))?;
    let key = Native::parse(raw)
        .ok_or_else(|| PluginError::invalid_request(format!("invalid collection `{raw}`")))?;
    let (offset, limit) = page_args(params, PAGE_MAX, PAGE_MAX);
    let paging = [
        ("limit", limit.to_string()),
        ("offset", offset.to_string()),
        market(),
    ];
    match key {
        Native::Liked => {
            let p: Paging<SavedTrack> = api.get("/me/tracks", &paging)?;
            let items: Vec<Value> = p
                .items
                .iter()
                .filter_map(|s| track_to_wire(s.track.as_ref()?, PRIVATE, Some(true)))
                .collect();
            Ok(page_json(&items, p.total, p.next.is_some()))
        }
        Native::Playlist(id) => {
            let mut q = paging.to_vec();
            q.push(("additional_types", "track".to_owned()));
            let p: Paging<PlaylistEntry> = match api.get(&format!("/playlists/{id}/items"), &q) {
                Err(e) if e.status == 404 => {
                    match api.get(&format!("/playlists/{id}/tracks"), &q) {
                        Err(e2) if e2.status == 404 => {
                            let token = api.token(false)?;
                            let all_ids = source.playlist_track_ids(&api.acct.id, &token, &id)?;
                            let total = u64::try_from(all_ids.len()).unwrap_or(0);
                            let start = usize::try_from(offset).unwrap_or(usize::MAX);
                            let take = usize::try_from(limit).unwrap_or(0);
                            let slice: Vec<String> =
                                all_ids.into_iter().skip(start).take(take).collect();
                            let items =
                                crate::station::hydrate_tracks(api, source, &slice, PRIVATE)?;
                            return Ok(page_json(
                                &items,
                                Some(total),
                                offset.saturating_add(limit) < total,
                            ));
                        }
                        other => other?,
                    }
                }
                other => other?,
            };
            let items: Vec<Value> = p
                .items
                .iter()
                .filter_map(|e| track_to_wire(e.item.as_ref()?, PRIVATE, None))
                .collect();
            Ok(page_json(&items, p.total, p.next.is_some()))
        }
        Native::Album(id) => {
            let album: Album = api.catalog_get(&format!("/albums/{id}"), &[market()])?;
            let page = match album.tracks.clone() {
                Some(first) if offset == 0 => first,
                _ => api.catalog_get::<Paging<Track>>(&format!("/albums/{id}/tracks"), &paging)?,
            };
            let mut shell = album;
            shell.tracks = None;
            let items: Vec<Value> = page
                .items
                .iter()
                .take(usize::try_from(limit).unwrap_or(0))
                .filter_map(|t| {
                    let mut t = t.clone();
                    t.album.get_or_insert_with(|| shell.clone());
                    track_to_wire(&t, PUBLIC, None)
                })
                .collect();
            let total = page.total;
            let has_more = total.is_some_and(|t| offset + limit < t);
            Ok(page_json(&items, total, has_more))
        }
        Native::Artist(id) => {
            let mut q = paging.to_vec();
            q.push((
                "include_groups",
                "album,single,compilation,appears_on".to_owned(),
            ));
            let p: Paging<Album> = api.catalog_get(&format!("/artists/{id}/albums"), &q)?;
            let items: Vec<Value> = p
                .items
                .iter()
                .filter_map(|a| album_to_wire(a, PUBLIC))
                .collect();
            Ok(page_json(&items, p.total, p.next.is_some()))
        }
        Native::Track(_) => Err(PluginError::invalid_request("a track is not a collection")),
    }
}
