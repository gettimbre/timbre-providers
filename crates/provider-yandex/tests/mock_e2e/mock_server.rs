//! Deterministic local HTTP/1.1 mock of the Yandex Music API surface used by
//! the plugin: `{"result": ...}` envelopes, OAuth checks, signed
//! `/get-file-info` verification, ranged `encraw` media, and a one-shot `429`.

use crate::fixtures::{
    album_json, album_with_tracks_json, download_info, encrypted_media, envelope, likes_json,
    paged_search_json, playlist_json, search_json, track_json,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) const VALID_TOKEN: &str = "ym-oauth-test-token";
pub(crate) const TEST_SIGN_KEY: &str = "mock-sign-key-not-real";

#[derive(Default)]
pub(crate) struct MockStats {
    pub(crate) batch_fetches: AtomicUsize,
    pub(crate) file_info_hits: AtomicUsize,
    pub(crate) bad_signs: AtomicUsize,
    pub(crate) media_hits: AtomicUsize,
    pub(crate) rate_limit_hits: AtomicUsize,
    pub(crate) search_pages: AtomicUsize,
    /// Media or lyrics fetches (URLs taken from upstream JSON) that carried auth.
    pub(crate) leaked_auth: AtomicUsize,
    pub(crate) fail_extra_lists: AtomicBool,
    pub(crate) fail_landing: AtomicBool,
    pub(crate) fail_dashboard: AtomicBool,
    pub(crate) forbid_dashboard: AtomicBool,
    pub(crate) forbid_landing: AtomicBool,
    pub(crate) empty_feedback_reply: AtomicBool,
    pub(crate) use_rotor_session: AtomicBool,
    pub(crate) hits: Mutex<Vec<Hit>>,
}

/// A write-side request the plugin sent, kept for assertions.
#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub(crate) path: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) form: HashMap<String, String>,
    pub(crate) body: String,
}

impl MockStats {
    pub(crate) fn hits_on(&self, prefix: &str) -> Vec<Hit> {
        self.hits.lock().map_or_default(|h| {
            h.iter()
                .filter(|x| x.path.starts_with(prefix))
                .cloned()
                .collect()
        })
    }
}

pub(crate) struct Req {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) form: HashMap<String, String>,
    pub(crate) body: String,
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) ctype: &'static str,
    pub(crate) headers: Vec<String>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn json(status: u16, body: String) -> Self {
        Self {
            status,
            ctype: "application/json",
            headers: Vec::new(),
            body: body.into_bytes(),
        }
    }

    pub(crate) fn ok(result: &Value) -> Self {
        Self::json(200, envelope(result))
    }

    pub(crate) fn err(status: u16, name: &str) -> Self {
        Self::json(status, json!({ "error": { "name": name } }).to_string())
    }
}

pub(crate) struct MockYmServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<MockStats>,
    handle: Option<JoinHandle<()>>,
}

impl MockYmServer {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(MockStats::default());
        let media = Arc::new(encrypted_media());
        let (stop_c, stats_c) = (Arc::clone(&stop), Arc::clone(&stats));
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (stats_t, media_t) = (Arc::clone(&stats_c), Arc::clone(&media));
                        thread::spawn(move || handle_conn(stream, addr, &stats_t, &media_t));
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

    pub(crate) fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for MockYmServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn parse_kv(raw: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect()
}

fn read_req(stream: &TcpStream) -> Option<Req> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0_u8; len];
    reader.read_exact(&mut body).ok()?;
    let (path, raw_query) = target.split_once('?').unwrap_or((&target, ""));
    let body = String::from_utf8_lossy(&body).into_owned();
    Some(Req {
        method,
        path: path.to_owned(),
        query: parse_kv(raw_query),
        headers,
        form: parse_kv(&body),
        body,
    })
}

fn handle_conn(mut stream: TcpStream, addr: SocketAddr, stats: &MockStats, media: &[u8]) {
    let Some(req) = read_req(&stream) else {
        return;
    };
    let reply = route(&req, &format!("http://{addr}"), stats, media);
    let mut head = format!(
        "HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.ctype,
        reply.body.len()
    );
    for h in &reply.headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&reply.body);
    let _ = stream.flush();
}

pub(crate) fn authed(req: &Req) -> bool {
    req.headers.get("authorization").map(String::as_str) == Some(&format!("OAuth {VALID_TOKEN}"))
}

fn route(req: &Req, base: &str, stats: &MockStats, media: &[u8]) -> Reply {
    if (req.path.starts_with("/media/") || req.path.starts_with("/lyrics/"))
        && req.headers.contains_key("authorization")
    {
        stats.leaked_auth.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(reply) = crate::discovery_mock::route(req, base, stats) {
        return reply;
    }
    let p = req.path.as_str();
    match (req.method.as_str(), p) {
        ("GET", "/account/status") => {
            if req.headers.contains_key("authorization") && !authed(req) {
                return Reply::err(401, "session-expired");
            }
            let account = if authed(req) {
                json!({ "uid": 42, "login": "demo", "displayName": "Demo User" })
            } else {
                json!({ "now": "2026-12-11T00:00:00+00:00" })
            };
            Reply::ok(&json!({ "account": account }))
        }
        ("GET", "/search") => {
            let text = req.query.get("text").map_or("", String::as_str);
            if text == "rate_limit"
                && stats
                    .rate_limit_hits
                    .compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                let mut r = Reply::err(429, "too-many-requests");
                r.headers.push("Retry-After: 0".to_owned());
                return r;
            }
            if text == "paged" {
                stats.search_pages.fetch_add(1, Ordering::Relaxed);
                let page = req
                    .query
                    .get("page")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(0);
                return Reply::ok(&paged_search_json(page));
            }
            Reply::ok(&search_json())
        }
        ("POST", "/tracks") => {
            stats.batch_fetches.fetch_add(1, Ordering::Relaxed);
            let ids = req.form.get("track-ids").map_or("", String::as_str);
            let out: Vec<Value> = ids
                .split(',')
                .filter_map(|s| s.parse::<u64>().ok())
                .filter(|id| *id != 9999)
                .map(track_json)
                .collect();
            Reply::ok(&Value::Array(out))
        }
        ("GET", "/get-file-info") => route_file_info(req, base, stats),
        ("GET", "/users/42/playlists/list") if authed(req) => {
            Reply::ok(&json!([playlist_json(false)]))
        }
        ("GET", "/users/42/likes/tracks") if authed(req) => Reply::ok(&likes_json()),
        ("GET", "/users/42/playlists/1003") => Reply::ok(&playlist_json(true)),
        ("GET", "/users/42/likes/tracks" | "/users/42/playlists/list") => {
            Reply::err(401, "session-expired")
        }
        ("GET", "/albums/55") if req.headers.contains_key("authorization") && !authed(req) => {
            Reply::err(401, "session-expired")
        }
        ("GET", "/albums/55") => Reply::ok(&album_json(55)),
        ("GET", "/albums/55/with-tracks") => Reply::ok(&album_with_tracks_json()),
        ("GET", "/media/101.flac") => {
            stats.media_hits.fetch_add(1, Ordering::Relaxed);
            serve_range(req, media)
        }
        ("GET", "/media/102.mp3") => serve_range(req, b"ID3-not-really-mp3"),
        ("GET", _) if p.starts_with("/tracks/") => {
            match p.trim_start_matches("/tracks/").parse::<u64>() {
                Ok(id @ 101..=107) => Reply::ok(&json!([track_json(id)])),
                _ => Reply::ok(&json!([])),
            }
        }
        _ => Reply::err(404, "not-found"),
    }
}

fn route_file_info(req: &Req, base: &str, stats: &MockStats) -> Reply {
    stats.file_info_hits.fetch_add(1, Ordering::Relaxed);
    let q = |k: &str| req.query.get(k).map_or("", String::as_str);
    let message = format!(
        "{}{}{}{}{}",
        q("ts"),
        q("trackId"),
        q("quality"),
        q("codecs").replace(',', ""),
        q("transports")
    );
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(TEST_SIGN_KEY.as_bytes()) else {
        return Reply::err(500, "mock");
    };
    mac.update(message.as_bytes());
    let mut expected = STANDARD.encode(mac.finalize().into_bytes());
    expected.pop();
    if q("sign") != expected || q("ts").is_empty() {
        stats.bad_signs.fetch_add(1, Ordering::Relaxed);
        return Reply::err(403, "bad-sign");
    }
    match q("trackId") {
        "106" => Reply::err(451, "unavailable-in-region"),
        "101" if req.headers.contains_key("authorization") && !authed(req) => {
            Reply::err(403, "no-subscription")
        }
        id => {
            download_info(id, base).map_or_else(|| Reply::err(404, "not-found"), |v| Reply::ok(&v))
        }
    }
}

fn serve_range(req: &Req, data: &[u8]) -> Reply {
    let total = data.len();
    let Some(range) = req
        .headers
        .get("range")
        .and_then(|r| r.strip_prefix("bytes="))
    else {
        return Reply {
            status: 200,
            ctype: "application/octet-stream",
            headers: Vec::new(),
            body: data.to_vec(),
        };
    };
    let (a, b) = range.split_once('-').unwrap_or((range, ""));
    let start: usize = a.parse().unwrap_or(0);
    let end: usize = b
        .parse()
        .map_or(total.saturating_sub(1), |e: usize| e.min(total - 1));
    if start >= total || start > end {
        let mut r = Reply::err(416, "range");
        r.headers.push(format!("Content-Range: bytes */{total}"));
        return r;
    }
    Reply {
        status: 206,
        ctype: "application/octet-stream",
        headers: vec![format!("Content-Range: bytes {start}-{end}/{total}")],
        body: data.get(start..=end).unwrap_or_default().to_vec(),
    }
}
