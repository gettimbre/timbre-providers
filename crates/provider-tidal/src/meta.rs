//! TIDAL track, album, artist and playlist JSON into Metadata v2 wire items.

use crate::model::{FAVORITES, LADDER, art_key, art_url, float, id_of, max_tier, num, text, whole};
use serde_json::{Map, Value, json};

pub(crate) const PUBLIC: &str = "public";
pub(crate) const PRIVATE: &str = "account";
const PERMALINK: &str = "https://tidal.com/browse";

pub(crate) struct Art<'a> {
    pub(crate) base: &'a str,
}

fn finish(v: Value, art: &Art<'_>, image: Option<(&str, &str)>) -> Value {
    let Value::Object(mut m) = v else { return v };
    if let Some(key) = image.and_then(|(uuid, size)| art_key(uuid, size)) {
        m.insert("art_url".into(), json!(art_url(art.base, &key)));
        m.insert("art_key".into(), json!(key));
    }
    m.retain(|_, x| !x.is_null() && x.as_array().is_none_or(|a| !a.is_empty()));
    Value::Object(m)
}

/// `YYYY-MM-DD`, `YYYY-MM` or `YYYY` only.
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

/// `(P) 2024 Label`, `\u{2117} 2024 Label` or `2024 Label` into `Label`.
pub(crate) fn label_of(copyright: &str) -> Option<String> {
    let mut rest = copyright.trim();
    for sym in ["\u{2117}", "\u{a9}", "(P)", "(C)", "(p)", "(c)"] {
        rest = rest.strip_prefix(sym).unwrap_or(rest).trim_start();
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 4 {
        rest = rest.get(4..).unwrap_or_default().trim_start();
    }
    let rest = rest.trim_start_matches([',', '-', ' ']).trim();
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn role(raw: Option<&str>) -> &'static str {
    match raw.map(str::to_ascii_uppercase).as_deref() {
        Some("FEATURED") => "featured",
        Some("COMPOSER") => "composer",
        Some("PRODUCER") => "producer",
        _ => "main",
    }
}

fn credits(v: &Value) -> Vec<Value> {
    let list = v
        .get("artists")
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
        .cloned()
        .or_else(|| v.get("artist").map(|a| vec![a.clone()]))
        .unwrap_or_default();
    list.iter()
        .filter_map(|a| {
            let id = id_of(a)?;
            let name = text(a, "/name")?;
            Some(json!({ "id": format!("tidal~ar.{id}"), "name": name, "role": role(text(a, "/type")) }))
        })
        .collect()
}

/// Honest tiers up to the best one advertised; sample rate only where fixed.
pub(crate) fn formats(v: &Value) -> Vec<Value> {
    let top = max_tier(v);
    LADDER
        .iter()
        .skip_while(|t| t.label != top.label)
        .map(|t| match t.label {
            "hi_res_lossless" => json!({ "codec": "flac", "bit_depth": 24, "lossless": true }),
            "lossless" => {
                json!({ "codec": "flac", "bit_depth": 16, "sample_rate_hz": 44_100, "lossless": true })
            }
            _ => json!({ "codec": "aac", "bitrate_kbps": t.nominal_kbps, "lossless": false }),
        })
        .collect()
}

fn playable(v: &Value) -> Vec<&'static str> {
    let top = max_tier(v);
    LADDER
        .iter()
        .skip_while(|t| t.label != top.label)
        .map(|t| t.label)
        .collect()
}

/// `key` + `keyScale` (`FSharp`, `MINOR`) into `F# minor`.
fn musical_key(t: &Value) -> Option<String> {
    let key = text(t, "/key").filter(|k| !k.eq_ignore_ascii_case("unknown"))?;
    let key = key.replace("Sharp", "#").replace("Flat", "b");
    Some(
        match text(t, "/keyScale").filter(|s| !s.eq_ignore_ascii_case("unknown")) {
            Some(scale) => format!("{key} {}", scale.to_ascii_lowercase()),
            None => key,
        },
    )
}

fn loudness(v: &Value) -> Option<Value> {
    let gain = float(v, "/replayGain");
    let peak = float(v, "/peak");
    if gain.is_none() && peak.is_none() {
        return None;
    }
    let mut m = Map::new();
    if let Some(g) = gain {
        m.insert("replay_gain_db".into(), json!(g));
    }
    if let Some(p) = peak {
        m.insert("peak".into(), json!(p));
    }
    Some(Value::Object(m))
}

fn year(date: Option<&str>) -> Option<u32> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

pub(crate) fn track(t: &Value, ctx: Option<&Value>, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(t)?;
    let own = t.get("album").filter(|a| a.is_object());
    let album = ctx.or(own).unwrap_or(&Value::Null);
    let title = match (text(t, "/title"), text(t, "/version")) {
        (Some(title), Some(v)) if !title.contains(v) => format!("{title} ({v})"),
        (Some(title), _) => title.to_owned(),
        _ => return None,
    };
    let date = text(album, "/releaseDate")
        .or_else(|| text(t, "/streamStartDate"))
        .and_then(calendar_date);
    let copyright = text(album, "/copyright").or_else(|| text(t, "/copyright"));
    let streamable = t
        .get("allowStreaming")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let v = json!({
        "id": format!("tidal~t.{id}"), "native": format!("t.{id}"), "kind": "track",
        "title": title, "artists": credits(t),
        "album_ref": id_of(album).map(|a| format!("tidal~al.{a}")),
        "album_name": text(album, "/title"),
        "duration_ms": num(t, "/duration").map(|s| s * 1000),
        "isrc": text(t, "/isrc"), "explicit": t.get("explicit").and_then(Value::as_bool),
        "track_number": num(t, "/trackNumber"), "disc_number": num(t, "/volumeNumber"),
        "year": year(date.as_deref()), "release_date": date,
        "label": copyright.and_then(label_of), "upc": text(album, "/upc"),
        "bpm": float(t, "/bpm").filter(|b| *b > 0.0).and_then(whole),
        "musical_key": musical_key(t), "loudness": loudness(t),
        "permalink_url": format!("{PERMALINK}/track/{id}"),
        "formats": if streamable { formats(t) } else { Vec::new() },
        "playable_formats": if streamable { playable(t) } else { Vec::new() },
        "delivery": "bytes", "scope": scope
    });
    let cover = text(album, "/cover").or_else(|| text(t, "/album/cover"));
    Some(finish(v, art, cover.map(|c| (c, "1280x1280"))))
}

pub(crate) fn album(a: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(a)?;
    let date = text(a, "/releaseDate").and_then(calendar_date);
    let v = json!({
        "id": format!("tidal~al.{id}"), "native": format!("al.{id}"), "kind": "album",
        "title": text(a, "/title")?, "artists": credits(a),
        "duration_ms": num(a, "/duration").map(|s| s * 1000),
        "explicit": a.get("explicit").and_then(Value::as_bool),
        "year": year(date.as_deref()), "release_date": date,
        "label": text(a, "/copyright").and_then(label_of), "upc": text(a, "/upc"),
        "album_type": text(a, "/type").map(str::to_ascii_lowercase),
        "track_count": num(a, "/numberOfTracks"),
        "permalink_url": format!("{PERMALINK}/album/{id}"),
        "formats": formats(a), "delivery": "bytes", "scope": scope
    });
    Some(finish(v, art, text(a, "/cover").map(|c| (c, "1280x1280"))))
}

pub(crate) fn artist(a: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = id_of(a)?;
    let v = json!({
        "id": format!("tidal~ar.{id}"), "native": format!("ar.{id}"), "kind": "artist",
        "title": text(a, "/name")?, "artists": [],
        "permalink_url": format!("{PERMALINK}/artist/{id}"),
        "delivery": "bytes", "scope": scope
    });
    Some(finish(v, art, text(a, "/picture").map(|c| (c, "750x750"))))
}

pub(crate) fn playlist(p: &Value, scope: &str, art: &Art<'_>) -> Option<Value> {
    let id = text(p, "/uuid")?.to_ascii_lowercase();
    let v = json!({
        "id": format!("tidal~pl.{id}"), "native": format!("pl.{id}"), "kind": "playlist",
        "title": text(p, "/title")?, "artists": [],
        "description": text(p, "/description"),
        "track_count": num(p, "/numberOfTracks"),
        "duration_ms": num(p, "/duration").map(|s| s * 1000),
        "permalink_url": format!("{PERMALINK}/playlist/{id}"),
        "delivery": "bytes", "scope": scope
    });
    let image = text(p, "/squareImage")
        .map(|i| (i, "1080x1080"))
        .or_else(|| text(p, "/image").map(|i| (i, "1080x720")));
    Some(finish(v, art, image))
}

/// Editorial and public lists are shared; anything else stays on the account.
pub(crate) fn playlist_scope(p: &Value) -> &'static str {
    let public = p.get("publicPlaylist").and_then(Value::as_bool) == Some(true)
        || text(p, "/type").is_some_and(|t| t.eq_ignore_ascii_case("EDITORIAL"));
    if public { PUBLIC } else { PRIVATE }
}

pub(crate) fn favorites_wire() -> Value {
    json!({
        "id": format!("tidal~pl.{FAVORITES}"), "native": format!("pl.{FAVORITES}"),
        "kind": "playlist", "title": "My Tracks", "artists": [],
        "delivery": "bytes", "scope": PRIVATE
    })
}

pub(crate) fn liked(mut item: Value) -> Value {
    if let Some(m) = item.as_object_mut() {
        m.insert("provider_liked".into(), json!(true));
    }
    item
}

/// `[wimpLink artistId="1"]Name[/wimpLink]` and similar markup into plain text.
pub(crate) fn strip_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('[') {
        out.push_str(rest.get(..i).unwrap_or_default());
        let tail = rest.get(i..).unwrap_or_default();
        let end = tail.find(']').map_or(tail.len(), |e| e + 1);
        rest = tail.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    let cleaned = out.replace("<br/>", "\n").replace("<br>", "\n");
    let lines: Vec<&str> = cleaned
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_keys_and_markup() {
        assert_eq!(
            label_of("\u{2117} 2024 Synth Label").as_deref(),
            Some("Synth Label")
        );
        assert_eq!(label_of("(P) 2019, Other Co").as_deref(), Some("Other Co"));
        assert_eq!(label_of("2024"), None);
        let t = json!({ "key": "FSharp", "keyScale": "MINOR" });
        assert_eq!(musical_key(&t).as_deref(), Some("F# minor"));
        assert_eq!(musical_key(&json!({ "key": "UNKNOWN" })), None);
        assert_eq!(
            strip_markup("Born in [wimpLink artistId=\"5\"]Oslo Crew[/wimpLink].<br/>Next"),
            "Born in Oslo Crew.\nNext"
        );
        assert_eq!(
            calendar_date("2024-03-15T00:00:00.000+0000").as_deref(),
            Some("2024-03-15")
        );
        assert_eq!(role(Some("FEATURED")), "featured");
    }
}
