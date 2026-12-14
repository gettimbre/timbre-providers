//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_YTM_PO_TOKEN", "PO Token")
            .secret()
            .help("Optional proof-of-origin token if YouTube asks for it. How to get one: https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide"),
        ConfigFieldSpec::new("TIMBRE_YTM_VISITOR_DATA", "Visitor data")
            .help("Optional visitor data paired with the PO Token, see https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide"),
    ]
}

/// Google's sign-in page, landing on `YouTube` Music once the session exists.
pub(crate) const LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";

/// Manual path, shared by the paste screens and `account.begin_link`.
pub(crate) const PASTE_STEPS: &str = "Sign in at https://music.youtube.com in a private window, copy the Cookie request header of any music.youtube.com request from DevTools Network (it must contain SAPISID), paste it here, then close the private window without signing out. A signed-in tab left open keeps rotating the cookies and signs this copy out.";

/// Shown beside the login window and again on the paste screen the client
/// falls back to when the window cannot open or capture fails.
const WINDOW_STEPS: &str = "Sign in to your Google account in the window that opens. It closes by itself once YouTube Music has your session, and nothing stays signed in on this computer. If the window does not open or you prefer to paste: sign in at https://music.youtube.com in a private window, copy the Cookie request header of any music.youtube.com request from DevTools Network (it must contain SAPISID), paste it here, then close the private window without signing out.";

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: LOGIN_URL.into(),
            cookie_domain: ".youtube.com".into(),
            capture_kind: CaptureKind::CookieHeader,
            cookie_names: vec!["SAPISID".into(), "__Secure-3PAPISID".into()],
            header_name: None,
            url_prefix: None,
            allow_embedded_webview: true,
            instructions: WINDOW_STEPS.into(),
        },
        AuthHint::PasteSecret {
            instructions: Some(PASTE_STEPS.into()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use timbre_provider_sdk::{AuthHint, CaptureKind};

    #[test]
    fn setup_texts_link_to_where_credentials_come_from() {
        for hint in super::auth_hints() {
            let text = match hint {
                AuthHint::BrowserSession { instructions, .. } => Some(instructions),
                AuthHint::PasteSecret { instructions } => instructions,
                _ => None,
            };
            if let Some(text) = text {
                assert!(text.contains("https://"), "{text}");
            }
        }
        for field in super::config_fields() {
            if let Some(help) = field.help_text {
                assert!(help.contains("https://"), "{}: {help}", field.key);
            }
        }
    }

    /// The host lets users set these fields over its API, so none of them may
    /// name a program for the plugin to run. `TIMBRE_YTDLP_BIN` stays an
    /// operator setting in the server config.
    #[test]
    fn no_setup_field_names_an_executable() {
        for field in super::config_fields() {
            assert!(
                !["_BIN", "_PATH", "_CMD", "_EXEC"]
                    .iter()
                    .any(|s| field.key.ends_with(s)),
                "{}",
                field.key
            );
        }
    }

    #[test]
    fn login_window_first_with_paste_fallback() -> Result<(), String> {
        let hints = super::auth_hints();
        let [
            AuthHint::BrowserSession {
                login_url,
                cookie_domain,
                capture_kind,
                cookie_names,
                allow_embedded_webview,
                instructions,
                ..
            },
            AuthHint::PasteSecret {
                instructions: Some(paste),
            },
        ] = hints.as_slice()
        else {
            return Err(format!(
                "expected a login window then a paste fallback: {hints:?}"
            ));
        };
        assert!(*allow_embedded_webview);
        assert_eq!(*capture_kind, CaptureKind::CookieHeader);
        assert_eq!(cookie_domain, ".youtube.com");
        assert!(cookie_names.iter().any(|n| n == "SAPISID"));
        assert!(login_url.starts_with("https://accounts.google.com/"));
        assert!(login_url.contains("continue=https%3A%2F%2Fmusic.youtube.com"));
        assert!(!login_url.contains(char::is_whitespace));
        assert!(instructions.contains("window that opens"));
        for text in [instructions, paste] {
            assert!(text.contains("private window"), "{text}");
            assert!(text.contains("SAPISID"), "{text}");
            // The host drops setup texts over 1024 bytes or with control characters.
            assert!(text.len() <= 1024, "{} bytes", text.len());
            assert!(text.is_ascii() && !text.contains(char::is_control));
        }
        Ok(())
    }
}
