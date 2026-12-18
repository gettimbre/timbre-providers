//! Local HTTP/1.1 mock of the TIDAL auth host, `api.tidal.com/v1` and a ranged
//! media host. Checks the client id, bearer tokens and `countryCode`.

use crate::fixtures::{
    CLIENT_ID, GOOD_ACCESS, GOOD_REFRESH, REFRESHED_ACCESS, UNENTITLED_ACCESS, USER, media,
    media_size, segment,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) type WriteLog = (String, String, HashMap<String, String>, Option<String>);

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) polls: AtomicUsize,
    pub(crate) refreshes: AtomicUsize,
    pub(crate) sessions: AtomicUsize,
    pub(crate) playback_calls: AtomicUsize,
    pub(crate) media_ranges: AtomicUsize,
    pub(crate) short_429s: AtomicUsize,
    pub(crate) long_429s: AtomicUsize,
    pub(crate) expire_next_media: AtomicBool,
    pub(crate) large_library: AtomicBool,
    /// `(method, path, form, If-None-Match)` of every write.
    pub(crate) writes: Mutex<Vec<WriteLog>>,
}

pub(crate) struct Req {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) args: HashMap<String, String>,
    pub(crate) headers: HashMap<String, String>,
}

pub(crate) struct Reply(pub(crate) u16, pub(crate) Vec<String>, pub(crate) Vec<u8>);

pub(crate) fn ok(v: &Value) -> Reply {
    Reply(
        200,
        vec!["Content-Type: application/json".into()],
        v.to_string().into_bytes(),
    )
}

pub(crate) fn fail(status: u16, msg: &str) -> Reply {
    let body = json!({ "status": status, "subStatus": 0, "userMessage": msg, "error": msg });
    Reply(
        status,
        vec!["Content-Type: application/json".into()],
        body.to_string().into_bytes(),
    )
}

pub(crate) struct MockTidal {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    pub(crate) stats: Arc<Stats>,
    handle: Option<JoinHandle<()>>,
}

impl MockTidal {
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

    pub(crate) fn writes(&self) -> Vec<WriteLog> {
        self.stats
            .writes
            .lock()
            .map_or_else(|_| Vec::new(), |w| w.clone())
    }
}

impl Drop for MockTidal {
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

fn route(req: &Req, stats: &Stats, base: &str) -> Reply {
    if let Some(rest) = req.path.strip_prefix("/media/") {
        return media_range(req, rest, stats);
    }
    if let Some(ep) = req.path.strip_prefix("/auth/") {
        return auth(req, ep, stats);
    }
    let Some(path) = req.path.strip_prefix("/v1") else {
        return fail(404, "no route");
    };
    let bearer = req
        .headers
        .get("authorization")
        .and_then(|a| a.strip_prefix("Bearer "));
    if !matches!(
        bearer,
        Some(GOOD_ACCESS | REFRESHED_ACCESS | UNENTITLED_ACCESS)
    ) {
        return fail(401, "The token has expired. (Expired on time)");
    }
    if path == "/sessions" {
        stats.sessions.fetch_add(1, Ordering::Relaxed);
        return ok(&json!({ "sessionId": "s", "userId": USER, "countryCode": "NO" }));
    }
    if req.args.get("countryCode").map(String::as_str) != Some("NO") {
        return fail(400, "countryCode parameter missing");
    }
    crate::mock_api::api(req, path, stats, base)
}

fn token_reply(access: &str, refresh: Option<&str>, user: bool) -> Value {
    let mut v = json!({ "access_token": access, "token_type": "Bearer", "expires_in": 3600 });
    if let Some(m) = v.as_object_mut() {
        if let Some(r) = refresh {
            m.insert("refresh_token".into(), json!(r));
        }
        if user {
            m.insert("user_id".into(), json!(USER));
            m.insert(
                "user".into(),
                json!({ "userId": USER, "countryCode": "no", "username": "mock_listener" }),
            );
        }
    }
    v
}

fn auth(req: &Req, ep: &str, stats: &Stats) -> Reply {
    let arg = |k: &str| req.args.get(k).map_or("", String::as_str);
    if req.method != "POST" || arg("client_id") != CLIENT_ID {
        return Reply(
            401,
            Vec::new(),
            json!({ "error": "invalid_client" })
                .to_string()
                .into_bytes(),
        );
    }
    let oauth = |e: &str| {
        Reply(
            400,
            Vec::new(),
            json!({ "error": e }).to_string().into_bytes(),
        )
    };
    match (ep, arg("grant_type")) {
        ("device_authorization", _) if arg("scope").contains("r_usr") => ok(&json!({
            "deviceCode": "dev-code-1", "userCode": "ABCDE", "verificationUri": "link.tidal.invalid",
            "verificationUriComplete": "link.tidal.invalid/ABCDE", "expiresIn": 300, "interval": 2
        })),
        ("token", "urn:ietf:params:oauth:grant-type:device_code") => match arg("device_code") {
            "dev-code-1" if stats.polls.fetch_add(1, Ordering::Relaxed) == 0 => {
                oauth("authorization_pending")
            }
            "dev-code-1" => ok(&token_reply(GOOD_ACCESS, Some(GOOD_REFRESH), true)),
            "dev-code-nouser" => ok(&token_reply(GOOD_ACCESS, Some(GOOD_REFRESH), false)),
            "dev-expired" => oauth("expired_token"),
            "dev-slow" => oauth("slow_down"),
            _ => oauth("invalid_grant"),
        },
        ("token", "refresh_token") => {
            stats.refreshes.fetch_add(1, Ordering::Relaxed);
            if arg("refresh_token") == GOOD_REFRESH {
                ok(&token_reply(REFRESHED_ACCESS, None, false))
            } else {
                oauth("invalid_grant")
            }
        }
        _ => oauth("unsupported_grant_type"),
    }
}

fn media_range(req: &Req, rest: &str, stats: &Stats) -> Reply {
    stats.media_ranges.fetch_add(1, Ordering::Relaxed);
    if stats.expire_next_media.swap(false, Ordering::Relaxed) {
        return Reply(403, Vec::new(), Vec::new());
    }
    let mut it = rest.split('/');
    let (Some(Ok(t)), Some(q), Some(part)) =
        (it.next().map(str::parse::<u64>), it.next(), it.next())
    else {
        return Reply(404, Vec::new(), Vec::new());
    };
    let blob = media(t, q);
    let (lo, hi) = if part == "full" {
        (0, media_size(q))
    } else {
        match segment(part, media_size(q)) {
            Some(r) => r,
            None => return Reply(404, Vec::new(), Vec::new()),
        }
    };
    let body = blob.get(lo..hi).map_or_else(Vec::new, <[u8]>::to_vec);
    let total = body.len();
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
