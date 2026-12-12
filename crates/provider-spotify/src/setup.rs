//! Settings and link flows announced in `HELLO` for the setup wizard.
//! Nothing is required: OAuth runs under librespot's own client id.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    let help = "Optional. A Spotify Developer Dashboard app id and secret give search and \
                catalog pages their own rate limit. Sign-in and playback do not need them.";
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
        .help("Used only together with the Catalog Client ID."),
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
                "Fallback: after signing in, copy the full http://127.0.0.1:.../login?code=... address from the browser and paste it here.".into(),
            ),
        },
    ]
}
