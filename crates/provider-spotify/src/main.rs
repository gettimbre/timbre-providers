//! Out-of-process `timbre-provider-v1` plugin for Spotify: OAuth PKCE under
//! librespot's client id, Web API metadata, librespot Ogg Vorbis playback.

#![forbid(unsafe_code)]

mod api;
mod audio;
mod bounded;
mod callback;
mod catalog;
mod catalog_auth;
mod client;
mod codes;
mod discovery;
mod library;
mod meta;
mod mixes;
mod model;
mod pkce;
mod provider;
mod setup;
mod station;
mod stream;
mod tls;
mod token;
mod typed;
mod wire;
mod write;

use provider::SpotifyProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    tls::install_crypto_provider();
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-spotify init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match SpotifyProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-spotify config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-spotify runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
