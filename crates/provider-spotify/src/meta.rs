//! Normalizers for the host's extended metadata keys: calendar dates cut to
//! the precision Spotify reports, plain-text playlist descriptions, the Ogg
//! Vorbis renditions the audio path can serve, and credit roles.

use serde_json::{Value, json};

/// `("2024-05-17", "month")` -> `2024-05`. Spotify sometimes pads a
/// year-precision date to `1981-01-01`; the precision decides.
pub(crate) fn release_date(raw: Option<&str>, precision: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    let keep = match precision {
        Some("year") => 1,
        Some("month") => 2,
        _ => 3,
    };
    let parts: Vec<&str> = raw.split('-').take(keep).collect();
    let widths = [4, 2, 2];
    let ok = !parts.is_empty()
        && parts
            .iter()
            .zip(widths)
            .all(|(p, w)| p.len() == w && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| parts.join("-"))
}

/// Spotify playlist descriptions carry `<a href=..>` tags and HTML entities.
pub(crate) fn plain_text(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let decoded = decode_entities(&out);
    let text = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(rest.get(..at).unwrap_or_default());
        let tail = rest.get(at..).unwrap_or_default();
        let Some(end) = tail.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = tail.get(1..).unwrap_or_default();
            continue;
        };
        let name = tail.get(1..end).unwrap_or_default();
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        if let Some(c) = decoded {
            out.push(c);
            rest = tail.get(end + 1..).unwrap_or_default();
        } else {
            out.push('&');
            rest = tail.get(1..).unwrap_or_default();
        }
    }
    out.push_str(rest);
    out
}

/// Renditions the librespot source picks from, best first.
pub(crate) fn formats() -> Value {
    json!(
        [320, 160, 96]
            .iter()
            .map(|kbps| json!({
                "codec": "vorbis", "container": "ogg", "bitrate_kbps": kbps,
                "sample_rate_hz": 44_100, "channels": 2, "lossless": false
            }))
            .collect::<Vec<_>>()
    )
}

/// Track credits: album artists and the first track artist are `main`, the
/// rest `featured`.
pub(crate) fn role(index: usize, id: Option<&str>, album_artists: &[Option<&str>]) -> &'static str {
    if index == 0 || (id.is_some() && album_artists.contains(&id)) {
        "main"
    } else {
        "featured"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_follow_precision() {
        assert_eq!(
            release_date(Some("2024-05-17"), Some("day")).as_deref(),
            Some("2024-05-17")
        );
        assert_eq!(
            release_date(Some("1981-01-01"), Some("year")).as_deref(),
            Some("1981")
        );
        assert_eq!(
            release_date(Some("1999-03"), Some("month")).as_deref(),
            Some("1999-03")
        );
        assert_eq!(
            release_date(Some("0000"), Some("year")).as_deref(),
            Some("0000")
        );
        assert_eq!(release_date(Some("soon"), None), None);
        assert_eq!(release_date(None, Some("day")), None);
    }

    #[test]
    fn descriptions_lose_markup() {
        let raw = r#"Fresh <a href="spotify:playlist:x">picks</a> &amp; more &#x27;24&#39; &bogus"#;
        assert_eq!(
            plain_text(raw).as_deref(),
            Some("Fresh picks & more '24' &bogus")
        );
        assert_eq!(plain_text("  <b></b> "), None);
    }

    #[test]
    fn roles_prefer_album_artists() {
        let album = [Some("a1")];
        assert_eq!(role(0, Some("x"), &album), "main");
        assert_eq!(role(1, Some("a1"), &album), "main");
        assert_eq!(role(1, Some("g1"), &album), "featured");
    }
}
