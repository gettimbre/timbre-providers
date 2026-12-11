//! Native ids that address Bandcamp pages, URL mapping, dates and artwork.
//!
//! `ar.{sub}` is an artist or label site, `al.{sub}.{slug}` an album page,
//! `t.{sub}.{slug}` a track page and `t.{sub}.{album}.{n}` the n-th track
//! of an album whose tracks have no page of their own.

pub(crate) const PROVIDER_ID: &str = "bandcamp";
pub(crate) const ART_HOST: &str = "https://f4.bcbits.com/img";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Artist(String),
    Album(String, String),
    Track(String, String),
    AlbumTrack(String, String, u32),
    Collection,
    Wishlist,
}

fn valid_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Native {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw
            .strip_prefix(PROVIDER_ID)
            .and_then(|r| r.strip_prefix('~'))
            .unwrap_or(raw);
        let (kind, rest) = raw.split_once('.')?;
        let parts: Vec<&str> = rest.split('.').collect();
        if !parts.iter().all(|p| valid_part(p)) {
            return None;
        }
        let lower = |s: &str| s.to_ascii_lowercase();
        match (kind, parts.as_slice()) {
            ("pl", ["collection"]) => Some(Self::Collection),
            ("pl", ["wishlist"]) => Some(Self::Wishlist),
            ("ar", [sub]) => Some(Self::Artist(lower(sub))),
            ("al", [sub, slug]) => Some(Self::Album(lower(sub), (*slug).to_owned())),
            ("t", [sub, slug]) => Some(Self::Track(lower(sub), (*slug).to_owned())),
            ("t", [sub, slug, n]) => Some(Self::AlbumTrack(
                lower(sub),
                (*slug).to_owned(),
                n.parse().ok()?,
            )),
            _ => None,
        }
    }

    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Artist(sub) => format!("ar.{sub}"),
            Self::Album(sub, slug) => format!("al.{sub}.{slug}"),
            Self::Track(sub, slug) => format!("t.{sub}.{slug}"),
            Self::AlbumTrack(sub, slug, n) => format!("t.{sub}.{slug}.{n}"),
            Self::Collection => "pl.collection".to_owned(),
            Self::Wishlist => "pl.wishlist".to_owned(),
        }
    }

    /// Page path on the artist site for album and track natives.
    pub(crate) fn page(&self) -> Option<(&str, String)> {
        match self {
            Self::Album(sub, slug) | Self::AlbumTrack(sub, slug, _) => {
                Some((sub, format!("/album/{slug}")))
            }
            Self::Track(sub, slug) => Some((sub, format!("/track/{slug}"))),
            Self::Artist(sub) => Some((sub, "/music".to_owned())),
            Self::Collection | Self::Wishlist => None,
        }
    }
}

pub(crate) fn wire_id(n: &Native) -> String {
    format!("{PROVIDER_ID}~{}", n.encode())
}

/// Subdomain of `https://{sub}.bandcamp.com/...`; custom domains are not addressable.
pub(crate) fn subdomain(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let sub = host.strip_suffix(".bandcamp.com")?;
    valid_part(sub).then(|| sub.to_owned())
}

/// Native of an absolute Bandcamp URL, or of `path` relative to `sub`.
pub(crate) fn native_of_url(url: &str, sub: Option<&str>) -> Option<Native> {
    let (sub, path) = if url.starts_with('/') {
        (sub?.to_owned(), url.to_owned())
    } else {
        let parsed = url::Url::parse(url).ok()?;
        (subdomain(url)?, parsed.path().to_owned())
    };
    let mut segs = path.trim_matches('/').split('/');
    match (segs.next(), segs.next()) {
        (Some("album"), Some(slug)) if valid_part(slug) => {
            Some(Native::Album(sub, slug.to_owned()))
        }
        (Some("track"), Some(slug)) if valid_part(slug) => {
            Some(Native::Track(sub, slug.to_owned()))
        }
        (Some("" | "music") | None, _) => Some(Native::Artist(sub)),
        _ => None,
    }
}

pub(crate) fn permalink(n: &Native) -> Option<String> {
    let (sub, path) = n.page()?;
    let path = if matches!(n, Native::Artist(_)) {
        String::new()
    } else {
        path
    };
    Some(format!("https://{sub}.bandcamp.com{path}"))
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// `15 Mar 2024 00:00:00 GMT` or `2024-03-15...` to `2024-03-15`.
pub(crate) fn calendar_date(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(head) = raw.get(..10)
        && head.len() == 10
        && head.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Some(head.to_owned());
    }
    let mut it = raw.split_whitespace();
    let day: u32 = it.next()?.parse().ok()?;
    let mon = it.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| mon.starts_with(m))? + 1;
    let year: u32 = it.next()?.parse().ok()?;
    ((1..=31).contains(&day) && year > 1000).then(|| format!("{year:04}-{month:02}-{day:02}"))
}

/// `a{art_id}` for release covers, the bare id for band photos.
pub(crate) fn art_key(id: Option<u64>, release: bool) -> Option<String> {
    let id = id.filter(|i| *i > 0)?;
    Some(if release {
        format!("a{id:010}")
    } else {
        format!("{id:010}")
    })
}

/// Original upload (`_0`) for a key from [`art_key`].
pub(crate) fn art_url(key: &str) -> Option<String> {
    let ok = !key.is_empty() && key.len() <= 24 && key.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then(|| format!("{ART_HOST}/{key}_0.jpg"))
}

/// Image id inside a `bcbits.com/img/{a?}{digits}_{n}.jpg` URL.
pub(crate) fn image_id(url: &str) -> Option<(u64, bool)> {
    let tail = url.rsplit_once("/img/")?.1;
    let release = tail.starts_with('a');
    let digits: String = tail
        .trim_start_matches('a')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((digits.parse().ok()?, release))
}

pub(crate) fn whole(v: f64) -> Option<u64> {
    (v.is_finite() && v >= 0.0)
        .then(|| format!("{:.0}", v.round()))
        .and_then(|s| s.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natives_urls_dates_and_art() {
        let al = Native::parse("bandcamp~al.SynthBand.first-light");
        assert_eq!(
            al,
            Some(Native::Album("synthband".into(), "first-light".into()))
        );
        assert_eq!(
            Native::parse("t.x.y.3"),
            Some(Native::AlbumTrack("x".into(), "y".into(), 3))
        );
        assert_eq!(Native::parse("t.x.bad slug"), None);
        assert_eq!(Native::parse("pl.wishlist"), Some(Native::Wishlist));
        assert_eq!(
            native_of_url("https://synthband.bandcamp.com/track/dawn", None),
            Some(Native::Track("synthband".into(), "dawn".into()))
        );
        assert_eq!(
            native_of_url("https://music.example.com/album/x", None),
            None
        );
        assert_eq!(
            native_of_url("/album/x", Some("s")),
            Some(Native::Album("s".into(), "x".into()))
        );
        assert_eq!(
            calendar_date("15 Mar 2024 00:00:00 GMT").as_deref(),
            Some("2024-03-15")
        );
        assert_eq!(
            calendar_date("2021-01-02T00:00:00Z").as_deref(),
            Some("2021-01-02")
        );
        assert_eq!(art_key(Some(123), true).as_deref(), Some("a0000000123"));
        assert_eq!(
            art_url("a0000000123").as_deref(),
            Some("https://f4.bcbits.com/img/a0000000123_0.jpg")
        );
        assert_eq!(
            image_id("https://f4.bcbits.com/img/a0042_10.jpg"),
            Some((42, true))
        );
        assert_eq!(whole(201.4), Some(201));
    }
}
