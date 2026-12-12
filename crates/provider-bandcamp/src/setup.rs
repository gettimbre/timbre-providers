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
            instructions: "Sign in to Bandcamp to access purchases, wishlist and followed artists."
                .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("Paste the identity cookie of your bandcamp.com session.".into()),
        },
    ]
}
