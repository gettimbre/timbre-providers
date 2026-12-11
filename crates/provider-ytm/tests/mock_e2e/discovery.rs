//! `lyrics`, `album`, `artist`, `related` and the v2 metadata keys, all
//! anonymous: discovery needs no linked account.

use crate::fixtures::{ALBUM, ARTIST, SIMILAR, V_GEO, V_OK, V_TWO};
use crate::fixtures_discovery::LYRICS_TEXT;
use crate::mock_server::MockYtm;
use crate::{GOOD_COOKIE, account, code, item, natives, ok, spawn};
use serde_json::{Value, json};

fn target(native: &str) -> Value {
    json!({ "id": format!("ytm~{native}"), "native": native })
}

#[test]
fn lyrics_come_from_the_watch_page_tab() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let got = ok(p.rpc("lyrics", None, &target(&format!("t.{V_OK}")))?)?;
    assert_eq!(got.pointer("/lyrics/0/text"), Some(&json!(LYRICS_TEXT)));
    assert_eq!(
        got.pointer("/lyrics/0/description"),
        Some(&json!("Source: Synthetic Lyrics"))
    );
    let none = ok(p.rpc("lyrics", None, &target(&format!("t.{V_TWO}")))?)?;
    assert_eq!(none.get("lyrics"), Some(&json!([])));
    assert_eq!(
        code(p.rpc("lyrics", None, &target(&format!("al.{ALBUM}")))?),
        Some("invalid_request".into())
    );
    let fetched = ok(p.rpc(
        "fetch",
        None,
        &json!({ "refs": [format!("t.{V_OK}"), format!("t.{V_TWO}")] }),
    )?)?;
    let has = |n: &str| item(&fetched, n).and_then(|i| i.get("has_lyrics")).cloned();
    assert_eq!(has(&format!("t.{V_OK}")), Some(json!(true)));
    assert_eq!(has(&format!("t.{V_TWO}")), Some(json!(false)));
    Ok(())
}

#[test]
fn album_page_carries_tracklist_and_release_metadata() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let got = ok(p.rpc("album", None, &target(&format!("al.{ALBUM}")))?)?;
    let album = got.get("album").ok_or("no album")?;
    assert_eq!(album.get("scope"), Some(&json!("public")));
    assert_eq!(album.get("album_type"), Some(&json!("album")));
    assert_eq!(album.get("release_date"), Some(&json!("2024")));
    assert_eq!(album.get("track_count"), Some(&json!(3)));
    assert_eq!(
        album.get("description"),
        Some(&json!("Synthetic description"))
    );
    assert_eq!(
        album.get("permalink_url"),
        Some(&json!(format!("{}/browse/{ALBUM}", server.base())))
    );
    let tracks = json!({ "items": got.get("tracks").cloned().unwrap_or_default() });
    assert_eq!(natives(&tracks).len(), 3);
    let two = item(&tracks, &format!("t.{V_TWO}")).ok_or("no track two")?;
    assert_eq!(two.get("track_number"), Some(&json!(2)));
    assert_eq!(
        two.get("album_ref"),
        Some(&json!(format!("ytm~al.{ALBUM}")))
    );
    assert_eq!(two.get("scope"), Some(&json!("public")));
    assert_eq!(
        code(p.rpc("album", None, &target("al.MPREb_Missing"))?),
        Some("not_found".into())
    );
    Ok(())
}

#[test]
fn artist_page_lists_tracks_albums_and_similar() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let got = ok(p.rpc("artist", None, &target(&format!("ar.{ARTIST}")))?)?;
    let artist = got.get("artist").ok_or("no artist")?;
    assert_eq!(artist.get("title"), Some(&json!("Synth Artist")));
    assert_eq!(
        artist.get("description"),
        Some(&json!("Synthetic artist biography"))
    );
    assert_eq!(artist.get("like_count"), Some(&json!(1_200_000)));
    assert_eq!(artist.get("scope"), Some(&json!("public")));
    let section = |k: &str| json!({ "items": got.get(k).cloned().unwrap_or_default() });
    assert_eq!(natives(&section("top_tracks")), [format!("t.{V_OK}")]);
    assert_eq!(natives(&section("albums")), [format!("al.{ALBUM}")]);
    let similar = section("similar");
    assert_eq!(natives(&similar), [format!("ar.{SIMILAR}")]);
    assert_eq!(
        similar.pointer("/items/0/like_count"),
        Some(&json!(350_000))
    );
    Ok(())
}

#[test]
fn related_uses_the_tab_or_falls_back_to_radio() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let mut params = target(&format!("t.{V_OK}"));
    let first = ok(p.rpc("related", None, &params)?)?;
    assert_eq!(
        natives(&first),
        [format!("t.{V_TWO}"), "t.TrackThr003".to_owned()]
    );
    assert_eq!(first.get("total"), Some(&json!(2)));
    if let Some(m) = params.as_object_mut() {
        m.insert("offset".into(), json!(1));
        m.insert("limit".into(), json!(5));
    }
    let tail = ok(p.rpc("related", None, &params)?)?;
    assert_eq!(natives(&tail), ["t.TrackThr003"]);
    assert_eq!(tail.get("has_more"), Some(&json!(false)));
    let radio = ok(p.rpc("related", None, &target(&format!("t.{V_TWO}")))?)?;
    assert_eq!(
        natives(&radio),
        [format!("t.{V_GEO}"), "t.TrackThr003".to_owned()]
    );
    Ok(())
}

#[test]
fn v2_metadata_keys_are_well_typed_and_scoped() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let all = ok(p.rpc("search", None, &json!({ "query": "synth" }))?)?;
    let t = item(&all, &format!("t.{V_OK}")).ok_or("no track")?;
    assert_eq!(t.get("release_date"), None);
    assert_eq!(t.get("play_count"), Some(&json!(1_200_000)));
    assert_eq!(
        t.get("permalink_url"),
        Some(&json!(format!("{}/watch?v={V_OK}", server.base())))
    );
    assert_eq!(t.pointer("/artists/0/role"), Some(&json!("main")));
    assert_eq!(t.pointer("/artists/1/role"), Some(&json!("featured")));
    assert_eq!(t.pointer("/formats/0/codec"), Some(&json!("opus")));
    assert_eq!(t.pointer("/formats/1/sample_rate_hz"), Some(&json!(44_100)));
    let al = item(&all, &format!("al.{ALBUM}")).ok_or("no album")?;
    assert_eq!(al.get("release_date"), Some(&json!("2024")));
    assert_eq!(al.get("album_type"), Some(&json!("album")));
    let ar = item(&all, &format!("ar.{ARTIST}")).ok_or("no artist")?;
    assert_eq!(ar.get("like_count"), Some(&json!(1_200_000)));
    assert!(
        all.get("items")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().all(|i| i.get("scope") == Some(&json!("public"))))
    );
    let one = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "kinds": ["track"], "limit": 2 }),
    )?)?;
    assert_eq!(natives(&one), [format!("t.{V_OK}"), format!("t.{V_TWO}")]);
    assert_eq!(one.get("degraded"), Some(&Value::Null));
    let two = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "kinds": ["artist", "album"] }),
    )?)?;
    assert_eq!(
        natives(&two),
        [format!("al.{ALBUM}"), format!("ar.{ARTIST}")]
    );
    let none = ok(p.rpc("search", None, &json!({ "query": "synth", "kinds": [] }))?)?;
    assert_eq!(natives(&none), natives(&all));
    let signed = ok(p.rpc(
        "search",
        Some(&account(GOOD_COOKIE)),
        &json!({ "query": "synth" }),
    )?)?;
    assert_eq!(natives(&signed), natives(&all));
    Ok(())
}
