//! Catalog, discovery, library and `playbackinfo` routes of the mock API.

use crate::fixtures::{
    PL_MINE, PL_PUBLIC, UNENTITLED_ACCESS, USER, album, artist, page, playback, playlist,
    playlist_tracks, search, track,
};
use crate::mock_server::{Reply, Req, Stats, fail, ok};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

fn arg_n(req: &Req, key: &str, default: usize) -> usize {
    req.args
        .get(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn etag(uuid: &str) -> String {
    format!("\"etag-{}\"", uuid.get(..8).unwrap_or(uuid))
}

fn tracks(ids: &[u64]) -> Vec<Value> {
    ids.iter().map(|t| track(*t)).collect()
}

fn record(req: &Req, path: &str, stats: &Stats) -> Reply {
    if let Ok(mut w) = stats.writes.lock() {
        w.push((
            req.method.clone(),
            path.to_owned(),
            req.args
                .iter()
                .filter(|(k, _)| k.as_str() != "countryCode")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            req.headers.get("if-none-match").cloned(),
        ));
    }
    ok(&json!({}))
}

fn playlist_route(req: &Req, uuid: &str, rest: &str, stats: &Stats) -> Reply {
    if uuid != PL_PUBLIC && uuid != PL_MINE {
        return fail(404, "Playlist not found");
    }
    let (offset, limit) = (arg_n(req, "offset", 0), arg_n(req, "limit", 10));
    match (req.method.as_str(), rest) {
        ("GET", "") => {
            let mut r = ok(&playlist(uuid));
            r.1.push(format!("ETag: {}", etag(uuid)));
            r
        }
        ("GET", "items") => ok(&page(&tracks(&playlist_tracks(uuid)), offset, limit, true)),
        ("POST", "items") | ("DELETE", _) if uuid == PL_MINE => {
            if req.headers.get("if-none-match") != Some(&etag(uuid)) {
                return fail(412, "If-None-Match mismatch");
            }
            record(req, &format!("/playlists/{uuid}/{rest}"), stats)
        }
        _ => fail(403, "not your playlist"),
    }
}

fn user_route(req: &Req, rest: &str, stats: &Stats) -> Reply {
    let (offset, limit) = (arg_n(req, "offset", 0), arg_n(req, "limit", 10));
    let Some(rest) = rest.strip_prefix(&format!("{USER}/")) else {
        return fail(403, "wrong user");
    };
    if req.method != "GET" {
        return record(req, &format!("/users/{USER}/{rest}"), stats);
    }
    match rest {
        "favorites/tracks" => {
            if stats.large_library.load(Ordering::Relaxed) {
                let all: Vec<Value> = (0..450_u64)
                    .map(|i| {
                        json!({
                            "item": {
                                "id": 10_000 + i,
                                "title": format!("Track {i}"),
                                "duration": 180,
                                "artist": { "id": 4001, "name": "Synth Artist" },
                                "audioQuality": "LOSSLESS"
                            },
                            "type": "track"
                        })
                    })
                    .collect();
                return ok(&page(&all, offset, limit.min(100), false));
            }
            ok(&page(&tracks(&[2001, 2003]), offset, limit, true))
        }
        "favorites/albums" => ok(&page(&[album()], offset, limit, true)),
        "favorites/artists" => ok(&page(&[artist(4001)], offset, limit, true)),
        "playlistsAndFavoritePlaylists" => {
            let all = [
                json!({ "type": "USER_CREATED", "created": "2024-01-01", "playlist": playlist(PL_MINE) }),
                json!({ "type": "USER_FAVORITE", "created": "2024-01-02", "playlist": playlist(PL_PUBLIC) }),
            ];
            ok(&page(&all, offset, limit, false))
        }
        _ => fail(404, "no such list"),
    }
}

pub(crate) fn api(req: &Req, path: &str, stats: &Stats, base: &str) -> Reply {
    let (offset, limit) = (arg_n(req, "offset", 0), arg_n(req, "limit", 10));
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["search"] => match req.args.get("query").map(String::as_str) {
            Some("ratelimit") if stats.short_429s.fetch_add(1, Ordering::Relaxed) == 0 => {
                Reply(429, vec!["Retry-After: 1".into()], Vec::new())
            }
            Some("slowlimit") => {
                stats.long_429s.fetch_add(1, Ordering::Relaxed);
                Reply(429, vec!["Retry-After: 120".into()], Vec::new())
            }
            _ => ok(&search(
                req.args.get("types").map_or("", String::as_str),
                offset,
                limit,
            )),
        },
        ["tracks", id] => match id.parse::<u64>().map(track) {
            Ok(v) if !v.is_null() => ok(&v),
            _ => fail(404, "Track not found"),
        },
        ["tracks", "2003", "playbackinfo"] => fail(404, "use postpaywall"),
        ["tracks", id, "playbackinfo" | "playbackinfopostpaywall"] => {
            stats.playback_calls.fetch_add(1, Ordering::Relaxed);
            if req.headers.get("authorization").map(String::as_str)
                == Some(&format!("Bearer {UNENTITLED_ACCESS}"))
            {
                return fail(403, "subscription required");
            }
            let want = req.args.get("audioquality").map_or("LOW", String::as_str);
            match id.parse::<u64>().ok().and_then(|t| playback(base, t, want)) {
                Some(v) if req.args.get("playbackmode").map(String::as_str) == Some("STREAM") => {
                    ok(&v)
                }
                _ => fail(404, "Asset not found"),
            }
        }
        ["tracks", "2001", "lyrics"] => ok(&json!({
            "trackId": 2001, "lyricsProvider": "SynthLyrics", "lyrics": "first line\nsecond line",
            "subtitles": "[00:05.50] second line\n[00:01.00] first line"
        })),
        ["tracks", "2002", "lyrics"] => {
            ok(&json!({ "trackId": 2002, "lyrics": "plain only", "subtitles": "" }))
        }
        ["tracks", "2001", "radio"] => {
            ok(&page(&tracks(&[2001, 2002, 2003]), offset, limit, false))
        }
        ["artists", "4001", "radio"] => ok(&page(&tracks(&[2002, 2003]), offset, limit, false)),
        ["pages", "my_collection_my_mixes"] => ok(&json!({
            "rows": [{
                "modules": [{
                    "pagedList": {
                        "items": [
                            { "id": "001ab2cd", "mixType": "DAILY_MIX", "title": "My Mix 1", "subTitle": "Synth" },
                            { "id": "002ef3gh", "mixType": "DISCOVERY_MIX", "title": "My Daily Discovery", "subTitle": "New finds" }
                        ]
                    }
                }]
            }]
        })),
        ["mixes", "001ab2cd", "items"] => ok(&page(&tracks(&[2001, 2002]), offset, limit, false)),
        ["mixes", "002ef3gh", "items"] => ok(&page(&tracks(&[2003]), offset, limit, false)),
        ["albums", "3001"] => ok(&album()),
        ["albums", "3001", "items"] => ok(&page(&tracks(&[2001, 2002, 2003]), offset, limit, true)),
        ["artists", "4001" | "4002" | "4003"] => ok(&artist(
            segs.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
        )),
        ["artists", "4001", "bio"] => ok(&json!({
            "source": "Synth Wiki",
            "text": "Synth Artist hails from [wimpLink artistId=\"4002\"]Oslo Crew[/wimpLink].<br/>Second line."
        })),
        ["artists", "4001", "toptracks"] => ok(&page(&tracks(&[2002, 2001]), offset, limit, false)),
        ["artists", "4001", "albums"] => ok(&page(&[album()], offset, limit, false)),
        ["artists", "4001", "similar"] => ok(&page(&[artist(4002)], offset, limit, false)),
        ["playlists", uuid] => playlist_route(req, uuid, "", stats),
        ["playlists", uuid, rest @ ..] => playlist_route(req, uuid, &rest.join("/"), stats),
        ["users", rest @ ..] => user_route(req, &rest.join("/"), stats),
        _ => fail(404, "Resource not found"),
    }
}
