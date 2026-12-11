//! Native entity ids (`t.` / `al.` / `ar.` / `pl.`) and size-independent
//! artwork keys for `lh3` / `yt3` / `i.ytimg.com` thumbnails.

use url::Url;

pub(crate) const PROVIDER_ID: &str = "ytm";
/// Liked Music is the `LM` system playlist.
pub(crate) const LIKED_ID: &str = "LM";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Track(String),
    Album(String),
    Artist(String),
    Playlist(String),
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Native {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.strip_prefix("ytm~").unwrap_or(s);
        let (tag, id) = s.split_once('.')?;
        if !valid_id(id) {
            return None;
        }
        let id = id.to_owned();
        match tag {
            "t" if id.len() == 11 => Some(Self::Track(id)),
            "al" => Some(Self::Album(id)),
            "ar" => Some(Self::Artist(id)),
            "pl" => Some(Self::Playlist(
                id.strip_prefix("VL").unwrap_or(&id).to_owned(),
            )),
            _ => None,
        }
    }

    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Track(id) => format!("t.{id}"),
            Self::Album(id) => format!("al.{id}"),
            Self::Artist(id) => format!("ar.{id}"),
            Self::Playlist(id) => format!("pl.{id}"),
        }
    }

    pub(crate) fn wire_id(&self) -> String {
        format!("{PROVIDER_ID}~{}", self.encode())
    }
}

/// Album playlists (`OLAK5uy_`) and editorial mixes are catalog data; any
/// other playlist is personal until its header proves otherwise.
pub(crate) fn is_catalog_playlist(id: &str) -> bool {
    id.starts_with("OLAK5uy_") || id.starts_with("RDCLAK")
}

/// `lh3/<path>`, `yt3/<path>`, `yt3g/<path>` or `vi/<videoId>`.
pub(crate) fn art_key(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let path = url.path().trim_start_matches('/');
    let stem = path.split_once('=').map_or(path, |(p, _)| p);
    let key = match url.host_str()? {
        "lh3.googleusercontent.com" => format!("lh3/{stem}"),
        "yt3.ggpht.com" => format!("yt3/{stem}"),
        "yt3.googleusercontent.com" => format!("yt3g/{stem}"),
        "i.ytimg.com" | "i9.ytimg.com" => {
            let id = path.strip_prefix("vi/")?.split('/').next()?;
            valid_id(id).then(|| format!("vi/{id}"))?
        }
        _ => return None,
    };
    valid_key(&key).then_some(key)
}

fn valid_key(key: &str) -> bool {
    !key.contains("..")
        && key.len() <= 512
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

/// Largest rendition of a keyed artwork.
pub(crate) fn art_url(key: &str) -> Option<String> {
    if !valid_key(key) {
        return None;
    }
    let (kind, rest) = key.split_once('/')?;
    Some(match kind {
        "lh3" => format!("https://lh3.googleusercontent.com/{rest}=w1200-h1200-l90-rj"),
        "yt3" => format!("https://yt3.ggpht.com/{rest}=s1200"),
        "yt3g" => format!("https://yt3.googleusercontent.com/{rest}=s1200"),
        "vi" if valid_id(rest) => format!("https://i.ytimg.com/vi/{rest}/hqdefault.jpg"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natives_round_trip_and_reject_junk() {
        assert_eq!(
            Native::parse("ytm~t.AAAAAAAAAA1"),
            Some(Native::Track("AAAAAAAAAA1".into()))
        );
        assert_eq!(Native::parse("t.short"), None);
        assert_eq!(
            Native::parse("pl.VLPLabc_def"),
            Some(Native::Playlist("PLabc_def".into()))
        );
        assert_eq!(Native::parse("al.MPRE../x"), None);
        assert_eq!(
            Native::Album("MPREb_x1".into()).wire_id(),
            "ytm~al.MPREb_x1"
        );
    }

    #[test]
    fn art_keys_drop_size_suffixes() {
        let k = art_key("https://lh3.googleusercontent.com/abc_DEF-1=w60-h60-l90-rj");
        assert_eq!(k.as_deref(), Some("lh3/abc_DEF-1"));
        assert_eq!(
            art_url("lh3/abc_DEF-1").as_deref(),
            Some("https://lh3.googleusercontent.com/abc_DEF-1=w1200-h1200-l90-rj")
        );
        assert_eq!(
            art_key("https://i.ytimg.com/vi/AAAAAAAAAA1/sddefault.jpg").as_deref(),
            Some("vi/AAAAAAAAAA1")
        );
        assert_eq!(art_key("https://evil.example/x.jpg"), None);
        assert_eq!(art_url("lh3/../x"), None);
    }
}
