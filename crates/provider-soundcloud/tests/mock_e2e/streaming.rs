//! Mock end-to-end streaming regressions for `provider-soundcloud`:
//! - intact fMP4 AAC-LC HLS stitching (`init.mp4` + `data000..data003.m4s`),
//! - per-segment recovery from HTTP 503 + truncated `mdat` body on segment 2,
//! - mid-stream manifest refresh on HTTP 403 expired signature on segment 2,
//! - clean `ERR` termination with zero partial-segment corruption on fatal error,
//! - segment-aligned `offset_ms` seeking,
//! - `ID3v2` stripping on HLS MP3,
//! - progressive MP3 preference over HLS MP3 and encrypted-manifest fallback,
//! - structured stderr diagnostics with zero leaked secrets or signed URLs.

use crate::mock_server::{
    MockScServer, VALID_OAUTH_TOKEN, synthetic_fmp4_init, synthetic_fmp4_segment,
    synthetic_mp3_frames,
};
use crate::{demo_account, spawn_for};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

fn expected_full_fmp4() -> Vec<u8> {
    let mut out = synthetic_fmp4_init();
    for i in 0_u8..4 {
        out.extend_from_slice(&synthetic_fmp4_segment(i));
    }
    out
}

#[test]
fn hls_fmp4_recovers_from_503_and_truncated_body_on_mid_track_segment() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    let acct = demo_account();

    let loc = plugin
        .rpc("locate", Some(&acct), &json!({ "native": "t.115" }))?
        .map_err(|e| format!("locate 115 failed: {e}"))?;
    assert_eq!(
        loc.pointer("/timed/variant").and_then(Value::as_str),
        Some("hls_aac_160")
    );
    assert_eq!(
        loc.pointer("/timed/container").and_then(Value::as_str),
        Some("fmp4")
    );

    // Segment 2 returns 503 on attempt 1, truncated mdat on attempt 2, and succeeds on attempt 3.
    let res = plugin.timed_stream(Some(&acct), &json!({ "native": "t.115", "offset_ms": 0 }))?;
    assert!(res.error.is_none(), "unexpected error: {:?}", res.error);
    assert_eq!(
        res.header
            .as_ref()
            .and_then(|h| h.get("actual_start_ms"))
            .and_then(Value::as_u64),
        Some(0)
    );
    assert_eq!(res.bytes, expected_full_fmp4());
    assert_eq!(server.stats.flaky_seg2_hits.load(Ordering::SeqCst), 3);

    // Structured diagnostics logged without secrets or signed URLs.
    let logs = plugin.stderr_text();
    assert!(logs.contains("event=hls_segment_retry"), "{logs}");
    assert!(logs.contains("reason=truncated_body"), "{logs}");
    assert!(!logs.contains("Signature="), "{logs}");
    assert!(!logs.contains("Policy="), "{logs}");
    assert!(!logs.contains("auth-tok"), "{logs}");
    assert!(!logs.contains(VALID_OAUTH_TOKEN), "{logs}");
    Ok(())
}

#[test]
fn hls_fmp4_refreshes_expired_manifest_mid_stream() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    let _loc = plugin
        .rpc("locate", None, &json!({ "native": "t.116" }))?
        .map_err(|e| format!("locate 116 failed: {e}"))?;

    // Segment 2 rejects initial signature with 403 -> plugin re-resolves manifest -> succeeds.
    let res = plugin.timed_stream(None, &json!({ "native": "t.116", "offset_ms": 0 }))?;
    assert!(res.error.is_none(), "unexpected error: {:?}", res.error);
    assert_eq!(res.bytes, expected_full_fmp4());
    assert_eq!(
        server
            .stats
            .expiring_manifest_resolves
            .load(Ordering::SeqCst),
        2
    );
    let logs = plugin.stderr_text();
    assert!(logs.contains("event=hls_manifest_refresh"), "{logs}");
    assert!(!logs.contains("sig-gen-"), "{logs}");
    Ok(())
}

#[test]
fn unrecoverable_truncated_segment_returns_err_without_emitting_partial_segment()
-> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    let res = plugin.timed_stream(None, &json!({ "native": "t.117", "offset_ms": 0 }))?;
    let err = res
        .error
        .ok_or_else(|| "expected stream ERR after exhausting segment retries".to_owned())?;
    assert_eq!(
        err.get("code").and_then(Value::as_str),
        Some("upstream.short_body")
    );
    // Only complete verified segments (init + seg0 + seg1) were emitted; zero
    // truncated bytes from segment 2 ever reached the decoder.
    let mut expected_prefix = synthetic_fmp4_init();
    expected_prefix.extend_from_slice(&synthetic_fmp4_segment(0));
    expected_prefix.extend_from_slice(&synthetic_fmp4_segment(1));
    assert_eq!(res.bytes, expected_prefix);
    assert_eq!(server.stats.broken_seg2_hits.load(Ordering::SeqCst), 4);
    Ok(())
}

#[test]
fn hls_fmp4_seek_and_mp3_id3_stripping() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    // Seek to 12.5 s -> aligns to segment 1 (10_000 ms), prepends init.mp4, streams seg1..seg3.
    let seeked = plugin.timed_stream(None, &json!({ "native": "t.101", "offset_ms": 12_500 }))?;
    assert!(
        seeked.error.is_none(),
        "unexpected seek error: {:?}",
        seeked.error
    );
    assert_eq!(
        seeked
            .header
            .as_ref()
            .and_then(|h| h.get("actual_start_ms"))
            .and_then(Value::as_u64),
        Some(10_000)
    );
    let mut expected_seek = synthetic_fmp4_init();
    for i in 1_u8..4 {
        expected_seek.extend_from_slice(&synthetic_fmp4_segment(i));
    }
    assert_eq!(seeked.bytes, expected_seek);

    // HLS MP3 strips leading ID3v2 timestamp tags cleanly from each segment.
    let mp3 = plugin.timed_stream(None, &json!({ "native": "t.102", "offset_ms": 0 }))?;
    assert!(mp3.error.is_none(), "unexpected mp3 error: {:?}", mp3.error);
    let mut expected_mp3 = synthetic_mp3_frames(0);
    expected_mp3.extend_from_slice(&synthetic_mp3_frames(1));
    assert_eq!(mp3.bytes, expected_mp3);
    Ok(())
}

#[test]
fn prefers_progressive_mp3_over_hls_mp3_and_falls_back_from_encrypted_m3u8() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    // Track 113 offers both HLS MP3 and Progressive MP3 -> progressive HTTP wins.
    let loc_113 = plugin
        .rpc("locate", None, &json!({ "native": "t.113" }))?
        .map_err(|e| format!("locate 113 failed: {e}"))?;
    assert_eq!(
        loc_113.pointer("/http/variant").and_then(Value::as_str),
        Some("prog_mp3_128")
    );
    let fetched = plugin
        .rpc("fetch", None, &json!({ "refs": ["t.113"] }))?
        .map_err(|e| format!("fetch 113 failed: {e}"))?;
    assert_eq!(
        fetched.pointer("/items/0/delivery").and_then(Value::as_str),
        Some("bytes")
    );

    // Track 114's AAC HLS m3u8 carries #EXT-X-KEY -> falls back cleanly to progressive MP3.
    let loc_114 = plugin
        .rpc("locate", None, &json!({ "native": "t.114" }))?
        .map_err(|e| format!("locate 114 failed: {e}"))?;
    assert_eq!(
        loc_114.pointer("/http/variant").and_then(Value::as_str),
        Some("prog_mp3_128")
    );
    Ok(())
}
