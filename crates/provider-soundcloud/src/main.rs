//! Out-of-process `timbre-provider-v1` plugin for `SoundCloud`.

#![forbid(unsafe_code)]

mod artist;
mod client;
mod codes;
mod discovery;
mod expiry;
mod fetch;
mod hls;
mod likes;
mod locate;
mod meta;
mod mixes;
mod model;
mod provider;
mod search;
mod setup;
mod station;
mod stream;
mod wire;

use provider::SoundCloudProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-soundcloud init failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let handler = match SoundCloudProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-soundcloud config failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-soundcloud runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
