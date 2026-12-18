//! Local HTTP/1.1 mock of Spotify Accounts (`/api/token` with PKCE check),
//! the Web API in Development Mode shape (batch `?ids=` refused, search
//! `limit <= 10`, `/playlists/{id}/items`), and a ranged audio source.

use crate::fixtures::{
    AL, AR, AR2, PL_PRIVATE, PL_PUBLIC, T_DRM, T_FREE_AUDIO, T_GEO, T_OK, T_PREMIUM, T_TWO,
    album_full, artist, audio_file, paging, playlist, track,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) const GOOD_TOKENS: [&str; 4] = ["at-live", "at-linked", "at-refreshed", "at-catalog"];

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) refreshes: AtomicUsize,
    pub(crate) batch_attempts: AtomicUsize,
    pub(crate) single_fetches: AtomicUsize,
    pub(crate) audio_ranges: AtomicUsize,
    pub(crate) audio_requests: AtomicUsize,
    pub(crate) rate_limited: AtomicUsize,
    pub(crate) expected_challenge: Mutex<Option<String>>,
    pub(crate) following_calls: AtomicUsize,
    pub(crate) writes: Mutex<Vec<String>>,
    pub(crate) redirects: Mutex<Vec<String>>,
    pub(crate) me_rate_limited: std::sync::atomic::AtomicBool,
    pub(crate) tracks_rate_limited: std::sync::atomic::AtomicBool,
    pub(crate) catalog_grants: AtomicUsize,
    pub(crate) search_auth: Mutex<Vec<String>>,
    pub(crate) large_library: AtomicBool,
    pub(crate) playlists_forbidden: AtomicBool,
    /// `/me/playlists` announces a second page that answers 404.
    pub(crate) playlists_cut: AtomicBool,
}

pub(crate) struct Req {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) form: HashMap<String, String>,
    pub(crate) body: String,
}

pub(crate) struct Reply(pub(crate) u16, pub(crate) Vec<String>, pub(crate) Vec<u8>);

pub(crate) fn json_reply(status: u16, v: &Value) -> Reply {
    Reply(
        status,
        vec!["Content-Type: application/json".into()],
        v.to_string().into_bytes(),
    )
}

pub(crate) struct MockSpotify {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<Stats>,
    handle: Option<JoinHandle<()>>,
}

impl MockSpotify {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let audio = Arc::new(audio_file());
        let (stop_c, stats_c) = (Arc::clone(&stop), Arc::clone(&stats));
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let (st, au) = (Arc::clone(&stats_c), Arc::clone(&audio));
                        thread::spawn(move || serve(s, &st, &au));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr,
            stop,
            stats,
            handle: Some(handle),
        })
    }

    pub(crate) fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for MockSpotify {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn kv(raw: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect()
}

fn read_req(stream: &TcpStream) -> Option<Req> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0_u8; len];
    r.read_exact(&mut body).ok()?;
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    let path = path.trim_start_matches("/v1").to_owned();
    Some(Req {
        method,
        path,
        query: kv(q),
        headers,
        form: kv(&String::from_utf8_lossy(&body)),
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn serve(mut stream: TcpStream, stats: &Stats, audio: &[u8]) {
    let Some(req) = read_req(&stream) else { return };
    let Reply(code, headers, body) = route(&req, stats, audio);
    let mut head = format!(
        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for h in headers {
        head.push_str(&h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

pub(crate) fn token(req: &Req) -> Option<&str> {
    req.headers.get("authorization")?.strip_prefix("Bearer ")
}

fn route(req: &Req, stats: &Stats, audio: &[u8]) -> Reply {
    if req.method == "POST" && req.path == "/api/token" {
        let app = crate::mock_routes::client_credentials(req, stats);
        return app.unwrap_or_else(|| route_token(req, stats));
    }
    if let Some(r) = crate::mock_routes::extra(req, stats) {
        return r;
    }
    if !token(req).is_some_and(|t| GOOD_TOKENS.contains(&t)) {
        return json_reply(
            401,
            &json!({ "error": { "status": 401, "message": "The access token expired" } }),
        );
    }
    if let Some(id) = req.path.strip_prefix("/audio/") {
        return route_audio(req, id, stats, audio);
    }
    let q = |k: &str| req.query.get(k).map_or("", String::as_str);
    let num = |k: &str, d: usize| q(k).parse::<usize>().unwrap_or(d);
    match req.path.as_str() {
        "/me" => json_reply(
            200,
            &json!({ "id": "mockuser", "display_name": "Mock User" }),
        ),
        "/search" => route_search(req, stats),
        "/tracks" | "/albums" | "/artists" => {
            stats.batch_attempts.fetch_add(1, Ordering::Relaxed);
            json_reply(
                403,
                &json!({ "error": { "status": 403, "message": "Forbidden" } }),
            )
        }
        "/me/tracks" => {
            if stats.large_library.load(Ordering::Relaxed) {
                let all: Vec<Value> = (0..450_usize)
                    .map(|i| {
                        if i == 250 {
                            json!({ "added_at": "2026-01-01T00:00:00Z", "track": Value::Null })
                        } else {
                            let id = format!("TrackLarge{i:012}");
                            json!({
                                "added_at": "2026-01-01T00:00:00Z",
                                "track": {
                                    "id": id, "type": "track", "name": format!("Large {i}"),
                                    "artists": [artist(AR)], "duration_ms": 180_000
                                }
                            })
                        }
                    })
                    .collect();
                return page(&all, num("offset", 0), num("limit", 50).min(50));
            }
            let all: Vec<Value> = [T_OK, T_TWO, T_GEO]
                .iter()
                .map(|t| json!({ "added_at": "2026-01-01T00:00:00Z", "track": track(t) }))
                .collect();
            page(&all, num("offset", 0), num("limit", 20))
        }
        "/me/playlists" if stats.playlists_cut.load(Ordering::Relaxed) => {
            cut_playlists(num("offset", 0))
        }
        "/me/playlists" => page(
            &[
                playlist(PL_PRIVATE),
                playlist(PL_PUBLIC),
                json!({
                    "id": "DailyMix00000000000001",
                    "name": "Daily Mix 1",
                    "description": "Made for you",
                    "public": false,
                    "owner": { "id": "spotify", "display_name": "Spotify" },
                    "tracks": { "total": 2 },
                    "external_urls": { "spotify": "https://open.spotify.com/playlist/DailyMix00000000000001" }
                }),
            ],
            num("offset", 0),
            num("limit", 20),
        ),
        "/me/albums" => page(
            &[json!({ "added_at": "2026-01-01T00:00:00Z", "album": album_full() })],
            num("offset", 0),
            num("limit", 20),
        ),
        "/me/following" => {
            stats.following_calls.fetch_add(1, Ordering::Relaxed);
            let (items, after) = if q("after").is_empty() {
                (vec![artist(AR)], json!("c1"))
            } else {
                (vec![artist(AR2)], Value::Null)
            };
            json_reply(
                200,
                &json!({ "artists": { "items": items, "total": 2, "cursors": { "after": after } } }),
            )
        }
        p => route_entity(p, num("offset", 0), num("limit", 20), stats),
    }
}

fn page(all: &[Value], offset: usize, limit: usize) -> Reply {
    let items: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
    json_reply(200, &paging(&items, all.len(), offset + limit < all.len()))
}

fn cut_playlists(offset: usize) -> Reply {
    if offset > 0 {
        let body = json!({ "error": { "status": 404, "message": "Not found" } });
        return json_reply(404, &body);
    }
    json_reply(200, &paging(&[playlist(PL_PUBLIC)], 60, true))
}

fn route_entity(p: &str, offset: usize, limit: usize, stats: &Stats) -> Reply {
    let not_found = || {
        json_reply(
            404,
            &json!({ "error": { "status": 404, "message": "Not found" } }),
        )
    };
    if let Some(id) = p.strip_prefix("/tracks/") {
        stats.single_fetches.fetch_add(1, Ordering::Relaxed);
        return if id.starts_with("TrackDoesNotExist") {
            not_found()
        } else {
            json_reply(200, &track(id))
        };
    }
    match p.split('/').collect::<Vec<_>>().as_slice() {
        ["", "albums", AL] => json_reply(200, &album_full()),
        ["", "albums", AL, "tracks"] => {
            page(&[track(T_OK), track(T_TWO), track(T_GEO)], offset, limit)
        }
        ["", "artists", id] if [AR, AR2].contains(id) => json_reply(200, &artist(id)),
        ["", "artists", AR, "albums"] => page(&[album_full()], offset, limit),
        ["", "playlists", id] if [PL_PRIVATE, PL_PUBLIC].contains(id) => {
            json_reply(200, &playlist(id))
        }
        ["", "playlists", id, "items"] if [PL_PRIVATE, PL_PUBLIC].contains(id) => {
            let all = [
                json!({ "item": track(T_TWO) }),
                json!({ "item": { "id": null, "type": "episode", "name": "skip" } }),
                json!({ "item": track(T_OK) }),
            ];
            page(&all, offset, limit)
        }
        _ => not_found(),
    }
}

fn route_search(req: &Req, stats: &Stats) -> Reply {
    let q = req.query.get("q").map_or("", String::as_str);
    let limit: usize = req
        .query
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(5);
    if limit > 10 {
        return json_reply(
            400,
            &json!({ "error": { "status": 400, "message": "Invalid limit" } }),
        );
    }
    let retry = match q {
        "rate_limit" if stats.rate_limited.fetch_add(1, Ordering::Relaxed) == 0 => Some("1"),
        "ban" => Some("86400"),
        _ => None,
    };
    if let Some(secs) = retry {
        let mut r = json_reply(429, &json!({ "error": { "status": 429 } }));
        r.1.push(format!("Retry-After: {secs}"));
        return r;
    }
    let types = req.query.get("type").map_or("", String::as_str);
    let all = json!({
        "tracks": paging(&[track(T_OK), track(T_TWO)], 2, false),
        "albums": paging(&[album_full()], 1, false),
        "artists": paging(&[artist(AR)], 1, false),
        "playlists": paging(&[Value::Null, playlist(PL_PUBLIC)], 2, false)
    });
    let picked: serde_json::Map<String, Value> = all
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| types.split(',').any(|t| k.starts_with(t)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    json_reply(200, &Value::Object(picked))
}

fn route_token(req: &Req, stats: &Stats) -> Reply {
    let f = |k: &str| req.form.get(k).map_or("", String::as_str);
    let bad = || json_reply(400, &json!({ "error": "invalid_grant" }));
    if f("client_id") != "oauth-test-client" {
        return json_reply(400, &json!({ "error": "invalid_client" }));
    }
    match f("grant_type") {
        "authorization_code" => {
            if let Ok(mut r) = stats.redirects.lock() {
                r.push(f("redirect_uri").to_owned());
            }
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(f("code_verifier").as_bytes()));
            let expected = stats
                .expected_challenge
                .lock()
                .map_or_default(|g| g.clone());
            if f("code") != "mock-code" || expected.as_deref() != Some(challenge.as_str()) {
                return bad();
            }
            json_reply(
                200,
                &json!({ "access_token": "at-linked", "token_type": "Bearer", "expires_in": 3600, "refresh_token": "rt-1", "scope": "streaming" }),
            )
        }
        "refresh_token" if f("refresh_token") == "rt-1" => {
            stats.refreshes.fetch_add(1, Ordering::Relaxed);
            json_reply(
                200,
                &json!({ "access_token": "at-refreshed", "token_type": "Bearer", "expires_in": 3600 }),
            )
        }
        _ => bad(),
    }
}

fn route_audio(req: &Req, id: &str, stats: &Stats, audio: &[u8]) -> Reply {
    if id == "radio" {
        let prev = req.query.get("prev").map_or("", String::as_str);
        return if prev.is_empty() {
            json_reply(
                200,
                &json!({
                    "tracks": [
                        { "uri": format!("spotify:track:{T_OK}") },
                        { "uri": format!("spotify:track:{T_TWO}") }
                    ],
                    "next_page_url": "hm://radio-apollo/v3/stations/next?page=2"
                }),
            )
        } else {
            json_reply(
                200,
                &json!({
                    "tracks": [{ "uri": format!("spotify:track:{T_GEO}") }]
                }),
            )
        };
    }
    if id == "radio/next" {
        return json_reply(
            200,
            &json!({
                "tracks": [{ "uri": format!("spotify:track:{T_GEO}") }]
            }),
        );
    }
    if id.starts_with("radio/track/") {
        return json_reply(
            200,
            &json!({
                "mediaItems": [{ "uri": "spotify:playlist:DailyMix00000000000001" }]
            }),
        );
    }
    if id == "playlist/DailyMix00000000000001" {
        return json_reply(200, &json!({ "track_ids": [T_OK, T_TWO] }));
    }
    stats.audio_requests.fetch_add(1, Ordering::Relaxed);
    let code = match id {
        T_GEO => 451,
        T_FREE_AUDIO | T_PREMIUM => 402,
        T_DRM => 415,
        T_OK | T_TWO => 0,
        _ => 404,
    };
    if code != 0 {
        return Reply(code, Vec::new(), Vec::new());
    }
    stats.audio_ranges.fetch_add(1, Ordering::Relaxed);
    let total = audio.len();
    let range = req
        .headers
        .get("range")
        .and_then(|r| r.strip_prefix("bytes="))
        .unwrap_or("0-");
    let (a, b) = range.split_once('-').unwrap_or(("0", ""));
    let start: usize = a.parse().unwrap_or(0);
    let end: usize = b.parse().map_or(total - 1, |e: usize| e.min(total - 1));
    let body = audio.get(start..=end).unwrap_or_default().to_vec();
    Reply(
        206,
        vec![format!("Content-Range: bytes {start}-{end}/{total}")],
        body,
    )
}
