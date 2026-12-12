//! End-to-end tests: the real `provider-tidal` binary over IPC against a local
//! mock of the TIDAL auth host and API with synthetic ids.

mod catalog;
mod conformance;
mod fixtures;
mod ipc;
mod library;
mod mock_api;
mod mock_server;
mod streaming;

use fixtures::{CLIENT_ID, GOOD_ACCESS, GOOD_REFRESH, REFRESHED_ACCESS};
use ipc::PluginHarness;
use mock_server::MockTidal;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::AccountContext;

pub(crate) fn env_for(server: &MockTidal, delivery: &str) -> Vec<(String, String)> {
    vec![
        (
            "TIMBRE_TIDAL_AUTH_BASE".into(),
            format!("{}/auth", server.base()),
        ),
        (
            "TIMBRE_TIDAL_API_BASE".into(),
            format!("{}/v1", server.base()),
        ),
        ("TIMBRE_TIDAL_CLIENT_ID".into(), CLIENT_ID.into()),
        (
            "TIMBRE_TIDAL_ART_BASE".into(),
            "https://images.tidal.invalid/images".into(),
        ),
        ("TIMBRE_TIDAL_DELIVERY".into(), delivery.into()),
    ]
}

/// `drop` removes keys from the default env (missing client id path).
pub(crate) fn spawn(
    server: &MockTidal,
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

pub(crate) fn credential(access: &str, refresh: &str, expires_at_ms: u64) -> String {
    json!({ "access": access, "refresh": refresh, "expires_at_ms": expires_at_ms,
            "user_id": "77", "country": "NO" })
    .to_string()
}

pub(crate) fn account_with(
    access: &str,
    refresh: &str,
    expires_at_ms: u64,
    version: u64,
) -> AccountContext {
    AccountContext {
        id: "tidal-77".into(),
        version,
        credential: credential(access, refresh, expires_at_ms),
    }
}

pub(crate) fn account() -> AccountContext {
    account_with(GOOD_ACCESS, GOOD_REFRESH, 4_102_444_800_000, 1)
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
fn device_flow_pending_then_success() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    assert_eq!(p.hello.provider_id, "tidal");
    assert!(!p.hello.account_optional);
    let begin = ok(p.rpc(
        "account.begin_link",
        None,
        &json!({ "method": "device_code" }),
    )?)?;
    assert_eq!(at(&begin, "/kind"), "device_code");
    assert_eq!(
        at(&begin, "/verification_url"),
        "https://link.tidal.invalid/ABCDE"
    );
    assert_eq!(at(&begin, "/user_code"), "ABCDE");
    assert_eq!(at(&begin, "/expires_in_secs"), 300);
    let poll = json!({ "method": "device_code", "secret": at(&begin, "/poll_token") });
    let pending = p.rpc("account.complete_link", None, &poll)?;
    let err = pending.clone().err().unwrap_or_default();
    assert_eq!(code(pending).as_deref(), Some("auth_pending"));
    assert_eq!(at(&err, "/retryable"), true);
    assert_eq!(at(&err, "/status"), 409);
    let slow = p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "device_code", "secret": "dev-slow" }),
    )?;
    assert_eq!(code(slow).as_deref(), Some("auth_slow_down"));
    let done = ok(p.rpc("account.complete_link", None, &poll)?)?;
    assert_eq!(at(&done, "/account_id"), "tidal-77");
    assert_eq!(at(&done, "/display"), "mock_listener");
    let cred: Value = serde_json::from_str(at(&done, "/credential").as_str().unwrap_or(""))
        .map_err(|e| e.to_string())?;
    assert_eq!(at(&cred, "/access"), GOOD_ACCESS);
    assert_eq!(at(&cred, "/refresh"), GOOD_REFRESH);
    assert_eq!(at(&cred, "/user_id"), "77");
    assert_eq!(at(&cred, "/country"), "NO");
    assert_eq!(server.stats.sessions.load(Ordering::Relaxed), 0);

    let bare = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": "dev-code-nouser" }),
    )?)?;
    assert_eq!(at(&bare, "/account_id"), "tidal-77");
    assert_eq!(server.stats.sessions.load(Ordering::Relaxed), 1);
    let expired = p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": "dev-expired" }),
    )?;
    assert_eq!(code(expired).as_deref(), Some("auth.expired"));
    Ok(())
}

#[test]
fn missing_client_id_is_clean_config_error_and_hello_still_works() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &["TIMBRE_TIDAL_CLIENT_ID"])?;
    assert_eq!(p.hello.capabilities.len(), 11);
    for op in ["search", "account.begin_link"] {
        let r = p.rpc(op, Some(&account()), &json!({ "query": "synth" }))?;
        let err = r.clone().err().unwrap_or_default();
        assert_eq!(code(r).as_deref(), Some("config_missing"), "{op}");
        assert_eq!(at(&err, "/status"), 503);
    }
    Ok(())
}

#[test]
fn expired_credential_refreshes_and_publishes_with_cas() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let acct = account_with("at-old", GOOD_REFRESH, 1, 4);
    ok(p.rpc("search", Some(&acct), &json!({ "query": "synth" }))?)?;
    assert_eq!(p.credential_updates.len(), 1);
    let upd = p.credential_updates.first().cloned().unwrap_or_default();
    assert_eq!(at(&upd, "/account"), "tidal-77");
    assert_eq!(at(&upd, "/generation"), 5);
    let blob: Value = serde_json::from_str(at(&upd, "/credential").as_str().unwrap_or(""))
        .map_err(|e| e.to_string())?;
    assert_eq!(at(&blob, "/access"), REFRESHED_ACCESS);
    assert_eq!(at(&blob, "/refresh"), GOOD_REFRESH);
    assert_eq!(at(&blob, "/user_id"), "77");
    // Accepted: generation 5 is cached, the stale host context does not refresh again.
    ok(p.rpc("search", Some(&acct), &json!({ "query": "synth" }))?)?;
    assert_eq!(server.stats.refreshes.load(Ordering::Relaxed), 1);

    p.accept_credentials = false;
    let stale = account_with("at-stale", GOOD_REFRESH, 4_102_444_800_000, 9);
    ok(p.rpc("search", Some(&stale), &json!({ "query": "synth" }))?)?;
    assert_eq!(server.stats.refreshes.load(Ordering::Relaxed), 2);
    assert_eq!(
        at(
            p.credential_updates.last().unwrap_or(&Value::Null),
            "/generation"
        ),
        10
    );
    ok(p.rpc("search", Some(&stale), &json!({ "query": "synth" }))?)?;
    assert_eq!(server.stats.refreshes.load(Ordering::Relaxed), 3);

    let revoked = account_with("at-old", "rt-revoked", 1, 1);
    let r = p.rpc("search", Some(&revoked), &json!({ "query": "synth" }))?;
    let err = r.clone().err().unwrap_or_default();
    assert_eq!(code(r).as_deref(), Some("auth.unauthorized"));
    assert_eq!(at(&err, "/status"), 401);
    let none = p.rpc("search", None, &json!({ "query": "synth" }))?;
    assert_eq!(code(none).as_deref(), Some("auth.required"));
    Ok(())
}

#[test]
fn short_retry_after_is_retried_long_one_surfaces() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let started = Instant::now();
    let r = ok(p.rpc("search", Some(&account()), &json!({ "query": "ratelimit" }))?)?;
    assert!(at(&r, "/items").as_array().is_some_and(|a| !a.is_empty()));
    assert!(started.elapsed().as_millis() >= 900);
    assert_eq!(server.stats.short_429s.load(Ordering::Relaxed), 2);
    let slow = p.rpc("search", Some(&account()), &json!({ "query": "slowlimit" }))?;
    let err = slow.clone().err().unwrap_or_default();
    assert_eq!(code(slow).as_deref(), Some("upstream.rate_limited"));
    assert_eq!(at(&err, "/status"), 429);
    assert_eq!(server.stats.long_429s.load(Ordering::Relaxed), 1);
    Ok(())
}
