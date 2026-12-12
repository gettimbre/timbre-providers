//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind};

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: "https://bandcamp.com/login".into(),
            cookie_domain: ".bandcamp.com".into(),
            capture_kind: CaptureKind::CookieValue,
            cookie_names: vec!["identity".into()],
            header_name: None,
            url_prefix: None,
            allow_embedded_webview: true,
            instructions: "Sign in at https://bandcamp.com/login to access purchases, wishlist and followed artists."
                .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("Open https://bandcamp.com and sign in, then copy the identity cookie from DevTools Application > Cookies.".into()),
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
    }
}
