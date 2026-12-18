//! Regressions from the `#32` live run: Go+ previews, publisher artist and
//! release year, private scope, cursor-paged likes, honest 401.

use crate::mock_server::MockScServer;
use crate::{demo_account, spawn_for};
use serde_json::{Value, json};
use timbre_provider_sdk::AccountContext;

fn items(v: &Value) -> Vec<Value> {
    v.get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn natives(v: &Value) -> Vec<String> {
    items(v)
        .iter()
        .filter_map(|i| i.get("native").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

#[test]
fn previews_report_full_length_and_publisher_credits() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    let found = plugin
        .rpc("search", None, &json!({ "query": "audit" }))?
        .map_err(|e| format!("search: {e}"))?;
    let list = items(&found);
    let snip = list.first().ok_or("no snip track")?;
    assert_eq!(snip.get("duration_ms"), Some(&json!(30_000)));
    assert_eq!(
        snip.get("preview"),
        Some(&json!({ "is_preview": true, "full_duration_ms": 245_000 }))
    );
    assert_eq!(snip.get("formats"), Some(&json!([])));
    assert_eq!(snip.get("playable_formats"), Some(&json!([])));

    let label = list.get(1).ok_or("no label track")?;
    assert_eq!(
        label.pointer("/artists/0/name"),
        Some(&json!("Real Performer"))
    );
    assert_eq!(
        label.pointer("/artists/0/id"),
        Some(&json!("soundcloud~a.real-performer"))
    );
    assert_eq!(
        label.pointer("/uploader/name"),
        Some(&json!("Big Label Uploads"))
    );
    assert_eq!(label.get("year"), Some(&json!(2018)));
    assert_eq!(label.get("release_date"), Some(&json!("2018-11-30")));
    assert_eq!(label.pointer("/preview/is_preview"), Some(&json!(false)));
    assert_eq!(label.pointer("/artists/0/role"), Some(&json!("main")));
    assert_eq!(
        label.pointer("/artists/1"),
        Some(&json!({ "id": "soundcloud~a.guest-star", "name": "Guest Star", "role": "featured" }))
    );
    assert_eq!(label.get("upc"), Some(&json!("0600000000017")));
    assert_eq!(label.get("label"), Some(&json!("Big Label Records")));
    assert_eq!(label.get("scope"), Some(&json!("public")));

    let loc = plugin.rpc("locate", None, &json!({ "native": "t.104" }))?;
    let err = loc.err().ok_or("SNIP locate must fail")?;
    assert_eq!(err.get("code"), Some(&json!("unavailable.preview_only")));
    Ok(())
}

#[test]
fn private_playlists_stay_account_scoped() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    let acct = demo_account();
    let got = plugin
        .rpc(
            "fetch",
            Some(&acct),
            &json!({ "refs": ["pl.502", "pl.501"] }),
        )?
        .map_err(|e| format!("fetch: {e}"))?;
    let scopes: Vec<Value> = items(&got)
        .iter()
        .filter_map(|i| i.get("scope").cloned())
        .collect();
    assert_eq!(scopes, [json!("account"), json!("public")]);
    let inside = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.502" }),
        )?
        .map_err(|e| format!("items: {e}"))?;
    assert!(
        items(&inside)
            .iter()
            .all(|t| t.get("scope") == Some(&json!("account")))
    );

    let stale = AccountContext {
        credential: "revoked-token".to_owned(),
        ..demo_account()
    };
    let err = plugin
        .rpc("fetch", Some(&stale), &json!({ "refs": ["pl.502"] }))?
        .err()
        .ok_or("expected 401")?;
    assert_eq!(err.get("status").and_then(Value::as_u64), Some(401));
    Ok(())
}

#[test]
fn likes_follow_next_href_cursors() -> Result<(), String> {
    let server = MockScServer::start()?;
    let acct = demo_account();
    let page = |plugin: &mut crate::ipc::PluginHarness, offset: u64, limit: u64| {
        plugin
            .rpc(
                "collection_items",
                Some(&acct),
                &json!({ "native": "pl.likes", "offset": offset, "limit": limit }),
            )?
            .map_err(|e| format!("likes: {e}"))
    };
    let mut plugin = spawn_for(&server)?;
    let p1 = page(&mut plugin, 0, 2)?;
    assert_eq!(natives(&p1), ["t.201", "t.202"]);
    assert_eq!(p1.get("has_more"), Some(&json!(true)));
    let p2 = page(&mut plugin, 2, 2)?;
    assert_eq!(natives(&p2), ["t.203", "t.204"]);
    let p3 = page(&mut plugin, 4, 10)?;
    assert_eq!(natives(&p3), ["t.205"]);
    assert_eq!(p3.get("has_more"), Some(&json!(false)));
    assert!(
        items(&p3)
            .iter()
            .all(|t| t.get("scope") == Some(&json!("account")))
    );

    let mut cold = spawn_for(&server)?;
    assert_eq!(natives(&page(&mut cold, 3, 2)?), ["t.204", "t.205"]);
    Ok(())
}

#[test]
fn limit_200_playlists_pages_include_likes_without_off_by_one() -> Result<(), String> {
    let server = MockScServer::start()?;
    server
        .stats
        .large_library
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let mut p = spawn_for(&server)?;
    let acct = demo_account();

    let mut seen = Vec::new();
    let mut offset = 0_u64;
    let mut pages = 0_u32;
    loop {
        let resp = p
            .rpc(
                "collections",
                Some(&acct),
                &json!({ "collection_kind": "playlists", "limit": 200, "offset": offset }),
            )?
            .map_err(|e| format!("collections: {e}"))?;
        let batch = natives(&resp);
        let more = resp
            .get("has_more")
            .and_then(Value::as_bool)
            .ok_or("missing has_more")?;
        seen.extend(batch.iter().cloned());
        offset += batch.len() as u64;
        pages += 1;
        if !more {
            break;
        }
        assert!(pages < 10, "pagination did not terminate");
    }
    assert_eq!(pages, 3);
    let mut expected = vec!["pl.likes".to_owned()];
    expected.extend((0..450_usize).map(|i| format!("pl.{}", 1000 + i)));
    assert_eq!(seen, expected);
    Ok(())
}

#[test]
fn one_item_pages_reach_the_playlists_after_likes() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let resp = p
        .rpc(
            "collections",
            Some(&demo_account()),
            &json!({ "collection_kind": "playlists", "limit": 1, "offset": 0 }),
        )?
        .map_err(|e| format!("collections: {e}"))?;
    assert_eq!(natives(&resp), ["pl.likes"]);
    assert_eq!(resp.get("has_more"), Some(&json!(true)));
    Ok(())
}
