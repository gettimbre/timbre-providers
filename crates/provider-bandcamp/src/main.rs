//! Out-of-process `timbre-provider-v1` plugin for Bandcamp: public search,
//! release and artist pages, the public `mp3-128` stream and an optional
//! fan account for the purchased collection and wishlist.

#![forbid(unsafe_code)]

mod cap;
mod catalog;
mod client;
mod codes;
mod library;
mod model;
mod page;
mod provider;
mod setup;
mod stream;
mod wire;

use provider::BandcampProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-bandcamp init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match BandcampProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-bandcamp config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-bandcamp runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
