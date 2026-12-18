//! Rich metadata v2 and the discovery ops: kinds-aware search, `album`,
//! `artist` (user and label), `related`, typed `collections`.

use crate::mock_server::MockScServer;
use crate::{demo_account, spawn_for};
use serde_json::{Value, json};

fn ok(r: Result<Value, Value>) -> Result<Value, String> {
    r.map_err(|e| format!("plugin error: {e}"))
}

fn natives(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(|i| i.get("native").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
}

#[test]
fn search_honours_kinds_and_carries_rich_metadata() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let all = ok(p.rpc("search", None, &json!({ "query": "ambient", "kinds": [] }))?)?;
    assert_eq!(natives(&all, "items"), ["t.101", "pl.601", "u.7", "t.103"]);
    let t = all.pointer("/items/0").ok_or("no track")?;
    assert_eq!(t.get("scope"), Some(&json!("public")));
    assert_eq!(t.get("genres"), Some(&json!(["Ambient"])));
    assert_eq!(t.get("tags"), Some(&json!(["drone", "field recording"])));
    assert_eq!(t.get("play_count"), Some(&json!(1101)));
    assert_eq!(t.get("like_count"), Some(&json!(111)));
    assert_eq!(t.get("label"), Some(&json!("Synthetic Records")));
    assert_eq!(t.get("release_date"), Some(&json!("2025-05-01")));
    assert_eq!(t.pointer("/artists/0/role"), Some(&json!("main")));
    assert_eq!(
        t.get("formats"),
        Some(&json!([
            { "codec": "aac", "bitrate_kbps": 160, "sample_rate_hz": 44_100, "lossless": false },
            { "codec": "mp3", "bitrate_kbps": 128, "sample_rate_hz": 44_100, "lossless": false }
        ]))
    );
    assert_eq!(
        t.get("preview"),
        Some(&json!({ "is_preview": false, "full_duration_ms": 180_000 }))
    );
    let album = all.pointer("/items/1").ok_or("no album")?;
    assert_eq!(album.get("kind"), Some(&json!("album")));
    assert_eq!(album.get("album_type"), Some(&json!("ep")));
    assert_eq!(album.get("release_date"), Some(&json!("2024-02-09")));
    assert_eq!(
        album.get("tags"),
        Some(&json!(["dark techno", "warehouse"]))
    );
    let artist = all.pointer("/items/2").ok_or("no artist")?;
    assert_eq!(artist.get("like_count"), Some(&json!(1207)));
    assert_eq!(
        artist.get("description"),
        Some(&json!("Demo Artist biography"))
    );

    let albums = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "ep", "kinds": ["album"] }),
    )?)?;
    assert_eq!(natives(&albums, "items"), ["pl.601"]);
    let users = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "x", "kinds": ["artist"] }),
    )?)?;
    assert_eq!(natives(&users, "items"), ["u.7", "u.8"]);
    let tracks = ok(p.rpc("search", None, &json!({ "query": "x", "kinds": ["track"] }))?)?;
    assert_eq!(natives(&tracks, "items"), ["t.101", "t.102", "t.103"]);
    Ok(())
}

#[test]
fn album_artist_and_related_pages() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let album = ok(p.rpc(
        "album",
        None,
        &json!({ "native": "pl.601", "kind": "album" }),
    )?)?;
    assert_eq!(album.pointer("/album/track_count"), Some(&json!(3)));
    assert_eq!(natives(&album, "tracks"), ["t.101", "t.102", "t.103"]);
    assert_eq!(album.pointer("/tracks/2/track_number"), Some(&json!(3)));

    let artist = ok(p.rpc(
        "artist",
        None,
        &json!({ "native": "u.7", "kind": "artist" }),
    )?)?;
    assert_eq!(artist.pointer("/artist/title"), Some(&json!("Demo Artist")));
    assert_eq!(natives(&artist, "top_tracks"), ["t.101", "t.103"]);
    assert_eq!(natives(&artist, "albums"), ["pl.601"]);
    assert_eq!(natives(&artist, "similar"), ["u.8"]);
    let fallback = ok(p.rpc("artist", None, &json!({ "native": "u.8" }))?)?;
    assert_eq!(natives(&fallback, "top_tracks"), ["t.103"]);
    assert_eq!(natives(&fallback, "albums"), ["pl.701"]);
    assert_eq!(natives(&fallback, "similar"), ["u.7", "a.real-performer"]);

    let label = ok(p.rpc("artist", None, &json!({ "native": "a.real-performer" }))?)?;
    assert_eq!(
        label.pointer("/artist/title"),
        Some(&json!("Real Performer"))
    );
    assert_eq!(natives(&label, "top_tracks"), ["t.109"]);
    assert_eq!(
        label.pointer("/artist/id"),
        Some(&json!("soundcloud~a.real-performer"))
    );
    assert_eq!(label.pointer("/artist/like_count"), Some(&json!(1210)));
    assert_eq!(natives(&label, "albums"), ["pl.601"]);
    assert_eq!(natives(&label, "similar"), ["u.8"]);

    let r1 = ok(p.rpc(
        "related",
        None,
        &json!({ "native": "t.101", "limit": 2, "offset": 0 }),
    )?)?;
    assert_eq!(natives(&r1, "items"), ["t.102"]);
    assert_eq!(r1.get("has_more"), Some(&json!(true)));
    let r2 = ok(p.rpc(
        "related",
        None,
        &json!({ "native": "t.101", "limit": 2, "offset": 2 }),
    )?)?;
    assert_eq!(natives(&r2, "items"), ["t.103", "t.108"]);
    assert_eq!(r2.get("has_more"), Some(&json!(false)));
    Ok(())
}

#[test]
fn typed_collections_page_account_lists() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let acct = demo_account();
    let kind = |k: &str, offset: u64, limit: u64| json!({ "collection_kind": k, "offset": offset, "limit": limit });
    let liked = ok(p.rpc("collections", Some(&acct), &kind("liked_tracks", 0, 3))?)?;
    assert_eq!(natives(&liked, "items"), ["t.201", "t.202", "t.203"]);
    assert_eq!(liked.pointer("/items/0/provider_liked"), Some(&json!(true)));
    assert_eq!(liked.pointer("/items/0/scope"), Some(&json!("account")));
    assert_eq!(liked.get("has_more"), Some(&json!(true)));
    let rest = ok(p.rpc("collections", Some(&acct), &kind("liked_tracks", 3, 3))?)?;
    assert_eq!(natives(&rest, "items"), ["t.204", "t.205"]);
    assert_eq!(rest.get("total"), Some(&json!(5)));

    let sets = ok(p.rpc("collections", Some(&acct), &kind("saved_albums", 0, 5))?)?;
    assert_eq!(natives(&sets, "items"), ["pl.888", "pl.888"]);
    let follows = ok(p.rpc("collections", Some(&acct), &kind("followed_artists", 0, 5))?)?;
    assert_eq!(natives(&follows, "items"), ["u.7", "u.8", "u.9"]);
    let playlists = ok(p.rpc("collections", Some(&acct), &kind("playlists", 0, 5))?)?;
    assert_eq!(natives(&playlists, "items"), ["pl.likes", "pl.501"]);
    let bad = p.rpc("collections", Some(&acct), &kind("podcasts", 0, 5))?;
    assert_eq!(
        bad.err().and_then(|e| e.get("code").cloned()),
        Some(json!("invalid_request"))
    );
    let anon = p.rpc("collections", None, &kind("liked_tracks", 0, 5))?;
    assert_eq!(
        anon.err().and_then(|e| e.get("status").cloned()),
        Some(json!(401))
    );
    Ok(())
}

#[test]
fn bitrate_comes_from_the_preset() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let only96 = ok(p.rpc("locate", None, &json!({ "native": "t.112" }))?)?;
    assert_eq!(only96.pointer("/timed/bitrate_kbps"), Some(&json!(96)));
    assert_eq!(only96.pointer("/timed/format"), Some(&json!("aac_hls_96")));
    assert_eq!(only96.pointer("/timed/variant"), Some(&json!("hls_aac_96")));
    let fetched = ok(p.rpc("fetch", None, &json!({ "refs": ["t.112", "t.101"] }))?)?;
    assert_eq!(
        fetched.pointer("/items/0/playable_formats"),
        Some(&json!(["aac_hls_96"]))
    );
    assert_eq!(
        fetched.pointer("/items/0/formats/0/bitrate_kbps"),
        Some(&json!(96))
    );
    assert_eq!(
        fetched.pointer("/items/1/playable_formats"),
        Some(&json!(["mp3_prog_128", "mp3_hls_128", "aac_hls_160"]))
    );
    let best = ok(p.rpc("locate", None, &json!({ "native": "t.101" }))?)?;
    assert_eq!(best.pointer("/timed/bitrate_kbps"), Some(&json!(160)));
    let he_aac = p.rpc(
        "locate",
        None,
        &json!({ "native": "t.101", "variant": "hls_aac_96" }),
    )?;
    assert_eq!(
        he_aac.err().and_then(|e| e.get("code").cloned()),
        Some(json!("format.mismatch")),
        "HE-AAC 96k is never offered"
    );
    Ok(())
}

#[test]
fn mixes_and_station_encode_urns_and_continue_from_related() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut p = spawn_for(&server)?;
    let acct = demo_account();

    let anon = ok(p.rpc("mixes", None, &json!({}))?)?;
    assert_eq!(anon, json!({ "mixes": [] }));

    let feed = ok(p.rpc("mixes", Some(&acct), &json!({}))?)?;
    let entries: Vec<(&str, &str)> = feed
        .get("mixes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m.get("mix").and_then(Value::as_str)?,
                m.pointer("/item/native").and_then(Value::as_str)?,
            ))
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("station", "st.daily-drops.42"),
            ("station", "st.weekly-wave.42"),
        ]
    );

    let start = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "station": { "native": "st.daily-drops.42" } }),
    )?)?;
    assert_eq!(natives(&start, "items"), ["t.101", "t.103"]);
    let sess = start
        .get("session")
        .and_then(Value::as_str)
        .ok_or("missing session")?;
    let next = ok(p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": sess }),
    )?)?;
    assert_eq!(natives(&next, "items"), ["t.101", "t.109"]);

    let by_track = ok(p.rpc(
        "station",
        None,
        &json!({ "action": "start", "seed": { "native": "t.101" } }),
    )?)?;
    assert_eq!(natives(&by_track, "items"), ["t.101", "t.103"]);

    let by_artist = ok(p.rpc(
        "station",
        None,
        &json!({ "action": "start", "seed": { "native": "ar.7" } }),
    )?)?;
    assert_eq!(natives(&by_artist, "items"), ["t.101", "t.103"]);

    let forged_session = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "next", "session": "sc|p|../bad.1|0|" }),
    )?;
    assert_eq!(
        forged_session.err().and_then(|e| e.get("code").cloned()),
        Some(json!("invalid_request"))
    );
    let forged_station = p.rpc(
        "station",
        Some(&acct),
        &json!({ "action": "start", "station": { "native": "st.bad/../x" } }),
    )?;
    assert_eq!(
        forged_station.err().and_then(|e| e.get("code").cloned()),
        Some(json!("invalid_request"))
    );
    Ok(())
}
