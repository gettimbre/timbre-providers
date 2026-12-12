//! Local HTTP/1.1 mock of the Qobuz `api.json/0.2` endpoints plus a ranged
//! media host. Checks `X-App-Id`, the user token and the `request_sig` md5.

use crate::fixtures::{
    ALBUM, APP_ID, APP_SECRET, FREE_TOKEN, GOOD_TOKEN, album, artist, favorites, media, media_size,
    playlist, search, track, track_max, user_playlists,
};
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) file_url_calls: AtomicUsize,
    pub(crate) bad_signatures: AtomicUsize,
    pub(crate) media_ranges: AtomicUsize,
    pub(crate) short_429s: AtomicUsize,
    pub(crate) long_429s: AtomicUsize,
    pub(crate) rate_limited: AtomicUsize,
    pub(crate) expire_next_media: AtomicBool,
    pub(crate) writes: Mutex<Vec<(String, HashMap<String, String>)>>,
}

struct Req {
    method: String,
    path: String,
    args: HashMap<String, String>,
    headers: HashMap<String, String>,
}

struct Reply(u16, Vec<String>, Vec<u8>);

fn ok(v: &Value) -> Reply {
    Reply(
        200,
        vec!["Content-Type: application/json".into()],
        v.to_string().into_bytes(),
    )
}

fn fail(status: u16, msg: &str) -> Reply {
    let body = json!({ "status": "error", "code": status, "message": msg });
    Reply(
        status,
        vec!["Content-Type: application/json".into()],
        body.to_string().into_bytes(),
    )
}

pub(crate) struct MockQobuz {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<Stats>,
    handle: Option<JoinHandle<()>>,
}

impl MockQobuz {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let (stop_c, stats_c) = (Arc::clone(&stop), Arc::clone(&stats));
        let base = format!("http://{addr}");
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let (st, b) = (Arc::clone(&stats_c), base.clone());
                        thread::spawn(move || serve(s, &st, &b));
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

    pub(crate) fn writes(&self) -> Vec<(String, HashMap<String, String>)> {
        self.stats
            .writes
            .lock()
            .map_or_else(|_| Vec::new(), |w| w.clone())
    }
}

impl Drop for MockQobuz {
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
    let mut args: HashMap<String, String> = url::form_urlencoded::parse(q.as_bytes())
        .into_owned()
        .collect();
    args.extend(url::form_urlencoded::parse(&body).into_owned());
    Some(Req {
        method,
        path: path.to_owned(),
        args,
        headers,
    })
}

fn serve(mut stream: TcpStream, stats: &Stats, base: &str) {
    let Some(req) = read_req(&stream) else { return };
    let Reply(code, headers, body) = route(&req, stats, base);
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

fn arg_n(req: &Req, key: &str, default: usize) -> usize {
    req.args
        .get(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn hex_md5(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

const PERSONAL: [&str; 8] = [
    "user/login",
    "favorite/getUserFavorites",
    "favorite/create",
    "favorite/delete",
    "playlist/getUserPlaylists",
    "playlist/addTracks",
    "playlist/deleteTracks",
    "playlist/subscribe",
];

fn route(req: &Req, stats: &Stats, base: &str) -> Reply {
    if let Some(rest) = req.path.strip_prefix("/media/") {
        return media_range(req, rest, stats);
    }
    let Some(ep) = req.path.strip_prefix("/api.json/0.2/") else {
        return fail(404, "no route");
    };
    if req.headers.get("x-app-id").map(String::as_str) != Some(APP_ID) {
        return fail(400, "Invalid or missing app_id parameter");
    }
    let token = req.headers.get("x-user-auth-token").map(String::as_str);
    if PERSONAL.contains(&ep) && token != Some(GOOD_TOKEN) {
        return fail(401, "User authentication is required.");
    }
    if req.args.get("query").map(String::as_str) == Some("ratelimit") {
        stats.rate_limited.fetch_add(1, Ordering::Relaxed);
        if stats.short_429s.fetch_add(1, Ordering::Relaxed) == 0 {
            return Reply(429, vec!["Retry-After: 1".into()], Vec::new());
        }
    }
    if req.args.get("query").map(String::as_str) == Some("slowlimit") {
        stats.long_429s.fetch_add(1, Ordering::Relaxed);
        return Reply(429, vec!["Retry-After: 120".into()], Vec::new());
    }
    let offset = arg_n(req, "offset", 0);
    let limit = arg_n(req, "limit", 50);
    let id = |k: &str| req.args.get(k).cloned().unwrap_or_default();
    match ep {
        "catalog/search" => ok(&search(
            req.args.get("type").map(String::as_str),
            offset,
            limit,
        )),
        "track/get" => match id("track_id").parse::<u64>().map(|t| track(t, true)) {
            Ok(v) if !v.is_null() => ok(&v),
            _ => fail(404, "No result matching given argument"),
        },
        "album/get" if id("album_id") == ALBUM => ok(&album(offset, limit)),
        "artist/get" if id("artist_id") == "100" => {
            let mut a = artist(100);
            if let Some(m) = a.as_object_mut() {
                let albums = json!({ "items": [album(0, 0)], "total": 1 });
                m.insert("albums".into(), albums);
                let tops: Vec<Value> = [1002, 1001].iter().map(|t| track(*t, true)).collect();
                m.insert("tracks".into(), json!({ "items": tops, "total": 2 }));
            }
            ok(&a)
        }
        "artist/getSimilarArtists" if id("artist_id") == "100" => {
            ok(&json!({ "artists": { "items": [artist(101)], "total": 1 } }))
        }
        "playlist/get" => match id("playlist_id").as_str() {
            "500" => ok(&playlist(500, offset, limit)),
            "501" if token == Some(GOOD_TOKEN) => ok(&playlist(501, offset, limit)),
            "501" => fail(401, "private playlist"),
            _ => fail(404, "No result matching given argument"),
        },
        "user/login" => {
            ok(&json!({ "user": { "id": 4242, "login": "mock", "display_name": "Mock Listener" } }))
        }
        "favorite/getUserFavorites" => ok(&favorites(&id("type"), offset, limit)),
        "playlist/getUserPlaylists" => ok(&user_playlists(offset, limit)),
        "favorite/create"
        | "favorite/delete"
        | "playlist/addTracks"
        | "playlist/deleteTracks"
        | "playlist/subscribe" => {
            if req.method != "POST" {
                return fail(405, "POST only");
            }
            if let Ok(mut w) = stats.writes.lock() {
                w.push((ep.to_owned(), req.args.clone()));
            }
            ok(&json!({ "status": "success" }))
        }
        "track/getFileUrl" => file_url(req, stats, base),
        _ => fail(404, "No result matching given argument"),
    }
}

fn file_url(req: &Req, stats: &Stats, base: &str) -> Reply {
    stats.file_url_calls.fetch_add(1, Ordering::Relaxed);
    let get = |k: &str| req.args.get(k).cloned().unwrap_or_default();
    let (tid, fid, ts) = (get("track_id"), get("format_id"), get("request_ts"));
    let expect = hex_md5(&format!(
        "trackgetFileUrlformat_id{fid}intentstreamtrack_id{tid}{ts}{APP_SECRET}"
    ));
    if get("intent") != "stream" || get("request_sig") != expect {
        stats.bad_signatures.fetch_add(1, Ordering::Relaxed);
        return fail(400, "Invalid Request Signature parameter (request_sig)");
    }
    let (Ok(t), Ok(f)) = (tid.parse::<u64>(), fid.parse::<u64>()) else {
        return fail(400, "bad ids");
    };
    let Some((bits, khz)) = track_max(t) else {
        return fail(404, "No result matching given argument");
    };
    match t {
        1005 => {
            return ok(
                &json!({ "track_id": t, "restrictions": [{ "code": "TrackUnavailableInThisCountry" }] }),
            );
        }
        1006 => {
            return ok(
                &json!({ "track_id": t, "restrictions": [{ "code": "TrackRestrictedByRightHolders" }] }),
            );
        }
        _ => {}
    }
    let cap = match (bits, khz) {
        (24, k) if k > 96.0 => 27,
        (24, _) => 7,
        _ => 6,
    };
    let rank = |x: u64| [5, 6, 7, 27].iter().position(|y| *y == x).unwrap_or(0);
    let got = if rank(f) > rank(cap) { cap } else { f };
    let (mime, depth, rate) = match got {
        27 => ("audio/flac", Some(24), khz),
        7 => ("audio/flac", Some(24), khz.min(96.0)),
        6 => ("audio/flac", Some(16), 44.1),
        _ => ("audio/mpeg", None, 44.1),
    };
    let mut body = json!({
        "track_id": t, "duration": 200, "format_id": got, "mime_type": mime,
        "sampling_rate": rate, "bit_depth": depth,
        "url": format!("{base}/media/{t}/{got}?etsp=4102444800&hmac=synthetic"),
    });
    let free = req.headers.get("x-user-auth-token").map(String::as_str) == Some(FREE_TOKEN);
    if (t == 1004 || free)
        && let Some(m) = body.as_object_mut()
    {
        m.insert("sample".into(), json!(true));
        m.insert(
            "restrictions".into(),
            json!([{ "code": "TrackRestrictedByPurchaseCredentials" }]),
        );
    }
    ok(&body)
}

fn media_range(req: &Req, rest: &str, stats: &Stats) -> Reply {
    stats.media_ranges.fetch_add(1, Ordering::Relaxed);
    if stats.expire_next_media.swap(false, Ordering::Relaxed) {
        return Reply(403, Vec::new(), Vec::new());
    }
    let mut ids = rest.split('/').filter_map(|s| s.parse::<u64>().ok());
    let (Some(t), Some(f)) = (ids.next(), ids.next()) else {
        return Reply(404, Vec::new(), Vec::new());
    };
    let body = media(t, f);
    let total = media_size(f);
    let range = req
        .headers
        .get("range")
        .and_then(|r| r.strip_prefix("bytes="))
        .unwrap_or("0-");
    let (a, b) = range.split_once('-').unwrap_or(("0", ""));
    let start = a.parse::<usize>().unwrap_or(0);
    let end = b.parse::<usize>().unwrap_or(total - 1).min(total - 1);
    if start > end {
        return Reply(416, Vec::new(), Vec::new());
    }
    let slice = body.get(start..=end).map_or_else(Vec::new, <[u8]>::to_vec);
    Reply(
        206,
        vec![format!("Content-Range: bytes {start}-{end}/{total}")],
        slice,
    )
}
