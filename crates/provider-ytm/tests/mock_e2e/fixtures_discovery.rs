//! Watch-page tabs (`next`), lyrics and related `browse` pages and the
//! automix radio queue used by the discovery ops.

use crate::fixtures::{
    V_GEO, V_OK, V_TWO, album_run, artist_run, browse_run, sep, song_row, thumb,
};
use serde_json::{Value, json};

pub(crate) const LYRICS_TEXT: &str = "First synthetic line\nSecond synthetic line";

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

fn watch_next(queue: &[&str], tabs: Vec<Value>) -> Value {
    let rows: Vec<Value> = queue.iter().map(|v| panel(v)).collect();
    let mut all = vec![
        json!({ "tabRenderer": { "title": "Up next", "content": { "musicQueueRenderer": {
        "content": { "playlistPanelRenderer": { "contents": rows } } } } } }),
    ];
    all.extend(tabs);
    json!({ "contents": { "singleColumnMusicWatchNextResultsRenderer": { "tabbedRenderer": {
        "watchNextTabbedResultsRenderer": { "tabs": all } } } } })
}

/// `V_OK` has lyrics and a related tab; `V_TWO` has neither, so related
/// falls back to the radio queue.
pub(crate) fn next_page(video: &str, playlist: &str) -> Value {
    if playlist.starts_with("RDAMVM") {
        return watch_next(&[video, V_GEO, "TrackThr003"], Vec::new());
    }
    let lyrics = (video == V_OK).then(|| format!("MPLYt_{video}"));
    let related = (video != V_TWO).then(|| format!("MPTRt_{video}"));
    watch_next(
        &[video],
        vec![
            tab("Lyrics", lyrics, "MUSIC_PAGE_TYPE_TRACK_LYRICS"),
            tab("Related", related, "MUSIC_PAGE_TYPE_TRACK_RELATED"),
        ],
    )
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
