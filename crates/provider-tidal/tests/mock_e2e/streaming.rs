//! `locate` / `read`: BTS and DASH manifests, segmented proxied reads, DRM,
//! previews, quality pins and stream URL refresh.

use crate::fixtures::{SEG_INIT, SEG_LEN, UNENTITLED_ACCESS, media, media_size};
use crate::mock_server::MockTidal;
use crate::{account, at, code, credential, ok, spawn};
use serde_json::json;
use std::sync::atomic::Ordering;

#[test]
fn http_locators_from_bts_and_single_file_dash() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let hi = ok(p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2003", "accept": [] }),
    )?)?;
    let base = server.base();
    assert_eq!(
        at(&hi, "/http/url"),
        format!("{base}/media/2003/HI_RES_LOSSLESS/full?token=synthetic")
    );
    assert_eq!(at(&hi, "/http/format"), "hi_res_lossless");
    assert_eq!(at(&hi, "/http/variant"), "hi_res_lossless");
    assert_eq!(at(&hi, "/http/codec"), "flac");
    assert_eq!(at(&hi, "/http/container"), "flac");
    assert_eq!(at(&hi, "/http/bit_depth"), 24);
    assert_eq!(at(&hi, "/http/sample_rate"), 192_000);
    assert!(at(&hi, "/http/expires_at_ms").as_u64().is_some());

    let cd = ok(p.rpc("locate", Some(&a), &json!({ "native": "t.2002" }))?)?;
    assert_eq!(
        at(&cd, "/http/url"),
        format!("{base}/media/2002/LOSSLESS/full?token=synthetic")
    );
    assert_eq!(at(&cd, "/http/container"), "mp4");
    assert_eq!(at(&cd, "/http/bit_depth"), 16);
    assert_eq!(at(&cd, "/http/duration_ms"), 200_000);

    let aac = ok(p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2001", "accept": [{ "codec": "aac" }] }),
    )?)?;
    assert_eq!(at(&aac, "/http/codec"), "aac");
    assert_eq!(at(&aac, "/http/container"), "mp4");
    assert_eq!(at(&aac, "/http/format"), "high");
    assert_eq!(at(&aac, "/http/bit_depth"), serde_json::Value::Null);
    Ok(())
}

#[test]
fn segmented_dash_is_proxied_and_byte_exact() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    let loc = ok(p.rpc("locate", Some(&a), &json!({ "native": "t.2001" }))?)?;
    let size = media_size("HI_RES_LOSSLESS");
    assert_eq!(at(&loc, "/proxied/size"), size);
    assert_eq!(at(&loc, "/proxied/format"), "hi_res_lossless");
    assert_eq!(at(&loc, "/proxied/container"), "mp4");
    assert_eq!(at(&loc, "/proxied/sample_rate"), 96_000);
    assert_eq!(at(&loc, "/proxied/bit_depth"), 24);
    let full = media(2001, "HI_RES_LOSSLESS");
    let start = SEG_INIT + SEG_LEN - 500;
    let read = |p: &mut crate::ipc::PluginHarness, offset: usize, len: usize| {
        p.read(Some(&a), &json!({ "native": "t.2001", "format": "hi_res_lossless", "offset": offset, "len": len }))
    };
    let window = ok(read(&mut p, start, SEG_LEN + 1_000)?)?;
    assert_eq!(
        window.as_slice(),
        full.get(start..start + SEG_LEN + 1_000).ok_or("slice")?
    );
    let head = ok(read(&mut p, 0, SEG_INIT + 10)?)?;
    assert_eq!(head.as_slice(), full.get(..SEG_INIT + 10).ok_or("slice")?);
    let all = ok(p.read(
        Some(&a),
        &json!({ "native": "t.2001", "format": "hi_res_lossless" }),
    )?)?;
    assert_eq!(all, full);
    let calls = server.stats.playback_calls.load(Ordering::Relaxed);
    assert_eq!(calls, 1, "manifest and segment sizes are cached");
    Ok(())
}

#[test]
fn cached_stream_urls_stay_with_the_account_that_resolved_them() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "proxied", &[])?;
    let params =
        json!({ "native": "t.2001", "format": "hi_res_lossless", "offset": 0, "len": 100 });
    let full = media(2001, "HI_RES_LOSSLESS");
    let a = account();
    assert_eq!(
        ok(p.read(Some(&a), &params)?)?.as_slice(),
        full.get(..100).ok_or("slice")?
    );
    let other = timbre_provider_sdk::AccountContext {
        id: "tidal-88".into(),
        version: 1,
        credential: credential(UNENTITLED_ACCESS, "rt-other", 4_102_444_800_000),
    };
    let before = server.stats.playback_calls.load(Ordering::Relaxed);
    let denied = p.read(Some(&other), &params)?;
    assert!(denied.is_err(), "account B must not reuse A's signed URLs");
    assert_eq!(
        server.stats.playback_calls.load(Ordering::Relaxed),
        before + 1
    );
    assert_eq!(
        ok(p.read(Some(&a), &params)?)?.as_slice(),
        full.get(..100).ok_or("slice")?
    );
    assert_eq!(
        server.stats.playback_calls.load(Ordering::Relaxed),
        before + 1
    );
    Ok(())
}

#[test]
fn proxied_delivery_reads_bts_and_refreshes_expired_urls() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "proxied", &[])?;
    let a = account();
    let loc = ok(p.rpc("locate", Some(&a), &json!({ "native": "t.2003" }))?)?;
    assert_eq!(at(&loc, "/proxied/size"), media_size("HI_RES_LOSSLESS"));
    assert_eq!(at(&loc, "/proxied/url"), serde_json::Value::Null);
    let full = media(2003, "HI_RES_LOSSLESS");
    let params =
        json!({ "native": "t.2003", "format": "hi_res_lossless", "offset": 1000, "len": 70_000 });
    assert_eq!(
        ok(p.read(Some(&a), &params)?)?.as_slice(),
        full.get(1000..71_000).ok_or("slice")?
    );
    let before = server.stats.playback_calls.load(Ordering::Relaxed);
    server
        .stats
        .expire_next_media
        .store(true, Ordering::Relaxed);
    assert_eq!(
        ok(p.read(Some(&a), &params)?)?.as_slice(),
        full.get(1000..71_000).ok_or("slice")?
    );
    assert_eq!(
        server.stats.playback_calls.load(Ordering::Relaxed),
        before + 1
    );
    Ok(())
}

#[test]
fn drm_preview_and_pins_are_closed_errors() -> Result<(), String> {
    let server = MockTidal::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let a = account();
    for (track, want) in [
        ("t.2005", "unavailable.drm"),
        ("t.2006", "unavailable.drm"),
        ("t.2004", "unavailable.preview_only"),
    ] {
        let r = p.rpc("locate", Some(&a), &json!({ "native": track }))?;
        let err = r.clone().err().unwrap_or_default();
        assert_eq!(code(r).as_deref(), Some(want), "{track}");
        assert_eq!(at(&err, "/status"), 409);
    }
    let pinned = p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2002", "variant": "hi_res_lossless" }),
    )?;
    assert_eq!(code(pinned).as_deref(), Some("format.mismatch"));
    let unknown = p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2002", "variant": "mqa" }),
    )?;
    assert_eq!(code(unknown).as_deref(), Some("format.mismatch"));
    let pin_ok = ok(p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2002", "variant": "lossless" }),
    )?)?;
    assert_eq!(at(&pin_ok, "/http/variant"), "lossless");
    let low = ok(p.rpc(
        "locate",
        Some(&a),
        &json!({ "native": "t.2007", "variant": "low" }),
    )?)?;
    assert_eq!(at(&low, "/http/bitrate_kbps"), 96);
    let gone = p.rpc("locate", Some(&a), &json!({ "native": "t.9999" }))?;
    assert_eq!(code(gone).as_deref(), Some("not_found"));
    Ok(())
}
