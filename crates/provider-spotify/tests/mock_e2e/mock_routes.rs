//! Mock routes for the discovery pages and `library.write`: artist top
//! tracks / related artists, a paged album, and recorded write calls.

use crate::fixtures::{
    AL_LONG, AR, AR2, PL_PRIVATE, PL_PUBLIC, T_GEO, T_OK, album_long, artist, paging, track,
};
use crate::mock_server::{GOOD_TOKENS, Reply, Req, Stats, json_reply, token};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use std::sync::atomic::Ordering;

pub(crate) const READONLY_TOKEN: &str = "at-readonly";

fn err(status: u16) -> Reply {
    json_reply(
        status,
        &json!({ "error": { "status": status, "message": "mock" } }),
    )
}

pub(crate) fn extra(req: &Req, stats: &Stats) -> Option<Reply> {
    let tok = token(req)?;
    let readonly = tok == READONLY_TOKEN;
    if !readonly && !GOOD_TOKENS.contains(&tok) {
        return None;
    }
    if req.method != "GET" {
        return Some(write(req, stats, readonly));
    }
    let parts: Vec<&str> = req.path.split('/').collect();
    if req.path == "/search"
        && let Ok(mut seen) = stats.search_auth.lock()
    {
        let market = req.query.get("market").map_or("-", String::as_str);
        seen.push(format!("{tok} market={market}"));
    }
    let reply = match parts.as_slice() {
        ["", "audio", "meta", id] => json_reply(200, &track(id)),
        ["", "me"]
            if stats
                .me_rate_limited
                .load(std::sync::atomic::Ordering::Relaxed) =>
        {
            Reply(
                429,
                vec!["Retry-After: 30".into()],
                b"{\"error\":{\"status\":429}}".to_vec(),
            )
        }
        ["", "me", "playlists"]
            if stats
                .playlists_forbidden
                .load(std::sync::atomic::Ordering::Relaxed) =>
        {
            err(403)
        }
        ["", "tracks", _]
            if stats
                .tracks_rate_limited
                .load(std::sync::atomic::Ordering::Relaxed) =>
        {
            Reply(429, vec!["Retry-After: 30".into()], Vec::new())
        }
        ["", "audio", "username"] => Reply(200, Vec::new(), b"mockuser".to_vec()),
        ["", "artists", AR, "top-tracks"] => {
            json_reply(200, &json!({ "tracks": [track(T_OK), track(T_GEO)] }))
        }
        ["", "artists", AR, "related-artists"] => err(404),
        ["", "artists", AR2, "related-artists"] => {
            json_reply(200, &json!({ "artists": [artist(AR)] }))
        }
        ["", "artists", AR2, "top-tracks"] => err(403),
        ["", "artists", AR2, "albums"] => json_reply(200, &paging(&[], 0, false)),
        ["", "albums", AL_LONG] => json_reply(200, &album_long()),
        ["", "albums", AL_LONG, "tracks"] => {
            let rest = if req.query.get("offset").map(String::as_str) == Some("2") {
                vec![track(T_GEO)]
            } else {
                Vec::new()
            };
            json_reply(200, &paging(&rest, 3, false))
        }
        _ => return None,
    };
    Some(reply)
}

pub(crate) const CATALOG_ID: &str = "cat-id";
pub(crate) const CATALOG_SECRET: &str = "cat-secret";

/// App-only grant: Basic `cat-id:cat-secret`, no user involved.
pub(crate) fn client_credentials(req: &Req, stats: &Stats) -> Option<Reply> {
    if req.form.get("grant_type").map(String::as_str) != Some("client_credentials") {
        return None;
    }
    let want = format!(
        "Basic {}",
        STANDARD.encode(format!("{CATALOG_ID}:{CATALOG_SECRET}"))
    );
    if req.headers.get("authorization") != Some(&want) {
        return Some(json_reply(400, &json!({ "error": "invalid_client" })));
    }
    stats.catalog_grants.fetch_add(1, Ordering::Relaxed);
    Some(json_reply(
        200,
        &json!({ "access_token": "at-catalog", "token_type": "Bearer", "expires_in": 3600 }),
    ))
}

fn write(req: &Req, stats: &Stats, readonly: bool) -> Reply {
    if readonly {
        return err(403);
    }
    let mut q: Vec<String> = req.query.iter().map(|(k, v)| format!("{k}={v}")).collect();
    q.sort();
    let body = serde_json::from_str::<serde_json::Value>(&req.body)
        .map_or_else(|_| req.body.clone(), |v| v.to_string());
    let line = format!("{} {}?{} {body}", req.method, req.path, q.join("&"));
    if let Ok(mut w) = stats.writes.lock() {
        w.push(line.trim_end().to_owned());
    }
    let parts: Vec<&str> = req.path.split('/').collect();
    match parts.as_slice() {
        ["", "me", "tracks" | "albums" | "following"] => Reply(200, Vec::new(), Vec::new()),
        ["", "playlists", PL_PRIVATE, "items" | "followers"] => {
            json_reply(200, &json!({ "snapshot_id": "snap-1" }))
        }
        // An older deployment: `/items` writes are unknown there.
        ["", "playlists", PL_PUBLIC, "tracks" | "followers"] => {
            json_reply(200, &json!({ "snapshot_id": "snap-2" }))
        }
        _ => err(404),
    }
}
