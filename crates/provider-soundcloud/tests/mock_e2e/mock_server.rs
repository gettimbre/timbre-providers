//! Deterministic local HTTP/1.1 mock server emulating `SoundCloud` web assets,
//! API v2 endpoints, signed media URL resolution, and rate-limit / auth rotation.

use crate::fixtures::{
    encode_cf_policy, encrypted_only_track_json, hls_mp3_only_json, label_track_json,
    likes_page_json, playlist_501_json, policy_track_json, private_playlist_json,
    private_track_json, prog_mp3_only_json, snip_track_json, track_json,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const INITIAL_CLIENT_ID: &str = "mock_cid_v1_0123456789abcdef";
pub(crate) const ROTATED_CLIENT_ID: &str = "mock_cid_v2_fedcba9876543210";
pub(crate) const VALID_OAUTH_TOKEN: &str = "oauth-test-token-42";
pub(crate) const PRIVATE_SECRET: &str = "s-priv99";

pub(crate) struct MockStats {
    pub(crate) asset_fetches: AtomicUsize,
    pub(crate) batch_fetches: AtomicUsize,
    pub(crate) rate_limit_hits: AtomicUsize,
    pub(crate) rotated: AtomicBool,
}

pub(crate) struct MockScServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<MockStats>,
    handle: Option<JoinHandle<()>>,
}

impl MockScServer {
    pub(crate) fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking failed: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr failed: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(MockStats {
            asset_fetches: AtomicUsize::new(0),
            batch_fetches: AtomicUsize::new(0),
            rate_limit_hits: AtomicUsize::new(0),
            rotated: AtomicBool::new(false),
        });
        let stop_c = Arc::clone(&stop);
        let stats_c = Arc::clone(&stats);
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        handle_conn(stream, addr, &stats_c);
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

impl Drop for MockScServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, addr: SocketAddr, stats: &MockStats) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).is_err() {
        return;
    }
    let target = req_line.split_whitespace().nth(1).unwrap_or("/");
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let (path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(raw_query);
    let auth = headers.get("authorization").map(String::as_str);
    let base = format!("http://{addr}");

    let (code, content_type, extra_hdr, body) = route(path, &query, auth, &base, stats);
    let mut resp = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(hdr) = extra_hdr {
        resp.push_str(hdr);
        resp.push_str("\r\n");
    }
    resp.push_str("\r\n");
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn route(
    path: &str,
    query: &HashMap<String, String>,
    auth: Option<&str>,
    base: &str,
    stats: &MockStats,
) -> (u16, &'static str, Option<&'static str>, String) {
    match path {
        "/" => (
            200,
            "text/html",
            None,
            "<html><script src=\"/assets/app-deadbeef.js\"></script></html>".to_owned(),
        ),
        "/assets/app-deadbeef.js" => {
            stats.asset_fetches.fetch_add(1, Ordering::Relaxed);
            let cid = if stats.rotated.load(Ordering::Relaxed) {
                ROTATED_CLIENT_ID
            } else {
                INITIAL_CLIENT_ID
            };
            (
                200,
                "application/javascript",
                None,
                format!("var cfg={{client_id:\"{cid}\"}};"),
            )
        }
        "/search/tracks" => route_search(query, base, stats),
        "/search" => match query.get("q").map(String::as_str) {
            Some("audit" | "rate_limit" | "real performer") => route_search(query, base, stats),
            _ => crate::discovery_mock::mixed_search(base),
        },
        "/tracks" => crate::discovery_mock::route_tracks_batch(query, base, stats),
        "/me" => route_me(auth),
        "/users/42/playlists" => route_user_playlists(auth, base),
        "/users/42/likes" => route_user_likes(auth, query, base),
        "/playlists/501" => (200, "application/json", None, playlist_501_json(base)),
        "/playlists/502" => {
            if auth.is_some() && auth != Some(format!("OAuth {VALID_OAUTH_TOKEN}").as_str()) {
                return (401, "application/json", None, "{}".to_owned());
            }
            (
                200,
                "application/json",
                None,
                private_playlist_json(base).to_string(),
            )
        }
        p if p.starts_with("/tracks/") && p.ends_with("/related") => {
            crate::discovery_mock::route(p, query, auth, base)
                .unwrap_or_else(|| (404, "application/json", None, "{}".to_owned()))
        }
        p if p.starts_with("/tracks/") => {
            if auth.is_some_and(|a| a != format!("OAuth {VALID_OAUTH_TOKEN}")) {
                return (401, "application/json", None, "{}".to_owned());
            }
            route_single_track(p, query, base, stats)
        }
        p if p.starts_with("/media/") => route_media(p, query),
        p => crate::discovery_mock::route(p, query, auth, base)
            .unwrap_or_else(|| (404, "application/json", None, "{}".to_owned())),
    }
}

fn route_search(
    query: &HashMap<String, String>,
    base: &str,
    stats: &MockStats,
) -> (u16, &'static str, Option<&'static str>, String) {
    let q = query.get("q").map_or("", String::as_str);
    if q == "rate_limit"
        && stats
            .rate_limit_hits
            .compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        return (
            429,
            "application/json",
            Some("Retry-After: 0"),
            "{}".to_owned(),
        );
    }
    if q == "real performer" {
        return crate::discovery_mock::label_search(base);
    }
    if q == "audit" {
        let body = json!({
            "collection": [snip_track_json(110, base), label_track_json(109, base)],
            "total_results": 2,
            "next_href": Value::Null
        });
        return (200, "application/json", None, body.to_string());
    }
    let body = json!({
        "collection": [
            track_json(101, "Synthetic AAC Track", base),
            track_json(102, "Synthetic MP3 HLS Track", base),
            track_json(103, "Synthetic Progressive Track", base),
        ],
        "total_results": 3,
        "next_href": Value::Null
    })
    .to_string();
    (200, "application/json", None, body)
}

fn route_single_track(
    path: &str,
    query: &HashMap<String, String>,
    base: &str,
    stats: &MockStats,
) -> (u16, &'static str, Option<&'static str>, String) {
    let id = path
        .trim_start_matches("/tracks/")
        .parse::<u64>()
        .unwrap_or(0);
    if id == 108 {
        let cid = query.get("client_id").map_or("", String::as_str);
        if cid == INITIAL_CLIENT_ID {
            stats.rotated.store(true, Ordering::Relaxed);
            return (401, "application/json", None, "{}".to_owned());
        }
    }
    if id == 107 {
        if query.get("secret_token").map(String::as_str) != Some(PRIVATE_SECRET) {
            return (403, "application/json", None, "{}".to_owned());
        }
        return (
            200,
            "application/json",
            None,
            private_track_json(107, base).to_string(),
        );
    }
    let val = match id {
        101 => track_json(101, "Synthetic AAC Track", base),
        102 => hls_mp3_only_json(102, base),
        103 => prog_mp3_only_json(103, base),
        104 => policy_track_json(104, "SNIP", "preview"),
        105 => policy_track_json(105, "BLOCK", "blocked"),
        106 => encrypted_only_track_json(106, base),
        108 => track_json(108, "Rotated ClientId Track", base),
        112 => crate::discovery_mock::aac96_only_json(112, base),
        _ => return (404, "application/json", None, "{}".to_owned()),
    };
    (200, "application/json", None, val.to_string())
}

fn route_media(
    path: &str,
    query: &HashMap<String, String>,
) -> (u16, &'static str, Option<&'static str>, String) {
    if query
        .get("track_authorization")
        .map_or("", String::as_str)
        .is_empty()
    {
        return (403, "application/json", None, "{}".to_owned());
    }
    let future_epoch = now_secs().saturating_add(1_800);
    let url = match path {
        "/media/hls_aac" => {
            let policy_b64 = encode_cf_policy(future_epoch);
            format!(
                "https://cf-hls-media.sndcdn.com/playlist/demo.m3u8?Policy={policy_b64}&Signature=abc"
            )
        }
        "/media/hls_mp3" => {
            format!(
                "https://cf-hls-media.sndcdn.com/playlist/mp3.m3u8?Expires={future_epoch}&Signature=abc"
            )
        }
        "/media/prog_mp3" => {
            format!(
                "https://cf-media.sndcdn.com/progressive/demo.mp3?Expires={future_epoch}&Signature=abc"
            )
        }
        "/media/private_aac" => {
            if query.get("secret_token").map(String::as_str) != Some(PRIVATE_SECRET) {
                return (403, "application/json", None, "{}".to_owned());
            }
            format!("https://cf-hls-media.sndcdn.com/playlist/priv.m3u8?Expires={future_epoch}")
        }
        _ => return (404, "application/json", None, "{}".to_owned()),
    };
    (
        200,
        "application/json",
        None,
        json!({ "url": url }).to_string(),
    )
}

fn route_me(auth: Option<&str>) -> (u16, &'static str, Option<&'static str>, String) {
    let expected = format!("OAuth {VALID_OAUTH_TOKEN}");
    if auth != Some(expected.as_str()) {
        return (401, "application/json", None, "{}".to_owned());
    }
    (
        200,
        "application/json",
        None,
        json!({ "id": 42, "username": "demo_user" }).to_string(),
    )
}

fn route_user_playlists(
    auth: Option<&str>,
    base: &str,
) -> (u16, &'static str, Option<&'static str>, String) {
    let expected = format!("OAuth {VALID_OAUTH_TOKEN}");
    if auth != Some(expected.as_str()) {
        return (401, "application/json", None, "{}".to_owned());
    }
    let body = json!({
        "collection": [{
            "id": 501,
            "title": "Large Stub Playlist",
            "artwork_url": "https://i2.sndcdn.com/artworks-pl501-large.jpg",
            "user": { "id": 42, "username": "demo_user" },
            "is_album": false,
            "duration": 600_000,
            "tracks": [track_json(101, "Synthetic AAC Track", base)]
        }],
        "total_results": 1,
        "next_href": Value::Null
    })
    .to_string();
    (200, "application/json", None, body)
}

fn route_user_likes(
    auth: Option<&str>,
    query: &HashMap<String, String>,
    base: &str,
) -> (u16, &'static str, Option<&'static str>, String) {
    let expected = format!("OAuth {VALID_OAUTH_TOKEN}");
    if auth != Some(expected.as_str()) {
        return (401, "application/json", None, "{}".to_owned());
    }
    let body = likes_page_json(query, base).to_string();
    (200, "application/json", None, body)
}

fn parse_query(raw: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
