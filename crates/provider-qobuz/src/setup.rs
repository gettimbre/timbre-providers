//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_QOBUZ_APP_ID", "App ID")
            .requirement(ConfigRequirement::Required)
            .help("Copy app_id from any api.json/0.2 request on https://play.qobuz.com in DevTools Network.")
            .help_url("https://play.qobuz.com")
            .steps([
                "Open play.qobuz.com and sign in",
                "Inspect a request to api.json/0.2 and copy app_id",
                "Save here to enable search and account linking",
            ]),
        ConfigFieldSpec::new("TIMBRE_QOBUZ_APP_SECRET", "App secret")
            .secret()
            .requirement(ConfigRequirement::Playback)
            .help("Required for Hi-Res FLAC streaming; catalog works without it. It ships in the web player bundle of https://play.qobuz.com"),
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
                "Sign in at https://play.qobuz.com and Timbre captures X-User-Auth-Token automatically."
                    .into(),
        },
        AuthHint::PasteSecret {
            instructions: Some("Open https://play.qobuz.com and sign in, then copy the X-User-Auth-Token header of any api.json/0.2 request from DevTools Network.".into()),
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
