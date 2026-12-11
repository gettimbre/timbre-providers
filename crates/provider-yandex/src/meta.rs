//! Extended item metadata: calendar release dates, R128 loudness, preview
//! flags and the codec ladder from `/tracks/{id}/download-info`.

use crate::client::YmHttpClient;
use crate::model::{YmAlbum, YmR128, YmTrack};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use timbre_provider_sdk::PluginError;

/// Public web page base for `permalink_url`.
pub(crate) const WEB_BASE: &str = "https://music.yandex.ru";
/// `ReplayGain` 2.0 reference level.
const REPLAY_GAIN_REF_LUFS: f64 = -18.0;

/// `2021-03-05T00:00:00+03:00` -> `2021-03-05`; falls back to the bare year.
pub(crate) fn release_date(album: &YmAlbum) -> Option<String> {
    album
        .release_date
        .as_deref()
        .and_then(calendar_date)
        .or_else(|| album.year.map(|y| format!("{y:04}")))
}

pub(crate) fn calendar_date(raw: &str) -> Option<String> {
    let head = raw.trim().get(..10)?;
    let parts: Vec<&str> = head.split('-').collect();
    let ok = parts.len() == 3
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| head.to_owned())
}

pub(crate) fn loudness(r: YmR128) -> Option<Value> {
    let lufs = r.i.filter(|v| v.is_finite())?;
    Some(compact(json!({
        "lufs": lufs,
        "peak": r.tp.filter(|v| v.is_finite()),
        "replay_gain_db": REPLAY_GAIN_REF_LUFS - lufs,
    })))
}

/// The catalog marks preview-only tracks for the requesting user with
/// `availableFullWithoutPermission: false` plus a `previewDurationMs`.
pub(crate) fn preview(track: &YmTrack) -> Option<Value> {
    let limited = track.available_full_without_permission == Some(false)
        && track.preview_duration_ms.is_some_and(|p| p > 0);
    limited.then(|| json!({ "is_preview": true, "full_duration_ms": track.duration_ms }))
}

pub(crate) fn album_type(album: &YmAlbum) -> &'static str {
    match album.album_type.as_deref() {
        Some("single") => "single",
        Some("compilation") => "compilation",
        Some("podcast") => "podcast",
        Some("audiobook") => "audiobook",
        _ => "album",
    }
}

pub(crate) fn album_label(album: &YmAlbum) -> Option<String> {
    let names: Vec<&str> = album
        .labels
        .iter()
        .map(|l| l.name().trim())
        .filter(|n| !n.is_empty())
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Drop top-level `null`s: typed metadata keys must carry their type or be absent.
pub(crate) fn compact(mut item: Value) -> Value {
    if let Some(map) = item.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    item
}

/// Copy the non-null entries of `extra` into `item`.
pub(crate) fn merge(item: &mut Value, extra: Map<String, Value>) {
    if let Some(map) = item.as_object_mut() {
        map.extend(extra.into_iter().filter(|(_, v)| !v.is_null()));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadOption {
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate_in_kbps: Option<u32>,
    #[serde(default)]
    preview: bool,
}

pub(crate) struct Ladder {
    pub(crate) formats: Vec<Value>,
    pub(crate) preview_only: bool,
}

/// Formats of one track; `None` when Yandex lists none (404 or empty).
pub(crate) fn download_ladder(
    client: &YmHttpClient,
    track_id: &str,
    token: Option<&str>,
) -> Result<Option<Ladder>, PluginError> {
    let path = format!("/tracks/{track_id}/download-info");
    let options: Vec<DownloadOption> = match client.get_json(&path, &[], token) {
        Ok(v) => v,
        Err(e) if matches!(e.status, 400 | 403 | 404) => return Ok(None),
        Err(e) => return Err(e),
    };
    if options.is_empty() {
        return Ok(None);
    }
    let preview_only = options.iter().all(|o| o.preview);
    let mut formats: Vec<Value> = Vec::new();
    for o in options.iter().filter(|o| !o.codec.is_empty()) {
        let codec = o.codec.to_ascii_lowercase();
        let family = if codec.contains("aac") {
            "aac"
        } else {
            codec.as_str()
        };
        let lossless = family.starts_with("flac");
        let entry = json!({
            "codec": if lossless { "flac" } else { family },
            "bitrate_kbps": o.bitrate_in_kbps.filter(|b| *b > 0),
            "lossless": lossless,
        });
        let entry = compact(entry);
        if !formats.contains(&entry) {
            formats.push(entry);
        }
    }
    Ok(Some(Ladder {
        formats,
        preview_only,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_loudness() {
        assert_eq!(
            calendar_date("2021-03-05T00:00:00+03:00").as_deref(),
            Some("2021-03-05")
        );
        assert_eq!(calendar_date("05.03.2021"), None);
        let l = loudness(YmR128 {
            i: Some(-8.5),
            tp: Some(0.97),
        });
        assert_eq!(
            l,
            Some(json!({ "lufs": -8.5, "peak": 0.97, "replay_gain_db": -9.5 }))
        );
        assert_eq!(loudness(YmR128::default()), None);
    }
}
