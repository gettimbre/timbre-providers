//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_SC_CLIENT_ID", "Web client ID")
            .help("Discovered automatically; set only if auto-discovery breaks."),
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
            instructions: "Sign in to SoundCloud to enable likes, followings and Go+ tracks."
                .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some(
                "Paste the oauth_token cookie of your soundcloud.com session.".into(),
            ),
        },
    ]
}
