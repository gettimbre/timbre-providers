//! Library collections, private scope, continuation paging and honest 401.

use crate::fixtures::{ALBUM, ARTIST, PL_PRIVATE, PL_PUBLIC, V_GEO, V_GONE, V_OK, V_PREM, V_TWO};
use crate::mock_server::MockYtm;
use crate::{GOOD_COOKIE, account, code, item, natives, ok, spawn};
use serde_json::{Value, json};

#[test]
fn collections_list_the_whole_library_as_private() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    assert_eq!(
        code(p.rpc("collections", None, &json!({}))?),
        Some("auth.required".into())
    );
    let acct = account(GOOD_COOKIE);
    let all = ok(p.rpc("collections", Some(&acct), &json!({ "limit": 50 }))?)?;
    let expected = [
        "pl.LM".to_owned(),
        format!("pl.{PL_PRIVATE}"),
        format!("pl.{PL_PUBLIC}"),
        format!("al.{ALBUM}"),
        format!("ar.{ARTIST}"),
    ];
    assert_eq!(natives(&all), expected);
    assert_eq!(all.get("total"), Some(&json!(5)));
    let scopes: Vec<&Value> = all
        .get("items")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(|i| i.get("scope")).collect());
    assert!(scopes.iter().all(|s| *s == "account"));
    let mid = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "offset": 3, "limit": 1 }),
    )?)?;
    assert_eq!(natives(&mid), [format!("al.{ALBUM}")]);
    assert_eq!(mid.get("has_more"), Some(&json!(true)));

    let stale = account("SAPISID=stale");
    let err = p
        .rpc("collections", Some(&stale), &json!({}))?
        .err()
        .ok_or("expected 401")?;
    assert_eq!(err.get("status").and_then(Value::as_u64), Some(401));
    assert!(!err.to_string().contains("stale"));
    Ok(())
}

#[test]
fn playlist_items_page_over_continuations_with_scope() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let acct = account(GOOD_COOKIE);
    let private = format!("pl.{PL_PRIVATE}");
    let mut seen = Vec::new();
    for offset in [0_u64, 2, 4] {
        let page = ok(p.rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": private, "offset": offset, "limit": 2 }),
        )?)?;
        assert_eq!(
            page.get("has_more"),
            Some(&json!(offset < 4)),
            "offset {offset}"
        );
        assert!(
            page.get("items")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().all(|t| t.get("scope") == Some(&json!("account"))))
        );
        seen.extend(natives(&page));
    }
    let expected: Vec<String> = [V_OK, V_TWO, V_GEO, V_PREM, V_GONE]
        .iter()
        .map(|v| format!("t.{v}"))
        .collect();
    assert_eq!(seen, expected);

    let cold = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": format!("pl.{PL_PUBLIC}"), "offset": 3, "limit": 5 }),
    )?)?;
    assert_eq!(
        natives(&cold),
        [format!("t.{V_PREM}"), format!("t.{V_GONE}")]
    );

    let fetched = ok(p.rpc(
        "fetch",
        Some(&acct),
        &json!({ "refs": [private, format!("pl.{PL_PUBLIC}"), "pl.LM"] }),
    )?)?;
    let scope = |n: &str| item(&fetched, n).and_then(|i| i.get("scope")).cloned();
    assert_eq!(scope(&format!("pl.{PL_PRIVATE}")), Some(json!("account")));
    assert_eq!(scope(&format!("pl.{PL_PUBLIC}")), Some(json!("public")));
    assert_eq!(scope("pl.LM"), Some(json!("account")));
    assert_eq!(
        item(&fetched, &format!("pl.{PL_PRIVATE}")).and_then(|i| i.get("privacy")),
        Some(&json!("PRIVATE"))
    );

    let liked = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.LM", "limit": 2 }),
    )?)?;
    assert_eq!(natives(&liked).len(), 2);
    assert_eq!(
        code(p.rpc("collection_items", None, &json!({ "native": "pl.LM" }))?),
        Some("auth.required".into())
    );
    Ok(())
}

#[test]
fn album_and_artist_pages_inject_context() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let al = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": format!("al.{ALBUM}") }),
    )?)?;
    assert_eq!(natives(&al).len(), 3);
    let two = item(&al, &format!("t.{V_TWO}")).ok_or("no track two")?;
    assert_eq!(
        two.get("album_ref"),
        Some(&json!(format!("ytm~al.{ALBUM}")))
    );
    assert_eq!(two.get("track_number"), Some(&json!(2)));
    assert_eq!(two.get("year"), Some(&json!(2024)));
    let ar = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": format!("ar.{ARTIST}") }),
    )?)?;
    assert_eq!(natives(&ar), [format!("al.{ALBUM}")]);
    Ok(())
}
