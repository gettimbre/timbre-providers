//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_QOBUZ_APP_ID", "App ID")
            .requirement(ConfigRequirement::Required)
            .help_url("https://play.qobuz.com")
            .steps([
                "Open play.qobuz.com and sign in",
                "Inspect a request to api.json/0.2 and copy app_id",
                "Save here to enable search and account linking",
            ]),
        ConfigFieldSpec::new("TIMBRE_QOBUZ_APP_SECRET", "App secret")
            .secret()
            .requirement(ConfigRequirement::Playback)
            .help("Required for Hi-Res FLAC streaming; catalog works without it."),
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: "https://play.qobuz.com".into(),
            cookie_domain: ".qobuz.com".into(),
            capture_kind: CaptureKind::NetworkHeader,
            cookie_names: vec![],
            header_name: Some("X-User-Auth-Token".into()),
            url_prefix: Some("https://www.qobuz.com/api.json/0.2".into()),
            allow_embedded_webview: true,
            instructions:
                "Sign in to Qobuz web player; Timbre captures X-User-Auth-Token automatically."
                    .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("Paste the user_auth_token of your Qobuz session.".into()),
        },
    ]
}
