//! Regressions from the `#32` live audit: `album_ref`, track positions,
//! private playlist scope, search paging over `perPage`, honest 401.

use crate::mock_server::MockYmServer;
use crate::{account, err_code, natives, ok, spawn_with};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

fn item<'a>(v: &'a Value, native: &str) -> Option<&'a Value> {
    v.get("items")?
        .as_array()?
        .iter()
        .find(|i| i.get("native").and_then(Value::as_str) == Some(native))
}

#[test]
fn album_ref_positions_and_private_scope() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, None)?;
    let search = plugin
        .rpc("search", None, &json!({ "query": "ambient" }))
        .and_then(ok)?;
    let t = item(&search, "t.102").ok_or("no t.102")?;
    assert_eq!(t.get("album_ref"), Some(&json!("yandex~al.55")));
    assert!(t.get("album_id").is_none());
    assert_eq!(t.get("track_number"), Some(&json!(2)));
    assert_eq!(t.get("disc_number"), Some(&json!(1)));
    assert_eq!(t.get("scope"), Some(&json!("public")));

    let acct = account();
    let fetched = plugin
        .rpc(
            "fetch",
            Some(&acct),
            &json!({ "refs": ["pl.42.1003", "al.55"] }),
        )
        .and_then(ok)?;
    assert_eq!(
        item(&fetched, "pl.42.1003").and_then(|p| p.get("scope")),
        Some(&json!("account"))
    );
    let items = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.42.1003" }),
        )
        .and_then(ok)?;
    let scopes: Vec<&Value> = items
        .get("items")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(|i| i.get("scope")).collect());
    assert!(!scopes.is_empty() && scopes.iter().all(|s| *s == "account"));

    let album = plugin
        .rpc("collection_items", None, &json!({ "native": "al.55" }))
        .and_then(ok)?;
    assert_eq!(
        item(&album, "t.106").and_then(|t| t.get("album_ref")),
        Some(&json!("yandex~al.55"))
    );
    Ok(())
}

#[test]
fn search_pages_follow_yandex_per_page() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, None)?;
    let mut seen = Vec::new();
    for offset in [0_u64, 3] {
        let page = plugin
            .rpc(
                "search",
                None,
                &json!({ "query": "paged", "type": "track", "offset": offset, "limit": 3 }),
            )
            .and_then(ok)?;
        assert_eq!(page.get("total"), Some(&json!(5)));
        assert_eq!(page.get("has_more"), Some(&json!(offset == 0)));
        seen.extend(natives(&page));
    }
    assert_eq!(seen, ["t.101", "t.102", "t.103", "t.104", "t.105"]);
    assert_eq!(server.stats.search_pages.load(Ordering::Relaxed), 4);
    Ok(())
}

#[test]
fn expired_token_in_fetch_is_an_honest_401() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut plugin = spawn_with(&server, None)?;
    let stale = AccountContext {
        credential: "expired-token".to_owned(),
        ..account()
    };
    let res = plugin.rpc("fetch", Some(&stale), &json!({ "refs": ["al.55"] }))?;
    let err = res.clone().err().ok_or("expected 401")?;
    assert_eq!(err.get("status").and_then(Value::as_u64), Some(401));
    assert!(err_code(res).is_some());
    Ok(())
}
