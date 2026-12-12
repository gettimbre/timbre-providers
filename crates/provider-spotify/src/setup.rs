//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_SPOTIFY_CLIENT_ID", "Client ID")
            .requirement(ConfigRequirement::Required)
            .help_url("https://developer.spotify.com/dashboard")
            .steps([
                "Open Spotify Developer Dashboard -> Create App (Web API)",
                "Add Redirect URI: http://127.0.0.1:43821/callback",
                "Add your Spotify email in User Management",
                "Paste Client ID here and Save",
            ]),
        ConfigFieldSpec {
            placeholder: Some("http://127.0.0.1:43821/callback".into()),
            default_value: Some("http://127.0.0.1:43821/callback".into()),
            ..ConfigFieldSpec::new("TIMBRE_SPOTIFY_REDIRECT_URI", "Redirect URI")
                .help("Must match an exact loopback Redirect URI in your Spotify app. Default matches Timbre desktop automatic callback.")
        },
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![
        AuthHint::OauthLoopback {
            default_redirect_path: Some("/callback".into()),
            accepts_redirect_uri: true,
        },
        AuthHint::PasteSecret {
            instructions: Some(
                "Fallback: paste the code parameter or full callback URL after signing in.".into(),
            ),
        },
    ]
}
