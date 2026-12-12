//! Out-of-process `timbre-provider-v1` plugin for Qobuz: bring-your-own app
//! credentials, `user_auth_token` linking and Hi-Res FLAC up to 24/192.

#![forbid(unsafe_code)]

mod catalog;
mod client;
mod codes;
mod discovery;
mod library;
mod model;
mod provider;
mod setup;
mod stream;
mod wire;

use provider::QobuzProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-qobuz init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match QobuzProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-qobuz config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-qobuz runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
