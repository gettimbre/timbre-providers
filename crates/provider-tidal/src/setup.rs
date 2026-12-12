//! Settings and link flows announced in `HELLO` for the setup wizard.

use timbre_provider_sdk::{AuthHint, ConfigFieldSpec, ConfigRequirement};

pub(crate) fn config_fields() -> Vec<ConfigFieldSpec> {
    vec![
        ConfigFieldSpec::new("TIMBRE_TIDAL_CLIENT_ID", "Client ID")
            .requirement(ConfigRequirement::Required)
            .help("Create an app at https://developer.tidal.com/dashboard and copy its Client ID. Sign-in then confirms a code at https://link.tidal.com")
            .help_url("https://developer.tidal.com/dashboard")
            .steps([
                "Open TIDAL Developer Dashboard",
                "Create or open an application",
                "Paste Client ID here and Save",
            ]),
        ConfigFieldSpec::new("TIMBRE_TIDAL_CLIENT_SECRET", "Client secret")
            .secret()
            .help("Only if your app at https://developer.tidal.com/dashboard has a client secret."),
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
