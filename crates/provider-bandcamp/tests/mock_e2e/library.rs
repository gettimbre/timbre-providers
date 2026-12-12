//! Account side: `identity` cookie linking, typed collections over the
//! token-paged fan API, purchase flags and the no-download-link guarantee.

use crate::fixtures::{GOOD_COOKIE, LEAK};
use crate::mock_server::MockBandcamp;
use crate::{account, at, code, item, natives, ok, spawn, status};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

fn no_links(v: &Value) {
    let s = v.to_string();
    assert!(
        !s.contains(LEAK) && !s.contains("/download"),
        "download link leaked: {s}"
    );
}

#[test]
fn cookie_link_resolves_the_fan() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let begin = ok(p.rpc("account.begin_link", None, &json!({}))?)?;
    assert_eq!(at(&begin, "/kind"), "token_prompt");
    let bad = p.rpc("account.complete_link", None, &json!({ "secret": "stale" }))?;
    assert_eq!(code(&bad).as_deref(), Some("auth.unauthorized"));
    assert_eq!(status(&bad), Some(401));
    let blank = p.rpc("account.complete_link", None, &json!({ "secret": "a b" }))?;
    assert_eq!(code(&blank).as_deref(), Some("invalid_request"));
    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "browser_session", "secret": format!("identity={GOOD_COOKIE}") }),
    )?)?;
    assert_eq!(at(&done, "/account_id"), "bandcamp-4242");
    assert_eq!(at(&done, "/display"), "nightlistener");
    assert_eq!(at(&done, "/credential"), GOOD_COOKIE);
    Ok(())
}

#[test]
fn collections_need_a_valid_cookie() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let anon = p.rpc(
        "collections",
        None,
        &json!({ "collection_kind": "liked_tracks" }),
    )?;
    assert_eq!(code(&anon).as_deref(), Some("auth.required"));
    assert_eq!(status(&anon), Some(401));
    let stale = p.rpc(
        "collections",
        Some(&account("stale")),
        &json!({ "collection_kind": "saved_albums" }),
    )?;
    assert_eq!(code(&stale).as_deref(), Some("auth.unauthorized"));
    assert_eq!(status(&stale), Some(401));
    let wish = p.rpc(
        "collection_items",
        None,
        &json!({ "native": "pl.wishlist" }),
    )?;
    assert_eq!(status(&wish), Some(401));
    let unknown = p.rpc(
        "collections",
        Some(&account(GOOD_COOKIE)),
        &json!({ "collection_kind": "podcasts" }),
    )?;
    assert_eq!(code(&unknown).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn typed_collections_page_purchases_with_flags_only() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let acct = account(GOOD_COOKIE);
    let lists = ok(p.rpc("collections", Some(&acct), &json!({}))?)?;
    assert_eq!(natives(&lists), vec!["pl.collection", "pl.wishlist"]);
    assert_eq!(at(&lists, "/items/0/scope"), "account");

    let first = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 2, "offset": 0 }),
    )?)?;
    assert_eq!(
        natives(&first),
        vec!["t.nightglass.dawn", "t.nightglass.late"]
    );
    assert_eq!(at(&first, "/has_more"), true);
    let calls = server.stats.fan_calls.load(Ordering::Relaxed);
    let second = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 2, "offset": 2 }),
    )?)?;
    assert_eq!(natives(&second), vec!["t.nightglass.noon"]);
    assert_eq!(at(&second, "/has_more"), false);
    assert_eq!(
        server.stats.fan_calls.load(Ordering::Relaxed),
        calls + 1,
        "cursor cache resumes"
    );
    let cold = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 1, "offset": 1 }),
    )?)?;
    assert_eq!(natives(&cold), vec!["t.nightglass.late"]);

    let dawn = item(&first, "t.nightglass.dawn")
        .cloned()
        .unwrap_or_default();
    assert_eq!(at(&dawn, "/scope"), "account");
    assert_eq!(at(&dawn, "/ext/purchased"), true);
    assert_eq!(at(&dawn, "/ext/archivable"), true);
    assert_eq!(at(&dawn, "/ext/purchase_format"), "digital");
    assert!(
        at(&dawn, "/ext/download_formats")
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == "flac"))
    );
    no_links(&first);

    let albums = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "saved_albums" }),
    )?)?;
    assert_eq!(
        natives(&albums),
        vec!["al.nightglass.first-light", "al.nightglass.late-hours"]
    );
    let pkg = item(&albums, "al.nightglass.late-hours")
        .cloned()
        .unwrap_or_default();
    assert_eq!(at(&pkg, "/ext/archivable"), false);
    assert_eq!(at(&pkg, "/ext/purchase_format"), "package");
    assert!(pkg.pointer("/ext/download_formats").is_none());
    no_links(&albums);

    let all = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "collection": "pl.collection", "native": "pl.collection", "limit": 10 }),
    )?)?;
    assert_eq!(natives(&all).len(), 5);
    no_links(&all);
    let wish = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.wishlist" }),
    )?)?;
    assert_eq!(natives(&wish), vec!["al.nightglass.late-hours"]);
    assert_eq!(at(&wish, "/items/0/provider_liked"), true);
    assert_eq!(at(&wish, "/items/0/ext/purchased"), false);
    let follows = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "followed_artists" }),
    )?)?;
    assert_eq!(natives(&follows), vec!["ar.nightglass"]);
    assert_eq!(at(&follows, "/items/0/scope"), "account");
    let tracks = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "al.nightglass.first-light", "limit": 2 }),
    )?)?;
    assert_eq!(
        natives(&tracks),
        vec!["t.nightglass.dawn", "t.nightglass.noon"]
    );
    assert_eq!(at(&tracks, "/has_more"), true);
    Ok(())
}
