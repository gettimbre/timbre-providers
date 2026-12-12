//! Link flows announced in `HELLO` for the setup wizard. Spotify needs no
//! settings: OAuth runs under librespot's own client id.

use timbre_provider_sdk::AuthHint;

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
