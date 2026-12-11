//! Local HTTP/1.1 mock of bandcamp.com: artist sites under `/site/{sub}`,
//! the search and fan APIs, and a ranged `mp3-128` stream host.

use crate::fixtures::{
    FAN_ID, GOOD_COOKIE, collection, first_light, following, late_hours, media, media_size,
    music_page, redownload_urls, search, track_page, wishlist,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const BASE_TS: u64 = 1_700_000_000;

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) pages: AtomicUsize,
    pub(crate) media_ranges: AtomicUsize,
    pub(crate) short_429s: AtomicUsize,
    pub(crate) rate_limited: AtomicUsize,
    pub(crate) fan_calls: AtomicUsize,
    pub(crate) bad_user_agent: AtomicUsize,
}

struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

struct Reply(u16, Vec<String>, Vec<u8>);

fn json_reply(v: &Value) -> Reply {
    Reply(
        200,
        vec!["Content-Type: application/json".into()],
        v.to_string().into_bytes(),
    )
}

fn html(s: String) -> Reply {
    Reply(
        200,
        vec!["Content-Type: text/html; charset=utf-8".into()],
        s.into_bytes(),
    )
}

fn status(code: u16) -> Reply {
    Reply(
        code,
        vec!["Content-Type: text/plain".into()],
        b"error".to_vec(),
    )
}

pub(crate) struct MockBandcamp {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<Stats>,
    handle: Option<JoinHandle<()>>,
}

impl MockBandcamp {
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
}

impl Drop for MockBandcamp {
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
    let path = target
        .split_once('?')
        .map_or(target.as_str(), |(p, _)| p)
        .to_owned();
    Some(Req {
        method,
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

fn serve(mut stream: TcpStream, stats: &Stats, base: &str) {
    let Some(req) = read_req(&stream) else { return };
    if req
        .headers
        .get("user-agent")
        .is_none_or(|ua| !ua.starts_with("timbre-provider-bandcamp"))
    {
        stats.bad_user_agent.fetch_add(1, Ordering::Relaxed);
    }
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

fn stream_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        + 3600
}

fn route(req: &Req, stats: &Stats, base: &str) -> Reply {
    if let Some(id) = req.path.strip_prefix("/stream/") {
        return media_range(req, id, stats);
    }
    if let Some(rest) = req.path.strip_prefix("/site/") {
        stats.pages.fetch_add(1, Ordering::Relaxed);
        let (sub, path) = rest.split_once('/').unwrap_or((rest, ""));
        if sub != crate::fixtures::SUB || req.method != "GET" {
            return status(404);
        }
        let ts = stream_ts();
        return match path {
            "music" => html(music_page()),
            "album/first-light" => html(first_light(base, ts)),
            "album/late-hours" => html(late_hours(base, ts)),
            p => p
                .strip_prefix("track/")
                .and_then(|slug| track_page(base, ts, slug))
                .map_or_else(|| status(404), html),
        };
    }
    match req.path.as_str() {
        "/api/bcsearch_public_api/1/autocomplete_elastic" => search_api(req, stats),
        "/api/fan/2/collection_summary" => match cookie(req) {
            Some(GOOD_COOKIE) => json_reply(&json!({
                "fan_id": FAN_ID,
                "collection_summary": { "fan_id": FAN_ID, "username": "nightlistener", "url": "https://bandcamp.com/nightlistener" }
            })),
            Some(_) => json_reply(&json!({ "error": true, "error_message": "not logged in" })),
            None => status(401),
        },
        "/api/fancollection/1/collection_items" => fan_list(req, stats, &collection(BASE_TS), true),
        "/api/fancollection/1/wishlist_items" => fan_list(req, stats, &wishlist(BASE_TS), false),
        "/api/fancollection/1/following_bands" => fan_list(req, stats, &following(BASE_TS), false),
        _ => status(404),
    }
}

fn cookie(req: &Req) -> Option<&str> {
    req.headers
        .get("cookie")?
        .split(';')
        .find_map(|c| c.trim().strip_prefix("identity="))
}

fn search_api(req: &Req, stats: &Stats) -> Reply {
    let text = req
        .body
        .get("search_text")
        .and_then(Value::as_str)
        .unwrap_or("");
    let full = req.body.get("full_page").and_then(Value::as_bool) == Some(true);
    if req.method != "POST" || !full || !req.body.get("fan_id").is_some_and(Value::is_null) {
        return status(400);
    }
    if text == "flood" {
        stats.rate_limited.fetch_add(1, Ordering::Relaxed);
        return Reply(429, vec!["Retry-After: 120".into()], Vec::new());
    }
    if text == "busy" && stats.short_429s.fetch_add(1, Ordering::Relaxed) == 0 {
        return Reply(429, vec!["Retry-After: 1".into()], Vec::new());
    }
    let filter = req
        .body
        .get("search_filter")
        .and_then(Value::as_str)
        .unwrap_or("");
    json_reply(&search(filter))
}

fn token_ts(t: &str) -> u64 {
    t.split(':')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn fan_list(req: &Req, stats: &Stats, rows: &[Value], purchases: bool) -> Reply {
    stats.fan_calls.fetch_add(1, Ordering::Relaxed);
    if cookie(req) != Some(GOOD_COOKIE) {
        return status(401);
    }
    if req.body.get("fan_id").and_then(Value::as_u64) != Some(FAN_ID) {
        return status(400);
    }
    let older = req
        .body
        .get("older_than_token")
        .and_then(Value::as_str)
        .map_or(u64::MAX, token_ts);
    let count = req.body.get("count").and_then(Value::as_u64).unwrap_or(20);
    let after: Vec<&Value> = rows
        .iter()
        .filter(|r| r.get("token").and_then(Value::as_str).map_or(0, token_ts) < older)
        .collect();
    let page: Vec<Value> = after
        .iter()
        .take(usize::try_from(count).unwrap_or(20))
        .map(|v| (*v).clone())
        .collect();
    let more = after.len() > page.len();
    let last = page.last().and_then(|v| v.get("token")).cloned();
    let key = if req.path.ends_with("following_bands") {
        "followeers"
    } else {
        "items"
    };
    let mut out = json!({ "more_available": more, "last_token": last });
    if let Some(m) = out.as_object_mut() {
        m.insert(key.into(), json!(page));
        if purchases {
            m.insert("redownload_urls".into(), redownload_urls());
        }
    }
    json_reply(&out)
}

fn media_range(req: &Req, rest: &str, stats: &Stats) -> Reply {
    stats.media_ranges.fetch_add(1, Ordering::Relaxed);
    let Ok(id) = rest.parse::<u64>() else {
        return status(404);
    };
    if !matches!(id, 101 | 103 | 201) {
        return status(404);
    }
    let data = media(id);
    let total = media_size(id);
    let range = req
        .headers
        .get("range")
        .and_then(|r| r.strip_prefix("bytes="))
        .map(str::to_owned);
    let Some(range) = range else {
        return Reply(200, vec!["Content-Type: audio/mpeg".into()], data);
    };
    let (a, b) = range.split_once('-').unwrap_or(("0", ""));
    let start: u64 = a.parse().unwrap_or(0);
    let end: u64 = b.parse().unwrap_or(total - 1).min(total - 1);
    if start > end {
        return status(416);
    }
    let slice = data
        .get(usize::try_from(start).unwrap_or(0)..=usize::try_from(end).unwrap_or(0))
        .map_or_else(Vec::new, <[u8]>::to_vec);
    Reply(
        206,
        vec![
            "Content-Type: audio/mpeg".into(),
            format!("Content-Range: bytes {start}-{end}/{total}"),
        ],
        slice,
    )
}
