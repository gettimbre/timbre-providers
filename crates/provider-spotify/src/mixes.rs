//! Generated playlists in `/me/playlists` owned by `spotify`: Daily Mix 1-6,
//! Discover Weekly, and Release Radar. Never searches by name (that returns
//! playlists owned by other users). Without an account returns an empty list
//! instead of `auth.required`.

use crate::api::Authed;
use crate::model::{Paging, Playlist};
use crate::wire::{PRIVATE, playlist_to_wire};
use serde_json::Value;
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_PAGES: usize = 4;
const PAGE_LIMIT: u64 = 50;
const MAX_MIXES: usize = 100;

fn is_generated_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    if lower == "discover weekly" || lower == "release radar" {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("daily mix ") {
        return matches!(rest, "1" | "2" | "3" | "4" | "5" | "6");
    }
    false
}

fn is_spotify_owned(pl: &Playlist) -> bool {
    pl.owner
        .as_ref()
        .and_then(|o| o.id.as_deref())
        .is_some_and(|id| id.eq_ignore_ascii_case("spotify"))
}

pub(crate) fn mixes(api: &Authed<'_>) -> Result<Value, PluginError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for page_idx in 0..MAX_PAGES {
        let offset = (page_idx as u64) * PAGE_LIMIT;
        let page: Paging<Playlist> = match api.get(
            "/me/playlists",
            &[
                ("limit", PAGE_LIMIT.to_string()),
                ("offset", offset.to_string()),
            ],
        ) {
            Ok(p) => p,
            // An empty `ok` feed would replace the client's stored one.
            Err(e) if page_idx == 0 || e.code.starts_with("auth.") => return Err(e),
            Err(_) => break,
        };
        let has_more = page.next.is_some();
        for pl in page.items {
            if out.len() >= MAX_MIXES {
                return Ok(mixes_response(&out));
            }
            if !is_spotify_owned(&pl) || !is_generated_title(&pl.name) {
                continue;
            }
            let Some(wire) = playlist_to_wire(&pl, PRIVATE) else {
                continue;
            };
            let Some(native) = wire
                .get("native")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if seen.insert(native) {
                out.push(Mix::Playlist(wire));
            }
        }
        if !has_more {
            break;
        }
    }
    Ok(mixes_response(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_generated_mix_titles_only() {
        for ok in [
            "Daily Mix 1",
            "Daily Mix 6",
            "Discover Weekly",
            "Release Radar",
        ] {
            assert!(is_generated_title(ok), "{ok}");
        }
        for bad in ["Daily Mix 7", "My Discover Weekly", "Ambient Study"] {
            assert!(!is_generated_title(bad), "{bad}");
        }
    }
}
