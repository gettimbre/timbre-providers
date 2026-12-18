//! Out-of-process `timbre-provider-v1` plugin for Apple Music: public catalog,
//! charts, optional `media-user-token` personal library, TTML synced lyrics,
//! and zero DRM bypass.

#![forbid(unsafe_code)]

mod catalog;
mod client;
mod codes;
mod discovery;
mod library;
mod meta;
mod mixes;
mod model;
mod provider;
mod setup;
mod station;
mod ttml;

use provider::AppleProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-apple init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match AppleProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-apple config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-apple runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
