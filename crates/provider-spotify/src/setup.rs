//! Settings and link flows announced in `HELLO` for the setup wizard.
//! Nothing is required: OAuth runs under librespot's own client id.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    let help = "Optional. Create or open an app at https://developer.spotify.com/dashboard \
                and copy its Client ID and Client Secret: search and catalog pages then get \
                their own rate limit. Sign-in and playback do not need them.";
    vec![
        ConfigFieldSpec::new("TIMBRE_SPOTIFY_CLIENT_ID", "Catalog Client ID (optional)")
            .requirement(ConfigRequirement::Optional)
            .help(help)
            .help_url("https://developer.spotify.com/dashboard"),
        ConfigFieldSpec::new(
            "TIMBRE_SPOTIFY_CLIENT_SECRET",
            "Catalog Client Secret (optional)",
        )
        .secret()
        .requirement(ConfigRequirement::Optional)
        .help("From the same app at https://developer.spotify.com/dashboard, used only together with the Catalog Client ID."),
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::OauthLoopback {
            default_redirect_path: Some(crate::callback::REDIRECT_PATH.into()),
            accepts_redirect_uri: true,
        },
        AuthHint::PasteSecret {
            instructions: Some(
                "Fallback: sign in at https://accounts.spotify.com in the browser window Timbre opened, then copy the full 127.0.0.1 address it lands on (ending in /login?code=...) and paste it here.".into(),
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
