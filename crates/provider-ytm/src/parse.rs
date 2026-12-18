//! Shape-tolerant extraction from `InnerTube` responses. Item renderers are
//! found by walking the tree, so shelf, grid, carousel and continuation
//! layouts all yield the same `Item`s in document order.

use crate::model::art_key;
use serde_json::Value;

const MAX_DEPTH: usize = 96;
const ITEM_KEYS: [&str; 3] = [
    "musicResponsiveListItemRenderer",
    "musicTwoRowItemRenderer",
    "playlistPanelVideoRenderer",
];
const TYPE_LABELS: [&str; 9] = [
    "Song", "Video", "Episode", "Album", "Single", "EP", "Artist", "Playlist", "Profile",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub(crate) kind: Kind,
    pub(crate) id: String,
    pub(crate) title: String,
    /// `(browse id, name)`; id-less credits come from plain text.
    pub(crate) artists: Vec<(Option<String>, String)>,
    pub(crate) album: Option<(String, String)>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) year: Option<u32>,
    pub(crate) art_key: Option<String>,
    pub(crate) explicit: bool,
    pub(crate) index: Option<u32>,
    pub(crate) type_label: Option<String>,
    pub(crate) extra: Vec<String>,
}

pub(crate) fn text(v: Option<&Value>) -> String {
    let Some(v) = v else { return String::new() };
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return s.to_owned();
    }
    v.get("runs")
        .and_then(Value::as_array)
        .map_or_default(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .collect()
        })
}

pub(crate) fn runs(v: Option<&Value>) -> Vec<&Value> {
    v.and_then(|v| v.get("runs"))
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().collect())
}

fn browse(v: &Value) -> Option<(String, String)> {
    let b = v.pointer("/navigationEndpoint/browseEndpoint")?;
    let id = b.get("browseId")?.as_str()?.to_owned();
    let page = b
        .pointer("/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Some((id, page))
}

fn kind_of(id: &str, page: &str) -> Option<Kind> {
    match page {
        "MUSIC_PAGE_TYPE_ALBUM" | "MUSIC_PAGE_TYPE_AUDIOBOOK" => Some(Kind::Album),
        "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL" => Some(Kind::Artist),
        "MUSIC_PAGE_TYPE_PLAYLIST" => Some(Kind::Playlist),
        _ if id.starts_with("MPRE") => Some(Kind::Album),
        _ if id.starts_with("UC") => Some(Kind::Artist),
        _ if id.starts_with("VL") => Some(Kind::Playlist),
        _ => None,
    }
}

pub(crate) fn find_key<'a>(v: &'a Value, key: &str, depth: usize) -> Option<&'a Value> {
    if depth > MAX_DEPTH {
        return None;
    }
    match v {
        Value::Object(m) => m
            .get(key)
            .or_else(|| m.values().find_map(|c| find_key(c, key, depth + 1))),
        Value::Array(a) => a.iter().find_map(|c| find_key(c, key, depth + 1)),
        _ => None,
    }
}

pub(crate) fn duration_ms(s: &str) -> Option<u64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || p.len() > 2) {
        return None;
    }
    parts
        .iter()
        .try_fold(0_u64, |acc, p| Some(acc * 60 + p.parse::<u64>().ok()?))
        .map(|secs| secs * 1000)
}

fn year(s: &str) -> Option<u32> {
    let t = s.trim();
    (t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()))
        .then(|| t.parse().ok())
        .flatten()
}

pub(crate) fn best_art(v: Option<&Value>) -> Option<String> {
    let thumbs = find_key(v?, "thumbnails", 0)?.as_array()?;
    thumbs
        .iter()
        .max_by_key(|t| t.get("width").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|t| t.get("url")?.as_str())
        .and_then(art_key)
}

#[derive(Default)]
pub(crate) struct Meta {
    pub(crate) artists: Vec<(Option<String>, String)>,
    pub(crate) album: Option<(String, String)>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) year: Option<u32>,
    pub(crate) type_label: Option<String>,
    pub(crate) plain: Vec<String>,
}

pub(crate) fn meta(all: &[&Value]) -> Meta {
    let mut m = Meta::default();
    for r in all {
        let t = r.get("text").and_then(Value::as_str).unwrap_or("").trim();
        match browse(r) {
            Some((id, page)) => match kind_of(&id, &page) {
                Some(Kind::Artist) => m.artists.push((Some(id), t.to_owned())),
                Some(Kind::Album) if m.album.is_none() => m.album = Some((id, t.to_owned())),
                _ => {}
            },
            None if t.is_empty() || matches!(t, "•" | "&" | "," | "and") => {}
            None => {
                if let Some(d) = duration_ms(t) {
                    m.duration_ms = Some(d);
                } else if let Some(y) = year(t) {
                    m.year = Some(y);
                } else if TYPE_LABELS.contains(&t) && m.type_label.is_none() {
                    m.type_label = Some(t.to_owned());
                } else {
                    m.plain.push(t.to_owned());
                }
            }
        }
    }
    m
}

fn explicit(v: &Value) -> bool {
    v.to_string().contains("MUSIC_EXPLICIT_BADGE")
}

fn identify(r: &Value, title_runs: &[&Value]) -> Option<(Kind, String)> {
    if let Some((id, page)) = browse(r).or_else(|| title_runs.first().and_then(|t| browse(t))) {
        let kind = kind_of(&id, &page)?;
        let id = id.strip_prefix("VL").map_or(id.clone(), str::to_owned);
        return Some((kind, id));
    }
    let video = r
        .get("videoId")
        .or_else(|| r.pointer("/playlistItemData/videoId"))
        .or_else(|| {
            title_runs
                .first()
                .and_then(|t| t.pointer("/navigationEndpoint/watchEndpoint/videoId"))
        })
        .or_else(|| r.pointer("/navigationEndpoint/watchEndpoint/videoId"))
        .or_else(|| r.get("overlay").and_then(|o| find_key(o, "videoId", 0)))?;
    Some((Kind::Track, video.as_str()?.to_owned()))
}

fn item_from(key: &str, r: &Value) -> Option<Item> {
    let (title_v, mut rest): (Option<&Value>, Vec<&Value>) = match key {
        "musicResponsiveListItemRenderer" => {
            let cols: Vec<&Value> = r
                .get("flexColumns")
                .and_then(Value::as_array)
                .map_or_default(|a| {
                    a.iter()
                        .filter_map(|c| {
                            c.pointer("/musicResponsiveListItemFlexColumnRenderer/text")
                        })
                        .collect()
                });
            let mut rest: Vec<&Value> = cols.iter().skip(1).flat_map(|c| runs(Some(c))).collect();
            if let Some(fixed) = r.get("fixedColumns").and_then(Value::as_array) {
                rest.extend(fixed.iter().flat_map(|c| {
                    runs(c.pointer("/musicResponsiveListItemFixedColumnRenderer/text"))
                }));
            }
            (cols.first().copied(), rest)
        }
        "musicTwoRowItemRenderer" => (r.get("title"), runs(r.get("subtitle"))),
        _ => (r.get("title"), runs(r.get("longBylineText"))),
    };
    if let Some(len) = r.get("lengthText") {
        rest.extend(runs(Some(len)));
        if let Some(s) = len.get("simpleText") {
            rest.push(s);
        }
    }
    let title_runs = runs(title_v);
    let (kind, id) = identify(r, &title_runs)?;
    let mut m = meta(&rest);
    if let Some(Value::String(s)) = r.pointer("/lengthText/simpleText") {
        m.duration_ms = m.duration_ms.or_else(|| duration_ms(s));
    }
    if m.artists.is_empty()
        && kind != Kind::Artist
        && let Some(name) = m
            .plain
            .first()
            .filter(|p| !p.contains(" views") && !p.contains(" plays"))
    {
        m.artists.push((None, name.clone()));
    }
    let index = text(r.get("index")).trim().parse().ok();
    Some(Item {
        kind,
        id,
        title: text(title_v),
        artists: m.artists,
        album: m.album,
        duration_ms: m.duration_ms,
        year: m.year,
        art_key: best_art(r.get("thumbnail").or_else(|| r.get("thumbnailRenderer"))),
        explicit: explicit(r),
        index,
        type_label: m.type_label,
        extra: m.plain,
    })
}

fn walk(v: &Value, depth: usize, out: &mut Vec<Item>) {
    if depth > MAX_DEPTH {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if ITEM_KEYS.contains(&k.as_str()) {
                    if let Some(item) = item_from(k, child) {
                        out.push(item);
                    }
                } else if !matches!(k.as_str(), "menu" | "header" | "frameworkUpdates") {
                    walk(child, depth + 1, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|c| walk(c, depth + 1, out)),
        _ => {}
    }
}

/// Every item renderer in document order, de-duplicated by `(kind, id)`.
pub(crate) fn items(root: &Value) -> Vec<Item> {
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    let mut seen = std::collections::HashSet::new();
    out.retain(|i| seen.insert((i.kind, i.id.clone())));
    out
}

pub(crate) fn continuation(root: &Value) -> Option<String> {
    find_key(root, "nextContinuationData", 0)
        .and_then(|c| c.get("continuation"))
        .or_else(|| find_key(root, "continuationCommand", 0).and_then(|c| c.get("token")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Token of a radio queue, which `next` answers under its own key.
pub(crate) fn radio_continuation(root: &Value) -> Option<String> {
    find_key(root, "nextRadioContinuationData", 0)
        .and_then(|c| c.get("continuation"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| continuation(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn durations_and_counts() {
        assert_eq!(duration_ms("3:45"), Some(225_000));
        assert_eq!(duration_ms("1:02:03"), Some(3_723_000));
        assert_eq!(duration_ms("2021"), None);
        assert_eq!(
            crate::header::leading_count(&["1,204 songs".into()]),
            Some(1204)
        );
    }

    #[test]
    fn list_item_song_with_artist_album_duration() {
        let artist = json!({ "text": "A", "navigationEndpoint": { "browseEndpoint": {
            "browseId": "UCa", "browseEndpointContextSupportedConfigs": { "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_ARTIST" } } } } });
        let album = json!({ "text": "Al", "navigationEndpoint": { "browseEndpoint": {
            "browseId": "MPREb_x", "browseEndpointContextSupportedConfigs": { "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_ALBUM" } } } } });
        let root = json!({ "contents": [{ "musicResponsiveListItemRenderer": {
            "flexColumns": [
                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Song T",
                    "navigationEndpoint": { "watchEndpoint": { "videoId": "AAAAAAAAAA1" } } }] } } },
                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [
                    artist, { "text": " • " }, album, { "text": " • " }, { "text": "3:45" }] } } }
            ],
            "badges": [{ "musicInlineBadgeRenderer": { "icon": { "iconType": "MUSIC_EXPLICIT_BADGE" } } }]
        } }], "continuations": [{ "nextContinuationData": { "continuation": "tok1" } }] });
        let got = items(&root);
        let t = got.first();
        assert_eq!(t.map(|t| t.kind), Some(Kind::Track));
        assert_eq!(t.map(|t| t.id.as_str()), Some("AAAAAAAAAA1"));
        assert_eq!(t.and_then(|t| t.duration_ms), Some(225_000));
        assert_eq!(
            t.and_then(|t| t.album.clone()).map(|a| a.0),
            Some("MPREb_x".into())
        );
        assert!(t.is_some_and(|t| t.explicit && t.artists.len() == 1));
        assert_eq!(continuation(&root).as_deref(), Some("tok1"));
    }
}
