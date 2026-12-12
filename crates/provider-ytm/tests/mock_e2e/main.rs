//! End-to-end suite for `provider-ytm` against a local `InnerTube` mock, a
//! ranged media host and a `yt-dlp` test double. No `YouTube` hosts are used.

mod conformance;
mod discovery;
mod fixtures;
mod fixtures_discovery;
mod ipc;
mod library;
mod mock_server;
mod streaming;

use fixtures::{ALBUM, ARTIST, PL_PUBLIC, V_OK};
use ipc::PluginHarness;
use mock_server::MockYtm;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;
use timbre_provider_sdk::{AccountContext, AuthHint};

pub(crate) const GOOD_COOKIE: &str = "HSID=h; SSID=s; SAPISID=good; __Secure-3PAPISID=good";

pub(crate) fn fake_ytdlp() -> Option<PathBuf> {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_provider-ytm"));
    let p = bin
        .parent()?
        .join("examples")
        .join(format!("fake_ytdlp{}", std::env::consts::EXE_SUFFIX));
    p.is_file().then_some(p)
}

pub(crate) fn env_for(server: &MockYtm, delivery: &str, ytdlp: bool) -> Vec<(String, String)> {
    let base = server.base();
    let mut env = vec![
        (
            "TIMBRE_YTM_API_BASE".to_owned(),
            format!("{base}/youtubei/v1"),
        ),
        ("TIMBRE_YTM_ORIGIN".to_owned(), base.clone()),
        ("TIMBRE_YTM_DELIVERY".to_owned(), delivery.to_owned()),
        ("FAKE_YTDLP_MEDIA_BASE".to_owned(), base),
    ];
    match fake_ytdlp().filter(|_| ytdlp) {
        Some(p) => env.push(("TIMBRE_YTDLP_BIN".into(), p.display().to_string())),
        None => env.push(("TIMBRE_YTM_YTDLP".into(), "off".into())),
    }
    env
}

pub(crate) fn spawn(
    server: &MockYtm,
    delivery: &str,
    ytdlp: bool,
    extra: &[(&str, &str)],
) -> Result<PluginHarness, String> {
    let env = env_for(server, delivery, ytdlp);
    let mut pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.extend_from_slice(extra);
    PluginHarness::spawn(&pairs)
}

pub(crate) fn account(cookie: &str) -> AccountContext {
    AccountContext {
        id: "ytm-mockuser".into(),
        version: 1,
        credential: cookie.into(),
    }
}

pub(crate) fn ok<T>(r: Result<T, Value>) -> Result<T, String> {
    r.map_err(|e| format!("plugin error: {e}"))
}

pub(crate) fn code(r: Result<Value, Value>) -> Option<String> {
    r.err()
        .and_then(|e| e.get("code").and_then(Value::as_str).map(str::to_owned))
}

pub(crate) fn natives(v: &Value) -> Vec<String> {
    v.get("items")
        .and_then(Value::as_array)
        .map_or_default(|a| {
            a.iter()
                .filter_map(|i| i.get("native").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
}

pub(crate) fn item<'a>(v: &'a Value, native: &str) -> Option<&'a Value> {
    v.get("items")?
        .as_array()?
        .iter()
        .find(|i| i.get("native").and_then(Value::as_str) == Some(native))
}

#[test]
fn cookie_link_validates_session_and_signs_requests() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    assert_eq!(p.hello.provider_id, "ytm");
    assert!(matches!(
        p.hello.auth_hints.as_slice(),
        [
            AuthHint::BrowserSession {
                allow_embedded_webview: true,
                ..
            },
            AuthHint::PasteSecret { .. }
        ]
    ));
    let begin = ok(p.rpc("account.begin_link", None, &json!({}))?)?;
    assert_eq!(begin.get("kind"), Some(&json!("token_prompt")));
    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "browser_session", "secret": format!("Cookie: {GOOD_COOKIE}") }),
    )?)?;
    assert_eq!(done.get("account_id"), Some(&json!("ytm-mockuser")));
    assert_eq!(done.get("display"), Some(&json!("Mock User")));
    assert_eq!(done.get("credential"), Some(&json!(GOOD_COOKIE)));
    let pasted = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "paste_secret", "secret": GOOD_COOKIE }),
    )?)?;
    assert_eq!(pasted.get("account_id"), Some(&json!("ytm-mockuser")));
    let stale = p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": "SAPISID=stale" }),
    )?;
    assert_eq!(code(stale), Some("auth.unauthorized".into()));
    let junk = p.rpc(
        "account.complete_link",
        None,
        &json!({ "secret": "HSID=only" }),
    )?;
    assert_eq!(code(junk), Some("invalid_request".into()));
    assert_eq!(server.stats.bad_signatures.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn rotated_cookies_go_back_to_the_vault_once() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let cookie = format!("{GOOD_COOKIE}; SIDCC=old; ROTATE=1");
    let acct = account(&cookie);
    ok(p.rpc("search", Some(&acct), &json!({ "query": "synth" }))?)?;
    assert_eq!(p.credential_updates.len(), 1);
    let update = p.credential_updates.first().ok_or("no update")?;
    assert_eq!(update.get("account"), Some(&json!("ytm-mockuser")));
    assert_eq!(update.get("generation"), Some(&json!(2)));
    let rotated = update
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert_eq!(rotated, format!("{GOOD_COOKIE}; SIDCC=rotated; ROTATE=1"));
    let next = AccountContext {
        version: 2,
        ..account(&rotated)
    };
    ok(p.rpc("search", Some(&next), &json!({ "query": "synth" }))?)?;
    assert_eq!(p.credential_updates.len(), 1);
    Ok(())
}

#[test]
fn search_and_fetch_carry_full_metadata() -> Result<(), String> {
    let server = MockYtm::start()?;
    let mut p = spawn(&server, "http", false, &[])?;
    let all = ok(p.rpc("search", None, &json!({ "query": "synth" }))?)?;
    assert_eq!(
        natives(&all),
        [
            format!("t.{V_OK}"),
            format!("al.{ALBUM}"),
            format!("ar.{ARTIST}"),
            format!("pl.{PL_PUBLIC}")
        ]
    );
    let t = item(&all, &format!("t.{V_OK}")).ok_or("no track")?;
    assert_eq!(t.get("album_ref"), Some(&json!(format!("ytm~al.{ALBUM}"))));
    assert_eq!(t.get("album_name"), Some(&json!("Synth Album")));
    assert_eq!(
        t.pointer("/artists/0/id"),
        Some(&json!(format!("ytm~ar.{ARTIST}")))
    );
    assert_eq!(
        t.get("artists").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );
    assert_eq!(t.get("duration_ms"), Some(&json!(201_000)));
    assert_eq!(t.get("explicit"), Some(&json!(true)));
    assert_eq!(t.get("art_key"), Some(&json!(format!("lh3/synth_{V_OK}"))));
    assert_eq!(
        t.get("art_url"),
        Some(&json!(format!(
            "https://lh3.googleusercontent.com/synth_{V_OK}=w1200-h1200-l90-rj"
        )))
    );
    assert_eq!(t.get("scope"), Some(&json!("public")));
    assert_eq!(
        item(&all, &format!("al.{ALBUM}")).and_then(|a| a.get("year")),
        Some(&json!(2024))
    );

    let p1 = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "type": "track", "limit": 2 }),
    )?)?;
    assert_eq!(p1.get("has_more"), Some(&json!(true)));
    let p2 = ok(p.rpc(
        "search",
        None,
        &json!({ "query": "synth", "type": "track", "offset": 2, "limit": 2 }),
    )?)?;
    assert_eq!(natives(&p2), ["t.TrackThr003"]);
    assert_eq!(p2.get("has_more"), Some(&json!(false)));

    let refs = json!({ "refs": [format!("t.{V_OK}"), format!("al.{ALBUM}"), format!("ar.{ARTIST}"), format!("pl.{PL_PUBLIC}"), "al.MPREb_Missing"] });
    let got = ok(p.rpc("fetch", None, &refs)?)?;
    assert_eq!(
        natives(&got),
        [
            format!("t.{V_OK}"),
            format!("al.{ALBUM}"),
            format!("ar.{ARTIST}"),
            format!("pl.{PL_PUBLIC}")
        ]
    );
    let album = item(&got, &format!("al.{ALBUM}")).ok_or("no album")?;
    assert_eq!(album.get("track_count"), Some(&json!(3)));
    assert_eq!(
        album.get("description"),
        Some(&json!("Synthetic description"))
    );
    assert_eq!(
        item(&got, &format!("t.{V_OK}")).and_then(|t| t.get("year")),
        Some(&json!(2024))
    );
    assert_eq!(
        item(&got, &format!("ar.{ARTIST}")).and_then(|a| a.get("title")),
        Some(&json!("Synth Artist"))
    );

    ok(p.rpc("search", None, &json!({ "query": "rate_limit" }))?)?;
    let started = Instant::now();
    let ban = p
        .rpc("search", None, &json!({ "query": "ban" }))?
        .err()
        .ok_or("expected 429")?;
    assert_eq!(ban.get("status").and_then(Value::as_u64), Some(429));
    assert!(started.elapsed().as_secs() < 3);
    Ok(())
}
