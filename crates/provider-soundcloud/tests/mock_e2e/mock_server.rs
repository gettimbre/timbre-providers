//! Deterministic local HTTP/1.1 mock server emulating `SoundCloud` web assets,
//! API v2 endpoints, signed media URL resolution, HLS VOD playlists/segments,
//! fault injection (503, 403 expiry, truncated `mdat`), and auth rotation.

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
    pub(crate) flaky_seg2_hits: AtomicUsize,
    pub(crate) expiring_manifest_resolves: AtomicUsize,
    pub(crate) broken_seg2_hits: AtomicUsize,
    pub(crate) large_library: AtomicBool,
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
            flaky_seg2_hits: AtomicUsize::new(0),
            expiring_manifest_resolves: AtomicUsize::new(0),
            broken_seg2_hits: AtomicUsize::new(0),
            large_library: AtomicBool::new(false),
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

struct MockResp {
    code: u16,
    content_type: &'static str,
    extra_hdr: Option<&'static str>,
    body: Vec<u8>,
    /// When set, declares this larger `Content-Length` while only writing
    /// `body.len()` bytes before closing the TCP socket (truncated body).
    fake_content_length: Option<usize>,
}

impl MockResp {
    fn text(
        code: u16,
        content_type: &'static str,
        extra_hdr: Option<&'static str>,
        body: String,
    ) -> Self {
        Self {
            code,
            content_type,
            extra_hdr,
            body: body.into_bytes(),
            fake_content_length: None,
        }
    }

    fn bytes(code: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            code,
            content_type,
            extra_hdr: None,
            body,
            fake_content_length: None,
        }
    }

    fn truncated(content_type: &'static str, partial: Vec<u8>, declared_len: usize) -> Self {
        Self {
            code: 200,
            content_type,
            extra_hdr: None,
            body: partial,
            fake_content_length: Some(declared_len),
        }
    }
}

fn mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(8 + payload.len()).unwrap_or(8);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(payload);
    out
}

pub(crate) fn synthetic_fmp4_init() -> Vec<u8> {
    let mut out = mp4_box(*b"ftyp", b"iso5\x00\x00\x02\x00iso5mp41");
    out.extend_from_slice(&mp4_box(*b"moov", b"synthetic-aac-lc-moov"));
    out
}

pub(crate) fn synthetic_fmp4_segment(idx: u8) -> Vec<u8> {
    let mut out = mp4_box(*b"styp", b"msdhmsix");
    out.extend_from_slice(&mp4_box(*b"moof", &[idx; 24]));
    let payload = vec![0xA0_u8.wrapping_add(idx); 256];
    out.extend_from_slice(&mp4_box(*b"mdat", &payload));
    out
}

pub(crate) fn synthetic_mp3_frames(idx: u8) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFB, 0x90, 0x64];
    out.extend(std::iter::repeat_n(0x30_u8.wrapping_add(idx), 124));
    out
}

pub(crate) fn synthetic_mp3_segment_with_id3(idx: u8) -> Vec<u8> {
    // 10-byte ID3v2.4 header + 6-byte payload + raw MP3 frames.
    let mut out = vec![
        b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 6, b'T', b'S', 0, 0, 0, idx,
    ];
    out.extend_from_slice(&synthetic_mp3_frames(idx));
    out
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

    let reply = route(path, &query, auth, &base, stats);
    let cl = reply.fake_content_length.unwrap_or(reply.body.len());
    let mut resp = format!(
        "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {cl}\r\nConnection: close\r\n",
        reply.code, reply.content_type
    );
    if let Some(hdr) = reply.extra_hdr {
        resp.push_str(hdr);
        resp.push_str("\r\n");
    }
    resp.push_str("\r\n");
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(&reply.body);
    let _ = stream.flush();
}

fn route(
    path: &str,
    query: &HashMap<String, String>,
    auth: Option<&str>,
    base: &str,
    stats: &MockStats,
) -> MockResp {
    if path.starts_with("/cdn/") {
        return route_cdn(path, query, base, stats);
    }
    let (code, ct, hdr, body) = match path {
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
        "/users/42/playlists" => route_user_playlists(auth, query, stats, base),
        "/users/42/likes" => route_user_likes(auth, query, base),
        "/playlists/501" => (200, "application/json", None, playlist_501_json(base)),
        "/playlists/502" => {
            if auth.is_some() && auth != Some(format!("OAuth {VALID_OAUTH_TOKEN}").as_str()) {
                return MockResp::text(401, "application/json", None, "{}".to_owned());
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
                return MockResp::text(401, "application/json", None, "{}".to_owned());
            }
            route_single_track(p, query, base, stats)
        }
        p if p.starts_with("/media/") => route_media(p, query, base, stats),
        p => crate::discovery_mock::route(p, query, auth, base)
            .unwrap_or_else(|| (404, "application/json", None, "{}".to_owned())),
    };
    MockResp::text(code, ct, hdr, body)
}

fn fmp4_playlist(base: &str, prefix: &str, sig: &str) -> String {
    format!(
        "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-MAP:URI=\"{base}/cdn/{prefix}/init.mp4?Signature={sig}\"
#EXTINF:10.000,
{base}/cdn/{prefix}/data000.m4s?Signature={sig}
#EXTINF:10.000,
{base}/cdn/{prefix}/data001.m4s?Signature={sig}
#EXTINF:10.000,
{base}/cdn/{prefix}/data002.m4s?Signature={sig}
#EXTINF:10.000,
{base}/cdn/{prefix}/data003.m4s?Signature={sig}
#EXT-X-ENDLIST
"
    )
}

fn mp3_playlist(base: &str) -> String {
    format!(
        "\
#EXTM3U
#EXT-X-VERSION:6
#EXT-X-TARGETDURATION:10
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-PLAYLIST-TYPE:VOD
#EXTINF:10.000,
{base}/cdn/hls_mp3/seg0.mp3?Signature=sig-mp3
#EXTINF:10.000,
{base}/cdn/hls_mp3/seg1.mp3?Signature=sig-mp3
#EXT-X-ENDLIST
"
    )
}

fn route_cdn(
    path: &str,
    query: &HashMap<String, String>,
    base: &str,
    stats: &MockStats,
) -> MockResp {
    let sig = query.get("Signature").map_or("", String::as_str);
    match path {
        "/cdn/hls_aac/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, fmp4_playlist(base, "hls_aac", "sig-aac"))
        }
        "/cdn/private_aac/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, fmp4_playlist(base, "hls_aac", "sig-priv"))
        }
        "/cdn/flaky_aac/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, fmp4_playlist(base, "flaky_aac", "sig-flaky"))
        }
        "/cdn/expiring_aac/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, fmp4_playlist(base, "expiring_aac", sig))
        }
        "/cdn/broken_aac/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, fmp4_playlist(base, "broken_aac", "sig-broken"))
        }
        "/cdn/hls_mp3/playlist.m3u8" => {
            MockResp::text(200, "application/vnd.apple.mpegurl", None, mp3_playlist(base))
        }
        "/cdn/encrypted/playlist.m3u8" => MockResp::text(
            200,
            "application/vnd.apple.mpegurl",
            None,
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:10.0,\nseg0.m4s\n#EXT-X-ENDLIST\n"
                .to_owned(),
        ),
        p if p.ends_with("/init.mp4") => MockResp::bytes(200, "audio/mp4", synthetic_fmp4_init()),
        "/cdn/flaky_aac/data002.m4s" => {
            let n = stats.flaky_seg2_hits.fetch_add(1, Ordering::SeqCst);
            let full = synthetic_fmp4_segment(2);
            match n {
                0 => MockResp::text(503, "text/plain", None, "upstream busy".to_owned()),
                1 => {
                    let partial = full.get(..full.len() / 2).unwrap_or(&[]).to_vec();
                    MockResp::truncated("audio/mp4", partial, full.len())
                }
                _ => MockResp::bytes(200, "audio/mp4", full),
            }
        }
        "/cdn/expiring_aac/data002.m4s" => {
            if sig == "sig-gen-0" {
                return MockResp::text(403, "text/plain", None, "expired".to_owned());
            }
            MockResp::bytes(200, "audio/mp4", synthetic_fmp4_segment(2))
        }
        "/cdn/broken_aac/data002.m4s" => {
            stats.broken_seg2_hits.fetch_add(1, Ordering::SeqCst);
            let full = synthetic_fmp4_segment(2);
            let partial = full.get(..full.len() / 2).unwrap_or(&[]).to_vec();
            MockResp::truncated("audio/mp4", partial, full.len())
        }
        p if p.ends_with("/data000.m4s") => {
            MockResp::bytes(200, "audio/mp4", synthetic_fmp4_segment(0))
        }
        p if p.ends_with("/data001.m4s") => {
            MockResp::bytes(200, "audio/mp4", synthetic_fmp4_segment(1))
        }
        p if p.ends_with("/data002.m4s") => {
            MockResp::bytes(200, "audio/mp4", synthetic_fmp4_segment(2))
        }
        p if p.ends_with("/data003.m4s") => {
            MockResp::bytes(200, "audio/mp4", synthetic_fmp4_segment(3))
        }
        "/cdn/hls_mp3/seg0.mp3" => {
            MockResp::bytes(200, "audio/mpeg", synthetic_mp3_segment_with_id3(0))
        }
        "/cdn/hls_mp3/seg1.mp3" => {
            MockResp::bytes(200, "audio/mpeg", synthetic_mp3_segment_with_id3(1))
        }
        _ => MockResp::text(404, "text/plain", None, "not found".to_owned()),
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

fn custom_aac_track_json(id: u64, title: &str, media_path: &str, base: &str) -> Value {
    json!({
        "id": id,
        "title": title,
        "duration": 40_000,
        "full_duration": 40_000,
        "policy": "ALLOW",
        "access": "playable",
        "streamable": true,
        "track_authorization": "auth-tok-fresh",
        "media": {
            "transcodings": [{
                "url": format!("{base}{media_path}"),
                "preset": "aac_160k",
                "snipped": false,
                "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
            }]
        }
    })
}

pub(crate) fn mp3_both_track_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "MP3 HLS And Progressive",
        "duration": 150_000,
        "policy": "ALLOW",
        "streamable": true,
        "track_authorization": "auth-tok-mp3-both",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/hls_mp3"),
                    "preset": "mp3_1_0",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mpeg" }
                },
                {
                    "url": format!("{base}/media/prog_mp3"),
                    "preset": "mp3_1_0",
                    "snipped": false,
                    "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                }
            ]
        }
    })
}

fn encrypted_aac_with_prog_fallback_json(id: u64, base: &str) -> Value {
    json!({
        "id": id,
        "title": "Encrypted M3U8 With Progressive Fallback",
        "duration": 150_000,
        "policy": "ALLOW",
        "streamable": true,
        "track_authorization": "auth-tok-fb",
        "media": {
            "transcodings": [
                {
                    "url": format!("{base}/media/encrypted_m3u8"),
                    "preset": "aac_160k",
                    "snipped": false,
                    "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" }
                },
                {
                    "url": format!("{base}/media/prog_mp3"),
                    "preset": "mp3_1_0",
                    "snipped": false,
                    "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                }
            ]
        }
    })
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
        113 => mp3_both_track_json(113, base),
        114 => encrypted_aac_with_prog_fallback_json(114, base),
        115 => custom_aac_track_json(115, "Flaky Segment Track", "/media/flaky_aac", base),
        116 => custom_aac_track_json(116, "Expiring Segment Track", "/media/expiring_aac", base),
        117 => custom_aac_track_json(117, "Broken Segment Track", "/media/broken_aac", base),
        _ => return (404, "application/json", None, "{}".to_owned()),
    };
    (200, "application/json", None, val.to_string())
}

fn route_media(
    path: &str,
    query: &HashMap<String, String>,
    base: &str,
    stats: &MockStats,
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
            format!("{base}/cdn/hls_aac/playlist.m3u8?Policy={policy_b64}&Signature=sig-aac")
        }
        "/media/hls_mp3" => {
            format!("{base}/cdn/hls_mp3/playlist.m3u8?Expires={future_epoch}&Signature=sig-mp3")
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
            format!(
                "{base}/cdn/private_aac/playlist.m3u8?Expires={future_epoch}&Signature=sig-priv"
            )
        }
        "/media/flaky_aac" => {
            let policy_b64 = encode_cf_policy(future_epoch);
            format!("{base}/cdn/flaky_aac/playlist.m3u8?Policy={policy_b64}&Signature=sig-flaky")
        }
        "/media/expiring_aac" => {
            let generation = stats
                .expiring_manifest_resolves
                .fetch_add(1, Ordering::SeqCst);
            let policy_b64 = encode_cf_policy(future_epoch);
            format!(
                "{base}/cdn/expiring_aac/playlist.m3u8?Policy={policy_b64}&Signature=sig-gen-{generation}"
            )
        }
        "/media/broken_aac" => {
            let policy_b64 = encode_cf_policy(future_epoch);
            format!("{base}/cdn/broken_aac/playlist.m3u8?Policy={policy_b64}&Signature=sig-broken")
        }
        "/media/encrypted_m3u8" => {
            format!("{base}/cdn/encrypted/playlist.m3u8?Expires={future_epoch}")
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
    query: &HashMap<String, String>,
    stats: &MockStats,
    base: &str,
) -> (u16, &'static str, Option<&'static str>, String) {
    let expected = format!("OAuth {VALID_OAUTH_TOKEN}");
    if auth != Some(expected.as_str()) {
        return (401, "application/json", None, "{}".to_owned());
    }
    if stats.large_library.load(Ordering::Relaxed) {
        let offset = query
            .get("offset")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let limit = query
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(50)
            .min(50);
        let total = 450_usize;
        let collection: Vec<Value> = (offset..(offset + limit).min(total))
            .map(|i| {
                json!({
                    "id": 1000 + i,
                    "title": format!("Playlist {i}"),
                    "user": { "id": 42, "username": "demo_user" },
                    "is_album": false,
                    "tracks": []
                })
            })
            .collect();
        let next = if offset + collection.len() < total {
            json!(format!(
                "{base}/users/42/playlists?offset={}&limit={limit}",
                offset + collection.len()
            ))
        } else {
            Value::Null
        };
        let body = json!({
            "collection": collection,
            "total_results": total,
            "next_href": next
        })
        .to_string();
        return (200, "application/json", None, body);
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
