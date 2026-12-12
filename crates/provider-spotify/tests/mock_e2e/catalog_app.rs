//! Optional catalog app (`client_credentials`) and librespot track metadata
//! when the Web API rate limits the shared client id.

use crate::fixtures::T_OK;
use crate::ipc::PluginHarness;
use crate::mock_routes::{CATALOG_ID, CATALOG_SECRET};
use crate::mock_server::MockSpotify;
use crate::{env_for, live, ok, s, spawn};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[test]
fn search_uses_the_app_token_when_a_catalog_app_is_set() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut env = env_for(&server);
    env.push(("TIMBRE_SPOTIFY_CLIENT_ID".into(), CATALOG_ID.into()));
    env.push(("TIMBRE_SPOTIFY_CLIENT_SECRET".into(), CATALOG_SECRET.into()));
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut p = PluginHarness::spawn(&pairs)?;
    for q in ["ambient", "drone"] {
        let got = ok(p.rpc("search", Some(&live()), &json!({ "query": q, "limit": 5 }))?)?;
        assert!(
            got.get("items")
                .and_then(Value::as_array)
                .is_some_and(|i| !i.is_empty())
        );
    }
    assert_eq!(server.stats.catalog_grants.load(Ordering::Relaxed), 1);
    let seen = server
        .stats
        .search_auth
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    assert_eq!(seen, ["at-catalog market=-", "at-catalog market=-"]);
    Ok(())
}

#[test]
fn search_keeps_the_user_token_without_a_catalog_app() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    ok(p.rpc("search", Some(&live()), &json!({ "query": "ambient" }))?)?;
    assert_eq!(server.stats.catalog_grants.load(Ordering::Relaxed), 0);
    let seen = server
        .stats
        .search_auth
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    assert_eq!(seen, ["at-live market=from_token"]);
    Ok(())
}

#[test]
fn rate_limited_track_fetch_falls_back_to_librespot_metadata() -> Result<(), String> {
    let server = MockSpotify::start()?;
    server
        .stats
        .tracks_rate_limited
        .store(true, Ordering::Relaxed);
    let mut p = spawn(&server)?;
    let got = ok(p.rpc(
        "fetch",
        Some(&live()),
        &json!({ "refs": [format!("t.{T_OK}")] }),
    )?)?;
    let items = got
        .get("items")
        .and_then(Value::as_array)
        .ok_or("no items")?;
    let t = items.first();
    assert_eq!(s(t, "native"), Some(format!("t.{T_OK}").as_str()));
    assert!(s(t, "title").is_some_and(|x| !x.is_empty()));
    assert!(
        t.and_then(|t| t.get("duration_ms"))
            .and_then(Value::as_u64)
            .is_some()
    );
    Ok(())
}
