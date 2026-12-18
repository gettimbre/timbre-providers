//! Watch-page tabs (`next`), lyrics and related `browse` pages and the
//! automix radio queue used by the discovery ops.

use crate::fixtures::{
    V_GEO, V_OK, V_TWO, album_run, artist_run, browse_run, sep, song_row, thumb,
};
use serde_json::{Value, json};

pub(crate) const LYRICS_TEXT: &str = "First synthetic line\nSecond synthetic line";
/// Has line cues in the music app for timed visitors; `V_OK` has none.
pub(crate) const V_SYNC: &str = "TrackSyn001";
/// Has a lyrics tab, but the music-app lyrics browse fails.
pub(crate) const V_FLAKY: &str = "TrackFlk001";

/// Recorded music-app lyrics pages, scrubbed: synthetic text, tracking,
/// logging and artwork fields dropped, nesting and cue fields as recorded.
const TIMED: &str = include_str!("lyrics_timed.json");
const STATIC: &str = include_str!("lyrics_static.json");

pub(crate) fn artist_card(id: &str, name: &str) -> Value {
    json!({ "musicTwoRowItemRenderer": {
        "title": { "runs": [{ "text": name }] },
        "subtitle": { "runs": [{ "text": "350K subscribers" }] },
        "navigationEndpoint": browse_run("", id, "MUSIC_PAGE_TYPE_ARTIST").get("navigationEndpoint").cloned(),
        "thumbnailRenderer": thumb(id)
    } })
}

fn tab(title: &str, browse_id: Option<String>, page: &str) -> Value {
    match browse_id {
        Some(id) => {
            json!({ "tabRenderer": { "title": title, "endpoint": { "browseEndpoint": { "browseId": id,
            "browseEndpointContextSupportedConfigs": { "browseEndpointContextMusicConfig": { "pageType": page } } } } } })
        }
        None => json!({ "tabRenderer": { "title": title, "unselectable": true } }),
    }
}

fn panel(video: &str) -> Value {
    json!({ "playlistPanelVideoRenderer": {
        "videoId": video,
        "title": { "runs": [{ "text": format!("Song {video}") }] },
        "longBylineText": { "runs": [artist_run(), sep(), album_run(), sep(), { "text": "2024" }] },
        "lengthText": { "simpleText": "3:21" },
        "thumbnail": thumb(video)
    } })
}

fn watch_next_cont(queue: &[&str], tabs: Vec<Value>, cont: Option<&str>) -> Value {
    let rows: Vec<Value> = queue.iter().map(|v| panel(v)).collect();
    let mut panel_obj = json!({ "contents": rows });
    if let (Some(tok), Some(map)) = (cont, panel_obj.as_object_mut()) {
        map.insert(
            "continuations".into(),
            json!([{ "nextRadioContinuationData": { "continuation": tok } }]),
        );
    }
    let mut all = vec![
        json!({ "tabRenderer": { "title": "Up next", "content": { "musicQueueRenderer": {
        "content": { "playlistPanelRenderer": panel_obj } } } } }),
    ];
    all.extend(tabs);
    json!({ "contents": { "singleColumnMusicWatchNextResultsRenderer": { "tabbedRenderer": {
        "watchNextTabbedResultsRenderer": { "tabs": all } } } } })
}

/// `V_OK` has lyrics and a related tab; `V_TWO` has neither, so related
/// falls back to the radio queue.
pub(crate) fn next_page(video: &str, playlist: &str, token: Option<&str>) -> Value {
    if let Some(tok) = token {
        if tok == "ytm-st-p2" {
            return watch_next_cont(&["TrackNex004", "TrackNex005"], Vec::new(), None);
        }
        return watch_next_cont(&["TrackNex006"], Vec::new(), None);
    }
    if playlist.starts_with("RDAMVM") {
        return watch_next_cont(
            &[video, V_GEO, "TrackThr003"],
            Vec::new(),
            Some("ytm-st-p2"),
        );
    }
    if playlist.starts_with("RDTMAK") || playlist.starts_with("RDEM") {
        return watch_next_cont(&[V_OK, V_TWO], Vec::new(), Some("ytm-st-p2"));
    }
    let lyrics = [V_OK, V_SYNC, V_FLAKY]
        .contains(&video)
        .then(|| format!("MPLYt_{video}"));
    let related = (video != V_TWO).then(|| format!("MPTRt_{video}"));
    watch_next_cont(
        &[video],
        vec![
            tab("Lyrics", lyrics, "MUSIC_PAGE_TYPE_TRACK_LYRICS"),
            tab("Related", related, "MUSIC_PAGE_TYPE_TRACK_RELATED"),
        ],
        None,
    )
}

pub(crate) fn home_page() -> Value {
    json!({ "contents": { "singleColumnBrowseResultsRenderer": { "tabs": [{ "tabRenderer": {
        "content": { "sectionListRenderer": { "contents": [{ "musicCarouselShelfRenderer": {
            "header": { "musicCarouselShelfBasicHeaderRenderer": {
                "title": { "runs": [{ "text": "Mixed for you" }] }
            } },
            "contents": [
                { "musicTwoRowItemRenderer": {
                    "title": { "runs": [{ "text": "My Supermix" }] },
                    "subtitle": { "runs": [{ "text": "Endless mix" }] },
                    "navigationEndpoint": { "watchPlaylistEndpoint": { "playlistId": "RDTMAK5uy_super" } },
                    "thumbnailRenderer": thumb("supermix")
                } },
                { "musicTwoRowItemRenderer": {
                    "title": { "runs": [{ "text": "My Mix 1" }] },
                    "subtitle": { "runs": [{ "text": "Synth" }] },
                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLRDTMAK5uy_mix1" } },
                    "thumbnailRenderer": thumb("mix1")
                } },
                { "musicTwoRowItemRenderer": {
                    "title": { "runs": [{ "text": "Discover Mix" }] },
                    "subtitle": { "runs": [{ "text": "Weekly picks" }] },
                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLRDTMAK5uy_disc" } },
                    "thumbnailRenderer": thumb("disc")
                } }
            ]
        } }] } }
    } }] } } })
}

/// The visitor id the mock music app answers with cues.
pub(crate) const TIMED_VISITOR: &str = "CgtTeW50aFRpbWVk";

/// The `ANDROID_MUSIC` answer for a lyrics browse id: cues only for `V_SYNC`
/// asked by a `timed` visitor, `None` (a 404) for `V_FLAKY`.
pub(crate) fn music_app_lyrics(browse_id: &str, timed: bool) -> Option<Value> {
    let raw = match browse_id.strip_prefix("MPLYt_")? {
        V_SYNC if timed => TIMED,
        V_SYNC | V_OK => STATIC,
        _ => return None,
    };
    let mut page: Value = serde_json::from_str(raw).ok()?;
    let visitor = if timed {
        TIMED_VISITOR
    } else {
        "CgtTeW50aFN0YXRpYw"
    };
    page.as_object_mut()?
        .insert("responseContext".into(), json!({ "visitorData": visitor }));
    Some(page)
}

pub(crate) fn lyrics_page() -> Value {
    json!({ "contents": { "sectionListRenderer": { "contents": [{ "musicDescriptionShelfRenderer": {
        "description": { "runs": [{ "text": LYRICS_TEXT }] },
        "footer": { "runs": [{ "text": "Source: Synthetic Lyrics" }] }
    } }] } } })
}

pub(crate) fn related_page(seed: &str) -> Value {
    json!({ "contents": { "sectionListRenderer": { "contents": [
        { "musicCarouselShelfRenderer": {
            "header": { "musicCarouselShelfBasicHeaderRenderer": { "title": { "runs": [{ "text": "You might also like" }] } } },
            "contents": [song_row(seed, true, None), song_row(V_TWO, true, None), song_row("TrackThr003", true, None)] } },
        { "musicCarouselShelfRenderer": { "contents": [artist_card("UCSynthSimilar000001", "Similar Artist")] } }
    ] } } })
}
