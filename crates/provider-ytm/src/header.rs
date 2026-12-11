//! Browse page headers (album, artist, playlist) including the owner's
//! editable playlist header and its privacy.

use crate::parse::{best_art, find_key, meta, runs, text};
use serde_json::Value;

/// The owner's editable header wraps a plain one, so it is checked first.
const HEADER_KEYS: [&str; 5] = [
    "musicEditablePlaylistDetailHeaderRenderer",
    "musicResponsiveHeaderRenderer",
    "musicDetailHeaderRenderer",
    "musicImmersiveHeaderRenderer",
    "musicVisualHeaderRenderer",
];
#[derive(Clone, Debug, Default)]
pub(crate) struct Header {
    pub(crate) title: String,
    pub(crate) artists: Vec<(Option<String>, String)>,
    pub(crate) year: Option<u32>,
    pub(crate) type_label: Option<String>,
    pub(crate) art_key: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) counts: Vec<String>,
    pub(crate) editable: bool,
    pub(crate) privacy: Option<String>,
    pub(crate) subscribers: Option<u64>,
}

pub(crate) fn header(root: &Value) -> Option<Header> {
    let (key, h) = HEADER_KEYS
        .iter()
        .find_map(|k| find_key(root, k, 0).map(|h| (*k, h)))?;
    let editable = key == "musicEditablePlaylistDetailHeaderRenderer";
    let privacy = editable
        .then(|| {
            find_key(h, "privacy", 0)
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .flatten();
    let h = if editable {
        find_key(h, "musicResponsiveHeaderRenderer", 0)
            .or_else(|| find_key(h, "musicDetailHeaderRenderer", 0))
            .unwrap_or(h)
    } else {
        h
    };
    let mut all = runs(h.get("straplineTextOne"));
    all.extend(runs(h.get("subtitle")));
    let m = meta(&all);
    let description = h
        .get("description")
        .map(|d| {
            let direct = text(Some(d));
            if direct.is_empty() {
                text(find_key(d, "description", 0))
            } else {
                direct
            }
        })
        .filter(|s| !s.is_empty());
    let counts = runs(h.get("secondSubtitle"))
        .iter()
        .filter_map(|r| r.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "•")
        .map(str::to_owned)
        .collect();
    Some(Header {
        title: text(h.get("title")),
        artists: m.artists,
        year: m.year,
        type_label: m.type_label,
        art_key: best_art(h.get("thumbnail").or_else(|| h.get("foregroundThumbnail"))),
        description,
        counts,
        editable,
        privacy,
        subscribers: approx_count(&text(find_key(h, "subscriberCountText", 0)), &[]),
    })
}

/// Leading integer of "12 songs" / "1,204 tracks".
pub(crate) fn leading_count(texts: &[String]) -> Option<u64> {
    texts.iter().find_map(|t| {
        let digits: String = t
            .split_whitespace()
            .next()?
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        (!digits.is_empty() && (t.contains("song") || t.contains("track")))
            .then(|| digits.parse().ok())
            .flatten()
    })
}

/// `1.2M plays`, `345K views`, `1,234 subscribers`, bare `12B`. With
/// `words` empty any trailing word is accepted.
pub(crate) fn approx_count(t: &str, words: &[&str]) -> Option<u64> {
    let mut parts = t.split_whitespace();
    let num = parts.next()?;
    let word = parts.next().unwrap_or("");
    if !words.is_empty() && !words.iter().any(|w| word.starts_with(w)) {
        return None;
    }
    let (digits, mult) = match num.chars().last()? {
        'K' | 'k' => (&num[..num.len() - 1], 1_000_u64),
        'M' => (&num[..num.len() - 1], 1_000_000),
        'B' => (&num[..num.len() - 1], 1_000_000_000),
        _ => (num, 1),
    };
    let digits = digits.replace(',', "");
    let (whole, frac) = digits.split_once('.').unwrap_or((&digits, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) || (mult == 1 && !frac.is_empty()) {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let frac_part = frac
        .get(..1)
        .and_then(|d| d.parse::<u64>().ok())
        .unwrap_or(0);
    Some(
        whole
            .saturating_mul(mult)
            .saturating_add(frac_part.saturating_mul(mult / 10)),
    )
}

#[cfg(test)]
mod tests {
    use super::approx_count;

    #[test]
    fn approximate_counts() {
        assert_eq!(
            approx_count("1.2M plays", &["play", "view"]),
            Some(1_200_000)
        );
        assert_eq!(approx_count("345K views", &["play", "view"]), Some(345_000));
        assert_eq!(
            approx_count("1,234 subscribers", &["subscriber"]),
            Some(1234)
        );
        assert_eq!(approx_count("12B", &[]), Some(12_000_000_000));
        assert_eq!(approx_count("Mock User", &[]), None);
        assert_eq!(approx_count("3 songs", &["play"]), None);
    }
}
