//! Personal mixes feed from `/v1/pages/my_collection_my_mixes` (My Mix 1-8,
//! My Daily Discovery, New Arrivals) exposed as `playlist` items with
//! `mix.<id>` native ids readable through `collection_items`.

use crate::api::Api;
use crate::meta::PRIVATE;
use crate::model::{Native, PROVIDER_ID, text};
use serde_json::{Value, json};
use std::collections::HashSet;
use timbre_provider_sdk::PluginError;
use timbre_provider_sdk::mixes::{Mix, mixes_response};

const MAX_MIXES: usize = 100;
const MAX_DEPTH: usize = 32;

fn is_valid_native(raw: &str) -> bool {
    (1..=128).contains(&raw.len())
        && !matches!(raw, "." | "..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Mix covers are rendered per mix and change daily, so the key follows the
/// URL; the host serves them from `art_url` and never resolves the key.
fn cover_key(url: &str) -> String {
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("mix/{hash:016x}")
}

fn mix_item(raw: &Value) -> Option<Mix> {
    let id = text(raw, "/id")?;
    let native = format!("mix.{id}");
    if !is_valid_native(&native) || !matches!(Native::parse(&native), Some(Native::Mix(_))) {
        return None;
    }
    let title = text(raw, "/title")?;
    let mut item = json!({
        "id": format!("{PROVIDER_ID}~{native}"),
        "native": native,
        "kind": "playlist",
        "title": title,
        "scope": PRIVATE,
    });
    if let Some(map) = item.as_object_mut() {
        if let Some(desc) = text(raw, "/subTitle") {
            map.insert("description".into(), json!(desc));
        }
        if let Some(url) = text(raw, "/images/LARGE/url")
            .or_else(|| text(raw, "/images/MEDIUM/url"))
            .or_else(|| text(raw, "/images/SMALL/url"))
        {
            map.insert("art_key".into(), json!(cover_key(url)));
            map.insert("art_url".into(), json!(url));
        }
    }
    Some(Mix::Playlist(item))
}

fn walk_mixes(v: &Value, depth: usize, seen: &mut HashSet<String>, out: &mut Vec<Mix>) {
    if depth > MAX_DEPTH || out.len() >= MAX_MIXES {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(mix_type) = map.get("mixType").and_then(Value::as_str)
                && !mix_type.is_empty()
                && let Some(id) = map.get("id").and_then(Value::as_str)
            {
                let native = format!("mix.{id}");
                if let Some(m) = mix_item(v)
                    && seen.insert(native)
                {
                    out.push(m);
                }
                return;
            }
            for child in map.values() {
                walk_mixes(child, depth + 1, seen, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                walk_mixes(child, depth + 1, seen, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn mixes(api: &Api<'_>) -> Result<Value, PluginError> {
    if api.acct.is_none() {
        return Ok(mixes_response(&[]));
    }
    let resp = api.get(
        "/pages/my_collection_my_mixes",
        &[("deviceType", "BROWSER".to_owned())],
    )?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    walk_mixes(&resp, 0, &mut seen, &mut out);
    Ok(mixes_response(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_mixes_from_page_modules() {
        let resp = json!({
            "rows": [{
                "modules": [{
                    "pagedList": {
                        "items": [
                            { "id": "001ab2cd", "mixType": "DAILY_MIX", "title": "My Mix 1", "subTitle": "Synth",
                              "images": { "LARGE": { "url": "https://images.tidal.com/im/im?w=1500&id=1" } } },
                            { "id": "001ab2cd", "mixType": "DAILY_MIX", "title": "Dup" },
                            { "id": "../bad", "mixType": "DAILY_MIX", "title": "Bad" }
                        ]
                    }
                }]
            }]
        });
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        walk_mixes(&resp, 0, &mut seen, &mut out);
        assert_eq!(out.len(), 1);
        let v = mixes_response(&out);
        // The host drops artwork that has a URL but no key.
        assert!(
            v.pointer("/mixes/0/item/art_key")
                .and_then(Value::as_str)
                .is_some_and(|k| k.starts_with("mix/"))
        );
    }
}
