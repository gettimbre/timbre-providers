//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_SC_CLIENT_ID", "Web client ID")
            .help("Discovered automatically; set only if that breaks. Copy client_id from any api-v2 request on https://soundcloud.com in DevTools Network."),
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: "https://soundcloud.com/signin".into(),
            cookie_domain: ".soundcloud.com".into(),
            capture_kind: CaptureKind::CookieValue,
            cookie_names: vec!["oauth_token".into()],
            header_name: None,
            url_prefix: None,
            allow_embedded_webview: true,
            instructions: "Sign in at https://soundcloud.com/signin to enable likes, followings and Go+ tracks."
                .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some(
                "Open https://soundcloud.com and sign in, then copy the oauth_token cookie from DevTools Application > Cookies.".into(),
            ),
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
