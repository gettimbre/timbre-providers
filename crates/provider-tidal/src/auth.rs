//! OAuth 2.0 device authorization: `device_authorization` for the user code,
//! one `token` poll per `account.complete_link`, user lookup via `/sessions`.

use crate::client::{Method, SCOPE, TidalClient, TokenResponse, status_error};
use crate::codes;
use crate::model::text;
use crate::token::Credential;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| text(v, &format!("/{k}")))
}

pub(crate) fn begin_link(client: &TidalClient) -> Result<Value, PluginError> {
    let (status, body) = client.auth_post("device_authorization", &[("scope", SCOPE)])?;
    if !(200..300).contains(&status) {
        return Err(status_error(status, None));
    }
    let decode = || {
        PluginError::new(
            codes::UPSTREAM_DECODE,
            "TIDAL device reply unreadable",
            true,
        )
        .with_status(502)
    };
    let device = field(&body, &["deviceCode", "device_code"]).ok_or_else(decode)?;
    let user_code = field(&body, &["userCode", "user_code"]).ok_or_else(decode)?;
    let url = field(
        &body,
        &[
            "verificationUriComplete",
            "verification_uri_complete",
            "verificationUri",
            "verification_uri",
        ],
    )
    .ok_or_else(decode)?;
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    let expires = body
        .get("expiresIn")
        .or_else(|| body.get("expires_in"))
        .and_then(Value::as_u64)
        .unwrap_or(300);
    Ok(json!({
        "kind": "device_code", "verification_url": url, "user_code": user_code,
        "expires_in_secs": expires, "poll_token": device
    }))
}

fn poll_error(status: u16, body: &Value) -> PluginError {
    match body.get("error").and_then(Value::as_str).unwrap_or("") {
        "authorization_pending" => PluginError::auth_pending(),
        "slow_down" => PluginError::auth_slow_down(),
        "expired_token" => PluginError::new(
            codes::AUTH_EXPIRED,
            "the device code expired; start linking again",
            false,
        )
        .with_status(410),
        "access_denied" => {
            PluginError::new(codes::AUTH_DENIED, "the link request was declined", false)
                .with_status(403)
        }
        "invalid_grant" | "invalid_client" | "unauthorized_client" => PluginError::new(
            codes::AUTH_UNAUTHORIZED,
            "TIDAL refused the device code or client id",
            false,
        )
        .with_status(401),
        _ => status_error(status, None),
    }
}

fn display_of(user: &Value) -> Option<String> {
    field(user, &["username", "nickname", "firstName", "fullName"]).map(str::to_owned)
}

pub(crate) fn complete_link(client: &TidalClient, params: &Value) -> Result<Value, PluginError> {
    let device = params
        .get("secret")
        .or_else(|| params.get("poll_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .ok_or_else(|| PluginError::invalid_request("missing device code"))?;
    let (status, body) = client.auth_post(
        "token",
        &[
            ("device_code", device),
            ("grant_type", DEVICE_GRANT),
            ("scope", SCOPE),
        ],
    )?;
    if !(200..300).contains(&status) {
        return Err(poll_error(status, &body));
    }
    let grant: TokenResponse = serde_json::from_value(body.clone()).map_err(|_| {
        PluginError::new(codes::UPSTREAM_DECODE, "TIDAL token reply unreadable", true)
            .with_status(502)
    })?;
    let mut cred = Credential::from_grant(&grant, None)?;
    let mut user = body.get("user").cloned().unwrap_or(Value::Null);
    if cred.user_id.is_empty() || cred.country.is_none() {
        let session = client
            .call(Method::Get, "/sessions", &[], &[], &[], &cred.access)?
            .body;
        if cred.user_id.is_empty() {
            cred.user_id = session
                .get("userId")
                .map(|v| v.to_string().trim_matches('"').to_owned())
                .filter(|s| !s.is_empty() && s != "null")
                .ok_or_else(|| {
                    PluginError::new(codes::UPSTREAM_DECODE, "TIDAL returned no user id", true)
                        .with_status(502)
                })?;
        }
        if cred.country.is_none() {
            cred.country = text(&session, "/countryCode").map(str::to_ascii_uppercase);
        }
        if user.is_null() {
            user = session;
        }
    }
    let account_id = format!("tidal-{}", cred.user_id);
    Ok(json!({
        "account_id": account_id,
        "display": display_of(&user).unwrap_or_else(|| account_id.clone()),
        "generation": 1,
        "credential": cred.encode()?
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_errors_map_to_closed_codes() {
        let pending = poll_error(400, &json!({ "error": "authorization_pending" }));
        assert_eq!(
            (pending.code.as_str(), pending.retryable),
            ("auth_pending", true)
        );
        let slow = poll_error(400, &json!({ "error": "slow_down" }));
        assert_eq!((slow.code.as_str(), slow.status), ("auth_slow_down", 409));
        assert_eq!(
            poll_error(400, &json!({ "error": "expired_token" })).status,
            410
        );
        assert_eq!(
            poll_error(400, &json!({ "error": "access_denied" })).code,
            "auth.denied"
        );
        assert_eq!(
            display_of(&json!({ "firstName": "Kim" })).as_deref(),
            Some("Kim")
        );
    }
}
