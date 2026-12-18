//! `locate` (pinned `http` and `proxied`), byte-exact `read`, URL refresh,
//! closed unavailability codes and the `yt-dlp` fallback.

use crate::fixtures::{
    AUDIO_SIZE, V_AGE, V_BOT, V_BUCKET, V_CIPHER, V_GEO, V_GONE, V_OK, V_PREM, audio,
};
use crate::mock_server::MockYtm;
use crate::{GOOD_COOKIE, account, code, fake_ytdlp, ok, spawn};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

#[test]
fn http_locator_prefers_opus_and_honours_variant_pins() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let t = json!({ "native": format!("t.{V_OK}") });
    let loc = ok(p.rpc("locate", None, &t)?)?;
    let http = loc
        .get("http")
        .ok_or_else(|| format!("expected http: {loc}"))?;
    assert_eq!(http.get("format"), Some(&json!("opus_webm_160")));
    assert_eq!(http.get("variant"), Some(&json!("251")));
    assert_eq!(http.get("container"), Some(&json!("webm")));
    assert_eq!(http.get("size"), Some(&json!(AUDIO_SIZE)));
    assert_eq!(http.get("duration_ms"), Some(&json!(201_000)));
    assert_eq!(
        http.get("expires_at_ms"),
        Some(&json!(4_102_444_800_000_u64))
    );
    assert!(
        http.get("url")
            .and_then(Value::as_str)
            .is_some_and(|u| u.contains("itag=251"))
    );

    let aac = json!({ "native": format!("t.{V_OK}"), "accept": [{ "container": "mp4", "codec": "aac" }] });
    let loc = ok(p.rpc("locate", None, &aac)?)?;
    assert_eq!(loc.pointer("/http/format"), Some(&json!("aac_m4a_128")));
    let pinned = json!({ "native": format!("t.{V_OK}"), "variant": "140" });
    assert_eq!(
        ok(p.rpc("locate", None, &pinned)?)?.pointer("/http/variant"),
        Some(&json!("140"))
    );
    let gone = json!({ "native": format!("t.{V_OK}"), "variant": "774" });
    assert_eq!(
        code(p.rpc("locate", None, &gone)?),
        Some("format.mismatch".into())
    );
    Ok(())
}

#[test]
fn proxied_reads_are_byte_exact_and_refresh_expired_urls() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "proxied", false, &[])?;
    let t = format!("t.{V_OK}");
    let loc = ok(p.rpc("locate", None, &json!({ "native": t }))?)?;
    assert_eq!(loc.pointer("/proxied/size"), Some(&json!(AUDIO_SIZE)));
    let data = audio();
    for (start, len) in [(0_usize, 1_usize), (1, 70_000), (262_143, 3), (599_990, 50)] {
        let got = ok(p.read(
            None,
            &json!({ "native": t, "offset": start, "len": len, "format": "opus_webm_160" }),
        )?)?;
        assert_eq!(
            Some(got.as_slice()),
            data.get(start..(start + len).min(AUDIO_SIZE)),
            "{start}+{len}"
        );
    }
    let players = server.stats.player_calls.load(Ordering::Relaxed);
    server
        .stats
        .expire_next_media
        .store(true, Ordering::Relaxed);
    let again = ok(p.read(None, &json!({ "native": t, "offset": 10, "len": 10 }))?)?;
    assert_eq!(Some(again.as_slice()), data.get(10..20));
    assert_eq!(
        server.stats.player_calls.load(Ordering::Relaxed),
        players + 1,
        "403 re-resolves once"
    );
    let wrong = p.read(None, &json!({ "native": t, "format": "opus_webm_999" }))?;
    assert_eq!(
        code(wrong.map(|_| Value::Null)),
        Some("format.mismatch".into())
    );
    assert!(
        p.read(None, &json!({ "native": t, "offset": AUDIO_SIZE + 1 }))?
            .is_err()
    );
    Ok(())
}

#[test]
fn a_resolved_stream_is_not_shared_with_another_account() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "proxied", false, &[])?;
    let t = format!("t.{V_OK}");
    let range = json!({ "native": t, "offset": 0, "len": 4, "format": "opus_webm_160" });
    let alice = account(GOOD_COOKIE);
    let bob = AccountContext {
        id: "ytm-other".into(),
        version: 1,
        credential: "SAPISID=other".into(),
    };
    ok(p.read(Some(&alice), &range)?)?;
    let after_alice = server.stats.player_calls.load(Ordering::Relaxed);
    ok(p.read(Some(&alice), &range)?)?;
    assert_eq!(
        server.stats.player_calls.load(Ordering::Relaxed),
        after_alice,
        "same account reuses its resolution"
    );
    ok(p.read(Some(&bob), &range)?)?;
    assert_eq!(
        server.stats.player_calls.load(Ordering::Relaxed),
        after_alice + 1,
        "another account resolves on its own"
    );
    ok(p.read(None, &range)?)?;
    assert_eq!(
        server.stats.player_calls.load(Ordering::Relaxed),
        after_alice + 2
    );
    Ok(())
}

#[test]
fn unavailable_videos_map_to_closed_codes() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    for (v, expected) in [
        (V_GEO, "unavailable.geo"),
        (V_PREM, "unavailable.preview_only"),
        (V_GONE, "unavailable.removed"),
        (V_AGE, "auth.required"),
        (V_BOT, "upstream.bot_check"),
        (V_CIPHER, "upstream.cipher"),
    ] {
        let r = p.rpc("locate", None, &json!({ "native": format!("t.{v}") }))?;
        assert_eq!(code(r), Some(expected.to_owned()), "{v}");
    }
    Ok(())
}

#[test]
fn a_visitor_without_plain_urls_is_replaced_and_a_good_one_kept() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let t = json!({ "native": format!("t.{V_BUCKET}") });
    for calls in [2, 3, 4] {
        let loc = ok(p.rpc("locate", None, &t)?)?;
        assert_eq!(loc.pointer("/http/variant"), Some(&json!("251")));
        assert_eq!(server.stats.player_calls.load(Ordering::Relaxed), calls);
    }
    assert_eq!(
        server.stats.new_player_visitors.load(Ordering::Relaxed),
        2,
        "later calls reuse the visitor that got URLs"
    );
    Ok(())
}

#[test]
fn a_configured_visitor_is_never_replaced() -> Result<(), String> {
    let server = MockYtm::start()?;
    let env = [("TIMBRE_YTM_VISITOR_DATA", "CgtTeW50aFBpbm5lZA")];
    let mut p = spawn(&server, "http", false, &env)?;
    let t = json!({ "native": format!("t.{V_BUCKET}") });
    assert_eq!(
        code(p.rpc("locate", None, &t)?),
        Some("upstream.cipher".into())
    );
    assert_eq!(server.stats.player_calls.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn ytdlp_fallback_runs_through_the_sdk_spawner() -> Result<(), String> {
    if fake_ytdlp().is_none() {
        return Err("fake_ytdlp example not built; run `cargo test` for the whole package".into());
    }
    let server = MockYtm::start()?;
    let log = std::env::temp_dir().join(format!("ytm-fake-ytdlp-{}.log", std::process::id()));
    let log_s = log.display().to_string();
    let mut p = spawn(
        &server,
        "http",
        true,
        &[
            ("FAKE_YTDLP_LOG", &log_s),
            ("TIMBRE_YTM_PO_TOKEN", "synthetic-po"),
        ],
    )?;
    for v in [V_CIPHER, V_BOT] {
        let loc = ok(p.rpc("locate", None, &json!({ "native": format!("t.{v}") }))?)?;
        let http = loc
            .get("http")
            .ok_or_else(|| format!("expected http: {loc}"))?;
        assert_eq!(http.get("format"), Some(&json!("opus_webm_160")), "{v}");
        assert_eq!(
            http.pointer("/headers/User-Agent"),
            Some(&json!("fake-ytdlp"))
        );
        assert!(http.pointer("/headers/Accept").is_none());
    }
    let logged = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&log);
    let (args, stdin) = logged
        .split_once("\n--stdin--\n")
        .ok_or_else(|| format!("unexpected log: {logged}"))?;
    assert!(!args.contains("synthetic-po"), "{args}");
    assert!(
        stdin.contains("youtube:po_token=web_music.gvs+synthetic-po"),
        "{stdin}"
    );
    assert!(args.lines().any(|l| l == "--"));
    for v in [V_GEO, V_GONE] {
        let r = p.rpc("locate", None, &json!({ "native": format!("t.{v}") }))?;
        assert!(
            code(r).is_some_and(|c| c.starts_with("unavailable.")),
            "{v}"
        );
    }
    Ok(())
}
