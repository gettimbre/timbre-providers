//! Rich metadata and discovery operations: `album`, `artist`, `related`,
//! `lyrics`, `kinds`-filtered search and the codec ladder on `fetch`.

use crate::mock_server::{MockYmServer, TEST_SIGN_KEY};
use crate::{account, err_code, natives, ok, spawn_with};
use serde_json::{Value, json};

fn find<'a>(v: &'a Value, native: &str) -> Result<&'a Value, String> {
    v.get("items")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|i| i.get("native").and_then(Value::as_str) == Some(native))
        })
        .ok_or_else(|| format!("{native} missing in {v}"))
}

fn natives_of(v: Option<&Value>) -> Vec<String> {
    natives(&json!({ "items": v.cloned().unwrap_or_default() }))
}

#[test]
fn album_artist_and_related_pages() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let page = p
        .rpc("album", None, &json!({ "native": "al.55" }))
        .and_then(ok)?;
    let album = page.get("album").ok_or("no album")?;
    assert_eq!(album.get("release_date"), Some(&json!("2021-03-05")));
    assert_eq!(
        album.get("label"),
        Some(&json!("Synthetic Records, Second Label"))
    );
    assert_eq!(album.get("album_type"), Some(&json!("single")));
    assert_eq!(album.get("genres"), Some(&json!(["ambient"])));
    assert_eq!(album.get("like_count"), Some(&json!(321)));
    assert_eq!(album.get("scope"), Some(&json!("public")));
    assert_eq!(
        album.get("permalink_url"),
        Some(&json!("https://music.yandex.ru/album/55"))
    );
    let tracks = page
        .get("tracks")
        .and_then(Value::as_array)
        .ok_or("no tracks")?;
    assert_eq!(natives_of(page.get("tracks")), ["t.101", "t.102", "t.106"]);
    let first = tracks.first().ok_or("first track")?;
    assert_eq!(first.get("track_number"), Some(&json!(1)));
    assert_eq!(first.get("album_ref"), Some(&json!("yandex~al.55")));

    let page = p
        .rpc("artist", None, &json!({ "id": "yandex~ar.7" }))
        .and_then(ok)?;
    let artist = page.get("artist").ok_or("no artist")?;
    assert_eq!(
        artist.get("description"),
        Some(&json!("Synthetic Artist biography."))
    );
    assert_eq!(artist.get("genres"), Some(&json!(["ambient", "drone"])));
    assert_eq!(artist.get("like_count"), Some(&json!(1200)));
    assert_eq!(natives_of(page.get("top_tracks")), ["t.101", "t.102"]);
    assert_eq!(natives_of(page.get("albums")), ["al.55", "al.56"]);
    assert_eq!(natives_of(page.get("similar")), ["ar.8"]);

    let rel = json!({ "native": "t.101", "offset": 1, "limit": 1 });
    let page = p.rpc("related", None, &rel).and_then(ok)?;
    assert_eq!(natives(&page), ["t.103"]);
    assert_eq!(page.get("total"), Some(&json!(3)));
    assert_eq!(page.get("has_more"), Some(&json!(true)));
    let bad = p.rpc("related", None, &json!({ "native": "al.55" }))?;
    assert_eq!(err_code(bad).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn lyrics_synced_plain_and_missing() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let synced = p
        .rpc("lyrics", None, &json!({ "native": "t.101" }))
        .and_then(ok)?;
    assert_eq!(
        synced.pointer("/lyrics/0/lines"),
        Some(&json!([
            { "start_ms": 1500, "text": "First line" },
            { "start_ms": 4250, "text": "Second line" }
        ]))
    );
    assert_eq!(
        synced.pointer("/lyrics/0/description"),
        Some(&json!("Writers: Writer One, Writer Two"))
    );
    let plain = p
        .rpc("lyrics", None, &json!({ "native": "t.102" }))
        .and_then(ok)?;
    assert_eq!(
        plain.pointer("/lyrics/0/text"),
        Some(&json!(crate::discovery_mock::PLAIN))
    );
    assert!(plain.pointer("/lyrics/0/lines").is_none());
    let none = p
        .rpc("lyrics", None, &json!({ "native": "t.103" }))
        .and_then(ok)?;
    assert_eq!(none, json!({ "lyrics": [] }));

    let mut unsigned = spawn_with(&server, None)?;
    let r = unsigned.rpc("lyrics", None, &json!({ "native": "t.101" }))?;
    assert_eq!(err_code(r).as_deref(), Some("config.sign_key_missing"));
    Ok(())
}

#[test]
fn fetch_carries_formats_preview_and_loudness() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let got = p
        .rpc(
            "fetch",
            Some(&account()),
            &json!({ "refs": ["t.101", "t.107", "al.55"] }),
        )
        .and_then(ok)?;
    let t = find(&got, "t.101")?;
    assert_eq!(
        t.get("formats"),
        Some(&json!([
            { "codec": "flac", "lossless": true },
            { "codec": "mp3", "bitrate_kbps": 320, "lossless": false },
            { "codec": "aac", "bitrate_kbps": 192, "lossless": false },
            { "codec": "aac", "bitrate_kbps": 64, "lossless": false }
        ]))
    );
    assert_eq!(
        t.get("loudness"),
        Some(&json!({ "lufs": -8.5, "peak": 0.97, "replay_gain_db": -9.5 }))
    );
    assert_eq!(t.get("has_synced_lyrics"), Some(&json!(true)));
    assert_eq!(t.get("release_date"), Some(&json!("2021-03-05")));
    assert_eq!(t.get("genres"), Some(&json!(["ambient"])));
    assert_eq!(t.pointer("/artists/0/role"), Some(&json!("main")));
    assert_eq!(
        t.get("permalink_url"),
        Some(&json!("https://music.yandex.ru/album/55/track/101"))
    );
    assert!(t.get("preview").is_none());
    let preview = find(&got, "t.107")?;
    assert_eq!(
        preview.get("preview"),
        Some(&json!({ "is_preview": true, "full_duration_ms": 180_107 }))
    );
    let nulls: Vec<&String> = got
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .flat_map(|m| m.iter().filter(|(_, v)| v.is_null()).map(|(k, _)| k))
        .collect();
    assert!(nulls.is_empty(), "null keys: {nulls:?}");
    Ok(())
}

#[test]
fn search_honours_host_kinds() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let albums = json!({ "query": "ambient", "kinds": ["album"], "limit": 10 });
    assert_eq!(
        natives(&p.rpc("search", None, &albums).and_then(ok)?),
        ["al.55"]
    );
    let types: Vec<String> = server
        .stats
        .hits_on("/search")
        .iter()
        .filter_map(|h| h.query.get("type").cloned())
        .collect();
    assert_eq!(types, ["album"]);
    let lists = json!({ "query": "ambient", "kinds": ["playlist"] });
    let none = p.rpc("search", None, &lists).and_then(ok)?;
    assert_eq!(none.get("items"), Some(&json!([])));
    let mixed = json!({ "query": "ambient", "kinds": ["track", "artist"], "limit": 10 });
    assert_eq!(
        natives(&p.rpc("search", None, &mixed).and_then(ok)?).len(),
        5
    );
    let legacy = json!({ "query": "ambient", "type": "artist" });
    assert_eq!(
        natives(&p.rpc("search", None, &legacy).and_then(ok)?),
        ["ar.7"]
    );
    Ok(())
}
