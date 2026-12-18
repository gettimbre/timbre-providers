//! Mock routes for the discovery surface: `download-info`, signed lyrics,
//! `similar`, artist brief info, rotor stations, liked albums / artists,
//! like / dislike writes and relative playlist edits.

use crate::fixtures::{album_json, search_json, track_json};
use crate::mock_server::{Hit, MockStats, Reply, Req, TEST_SIGN_KEY, authed};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

pub(crate) const LRC: &str = "[ar:Synthetic]\n[00:01.50]First line\n[00:04.25]Second line\n";
pub(crate) const PLAIN: &str = "Plain line one\nPlain line two\n";

fn record(req: &Req, stats: &MockStats) {
    if let Ok(mut h) = stats.hits.lock() {
        h.push(Hit {
            path: req.path.clone(),
            query: req.query.clone(),
            form: req.form.clone(),
            body: req.body.clone(),
        });
    }
}

fn text(body: &str) -> Reply {
    Reply {
        status: 200,
        ctype: "text/plain; charset=utf-8",
        headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

fn artist(id: u64, name: &str) -> Value {
    json!({ "id": id, "name": name, "genres": ["ambient", "drone"], "likesCount": 1200,
        "cover": { "uri": format!("avatars.yandex.net/get-music-content/1000/ar{id}/%%") },
        "description": { "text": format!("{name} biography."), "uri": "" } })
}

fn lyrics_sign_ok(req: &Req, id: &str) -> bool {
    let ts = req.query.get("timeStamp").map_or("", String::as_str);
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(TEST_SIGN_KEY.as_bytes()) else {
        return false;
    };
    mac.update(format!("{id}{ts}").as_bytes());
    !ts.is_empty()
        && req.query.get("sign").map(String::as_str)
            == Some(STANDARD.encode(mac.finalize().into_bytes()).as_str())
}

fn lyrics(req: &Req, id: &str, base: &str) -> Reply {
    if !lyrics_sign_ok(req, id) {
        return Reply::err(403, "bad-sign");
    }
    let format = req.query.get("format").map_or("", String::as_str);
    let file = match (id, format) {
        ("101", "LRC") => "101.lrc",
        ("101" | "102", "TEXT") => "plain.txt",
        _ => return Reply::err(404, "not-found"),
    };
    Reply::ok(&json!({
        "downloadUrl": format!("{base}/lyrics/{file}"),
        "lyricId": 1, "externalLyricId": "x", "writers": ["Writer One", "Writer Two"]
    }))
}

fn download_info(id: &str) -> Reply {
    match id {
        "101" => Reply::ok(&json!([
            { "codec": "flac", "bitrateInKbps": 0, "preview": false, "gain": false },
            { "codec": "mp3", "bitrateInKbps": 320, "preview": false, "gain": false },
            { "codec": "aac", "bitrateInKbps": 192, "preview": false, "gain": false },
            { "codec": "he-aac", "bitrateInKbps": 64, "preview": false, "gain": false }
        ])),
        "107" => Reply::ok(&json!([
            { "codec": "mp3", "bitrateInKbps": 128, "preview": true, "gain": false }
        ])),
        _ => Reply::err(404, "not-found"),
    }
}

fn rotor_tracks(req: &Req, station: &str, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    if stats
        .use_rotor_session
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(404, "not-found");
    }
    let (ids, batch) = match (station, req.query.get("queue").map(String::as_str)) {
        ("user:onyourwave", None) => ([101, 102], "wave-batch-1"),
        ("user:onyourwave", Some(_)) => ([106, 101], "wave-batch-2"),
        ("track:101", _) => ([102, 106], "seed-batch-1"),
        ("artist:7", _) => ([103, 102], "artist-batch-1"),
        ("mood:calm", None) => ([102, 103], "mood-batch-1"),
        ("mood:calm", Some(_)) => ([106, 107], "mood-batch-2"),
        _ => return Reply::err(404, "not-found"),
    };
    let sequence: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "type": "track", "track": track_json(*id), "liked": false }))
        .collect();
    Reply::ok(&json!({
        "id": { "type": station.split(':').next(), "tag": station.split(':').nth(1) },
        "sequence": sequence, "batchId": batch, "pumpkin": false
    }))
}

fn rotor_feedback_reply(req: &Req, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    let body: Value = serde_json::from_str(&req.body).unwrap_or_default();
    let kind = body
        .get("type")
        .or_else(|| body.pointer("/event/type"))
        .and_then(Value::as_str);
    // Real Yandex Rotor rejects `batch-id` on `radioStarted` with HTTP 400.
    if kind == Some("radioStarted")
        && (req.query.contains_key("batch-id") || body.get("batchId").is_some())
    {
        return Reply::err(400, "validate");
    }
    if stats
        .empty_feedback_reply
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply {
            status: 200,
            ctype: "application/json",
            headers: Vec::new(),
            body: Vec::new(),
        };
    }
    Reply::ok(&json!("ok"))
}

fn rotor_session_route(req: &Req, tail: &str, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    match (req.method.as_str(), tail) {
        ("POST", "new") => Reply::ok(&json!({
            "radioSessionId": "rs-wave-7",
            "batchId": "sess-batch-1",
            "sequence": [
                { "type": "track", "track": track_json(101) },
                { "type": "track", "track": track_json(102) }
            ]
        })),
        ("POST", "rs-wave-7/tracks") => Reply::ok(&json!({
            "radioSessionId": "rs-wave-7",
            "batchId": "sess-batch-2",
            "sequence": [
                { "type": "track", "track": track_json(106) }
            ]
        })),
        ("POST", "rs-wave-7/feedback") => rotor_feedback_reply(req, stats),
        _ => Reply::err(404, "not-found"),
    }
}

fn searched(req: &Req) -> Option<Reply> {
    let kind = req.query.get("type")?;
    if req.query.get("text").map(String::as_str) != Some("ambient") {
        return None;
    }
    let all = search_json();
    let section = match kind.as_str() {
        "track" => "tracks",
        "album" => "albums",
        "artist" => "artists",
        _ => return None,
    };
    Some(Reply::ok(&json!({ section: all.get(section) })))
}

/// Routes owned by this module; `None` falls through to the base mock.
pub(crate) fn route(req: &Req, base: &str, stats: &MockStats) -> Option<Reply> {
    let p = req.path.as_str();
    let post = req.method == "POST";
    if post || p.starts_with("/rotor/") || p == "/search" {
        record(req, stats);
    }
    if p == "/search" {
        return searched(req);
    }
    if let Some(rest) = p.strip_prefix("/tracks/") {
        let (id, tail) = rest.split_once('/')?;
        return Some(match tail {
            "download-info" => download_info(id),
            "lyrics" => lyrics(req, id, base),
            "similar" if id == "101" => Reply::ok(&json!({
                "track": track_json(101),
                "similarTracks": [track_json(102), track_json(103), track_json(106)]
            })),
            _ => Reply::err(404, "not-found"),
        });
    }
    if let Some(file) = p.strip_prefix("/lyrics/") {
        return Some(match file {
            "101.lrc" => text(LRC),
            "plain.txt" => text(PLAIN),
            _ => Reply::err(404, "not-found"),
        });
    }
    if p == "/artists/7/brief-info" {
        return Some(Reply::ok(&json!({
            "artist": artist(7, "Synthetic Artist"),
            "popularTracks": [track_json(101), track_json(102)],
            "albums": [album_json(55)],
            "alsoAlbums": [album_json(56)],
            "similarArtists": [artist(8, "Similar Artist")]
        })));
    }
    if let Some(rest) = p.strip_prefix("/rotor/station/") {
        let (station, tail) = rest.split_once('/')?;
        return Some(match (req.method.as_str(), tail) {
            ("GET", "tracks") => rotor_tracks(req, station, stats),
            ("POST", "feedback") => rotor_feedback_reply(req, stats),
            _ => Reply::err(404, "not-found"),
        });
    }
    if let Some(rest) = p.strip_prefix("/rotor/session/") {
        return Some(rotor_session_route(req, rest, stats));
    }
    if p == "/landing3" {
        return Some(landing_mixes(req, stats));
    }
    if p == "/rotor/stations/dashboard" {
        return Some(dashboard_stations(req, stats));
    }
    if p == "/users/503/playlists/9001" || p == "/users/503/playlists/9002" {
        let kind = p.rsplit('/').next().unwrap_or("9001");
        return Some(Reply::ok(&json!({
            "kind": kind.parse::<u64>().unwrap_or(9001),
            "title": "Playlist of the Day",
            "owner": { "uid": 503, "login": "yamusic-daily" },
            "trackCount": 2,
            "tracks": [
                { "id": 101, "track": track_json(101) },
                { "id": 102, "track": track_json(102) }
            ]
        })));
    }
    if p == "/feed" || p == "/users/42/likes/playlists" {
        return Some(extra_lists(req, stats));
    }
    if !p.starts_with("/users/42/") {
        return None;
    }
    if !authed(req) && (post || p.contains("/likes/albums") || p.contains("/likes/artists")) {
        return Some(Reply::err(401, "session-expired"));
    }
    match (req.method.as_str(), p) {
        ("GET", "/users/42/likes/albums") => Some(Reply::ok(&json!([
            { "timestamp": "2026-01-01T00:00:00+00:00", "album": album_json(55) },
            { "timestamp": "2026-01-02T00:00:00+00:00", "album": album_json(56) }
        ]))),
        ("GET", "/users/42/likes/artists") => {
            Some(Reply::ok(&json!([artist(7, "Synthetic Artist")])))
        }
        ("POST", "/users/42/playlists/1003/change-relative") => {
            Some(Reply::ok(&json!({ "kind": 1003, "revision": 8 })))
        }
        ("POST", _) if p.contains("/likes/") || p.contains("/dislikes/") => {
            Some(Reply::ok(&json!({ "revision": 10 })))
        }
        _ => None,
    }
}

fn foreign_list(uid: u64, kind: u64, title: &str) -> Value {
    json!({
        "kind": kind,
        "title": title,
        "owner": { "uid": uid, "login": format!("user{uid}") },
        "trackCount": 30,
        "visibility": "public"
    })
}

/// Liked lists of other users and the generated lists from `/feed`.
fn extra_lists(req: &Req, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    if stats
        .fail_extra_lists
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(500, "internal-error");
    }
    if req.path == "/feed" {
        return Reply::ok(&json!({
            "generatedPlaylists": [
                { "type": "playlistOfTheDay", "ready": true, "data": foreign_list(503, 9001, "Плейлист дня") },
                { "type": "neverHeard", "ready": true, "data": foreign_list(503, 9002, "Дежавю") },
                { "type": "missedLikes", "ready": false, "data": foreign_list(503, 9003, "Тайник") },
                { "type": "recentTracks", "ready": true, "data": foreign_list(503, 9001, "Плейлист дня") }
            ]
        }));
    }
    Reply::ok(&json!([
        { "timestamp": "2026-01-01T00:00:00+00:00", "playlist": foreign_list(77, 3, "Friend Mix") },
        { "timestamp": "2026-01-02T00:00:00+00:00", "playlist": { "kind": 1003, "title": "Synthetic Mix", "owner": { "uid": 42 } } }
    ]))
}

fn landing_mixes(req: &Req, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    if stats
        .fail_landing
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(500, "internal-error");
    }
    if stats
        .forbid_landing
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(403, "no-subscription");
    }
    Reply::ok(&json!({
        "blocks": [{
            "type": "personal-playlists",
            "entities": [
                { "data": { "type": "playlistOfTheDay", "ready": true, "data": foreign_list(503, 9001, "Playlist of the Day") } },
                { "data": { "type": "neverHeard", "ready": true, "data": foreign_list(503, 9002, "Deja Vu") } },
                { "data": { "type": "missedLikes", "ready": false, "data": foreign_list(503, 9003, "Not Ready") } }
            ]
        }]
    }))
}

fn dashboard_stations(req: &Req, stats: &MockStats) -> Reply {
    if !authed(req) {
        return Reply::err(401, "session-expired");
    }
    if stats
        .fail_dashboard
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(500, "internal-error");
    }
    if stats
        .forbid_dashboard
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Reply::err(403, "no-subscription");
    }
    Reply::ok(&json!({
        "dashboardId": "dash-1",
        "stations": [
            {
                "station": {
                    "id": { "type": "user", "tag": "onyourwave" },
                    "name": "My Wave"
                },
                "rupTitle": "My Wave"
            },
            {
                "station": {
                    "id": { "type": "mood", "tag": "calm" },
                    "name": "Calm",
                    "fullImageUrl": "avatars.yandex.net/get-music-content/1000/calm/%%"
                },
                "rupTitle": "Calm",
                "rupDescription": "Quiet tracks"
            }
        ]
    }))
}
