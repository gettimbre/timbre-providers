//! Typed collections, collection items and `library.write` requests.

use crate::fixtures::{PL_MINE, PL_PUBLIC};
use crate::mock_server::MockTidal;
use crate::{account, at, code, natives, ok, spawn};
use serde_json::json;

#[test]
fn typed_collections_are_account_scoped_and_liked() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let liked = ok(p.rpc(
        "collections",
        Some(&a),
        &json!({ "collection_kind": "liked_tracks", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&liked), vec!["t.2001", "t.2003"]);
    assert_eq!(at(&liked, "/items/0/scope"), "account");
    assert_eq!(at(&liked, "/items/0/provider_liked"), true);
    assert_eq!(at(&liked, "/total"), 2);
    let albums = ok(p.rpc(
        "collections",
        Some(&a),
        &json!({ "collection_kind": "saved_albums" }),
    )?)?;
    assert_eq!(natives(&albums), vec!["al.3001"]);
    let artists = ok(p.rpc(
        "collections",
        Some(&a),
        &json!({ "collection_kind": "followed_artists" }),
    )?)?;
    assert_eq!(natives(&artists), vec!["ar.4001"]);
    let lists = ok(p.rpc("collections", Some(&a), &json!({ "limit": 5, "offset": 0 }))?)?;
    assert_eq!(
        natives(&lists),
        vec![
            "pl.favorites".to_owned(),
            format!("pl.{PL_MINE}"),
            format!("pl.{PL_PUBLIC}")
        ]
    );
    assert_eq!(at(&lists, "/total"), 3);
    assert_eq!(at(&lists, "/items/1/scope"), "account");
    let bad = p.rpc(
        "collections",
        Some(&a),
        &json!({ "collection_kind": "podcasts" }),
    )?;
    assert_eq!(code(bad).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn collection_items_for_playlists_albums_and_favorites() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let public = ok(p.rpc(
        "collection_items",
        Some(&a),
        &json!({ "native": format!("pl.{PL_PUBLIC}") }),
    )?)?;
    assert_eq!(natives(&public), vec!["t.2001", "t.2002"]);
    assert_eq!(at(&public, "/items/0/scope"), "public");
    let mine = ok(p.rpc(
        "collection_items",
        Some(&a),
        &json!({ "native": format!("pl.{PL_MINE}"), "limit": 2 }),
    )?)?;
    assert_eq!(natives(&mine), vec!["t.2002", "t.2007"]);
    assert_eq!(at(&mine, "/items/0/scope"), "account");
    assert_eq!(at(&mine, "/has_more"), true);
    let album = ok(p.rpc(
        "collection_items",
        Some(&a),
        &json!({ "native": "al.3001", "offset": 1 }),
    )?)?;
    assert_eq!(natives(&album), vec!["t.2002", "t.2003"]);
    let fav = ok(p.rpc(
        "collection_items",
        Some(&a),
        &json!({ "native": "pl.favorites" }),
    )?)?;
    assert_eq!(natives(&fav), vec!["t.2001", "t.2003"]);
    Ok(())
}

#[test]
fn library_writes_hit_favorites_and_etag_guarded_playlists() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let calls = [
        json!({ "action": "like", "target": { "native": "t.2002" } }),
        json!({ "action": "unlike", "target": { "native": "al.3001" } }),
        json!({ "action": "like", "target": { "native": format!("pl.{PL_PUBLIC}") } }),
        json!({ "action": "playlist_add", "playlist": { "native": format!("pl.{PL_MINE}") },
                "tracks": [{ "native": "t.2003" }, { "native": "t.2004" }] }),
        json!({ "action": "playlist_remove", "playlist": { "native": format!("pl.{PL_MINE}") },
                "tracks": [{ "native": "t.2001" }, { "native": "t.2002" }] }),
        json!({ "action": "playlist_add", "playlist": { "native": "pl.favorites" },
                "tracks": [{ "native": "t.2007" }] }),
    ];
    for c in &calls {
        assert_eq!(ok(p.rpc("library.write", Some(&a), c)?)?, json!({}), "{c}");
    }
    let w = server.writes();
    let row = |i: usize| w.get(i).cloned().unwrap_or_default();
    let (m, path, form, tag) = row(0);
    assert_eq!(
        (m.as_str(), path.as_str()),
        ("POST", "/users/77/favorites/tracks")
    );
    assert_eq!(form.get("trackIds").map(String::as_str), Some("2002"));
    assert_eq!(tag, None);
    assert_eq!(
        (row(1).0.as_str(), row(1).1.as_str()),
        ("DELETE", "/users/77/favorites/albums/3001")
    );
    assert_eq!(row(2).2.get("uuids").map(String::as_str), Some(PL_PUBLIC));
    let (m, path, form, tag) = row(3);
    assert_eq!(
        (m.as_str(), path),
        ("POST", format!("/playlists/{PL_MINE}/items"))
    );
    assert_eq!(form.get("trackIds").map(String::as_str), Some("2003,2004"));
    assert_eq!(form.get("onDupes").map(String::as_str), Some("SKIP"));
    assert_eq!(tag.as_deref(), Some("\"etag-bbbbbbbb\""));
    let (m, path, _, tag) = row(4);
    assert_eq!(
        (m.as_str(), path),
        ("DELETE", format!("/playlists/{PL_MINE}/items/0,2"))
    );
    assert_eq!(tag.as_deref(), Some("\"etag-bbbbbbbb\""));
    assert_eq!(row(5).1, "/users/77/favorites/tracks");
    assert_eq!(w.len(), 6);

    let foreign = p.rpc(
        "library.write",
        Some(&a),
        &json!({ "action": "playlist_add", "playlist": { "native": format!("pl.{PL_PUBLIC}") }, "tracks": [{ "native": "t.2001" }] }),
    )?;
    assert_eq!(code(foreign).as_deref(), Some("auth.forbidden"));
    let missing = p.rpc(
        "library.write",
        Some(&a),
        &json!({ "action": "playlist_remove", "playlist": { "native": format!("pl.{PL_MINE}") }, "tracks": [{ "native": "t.2005" }] }),
    )?;
    assert_eq!(code(missing).as_deref(), Some("not_found"));
    Ok(())
}

#[test]
fn limit_200_pages_complete_library_without_gaps_or_repeats() -> Result<(), String> {
    let server = MockTidal::start()?;
    server
        .stats
        .large_library
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let mut p = spawn(&server, "http", &[])?;
    let a = account();

    let mut seen = Vec::new();
    let mut offset = 0_u64;
    let mut pages = 0_u32;
    loop {
        let resp = ok(p.rpc(
            "collections",
            Some(&a),
            &json!({ "collection_kind": "liked_tracks", "limit": 200, "offset": offset }),
        )?)?;
        let batch = natives(&resp);
        let more = resp
            .get("has_more")
            .and_then(serde_json::Value::as_bool)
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
    let expected: Vec<String> = (0..450_u64).map(|i| format!("t.{}", 10_000 + i)).collect();
    assert_eq!(seen, expected);
    Ok(())
}
