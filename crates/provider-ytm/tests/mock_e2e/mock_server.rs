//! Local HTTP/1.1 mock of `InnerTube` (`/youtubei/v1/*`) and a ranged
//! `videoplayback` media host. Cookies with `SAPISID=good` count as signed in.

use crate::fixtures::{
    ALBUM, ARTIST, PL_PRIVATE, PL_PUBLIC, PLAIN_VISITOR, V_BUCKET, V_CIPHER, V_OK, V_TWO,
    account_menu, album_card, album_page, artist_page, artist_row, audio, grid, logged_out, player,
    playlist_card, playlist_page, search_page, song_row,
};
use crate::fixtures_discovery::{
    TIMED_VISITOR, home_page, lyrics_page, music_app_lyrics, next_page, related_page,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) player_calls: AtomicUsize,
    pub(crate) media_ranges: AtomicUsize,
    pub(crate) rate_limited: AtomicUsize,
    pub(crate) expire_next_media: AtomicBool,
    pub(crate) bad_signatures: AtomicUsize,
    pub(crate) music_app_lyrics: AtomicUsize,
    pub(crate) music_app_cookies: AtomicUsize,
    pub(crate) new_visitors: AtomicUsize,
    pub(crate) new_player_visitors: AtomicUsize,
    pub(crate) bodies: Mutex<Vec<Value>>,
}

struct Req {
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Value,
}

struct Reply(u16, Vec<String>, Vec<u8>);

fn ok(v: &Value) -> Reply {
    Reply(
        200,
        vec!["Content-Type: application/json".into()],
        v.to_string().into_bytes(),
    )
}

pub(crate) struct MockYtm {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<Stats>,
    handle: Option<JoinHandle<()>>,
}

impl MockYtm {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let media = Arc::new(audio());
        let (stop_c, stats_c) = (Arc::clone(&stop), Arc::clone(&stats));
        let base = format!("http://{addr}");
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let (st, m, b) = (Arc::clone(&stats_c), Arc::clone(&media), base.clone());
                        thread::spawn(move || serve(s, &st, &m, &b));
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

impl Drop for MockYtm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_req(stream: &TcpStream) -> Option<Req> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let target = line.split_whitespace().nth(1)?.to_owned();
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
    Some(Req {
        path: path.to_owned(),
        query: url::form_urlencoded::parse(q.as_bytes())
            .into_owned()
            .collect(),
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

fn serve(mut stream: TcpStream, stats: &Stats, media: &[u8], base: &str) {
    let Some(req) = read_req(&stream) else { return };
    let Reply(code, mut headers, body) = route(&req, stats, media, base);
    if let Some(c) = req.headers.get("cookie")
        && c.contains("ROTATE=1")
        && !c.contains("SIDCC=rotated")
    {
        headers.push(
            "Set-Cookie: SIDCC=rotated; expires=Sat, 12-Dec-2099 10:00:00 GMT; path=/; domain=.youtube.com; priority=high".into(),
        );
    }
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

/// `Some(true)` signed in, `Some(false)` stale cookies, `None` anonymous.
fn signed_in(req: &Req, stats: &Stats) -> Option<bool> {
    let cookie = req.headers.get("cookie")?;
    let auth = req.headers.get("authorization").map_or("", String::as_str);
    let well_formed =
        auth.starts_with("SAPISIDHASH ") && auth.len() == "SAPISIDHASH ".len() + 11 + 40;
    if !well_formed {
        stats.bad_signatures.fetch_add(1, Ordering::Relaxed);
    }
    Some(cookie.contains("SAPISID=good") && well_formed)
}

fn client_name(req: &Req) -> &str {
    req.body
        .pointer("/context/client/clientName")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn route(req: &Req, stats: &Stats, media: &[u8], base: &str) -> Reply {
    if req.path == "/videoplayback" {
        return route_media(req, stats, media);
    }
    let Some(endpoint) = req.path.strip_prefix("/youtubei/v1/") else {
        return Reply(404, Vec::new(), Vec::new());
    };
    if let Ok(mut b) = stats.bodies.lock() {
        b.push(req.body.clone());
    }
    let token = req.query.get("continuation").map(String::as_str);
    let session = signed_in(req, stats);
    let s = |k: &str| req.body.get(k).and_then(Value::as_str).unwrap_or("");
    match endpoint {
        "account/account_menu" => match session {
            Some(true) => ok(&account_menu()),
            _ => ok(&logged_out()),
        },
        "search" => route_search(s("query"), s("params"), token, stats),
        "next" => ok(&next_page(s("videoId"), s("playlistId"), token)),
        "player" => {
            stats.player_calls.fetch_add(1, Ordering::Relaxed);
            let video = s("videoId");
            if video != V_BUCKET {
                return ok(&player(video, base, 4_102_444_800));
            }
            let visitor = req
                .body
                .pointer("/context/client/visitorData")
                .and_then(Value::as_str);
            // The second new visitor is the first to get plain URLs.
            let plain = match visitor {
                Some(v) => v == PLAIN_VISITOR,
                None => stats.new_player_visitors.fetch_add(1, Ordering::Relaxed) == 1,
            };
            let (as_video, id) = if plain {
                (V_OK, PLAIN_VISITOR)
            } else {
                (V_CIPHER, "CgtTeW50aENpcGhlcg")
            };
            let mut page = player(as_video, base, 4_102_444_800);
            if let Some(map) = page.as_object_mut() {
                map.insert("responseContext".into(), json!({ "visitorData": id }));
            }
            ok(&page)
        }
        "browse" if s("browseId").starts_with("MPLYt_") && client_name(req) == "ANDROID_MUSIC" => {
            stats.music_app_lyrics.fetch_add(1, Ordering::Relaxed);
            if req.headers.contains_key("cookie") || req.headers.contains_key("authorization") {
                stats.music_app_cookies.fetch_add(1, Ordering::Relaxed);
            }
            let visitor = req
                .body
                .pointer("/context/client/visitorData")
                .and_then(Value::as_str);
            // Upstream gives cues only to some visitors: here the second new one.
            let timed = match visitor {
                Some(v) => v == TIMED_VISITOR,
                None => stats.new_visitors.fetch_add(1, Ordering::Relaxed) == 1,
            };
            music_app_lyrics(s("browseId"), timed)
                .map_or_else(|| Reply(404, Vec::new(), Vec::new()), |page| ok(&page))
        }
        "browse" => {
            if session == Some(false) {
                return ok(&logged_out());
            }
            route_browse(s("browseId"), token, session == Some(true))
        }
        _ => Reply(404, Vec::new(), Vec::new()),
    }
}

fn route_search(query: &str, params: &str, token: Option<&str>, stats: &Stats) -> Reply {
    if query == "rate_limit" && stats.rate_limited.fetch_add(1, Ordering::Relaxed) == 0 {
        return Reply(429, vec!["Retry-After: 0".into()], b"{}".to_vec());
    }
    if query == "ban" {
        return Reply(429, vec!["Retry-After: 3600".into()], b"{}".to_vec());
    }
    match (params.is_empty(), token) {
        (true, None) => ok(&search_page(
            &[
                song_row(V_OK, true, None),
                album_card(),
                artist_row(ARTIST, "Synth Artist"),
                playlist_card(PL_PUBLIC, "Public Mix"),
            ],
            None,
            true,
        )),
        (false, None) => ok(&search_page(
            &[song_row(V_OK, true, None), song_row(V_TWO, true, None)],
            Some("s-p1"),
            true,
        )),
        (_, Some("s-p1")) => ok(&search_page(
            &[song_row("TrackThr003", true, None)],
            None,
            false,
        )),
        _ => ok(&json!({})),
    }
}

fn route_browse(id: &str, token: Option<&str>, signed_in: bool) -> Reply {
    if let Some(t) = token {
        let (list, page) = t.split_once("-p").unwrap_or((t, "0"));
        return match list {
            "lib" => ok(&grid(&[playlist_card(PL_PUBLIC, "Saved Public")], None)),
            _ => ok(&playlist_page(list, page.parse().unwrap_or(0), false)),
        };
    }
    let personal = id.starts_with("FE") || id == "VLLM" || id == format!("VL{PL_PRIVATE}");
    if personal && !signed_in {
        return ok(&logged_out());
    }
    if id.starts_with("MPLYt_") {
        return ok(&lyrics_page());
    }
    if let Some(seed) = id.strip_prefix("MPTRt_") {
        return ok(&related_page(seed));
    }
    match id {
        ALBUM => ok(&album_page()),
        ARTIST => ok(&artist_page()),
        "FEmusic_home" => ok(&home_page()),
        "FEmusic_liked_playlists" => ok(&grid(
            &[
                playlist_card("LM", "Liked Music"),
                playlist_card(PL_PRIVATE, "My Drafts"),
            ],
            Some("lib-p1"),
        )),
        "FEmusic_liked_albums" => ok(&grid(&[album_card()], None)),
        "FEmusic_library_corpus_artists" => ok(&grid(&[artist_row(ARTIST, "Synth Artist")], None)),
        "VLLM" => ok(&playlist_page("LM", 0, false)),
        "VLRDTMAK5uy_mix1" | "VLRDTMAK5uy_disc" => ok(&playlist_page("mix1", 0, false)),
        _ if id == format!("VL{PL_PRIVATE}") => ok(&playlist_page(PL_PRIVATE, 0, true)),
        _ if id == format!("VL{PL_PUBLIC}") => ok(&playlist_page(PL_PUBLIC, 0, false)),
        _ => Reply(404, Vec::new(), Vec::new()),
    }
}

fn route_media(req: &Req, stats: &Stats, media: &[u8]) -> Reply {
    if stats.expire_next_media.swap(false, Ordering::Relaxed) {
        return Reply(403, Vec::new(), Vec::new());
    }
    if !matches!(
        req.query.get("id").map(String::as_str),
        Some(V_OK | V_TWO | "TrackCph001" | "TrackBot001")
    ) {
        return Reply(404, Vec::new(), Vec::new());
    }
    stats.media_ranges.fetch_add(1, Ordering::Relaxed);
    let total = media.len();
    let range = req
        .headers
        .get("range")
        .and_then(|r| r.strip_prefix("bytes="))
        .unwrap_or("0-");
    let (a, b) = range.split_once('-').unwrap_or(("0", ""));
    let start: usize = a.parse().unwrap_or(0);
    let end: usize = b.parse().map_or(total - 1, |e: usize| e.min(total - 1));
    let body = media.get(start..=end).unwrap_or_default().to_vec();
    Reply(
        206,
        vec![format!("Content-Range: bytes {start}-{end}/{total}")],
        body,
    )
}
