//! `locate` and `read`: the public `mp3-128` http locator, byte-exact
//! proxied windows, variant pins and closed unavailability codes.

use crate::fixtures::{media, media_size};
use crate::mock_server::MockBandcamp;
use crate::{at, code, ok, spawn, status};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

#[test]
fn http_locate_is_honest_mp3_128() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let r = ok(p.rpc("locate", None, &json!({ "native": "t.nightglass.dawn" }))?)?;
    let h = at(&r, "/http");
    assert_eq!(at(&h, "/codec"), "mp3");
    assert_eq!(at(&h, "/container"), "mp3");
    assert_eq!(at(&h, "/mime"), "audio/mpeg");
    assert_eq!(at(&h, "/bitrate_kbps"), 128);
    assert_eq!(at(&h, "/lossless"), false);
    assert_eq!(at(&h, "/variant"), "mp3-128");
    assert_eq!(at(&h, "/duration_ms"), 201_400);
    let url = at(&h, "/url");
    assert!(
        url.as_str()
            .is_some_and(|u| u.contains("/stream/101?") && u.contains("ts="))
    );
    let exp = at(&h, "/expires_at_ms").as_u64().unwrap_or(0);
    let now = now_ms();
    assert!(
        exp > now + 3_000_000 && exp <= now + 3_700_000,
        "ts drives expiry: {exp}"
    );
    assert_eq!(
        server.stats.media_ranges.load(Ordering::Relaxed),
        0,
        "http mode does not probe"
    );

    let album_track = ok(p.rpc(
        "locate",
        None,
        &json!({ "native": "t.nightglass.first-light.3" }),
    )?)?;
    assert!(
        at(&album_track, "/http/url")
            .as_str()
            .is_some_and(|u| u.contains("/stream/103?"))
    );
    let pinned = ok(p.rpc(
        "locate",
        None,
        &json!({ "native": "t.nightglass.dawn", "variant": "mp3-128" }),
    )?)?;
    assert!(pinned.get("http").is_some());
    let flac = p.rpc(
        "locate",
        None,
        &json!({ "native": "t.nightglass.dawn", "variant": "flac" }),
    )?;
    assert_eq!(code(&flac).as_deref(), Some("format.mismatch"));
    assert_eq!(status(&flac), Some(409));
    Ok(())
}

#[test]
fn unavailable_tracks_use_closed_codes() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "http")?;
    let noon = p.rpc("locate", None, &json!({ "native": "t.nightglass.noon" }))?;
    assert_eq!(code(&noon).as_deref(), Some("unavailable.preview_only"));
    assert_eq!(status(&noon), Some(409));
    let gone = p.rpc(
        "locate",
        None,
        &json!({ "native": "t.nightglass.vanished" }),
    )?;
    assert_eq!(code(&gone).as_deref(), Some("unavailable.removed"));
    assert_eq!(status(&gone), Some(409));
    let off_album = p.rpc(
        "locate",
        None,
        &json!({ "native": "t.nightglass.first-light.9" }),
    )?;
    assert_eq!(code(&off_album).as_deref(), Some("unavailable.removed"));
    let album = p.rpc(
        "locate",
        None,
        &json!({ "native": "al.nightglass.first-light" }),
    )?;
    assert_eq!(code(&album).as_deref(), Some("invalid_request"));
    Ok(())
}

#[test]
fn proxied_reads_are_byte_exact() -> Result<(), String> {
    let server = MockBandcamp::start()?;
    let mut p = spawn(&server, "proxied")?;
    let r = ok(p.rpc("locate", None, &json!({ "native": "t.nightglass.dawn" }))?)?;
    let px = at(&r, "/proxied");
    assert_eq!(at(&px, "/size"), media_size(101));
    assert_eq!(at(&px, "/bitrate_kbps"), 128);
    assert!(r.get("http").is_none() && !r.to_string().contains("/stream/"));
    let full = media(101);
    let window = ok(p.read(None, &json!({ "native": "t.nightglass.dawn", "offset": 1000, "len": 70_000, "format": "mp3-128" }))?)?;
    assert_eq!(
        window.as_slice(),
        full.get(1000..71_000).unwrap_or_default()
    );
    let tail_off = media_size(101) - 10;
    let tail = ok(p.read(
        None,
        &json!({ "native": "t.nightglass.dawn", "offset": tail_off, "len": 4096 }),
    )?)?;
    assert_eq!(tail.len(), 10);
    let empty = ok(p.read(
        None,
        &json!({ "native": "t.nightglass.dawn", "offset": media_size(101), "len": 5 }),
    )?)?;
    assert_eq!(empty.len(), 0);
    let cold = ok(p.read(
        None,
        &json!({ "native": "t.nightglass.first-light.3", "offset": 0, "len": 512 }),
    )?)?;
    assert_eq!(cold.as_slice(), media(103).get(..512).unwrap_or_default());
    let wrong = p.read(
        None,
        &json!({ "native": "t.nightglass.dawn", "offset": 0, "len": 1, "format": "flac" }),
    )?;
    assert!(wrong.is_err_and(|e| at(&e, "/code") == "format.mismatch"));
    Ok(())
}
