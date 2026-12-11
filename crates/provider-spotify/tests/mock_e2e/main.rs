//! End-to-end suite for `provider-spotify` against a local mock of Spotify
//! Accounts, the Development Mode Web API, and an audio range source.

mod conformance;
mod discovery;
mod fixtures;
mod ipc;
mod mock_routes;
mod mock_server;
mod streaming;

use fixtures::{AL, AR, AR2, PL_PRIVATE, PL_PUBLIC, T_GONE, T_OK, T_TWO};
use ipc::PluginHarness;
use mock_server::MockSpotify;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::AccountContext;

pub(crate) const CLIENT_ID: &str = "byoc-test-client";

pub(crate) fn env_for(server: &MockSpotify) -> Vec<(String, String)> {
    let base = server.base();
    vec![
        ("TIMBRE_SPOTIFY_CLIENT_ID".into(), CLIENT_ID.into()),
        (
            "TIMBRE_SPOTIFY_REDIRECT_URI".into(),
            "http://127.0.0.1:8898/callback".into(),
        ),
        ("TIMBRE_SPOTIFY_API_BASE".into(), format!("{base}/v1")),
        ("TIMBRE_SPOTIFY_ACCOUNTS_BASE".into(), base.clone()),
        ("TIMBRE_SPOTIFY_AUDIO_BASE".into(), format!("{base}/audio")),
    ]
}

pub(crate) fn spawn(server: &MockSpotify) -> Result<PluginHarness, String> {
    let env = env_for(server);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    PluginHarness::spawn(&pairs)
}

pub(crate) fn account(
    access: &str,
    refresh: &str,
    expires_at_ms: u64,
    version: u64,
) -> AccountContext {
    let cred =
        json!({ "access_token": access, "refresh_token": refresh, "expires_at_ms": expires_at_ms });
    AccountContext {
        id: "sp-mockuser".into(),
        version,
        credential: cred.to_string(),
    }
}

pub(crate) fn live() -> AccountContext {
    account("at-live", "rt-1", 4_102_444_800_000, 1)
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
        .map_or_default(|a| {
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

pub(crate) fn s<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a str> {
    v?.get(k)?.as_str()
}

#[test]
fn pkce_link_flow_is_one_shot_and_byoc() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    assert_eq!(p.hello.provider_id, "spotify");
    let begin = ok(p.rpc(
        "account.begin_link",
        None,
        &json!({ "method": "oauth_pkce" }),
    )?)?;
    assert_eq!(s(Some(&begin), "kind"), Some("oauth_url"));
    let url =
        url::Url::parse(s(Some(&begin), "url").ok_or("no url")?).map_err(|e| e.to_string())?;
    let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(q.get("client_id").map(String::as_str), Some(CLIENT_ID));
    assert_eq!(
        q.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(
        q.get("scope")
            .is_some_and(|sc| sc.contains("streaming") && sc.contains("user-follow-read"))
    );
    let state = s(Some(&begin), "state").ok_or("no state")?.to_owned();
    assert_eq!(q.get("state"), Some(&state));
    *server
        .stats
        .expected_challenge
        .lock()
        .map_err(|e| e.to_string())? = q.get("code_challenge").cloned();

    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "oauth_pkce", "secret": "mock-code", "state": state }),
    )?)?;
    assert_eq!(s(Some(&done), "account_id"), Some("sp-mockuser"));
    assert_eq!(s(Some(&done), "display"), Some("Mock User"));
    let cred: Value = serde_json::from_str(s(Some(&done), "credential").ok_or("no cred")?)
        .map_err(|e| e.to_string())?;
    assert_eq!(
        (
            s(Some(&cred), "access_token"),
            s(Some(&cred), "refresh_token")
        ),
        (Some("at-linked"), Some("rt-1"))
    );
    let replay = p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": "mock-code", "state": state }),
    )?;
    assert_eq!(code(replay), Some("link.state_unknown".into()));

    let mut bare = PluginHarness::spawn(&[("TIMBRE_SPOTIFY_AUDIO_BASE", "http://127.0.0.1:9")])?;
    assert_eq!(
        code(bare.rpc("account.begin_link", None, &json!({}))?),
        Some("config.client_id_missing".into())
    );
    assert_eq!(
        code(bare.rpc("search", None, &json!({ "query": "x" }))?),
        Some("auth.required".into())
    );
    Ok(())
}

#[test]
fn refresh_publishes_credentials_updated_and_honours_cas() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let stale = account("at-expired", "rt-1", 1, 5);
    let mut p = spawn(&server)?;
    ok(p.rpc("search", Some(&stale), &json!({ "query": "ambient" }))?)?;
    let upd = p
        .credential_updates
        .first()
        .cloned()
        .ok_or("no CredentialsUpdated")?;
    assert_eq!(upd.get("generation").and_then(Value::as_u64), Some(6));
    assert_eq!(s(Some(&upd), "account"), Some("sp-mockuser"));
    assert!(
        s(Some(&upd), "credential")
            .is_some_and(|c| c.contains("at-refreshed") && c.contains("rt-1"))
    );
    ok(p.rpc("search", Some(&stale), &json!({ "query": "ambient" }))?)?;
    assert_eq!(
        server.stats.refreshes.load(Ordering::Relaxed),
        1,
        "accepted generation is reused"
    );

    let mut rejecting = spawn(&server)?;
    rejecting.accept_credentials = false;
    ok(rejecting.rpc("search", Some(&stale), &json!({ "query": "ambient" }))?)?;
    ok(rejecting.rpc("search", Some(&stale), &json!({ "query": "ambient" }))?)?;
    assert_eq!(
        server.stats.refreshes.load(Ordering::Relaxed),
        3,
        "rejected CAS is not cached"
    );

    let revoked = AccountContext {
        id: "sp-revoked".into(),
        ..account("at-revoked", "rt-revoked", 4_102_444_800_000, 2)
    };
    let err = p
        .rpc("collections", Some(&revoked), &json!({}))?
        .err()
        .ok_or("expected 401")?;
    assert_eq!(err.get("status").and_then(Value::as_u64), Some(401));
    assert!(!err.to_string().contains("rt-revoked"));
    Ok(())
}

#[test]
fn search_and_fetch_carry_full_metadata_with_batch_fallback() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let found = ok(p.rpc(
        "search",
        Some(&acct),
        &json!({ "query": "ambient", "limit": 50 }),
    )?)?;
    assert_eq!(s(Some(&found), "degraded"), Some("limit_capped_at_10"));
    assert_eq!(
        natives(&found),
        [
            format!("t.{T_OK}"),
            format!("t.{T_TWO}"),
            format!("al.{AL}"),
            format!("ar.{AR}"),
            format!("pl.{PL_PUBLIC}")
        ]
    );
    let t = item(&found, &format!("t.{T_OK}"));
    assert_eq!(s(t, "isrc"), Some("QZSYN2600001"));
    assert_eq!(s(t, "album_ref"), Some(format!("spotify~al.{AL}").as_str()));
    assert_eq!(
        t.and_then(|t| t.get("artists"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        t.and_then(|t| t.get("year")).and_then(Value::as_u64),
        Some(2024)
    );
    assert_eq!(
        t.and_then(|t| t.get("track_number"))
            .and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        s(t, "art_url"),
        Some("https://i.scdn.co/image/ab67616d00000640aa")
    );
    assert_eq!(
        s(t, "permalink_url"),
        Some(format!("https://open.spotify.com/track/{T_OK}").as_str())
    );
    assert_eq!(s(t, "scope"), Some("public"));

    let refs = json!({ "refs": [format!("t.{T_OK}"), format!("al.{AL}"), format!("ar.{AR}"), format!("pl.{PL_PRIVATE}"), "pl.liked", format!("t.{T_GONE}")] });
    let got = ok(p.rpc("fetch", Some(&acct), &refs)?)?;
    assert_eq!(
        natives(&got),
        [
            format!("t.{T_OK}"),
            format!("al.{AL}"),
            format!("ar.{AR}"),
            format!("pl.{PL_PRIVATE}"),
            "pl.liked".to_owned()
        ]
    );
    let album = item(&got, &format!("al.{AL}"));
    assert_eq!(s(album, "upc"), Some("000000000017"));
    assert_eq!(
        album.and_then(|a| a.get("genres")),
        Some(&json!(["ambient"]))
    );
    assert_eq!(
        item(&got, &format!("ar.{AR}")).and_then(|a| a.get("genres")),
        Some(&json!(["ambient", "drone"]))
    );
    assert_eq!(
        s(item(&got, &format!("pl.{PL_PRIVATE}")), "scope"),
        Some("account")
    );
    assert_eq!(server.stats.batch_attempts.load(Ordering::Relaxed), 3);
    ok(p.rpc("fetch", Some(&acct), &refs)?)?;
    assert_eq!(
        server.stats.batch_attempts.load(Ordering::Relaxed),
        3,
        "refused batch is not retried"
    );

    ok(p.rpc("search", Some(&acct), &json!({ "query": "rate_limit" }))?)?;
    let started = Instant::now();
    let ban = p
        .rpc("search", Some(&acct), &json!({ "query": "ban" }))?
        .err()
        .ok_or("expected 429")?;
    assert_eq!(ban.get("status").and_then(Value::as_u64), Some(429));
    assert!(
        started.elapsed().as_secs() < 3,
        "86400s Retry-After must not be slept"
    );
    Ok(())
}

#[test]
fn library_collections_are_private_and_honestly_paged() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    assert_eq!(
        code(p.rpc("collections", None, &json!({}))?),
        Some("auth.required".into())
    );
    let acct = live();
    let all = ok(p.rpc("collections", Some(&acct), &json!({ "limit": 10 }))?)?;
    let expected = [
        "pl.liked".to_owned(),
        format!("pl.{PL_PRIVATE}"),
        format!("pl.{PL_PUBLIC}"),
        format!("al.{AL}"),
        format!("ar.{AR}"),
        format!("ar.{AR2}"),
    ];
    assert_eq!(natives(&all), expected);
    assert_eq!(all.get("total").and_then(Value::as_u64), Some(6));
    let scopes: Vec<&str> = all
        .get("items")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(|i| s(Some(i), "scope")).collect());
    assert!(scopes.iter().all(|sc| *sc == "account"), "{scopes:?}");
    let mid = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "offset": 2, "limit": 2 }),
    )?)?;
    assert_eq!(
        natives(&mid),
        expected.get(2..4).map_or_default(<[String]>::to_vec)
    );
    assert_eq!(mid.get("has_more"), Some(&json!(true)));
    let tail = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "offset": 4, "limit": 10 }),
    )?)?;
    assert_eq!(
        natives(&tail),
        expected.get(4..).map_or_default(<[String]>::to_vec)
    );
    assert_eq!(tail.get("has_more"), Some(&json!(false)));

    let liked = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.liked" }),
    )?)?;
    assert_eq!(natives(&liked).len(), 3);
    assert_eq!(
        item(&liked, &format!("t.{T_OK}")).and_then(|t| t.get("provider_liked")),
        Some(&json!(true))
    );
    let pl = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": format!("pl.{PL_PRIVATE}") }),
    )?)?;
    assert_eq!(natives(&pl), [format!("t.{T_TWO}"), format!("t.{T_OK}")]);
    assert_eq!(
        s(item(&pl, &format!("t.{T_TWO}")), "scope"),
        Some("account")
    );
    let al = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": format!("al.{AL}") }),
    )?)?;
    assert_eq!(natives(&al).len(), 3);
    assert_eq!(
        s(item(&al, &format!("t.{T_TWO}")), "album_ref"),
        Some(format!("spotify~al.{AL}").as_str())
    );
    let ar = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": format!("ar.{AR}") }),
    )?)?;
    assert_eq!(natives(&ar), [format!("al.{AL}")]);
    Ok(())
}
