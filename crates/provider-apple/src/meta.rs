//! Apple Music Web API resource JSON (`songs`, `library-songs`, `albums`,
//! `library-albums`, `artists`, `library-artists`, `playlists`,
//! `library-playlists`) into Timbre Metadata v2 wire items.

use crate::model::{Native, PROVIDER_ID, art_key_from_value, art_url, id_of, num, text};
use crate::ttml::decode_entities;
use serde_json::{Map, Value, json};

pub(crate) const PUBLIC: &str = "public";
pub(crate) const PRIVATE: &str = "account";

fn finish(v: Value, art_base: Option<&str>, artwork: Option<&Value>) -> Value {
    let Value::Object(mut m) = v else { return v };
    if let Some(key) = artwork.and_then(|a| art_key_from_value(a, art_base)) {
        m.insert("art_url".into(), json!(art_url(art_base, &key)));
        m.insert("art_key".into(), json!(key));
    }
    m.retain(|_, x| !x.is_null() && x.as_array().is_none_or(|a| !a.is_empty()));
    Value::Object(m)
}

/// Normalize an Apple Music `releaseDate` (`YYYY-MM-DD`, `YYYY-MM`, `YYYY`, or
/// ISO timestamp) into `YYYY-MM-DD`, `YYYY-MM`, or `YYYY`.
pub(crate) fn calendar_date(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let head = raw.get(..10.min(raw.len()))?;
    let parts: Vec<&str> = head.split('-').collect();
    let ok = (1..=3).contains(&parts.len())
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| head.to_owned())
}

fn year_of(date: Option<&str>) -> Option<u32> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

/// Strip HTML tags and decode entities from Apple Music editorial notes.
pub(crate) fn strip_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('<') {
        out.push_str(rest.get(..open).unwrap_or(""));
        let tail = rest.get(open + 1..).unwrap_or("");
        let Some(close) = tail.find('>') else {
            rest = "";
            break;
        };
        let tag = tail.get(..close).unwrap_or("").trim().to_ascii_lowercase();
        if tag.starts_with("br") || tag == "/p" {
            out.push('\n');
        }
        rest = tail.get(close + 1..).unwrap_or("");
    }
    out.push_str(rest);
    let decoded = decode_entities(&out);
    decoded
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn editorial_description(attrs: &Value) -> Option<String> {
    let raw = text(attrs, "/editorialNotes/standard")
        .or_else(|| text(attrs, "/editorialNotes/short"))
        .or_else(|| text(attrs, "/artistBio"))
        .or_else(|| text(attrs, "/description/standard"))
        .or_else(|| text(attrs, "/description/short"))?;
    let cleaned = strip_html(raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn explicit_flag(attrs: &Value) -> Option<bool> {
    match text(attrs, "/contentRating") {
        Some("explicit") => Some(true),
        Some("clean") => Some(false),
        _ => None,
    }
}

/// Drop Apple's generic `"Music"` umbrella genre when more specific genres are present.
fn genres_of(attrs: &Value) -> Vec<String> {
    let all: Vec<String> = attrs
        .get("genreNames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let specific: Vec<String> = all
        .iter()
        .filter(|g| !g.eq_ignore_ascii_case("music"))
        .cloned()
        .collect();
    if specific.is_empty() { all } else { specific }
}

/// Prefer linked artist relationships (with real `apple~ar.<id>` ids), falling
/// back to `attributes.artistName`.
fn artists_of(item: &Value, fallback_ctx: Option<&Value>) -> Vec<Value> {
    let rels = item
        .pointer("/relationships/artists/data")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| {
            fallback_ctx
                .and_then(|c| c.pointer("/relationships/artists/data"))
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
        });

    if let Some(arr) = rels {
        let mut out = Vec::new();
        for a in arr {
            let Some(raw_id) = id_of(a) else { continue };
            let is_lib = text(a, "/type") == Some("library-artists");
            let native = if is_lib {
                catalog_id_of(a)
                    .and_then(|cid| Native::parse(&format!("ar.{cid}")))
                    .or_else(|| Native::parse(&format!("lar.{raw_id}")))
            } else {
                Native::parse(&format!("ar.{raw_id}"))
            };
            let Some(native) = native else { continue };
            let name = text(a, "/attributes/name")
                .or_else(|| text(item, "/attributes/artistName"))
                .or_else(|| fallback_ctx.and_then(|c| text(c, "/attributes/artistName")))
                .unwrap_or("");
            if !name.is_empty() {
                out.push(json!({
                    "id": native.wire_id(),
                    "name": name,
                    "role": "main",
                }));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    if let Some(name) = text(item, "/attributes/artistName")
        .or_else(|| fallback_ctx.and_then(|c| text(c, "/attributes/artistName")))
    {
        return vec![json!({
            "id": format!("{PROVIDER_ID}~ar.0"),
            "name": name,
            "role": "main",
        })];
    }
    Vec::new()
}

/// Extract catalog id for a library resource (from `relationships.catalog.data[0].id`
/// or `attributes.playParams.catalogId`).
pub(crate) fn catalog_id_of(item: &Value) -> Option<String> {
    item.pointer("/relationships/catalog/data/0")
        .and_then(id_of)
        .or_else(|| text(item, "/attributes/playParams/catalogId").map(str::to_owned))
}

fn catalog_entry(item: &Value) -> Option<&Value> {
    item.pointer("/relationships/catalog/data/0")
        .filter(|v| v.is_object())
}

fn album_ref_of(item: &Value, album_ctx: Option<&Value>) -> Option<String> {
    if let Some(ctx) = album_ctx
        && let Some(raw_id) = id_of(ctx)
    {
        let is_lib = text(ctx, "/type") == Some("library-albums");
        let n = if is_lib {
            catalog_id_of(ctx)
                .and_then(|cid| Native::parse(&format!("al.{cid}")))
                .or_else(|| Native::parse(&format!("lal.{raw_id}")))
        } else {
            Native::parse(&format!("al.{raw_id}"))
        };
        if let Some(native) = n {
            return Some(native.wire_id());
        }
    }
    let rel = item.pointer("/relationships/albums/data/0")?;
    let raw_id = id_of(rel)?;
    let is_lib = text(rel, "/type") == Some("library-albums");
    let native = if is_lib {
        catalog_id_of(rel)
            .and_then(|cid| Native::parse(&format!("al.{cid}")))
            .or_else(|| Native::parse(&format!("lal.{raw_id}")))
    } else {
        Native::parse(&format!("al.{raw_id}"))
    }?;
    Some(native.wire_id())
}

fn ext_of(attrs: &Value, storefront: &str) -> Value {
    let mut ext = Map::new();
    ext.insert("storefront".into(), json!(storefront));
    if let Some(traits) = attrs.get("audioTraits").and_then(Value::as_array) {
        let list: Vec<&str> = traits.iter().filter_map(Value::as_str).collect();
        if !list.is_empty() {
            ext.insert("audio_traits".into(), json!(list));
        }
    }
    if let Some(composer) = text(attrs, "/composerName") {
        ext.insert("composer".into(), json!(composer));
    }
    Value::Object(ext)
}

/// Convert a catalog or library song into a Timbre track wire item.
///
/// Promotes library songs to their catalog track id when `catalogId` or
/// `relationships.catalog` is available so ISRC, lyrics, and Smart Source
/// Resolver matching work seamlessly.
pub(crate) fn track(
    raw: &Value,
    album_ctx: Option<&Value>,
    scope: &str,
    storefront: &str,
    art_base: Option<&str>,
) -> Option<Value> {
    let raw_id = id_of(raw)?;
    let is_lib = text(raw, "/type") == Some("library-songs");
    let cat = if is_lib { catalog_entry(raw) } else { None };
    let primary = cat.unwrap_or(raw);
    let attrs = primary.get("attributes").unwrap_or(&Value::Null);
    let fallback_attrs = raw.get("attributes").unwrap_or(&Value::Null);
    let album_attrs = album_ctx
        .and_then(|a| a.get("attributes"))
        .unwrap_or(&Value::Null);

    let native = if is_lib {
        catalog_id_of(raw)
            .and_then(|cid| Native::parse(&format!("t.{cid}")))
            .or_else(|| Native::parse(&format!("lt.{raw_id}")))?
    } else {
        Native::parse(&format!("t.{raw_id}"))?
    };

    let title = text(attrs, "/name").or_else(|| text(fallback_attrs, "/name"))?;
    let date = text(attrs, "/releaseDate")
        .or_else(|| text(fallback_attrs, "/releaseDate"))
        .or_else(|| text(album_attrs, "/releaseDate"))
        .and_then(calendar_date);
    let permalink = text(attrs, "/url").map(str::to_owned).or_else(|| {
        if let Native::Track(ref cid) = native {
            Some(format!("https://music.apple.com/{storefront}/song/{cid}"))
        } else {
            None
        }
    });
    let artwork = attrs
        .get("artwork")
        .or_else(|| fallback_attrs.get("artwork"))
        .or_else(|| album_attrs.get("artwork"));

    let artists = {
        let from_primary = artists_of(primary, album_ctx);
        if from_primary.is_empty() {
            artists_of(raw, album_ctx)
        } else {
            from_primary
        }
    };

    let album_ref = album_ref_of(primary, album_ctx).or_else(|| album_ref_of(raw, album_ctx));
    let album_name = text(attrs, "/albumName")
        .or_else(|| text(fallback_attrs, "/albumName"))
        .or_else(|| text(album_attrs, "/name"));

    let v = json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "track",
        "title": title,
        "artists": artists,
        "album_ref": album_ref,
        "album_name": album_name,
        "duration_ms": num(attrs, "/durationInMillis").or_else(|| num(fallback_attrs, "/durationInMillis")),
        "isrc": text(attrs, "/isrc").or_else(|| text(fallback_attrs, "/isrc")),
        "explicit": explicit_flag(attrs).or_else(|| explicit_flag(fallback_attrs)),
        "track_number": num(attrs, "/trackNumber").or_else(|| num(fallback_attrs, "/trackNumber")),
        "disc_number": num(attrs, "/discNumber").or_else(|| num(fallback_attrs, "/discNumber")),
        "year": year_of(date.as_deref()),
        "release_date": date,
        "genres": genres_of(attrs),
        "label": text(album_attrs, "/recordLabel"),
        "upc": text(album_attrs, "/upc"),
        "has_lyrics": attrs.get("hasLyrics").and_then(Value::as_bool),
        "has_synced_lyrics": attrs.get("hasTimeSyncedLyrics").and_then(Value::as_bool),
        "permalink_url": permalink,
        "ext": ext_of(attrs, storefront),
        "scope": scope,
    });
    Some(finish(v, art_base, artwork))
}

fn album_type_of(attrs: &Value, title: &str) -> &'static str {
    if attrs.get("isSingle").and_then(Value::as_bool) == Some(true) {
        "single"
    } else if attrs.get("isCompilation").and_then(Value::as_bool) == Some(true) {
        "compilation"
    } else if title.ends_with(" - EP") {
        "ep"
    } else {
        "album"
    }
}

/// Convert a catalog or library album into a Timbre album wire item.
pub(crate) fn album(
    raw: &Value,
    scope: &str,
    storefront: &str,
    art_base: Option<&str>,
) -> Option<Value> {
    let raw_id = id_of(raw)?;
    let is_lib = text(raw, "/type") == Some("library-albums");
    let cat = if is_lib { catalog_entry(raw) } else { None };
    let primary = cat.unwrap_or(raw);
    let attrs = primary.get("attributes").unwrap_or(&Value::Null);
    let fallback_attrs = raw.get("attributes").unwrap_or(&Value::Null);

    let native = if is_lib {
        catalog_id_of(raw)
            .and_then(|cid| Native::parse(&format!("al.{cid}")))
            .or_else(|| Native::parse(&format!("lal.{raw_id}")))?
    } else {
        Native::parse(&format!("al.{raw_id}"))?
    };

    let title = text(attrs, "/name").or_else(|| text(fallback_attrs, "/name"))?;
    let date = text(attrs, "/releaseDate")
        .or_else(|| text(fallback_attrs, "/releaseDate"))
        .and_then(calendar_date);
    let permalink = text(attrs, "/url").map(str::to_owned).or_else(|| {
        if let Native::Album(ref cid) = native {
            Some(format!("https://music.apple.com/{storefront}/album/{cid}"))
        } else {
            None
        }
    });
    let artwork = attrs
        .get("artwork")
        .or_else(|| fallback_attrs.get("artwork"));
    let artists = {
        let from_primary = artists_of(primary, None);
        if from_primary.is_empty() {
            artists_of(raw, None)
        } else {
            from_primary
        }
    };

    let v = json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "album",
        "title": title,
        "artists": artists,
        "explicit": explicit_flag(attrs).or_else(|| explicit_flag(fallback_attrs)),
        "year": year_of(date.as_deref()),
        "release_date": date,
        "genres": genres_of(attrs),
        "label": text(attrs, "/recordLabel"),
        "upc": text(attrs, "/upc"),
        "album_type": album_type_of(attrs, title),
        "track_count": num(attrs, "/trackCount").or_else(|| num(fallback_attrs, "/trackCount")),
        "description": editorial_description(attrs),
        "permalink_url": permalink,
        "ext": ext_of(attrs, storefront),
        "scope": scope,
    });
    Some(finish(v, art_base, artwork))
}

/// Convert a catalog or library artist into a Timbre artist wire item.
pub(crate) fn artist(
    raw: &Value,
    scope: &str,
    storefront: &str,
    art_base: Option<&str>,
) -> Option<Value> {
    let raw_id = id_of(raw)?;
    let is_lib = text(raw, "/type") == Some("library-artists");
    let cat = if is_lib { catalog_entry(raw) } else { None };
    let primary = cat.unwrap_or(raw);
    let attrs = primary.get("attributes").unwrap_or(&Value::Null);
    let fallback_attrs = raw.get("attributes").unwrap_or(&Value::Null);

    let native = if is_lib {
        catalog_id_of(raw)
            .and_then(|cid| Native::parse(&format!("ar.{cid}")))
            .or_else(|| Native::parse(&format!("lar.{raw_id}")))?
    } else {
        Native::parse(&format!("ar.{raw_id}"))?
    };

    let title = text(attrs, "/name").or_else(|| text(fallback_attrs, "/name"))?;
    let permalink = text(attrs, "/url").map(str::to_owned).or_else(|| {
        if let Native::Artist(ref cid) = native {
            Some(format!("https://music.apple.com/{storefront}/artist/{cid}"))
        } else {
            None
        }
    });
    let artwork = attrs
        .get("artwork")
        .or_else(|| fallback_attrs.get("artwork"));

    let v = json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "artist",
        "title": title,
        "artists": [],
        "genres": genres_of(attrs),
        "description": editorial_description(attrs),
        "permalink_url": permalink,
        "scope": scope,
    });
    Some(finish(v, art_base, artwork))
}

/// Convert a catalog or library playlist into a Timbre playlist wire item.
pub(crate) fn playlist(
    raw: &Value,
    scope: &str,
    storefront: &str,
    art_base: Option<&str>,
) -> Option<Value> {
    let raw_id = id_of(raw)?;
    let is_lib = text(raw, "/type") == Some("library-playlists");
    let attrs = raw.get("attributes").unwrap_or(&Value::Null);
    let cat_attrs = if is_lib {
        catalog_entry(raw)
            .and_then(|c| c.get("attributes"))
            .unwrap_or(&Value::Null)
    } else {
        &Value::Null
    };

    let native = if is_lib {
        Native::LibraryPlaylist(raw_id)
    } else {
        Native::Playlist(raw_id)
    };

    let title = text(attrs, "/name").or_else(|| text(cat_attrs, "/name"))?;
    let permalink = text(attrs, "/url")
        .or_else(|| text(cat_attrs, "/url"))
        .map(str::to_owned)
        .or_else(|| {
            if let Native::Playlist(ref pid) = native {
                Some(format!(
                    "https://music.apple.com/{storefront}/playlist/{pid}"
                ))
            } else {
                None
            }
        });
    let artwork = attrs.get("artwork").or_else(|| cat_attrs.get("artwork"));

    let v = json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "playlist",
        "title": title,
        "artists": [],
        "description": editorial_description(attrs).or_else(|| editorial_description(cat_attrs)),
        "permalink_url": permalink,
        "scope": scope,
    });
    Some(finish(v, art_base, artwork))
}

pub(crate) fn favorites_wire() -> Value {
    let native = Native::Favorites;
    json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "playlist",
        "title": "Library Songs",
        "artists": [],
        "scope": PRIVATE,
    })
}

pub(crate) fn charts_wire(storefront: &str) -> Value {
    let native = Native::Charts;
    json!({
        "id": native.wire_id(),
        "native": native.encode(),
        "kind": "playlist",
        "title": format!("Top Songs ({})", storefront.to_ascii_uppercase()),
        "artists": [],
        "scope": PUBLIC,
    })
}

pub(crate) fn liked(mut item: Value) -> Value {
    if let Some(m) = item.as_object_mut() {
        m.insert("provider_liked".into(), json!(true));
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_catalog_song_and_promotes_library_song_to_catalog_id() -> Result<(), String> {
        let song = json!({
            "id": "1440857781",
            "type": "songs",
            "attributes": {
                "name": "Midnight Synth",
                "artistName": "Night Glass",
                "albumName": "First Light",
                "durationInMillis": 214_500,
                "isrc": "USRC17607839",
                "trackNumber": 2,
                "discNumber": 1,
                "releaseDate": "2024-03-15",
                "contentRating": "explicit",
                "genreNames": ["Electronic", "Music", "Synthwave"],
                "hasLyrics": true,
                "hasTimeSyncedLyrics": true,
                "audioTraits": ["lossless", "hi-res-lossless"],
                "artwork": {
                    "width": 3000,
                    "height": 3000,
                    "url": "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/{w}x{h}bb.jpg"
                }
            },
            "relationships": {
                "artists": { "data": [{ "id": "262836961", "type": "artists", "attributes": { "name": "Night Glass" } }] },
                "albums": { "data": [{ "id": "1440857780", "type": "albums" }] }
            }
        });
        let mapped = track(&song, None, PUBLIC, "us", None).ok_or("expected mapped track")?;
        assert_eq!(mapped.pointer("/id"), Some(&json!("apple~t.1440857781")));
        assert_eq!(mapped.pointer("/isrc"), Some(&json!("USRC17607839")));
        assert_eq!(mapped.pointer("/duration_ms"), Some(&json!(214_500)));
        assert_eq!(
            mapped.pointer("/artists/0/id"),
            Some(&json!("apple~ar.262836961"))
        );
        assert_eq!(
            mapped.pointer("/album_ref"),
            Some(&json!("apple~al.1440857780"))
        );
        assert_eq!(
            mapped.pointer("/genres"),
            Some(&json!(["Electronic", "Synthwave"]))
        );
        assert_eq!(mapped.pointer("/explicit"), Some(&json!(true)));
        assert_eq!(mapped.pointer("/has_synced_lyrics"), Some(&json!(true)));
        assert_eq!(
            mapped.pointer("/art_url"),
            Some(&json!(
                "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/1200x1200bb.jpg"
            ))
        );

        let lib_song = json!({
            "id": "i.abc123",
            "type": "library-songs",
            "attributes": {
                "name": "Midnight Synth",
                "artistName": "Night Glass",
                "playParams": { "id": "i.abc123", "catalogId": "1440857781" }
            },
            "relationships": {
                "catalog": { "data": [song] }
            }
        });
        let promoted =
            track(&lib_song, None, PRIVATE, "kz", None).ok_or("expected promoted track")?;
        assert_eq!(promoted.pointer("/native"), Some(&json!("t.1440857781")));
        assert_eq!(promoted.pointer("/isrc"), Some(&json!("USRC17607839")));
        assert_eq!(promoted.pointer("/scope"), Some(&json!(PRIVATE)));
        Ok(())
    }

    #[test]
    fn strips_html_editorial_notes_and_validates_dates() {
        assert_eq!(
            strip_html("<p>Recorded <i>live</i> &amp; mixed.<br/>Second line.</p>"),
            "Recorded live & mixed.\nSecond line."
        );
        assert_eq!(
            calendar_date("2024-03-15T00:00:00Z").as_deref(),
            Some("2024-03-15")
        );
        assert_eq!(calendar_date("bad-date"), None);
    }
}
