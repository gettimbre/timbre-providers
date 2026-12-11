//! Qobuz track, album, artist and playlist JSON into Metadata v2 wire items.

use crate::model::{
    FAVORITES, LADDER, art_key, art_url, best_image, float, id_of, khz_to_hz, num, text,
};
use serde_json::{Map, Value, json};

pub(crate) const PUBLIC: &str = "public";
pub(crate) const PRIVATE: &str = "account";
pub(crate) const PREVIEW_MS: u64 = 30_000;
const PERMALINK: &str = "https://open.qobuz.com";

pub(crate) struct Art<'a> {
    pub(crate) base: &'a str,
}

fn finish(v: Value) -> Value {
    match v {
        Value::Object(mut m) => {
            m.retain(|_, x| !x.is_null() && x.as_array().is_none_or(|a| !a.is_empty()));
            Value::Object(m)
        }
        other => other,
    }
}

fn put_art(m: &mut Map<String, Value>, art: &Art<'_>, src: Option<&str>) {
    if let Some(key) = src.and_then(art_key) {
        m.insert("art_url".into(), json!(art_url(art.base, &key)));
        m.insert("art_key".into(), json!(key));
    }
}

/// `YYYY-MM-DD`, `YYYY-MM` or `YYYY` only.
pub(crate) fn calendar_date(raw: &str) -> Option<String> {
    let head = raw.trim().get(..10.min(raw.trim().len()))?;
    let parts: Vec<&str> = head.split('-').collect();
    let ok = (1..=3).contains(&parts.len())
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| head.to_owned())
}

pub(crate) fn strip_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('<') {
        out.push_str(rest.get(..i).unwrap_or_default());
        let tail = rest.get(i..).unwrap_or_default();
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        let tag = tail.get(..end).unwrap_or_default().to_ascii_lowercase();
        if tag.starts_with("<br") || tag.starts_with("<p") || tag.starts_with("</p") {
            out.push('\n');
        }
        rest = tail.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let lines: Vec<&str> = decoded
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

fn genres(album: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let leaf = album
        .get("genres_list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|g| g.rsplit('\u{2192}').next().map(str::trim));
    for g in text(album, "/genre/name").into_iter().chain(leaf) {
        if !g.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(g)) {
            out.push(g.to_owned());
        }
    }
    out
}

/// Every tier the source can deliver, best first.
pub(crate) fn formats(v: &Value) -> Vec<Value> {
    let bits = num(v, "/maximum_bit_depth").unwrap_or(16);
    let rate = float(v, "/maximum_sampling_rate")
        .and_then(khz_to_hz)
        .unwrap_or(44_100);
    let mut out = Vec::new();
    if bits >= 24 && rate > 44_100 {
        out.push(
            json!({ "codec": "flac", "bit_depth": 24, "sample_rate_hz": rate, "lossless": true }),
        );
    }
    out.push(
        json!({ "codec": "flac", "bit_depth": 16, "sample_rate_hz": 44_100, "lossless": true }),
    );
    out.push(
        json!({ "codec": "mp3", "bitrate_kbps": 320, "sample_rate_hz": 44_100, "lossless": false }),
    );
    out
}

fn playable(v: &Value) -> Vec<&'static str> {
    let bits = num(v, "/maximum_bit_depth").unwrap_or(16);
    let rate = float(v, "/maximum_sampling_rate")
        .and_then(khz_to_hz)
        .unwrap_or(44_100);
    LADDER
        .iter()
        .filter(|t| match t.id {
            27 => bits >= 24 && rate > 96_000,
            7 => bits >= 24 && rate > 44_100,
            _ => true,
        })
        .map(|t| t.label)
        .collect()
}

fn artist_credit(v: &Value, role: &str) -> Option<Value> {
    let id = id_of(v)?;
    let name = text(v, "/name")?;
    Some(json!({ "id": format!("qobuz~ar.{id}"), "name": name, "role": role }))
}

/// Performer first, then `FeaturedArtist` names from the `performers` credit string.
fn track_credits(t: &Value, album: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = t
        .get("performer")
        .and_then(|p| artist_credit(p, "main"))
        .or_else(|| album.get("artist").and_then(|a| artist_credit(a, "main")))
        .into_iter()
        .collect();
    for entry in text(t, "/performers").unwrap_or_default().split(" - ") {
        let mut parts = entry.split(',').map(str::trim);
        let name = parts.next().unwrap_or_default();
        if name.is_empty() || !parts.any(|r| r.eq_ignore_ascii_case("FeaturedArtist")) {
            continue;
        }
        if out
            .iter()
            .all(|c| c.get("name").and_then(Value::as_str) != Some(name))
        {
            let slug: String = name
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            out.push(json!({ "id": format!("qobuz~ar.x-{}", slug.trim_matches('-')), "name": name, "role": "featured" }));
        }
    }
    out
}

pub(crate) fn track(t: &Value, ctx: Option<&Value>, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(t)?;
    let album = t
        .get("album")
        .filter(|a| a.is_object())
        .or(ctx)
        .unwrap_or(&Value::Null);
    let title = match (text(t, "/title"), text(t, "/version")) {
        (Some(title), Some(v)) => format!("{title} ({v})"),
        (Some(title), None) => title.to_owned(),
        _ => return None,
    };
    let full_ms = num(t, "/duration").map(|s| s * 1000);
    let streamable = t.get("streamable").and_then(Value::as_bool).unwrap_or(true);
    let sample = t
        .get("sampleable")
        .or_else(|| t.get("previewable"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let preview = !streamable && sample;
    let source = if t.get("maximum_bit_depth").is_some() {
        t
    } else {
        album
    };
    let date = text(album, "/release_date_original")
        .or_else(|| text(t, "/release_date_original"))
        .and_then(calendar_date);
    let mut m = Map::new();
    let base = json!({
        "id": format!("qobuz~t.{id}"), "native": format!("t.{id}"), "kind": "track",
        "title": title, "artists": track_credits(t, album),
        "album_ref": id_of(album).map(|a| format!("qobuz~al.{a}")),
        "album_name": text(album, "/title"),
        "duration_ms": if preview { Some(PREVIEW_MS) } else { full_ms },
        "isrc": text(t, "/isrc"), "explicit": t.get("parental_warning").and_then(Value::as_bool),
        "track_number": num(t, "/track_number"), "disc_number": num(t, "/media_number"),
        "year": date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse::<u32>().ok()),
        "release_date": date, "genres": genres(album), "label": text(album, "/label/name"),
        "upc": text(album, "/upc"), "permalink_url": format!("{PERMALINK}/track/{id}"),
        "preview": { "is_preview": preview, "full_duration_ms": full_ms },
        "formats": if streamable { formats(source) } else { Vec::new() },
        "playable_formats": if streamable { playable(source) } else { Vec::new() },
        "delivery": "bytes", "scope": scope
    });
    if let Value::Object(b) = base {
        m.extend(b);
    }
    put_art(&mut m, art, best_image(album));
    Some(finish(Value::Object(m)))
}

pub(crate) fn album(a: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(a)?;
    let date = text(a, "/release_date_original").and_then(calendar_date);
    let artists: Vec<Value> = a
        .get("artists")
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
        .map_or_else(
            || {
                a.get("artist")
                    .and_then(|x| artist_credit(x, "main"))
                    .into_iter()
                    .collect()
            },
            |l| l.iter().filter_map(|x| artist_credit(x, "main")).collect(),
        );
    let kind = text(a, "/release_type")
        .or_else(|| text(a, "/product_type"))
        .map(str::to_lowercase);
    let mut m = Map::new();
    let base = json!({
        "id": format!("qobuz~al.{id}"), "native": format!("al.{id}"), "kind": "album",
        "title": text(a, "/title")?, "artists": artists,
        "duration_ms": num(a, "/duration").map(|s| s * 1000),
        "explicit": a.get("parental_warning").and_then(Value::as_bool),
        "year": date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse::<u32>().ok()),
        "release_date": date, "genres": genres(a), "label": text(a, "/label/name"),
        "upc": text(a, "/upc"), "album_type": kind, "track_count": num(a, "/tracks_count"),
        "description": text(a, "/description").map(strip_html).filter(|d| !d.is_empty()),
        "permalink_url": format!("{PERMALINK}/album/{id}"),
        "formats": formats(a), "delivery": "bytes", "scope": scope
    });
    if let Value::Object(b) = base {
        m.extend(b);
    }
    put_art(&mut m, art, best_image(a));
    Some(finish(Value::Object(m)))
}

pub(crate) fn artist(a: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(a)?;
    let mut m = Map::new();
    let base = json!({
        "id": format!("qobuz~ar.{id}"), "native": format!("ar.{id}"), "kind": "artist",
        "title": text(a, "/name")?, "artists": [],
        "description": text(a, "/biography/content")
            .or_else(|| text(a, "/biography/summary"))
            .map(strip_html)
            .filter(|d| !d.is_empty()),
        "permalink_url": format!("{PERMALINK}/artist/{id}"),
        "delivery": "bytes", "scope": scope
    });
    if let Value::Object(b) = base {
        m.extend(b);
    }
    put_art(&mut m, art, best_image(a));
    Some(finish(Value::Object(m)))
}

pub(crate) fn playlist(p: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(p)?;
    let mut m = Map::new();
    let base = json!({
        "id": format!("qobuz~pl.{id}"), "native": format!("pl.{id}"), "kind": "playlist",
        "title": text(p, "/name").or_else(|| text(p, "/title"))?, "artists": [],
        "description": text(p, "/description").map(strip_html).filter(|d| !d.is_empty()),
        "track_count": num(p, "/tracks_count"),
        "duration_ms": num(p, "/duration").map(|s| s * 1000),
        "permalink_url": format!("{PERMALINK}/playlist/{id}"),
        "delivery": "bytes", "scope": scope
    });
    if let Value::Object(b) = base {
        m.extend(b);
    }
    put_art(&mut m, art, best_image(p));
    Some(finish(Value::Object(m)))
}

/// Public lists are shared; anything private or unknown stays on the account.
pub(crate) fn playlist_scope(p: &Value) -> &'static str {
    if p.get("is_public").and_then(Value::as_bool) == Some(true) {
        PUBLIC
    } else {
        PRIVATE
    }
}

pub(crate) fn favorites_wire() -> Value {
    json!({
        "id": format!("qobuz~pl.{FAVORITES}"), "native": format!("pl.{FAVORITES}"),
        "kind": "playlist", "title": "Favorite Tracks", "artists": [],
        "delivery": "bytes", "scope": PRIVATE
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
    fn dates_html_and_credits() {
        assert_eq!(calendar_date("2013-05-17").as_deref(), Some("2013-05-17"));
        assert_eq!(calendar_date("2013"), Some("2013".into()));
        assert_eq!(calendar_date("17/05/2013"), None);
        assert_eq!(strip_html("<p>Hi &amp; bye</p><br/>Next"), "Hi & bye\nNext");
        let t = json!({ "performer": { "id": 1, "name": "Main" },
            "performers": "Main, MainArtist - Guest One, FeaturedArtist, Vocals - Eng, Engineer" });
        let c = track_credits(&t, &Value::Null);
        assert_eq!(c.len(), 2);
        assert_eq!(
            c.get(1).and_then(|x| x.get("role")),
            Some(&json!("featured"))
        );
    }
}
