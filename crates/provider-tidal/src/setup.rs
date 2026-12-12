//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_TIDAL_CLIENT_ID", "Client ID")
            .requirement(ConfigRequirement::Required)
            .help_url("https://developer.tidal.com/dashboard")
            .steps([
                "Open TIDAL Developer Dashboard",
                "Create or open an application",
                "Paste Client ID here and Save",
            ]),
        ConfigFieldSpec::new("TIMBRE_TIDAL_CLIENT_SECRET", "Client secret")
            .secret()
            .help("Optional if your TIDAL app uses a client secret."),
        ConfigFieldSpec {
            placeholder: Some("US".into()),
            ..ConfigFieldSpec::new("TIMBRE_TIDAL_COUNTRY", "Country code")
        },
    ]
}

pub(crate) fn auth_hints() -> Vec<AuthHint> {
    vec![AuthHint::DeviceCode {
        poll_interval_secs: 5,
    }]
}
