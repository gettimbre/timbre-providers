//! Loopback redirect URIs from the host and pasted callback URLs.

use crate::mock_server::MockSpotify;
use crate::{ok, s, spawn};
use serde_json::{Value, json};

fn begin(
    p: &mut crate::ipc::PluginHarness,
    params: &Value,
) -> Result<(String, String, String), String> {
    let begin = ok(p.rpc("account.begin_link", None, params)?)?;
    let url =
        url::Url::parse(s(Some(&begin), "url").ok_or("no url")?).map_err(|e| e.to_string())?;
    let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    Ok((
        q.get("redirect_uri").cloned().unwrap_or_default(),
        q.get("state").cloned().unwrap_or_default(),
        q.get("code_challenge").cloned().unwrap_or_default(),
    ))
}

#[test]
fn host_loopback_redirect_is_reused_in_the_token_exchange() -> Result<(), String> {
    let server = MockSpotify::start()?;
    let mut p = spawn(&server)?;
    let host_uri = "http://127.0.0.1:43821/callback";
    let (redirect, state, challenge) = begin(
        &mut p,
        &json!({ "method": "oauth_loopback", "redirect_uri": host_uri }),
    )?;
    assert_eq!(redirect, host_uri);
    *server
        .stats
        .expected_challenge
        .lock()
        .map_err(|e| e.to_string())? = Some(challenge);

    let pasted = format!("{host_uri}?code=mock-code&state={state}");
    let done = ok(p.rpc(
        "account.complete_link",
        None,
        &json!({ "method": "paste_secret", "secret": pasted }),
    )?)?;
    assert_eq!(s(Some(&done), "account_id"), Some("sp-mockuser"));

    let (fallback, _, _) = begin(
        &mut p,
        &json!({ "redirect_uri": "https://evil.invalid/callback" }),
    )?;
    assert_eq!(fallback, "http://127.0.0.1:8898/callback");
    let seen = server
        .stats
        .redirects
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    assert_eq!(seen, [host_uri]);
    Ok(())
}
