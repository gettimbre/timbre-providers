//! Loopback redirect URIs and the code a user pastes after signing in.

use crate::codes;
use timbre_provider_sdk::PluginError;

/// Port 4533 belongs to the server, so the desktop client listens here.
/// librespot's client id accepts any loopback port, but only on `/login`.
pub(crate) const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:43821/login";
pub(crate) const REDIRECT_PATH: &str = "/login";

pub(crate) fn is_login_redirect(uri: &str) -> bool {
    is_loopback(uri)
        && url::Url::parse(uri).is_ok_and(|u| u.path() == REDIRECT_PATH && u.query().is_none())
}

pub(crate) fn is_loopback(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else {
        return false;
    };
    let host_ok = matches!(
        u.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(u.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    u.scheme() == "http"
        && host_ok
        && u.port().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.fragment().is_none()
        && uri.len() <= 512
}

/// A bare code, or the whole callback URL with `code` and `state`.
pub(crate) struct Pasted {
    pub(crate) code: String,
    pub(crate) state: Option<String>,
}

impl Pasted {
    pub(crate) fn parse(secret: &str) -> Result<Self, PluginError> {
        let looks_like_url = secret.contains("://") || secret.starts_with('?');
        if !looks_like_url && !secret.contains("code=") {
            return Ok(Self {
                code: secret.to_owned(),
                state: None,
            });
        }
        let query = secret.split_once('?').map_or(secret, |(_, q)| q);
        let query = query.split_once('#').map_or(query, |(q, _)| q);
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => error = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(e) = error {
            return Err(PluginError::new(
                codes::AUTH_DENIED,
                format!("Spotify returned `{e}` instead of a code"),
                false,
            )
            .with_status(403));
        }
        let code = code
            .filter(|c| !c.is_empty())
            .ok_or_else(|| PluginError::invalid_request("the pasted URL has no `code`"))?;
        Ok(Self { code, state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_only() {
        assert!(is_loopback("http://127.0.0.1:43821/callback"));
        assert!(is_loopback("http://[::1]:5000/cb"));
        for bad in [
            "https://127.0.0.1:43821/callback",
            "http://localhost:43821/callback",
            "http://127.0.0.1/callback",
            "http://user@127.0.0.1:1/cb",
            "http://127.0.0.1:1/cb#x",
            "http://10.0.0.1:1/cb",
        ] {
            assert!(!is_loopback(bad), "{bad}");
        }
    }

    #[test]
    fn only_login_path_is_a_usable_redirect() {
        assert!(is_login_redirect("http://127.0.0.1:43821/login"));
        assert!(is_login_redirect("http://127.0.0.1:50123/login"));
        assert!(!is_login_redirect("http://127.0.0.1:43821/callback"));
        assert!(!is_login_redirect("http://127.0.0.1:43821/login?x=1"));
        assert!(!is_login_redirect("https://127.0.0.1:43821/login"));
    }

    #[test]
    fn pasted_code_or_callback_url() -> Result<(), PluginError> {
        let bare = Pasted::parse("AQBcode")?;
        assert_eq!((bare.code.as_str(), bare.state), ("AQBcode", None));
        let url = Pasted::parse("http://127.0.0.1:43821/callback?code=AQB%2Bx&state=st1")?;
        assert_eq!(url.code, "AQB+x");
        assert_eq!(url.state.as_deref(), Some("st1"));
        let denied = Pasted::parse("http://127.0.0.1:43821/callback?error=access_denied&state=s");
        assert_eq!(denied.err().map(|e| e.code), Some("auth.denied".to_owned()));
        Ok(())
    }
}
