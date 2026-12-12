//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_YM_SIGN_KEY", "Playback signing key")
            .secret()
            .requirement(ConfigRequirement::Playback)
            .help("Required for lossless/MP3 streaming and synced lyrics. Search and library work without it."),
        ConfigFieldSpec {
            placeholder: Some("lossless | hq | nq".into()),
            default_value: Some("lossless".into()),
            ..ConfigFieldSpec::new("TIMBRE_YM_QUALITY", "Audio quality")
        },
        ConfigFieldSpec::new("TIMBRE_YM_CLIENT", "Client header")
            .help("Override only if your signing key belongs to another client header."),
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![AuthHint::PasteSecret {
        instructions: Some(
            "Open https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d and sign in. Paste the address you land on (it contains access_token) or just the token. Unlocks My Wave, likes and playlists.".into(),
        ),
    }]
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
