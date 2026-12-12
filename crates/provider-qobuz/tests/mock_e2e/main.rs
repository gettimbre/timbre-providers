//! End-to-end tests: the real `provider-qobuz` binary over IPC against a
//! local mock of the Qobuz API with synthetic ids.

mod conformance;
mod fixtures;
mod ipc;
mod library;
mod mock_server;
mod streaming;

use fixtures::{ALBUM, APP_ID, APP_SECRET, GOOD_TOKEN};
use ipc::PluginHarness;
use mock_server::MockQobuz;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::AccountContext;

pub(crate) fn env_for(server: &MockQobuz, delivery: &str) -> Vec<(String, String)> {
    vec![
        (
            "TIMBRE_QOBUZ_API_BASE".into(),
            format!("{}/api.json/0.2", server.base()),
        ),
        ("TIMBRE_QOBUZ_APP_ID".into(), APP_ID.into()),
        ("TIMBRE_QOBUZ_APP_SECRET".into(), APP_SECRET.into()),
        (
            "TIMBRE_QOBUZ_ART_BASE".into(),
            "https://static.qobuz.invalid/images".into(),
        ),
        ("TIMBRE_QOBUZ_DELIVERY".into(), delivery.into()),
    ]
}

/// `drop` removes keys from the default env (missing app id / secret paths).
pub(crate) fn spawn(
    server: &MockQobuz,
    delivery: &str,
    drop: &[&str],
) -> Result<PluginHarness, String> {
    let env = env_for(server, delivery);
    let pairs: Vec<(&str, &str)> = env
        .iter()
        .filter(|(k, _)| !drop.contains(&k.as_str()))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    PluginHarness::spawn(&pairs)
}

pub(crate) fn account(token: &str) -> AccountContext {
    AccountContext {
        id: "qobuz-4242".into(),
        version: 1,
        credential: token.into(),
    }
}

pub(crate) fn at(v: &Value, path: &str) -> Value {
    v.pointer(path).cloned().unwrap_or(Value::Null)
}

pub(crate) fn ok<T>(r: Result<T, Value>) -> Result<T, String> {
    r.map_err(|e| format!("plugin error: {e}"))
}

pub(crate) fn code(r: Result<Value, Value>) -> Option<String> {
    r.err()
        .and_then(|e| e.get("code").and_then(Value::as_str).map(str::to_owned))
}

pub(crate) fn natives(v: &Value) -> Vec<String> {
    v.get("items")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(|i| i.get("native").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
}

pub(crate) fn item<'a>(v: &'a Value, native: &str) -> Option<&'a Value> {
    v.get("items")?
        .as_array()?
        .iter()
        .find(|i| i.get("native").and_then(Value::as_str) == Some(native))
}

#[test]
fn token_link_validates_user_and_returns_account() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let begin = ok(p.rpc("account.begin_link", None, &json!({}))?)?;
    assert_eq!(at(&begin, "/kind"), "token_prompt");
    let bad = p.rpc("account.complete_link", None, &json!({ "secret": "nope" }))?;
    assert_eq!(code(bad).as_deref(), Some("auth.unauthorized"));
    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "browser_session", "secret": format!("X-User-Auth-Token: {GOOD_TOKEN}") }),
    )?)?;
    assert_eq!(at(&done, "/account_id"), "qobuz-4242");
    assert_eq!(at(&done, "/display"), "Mock Listener");
    assert_eq!(at(&done, "/credential"), GOOD_TOKEN);
    Ok(())
}

#[test]
fn missing_app_id_is_clean_config_error_and_hello_still_works() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &["TIMBRE_QOBUZ_APP_ID"])?;
    assert_eq!(p.hello.provider_id, "qobuz");
    assert!(p.hello.account_optional);
    assert_eq!(p.hello.capabilities.len(), 9);
    let r = p.rpc("search", None, &json!({ "query": "synth" }))?;
    let err = r.clone().err().unwrap_or_default();
    assert_eq!(code(r).as_deref(), Some("config_missing"));
    assert_eq!(at(&err, "/status"), 503);
    Ok(())
}

#[test]
fn search_honours_kinds_and_carries_metadata() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let mixed = ok(p.rpc("search", None, &json!({ "query": "synth", "limit": 10 }))?)?;
    let ns = natives(&mixed);
    for want in ["t.1001", &format!("al.{ALBUM}"), "ar.100", "pl.500"] {
        assert!(ns.iter().any(|n| n == want), "{want} missing in {ns:?}");
    }
    let albums = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "kinds": ["album"] }),
    )?)?;
    assert_eq!(natives(&albums), vec![format!("al.{ALBUM}")]);
    let tracks = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "kinds": ["track"], "limit": 2 }),
    )?)?;
    assert_eq!(natives(&tracks), vec!["t.1001", "t.1002"]);
    assert_eq!(at(&tracks, "/has_more"), true);

    let t = item(&mixed, "t.1001").ok_or("t.1001")?;
    assert_eq!(at(t, "/title"), "Hi Res Opener (Extended Mix)");
    assert_eq!(at(t, "/scope"), "public");
    assert_eq!(at(t, "/release_date"), "2024-03-15");
    assert_eq!(at(t, "/label"), "Synth Label");
    assert_eq!(at(t, "/upc"), "0600000000099");
    assert_eq!(at(t, "/isrc"), "QZSYN2401001");
    assert_eq!(at(t, "/genres"), json!(["Electronic", "Techno"]));
    assert_eq!(at(t, "/permalink_url"), "https://open.qobuz.com/track/1001");
    assert_eq!(at(t, "/duration_ms"), 200_000);
    assert_eq!(at(t, "/art_key"), format!("covers/ab/cd/{ALBUM}_max"));
    assert_eq!(at(t, "/artists/0/role"), "main");
    assert_eq!(at(t, "/artists/1/name"), "Guest Voice");
    assert_eq!(at(t, "/artists/1/role"), "featured");
    assert_eq!(
        at(t, "/formats/0"),
        json!({ "codec": "flac", "bit_depth": 24, "sample_rate_hz": 192_000, "lossless": true })
    );
    assert_eq!(at(t, "/formats/2/codec"), "mp3");
    assert_eq!(at(t, "/formats/2/lossless"), false);
    assert!(
        t.as_object()
            .is_some_and(|m| m.values().all(|v| !v.is_null())),
        "{t}"
    );
    let cd = item(&mixed, "t.1003").ok_or("t.1003")?;
    assert_eq!(at(cd, "/formats").as_array().map(Vec::len), Some(2));
    assert_eq!(at(cd, "/formats/0/bit_depth"), 16);
    let sample = item(&mixed, "t.1004").ok_or("t.1004")?;
    assert_eq!(at(sample, "/duration_ms"), 30_000);
    assert_eq!(
        at(sample, "/preview"),
        json!({ "is_preview": true, "full_duration_ms": 200_000 })
    );
    assert_eq!(item(&mixed, "t.1002").ok_or("t.1002")?["explicit"], true);
    let al = item(&mixed, &format!("al.{ALBUM}")).ok_or("album")?;
    assert_eq!(at(al, "/album_type"), "album");
    assert_eq!(at(al, "/track_count"), 3);
    assert_eq!(at(al, "/description"), "Liner & notes");
    Ok(())
}

#[test]
fn fetch_resolves_every_kind_and_skips_missing() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let refs =
        json!({ "refs": ["t.1002", format!("al.{ALBUM}"), "ar.100", "pl.500", "t.9999", "junk"] });
    let r = ok(p.rpc("fetch", None, &refs)?)?;
    assert_eq!(
        natives(&r),
        vec![
            "t.1002".to_owned(),
            format!("al.{ALBUM}"),
            "ar.100".into(),
            "pl.500".into()
        ]
    );
    let ar = item(&r, "ar.100").ok_or("artist")?;
    assert_eq!(
        at(ar, "/description"),
        "Synth Artist makes synthetic music & more."
    );
    assert_eq!(at(ar, "/art_key"), "artists/covers/mega/a100");
    assert_eq!(item(&r, "pl.500").ok_or("pl")?["scope"], "public");
    Ok(())
}

#[test]
fn album_and_artist_pages() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = ok(p.rpc(
        "album",
        None,
        &json!({ "id": format!("qobuz~al.{ALBUM}"), "native": format!("al.{ALBUM}") }),
    )?)?;
    assert_eq!(at(&a, "/album/native"), format!("al.{ALBUM}"));
    let discs: Vec<(u64, u64)> = at(&a, "/tracks")
        .as_array()
        .ok_or("tracks")?
        .iter()
        .map(|t| {
            (
                at(t, "/disc_number").as_u64().unwrap_or(0),
                at(t, "/track_number").as_u64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(discs, vec![(1, 1), (1, 2), (2, 1)]);
    assert_eq!(at(&a, "/tracks/0/album_ref"), format!("qobuz~al.{ALBUM}"));

    let r = ok(p.rpc("artist", None, &json!({ "native": "ar.100" }))?)?;
    assert_eq!(at(&r, "/artist/title"), "Synth Artist");
    assert_eq!(
        natives(&json!({ "items": at(&r, "/top_tracks") })),
        vec!["t.1002", "t.1001"]
    );
    assert_eq!(
        natives(&json!({ "items": at(&r, "/albums") })),
        vec![format!("al.{ALBUM}")]
    );
    assert_eq!(
        natives(&json!({ "items": at(&r, "/similar") })),
        vec!["ar.101"]
    );
    let wrong = p.rpc("album", None, &json!({ "native": "ar.100" }))?;
    assert_eq!(code(wrong).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn short_retry_after_is_retried_long_one_surfaces() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let started = Instant::now();
    let r = ok(p.rpc("search", None, &json!({ "query": "ratelimit" }))?)?;
    assert!(at(&r, "/items").as_array().is_some_and(|a| !a.is_empty()));
    assert!(started.elapsed().as_millis() >= 900);
    assert_eq!(server.stats.short_429s.load(Ordering::Relaxed), 2);
    let slow = p.rpc("search", None, &json!({ "query": "slowlimit" }))?;
    let err = slow.clone().err().unwrap_or_default();
    assert_eq!(code(slow).as_deref(), Some("upstream.rate_limited"));
    assert_eq!(at(&err, "/status"), 429);
    assert_eq!(server.stats.long_429s.load(Ordering::Relaxed), 1);
    Ok(())
}
