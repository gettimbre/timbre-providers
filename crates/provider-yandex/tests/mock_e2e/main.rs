//! End-to-end mock integration and `timbre-plugin-conformance` verification for
//! `provider-yandex` (no real Yandex hosts, keys, or tokens).

mod audit;
mod conformance;
mod discovery;
mod discovery_mock;
mod fixtures;
mod ipc;
mod mock_server;
mod personal;

use fixtures::{MEDIA_SIZE, plain_media};
use ipc::PluginHarness;
use mock_server::{MockYmServer, TEST_SIGN_KEY, VALID_TOKEN};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

pub(crate) fn spawn_with(
    server: &MockYmServer,
    sign_key: Option<&str>,
) -> Result<PluginHarness, String> {
    let base = server.base_url();
    let mut env = vec![
        ("TIMBRE_YM_API_BASE", base.as_str()),
        ("TIMBRE_YM_ART_BASE", "https://avatars.yandex.net"),
    ];
    if let Some(k) = sign_key {
        env.push(("TIMBRE_YM_SIGN_KEY", k));
    }
    PluginHarness::spawn(&env)
}

pub(crate) fn account() -> AccountContext {
    AccountContext {
        id: "ym-42".to_owned(),
        version: 1,
        credential: VALID_TOKEN.to_owned(),
    }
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

pub(crate) fn ok<T>(r: Result<T, Value>) -> Result<T, String> {
    r.map_err(|e| format!("plugin error: {e}"))
}

pub(crate) fn err_code(res: Result<Value, Value>) -> Option<String> {
    res.err()
        .and_then(|e| e.get("code").and_then(Value::as_str).map(str::to_owned))
}

#[test]
fn search_fetch_and_art_keys() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    assert_eq!(plugin.hello.provider_id, "yandex");

    let search = plugin
        .rpc("search", None, &json!({ "query": "ambient", "limit": 10 }))
        .and_then(ok)?;
    assert_eq!(
        natives(&search),
        ["t.101", "t.102", "t.103", "al.55", "ar.7"]
    );
    let first = search
        .get("items")
        .and_then(|i| i.get(0))
        .ok_or("no first item")?;
    assert_eq!(
        first.get("art_key").and_then(Value::as_str),
        Some("get-music-content/1000/t101")
    );
    assert_eq!(
        first.get("art_url").and_then(Value::as_str),
        Some("https://avatars.yandex.net/get-music-content/1000/t101/1000x1000")
    );
    assert_eq!(first.get("explicit"), Some(&json!(true)));
    assert_eq!(
        first.get("album_name").and_then(Value::as_str),
        Some("Synthetic Album 55")
    );

    let art = plugin
        .rpc(
            "art.url",
            None,
            &json!({ "art_key": "get-music-content/1000/al55" }),
        )
        .and_then(ok)?;
    assert_eq!(
        art.get("url").and_then(Value::as_str),
        Some("https://avatars.yandex.net/get-music-content/1000/al55/1000x1000")
    );
    assert!(
        plugin
            .rpc("art.url", None, &json!({ "art_key": "../evil" }))?
            .is_err()
    );

    let refs =
        json!({ "refs": ["t.102", "yandex~al.55", "t.101", "ar.7", "pl.42.1003", "t.9999"] });
    let fetched = plugin.rpc("fetch", None, &refs).and_then(ok)?;
    assert_eq!(
        natives(&fetched),
        ["t.102", "al.55", "t.101", "ar.7", "pl.42.1003"]
    );
    assert_eq!(server.stats.batch_fetches.load(Ordering::Relaxed), 1);

    let limited = plugin
        .rpc("search", None, &json!({ "query": "rate_limit" }))
        .and_then(ok)?;
    assert_eq!(natives(&limited).len(), 5);
    assert_eq!(server.stats.rate_limit_hits.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn byoc_link_collections_and_order_preserving_hydration() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, Some(TEST_SIGN_KEY))?;

    let unlinked = plugin.rpc("collections", None, &json!({}))?;
    assert_eq!(err_code(unlinked), Some("auth.required".into()));
    let begin = plugin
        .rpc("account.begin_link", None, &json!({}))
        .and_then(ok)?;
    assert_eq!(
        begin.get("kind").and_then(Value::as_str),
        Some("token_prompt")
    );

    let bad = plugin.rpc("account.complete_link", None, &json!({ "secret": "wrong" }))?;
    let bad_err = bad.clone().err().ok_or("expected 401")?;
    assert_eq!(bad_err.get("status").and_then(Value::as_u64), Some(401));
    assert!(!bad_err.to_string().contains("wrong"));
    let expired = AccountContext {
        credential: "stale-token".to_owned(),
        ..account()
    };
    let stale = plugin.rpc("collections", Some(&expired), &json!({}))?;
    assert_eq!(err_code(stale), Some("auth.unauthorized".into()));

    let linked = plugin
        .rpc(
            "account.complete_link",
            None,
            &json!({ "secret": VALID_TOKEN }),
        )
        .and_then(ok)?;
    assert_eq!(
        linked.get("account_id").and_then(Value::as_str),
        Some("ym-42")
    );
    assert_eq!(
        linked.get("display").and_then(Value::as_str),
        Some("Demo User")
    );

    let acct = account();
    let cols = plugin
        .rpc("collections", Some(&acct), &json!({ "limit": 2 }))
        .and_then(ok)?;
    assert_eq!(natives(&cols), ["pl.likes", "pl.42.1003"]);
    assert_eq!(cols.get("total"), Some(&json!(5)));

    let likes = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.likes" }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&likes), ["t.102", "t.101"]);
    let pl = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.42.1003" }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&pl), ["t.101", "t.102", "t.103"]);
    assert_eq!(pl.get("total").and_then(Value::as_u64), Some(4));
    let paged = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.42.1003", "offset": 1, "limit": 1 }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&paged), ["t.102"]);
    assert_eq!(paged.get("has_more"), Some(&json!(true)));
    let album = plugin
        .rpc("collection_items", None, &json!({ "native": "al.55" }))
        .and_then(ok)?;
    assert_eq!(natives(&album), ["t.101", "t.102", "t.106"]);
    Ok(())
}

#[test]
fn locate_proxied_encraw_and_byte_exact_range_reads() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();

    let loc = plugin
        .rpc("locate", Some(&acct), &json!({ "native": "t.101" }))
        .and_then(ok)?;
    let proxied = loc
        .get("proxied")
        .ok_or_else(|| format!("expected proxied, got {loc}"))?;
    assert_eq!(proxied.get("size").and_then(Value::as_u64), Some(400_000));
    assert_eq!(
        proxied.get("format").and_then(Value::as_str),
        Some("flac_lossless")
    );
    assert_eq!(
        proxied.get("container").and_then(Value::as_str),
        Some("flac")
    );

    let plain = plain_media();
    let mut cases = vec![(0_usize, 4_usize)];
    for start in [0, 1, 15, 16, 17, 4_095, 16_383, 16_385, 123_457, 399_990] {
        for len in [1, 16, 33, 20_000] {
            cases.push((start, len));
        }
    }
    for (start, len) in cases {
        let got = plugin.read_bytes(
            Some(&acct),
            &json!({ "native": "t.101", "offset": start, "len": len, "format": "flac_lossless" }),
        ).and_then(ok)?;
        let end = (start + len).min(MEDIA_SIZE);
        assert_eq!(
            Some(got.as_slice()),
            plain.get(start..end),
            "range {start}+{len}"
        );
    }
    let head = plugin
        .read_bytes(
            Some(&acct),
            &json!({ "native": "t.101", "offset": 0, "len": 4 }),
        )
        .and_then(ok)?;
    assert_eq!(head, b"fLaC");
    let tail = plugin
        .read_bytes(
            Some(&acct),
            &json!({ "native": "t.101", "offset": 399_000 }),
        )
        .and_then(ok)?;
    assert_eq!(tail.len(), 1_000);
    let past = plugin.read_bytes(
        Some(&acct),
        &json!({ "native": "t.101", "offset": 500_000 }),
    )?;
    assert!(past.is_err());
    let wrong_fmt = plugin.read_bytes(
        Some(&acct),
        &json!({ "native": "t.101", "format": "mp3_320" }),
    )?;
    assert_eq!(
        err_code(wrong_fmt.map(|_| Value::Null)),
        Some("format.mismatch".into())
    );

    // locate + the `mp3_320` pin; every flac read reuses the cached resolution.
    assert_eq!(server.stats.file_info_hits.load(Ordering::Relaxed), 2);
    assert_eq!(server.stats.bad_signs.load(Ordering::Relaxed), 0);
    assert!(server.stats.media_hits.load(Ordering::Relaxed) >= 40);
    Ok(())
}

#[test]
fn second_account_does_not_reuse_first_accounts_resolution() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let a = account();
    let b = AccountContext {
        id: "ym-77".to_owned(),
        version: 1,
        credential: "ym-oauth-other-unentitled".to_owned(),
    };

    let loc = plugin
        .rpc("locate", Some(&a), &json!({ "native": "t.101" }))
        .and_then(ok)?;
    assert!(loc.get("proxied").is_some(), "{loc}");
    let head = plugin
        .read_bytes(
            Some(&a),
            &json!({ "native": "t.101", "offset": 0, "len": 4 }),
        )
        .and_then(ok)?;
    assert_eq!(head, b"fLaC");
    let after_a = server.stats.file_info_hits.load(Ordering::Relaxed);

    let res = plugin.rpc("locate", Some(&b), &json!({ "native": "t.101" }))?;
    assert_eq!(err_code(res), Some("unavailable.preview_only".into()));
    let read = plugin.read_bytes(
        Some(&b),
        &json!({ "native": "t.101", "offset": 0, "len": 4, "format": "flac_lossless" }),
    )?;
    assert_eq!(
        err_code(read.map(|_| Value::Null)),
        Some("unavailable.preview_only".into())
    );
    assert_eq!(
        server.stats.file_info_hits.load(Ordering::Relaxed),
        after_a + 2
    );
    let anon = plugin.rpc("locate", None, &json!({ "native": "t.101" }))?;
    assert!(anon.is_ok());
    assert_eq!(
        server.stats.file_info_hits.load(Ordering::Relaxed),
        after_a + 3
    );
    let lyrics = plugin
        .rpc("lyrics", Some(&a), &json!({ "native": "t.101" }))
        .and_then(ok)?;
    assert!(lyrics.pointer("/lyrics/0/lines").is_some(), "{lyrics}");
    assert_eq!(server.stats.leaked_auth.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn locate_http_fallback_pins_and_unavailability() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, Some(TEST_SIGN_KEY))?;

    let loc = plugin
        .rpc("locate", None, &json!({ "native": "t.102" }))
        .and_then(ok)?;
    let http = loc
        .get("http")
        .ok_or_else(|| format!("expected http, got {loc}"))?;
    assert_eq!(http.get("format").and_then(Value::as_str), Some("mp3_320"));
    assert_eq!(http.get("variant").and_then(Value::as_str), Some("mp3"));
    assert!(
        http.get("expires_at_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 1_700_000_000_000
    );
    let pinned = plugin.rpc(
        "locate",
        None,
        &json!({ "native": "t.102", "variant": "flac" }),
    )?;
    assert_eq!(err_code(pinned), Some("format.mismatch".into()));

    for (native, code) in [
        ("t.103", "unavailable.geo"),
        ("t.104", "unavailable.preview_only"),
        ("t.105", "unavailable.removed"),
        ("t.106", "unavailable.geo"),
        ("t.107", "unavailable.preview_only"),
        ("t.999", "unavailable.removed"),
    ] {
        let res = plugin.rpc("locate", None, &json!({ "native": native }))?;
        assert_eq!(err_code(res), Some(code.to_owned()), "{native}");
    }
    Ok(())
}

#[test]
fn missing_or_wrong_sign_key_fails_cleanly() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut no_key = spawn_with(&server, None)?;
    let res = no_key.rpc("locate", None, &json!({ "native": "t.101" }))?;
    assert_eq!(err_code(res), Some("config_missing".into()));
    assert!(
        no_key
            .rpc("search", None, &json!({ "query": "x" }))?
            .is_ok()
    );

    let mut wrong = spawn_with(&server, Some("not-the-key"))?;
    let res = wrong.rpc("locate", None, &json!({ "native": "t.101" }))?;
    assert_eq!(err_code(res), Some("upstream.sign_rejected".into()));
    assert_eq!(server.stats.bad_signs.load(Ordering::Relaxed), 1);
    Ok(())
}
