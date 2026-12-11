//! End-to-end tests: the real `provider-bandcamp` binary over IPC against a
//! local mock of bandcamp.com with synthetic pages.

mod conformance;
mod fixtures;
mod ipc;
mod library;
mod mock_server;
mod streaming;

use ipc::PluginHarness;
use mock_server::MockBandcamp;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::{AccountContext, Capability};

pub(crate) fn env_for(server: &MockBandcamp, delivery: &str) -> Vec<(String, String)> {
    vec![
        ("TIMBRE_BANDCAMP_BASE".into(), server.base()),
        (
            "TIMBRE_BANDCAMP_SITE_TEMPLATE".into(),
            "{base}/site/{sub}".into(),
        ),
        ("TIMBRE_BANDCAMP_DELIVERY".into(), delivery.into()),
    ]
}

pub(crate) fn spawn(server: &MockBandcamp, delivery: &str) -> Result<PluginHarness, String> {
    let env = env_for(server, delivery);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    PluginHarness::spawn(&pairs)
}

pub(crate) fn account(cookie: &str) -> AccountContext {
    AccountContext {
        id: "bandcamp-4242".into(),
        version: 1,
        credential: cookie.into(),
    }
}

pub(crate) fn at(v: &Value, path: &str) -> Value {
    v.pointer(path).cloned().unwrap_or(Value::Null)
}

pub(crate) fn ok<T>(r: Result<T, Value>) -> Result<T, String> {
    r.map_err(|e| format!("plugin error: {e}"))
}

pub(crate) fn code(r: &Result<Value, Value>) -> Option<String> {
    r.as_ref()
        .err()
        .and_then(|e| e.get("code").and_then(Value::as_str).map(str::to_owned))
}

pub(crate) fn status(r: &Result<Value, Value>) -> Option<u64> {
    r.as_ref()
        .err()
        .and_then(|e| e.get("status").and_then(Value::as_u64))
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
fn hello_is_account_optional_with_the_declared_ops_only() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let p = spawn(&server, "http")?;
    assert_eq!(p.hello.provider_id, "bandcamp");
    assert!(p.hello.account_optional);
    let caps = &p.hello.capabilities;
    assert_eq!(caps.len(), 8);
    for absent in [
        Capability::Lyrics,
        Capability::Related,
        Capability::Station,
        Capability::LibraryWrite,
    ] {
        assert!(!caps.contains(&absent), "{absent:?} must not be declared");
    }
    Ok(())
}

#[test]
fn search_honours_kinds_and_drops_foreign_hits() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let mixed = ok(p.rpc("search", None, &json!({ "query": "night", "limit": 20 }))?)?;
    assert_eq!(
        natives(&mixed),
        vec![
            "t.nightglass.dawn",
            "t.nightglass.noon",
            "al.nightglass.first-light",
            "ar.nightglass"
        ]
    );
    let dawn = item(&mixed, "t.nightglass.dawn")
        .cloned()
        .unwrap_or_default();
    assert_eq!(at(&dawn, "/id"), "bandcamp~t.nightglass.dawn");
    assert_eq!(at(&dawn, "/art_key"), "a0000000901");
    assert_eq!(
        at(&dawn, "/art_url"),
        "https://f4.bcbits.com/img/a0000000901_0.jpg"
    );
    assert_eq!(at(&dawn, "/genres"), json!(["electronic"]));
    assert_eq!(at(&dawn, "/tags"), json!(["synthwave"]));
    assert_eq!(at(&dawn, "/artists/0/id"), "bandcamp~ar.nightglass");
    assert_eq!(at(&dawn, "/scope"), "public");
    assert_eq!(
        at(&dawn, "/permalink_url"),
        "https://nightglass.bandcamp.com/track/dawn"
    );
    let band = item(&mixed, "ar.nightglass").cloned().unwrap_or_default();
    assert_eq!(at(&band, "/art_key"), "0005550001");

    let albums = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["album"] }),
    )?)?;
    assert_eq!(natives(&albums), vec!["al.nightglass.first-light"]);
    let artists = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["artist"] }),
    )?)?;
    assert_eq!(natives(&artists), vec!["ar.nightglass"]);
    let two = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["track", "artist"] }),
    )?)?;
    assert_eq!(
        natives(&two),
        vec!["t.nightglass.dawn", "t.nightglass.noon", "ar.nightglass"]
    );
    let paged = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["track"], "limit": 1, "offset": 1 }),
    )?)?;
    assert_eq!(natives(&paged), vec!["t.nightglass.noon"]);
    assert_eq!(at(&paged, "/has_more"), false);
    let pl = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["playlist"] }),
    )?)?;
    assert_eq!(natives(&pl), Vec::<String>::new());
    assert_eq!(server.stats.bad_user_agent.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn album_page_carries_full_metadata_and_tracklist() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let r = ok(p.rpc(
        "album",
        None,
        &json!({ "native": "al.nightglass.first-light" }),
    )?)?;
    let a = at(&r, "/album");
    assert_eq!(at(&a, "/title"), "First Light");
    assert_eq!(at(&a, "/release_date"), "2024-03-15");
    assert_eq!(at(&a, "/year"), 2024);
    assert_eq!(at(&a, "/label"), "Lumen Records");
    assert_eq!(at(&a, "/upc"), "0123456789012");
    assert_eq!(at(&a, "/track_count"), 3);
    assert_eq!(at(&a, "/tags"), json!(["synthwave", "ambient", "Berlin"]));
    assert_eq!(at(&a, "/genres"), json!(["electronic"]));
    assert_eq!(at(&a, "/description"), "Recorded at night & mixed at dawn.");
    assert_eq!(
        at(&a, "/art_url"),
        "https://f4.bcbits.com/img/a0000000901_0.jpg"
    );
    assert_eq!(at(&a, "/artists/0/role"), "main");
    assert_eq!(at(&a, "/scope"), "public");
    let tracks = at(&r, "/tracks");
    let ids: Vec<&str> = tracks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("native")?.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "t.nightglass.dawn",
            "t.nightglass.noon",
            "t.nightglass.first-light.3"
        ]
    );
    assert_eq!(at(&tracks, "/0/duration_ms"), 201_400);
    assert_eq!(
        at(&tracks, "/0/album_ref"),
        "bandcamp~al.nightglass.first-light"
    );
    assert_eq!(
        at(&tracks, "/0/formats"),
        json!([{ "codec": "mp3", "bitrate_kbps": 128, "lossless": false }])
    );
    assert!(
        tracks.pointer("/1/formats").is_none(),
        "streaming-off track has no formats"
    );
    assert!(
        !r.to_string().contains("/stream/"),
        "stream URLs stay out of metadata"
    );

    let fetched = ok(p.rpc("fetch", None, &json!({ "refs": ["t.nightglass.dawn", "t.nightglass.first-light.3", "ar.nightglass", "t.nightglass.missing", "bad id"] }))?)?;
    assert_eq!(
        natives(&fetched),
        vec![
            "t.nightglass.dawn",
            "t.nightglass.first-light.3",
            "ar.nightglass"
        ]
    );
    let dawn = item(&fetched, "t.nightglass.dawn")
        .cloned()
        .unwrap_or_default();
    assert_eq!(at(&dawn, "/release_date"), "2024-03-15");
    assert_eq!(at(&dawn, "/tags"), json!(["synthwave", "night"]));
    assert_eq!(
        at(&dawn, "/album_ref"),
        "bandcamp~al.nightglass.first-light"
    );
    Ok(())
}

#[test]
fn artist_page_lists_discography_with_overflow() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let r = ok(p.rpc("artist", None, &json!({ "native": "ar.nightglass" }))?)?;
    assert_eq!(at(&r, "/artist/title"), "Night Glass");
    assert_eq!(
        at(&r, "/artist/description"),
        "Two synths & a tape machine."
    );
    assert_eq!(
        at(&r, "/artist/art_url"),
        "https://f4.bcbits.com/img/0005550001_0.jpg"
    );
    let albums: Vec<Value> = at(&r, "/albums").as_array().cloned().unwrap_or_default();
    let ids: Vec<Value> = albums.iter().map(|a| at(a, "/native")).collect();
    assert_eq!(
        ids,
        vec![
            json!("al.nightglass.first-light"),
            json!("al.nightglass.late-hours")
        ]
    );
    assert_eq!(at(&r, "/top_tracks/0/native"), "t.nightglass.dawn");
    assert_eq!(
        at(&r, "/top_tracks/0/artists/0/name"),
        "Night Glass feat. Echo"
    );
    assert_eq!(at(&r, "/similar"), json!([]));
    let missing = p.rpc("artist", None, &json!({ "native": "ar.nobody" }))?;
    assert_eq!(code(&missing).as_deref(), Some("not_found"));
    Ok(())
}

#[test]
fn rate_limits_retry_short_waits_and_surface_long_ones() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let started = Instant::now();
    let busy = ok(p.rpc("search", None, &json!({ "query": "busy" }))?)?;
    assert_eq!(natives(&busy).len(), 4);
    assert!(started.elapsed().as_millis() >= 900);
    let flood = p.rpc("search", None, &json!({ "query": "flood" }))?;
    assert_eq!(code(&flood).as_deref(), Some("upstream.rate_limited"));
    assert_eq!(status(&flood), Some(429));
    assert!(
        at(&flood.err().unwrap_or_default(), "/message")
            .as_str()
            .is_some_and(|m| m.contains("120"))
    );
    assert_eq!(server.stats.rate_limited.load(Ordering::Relaxed), 1);
    Ok(())
}
