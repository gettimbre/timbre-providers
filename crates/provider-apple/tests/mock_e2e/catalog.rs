//! Catalog, discovery, TTML lyrics, art.url, and honest DRM-refusal `locate` tests.

use crate::fixtures::{DEV_JWT_V1, GOOD_USER_TOKEN, PLAYLIST_ID};
use crate::mock_server::MockApple;
use crate::{account, at, code, item, natives, ok, spawn, status};
use serde_json::json;
use std::sync::atomic::Ordering;

#[test]
fn search_honours_kinds_isrc_high_res_art_and_pagination() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let mixed = ok(p.rpc("search", None, &json!({ "query": "night", "limit": 20 }))?)?;
    assert_eq!(
        natives(&mixed),
        vec!["t.1001", "t.1002", "al.5001", "ar.201", PLAYLIST_ID,]
    );
    let dawn = item(&mixed, "t.1001").cloned().unwrap_or_default();
    assert_eq!(at(&dawn, "/id"), "apple~t.1001");
    assert_eq!(at(&dawn, "/isrc"), "USAM12400001");
    assert_eq!(at(&dawn, "/duration_ms"), 201_400);
    assert_eq!(at(&dawn, "/artists/0/id"), "apple~ar.201");
    assert_eq!(at(&dawn, "/artists/0/name"), "Night Glass");
    assert_eq!(at(&dawn, "/album_ref"), "apple~al.5001");
    assert_eq!(at(&dawn, "/genres"), json!(["Electronic", "Synthwave"]));
    assert_eq!(at(&dawn, "/has_synced_lyrics"), true);
    assert_eq!(
        at(&dawn, "/art_url"),
        "https://is1-ssl.mzstatic.com/image/thumb/Music125/v4/aa/11/dawn/1200x1200bb.jpg"
    );
    assert_eq!(at(&dawn, "/scope"), "public");

    let albums = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["album"] }),
    )?)?;
    assert_eq!(natives(&albums), vec!["al.5001"]);

    let first_page = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["track"], "limit": 1, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&first_page), vec!["t.1001"]);
    assert_eq!(at(&first_page, "/has_more"), true);

    let second_page = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "night", "kinds": ["track"], "limit": 1, "offset": 1 }),
    )?)?;
    assert_eq!(natives(&second_page), vec!["t.1002"]);
    assert_eq!(at(&second_page, "/has_more"), false);

    assert_eq!(server.stats.web_html_hits.load(Ordering::Relaxed), 0);
    assert_eq!(server.stats.bad_origin_headers.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn fetch_batches_catalog_refs_and_skips_missing() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let fetched = ok(p.rpc(
        "fetch",
        None,
        &json!({
            "refs": [
                "apple~t.1001",
                "t.999999",
                "al.5001",
                "ar.201",
                PLAYLIST_ID,
                "pl.charts",
                "bad-id"
            ]
        }),
    )?)?;
    assert_eq!(
        natives(&fetched),
        vec!["t.1001", "al.5001", "ar.201", PLAYLIST_ID, "pl.charts"]
    );
    assert_eq!(
        at(
            &item(&fetched, "t.1001").cloned().unwrap_or_default(),
            "/isrc"
        ),
        "USAM12400001"
    );
    Ok(())
}

#[test]
fn album_fetches_multipage_tracks_and_refuses_foreign_next_cursor() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let r = ok(p.rpc("album", None, &json!({ "native": "al.5001" }))?)?;
    assert_eq!(at(&r, "/album/title"), "First Light");
    assert_eq!(at(&r, "/album/upc"), "0123456789012");
    assert_eq!(at(&r, "/album/label"), "Lumen Records");
    assert_eq!(at(&r, "/album/release_date"), "2024-03-15");
    assert_eq!(
        at(&r, "/album/description"),
        "Recorded at night & mixed at dawn."
    );
    assert_eq!(at(&r, "/album/track_count"), 3);

    let track_natives: Vec<String> = at(&r, "/tracks")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            t.get("native")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(track_natives, vec!["t.1001", "t.1002", "t.1003"]);
    assert_eq!(at(&r, "/tracks/2/disc_number"), 2);
    assert_eq!(at(&r, "/tracks/2/isrc"), "USAM12400003");

    let foreign = p.rpc("album", None, &json!({ "native": "al.5002" }))?;
    assert_eq!(code(&foreign).as_deref(), Some("upstream.foreign_url"));
    assert_eq!(status(&foreign), Some(502));
    Ok(())
}

#[test]
fn artist_and_related_return_rich_discovery_graphs() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let art = ok(p.rpc("artist", None, &json!({ "native": "ar.201" }))?)?;
    assert_eq!(at(&art, "/artist/title"), "Night Glass");
    assert_eq!(
        at(&art, "/artist/description"),
        "Two synths & a tape machine."
    );
    assert_eq!(at(&art, "/top_tracks/0/native"), "t.1001");
    assert_eq!(at(&art, "/similar/0/native"), "ar.202");
    // Full-albums and singles both listed al.5001; must be deduplicated.
    assert_eq!(at(&art, "/albums").as_array().map(Vec::len), Some(1));

    let rel = ok(p.rpc(
        "related",
        None,
        &json!({ "native": "t.1001", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&rel), vec!["t.1002", "t.1004"]);
    assert_eq!(at(&rel, "/has_more"), false);
    Ok(())
}

#[test]
fn lyrics_parses_syllable_line_plain_ttml_and_handles_missing() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;
    let acct = account(GOOD_USER_TOKEN);

    // 1001: syllable-synced TTML
    let syl = ok(p.rpc("lyrics", Some(&acct), &json!({ "native": "t.1001" }))?)?;
    assert_eq!(at(&syl, "/lyrics/0/language"), "en");
    assert_eq!(at(&syl, "/lyrics/0/lines/0/start_ms"), 10_500);
    assert_eq!(
        at(&syl, "/lyrics/0/lines/0/text"),
        "First sunlight (fading)"
    );
    assert_eq!(at(&syl, "/lyrics/0/lines/1/start_ms"), 15_250);
    assert_eq!(at(&syl, "/lyrics/0/lines/1/text"), "Into dawn");

    // 1002: fallback from 404 /syllable-lyrics to /lyrics line-synced TTML
    let line = ok(p.rpc("lyrics", None, &json!({ "native": "t.1002" }))?)?;
    assert_eq!(at(&line, "/lyrics/0/lines/0/start_ms"), 8_000);
    assert_eq!(at(&line, "/lyrics/0/lines/0/text"), "High noon shadows");
    assert_eq!(at(&line, "/lyrics/0/lines/1/start_ms"), 13_500);

    // 1003: plain TTML (no lines array, text present)
    let plain = ok(p.rpc("lyrics", None, &json!({ "native": "t.1003" }))?)?;
    assert_eq!(
        at(&plain, "/lyrics/0/text"),
        "Quiet horizon\nNight falls again"
    );
    assert!(plain.pointer("/lyrics/0/lines").is_none());

    // 1004: no lyrics (404) -> empty array
    let none = ok(p.rpc("lyrics", None, &json!({ "native": "t.1004" }))?)?;
    assert_eq!(at(&none, "/lyrics"), json!([]));
    Ok(())
}

#[test]
fn locate_honestly_returns_unavailable_drm_without_bypass() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let err = p.rpc("locate", None, &json!({ "native": "t.1001", "accept": [] }))?;
    assert_eq!(code(&err).as_deref(), Some("unavailable.drm"));
    assert_eq!(status(&err), Some(409));
    assert_eq!(
        err.as_ref()
            .err()
            .and_then(|e| e.get("retryable"))
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );

    let lib_err = p.rpc(
        "locate",
        None,
        &json!({ "native": "lt.i.uploaded9", "accept": [] }),
    )?;
    assert_eq!(code(&lib_err).as_deref(), Some("unavailable.drm"));

    let bad = p.rpc(
        "locate",
        None,
        &json!({ "native": "al.5001", "accept": [] }),
    )?;
    assert_eq!(code(&bad).as_deref(), Some("invalid_request"));
    assert_eq!(status(&bad), Some(400));
    Ok(())
}

#[test]
fn art_url_resolves_mzstatic_and_rejects_invalid_keys() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;

    let good = ok(p.rpc(
        "art.url",
        None,
        &json!({ "art_key": "is1-ssl/image/thumb/Music125/v4/aa/11/dawn/1200x1200bb.jpg" }),
    )?)?;
    assert_eq!(
        at(&good, "/url"),
        "https://is1-ssl.mzstatic.com/image/thumb/Music125/v4/aa/11/dawn/1200x1200bb.jpg"
    );

    let bad = p.rpc("art.url", None, &json!({ "art_key": "../evil/x.jpg" }))?;
    assert_eq!(code(&bad).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn mixes_and_station_require_user_token_and_preserve_isrc_and_duration() -> Result<(), String> {
    let server = MockApple::start()?;
    let mut p = spawn(&server, Some(DEV_JWT_V1), Some("us"))?;
    let acct = account(GOOD_USER_TOKEN);

    let anon = ok(p.rpc("mixes", None, &json!({}))?)?;
    assert_eq!(anon, json!({ "mixes": [] }));

    let feed = ok(p.rpc("mixes", Some(&acct), &json!({}))?)?;
    let entries: Vec<(&str, &str)> = feed
        .get("mixes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m.get("mix").and_then(serde_json::Value::as_str)?,
                m.pointer("/item/native")
                    .and_then(serde_json::Value::as_str)?,
            ))
        })
        .collect();
    assert_eq!(
        entries,
        [("station", "st.ra.u-personal1"), ("playlist", PLAYLIST_ID)]
    );

    let start = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "station": { "native": "st.ra.u-personal1" } }),
    )?)?;
    assert_eq!(natives(&start), ["t.1001", "t.1002"]);
    let first = item(&start, "t.1001").cloned().unwrap_or_default();
    assert_eq!(at(&first, "/isrc"), "USAM12400001");
    assert_eq!(at(&first, "/duration_ms"), 201_400);

    let sess = start
        .get("session")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing session")?;
    let next = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": sess }),
    )?)?;
    assert_eq!(natives(&next), ["t.1003", "t.1004"]);

    let by_track = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "seed": { "native": "t.1001" } }),
    )?)?;
    assert_eq!(natives(&by_track), ["t.1001", "t.1002"]);

    let by_artist = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "seed": { "native": "ar.201" } }),
    )?)?;
    assert_eq!(natives(&by_artist), ["t.1003", "t.1004"]);

    let drm = p.rpc(
        "locate",
        Some(&acct),
        &json!({ "native": "t.1001", "accept": [] }),
    )?;
    assert_eq!(code(&drm).as_deref(), Some("unavailable.drm"));

    let forged_session = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": "apple|../bad|1" }),
    )?;
    assert_eq!(code(&forged_session).as_deref(), Some("invalid_request"));

    let forged_station = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "station": { "native": "st.../bad" } }),
    )?;
    assert_eq!(code(&forged_station).as_deref(), Some("invalid_request"));
    Ok(())
}
