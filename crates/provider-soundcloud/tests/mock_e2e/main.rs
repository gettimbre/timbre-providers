//! End-to-end mock integration and `timbre-plugin-conformance` verification for
//! `provider-soundcloud` (zero copyrighted URLs or external network access).

mod audit;
mod conformance;
mod discovery;
mod discovery_mock;
mod fixtures;
mod ipc;
mod mock_server;
mod streaming;

use ipc::PluginHarness;
use mock_server::{MockScServer, PRIVATE_SECRET, VALID_OAUTH_TOKEN};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use timbre_provider_sdk::AccountContext;

pub(crate) fn spawn_for(server: &MockScServer) -> Result<PluginHarness, String> {
    let base = server.base_url();
    PluginHarness::spawn(&[
        ("TIMBRE_SC_API_BASE", &base),
        ("TIMBRE_SC_WEB_BASE", &base),
        ("TIMBRE_SC_ART_BASE", "https://i1.sndcdn.com"),
    ])
}

pub(crate) fn demo_account() -> AccountContext {
    AccountContext {
        id: "sc-42".to_owned(),
        version: 1,
        credential: VALID_OAUTH_TOKEN.to_owned(),
    }
}

#[test]
fn search_fetch_art_and_stub_playlist_hydration() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    assert_eq!(plugin.hello.provider_id, "soundcloud");

    let search = plugin
        .rpc(
            "search",
            None,
            &json!({ "query": "ambient", "kinds": ["track"], "limit": 10, "offset": 0 }),
        )?
        .map_err(|e| format!("search err: {e}"))?;
    let items = search
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing search items".to_owned())?;
    assert_eq!(items.len(), 3);
    assert_eq!(server.stats.asset_fetches.load(Ordering::Relaxed), 1);

    let first = items.first().ok_or_else(|| "empty items".to_owned())?;
    let native = first.get("native").and_then(Value::as_str).unwrap_or("");
    assert_eq!(native, "t.101");
    assert!(!native.contains(':'));
    assert_eq!(
        first.get("art_key").and_then(Value::as_str),
        Some("artworks-00012345-abcd")
    );
    assert_eq!(
        first.get("art_url").and_then(Value::as_str),
        Some("https://i1.sndcdn.com/artworks-00012345-abcd-t500x500.jpg")
    );

    // Track 102 uses default_avatar_large.png -> no art_key.
    let second = items.get(1).ok_or_else(|| "missing item 1".to_owned())?;
    assert_eq!(second.get("art_key"), None);

    // art.url resolves safe keys and rejects traversal.
    let art_ok = plugin
        .rpc(
            "art.url",
            None,
            &json!({ "art_key": "artworks-00012345-abcd" }),
        )?
        .map_err(|e| format!("art.url err: {e}"))?;
    assert_eq!(
        art_ok.get("url").and_then(Value::as_str),
        Some("https://i1.sndcdn.com/artworks-00012345-abcd-t500x500.jpg")
    );
    let art_bad = plugin.rpc("art.url", None, &json!({ "art_key": "../evil" }))?;
    assert!(art_bad.is_err());

    // Hydrate 60-track playlist (5 full + 55 stubs including deleted 9999).
    let page = plugin
        .rpc(
            "collection_items",
            None,
            &json!({ "native": "pl.501", "limit": 60, "offset": 0 }),
        )?
        .map_err(|e| format!("collection_items err: {e}"))?;
    let pl_items = page
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing playlist items".to_owned())?;
    assert_eq!(pl_items.len(), 59);
    assert_eq!(server.stats.batch_fetches.load(Ordering::Relaxed), 2);
    assert_eq!(
        pl_items
            .first()
            .and_then(|v| v.get("native"))
            .and_then(Value::as_str),
        Some("t.1000")
    );
    assert_eq!(
        pl_items
            .last()
            .and_then(|v| v.get("native"))
            .and_then(Value::as_str),
        Some("t.1058")
    );
    Ok(())
}

#[test]
fn locate_ranking_variant_pins_expiry_and_unavailability() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    // Track 101 prefers HLS AAC-LC (served via timed) over HE-AAC, progressive MP3, HLS MP3, and encrypted HLS.
    let loc_101 = plugin
        .rpc("locate", None, &json!({ "native": "t.101" }))?
        .map_err(|e| format!("locate 101 err: {e}"))?;
    let timed = loc_101
        .get("timed")
        .ok_or_else(|| format!("expected timed locator, got {loc_101}"))?;
    assert_eq!(
        timed.get("variant").and_then(Value::as_str),
        Some("hls_aac_160")
    );
    assert_eq!(timed.get("container").and_then(Value::as_str), Some("fmp4"));
    assert!(
        timed
            .get("expires_at_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 1_700_000_000_000
    );

    // Pinning hls_mp3_128 forces HLS MP3 on track 101; bogus pin fails format.mismatch.
    let pinned = plugin
        .rpc(
            "locate",
            None,
            &json!({ "native": "t.101", "variant": "hls_mp3_128" }),
        )?
        .map_err(|e| format!("pinned err: {e}"))?;
    assert_eq!(
        pinned
            .get("timed")
            .and_then(|h| h.get("variant"))
            .and_then(Value::as_str),
        Some("hls_mp3_128")
    );
    let bad_pin = plugin.rpc(
        "locate",
        None,
        &json!({ "native": "t.101", "variant": "bogus" }),
    )?;
    let bad_err = bad_pin
        .err()
        .ok_or_else(|| "expected format.mismatch".to_owned())?;
    assert_eq!(
        bad_err.get("code").and_then(Value::as_str),
        Some("format.mismatch")
    );

    // Fallback track 102 -> HLS MP3 (timed); track 103 -> Progressive MP3 (http).
    let loc_102 = plugin
        .rpc("locate", None, &json!({ "native": "t.102" }))?
        .map_err(|e| format!("locate 102 err: {e}"))?;
    assert_eq!(
        loc_102
            .get("timed")
            .and_then(|h| h.get("container"))
            .and_then(Value::as_str),
        Some("mp3")
    );
    let loc_103 = plugin
        .rpc("locate", None, &json!({ "native": "t.103" }))?
        .map_err(|e| format!("locate 103 err: {e}"))?;
    assert_eq!(
        loc_103
            .get("http")
            .and_then(|h| h.get("variant"))
            .and_then(Value::as_str),
        Some("prog_mp3_128")
    );

    // Private track preserves secret_token across /tracks and /media.
    let loc_priv = plugin
        .rpc(
            "locate",
            None,
            &json!({ "native": format!("t.107.{PRIVATE_SECRET}") }),
        )?
        .map_err(|e| format!("locate priv err: {e}"))?;
    assert!(loc_priv.get("timed").is_some());

    // Closed unavailability classifications.
    for (native, expected_code) in [
        ("t.104", "unavailable.preview_only"),
        ("t.105", "unavailable.geo"),
        ("t.106", "unavailable.drm"),
    ] {
        let res = plugin.rpc("locate", None, &json!({ "native": native }))?;
        let err = res
            .err()
            .ok_or_else(|| format!("expected {expected_code} for {native}"))?;
        assert_eq!(err.get("code").and_then(Value::as_str), Some(expected_code));
    }
    Ok(())
}

#[test]
fn rate_limit_recovery_and_client_id_rotation() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    let search = plugin
        .rpc(
            "search",
            None,
            &json!({ "query": "rate_limit", "limit": 5 }),
        )?
        .map_err(|e| format!("rate_limit search failed: {e}"))?;
    assert_eq!(server.stats.rate_limit_hits.load(Ordering::Relaxed), 1);
    assert!(
        search
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    );

    // Track 108 rejects initial client_id with 401 -> plugin re-scrapes v2 and succeeds.
    let loc = plugin
        .rpc("locate", None, &json!({ "native": "t.108" }))?
        .map_err(|e| format!("rotated locate failed: {e}"))?;
    assert!(loc.get("timed").is_some());
    assert!(server.stats.asset_fetches.load(Ordering::Relaxed) >= 2);
    Ok(())
}

#[test]
fn expired_user_token_rotates_client_id_once_per_window() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    let expired = AccountContext {
        credential: "expired-oauth-token".to_owned(),
        ..demo_account()
    };

    for _ in 0..3 {
        let err = plugin
            .rpc("locate", Some(&expired), &json!({ "native": "t.101" }))?
            .err()
            .ok_or_else(|| "expected the expired token to be rejected".to_owned())?;
        assert_eq!(
            err.get("code").and_then(Value::as_str),
            Some("auth.unauthorized")
        );
    }
    // Initial scrape plus one cooldown-gated rotation.
    assert_eq!(server.stats.asset_fetches.load(Ordering::Relaxed), 2);

    plugin
        .rpc("locate", None, &json!({ "native": "t.101" }))?
        .map_err(|e| format!("anonymous locate failed: {e}"))?;
    assert_eq!(server.stats.asset_fetches.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn stale_client_id_recovers_for_a_linked_user() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;
    let loc = plugin
        .rpc(
            "locate",
            Some(&demo_account()),
            &json!({ "native": "t.108" }),
        )?
        .map_err(|e| format!("linked locate with stale client_id failed: {e}"))?;
    assert!(loc.get("timed").is_some());
    assert_eq!(server.stats.asset_fetches.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn byoc_link_collections_and_mixed_likes() -> Result<(), String> {
    let server = MockScServer::start()?;
    let mut plugin = spawn_for(&server)?;

    let unlinked = plugin.rpc("collections", None, &json!({ "limit": 10 }))?;
    let unlinked_err = unlinked
        .err()
        .ok_or_else(|| "expected auth.required".to_owned())?;
    assert_eq!(
        unlinked_err.get("code").and_then(Value::as_str),
        Some("auth.required")
    );

    let begin = plugin
        .rpc("account.begin_link", None, &json!({}))?
        .map_err(|e| format!("begin_link err: {e}"))?;
    assert_eq!(
        begin.get("kind").and_then(Value::as_str),
        Some("token_prompt")
    );

    let complete = plugin
        .rpc(
            "account.complete_link",
            None,
            &json!({ "method": "browser_session", "secret": format!("oauth_token={VALID_OAUTH_TOKEN}") }),
        )?
        .map_err(|e| format!("complete_link err: {e}"))?;
    assert_eq!(
        complete.get("display").and_then(Value::as_str),
        Some("demo_user")
    );
    assert_eq!(
        complete.get("credential").and_then(Value::as_str),
        Some(VALID_OAUTH_TOKEN)
    );

    let acct = demo_account();
    let cols = plugin
        .rpc(
            "collections",
            Some(&acct),
            &json!({ "limit": 10, "offset": 0 }),
        )?
        .map_err(|e| format!("collections err: {e}"))?;
    let col_items = cols
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing collections".to_owned())?;
    assert_eq!(col_items.len(), 2);
    assert_eq!(
        col_items
            .first()
            .and_then(|v| v.get("native"))
            .and_then(Value::as_str),
        Some("pl.likes")
    );

    let likes = plugin
        .rpc(
            "collection_items",
            Some(&acct),
            &json!({ "native": "pl.likes", "limit": 10 }),
        )?
        .map_err(|e| format!("likes err: {e}"))?;
    let like_tracks = likes
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing likes".to_owned())?;
    assert_eq!(like_tracks.len(), 5);
    Ok(())
}
