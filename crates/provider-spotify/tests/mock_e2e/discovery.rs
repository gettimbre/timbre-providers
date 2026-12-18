//! Metadata v2 keys, `album` / `artist` pages, typed `collections` and
//! `library.write` against the mock.

use crate::fixtures::{AL, AL_LONG, AR, AR2, PL_PRIVATE, PL_PUBLIC, T_GEO, T_OK, T_TWO};
use crate::mock_routes::READONLY_TOKEN;
use crate::mock_server::MockSpotify;
use crate::{account, code, item, live, natives, ok, s, spawn};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

fn arr(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

#[test]
fn items_carry_rich_metadata() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let found = ok(p.rpc("search", Some(&acct), &json!({ "query": "ambient" }))?)?;
    let t = item(&found, &format!("t.{T_OK}"));
    assert_eq!(s(t, "release_date"), Some("2024-05-17"));
    assert_eq!(
        s(t, "permalink_url"),
        Some(format!("https://open.spotify.com/track/{T_OK}").as_str())
    );
    let roles: Vec<String> = arr(t.and_then(|t| t.get("artists")))
        .iter()
        .filter_map(|a| s(Some(a), "role").map(str::to_owned))
        .collect();
    assert_eq!(roles, ["main", "featured"]);
    let formats = arr(t.and_then(|t| t.get("formats")));
    assert_eq!(formats.len(), 3);
    assert_eq!(
        formats.first().and_then(|f| f.get("bitrate_kbps")),
        Some(&json!(320))
    );
    assert_eq!(
        formats.first().and_then(|f| f.get("lossless")),
        Some(&json!(false))
    );
    assert!(t.is_some_and(|t| t.get("preview").is_none()));

    let al = item(&found, &format!("al.{AL}"));
    assert_eq!(s(al, "album_type"), Some("album"));
    assert_eq!(s(al, "upc"), Some("000000000017"));
    assert_eq!(al.and_then(|a| a.get("track_count")), Some(&json!(3)));
    assert_eq!(arr(al.and_then(|a| a.get("genres"))), [json!("ambient")]);
    assert_eq!(s(al, "scope"), Some("public"));
    let ar = item(&found, &format!("ar.{AR}"));
    assert_eq!(s(ar, "scope"), Some("public"));
    assert_eq!(arr(ar.and_then(|a| a.get("genres"))).len(), 2);
    let pl = item(&found, &format!("pl.{PL_PUBLIC}"));
    assert_eq!(s(pl, "description"), Some("synthetic"));

    let only = ok(p.rpc(
        "search",
        Some(&acct),
        &json!({ "query": "ambient", "kinds": ["album", "artist"] }),
    )?)?;
    assert_eq!(natives(&only), [format!("al.{AL}"), format!("ar.{AR}")]);
    let legacy = ok(p.rpc(
        "search",
        Some(&acct),
        &json!({ "query": "ambient", "type": "playlist" }),
    )?)?;
    assert_eq!(natives(&legacy), [format!("pl.{PL_PUBLIC}")]);
    Ok(())
}

#[test]
fn album_and_artist_pages() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let page = ok(p.rpc(
        "album",
        Some(&acct),
        &json!({ "native": format!("al.{AL_LONG}") }),
    )?)?;
    let head = page.get("album");
    assert_eq!(s(head, "release_date"), Some("1999"));
    assert_eq!(s(head, "label"), Some("Synthetic Records"));
    assert_eq!(s(head, "album_type"), Some("single"));
    let tracks = arr(page.get("tracks"));
    assert_eq!(tracks.len(), 3, "embedded page plus one paged request");
    let last = tracks.last();
    assert_eq!(s(last, "native"), Some(format!("t.{T_GEO}").as_str()));
    assert_eq!(
        s(last, "album_ref"),
        Some(format!("spotify~al.{AL_LONG}").as_str())
    );
    assert_eq!(last.and_then(|t| t.get("disc_number")), Some(&json!(1)));
    assert_eq!(s(last, "scope"), Some("public"));

    let artist = ok(p.rpc(
        "artist",
        Some(&acct),
        &json!({ "id": format!("spotify~ar.{AR}") }),
    )?)?;
    assert_eq!(
        s(artist.get("artist"), "native"),
        Some(format!("ar.{AR}").as_str())
    );
    assert_eq!(arr(artist.get("top_tracks")).len(), 2);
    assert_eq!(arr(artist.get("albums")).len(), 1);
    assert!(
        arr(artist.get("similar")).is_empty(),
        "related-artists 404 is empty"
    );
    let other = ok(p.rpc(
        "artist",
        Some(&acct),
        &json!({ "native": format!("ar.{AR2}") }),
    )?)?;
    assert!(
        arr(other.get("top_tracks")).is_empty(),
        "top-tracks 403 is empty"
    );
    assert_eq!(arr(other.get("similar")).len(), 1);

    let wrong = p.rpc(
        "album",
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}") }),
    )?;
    assert_eq!(code(wrong), Some("invalid_request".into()));
    let expired = account("at-dead", "rt-dead", 4_102_444_800_000, 1);
    let r = p.rpc(
        "album",
        Some(&expired),
        &json!({ "native": format!("al.{AL}") }),
    )?;
    let e = r.err().ok_or("expected 401")?;
    assert_eq!(e.get("status").and_then(Value::as_u64), Some(401));
    Ok(())
}

#[test]
fn typed_collections_page_each_kind() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let mut kind = |k: &str, offset: u64, limit: u64| {
        p.rpc(
            "collections",
            Some(&acct),
            &json!({ "collection_kind": k, "offset": offset, "limit": limit }),
        )
        .and_then(ok)
    };
    let pls = kind("playlists", 0, 2)?;
    assert_eq!(
        natives(&pls),
        ["pl.liked".to_owned(), format!("pl.{PL_PRIVATE}")]
    );
    assert_eq!(pls.get("total"), Some(&json!(4)));
    assert_eq!(pls.get("has_more"), Some(&json!(true)));
    let liked = kind("liked_tracks", 1, 1)?;
    assert_eq!(natives(&liked), [format!("t.{T_TWO}")]);
    assert_eq!(liked.get("has_more"), Some(&json!(true)));
    let t = item(&liked, &format!("t.{T_TWO}"));
    assert_eq!(s(t, "scope"), Some("account"));
    assert_eq!(t.and_then(|t| t.get("provider_liked")), Some(&json!(true)));
    let albums = kind("saved_albums", 0, 10)?;
    assert_eq!(natives(&albums), [format!("al.{AL}")]);
    assert_eq!(albums.get("has_more"), Some(&json!(false)));

    let first = kind("followed_artists", 0, 1)?;
    assert_eq!(natives(&first), [format!("ar.{AR}")]);
    let calls = server.stats.following_calls.load(Ordering::Relaxed);
    let second = kind("followed_artists", 1, 1)?;
    assert_eq!(natives(&second), [format!("ar.{AR2}")]);
    assert_eq!(second.get("has_more"), Some(&json!(false)));
    assert_eq!(
        server.stats.following_calls.load(Ordering::Relaxed),
        calls + 1,
        "cached cursor reaches offset 1 in one request"
    );
    let bad = p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "podcasts" }),
    )?;
    assert_eq!(code(bad), Some("invalid_request".into()));
    Ok(())
}

#[test]
fn library_write_hits_the_right_endpoints() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let target = |n: String| json!({ "native": n });
    for (action, t) in [
        ("like", format!("t.{T_OK}")),
        ("unlike", format!("al.{AL}")),
        ("like", format!("ar.{AR}")),
        ("like", format!("pl.{PL_PRIVATE}")),
    ] {
        ok(p.rpc(
            "library.write",
            Some(&acct),
            &json!({ "action": action, "target": target(t) }),
        )?)?;
    }
    let tracks = json!([target(format!("t.{T_OK}")), target(format!("t.{T_TWO}"))]);
    ok(p.rpc("library.write", Some(&acct), &json!({ "action": "playlist_add", "playlist": target(format!("pl.{PL_PRIVATE}")), "tracks": tracks }))?)?;
    ok(p.rpc("library.write", Some(&acct), &json!({ "action": "playlist_remove", "playlist": target(format!("pl.{PL_PUBLIC}")), "tracks": [target(format!("t.{T_OK}"))] }))?)?;
    ok(p.rpc("library.write", Some(&acct), &json!({ "action": "playlist_add", "playlist": target("pl.liked".into()), "tracks": [target(format!("t.{T_TWO}"))] }))?)?;
    let writes = server
        .stats
        .writes
        .lock()
        .map(|w| w.clone())
        .map_err(|e| e.to_string())?;
    let expected = [
        format!("PUT /me/tracks?ids={T_OK}"),
        format!("DELETE /me/albums?ids={AL}"),
        format!("PUT /me/following?ids={AR}&type=artist"),
        format!("PUT /playlists/{PL_PRIVATE}/followers?"),
        format!(
            r#"POST /playlists/{PL_PRIVATE}/items? {{"uris":["spotify:track:{T_OK}","spotify:track:{T_TWO}"]}}"#
        ),
        format!(
            r#"DELETE /playlists/{PL_PUBLIC}/items? {{"tracks":[{{"uri":"spotify:track:{T_OK}"}}]}}"#
        ),
        format!(
            r#"DELETE /playlists/{PL_PUBLIC}/tracks? {{"tracks":[{{"uri":"spotify:track:{T_OK}"}}]}}"#
        ),
        format!("PUT /me/tracks?ids={T_TWO}"),
    ];
    assert_eq!(writes, expected);

    let ro = account(READONLY_TOKEN, "rt-1", 4_102_444_800_000, 1);
    let denied = p.rpc(
        "library.write",
        Some(&ro),
        &json!({ "action": "like", "target": target(format!("t.{T_OK}")) }),
    )?;
    assert_eq!(code(denied), Some("auth.forbidden".into()));
    let bad = p.rpc(
        "library.write",
        Some(&acct),
        &json!({ "action": "playlist_add", "playlist": target(format!("al.{AL}")), "tracks": [] }),
    )?;
    assert_eq!(code(bad), Some("invalid_request".into()));
    Ok(())
}

#[test]
fn mixes_station_related_and_spclient_playlist_fallback() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();

    let anon = ok(p.rpc("mixes", None, &json!({}))?)?;
    assert_eq!(anon, json!({ "mixes": [] }));

    let feed = ok(p.rpc("mixes", Some(&acct), &json!({}))?)?;
    assert_eq!(feed.pointer("/mixes/0/mix"), Some(&json!("playlist")));
    assert_eq!(
        feed.pointer("/mixes/0/item/native"),
        Some(&json!("pl.DailyMix00000000000001"))
    );

    server.stats.playlists_cut.store(true, Ordering::Relaxed);
    assert!(
        p.rpc("mixes", Some(&acct), &json!({}))?.is_err(),
        "an incomplete scan must not pass for the whole feed"
    );
    server.stats.playlists_cut.store(false, Ordering::Relaxed);

    server
        .stats
        .playlists_forbidden
        .store(true, Ordering::Relaxed);
    assert!(p.rpc("mixes", Some(&acct), &json!({}))?.is_err());

    // Web API returns 404 for DailyMix00000000000001; plugin falls back to AudioSource/spclient.
    let pl_items = ok(p.rpc(
        "collection_items",
        Some(&acct),
        &json!({ "native": "pl.DailyMix00000000000001", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(
        natives(&pl_items),
        [format!("t.{T_OK}"), format!("t.{T_TWO}")]
    );

    let started = ok(p.rpc("station", Some(&acct), &json!({ "action": "start" }))?)?;
    assert_eq!(
        natives(&started),
        [format!("t.{T_OK}"), format!("t.{T_TWO}")]
    );
    let sess = started
        .get("session")
        .and_then(Value::as_str)
        .ok_or("missing session")?;
    let next = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": sess }),
    )?)?;
    assert_eq!(natives(&next), [format!("t.{T_GEO}")]);

    let artist_st = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "seed": { "native": format!("ar.{AR}") } }),
    )?)?;
    assert_eq!(
        natives(&artist_st),
        [format!("t.{T_OK}"), format!("t.{T_TWO}")]
    );

    let rel = ok(p.rpc(
        "related",
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}") }),
    )?)?;
    assert_eq!(natives(&rel), [format!("t.{T_TWO}")]);

    let forged_session = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": "sp|t|Track1|https://evil.example/x|" }),
    )?;
    assert_eq!(code(forged_session), Some("invalid_request".into()));
    let forged_station = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "station": { "native": "st.invalid.x" } }),
    )?;
    assert_eq!(code(forged_station), Some("invalid_request".into()));
    Ok(())
}

#[test]
fn limit_200_pages_with_null_slot_terminates_without_gaps() -> Result<(), String> {
    let server = MockSpotify::start()?;
    server.stats.large_library.store(true, Ordering::Relaxed);
    let mut p = spawn(&server)?;
    let acct = live();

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
            .and_then(Value::as_bool)
            .ok_or("missing has_more")?;
        seen.extend(batch);
        offset += 200;
        pages += 1;
        if !more {
            break;
        }
        assert!(pages < 10, "pagination did not terminate");
    }
    assert_eq!(pages, 3);
    let expected: Vec<String> = (0..450_usize)
        .filter(|&i| i != 250)
        .map(|i| format!("t.TrackLarge{i:012}"))
        .collect();
    assert_eq!(seen, expected);
    Ok(())
}
