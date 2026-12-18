//! Out-of-process `timbre-provider-v1` plugin for `YouTube` Music: `InnerTube`
//! `WEB_REMIX` catalog, bring-your-own browser cookies for the library,
//! `WebM` Opus / M4A AAC audio with an optional `yt-dlp` fallback.

#![forbid(unsafe_code)]

mod auth;
mod cache;
mod catalog;
mod client;
mod codes;
mod discovery;
mod header;
mod library;
mod lyrics;
mod mixes;
mod model;
mod pager;
mod parse;
mod player;
mod provider;
mod setup;
mod station;
mod stream;
mod wire;
mod ytdlp;

use provider::YtmProvider;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-ytm init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let handler = match YtmProvider::from_env() {
        Ok(provider) => provider,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-ytm config failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = timbre_provider_sdk::run(pipes, handler) {
        let _ = writeln!(io::stderr(), "provider-ytm runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
