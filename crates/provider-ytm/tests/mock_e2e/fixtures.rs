//! Synthetic `InnerTube` (`WEB_REMIX` / `ANDROID_VR`) response shapes built
//! from ids that do not exist on `YouTube`, plus a deterministic audio body.

use serde_json::{Value, json};

pub(crate) const V_OK: &str = "TrackOK0001";
pub(crate) const V_TWO: &str = "TrackTwo002";
pub(crate) const V_GEO: &str = "TrackGeo001";
pub(crate) const V_PREM: &str = "TrackPrm001";
pub(crate) const V_GONE: &str = "TrackGone01";
pub(crate) const V_AGE: &str = "TrackAge001";
pub(crate) const V_BOT: &str = "TrackBot001";
pub(crate) const V_CIPHER: &str = "TrackCph001";
/// Has plain stream URLs only for some visitors, like `PLAIN_VISITOR`.
pub(crate) const V_BUCKET: &str = "TrackBkt001";
/// The visitor id the mock player answers with plain stream URLs.
pub(crate) const PLAIN_VISITOR: &str = "CgtTeW50aFBsYWlu";
pub(crate) const ALBUM: &str = "MPREb_SynthAlbum1";
pub(crate) const ARTIST: &str = "UCSynthArtist0000001";
pub(crate) const SIMILAR: &str = "UCSynthSimilar000001";
pub(crate) const PL_PRIVATE: &str = "PLSynthPrivate01";
pub(crate) const PL_PUBLIC: &str = "PLSynthPublic001";
pub(crate) const AUDIO_SIZE: usize = 600_000;

pub(crate) fn audio() -> Vec<u8> {
    (0..AUDIO_SIZE)
        .map(|i| u8::try_from((i * 7 + i / 263) % 256).unwrap_or(0))
        .collect()
}

pub(crate) fn browse_run(text: &str, id: &str, page: &str) -> Value {
    json!({ "text": text, "navigationEndpoint": { "browseEndpoint": { "browseId": id,
        "browseEndpointContextSupportedConfigs": { "browseEndpointContextMusicConfig": { "pageType": page } } } } })
}

pub(crate) fn artist_run() -> Value {
    browse_run("Synth Artist", ARTIST, "MUSIC_PAGE_TYPE_ARTIST")
}

pub(crate) fn album_run() -> Value {
    browse_run("Synth Album", ALBUM, "MUSIC_PAGE_TYPE_ALBUM")
}

pub(crate) fn sep() -> Value {
    json!({ "text": " • " })
}

pub(crate) fn thumb(tag: &str) -> Value {
    json!({ "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [
        { "url": format!("https://lh3.googleusercontent.com/synth_{tag}=w60-h60-l90-rj"), "width": 60 },
        { "url": format!("https://lh3.googleusercontent.com/synth_{tag}=w544-h544-l90-rj"), "width": 544 }
    ] } } })
}

fn flex(runs: &[Value]) -> Value {
    json!({ "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": runs } } })
}

/// Song row as in search / playlist shelves.
pub(crate) fn song_row(video: &str, with_album: bool, index: Option<u32>) -> Value {
    let title = json!({ "text": format!("Song {video}"),
        "navigationEndpoint": { "watchEndpoint": { "videoId": video } } });
    let mut meta = vec![
        artist_run(),
        json!({ "text": " & " }),
        browse_run("Guest", "UCSynthGuest00000001", "MUSIC_PAGE_TYPE_ARTIST"),
    ];
    if with_album {
        meta.extend([sep(), album_run()]);
    }
    meta.extend([sep(), json!({ "text": "3:21" })]);
    if video == V_OK {
        meta.extend([sep(), json!({ "text": "1.2M plays" })]);
    }
    let mut r = json!({
        "flexColumns": [flex(&[title]), flex(&meta)],
        "thumbnail": thumb(video),
        "menu": { "menuRenderer": { "items": [{ "watchEndpoint": { "videoId": "ShouldNotSee" } }] } },
        "playlistItemData": { "videoId": video }
    });
    if video == V_OK
        && let Some(m) = r.as_object_mut()
    {
        m.insert("badges".into(), json!([{ "musicInlineBadgeRenderer": { "icon": { "iconType": "MUSIC_EXPLICIT_BADGE" } } }]));
    }
    if let (Some(i), Some(m)) = (index, r.as_object_mut()) {
        m.insert(
            "index".into(),
            json!({ "runs": [{ "text": i.to_string() }] }),
        );
    }
    json!({ "musicResponsiveListItemRenderer": r })
}

pub(crate) fn album_card() -> Value {
    json!({ "musicTwoRowItemRenderer": {
        "title": { "runs": [{ "text": "Synth Album" }] },
        "subtitle": { "runs": [{ "text": "Album" }, sep(), artist_run(), sep(), { "text": "2024" }] },
        "navigationEndpoint": browse_run("", ALBUM, "MUSIC_PAGE_TYPE_ALBUM").get("navigationEndpoint").cloned(),
        "thumbnailRenderer": thumb("album")
    } })
}

pub(crate) fn playlist_card(id: &str, title: &str) -> Value {
    json!({ "musicTwoRowItemRenderer": {
        "title": { "runs": [{ "text": title }] },
        "subtitle": { "runs": [{ "text": "Playlist" }, sep(), { "text": "Mock User" }, sep(), { "text": "12 songs" }] },
        "navigationEndpoint": browse_run("", &format!("VL{id}"), "MUSIC_PAGE_TYPE_PLAYLIST").get("navigationEndpoint").cloned(),
        "thumbnailRenderer": thumb(id)
    } })
}

pub(crate) fn artist_row(id: &str, name: &str) -> Value {
    json!({ "musicResponsiveListItemRenderer": {
        "flexColumns": [flex(&[json!({ "text": name })]), flex(&[json!({ "text": "1.2M subscribers" })])],
        "navigationEndpoint": browse_run("", id, "MUSIC_PAGE_TYPE_ARTIST").get("navigationEndpoint").cloned(),
        "thumbnail": thumb(id)
    } })
}

fn continuation(token: Option<&str>) -> Value {
    token.map_or_else(
        || json!([]),
        |t| json!([{ "nextContinuationData": { "continuation": t } }]),
    )
}

pub(crate) fn search_page(rows: &[Value], token: Option<&str>, first: bool) -> Value {
    let shelf = json!({ "contents": rows, "continuations": continuation(token) });
    if first {
        json!({ "contents": { "tabbedSearchResultsRenderer": { "tabs": [{ "tabRenderer": { "content": {
            "sectionListRenderer": { "contents": [{ "musicShelfRenderer": shelf }] } } } }] } } })
    } else {
        json!({ "continuationContents": { "musicShelfContinuation": shelf } })
    }
}

fn header(title: &str, subtitle: &[Value], counts: &str, tag: &str) -> Value {
    json!({ "title": { "runs": [{ "text": title }] },
        "straplineTextOne": { "runs": [artist_run()] },
        "subtitle": { "runs": subtitle },
        "secondSubtitle": { "runs": [{ "text": counts }, sep(), { "text": "10 minutes" }] },
        "description": { "musicDescriptionShelfRenderer": { "description": { "runs": [{ "text": "Synthetic description" }] } } },
        "thumbnail": thumb(tag) })
}

pub(crate) fn album_page() -> Value {
    let rows: Vec<Value> = [V_OK, V_TWO, V_GEO]
        .iter()
        .enumerate()
        .map(|(i, v)| song_row(v, false, u32::try_from(i + 1).ok()))
        .collect();
    json!({ "contents": { "twoColumnBrowseResultsRenderer": {
        "tabs": [{ "tabRenderer": { "content": { "sectionListRenderer": { "contents": [
            { "musicResponsiveHeaderRenderer": header(
            "Synth Album",
            &[json!({ "text": "Album" }), sep(), json!({ "text": "2024" })], "3 songs", "album") }
        ] } } } }],
        "secondaryContents": { "sectionListRenderer": { "contents": [{ "musicShelfRenderer": { "contents": rows } }] } }
    } } })
}

pub(crate) fn artist_page() -> Value {
    json!({
        "header": { "musicImmersiveHeaderRenderer": {
            "title": { "runs": [{ "text": "Synth Artist" }] },
            "description": { "runs": [{ "text": "Synthetic artist biography" }] },
            "subscriptionButton": { "subscribeButtonRenderer": { "subscriberCountText": { "runs": [{ "text": "1.2M" }] } } },
            "startRadioButton": { "buttonRenderer": { "navigationEndpoint": { "watchEndpoint": { "playlistId": "RDEMartist_radio_1" } } } },
            "thumbnail": thumb("artist") } },
        "contents": { "singleColumnBrowseResultsRenderer": { "tabs": [{ "tabRenderer": { "content": { "sectionListRenderer": { "contents": [
            { "musicShelfRenderer": { "contents": [song_row(V_OK, true, None)] } },
            { "musicCarouselShelfRenderer": { "contents": [album_card()] } },
            { "musicCarouselShelfRenderer": {
                "header": { "musicCarouselShelfBasicHeaderRenderer": { "title": { "runs": [{ "text": "Fans might also like" }] } } },
                "contents": [crate::fixtures_discovery::artist_card(SIMILAR, "Similar Artist")] } }
        ] } } } }] } }
    })
}

/// Playlist pages of two rows each; `editable` marks the owner's own list.
pub(crate) fn playlist_page(id: &str, page: usize, editable: bool) -> Value {
    let all = [V_OK, V_TWO, V_GEO, V_PREM, V_GONE];
    let rows: Vec<Value> = all
        .iter()
        .skip(page * 2)
        .take(2)
        .map(|v| song_row(v, true, None))
        .collect();
    let mut contents = rows;
    if page * 2 + 2 < all.len() {
        contents.push(
            json!({ "continuationItemRenderer": { "continuationEndpoint": {
            "continuationCommand": { "token": format!("{id}-p{}", page + 1) } } } }),
        );
    }
    if page > 0 {
        return json!({ "onResponseReceivedActions": [{ "appendContinuationItemsAction": { "continuationItems": contents } }] });
    }
    let h = header(
        "Synth Playlist",
        &[
            json!({ "text": "Playlist" }),
            sep(),
            json!({ "text": "2026" }),
        ],
        "5 songs",
        id,
    );
    let head = if editable {
        json!({ "musicEditablePlaylistDetailHeaderRenderer": {
            "header": { "musicResponsiveHeaderRenderer": h },
            "editHeader": { "musicPlaylistEditHeaderRenderer": { "privacy": "PRIVATE" } } } })
    } else {
        json!({ "musicResponsiveHeaderRenderer": h })
    };
    json!({ "contents": { "twoColumnBrowseResultsRenderer": {
        "tabs": [{ "tabRenderer": { "content": { "sectionListRenderer": { "contents": [head] } } } }],
        "secondaryContents": { "sectionListRenderer": { "contents": [{ "musicPlaylistShelfRenderer": { "contents": contents } }] } }
    } } })
}

pub(crate) fn grid(items: &[Value], token: Option<&str>) -> Value {
    json!({ "contents": { "singleColumnBrowseResultsRenderer": { "tabs": [{ "tabRenderer": { "content": {
        "sectionListRenderer": { "contents": [{ "gridRenderer": { "items": items, "continuations": continuation(token) } }] } } } }] } } })
}

pub(crate) fn account_menu() -> Value {
    json!({ "actions": [{ "openPopupAction": { "popup": { "multiPageMenuRenderer": { "header": {
        "activeAccountHeaderRenderer": {
            "accountName": { "runs": [{ "text": "Mock User" }] },
            "channelHandle": { "runs": [{ "text": "@mockuser" }] }
        } } } } } }] })
}

pub(crate) fn logged_out() -> Value {
    json!({ "responseContext": { "serviceTrackingParams": [{ "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "0" }] }] } })
}

fn fmt(itag: u32, mime: &str, url: Option<String>, len: usize) -> Value {
    let mut f = json!({ "itag": itag, "mimeType": mime, "bitrate": 160_000, "averageBitrate": 150_000,
        "contentLength": len.to_string(), "approxDurationMs": "201000", "audioSampleRate": "48000", "audioChannels": 2 });
    if let Some(m) = f.as_object_mut() {
        match url {
            Some(u) => m.insert("url".into(), json!(u)),
            None => m.insert(
                "signatureCipher".into(),
                json!("s=synthetic&sp=sig&url=https%3A%2F%2Fmedia.invalid"),
            ),
        };
    }
    f
}

pub(crate) fn player(video: &str, media: &str, expire: u64) -> Value {
    let status =
        |s: &str, reason: &str| json!({ "playabilityStatus": { "status": s, "reason": reason } });
    match video {
        V_GEO => status(
            "UNPLAYABLE",
            "The uploader has not made this video available in your country",
        ),
        V_PREM => status(
            "UNPLAYABLE",
            "This video is available to Music Premium members only",
        ),
        V_AGE => status("LOGIN_REQUIRED", "Sign in to confirm your age"),
        V_BOT => status("LOGIN_REQUIRED", "Sign in to confirm you're not a bot"),
        V_OK | V_TWO | V_CIPHER => {
            let url = |itag: u32| {
                (video != V_CIPHER).then(|| {
                    format!("{media}/videoplayback?id={video}&itag={itag}&expire={expire}")
                })
            };
            json!({
                "playabilityStatus": { "status": "OK" },
                "streamingData": { "expiresInSeconds": "21540", "adaptiveFormats": [
                    fmt(137, "video/mp4; codecs=\"avc1.640028\"", url(137), 9_000_000),
                    fmt(140, "audio/mp4; codecs=\"mp4a.40.2\"", url(140), AUDIO_SIZE),
                    fmt(251, "audio/webm; codecs=\"opus\"", url(251), AUDIO_SIZE)
                ] }
            })
        }
        _ => status("ERROR", "Video unavailable"),
    }
}
