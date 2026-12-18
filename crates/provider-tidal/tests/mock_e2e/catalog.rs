//! Search kinds, fetch, album / artist pages, related radio and lyrics.

use crate::fixtures::PL_PUBLIC;
use crate::mock_server::MockTidal;
use crate::{account, at, code, item, natives, ok, spawn};
use serde_json::{Value, json};

#[test]
fn search_honours_kinds_and_carries_metadata() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let mixed = ok(p.rpc(
        "search",
        Some(&a),
        &json!({ "query": "synth", "limit": 10 }),
    )?)?;
    let ns = natives(&mixed);
    for want in ["t.2001", "al.3001", "ar.4001", &format!("pl.{PL_PUBLIC}")] {
        assert!(ns.iter().any(|n| n == want), "{want} missing in {ns:?}");
    }
    let albums = ok(p.rpc(
        "search",
        Some(&a),
        &json!({ "query": "synth", "kinds": ["album"] }),
    )?)?;
    assert_eq!(natives(&albums), vec!["al.3001"]);
    let tracks = ok(p.rpc(
        "search",
        Some(&a),
        &json!({ "query": "synth", "kinds": ["track"], "limit": 2 }),
    )?)?;
    assert_eq!(natives(&tracks), vec!["t.2001", "t.2002"]);
    assert_eq!(at(&tracks, "/has_more"), true);
    assert_eq!(at(&tracks, "/total"), 7);

    let t = item(&mixed, "t.2001").ok_or("t.2001")?;
    assert_eq!(at(t, "/title"), "Hi Res Opener (Extended Mix)");
    assert_eq!(at(t, "/scope"), "public");
    assert_eq!(at(t, "/isrc"), "TDSYN2402001");
    assert_eq!(at(t, "/label"), "Synth Label");
    assert_eq!(at(t, "/bpm"), 124);
    assert_eq!(at(t, "/musical_key"), "F# minor");
    assert_eq!(
        at(t, "/loudness"),
        json!({ "replay_gain_db": -9.5, "peak": 0.98 })
    );
    assert_eq!(
        at(t, "/permalink_url"),
        "https://tidal.com/browse/track/2001"
    );
    assert_eq!(at(t, "/duration_ms"), 200_000);
    assert_eq!(at(t, "/album_ref"), "tidal~al.3001");
    assert_eq!(
        at(t, "/art_key"),
        "ab12cd34/0000/1111/2222/333344445555/1280x1280"
    );
    assert_eq!(
        at(t, "/art_url"),
        "https://images.tidal.invalid/images/ab12cd34/0000/1111/2222/333344445555/1280x1280.jpg"
    );
    assert_eq!(at(t, "/artists/0/role"), "main");
    assert_eq!(at(t, "/artists/1/id"), "tidal~ar.4003");
    assert_eq!(at(t, "/artists/1/role"), "featured");
    assert_eq!(
        at(t, "/formats/0"),
        json!({ "codec": "flac", "bit_depth": 24, "lossless": true })
    );
    assert_eq!(
        at(t, "/formats/1"),
        json!({ "codec": "flac", "bit_depth": 16, "sample_rate_hz": 44_100, "lossless": true })
    );
    assert_eq!(
        at(t, "/formats/2"),
        json!({ "codec": "aac", "bitrate_kbps": 320, "lossless": false })
    );
    assert_eq!(
        at(t, "/playable_formats"),
        json!(["hi_res_lossless", "lossless", "high", "low"])
    );
    assert!(
        t.as_object()
            .is_some_and(|m| m.values().all(|v| !v.is_null())),
        "{t}"
    );
    let plain = item(&mixed, "t.2002").ok_or("t.2002")?;
    assert_eq!(at(plain, "/explicit"), true);
    assert_eq!(at(plain, "/bpm"), Value::Null);
    assert_eq!(at(plain, "/formats").as_array().map(Vec::len), Some(3));
    let aac = item(&mixed, "t.2007").ok_or("t.2007")?;
    assert_eq!(at(aac, "/formats/0/codec"), "aac");
    let al = item(&mixed, "al.3001").ok_or("album")?;
    assert_eq!(at(al, "/album_type"), "album");
    assert_eq!(at(al, "/release_date"), "2024-03-15");
    assert_eq!(at(al, "/upc"), "0600000000099");
    assert_eq!(at(al, "/track_count"), 3);
    let pl = item(&mixed, &format!("pl.{PL_PUBLIC}")).ok_or("pl")?;
    assert_eq!(at(pl, "/scope"), "public");
    Ok(())
}

#[test]
fn fetch_resolves_every_kind_and_skips_missing() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let pl = format!("pl.{PL_PUBLIC}");
    let refs = json!({ "refs": ["t.2002", "al.3001", "ar.4001", pl, "t.9999", "junk"] });
    let r = ok(p.rpc("fetch", Some(&account()), &refs)?)?;
    assert_eq!(
        natives(&r),
        vec!["t.2002".to_owned(), "al.3001".into(), "ar.4001".into(), pl]
    );
    assert_eq!(
        at(item(&r, "ar.4001").ok_or("ar")?, "/art_key"),
        "cd34ef56/aaaa/bbbb/cccc/ddddeeeeffff/750x750"
    );
    Ok(())
}

#[test]
fn album_and_artist_pages() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let al = ok(p.rpc(
        "album",
        Some(&a),
        &json!({ "id": "tidal~al.3001", "native": "al.3001" }),
    )?)?;
    assert_eq!(at(&al, "/album/label"), "Synth Label");
    let discs: Vec<(u64, u64)> = at(&al, "/tracks")
        .as_array()
        .ok_or("tracks")?
        .iter()
        .map(|t| {
            (
                at(t, "/disc_number").as_u64().unwrap_or(0),
                at(t, "/track_number").as_u64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(discs, vec![(1, 1), (1, 2), (2, 1)]);
    assert_eq!(at(&al, "/tracks/0/release_date"), "2024-03-15");
    assert_eq!(at(&al, "/tracks/0/upc"), "0600000000099");

    let r = ok(p.rpc("artist", Some(&a), &json!({ "native": "ar.4001" }))?)?;
    assert_eq!(at(&r, "/artist/title"), "Synth Artist");
    assert_eq!(
        at(&r, "/artist/description"),
        "Synth Artist hails from Oslo Crew.\nSecond line."
    );
    assert_eq!(
        natives(&json!({ "items": at(&r, "/top_tracks") })),
        vec!["t.2002", "t.2001"]
    );
    assert_eq!(
        natives(&json!({ "items": at(&r, "/albums") })),
        vec!["al.3001"]
    );
    assert_eq!(
        natives(&json!({ "items": at(&r, "/similar") })),
        vec!["ar.4002"]
    );
    let lone = ok(p.rpc("artist", Some(&a), &json!({ "native": "ar.4002" }))?)?;
    assert_eq!(at(&lone, "/similar"), json!([]));
    assert_eq!(at(&lone, "/artist/description"), Value::Null);
    let wrong = p.rpc("album", Some(&a), &json!({ "native": "ar.4001" }))?;
    assert_eq!(code(wrong).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn related_radio_and_lyrics() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let rel = ok(p.rpc(
        "related",
        Some(&a),
        &json!({ "native": "t.2001", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&rel), vec!["t.2002", "t.2003"]);
    assert_eq!(at(&rel, "/has_more"), false);

    let synced = ok(p.rpc(
        "lyrics",
        Some(&a),
        &json!({ "native": "t.2001", "kind": "track" }),
    )?)?;
    assert_eq!(
        at(&synced, "/lyrics/0/lines"),
        json!([{ "start_ms": 1000, "text": "first line" }, { "start_ms": 5500, "text": "second line" }])
    );
    assert_eq!(at(&synced, "/lyrics/0/description"), "synced (SynthLyrics)");
    assert_eq!(at(&synced, "/lyrics/1/text"), "first line\nsecond line");
    let plain = ok(p.rpc("lyrics", Some(&a), &json!({ "native": "t.2002" }))?)?;
    assert_eq!(
        at(&plain, "/lyrics"),
        json!([{ "text": "plain only", "description": "plain" }])
    );
    let none = ok(p.rpc("lyrics", Some(&a), &json!({ "native": "t.2003" }))?)?;
    assert_eq!(at(&none, "/lyrics"), json!([]));
    Ok(())
}

#[test]
fn mixes_and_station_cover_mix_items_radio_seeds_and_forged_inputs() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();

    let anon = ok(p.rpc("mixes", None, &json!({}))?)?;
    assert_eq!(anon, json!({ "mixes": [] }));

    let feed = ok(p.rpc("mixes", Some(&a), &json!({}))?)?;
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
        [("playlist", "mix.001ab2cd"), ("playlist", "mix.002ef3gh")]
    );

    let mix_tracks = ok(p.rpc(
        "collection_items",
        Some(&a),
        &json!({ "native": "mix.001ab2cd", "limit": 5, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&mix_tracks), ["t.2001", "t.2002"]);

    let start = ok(p.rpc("station", Some(&a), &json!({ "action": "start" }))?)?;
    assert_eq!(natives(&start), ["t.2001", "t.2002", "t.2003"]);
    let sess = start
        .get("session")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing session")?;
    let next = ok(p.rpc(
        "station",
        Some(&a),
        &json!({ "action": "next", "session": sess }),
    )?)?;
    assert_eq!(natives(&next), Vec::<String>::new());

    let artist_st = ok(p.rpc(
        "station",
        Some(&a),
        &json!({ "action": "start", "seed": { "native": "ar.4001" } }),
    )?)?;
    assert_eq!(natives(&artist_st), ["t.2002", "t.2003"]);

    let forged_session = p.rpc(
        "station",
        Some(&a),
        &json!({ "action": "next", "session": "tidal|t|../1|0" }),
    )?;
    assert_eq!(code(forged_session).as_deref(), Some("invalid_request"));
    let forged_station = p.rpc(
        "station",
        Some(&a),
        &json!({ "action": "start", "station": { "native": "st.invalid.x" } }),
    )?;
    assert_eq!(code(forged_station).as_deref(), Some("invalid_request"));
    Ok(())
}
