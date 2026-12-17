//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, CaptureKind, ConfigFieldSpec};

/// Manual paste guidance shared by the setup hint and `account.begin_link`.
pub(crate) const PASTE_INSTRUCTIONS: &str = "Optional. Sign in at https://music.apple.com, open DevTools Application > Cookies, and paste the media-user-token cookie (or full Cookie header) to browse your Apple Music library and playlists. Catalog search, charts and lyrics work without linking.";

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_APPLE_DEV_TOKEN", "Developer JWT")
            .secret()
            .help("Optional Apple Music API JWT. When empty, the plugin discovers the public web token from https://music.apple.com automatically."),
        ConfigFieldSpec {
            placeholder: Some("us".into()),
            ..ConfigFieldSpec::new("TIMBRE_APPLE_STOREFRONT", "Storefront")
                .help("Optional two-letter catalog storefront code (for example us, kz, gb, jp) matching https://music.apple.com. Defaults to the linked account storefront or us.")
        },
        ConfigFieldSpec {
            placeholder: Some("en-US".into()),
            ..ConfigFieldSpec::new("TIMBRE_APPLE_LANG", "Language tag")
                .help("Optional BCP-47 language tag (for example en-US, ru-RU) sent to https://music.apple.com catalog endpoints.")
        },
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::BrowserSession {
            login_url: "https://music.apple.com/".into(),
            cookie_domain: ".music.apple.com".into(),
            capture_kind: CaptureKind::CookieValue,
            cookie_names: vec!["media-user-token".into()],
            header_name: None,
            url_prefix: None,
            allow_embedded_webview: true,
            instructions: "Optional. Sign in at https://music.apple.com to access your Apple Music library songs, saved albums and playlists. Playback resolves through Timbre's Smart Source Resolver.".into(),
        },
        AuthHint::PasteSecret {
            instructions: Some(PASTE_INSTRUCTIONS.into()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use timbre_provider_sdk::{AuthHint, is_valid_config_key};

    #[test]
    fn setup_texts_and_keys_meet_host_rules() {
        for hint in super::auth_hints() {
            let text = match hint {
                AuthHint::BrowserSession { instructions, .. } => Some(instructions),
                AuthHint::PasteSecret { instructions } => instructions,
                _ => None,
            };
            if let Some(text) = text {
                assert!(text.contains("https://"), "{text}");
                assert!(text.len() <= 1024, "{} bytes", text.len());
                assert!(text.is_ascii() && !text.contains(char::is_control));
            }
        }
        for field in super::config_fields() {
            assert!(is_valid_config_key(&field.key), "{}", field.key);
            assert!(
                !["_BIN", "_PATH", "_CMD", "_EXEC"]
                    .iter()
                    .any(|s| field.key.ends_with(s)),
                "{}",
                field.key
            );
            if let Some(help) = field.help_text {
                assert!(help.contains("https://"), "{}: {help}", field.key);
                assert!(help.len() <= 1024, "{} bytes", help.len());
                assert!(help.is_ascii() && !help.contains(char::is_control));
            }
        }
    }
}
