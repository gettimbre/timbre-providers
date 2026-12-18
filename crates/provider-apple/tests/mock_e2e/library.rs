//! Account linking, automatic storefront detection, public charts vs personal
//! Apple Music library collections, and `collection_items` tests.

use crate::fixtures::{BAD_USER_TOKEN, DEV_JWT_V1, GOOD_USER_TOKEN, LIB_PLAYLIST_ID, PLAYLIST_ID};
use crate::mock_server::MockApple;
use crate::{account, at, code, item, natives, ok, spawn, status};
use serde_json::json;
use std::sync::atomic::Ordering;

#[test]
fn public_charts_work_without_account_and_library_requires_auth() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    // Default `playlists` without an account serves public Apple Music Charts.
    let charts = ok(p.rpc("collections", None, &json!({ "limit": 10, "offset": 0 }))?)?;
    assert_eq!(natives(&charts), vec!["pl.charts", PLAYLIST_ID]);
    assert_eq!(at(&charts, "/items/0/scope"), "public");
    assert_eq!(at(&charts, "/items/1/scope"), "public");
    assert_eq!(
        at(&charts, "/items/1/art_url"),
        "https://is1-ssl.mzstatic.com/image/thumb/Features125/v4/ee/55/pl.png/1080x1080SC.DN02.jpg"
    );

    let top_songs = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": "pl.charts", "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&top_songs), vec!["t.1001", "t.1004"]);
    assert_eq!(at(&top_songs, "/items/0/isrc"), "USAM12400001");

    let cat_pl = ok(p.rpc(
        "collection_items",
        None,
        &json!({ "native": PLAYLIST_ID, "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&cat_pl), vec!["t.1001", "t.1004"]);

    for kind in ["liked_tracks", "saved_albums", "followed_artists"] {
        let err = p.rpc("collections", None, &json!({ "collection_kind": kind }))?;
        assert_eq!(code(&err).as_deref(), Some("auth.required"), "{kind}");
        assert_eq!(status(&err), Some(401), "{kind}");
    }
    Ok(())
}

#[test]
fn account_linking_accepts_token_and_cookie_header_and_detects_storefront() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), None)?;

    let begin = ok(p.rpc("account.begin_link", None, &json!({}))?)?;
    assert_eq!(at(&begin, "/kind"), "token_prompt");

    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": format!("Cookie: geo=KZ; media-user-token={GOOD_USER_TOKEN}; itp=1") }),
    )?)?;
    let acct_id = at(&done, "/account_id").as_str().unwrap_or("").to_owned();
    assert!(acct_id.starts_with("apple-kz-"), "{acct_id}");
    assert!(!acct_id.contains("AtzaSynthetic"));
    assert_eq!(at(&done, "/display"), "Apple Music (Kazakhstan)");
    assert_eq!(at(&done, "/credential"), GOOD_USER_TOKEN);

    // WebView2 / manual paste variants (raw, header, JSON object, JSON cookie array, percent-encoded).
    let encoded_token = GOOD_USER_TOKEN.replace('=', "%3D");
    let link_variants = [
        json!({ "secret": GOOD_USER_TOKEN }),
        json!({ "secret": encoded_token }),
        json!({ "secret": format!("Media-User-Token: {GOOD_USER_TOKEN}") }),
        json!({ "secret": format!(r#"{{"media-user-token":"{GOOD_USER_TOKEN}"}}"#) }),
        json!({
            "secret": {
                "cookies": [
                    { "Name": "geo", "Value": "KZ" },
                    { "Name": "media-user-token", "Value": encoded_token }
                ]
            }
        }),
    ];
    for variant in link_variants {
        let linked = ok(p.rpc("account.complete_link", None, &variant)?)?;
        assert_eq!(at(&linked, "/credential"), GOOD_USER_TOKEN, "{variant}");
        assert_eq!(at(&linked, "/account_id"), acct_id, "{variant}");
    }

    // Stored credentials in Cookie/JSON form are also normalized on every request.
    let cookie_acct = account(&format!(
        "Cookie: media-user-token={GOOD_USER_TOKEN}; geo=KZ"
    ));
    let lib_songs = ok(p.rpc(
        "collections",
        Some(&cookie_acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&lib_songs), vec!["t.1001", "lt.i.uploaded9"]);

    let rejected = p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": BAD_USER_TOKEN }),
    )?;
    assert_eq!(code(&rejected).as_deref(), Some("auth.unauthorized"));
    assert_eq!(status(&rejected), Some(401));

    // When TIMBRE_APPLE_STOREFRONT is unset, linked requests auto-detect `kz`
    // via /v1/me/storefront and cache it per account.
    let acct = account(GOOD_USER_TOKEN);
    let r1 = ok(p.rpc(
        "search",
        Some(&acct),
        &json!({ "query": "dawn", "kinds": ["track"] }),
    )?)?;
    let r2 = ok(p.rpc(
        "search",
        Some(&acct),
        &json!({ "query": "dawn", "kinds": ["track"] }),
    )?)?;
    assert_eq!(at(&r1, "/items/0/ext/storefront"), "kz");
    assert_eq!(at(&r2, "/items/0/ext/storefront"), "kz");
    // 6 hits during complete_link + 1 hit for cache fill (cookie_acct normalized
    // to the same token and populated the storefront cache shared with acct).
    assert_eq!(server.stats.storefront_hits.load(Ordering::Relaxed), 7);
    Ok(())
}

#[test]
fn a_failed_storefront_lookup_does_not_pin_the_account_to_us() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), None)?;
    let acct = account(GOOD_USER_TOKEN);
    let mut search = || {
        let query = json!({ "query": "dawn", "kinds": ["track"] });
        let found = ok(p.rpc("search", Some(&acct), &query)?)?;
        Ok::<_, String>(at(&found, "/items/0/ext/storefront").clone())
    };
    server.stats.storefront_down.store(true, Ordering::Relaxed);
    assert_eq!(search()?, "us");
    server.stats.storefront_down.store(false, Ordering::Relaxed);
    assert_eq!(search()?, "kz");
    Ok(())
}

#[test]
fn linked_library_lists_playlists_songs_albums_artists_and_collection_items() -> Result<(), String>
{
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), None)?;
    let acct = account(GOOD_USER_TOKEN);

    let playlists = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "playlists", "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(
        natives(&playlists),
        vec!["pl.favorites".to_owned(), format!("lpl.{LIB_PLAYLIST_ID}")]
    );
    assert_eq!(at(&playlists, "/items/0/scope"), "account");
    assert_eq!(at(&playlists, "/items/1/scope"), "account");

    // Exact pagination with limit=1 around virtual pl.favorites entry
    let p0 = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "playlists", "limit": 1, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&p0), vec!["pl.favorites"]);
    assert_eq!(at(&p0, "/has_more"), true);

    let p1 = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "playlists", "limit": 1, "offset": 1 }),
    )?)?;
    assert_eq!(natives(&p1), vec![format!("lpl.{LIB_PLAYLIST_ID}")]);
    assert_eq!(at(&p1, "/has_more"), false);

    let liked = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "liked_tracks", "limit": 10, "offset": 0 }),
    )?)?;
    // i.lib1 promoted to catalog t.1001 with ISRC; uploaded track kept as lt.i.uploaded9
    assert_eq!(natives(&liked), vec!["t.1001", "lt.i.uploaded9"]);
    assert_eq!(
        at(
            &item(&liked, "t.1001").cloned().unwrap_or_default(),
            "/isrc"
        ),
        "USAM12400001"
    );
    assert_eq!(at(&liked, "/items/0/provider_liked"), true);
    assert_eq!(at(&liked, "/items/0/scope"), "account");

    let albums = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "saved_albums", "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&albums), vec!["al.5001"]);
    assert_eq!(at(&albums, "/items/0/provider_liked"), true);

    let artists = ok(p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "followed_artists", "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&artists), vec!["ar.201"]);
    assert_eq!(at(&artists, "/items/0/provider_liked"), true);

    let pl_items = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": format!("lpl.{LIB_PLAYLIST_ID}"), "limit": 10, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&pl_items), vec!["t.1001", "lt.i.uploaded9"]);

    let lib_alb = ok(p.rpc("album", Some(&acct), &json!({ "native": "lal.l.libal1" }))?)?;
    assert_eq!(at(&lib_alb, "/album/native"), "al.5001");
    assert_eq!(at(&lib_alb, "/tracks/0/native"), "t.1001");
    assert_eq!(at(&lib_alb, "/tracks/0/artists/0/id"), "apple~ar.201");
    assert_eq!(at(&lib_alb, "/tracks/1/native"), "lt.i.uploaded9");
    assert_eq!(
        server
            .stats
            .bloated_library_includes
            .load(Ordering::Relaxed),
        0,
        "library endpoints must use include[songs]/include[albums] instead of top-level artists/albums"
    );
    Ok(())
}

#[test]
fn limit_200_pages_complete_library_without_gaps_or_repeats() -> Result<(), String> {
    let server = MockApple::start()?;
    server.stats.large_library.store(true, Ordering::Relaxed);
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;
    let acct = account(GOOD_USER_TOKEN);

    let mut seen = Vec::new();
    let mut offset = 0_u64;
    let mut pages = 0_u32;
    loop {
        let resp = ok(p.rpc(
            "collections",
            Some(&acct),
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
    let expected: Vec<String> = (0..450_usize).map(|i| format!("lt.i.song{i}")).collect();
    assert_eq!(seen, expected);
    Ok(())
}
