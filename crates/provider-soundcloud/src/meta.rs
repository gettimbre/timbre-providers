//! Rich item metadata shared by track and set items: tags, credits with
//! roles, calendar dates, audio formats and counters.

use crate::model::{ScExtra, ScTrack, ScTranscoding, ScUser, is_he_aac_mime, preset_kbps};
use serde_json::{Map, Value, json};

pub(crate) fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// `2018-11-30T00:00:00Z` and `2018/11/30 00:00:00 +0000` both become
/// `2018-11-30`; anything else is dropped.
pub(crate) fn calendar_date(raw: &str) -> Option<String> {
    let head = raw.trim().get(..10)?.replace('/', "-");
    let parts: Vec<&str> = head.split('-').collect();
    let ok = parts.len() == 3
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then_some(head)
}

/// `tag_list` is space separated with multi-word tags in double quotes.
pub(crate) fn parse_tags(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let (tag, tail) = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split_once('"').unwrap_or((quoted, ""))
        } else {
            rest.split_once(char::is_whitespace).unwrap_or((rest, ""))
        };
        let tag = tag.trim();
        if !tag.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            out.push(tag.to_owned());
        }
        rest = tail.trim_start();
    }
    out
}

pub(crate) fn slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let mut out = String::with_capacity(s.len());
    for part in s.split('-').filter(|p| !p.is_empty()) {
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(part);
    }
    out
}

/// Credit id for a publisher artist string that has no `SoundCloud` user.
pub(crate) fn publisher_artist_id(name: &str) -> String {
    format!("soundcloud~a.{}", slug(name))
}

pub(crate) fn user_credit(u: &ScUser, role: &str) -> Value {
    json!({ "id": format!("soundcloud~u.{}", u.id), "name": u.username, "role": role })
}

const FEAT: [&str; 5] = [" feat. ", " feat ", " ft. ", " featuring ", " ft "];

fn split_feat(raw: &str) -> (&str, Option<&str>) {
    let lower = raw.to_lowercase();
    FEAT.iter()
        .filter_map(|m| lower.find(m).map(|i| (i, m.len())))
        .min_by_key(|(i, _)| *i)
        .and_then(|(i, n)| Some((raw.get(..i)?, raw.get(i + n..))))
        .unwrap_or((raw, None))
}

fn featured_names(raw: &str) -> Vec<String> {
    raw.split([',', '&'])
        .flat_map(|p| p.split(" and "))
        .map(|p| p.trim().trim_end_matches(')').trim())
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Publisher artist (label metadata) first, then `feat.` guests from the
/// artist string or the title; the uploader only when no label credit exists.
pub(crate) fn track_credits(track: &ScTrack) -> Vec<Value> {
    let publisher = non_empty(
        track
            .publisher_metadata
            .as_ref()
            .and_then(|m| m.artist.as_deref()),
    );
    let mut out = Vec::new();
    let mut guests = Vec::new();
    match (publisher, &track.user) {
        (Some(name), _) => {
            let (main, feat) = split_feat(name);
            let main = main.trim();
            out.push(json!({ "id": publisher_artist_id(main), "name": main, "role": "main" }));
            guests.extend(feat.map_or_default(featured_names));
        }
        (None, Some(u)) if !u.username.is_empty() => out.push(user_credit(u, "main")),
        _ => {}
    }
    if let Some(title) = track.title.as_deref()
        && let (_, Some(feat)) = split_feat(&title.replace(['(', '['], " "))
    {
        guests.extend(featured_names(feat.trim_end_matches(']')));
    }
    for g in guests {
        let id = publisher_artist_id(&g);
        if out
            .iter()
            .all(|c| c.get("id").and_then(Value::as_str) != Some(id.as_str()))
        {
            out.push(json!({ "id": id, "name": g, "role": "featured" }));
        }
    }
    out
}

/// Formats the plugin can actually serve, best first.
pub(crate) fn formats(transcodings: &[ScTranscoding]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for tc in transcodings.iter().filter(|t| !t.snipped) {
        let mime = tc.format.mime_type.to_ascii_lowercase();
        let base = mime.split(';').next().unwrap_or("").trim();
        let (codec, default) = match tc.format.protocol.as_str() {
            "hls" if base == "audio/mp4" && !is_he_aac_mime(&mime) => ("aac", 160),
            "hls" | "progressive" if base == "audio/mpeg" => ("mp3", 128),
            _ => continue,
        };
        let kbps = preset_kbps(&tc.preset).unwrap_or(default);
        let seen = out.iter().any(|f| {
            f.get("codec") == Some(&json!(codec)) && f.get("bitrate_kbps") == Some(&json!(kbps))
        });
        if !seen {
            out.push(json!({
                "codec": codec, "bitrate_kbps": kbps, "sample_rate_hz": 44_100, "lossless": false
            }));
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.get("bitrate_kbps").and_then(Value::as_u64)));
    out
}

/// Genres, tags, counters, links and label from the shared catalog fields.
pub(crate) fn extra_fields(extra: &ScExtra, out: &mut Map<String, Value>) {
    let genres: Vec<String> =
        non_empty(extra.genre.as_deref()).map_or_default(|g| vec![g.to_owned()]);
    let tags: Vec<String> = extra
        .tag_list
        .as_deref()
        .map_or_default(parse_tags)
        .into_iter()
        .filter(|t| !genres.iter().any(|g| g.eq_ignore_ascii_case(t)))
        .collect();
    let mut put = |k: &str, v: Value| {
        if !v.is_null() {
            out.insert(k.to_owned(), v);
        }
    };
    if !genres.is_empty() {
        put("genres", json!(genres));
    }
    if !tags.is_empty() {
        put("tags", json!(tags));
    }
    put(
        "description",
        json!(non_empty(extra.description.as_deref())),
    );
    put(
        "permalink_url",
        json!(non_empty(extra.permalink_url.as_deref())),
    );
    put("like_count", json!(extra.likes_count));
    put("play_count", json!(extra.playback_count));
    put("label", json!(non_empty(extra.label_name.as_deref())));
    let bpm = extra
        .bpm
        .filter(|b| b.is_finite() && *b > 0.0 && *b < 1000.0)
        .and_then(|b| format!("{:.0}", b.round()).parse::<u64>().ok());
    put("bpm", json!(bpm));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_dates_and_feat_split() {
        assert_eq!(
            parse_tags(r#"house "deep house" House  techno"#),
            ["house", "deep house", "techno"]
        );
        assert_eq!(
            calendar_date("2018/11/30 00:00:00 +0000").as_deref(),
            Some("2018-11-30")
        );
        assert_eq!(
            calendar_date("2018-11-30T00:00:00Z").as_deref(),
            Some("2018-11-30")
        );
        assert_eq!(calendar_date("soon"), None);
        assert_eq!(
            split_feat("Main feat. Guest A & Guest B"),
            ("Main", Some("Guest A & Guest B"))
        );
        assert_eq!(featured_names("Guest A & Guest B)"), ["Guest A", "Guest B"]);
        assert_eq!(slug("  Real  Performer!! "), "real-performer");
    }
}
