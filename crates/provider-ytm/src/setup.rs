//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec {
            placeholder: Some("yt-dlp".into()),
            ..ConfigFieldSpec::new("TIMBRE_YTDLP_BIN", "yt-dlp path")
                .help("Optional path to yt-dlp if it is not on PATH.")
        },
        ConfigFieldSpec::new("TIMBRE_YTM_PO_TOKEN", "PO Token")
            .secret()
            .help("Optional proof-of-origin token if YouTube asks for it."),
        ConfigFieldSpec::new("TIMBRE_YTM_VISITOR_DATA", "Visitor data")
            .help("Optional visitor data paired with PO Token."),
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
            instructions: "Sign in at music.youtube.com in your regular browser, then copy the Cookie request header (must contain SAPISID).".into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("Paste the Cookie request header of a signed-in music.youtube.com tab.".into()),
        },
    ]
}
