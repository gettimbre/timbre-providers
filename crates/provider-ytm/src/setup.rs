//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec {
            placeholder: Some("yt-dlp".into()),
            ..ConfigFieldSpec::new("TIMBRE_YTDLP_BIN", "yt-dlp path")
                .help("Optional path to yt-dlp if it is not on PATH. Download: https://github.com/yt-dlp/yt-dlp")
        },
        ConfigFieldSpec::new("TIMBRE_YTM_PO_TOKEN", "PO Token")
            .secret()
            .help("Optional proof-of-origin token if YouTube asks for it. How to get one: https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide"),
        ConfigFieldSpec::new("TIMBRE_YTM_VISITOR_DATA", "Visitor data")
            .help("Optional visitor data paired with the PO Token, see https://github.com/yt-dlp/yt-dlp/wiki/PO-Token-Guide"),
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: "https://music.youtube.com".into(),
            cookie_domain: ".youtube.com".into(),
            capture_kind: CaptureKind::CookieHeader,
            cookie_names: vec!["SAPISID".into(), "__Secure-3PAPISID".into()],
            header_name: None,
            url_prefix: None,
            allow_embedded_webview: false,
            instructions: "Open a private window, sign in at https://music.youtube.com, copy the Cookie request header of any music.youtube.com request from DevTools Network (it must contain SAPISID), then close the private window without signing out. A tab left open keeps rotating the cookies and signs this copy out within the hour.".into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("In a private window sign in at https://music.youtube.com, copy the Cookie header of any music.youtube.com request from DevTools Network, then close the window without signing out.".into()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use timbre_provider_sdk::AuthHint;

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
}
