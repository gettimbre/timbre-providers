//! Spotify models -> `timbre-provider-v1` wire items. Fields the host parses
//! (`album_ref`, `isrc`, `track_number`, ...) plus the remaining Web API
//! metadata as extra keys.

use crate::meta::{formats, plain_text, release_date, role};
use crate::model::{Album, Artist, Native, Playlist, Track, art_key, art_url, best_image};
use serde_json::{Map, Value, json};

pub(crate) const PROVIDER_ID: &str = "spotify";
pub(crate) const FORMAT_ID: &str = "ogg_vorbis_320";
/// The host keeps only `"account"` out of the shared snapshot cache; any other
/// value (including `"private"`) is parsed as public.
pub(crate) const PRIVATE: &str = "account";
pub(crate) const PUBLIC: &str = "public";

pub(crate) fn wire_id(native: &Native) -> String {
    format!("{PROVIDER_ID}~{}", native.encode())
}

fn credits(artists: &[Artist], album_artists: Option<&[Artist]>) -> Vec<Value> {
    let lead: Vec<Option<&str>> = album_artists
        .unwrap_or(artists)
        .iter()
        .map(|a| a.id.as_deref())
        .collect();
    artists
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.name.is_empty())
        .filter_map(|(i, a)| {
            let id = a.id.clone()?;
            let role = if album_artists.is_some() {
                role(i, a.id.as_deref(), &lead)
            } else {
                "main"
            };
            Some(json!({ "id": wire_id(&Native::Artist(id)), "name": a.name, "role": role }))
        })
        .collect()
}

fn album_date(a: &Album) -> Option<String> {
    release_date(
        a.release_date.as_deref(),
        a.release_date_precision.as_deref(),
    )
}

fn art(images: Option<&Vec<crate::model::Image>>) -> (Option<String>, Option<String>) {
    let key = best_image(images).and_then(|i| art_key(&i.url));
    let url = key.as_deref().and_then(art_url);
    (key, url)
}

fn put(map: &mut Map<String, Value>, key: &str, val: Value) {
    if !val.is_null() {
        map.insert(key.to_owned(), val);
    }
}

pub(crate) fn track_to_wire(t: &Track, scope: &str, liked: Option<bool>) -> Option<Value> {
    let id = t.id.as_deref().filter(|_| t.is_local != Some(true))?;
    if t.kind.as_deref().is_some_and(|k| k != "track") {
        return None;
    }
    let native = Native::Track(id.to_owned());
    let album = t.album.as_ref();
    let (art_key, art_url) = art(album.and_then(|a| a.images.as_ref()));
    let restriction = t.restrictions.as_ref().and_then(|r| r.reason.clone());
    let mut m = Map::new();
    put(&mut m, "id", json!(wire_id(&native)));
    put(&mut m, "native", json!(native.encode()));
    put(&mut m, "kind", json!("track"));
    put(&mut m, "title", json!(t.name));
    put(
        &mut m,
        "artists",
        json!(credits(
            &t.artists,
            Some(album.map_or(&[][..], |a| a.artists.as_slice()))
        )),
    );
    put(
        &mut m,
        "album_ref",
        json!(
            album
                .and_then(|a| a.id.clone())
                .map(|i| wire_id(&Native::Album(i)))
        ),
    );
    put(&mut m, "album_name", json!(album.map(|a| a.name.clone())));
    put(
        &mut m,
        "album_artists",
        json!(album.map(|a| credits(&a.artists, None))),
    );
    put(&mut m, "duration_ms", json!(t.duration_ms));
    put(
        &mut m,
        "isrc",
        json!(t.external_ids.as_ref().and_then(|e| e.isrc.clone())),
    );
    put(&mut m, "art_key", json!(art_key));
    put(&mut m, "art_url", json!(art_url));
    put(&mut m, "explicit", json!(t.explicit));
    put(&mut m, "track_number", json!(t.track_number));
    put(&mut m, "disc_number", json!(t.disc_number));
    put(&mut m, "year", json!(album.and_then(Album::year)));
    put(&mut m, "release_date", json!(album.and_then(album_date)));
    put(&mut m, "permalink_url", json!(t.external_urls.spotify));
    put(&mut m, "popularity", json!(t.popularity));
    put(
        &mut m,
        "playable",
        json!(t.is_playable.map(|p| p && restriction.is_none())),
    );
    put(&mut m, "restriction", json!(restriction));
    put(&mut m, "provider_liked", json!(liked));
    put(&mut m, "playable_formats", json!([FORMAT_ID]));
    put(&mut m, "formats", formats());
    put(
        &mut m,
        "audio",
        json!({ "codec": "vorbis", "container": "ogg", "mime": "audio/ogg", "bitrate_kbps": 320 }),
    );
    put(&mut m, "delivery", json!("bytes"));
    put(&mut m, "scope", json!(scope));
    Some(Value::Object(m))
}

pub(crate) fn album_to_wire(a: &Album, scope: &str) -> Option<Value> {
    let native = Native::Album(a.id.clone()?);
    let (art_key, art_url) = art(a.images.as_ref());
    let mut m = Map::new();
    put(&mut m, "id", json!(wire_id(&native)));
    put(&mut m, "native", json!(native.encode()));
    put(&mut m, "kind", json!("album"));
    put(&mut m, "title", json!(a.name));
    put(&mut m, "artists", json!(credits(&a.artists, None)));
    put(&mut m, "album_type", json!(a.album_type));
    put(&mut m, "track_count", json!(a.total_tracks));
    put(&mut m, "year", json!(a.year()));
    put(&mut m, "release_date", json!(album_date(a)));
    put(
        &mut m,
        "upc",
        json!(a.external_ids.as_ref().and_then(|e| e.upc.clone())),
    );
    put(&mut m, "label", json!(a.label));
    put(&mut m, "genres", json!(a.genres));
    put(&mut m, "popularity", json!(a.popularity));
    put(
        &mut m,
        "copyrights",
        json!(
            a.copyrights
                .iter()
                .map(|c| json!({ "type": c.kind, "text": c.text }))
                .collect::<Vec<_>>()
        ),
    );
    put(&mut m, "art_key", json!(art_key));
    put(&mut m, "art_url", json!(art_url));
    put(&mut m, "permalink_url", json!(a.external_urls.spotify));
    put(
        &mut m,
        "restriction",
        json!(a.restrictions.as_ref().and_then(|r| r.reason.clone())),
    );
    put(&mut m, "delivery", json!("bytes"));
    put(&mut m, "scope", json!(scope));
    Some(Value::Object(m))
}

pub(crate) fn artist_to_wire(a: &Artist, scope: &str) -> Option<Value> {
    let native = Native::Artist(a.id.clone()?);
    let (art_key, art_url) = art(a.images.as_ref());
    let mut m = Map::new();
    put(&mut m, "id", json!(wire_id(&native)));
    put(&mut m, "native", json!(native.encode()));
    put(&mut m, "kind", json!("artist"));
    put(&mut m, "title", json!(a.name));
    put(&mut m, "artists", json!([]));
    put(&mut m, "genres", json!(a.genres));
    put(
        &mut m,
        "like_count",
        json!(a.followers.as_ref().and_then(|f| f.total)),
    );
    put(&mut m, "popularity", json!(a.popularity));
    put(&mut m, "art_key", json!(art_key));
    put(&mut m, "art_url", json!(art_url));
    put(&mut m, "permalink_url", json!(a.external_urls.spotify));
    put(&mut m, "delivery", json!("bytes"));
    put(&mut m, "scope", json!(scope));
    Some(Value::Object(m))
}

pub(crate) fn playlist_to_wire(p: &Playlist, scope: &str) -> Option<Value> {
    let native = Native::Playlist(p.id.clone()?);
    let (art_key, art_url) = art(p.images.as_ref());
    let owner = p.owner.as_ref();
    let owner_credit = owner.and_then(|o| {
        let id = o.id.clone()?;
        let name = o.display_name.clone().unwrap_or_else(|| id.clone());
        Some(json!({ "id": format!("{PROVIDER_ID}~u.{id}"), "name": name }))
    });
    let mut m = Map::new();
    put(&mut m, "id", json!(wire_id(&native)));
    put(&mut m, "native", json!(native.encode()));
    put(&mut m, "kind", json!("playlist"));
    put(&mut m, "title", json!(p.name));
    put(
        &mut m,
        "artists",
        json!(owner_credit.map_or_else(Vec::new, |c| vec![c])),
    );
    put(
        &mut m,
        "description",
        json!(p.description.as_deref().and_then(plain_text)),
    );
    put(&mut m, "owner_id", json!(owner.and_then(|o| o.id.clone())));
    put(
        &mut m,
        "track_count",
        json!(p.items.as_ref().and_then(|i| i.total)),
    );
    put(&mut m, "collaborative", json!(p.collaborative));
    put(&mut m, "public", json!(p.public));
    put(&mut m, "art_key", json!(art_key));
    put(&mut m, "art_url", json!(art_url));
    put(&mut m, "permalink_url", json!(p.external_urls.spotify));
    put(&mut m, "delivery", json!("bytes"));
    put(&mut m, "scope", json!(scope));
    Some(Value::Object(m))
}

pub(crate) fn liked_wire(total: Option<u64>) -> Value {
    json!({
        "id": wire_id(&Native::Liked),
        "native": "pl.liked",
        "kind": "playlist",
        "title": "Liked Songs",
        "artists": [],
        "track_count": total,
        "delivery": "bytes",
        "scope": PRIVATE
    })
}
