//! `locate` and `read`: signed `getFileUrl`, the format ladder, pins,
//! closed unavailability codes and byte-exact proxied windows.

use crate::fixtures::{FREE_TOKEN, GOOD_TOKEN, media, media_size};
use crate::mock_server::MockQobuz;
use crate::{account, at, code, ok, spawn};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

fn locate(
    p: &mut crate::ipc::PluginHarness,
    params: &Value,
) -> Result<Result<Value, Value>, String> {
    p.rpc("locate", Some(&account(GOOD_TOKEN)), params)
}

#[test]
fn http_locate_walks_the_ladder_with_valid_signatures() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let hi = ok(locate(&mut p, &json!({ "native": "t.1001" }))?)?;
    let h = &at(&hi, "/http");
    assert_eq!(at(h, "/format"), "flac_24_192");
    assert_eq!(at(h, "/variant"), "27");
    assert_eq!(at(h, "/codec"), "flac");
    assert_eq!(at(h, "/mime"), "audio/flac");
    assert_eq!(at(h, "/bit_depth"), 24);
    assert_eq!(at(h, "/sample_rate"), 192_000);
    assert_eq!(at(h, "/size"), media_size(27));
    assert_eq!(at(h, "/duration_ms"), 200_000);
    assert_eq!(at(h, "/expires_at_ms"), 4_102_444_800_000_u64);
    assert!(
        at(h, "/url")
            .as_str()
            .is_some_and(|u| u.contains("/media/1001/27"))
    );

    let down = ok(locate(&mut p, &json!({ "native": "t.1002" }))?)?;
    assert_eq!(at(&down, "/http/format"), "flac_24_96");
    assert_eq!(at(&down, "/http/sample_rate"), 96_000);
    let cd = ok(locate(
        &mut p,
        &json!({ "native": "t.1001", "accept": [{ "codec": "flac", "max_bitrate_kbps": 2000 }] }),
    )?)?;
    assert_eq!(at(&cd, "/http/format"), "flac_16_44");
    assert_eq!(at(&cd, "/http/bit_depth"), 16);
    let mp3 = ok(locate(
        &mut p,
        &json!({ "native": "t.1001", "accept": [{ "codec": "mp3" }] }),
    )?)?;
    assert_eq!(at(&mp3, "/http/format"), "mp3_320");
    assert_eq!(at(&mp3, "/http/mime"), "audio/mpeg");
    assert!(at(&mp3, "/http").get("bit_depth").is_none());

    let pinned = ok(locate(
        &mut p,
        &json!({ "native": "t.1001", "variant": "7" }),
    )?)?;
    assert_eq!(at(&pinned, "/http/variant"), "7");
    let gone = locate(&mut p, &json!({ "native": "t.1002", "variant": "27" }))?;
    assert_eq!(code(gone).as_deref(), Some("format.mismatch"));
    assert_eq!(server.stats.bad_signatures.load(Ordering::Relaxed), 0);
    assert!(server.stats.file_url_calls.load(Ordering::Relaxed) >= 6);
    Ok(())
}

#[test]
fn unavailable_tracks_map_to_closed_codes() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "http", &[])?;
    let cases = [
        ("t.1004", "unavailable.preview_only", 409),
        ("t.1005", "unavailable.geo", 451),
        ("t.1006", "unavailable.removed", 409),
    ];
    for (native, want, status) in cases {
        let r = locate(&mut p, &json!({ "native": native }))?;
        let err = r.clone().err().unwrap_or_default();
        assert_eq!(code(r).as_deref(), Some(want), "{native}");
        assert_eq!(at(&err, "/status"), status, "{native}");
    }
    let anon = p.rpc("locate", None, &json!({ "native": "t.1004" }))?;
    assert_eq!(code(anon).as_deref(), Some("auth.required"));
    Ok(())
}

#[test]
fn missing_secret_blocks_streams_but_not_catalog() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "proxied", &["TIMBRE_QOBUZ_APP_SECRET"])?;
    let found = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "kinds": ["track"] }),
    )?)?;
    assert!(
        at(&found, "/items")
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    let r = locate(&mut p, &json!({ "native": "t.1001" }))?;
    let err = r.clone().err().unwrap_or_default();
    assert_eq!(code(r).as_deref(), Some("config_missing"));
    assert_eq!(at(&err, "/status"), 503);
    let read = p.read(
        Some(&account(GOOD_TOKEN)),
        &json!({ "native": "t.1001", "offset": 0, "len": 10 }),
    )?;
    assert_eq!(
        read.err()
            .and_then(|e| at(&e, "/code").as_str().map(str::to_owned))
            .as_deref(),
        Some("config_missing")
    );
    assert_eq!(server.stats.file_url_calls.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn proxied_reads_are_byte_exact_and_refresh_expired_urls() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "proxied", &[])?;
    let acct = account(GOOD_TOKEN);
    let loc = ok(locate(&mut p, &json!({ "native": "t.1002" }))?)?;
    let px = loc.get("proxied").ok_or("proxied locator")?;
    assert_eq!(at(px, "/format"), "flac_24_96");
    assert_eq!(at(px, "/size"), media_size(7));
    assert!(px.get("url").is_none());
    let body = media(1002, 7);
    for (offset, len) in [
        (0_usize, 1000_usize),
        (123_457, 70_001),
        (media_size(7) - 10, 10),
    ] {
        let got = ok(p.read(
            Some(&acct),
            &json!({ "native": "t.1002", "format": "flac_24_96", "offset": offset, "len": len }),
        )?)?;
        assert_eq!(
            Some(got.as_slice()),
            body.get(offset..offset + len),
            "window {offset}+{len}"
        );
    }
    server
        .stats
        .expire_next_media
        .store(true, Ordering::Relaxed);
    let calls = server.stats.file_url_calls.load(Ordering::Relaxed);
    let got = ok(p.read(
        Some(&acct),
        &json!({ "native": "t.1002", "format": "flac_24_96", "offset": 5, "len": 50 }),
    )?)?;
    assert_eq!(Some(got.as_slice()), body.get(5..55));
    assert_eq!(
        server.stats.file_url_calls.load(Ordering::Relaxed),
        calls + 1
    );
    let empty = ok(p.read(
        Some(&acct),
        &json!({ "native": "t.1002", "format": "flac_24_96", "offset": media_size(7), "len": 0 }),
    )?)?;
    assert_eq!(empty, Vec::<u8>::new());
    let past = p.read(Some(&acct), &json!({ "native": "t.1002", "format": "flac_24_96", "offset": media_size(7) + 1, "len": 1 }))?;
    assert_eq!(
        past.err()
            .and_then(|e| at(&e, "/code").as_str().map(str::to_owned))
            .as_deref(),
        Some("invalid_request")
    );
    let pin = p.read(
        Some(&acct),
        &json!({ "native": "t.1003", "format": "flac_24_192", "offset": 0, "len": 1 }),
    )?;
    assert_eq!(
        pin.err()
            .and_then(|e| at(&e, "/code").as_str().map(str::to_owned))
            .as_deref(),
        Some("format.mismatch")
    );
    Ok(())
}

#[test]
fn cached_stream_urls_stay_with_the_account_that_resolved_them() -> Result<(), String> {
    let server = MockQobuz::start()?;
    let mut p = spawn(&server, "proxied", &[])?;
    let window = json!({ "native": "t.1002", "format": "flac_24_96", "offset": 0, "len": 100 });
    let got = ok(p.read(Some(&account(GOOD_TOKEN)), &window)?)?;
    assert_eq!(Some(got.as_slice()), media(1002, 7).get(..100));
    let calls = server.stats.file_url_calls.load(Ordering::Relaxed);

    let other = AccountContext {
        id: "qobuz-7".into(),
        version: 1,
        credential: FREE_TOKEN.into(),
    };
    let refused = p.read(Some(&other), &window)?;
    assert_eq!(
        refused
            .err()
            .and_then(|e| at(&e, "/code").as_str().map(str::to_owned))
            .as_deref(),
        Some("unavailable.preview_only")
    );
    assert_eq!(
        server.stats.file_url_calls.load(Ordering::Relaxed),
        calls + 1
    );

    let again = ok(p.read(Some(&account(GOOD_TOKEN)), &window)?)?;
    assert_eq!(again, got);
    assert_eq!(
        server.stats.file_url_calls.load(Ordering::Relaxed),
        calls + 1
    );
    Ok(())
}
