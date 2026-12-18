//! Local HTTP/1.1 mock emulating `amp-api.music.apple.com` and
//! `music.apple.com` (public web JWT bundle, rotation on 401, catalog,
//! charts, library, TTML lyrics, and rate-limit retries).

use crate::fixtures::{
    DEV_JWT_V1, DEV_JWT_V2, GOOD_USER_TOKEN, LIB_PLAYLIST_ID, LINE_TTML, PLAIN_TTML, PLAYLIST_ID,
    SYLLABLE_TTML, album_first_light, album_foreign_next, artist_echo_wave, artist_night_glass,
    catalog_playlist, library_album, library_artist, library_playlist, library_song_linked,
    library_song_uploaded, song_dawn, song_dusk, song_noon, song_starlight,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use url::Url;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) web_html_hits: AtomicUsize,
    pub(crate) web_js_hits: AtomicUsize,
    pub(crate) storefront_hits: AtomicUsize,
    pub(crate) bad_origin_headers: AtomicUsize,
    pub(crate) bloated_library_includes: AtomicUsize,
    pub(crate) rate_limited_hits: AtomicUsize,
    pub(crate) busy_attempts: AtomicUsize,
    pub(crate) station_next_hits: AtomicUsize,
    pub(crate) rotated_jwt: AtomicBool,
    pub(crate) large_library: AtomicBool,
    pub(crate) storefront_down: AtomicBool,
}

pub(crate) struct MockApple {
    addr: String,
    pub(crate) stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockApple {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .to_string();
        let stats = Arc::new(Stats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let srv_stats = Arc::clone(&stats);
        let srv_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !srv_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let st = Arc::clone(&srv_stats);
                        thread::spawn(move || {
                            let _ = handle_conn(stream, &st);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr,
            stats,
            stop,
            handle: Some(handle),
        })
    }

    pub(crate) fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(crate) fn rotate_dev_jwt(&self) {
        self.stats.rotated_jwt.store(true, Ordering::SeqCst);
    }
}

impl Drop for MockApple {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

struct Resp {
    status: u16,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn json(status: u16, v: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body: v.to_string(),
        }
    }

    fn text(status: u16, content_type: &'static str, body: String) -> Self {
        Self {
            status,
            content_type,
            headers: Vec::new(),
            body,
        }
    }

    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_owned(), v.to_owned()));
        self
    }
}

fn handle_conn(mut stream: TcpStream, stats: &Stats) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    if reader.read_line(&mut first)? == 0 {
        return Ok(());
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_owned();
    let raw_target = parts.next().unwrap_or("/");
    let mut headers = HashMap::new();
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
        line.clear();
    }
    let parsed = Url::parse(&format!("http://mock{raw_target}")).ok();
    let path = parsed
        .as_ref()
        .map_or_else(|| raw_target.to_owned(), |u| u.path().to_owned());
    let query: HashMap<String, String> = parsed.map_or_default(|u| {
        u.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    });

    let req = Req {
        method,
        path,
        query,
        headers,
    };
    let resp = route(&req, stats);
    let reason = match resp.status {
        200 => "OK",
        301 => "Moved Permanently",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    )?;
    for (k, v) in &resp.headers {
        write!(stream, "{k}: {v}\r\n")?;
    }
    write!(stream, "\r\n{}", resp.body)?;
    stream.flush()
}

fn active_jwt(stats: &Stats) -> &'static str {
    if stats.rotated_jwt.load(Ordering::SeqCst) {
        DEV_JWT_V2
    } else {
        DEV_JWT_V1
    }
}

fn route(req: &Req, stats: &Stats) -> Resp {
    // Web pages and JS bundle for public developer JWT discovery (emulates real
    // music.apple.com 301 redirect chain).
    if req.path == "/us/new" || req.path == "/us/browse" || req.path == "/" {
        return Resp::text(301, "text/plain", String::new()).with_header("Location", "/us/home");
    }
    if req.path == "/us/home" {
        stats.web_html_hits.fetch_add(1, Ordering::Relaxed);
        let html = r#"<!doctype html><html><head><script type="module" src="/assets/index~mock1.js"></script></head><body>Apple Music</body></html>"#;
        return Resp::text(200, "text/html", html.to_owned());
    }
    if req.path == "/assets/index~mock1.js" {
        stats.web_js_hits.fetch_add(1, Ordering::Relaxed);
        let jwt = active_jwt(stats);
        return Resp::text(
            200,
            "application/javascript",
            format!("const mkToken=\"{jwt}\";export default mkToken;"),
        );
    }

    // All /v1/ API calls require valid developer JWT and Apple Origin header
    if req.path.starts_with("/v1/") {
        if req.headers.get("origin").map(String::as_str) != Some("https://music.apple.com") {
            stats.bad_origin_headers.fetch_add(1, Ordering::Relaxed);
        }
        let expected_auth = format!("Bearer {}", active_jwt(stats));
        if req.headers.get("authorization").map(String::as_str) != Some(expected_auth.as_str()) {
            return Resp::json(
                401,
                &json!({ "errors": [{ "status": "401", "title": "Invalid JWT" }] }),
            );
        }
    }

    if req.path == "/v1/me/storefront" && stats.storefront_down.load(Ordering::Relaxed) {
        return Resp::json(403, &json!({ "errors": [{ "status": "403" }] }));
    }
    if req.path.starts_with("/v1/me/") {
        return route_me(req, stats);
    }
    if let Some(rest) = req.path.strip_prefix("/v1/catalog/")
        && let Some((sf, sub)) = rest.split_once('/')
    {
        return route_catalog(sf, sub, req, stats);
    }
    Resp::json(404, &json!({ "errors": [{ "status": "404" }] }))
}

fn route_me(req: &Req, stats: &Stats) -> Resp {
    let user_tok = req.headers.get("media-user-token").map(String::as_str);
    if user_tok != Some(GOOD_USER_TOKEN) {
        return Resp::json(
            401,
            &json!({ "errors": [{ "status": "401", "title": "Unauthorized" }] }),
        );
    }
    // Guard against recursive library include bloat (e.g. include=catalog,artists,albums)
    // which blows up real Apple Music library playlist track responses past 8 MiB.
    if let Some(inc) = req.query.get("include")
        && (inc.contains("artists") || inc.contains("albums"))
        && !req.path.starts_with("/v1/me/library/artists/")
    {
        stats
            .bloated_library_includes
            .fetch_add(1, Ordering::Relaxed);
    }
    let sf = "kz";
    match req.path.as_str() {
        "/v1/me/storefront" => {
            stats.storefront_hits.fetch_add(1, Ordering::Relaxed);
            Resp::json(
                200,
                &json!({
                    "data": [{
                        "id": "kz",
                        "type": "storefronts",
                        "attributes": { "name": "Kazakhstan", "defaultLanguageTag": "en-US" }
                    }]
                }),
            )
        }
        "/v1/me/library/songs" => {
            if stats.large_library.load(Ordering::Relaxed) {
                let all: Vec<Value> = (0..450_usize)
                    .map(|i| {
                        json!({
                            "id": format!("i.song{i}"),
                            "type": "library-songs",
                            "attributes": { "name": format!("Song {i}"), "durationInMillis": 180_000 }
                        })
                    })
                    .collect();
                let mut req_capped = req.query.clone();
                let requested = parse_usize(req, "limit", 100).min(100);
                req_capped.insert("limit".into(), requested.to_string());
                let capped = Req {
                    method: req.method.clone(),
                    path: req.path.clone(),
                    query: req_capped,
                    headers: req.headers.clone(),
                };
                return paged_data(&capped, &all, "/v1/me/library/songs");
            }
            let all = vec![library_song_linked(sf), library_song_uploaded()];
            paged_data(req, &all, "/v1/me/library/songs")
        }
        "/v1/me/library/songs/i.lib1" => {
            Resp::json(200, &json!({ "data": [library_song_linked(sf)] }))
        }
        "/v1/me/library/songs/i.uploaded9" => {
            Resp::json(200, &json!({ "data": [library_song_uploaded()] }))
        }
        "/v1/me/library/albums" => {
            let all = vec![library_album(sf, false)];
            paged_data(req, &all, "/v1/me/library/albums")
        }
        "/v1/me/library/albums/l.libal1" => {
            Resp::json(200, &json!({ "data": [library_album(sf, true)] }))
        }
        "/v1/me/library/albums/l.libal1/tracks" => {
            let all = vec![library_song_linked(sf), library_song_uploaded()];
            paged_data(req, &all, "/v1/me/library/albums/l.libal1/tracks")
        }
        "/v1/me/library/artists" => {
            let all = vec![library_artist(sf)];
            paged_data(req, &all, "/v1/me/library/artists")
        }
        "/v1/me/library/artists/r.libar1" => {
            Resp::json(200, &json!({ "data": [library_artist(sf)] }))
        }
        "/v1/me/library/playlists" => {
            let all = vec![library_playlist()];
            paged_data(req, &all, "/v1/me/library/playlists")
        }
        path if path == format!("/v1/me/library/playlists/{LIB_PLAYLIST_ID}/tracks") => {
            let all = vec![library_song_linked(sf), library_song_uploaded()];
            paged_data(req, &all, path)
        }
        "/v1/me/recommendations" => recommendations_resp(),
        path if path.starts_with("/v1/me/stations/next-tracks/") && req.method == "POST" => {
            let hit = stats.station_next_hits.fetch_add(1, Ordering::Relaxed);
            let tracks = if hit.is_multiple_of(2) {
                vec![song_dawn(sf), song_noon(sf)]
            } else {
                vec![song_dusk(sf), song_starlight(sf)]
            };
            Resp::json(200, &json!({ "data": tracks }))
        }
        _ => Resp::json(404, &json!({ "errors": [{ "status": "404" }] })),
    }
}

fn recommendations_resp() -> Resp {
    Resp::json(
        200,
        &json!({
            "data": [{
                "id": "rec-1",
                "type": "personal-recommendation",
                "attributes": { "title": { "stringForDisplay": "Made for You" } },
                "relationships": {
                    "contents": {
                        "data": [
                            {
                                "id": "ra.u-personal1",
                                "type": "stations",
                                "attributes": {
                                    "name": "My Station",
                                    "editorialNotes": { "short": "Made for you" }
                                }
                            },
                            {
                                "id": PLAYLIST_ID,
                                "type": "playlists",
                                "attributes": {
                                    "name": "Favorites Mix",
                                    "description": { "short": "Weekly favorites" }
                                }
                            }
                        ]
                    }
                }
            }]
        }),
    )
}

fn route_catalog(sf: &str, sub: &str, req: &Req, stats: &Stats) -> Resp {
    match sub {
        "search" => route_search(sf, req, stats),
        "charts" => route_charts(sf, req),
        "songs" => route_batch_songs(sf, req),
        "albums" => route_batch_albums(sf, req),
        "artists" => route_batch_artists(sf, req),
        "playlists" => route_batch_playlists(sf, req),
        "songs/1001" => Resp::json(200, &json!({ "data": [song_dawn(sf)] })),
        "songs/1002" => Resp::json(200, &json!({ "data": [song_noon(sf)] })),
        "songs/1003" => Resp::json(200, &json!({ "data": [song_dusk(sf)] })),
        "songs/1004" => Resp::json(200, &json!({ "data": [song_starlight(sf)] })),
        "songs/1001/station" => Resp::json(
            200,
            &json!({ "data": [{ "id": "ra.s-1001", "type": "stations", "attributes": { "name": "Dawn Station" } }] }),
        ),
        "artists/201/station" => Resp::json(
            200,
            &json!({ "data": [{ "id": "ra.a-201", "type": "stations", "attributes": { "name": "Night Glass Station" } }] }),
        ),
        "songs/1001/syllable-lyrics" => Resp::json(
            200,
            &json!({ "data": [{ "id": "1001", "type": "syllable-lyrics", "attributes": { "ttml": SYLLABLE_TTML } }] }),
        ),
        "songs/1002/syllable-lyrics" | "songs/1003/syllable-lyrics" => {
            Resp::json(404, &json!({ "errors": [{ "status": "404" }] }))
        }
        "songs/1002/lyrics" => Resp::json(
            200,
            &json!({ "data": [{ "id": "1002", "type": "lyrics", "attributes": { "ttml": LINE_TTML } }] }),
        ),
        "songs/1003/lyrics" => Resp::json(
            200,
            &json!({ "data": [{ "id": "1003", "type": "lyrics", "attributes": { "ttml": PLAIN_TTML } }] }),
        ),
        "albums/5001" => Resp::json(200, &json!({ "data": [album_first_light(sf, true)] })),
        "albums/5002" => Resp::json(200, &json!({ "data": [album_foreign_next(sf)] })),
        "albums/5001/tracks" => {
            let all = vec![song_dawn(sf), song_noon(sf), song_dusk(sf)];
            paged_data(req, &all, &format!("/v1/catalog/{sf}/albums/5001/tracks"))
        }
        "artists/201" => Resp::json(200, &json!({ "data": [artist_night_glass(sf, true)] })),
        "artists/202" => Resp::json(200, &json!({ "data": [artist_echo_wave(sf, true)] })),
        path if path == format!("playlists/{PLAYLIST_ID}/tracks") => {
            let all = vec![song_dawn(sf), song_starlight(sf)];
            paged_data(req, &all, &format!("/v1/catalog/{sf}/{path}"))
        }
        _ => Resp::json(404, &json!({ "errors": [{ "status": "404" }] })),
    }
}

fn route_search(sf: &str, req: &Req, stats: &Stats) -> Resp {
    let term = req.query.get("term").map_or("", String::as_str);
    if term == "slow" {
        thread::sleep(std::time::Duration::from_millis(250));
    }
    if term == "busy" {
        let n = stats.busy_attempts.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            return Resp::json(429, &json!({ "errors": [{ "status": "429" }] }))
                .with_header("Retry-After", "1");
        }
    }
    if term == "flood" {
        stats.rate_limited_hits.fetch_add(1, Ordering::Relaxed);
        return Resp::json(429, &json!({ "errors": [{ "status": "429" }] }))
            .with_header("Retry-After", "120");
    }

    let types = req
        .query
        .get("types")
        .map_or("songs,albums,artists,playlists", String::as_str);
    let offset = parse_usize(req, "offset", 0);
    let limit = parse_usize(req, "limit", 25);

    let mut results = serde_json::Map::new();
    if types.contains("songs") {
        let all = [song_dawn(sf), song_noon(sf)];
        results.insert(
            "songs".into(),
            slice_section(&all, offset, limit, sf, "songs"),
        );
    }
    if types.contains("albums") {
        let all = [album_first_light(sf, false)];
        results.insert(
            "albums".into(),
            slice_section(&all, offset, limit, sf, "albums"),
        );
    }
    if types.contains("artists") {
        let all = [artist_night_glass(sf, false)];
        results.insert(
            "artists".into(),
            slice_section(&all, offset, limit, sf, "artists"),
        );
    }
    if types.contains("playlists") {
        let all = [catalog_playlist(sf)];
        results.insert(
            "playlists".into(),
            slice_section(&all, offset, limit, sf, "playlists"),
        );
    }
    Resp::json(200, &json!({ "results": Value::Object(results) }))
}

fn slice_section(all: &[Value], offset: usize, limit: usize, sf: &str, kind: &str) -> Value {
    let page: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
    let has_more = offset.saturating_add(page.len()) < all.len();
    let mut obj = serde_json::Map::new();
    obj.insert("data".into(), Value::Array(page));
    if has_more {
        obj.insert(
            "next".into(),
            json!(format!(
                "/v1/catalog/{sf}/search?types={kind}&offset={}",
                offset + limit
            )),
        );
    }
    Value::Object(obj)
}

fn route_charts(sf: &str, req: &Req) -> Resp {
    let types = req.query.get("types").map_or("songs", String::as_str);
    let offset = parse_usize(req, "offset", 0);
    let limit = parse_usize(req, "limit", 25);
    let mut results = serde_json::Map::new();
    if types.contains("playlists") {
        let all = [catalog_playlist(sf)];
        let page: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
        let has_more = offset.saturating_add(page.len()) < all.len();
        let mut chart = json!({ "name": "Top Playlists", "data": page });
        if has_more && let Some(m) = chart.as_object_mut() {
            m.insert(
                "next".into(),
                json!(format!(
                    "/v1/catalog/{sf}/charts?types=playlists&offset={}",
                    offset + limit
                )),
            );
        }
        results.insert("playlists".into(), json!([chart]));
    }
    if types.contains("songs") {
        let all = [song_dawn(sf), song_starlight(sf)];
        let page: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
        let has_more = offset.saturating_add(page.len()) < all.len();
        let mut chart = json!({ "name": "Top Songs", "data": page });
        if has_more && let Some(m) = chart.as_object_mut() {
            m.insert(
                "next".into(),
                json!(format!(
                    "/v1/catalog/{sf}/charts?types=songs&offset={}",
                    offset + limit
                )),
            );
        }
        results.insert("songs".into(), json!([chart]));
    }
    Resp::json(200, &json!({ "results": Value::Object(results) }))
}

fn route_batch_songs(sf: &str, req: &Req) -> Resp {
    let ids = req.query.get("ids").map_or("", String::as_str);
    let data: Vec<Value> = ids
        .split(',')
        .filter_map(|id| match id.trim() {
            "1001" => Some(song_dawn(sf)),
            "1002" => Some(song_noon(sf)),
            "1003" => Some(song_dusk(sf)),
            "1004" => Some(song_starlight(sf)),
            _ => None,
        })
        .collect();
    Resp::json(200, &json!({ "data": data }))
}

fn route_batch_albums(sf: &str, req: &Req) -> Resp {
    let ids = req.query.get("ids").map_or("", String::as_str);
    let data: Vec<Value> = ids
        .split(',')
        .filter_map(|id| match id.trim() {
            "5001" => Some(album_first_light(sf, false)),
            _ => None,
        })
        .collect();
    Resp::json(200, &json!({ "data": data }))
}

fn route_batch_artists(sf: &str, req: &Req) -> Resp {
    let ids = req.query.get("ids").map_or("", String::as_str);
    let data: Vec<Value> = ids
        .split(',')
        .filter_map(|id| match id.trim() {
            "201" => Some(artist_night_glass(sf, false)),
            "202" => Some(artist_echo_wave(sf, false)),
            _ => None,
        })
        .collect();
    Resp::json(200, &json!({ "data": data }))
}

fn route_batch_playlists(sf: &str, req: &Req) -> Resp {
    let ids = req.query.get("ids").map_or("", String::as_str);
    let data: Vec<Value> = ids
        .split(',')
        .filter_map(|id| {
            if id.trim() == PLAYLIST_ID {
                Some(catalog_playlist(sf))
            } else {
                None
            }
        })
        .collect();
    Resp::json(200, &json!({ "data": data }))
}

fn parse_usize(req: &Req, key: &str, default: usize) -> usize {
    req.query
        .get(key)
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn paged_data(req: &Req, all: &[Value], base_path: &str) -> Resp {
    let offset = parse_usize(req, "offset", 0);
    let limit = parse_usize(req, "limit", 100);
    let page: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
    let has_more = offset.saturating_add(page.len()) < all.len();
    let mut obj = json!({
        "data": page,
        "meta": { "total": all.len() }
    });
    if has_more && let Some(m) = obj.as_object_mut() {
        m.insert(
            "next".into(),
            json!(format!(
                "{base_path}?offset={}&limit={limit}",
                offset + page.len()
            )),
        );
    }
    Resp::json(200, &obj)
}
