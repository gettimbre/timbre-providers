//! Out-of-process `timbre-provider-v1` plugin for TIDAL: bring-your-own client
//! id, OAuth device-code linking and lossless / Hi-Res FLAC streaming.

#![forbid(unsafe_code)]

mod api;
mod auth;
mod capped;
mod catalog;
mod client;
mod codes;
mod discovery;
mod library;
mod manifest;
mod meta;
mod mixes;
mod model;
mod provider;
mod pump;
mod setup;
mod station;
mod stream;
mod token;

use provider::TidalProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-tidal init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match TidalProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-tidal config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-tidal runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
