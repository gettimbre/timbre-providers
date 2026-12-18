//! End-to-end tests: the real `provider-apple` binary over framed IPC against
//! a local mock of `amp-api.music.apple.com` and `music.apple.com`.

mod catalog;
mod conformance;
mod fixtures;
mod ipc;
mod library;
mod mock_server;

use ipc::PluginHarness;
use mock_server::MockApple;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::{AccountContext, Capability};

pub(crate) fn env_for(
    server: &MockApple,
    dev_token: Option<&str>,
    storefront: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("TIMBRE_APPLE_API_BASE".into(), server.base()),
        ("TIMBRE_APPLE_WEB_BASE".into(), server.base()),
    ];
    if let Some(tok) = dev_token {
        env.push(("TIMBRE_APPLE_DEV_TOKEN".into(), tok.into()));
    }
    if let Some(sf) = storefront {
        env.push(("TIMBRE_APPLE_STOREFRONT".into(), sf.into()));
    }
    env
}

pub(crate) fn spawn(
    server: &MockApple,
    dev_token: Option<&str>,
    storefront: Option<&str>,
) -> Result<PluginHarness, String> {
    let env = env_for(server, dev_token, storefront);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    PluginHarness::spawn(&pairs)
}

pub(crate) fn account(token: &str) -> AccountContext {
    AccountContext {
        id: "apple-kz-0123456789abcdef".into(),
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
fn hello_contract_is_account_optional_and_zero_drm_bypass() -> Result<(), String> {
    let server = MockApple::start()?;
    let p = spawn(&server, None, None)?;
    assert_eq!(p.hello.provider_id, "apple");
    assert_eq!(p.hello.display_name, "Apple Music");
    assert!(p.hello.account_optional);
    assert!(
        p.hello.deliveries.is_empty(),
        "apple must advertise no direct audio deliveries"
    );
    let caps = &p.hello.capabilities;
    for present in [
        Capability::Search,
        Capability::Fetch,
        Capability::Collections,
        Capability::TypedCollections,
        Capability::Locate,
        Capability::Lyrics,
        Capability::Album,
        Capability::Artist,
        Capability::Related,
        Capability::Station,
        Capability::Mixes,
    ] {
        assert!(caps.contains(&present), "missing {present:?}");
    }
    for absent in [
        Capability::Read,
        Capability::Timed,
        Capability::LibraryWrite,
    ] {
        assert!(!caps.contains(&absent), "{absent:?} must not be declared");
    }
    Ok(())
}

#[test]
fn auto_discovers_public_web_jwt_and_rotates_on_401() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, None, Some("us"))?;

    let r1 = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "dawn", "kinds": ["track"] }),
    )?)?;
    assert_eq!(natives(&r1), vec!["t.1001", "t.1002"]);
    assert_eq!(server.stats.web_html_hits.load(Ordering::Relaxed), 1);
    assert_eq!(server.stats.web_js_hits.load(Ordering::Relaxed), 1);

    // Second request uses the cached web JWT without scraping again.
    let _ = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "dawn", "kinds": ["track"] }),
    )?)?;
    assert_eq!(server.stats.web_js_hits.load(Ordering::Relaxed), 1);

    // Rotate upstream JWT -> plugin gets 401, re-discovers JWT V2, and succeeds.
    server.rotate_dev_jwt();
    let r3 = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "dawn", "kinds": ["track"] }),
    )?)?;
    assert_eq!(natives(&r3), vec!["t.1001", "t.1002"]);
    assert_eq!(server.stats.web_js_hits.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn rate_limits_retry_short_waits_and_surface_long_ones() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(fixtures::DEV_JWT_V1), Some("us"))?;

    let started = Instant::now();
    let busy = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "busy", "kinds": ["track"] }),
    )?)?;
    assert_eq!(natives(&busy), vec!["t.1001", "t.1002"]);
    assert!(started.elapsed().as_millis() >= 900);

    let flood = p.rpc(
        "search",
        None,
        &json!({ "query": "flood", "kinds": ["track"] }),
    )?;
    assert_eq!(code(&flood).as_deref(), Some("upstream.rate_limited"));
    assert_eq!(status(&flood), Some(429));
    assert!(
        at(&flood.err().unwrap_or_default(), "/message")
            .as_str()
            .is_some_and(|m| m.contains("120"))
    );
    assert_eq!(server.stats.rate_limited_hits.load(Ordering::Relaxed), 1);
    Ok(())
}
