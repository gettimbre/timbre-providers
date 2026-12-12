//! `locate` -> `proxied` Ogg Vorbis and byte-exact `read` ranges across the
//! 256 KiB chunk grid, plus closed unavailability codes.

use crate::fixtures::{
    AUDIO_SIZE, T_DRM, T_FREE_AUDIO, T_GEO, T_GONE, T_OK, T_PREMIUM, audio_file,
};
use crate::ipc::PluginHarness;
use crate::mock_server::MockSpotify;
use crate::{account, code, live, ok, s, spawn};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

#[test]
fn locate_proxied_ogg_and_byte_exact_reads_across_chunks() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let loc = ok(p.rpc(
        "locate",
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}") }),
    )?)?;
    let px = loc
        .get("proxied")
        .ok_or_else(|| format!("expected proxied: {loc}"))?;
    assert_eq!(
        px.get("size").and_then(Value::as_u64),
        Some(u64::try_from(AUDIO_SIZE - 167).unwrap_or(0))
    );
    assert_eq!(
        (
            s(Some(px), "format"),
            s(Some(px), "codec"),
            s(Some(px), "container")
        ),
        (Some("ogg_vorbis_320"), Some("vorbis"), Some("ogg"))
    );

    let file = audio_file();
    let chunk = 262_144_usize;
    let starts = [
        0,
        1,
        chunk - 168,
        chunk - 167,
        chunk - 166,
        2 * chunk - 200,
        AUDIO_SIZE - 167 - 10,
    ];
    for &start in &starts {
        for len in [1_usize, 4, 1_000, 300_000] {
            let got = ok(p.read(Some(&acct), &json!({ "native": format!("t.{T_OK}"), "offset": start, "len": len, "format": "ogg_vorbis_320" }))?)?;
            let lo = start + 167;
            assert_eq!(
                Some(got.as_slice()),
                file.get(lo..(lo + len).min(AUDIO_SIZE)),
                "start {start} len {len}"
            );
        }
    }
    let head = ok(p.read(
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}"), "offset": 0, "len": 4 }),
    )?)?;
    assert_eq!(head, b"OggS");
    assert!(
        server.stats.audio_ranges.load(Ordering::Relaxed) <= 12,
        "chunk cache bounds upstream range calls"
    );
    let past = p.read(
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}"), "offset": AUDIO_SIZE }),
    )?;
    assert!(past.is_err());
    let pinned = p.read(
        Some(&acct),
        &json!({ "native": format!("t.{T_OK}"), "format": "ogg_vorbis_96" }),
    )?;
    assert_eq!(
        code(pinned.map(|_| Value::Null)),
        Some("format.mismatch".into())
    );

    for (track, expected) in [
        (T_GEO, "unavailable.geo"),
        (T_PREMIUM, "unavailable.preview_only"),
        (T_GONE, "unavailable.removed"),
        (T_DRM, "unavailable.drm"),
        (T_FREE_AUDIO, "unavailable.preview_only"),
    ] {
        let r = p.rpc(
            "locate",
            Some(&acct),
            &json!({ "native": format!("t.{track}") }),
        )?;
        assert_eq!(code(r), Some(expected.to_owned()), "{track}");
    }
    Ok(())
}

#[test]
fn locate_survives_a_rate_limited_web_api() -> Result<(), String> {
    let server = MockSpotify::start()?;
    server
        .stats
        .tracks_rate_limited
        .store(true, Ordering::Relaxed);
    let mut p = spawn(&server)?;
    let loc = ok(p.rpc(
        "locate",
        Some(&live()),
        &json!({ "native": format!("t.{T_OK}") }),
    )?)?;
    let px = loc
        .get("proxied")
        .ok_or_else(|| format!("expected proxied: {loc}"))?;
    assert_eq!(
        px.get("size").and_then(Value::as_u64),
        Some(u64::try_from(AUDIO_SIZE - 167).unwrap_or(0))
    );
    Ok(())
}

fn locate(
    p: &mut PluginHarness,
    acct: &AccountContext,
    track: &str,
) -> Result<Result<Value, Value>, String> {
    p.rpc(
        "locate",
        Some(acct),
        &json!({ "native": format!("t.{track}") }),
    )
}

#[test]
fn a_refused_account_fails_the_next_track_without_asking_upstream() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let acct = live();
    let first = locate(&mut p, &acct, T_FREE_AUDIO)?;
    assert_eq!(code(first), Some("unavailable.preview_only".into()));
    let (audio, lookups) = (
        server.stats.audio_requests.load(Ordering::Relaxed),
        server.stats.single_fetches.load(Ordering::Relaxed),
    );

    let next = locate(&mut p, &acct, T_OK)?;
    assert_eq!(code(next), Some("unavailable.preview_only".into()));
    let read = p.read(Some(&acct), &json!({ "native": format!("t.{T_OK}") }))?;
    assert!(read.is_err());
    assert_eq!(
        server.stats.audio_requests.load(Ordering::Relaxed),
        audio,
        "no audio request for a known refused account"
    );
    assert_eq!(
        server.stats.single_fetches.load(Ordering::Relaxed),
        lookups,
        "no Web API track lookup for a known refused account"
    );

    let relinked = account("at-linked", "rt-1", 4_102_444_800_000, 2);
    ok(locate(&mut p, &relinked, T_OK)?)?;
    Ok(())
}
