//! Typed collections, `collection_items` and `library.write` request bodies.

use crate::fixtures::{ALBUM, GOOD_TOKEN};
use crate::mock_server::MockQobuz;
use crate::{account, at, code, item, natives, ok, spawn};
use serde_json::json;

#[test]
fn typed_collections_are_account_scoped_and_liked() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let acct = account(GOOD_TOKEN);
    let anon = p.rpc(
        "collections",
        None,
        &json!({ "collection_kind": "liked_tracks" }),
    )?;
    assert_eq!(code(anon).as_deref(), Some("auth.required"));

    let liked = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 2 }),
    )?)?;
    assert_eq!(natives(&liked), vec!["t.1001", "t.1002"]);
    assert_eq!(at(&liked, "/total"), 3);
    assert_eq!(at(&liked, "/has_more"), true);
    let t = item(&liked, "t.1001").ok_or("t.1001")?;
    assert_eq!(at(t, "/scope"), "account");
    assert_eq!(at(t, "/provider_liked"), true);

    let albums = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "saved_albums" }),
    )?)?;
    assert_eq!(natives(&albums), vec![format!("al.{ALBUM}")]);
    let artists = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "followed_artists" }),
    )?)?;
    assert_eq!(natives(&artists), vec!["ar.100", "ar.101"]);
    let lists = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "playlists" }),
    )?)?;
    assert_eq!(natives(&lists), vec!["pl.favorites", "pl.501", "pl.500"]);
    assert_eq!(at(&lists, "/total"), 3);
    assert!(
        at(&lists, "/items")
            .as_array()
            .is_some_and(|a| a.iter().all(|i| at(i, "/scope") == "account"))
    );
    let bad = p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "podcasts" }),
    )?;
    assert_eq!(code(bad).as_deref(), Some("invalid_request"));
    let expired = p.rpc(
        "collections",
        Some(&account("stale")),
        &json!({ "collection_kind": "saved_albums" }),
    )?;
    assert_eq!(code(expired).as_deref(), Some("auth.unauthorized"));
    Ok(())
}

#[test]
fn collection_items_pages_playlists_albums_and_favorites() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let acct = account(GOOD_TOKEN);
    let public = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": "pl.500", "limit": 2 }),
    )?)?;
    assert_eq!(natives(&public), vec!["t.1001", "t.1002"]);
    assert_eq!(at(&public, "/has_more"), true);
    assert_eq!(at(&public, "/items/0/scope"), "public");
    let private = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.501", "offset": 3 }),
    )?)?;
    assert_eq!(natives(&private), vec!["t.1003", "t.1004"]);
    assert_eq!(at(&private, "/items/0/scope"), "account");
    let album = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": format!("al.{ALBUM}"), "offset": 1 }),
    )?)?;
    assert_eq!(natives(&album), vec!["t.1002", "t.1003"]);
    let favs = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.favorites" }),
    )?)?;
    assert_eq!(natives(&favs).len(), 3);
    Ok(())
}

#[test]
fn library_write_sends_qobuz_form_bodies() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let acct = account(GOOD_TOKEN);
    let calls = [
        json!({ "action": "like", "target": { "id": "qobuz~t.1001", "native": "t.1001", "kind": "track" } }),
        json!({ "action": "unlike", "target": { "native": format!("al.{ALBUM}"), "kind": "album" } }),
        json!({ "action": "like", "target": { "native": "ar.100", "kind": "artist" } }),
        json!({ "action": "playlist_add", "playlist": { "native": "pl.501" }, "tracks": [{ "native": "t.1001" }, { "native": "t.1002" }] }),
        json!({ "action": "playlist_remove", "playlist": { "native": "pl.501" }, "tracks": [{ "native": "t.1003" }] }),
    ];
    for c in &calls {
        assert_eq!(ok(p.rpc("library.write", Some(&acct), c)?)?, json!({}));
    }
    let w = server.writes();
    let got: Vec<(&str, Vec<(&str, &str)>)> = w
        .iter()
        .map(|(ep, args)| {
            let mut kv: Vec<(&str, &str)> =
                args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            kv.sort_unstable();
            (ep.as_str(), kv)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("favorite/create", vec![("track_ids", "1001")]),
            ("favorite/delete", vec![("album_ids", ALBUM)]),
            ("favorite/create", vec![("artist_ids", "100")]),
            (
                "playlist/addTracks",
                vec![
                    ("no_duplicate", "true"),
                    ("playlist_id", "501"),
                    ("track_ids", "1001,1002")
                ]
            ),
            (
                "playlist/deleteTracks",
                vec![("playlist_id", "501"), ("playlist_track_ids", "9000,9003")]
            ),
        ]
    );
    let anon = p.rpc("library.write", None, calls.first().ok_or("calls")?)?;
    assert_eq!(code(anon).as_deref(), Some("auth.required"));
    let missing = p.rpc("library.write", Some(&acct), &json!({ "action": "playlist_remove", "playlist": { "native": "pl.501" }, "tracks": [{ "native": "t.1006" }] }))?;
    assert_eq!(code(missing).as_deref(), Some("not_found"));
    let bad = p.rpc(
        "library.write",
        Some(&acct),
        &json!({ "action": "shuffle" }),
    )?;
    assert_eq!(code(bad).as_deref(), Some("invalid_request"));
    Ok(())
}
