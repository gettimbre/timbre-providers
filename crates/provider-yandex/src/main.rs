//! Out-of-process `timbre-provider-v1` plugin for Yandex Music.

#![forbid(unsafe_code)]

mod client;
mod codes;
mod collections;
mod crypto;
mod discovery;
mod fileinfo;
mod library;
mod locate;
mod meta;
mod mixes;
mod model;
mod playlists;
mod provider;
mod search;
mod setup;
mod sign;
mod station;
mod wire;

use provider::YandexProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-yandex init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match YandexProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-yandex config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-yandex runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
