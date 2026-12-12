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
            "Paste your Yandex Music OAuth token to unlock My Wave, likes and playlists.".into(),
        ),
    }]
}
