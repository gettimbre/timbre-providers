//! `/player` resolution: playability mapping to closed `unavailable.*` / 401
//! codes and audio format choice (`WebM` Opus first, M4A AAC fallback).

use crate::client::{Client, WebClient};
use crate::codes;
use serde_json::{Value, json};
use timbre_provider_sdk::PluginError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Format {
    pub(crate) itag: u32,
    pub(crate) url: Option<String>,
    pub(crate) container: &'static str,
    pub(crate) codec: &'static str,
    pub(crate) mime: &'static str,
    pub(crate) bitrate_kbps: u32,
    pub(crate) size: Option<u64>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) sample_rate: Option<u32>,
    pub(crate) channels: Option<u8>,
}

impl Format {
    pub(crate) fn format_id(&self) -> String {
        format!(
            "{}_{}_{}",
            self.codec,
            self.container_label(),
            self.bitrate_kbps
        )
    }

    fn container_label(&self) -> &'static str {
        if self.container == "mp4" {
            "m4a"
        } else {
            self.container
        }
    }

    fn rank(&self) -> (u8, std::cmp::Reverse<u32>) {
        (
            u8::from(self.codec != "opus"),
            std::cmp::Reverse(self.bitrate_kbps),
        )
    }
}

pub(crate) fn unavailable(code: &str, msg: &str, status: u16) -> PluginError {
    PluginError::new(code, msg.to_owned(), false).with_status(status)
}

/// What the player said about this video.
pub(crate) enum Playability {
    Ok,
    /// Bot check or sign-in wall: an authenticated / PO-token client may pass.
    Blocked(PluginError),
    Final(PluginError),
}

pub(crate) fn playability(resp: &Value) -> Playability {
    let ps = resp.get("playabilityStatus");
    let status = ps
        .and_then(|p| p.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("ERROR");
    let reason = ps.map_or_default(|p| {
        [
            p.get("reason"),
            p.pointer("/errorScreen/playerErrorMessageRenderer/subreason"),
        ]
        .iter()
        .flatten()
        .map(|v| crate::parse::text(Some(v)) + v.as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
    });
    let r = reason.to_ascii_lowercase();
    match status {
        "OK" => Playability::Ok,
        _ if r.contains("country") || r.contains("region") => {
            Playability::Final(unavailable(codes::UNAVAILABLE_GEO, "video is not available in this region", 451))
        }
        _ if r.contains("premium") || r.contains("members") || r.contains("join this channel") => {
            Playability::Final(unavailable(
                codes::UNAVAILABLE_PREVIEW_ONLY,
                "video requires a YouTube Music Premium or channel membership",
                409,
            ))
        }
        "LOGIN_REQUIRED" if r.contains("bot") => Playability::Blocked(
            PluginError::new(
                codes::UPSTREAM_BOT_CHECK,
                "YouTube asked to confirm this is not a bot; set TIMBRE_PROXY_URL to a residential egress or install yt-dlp with a PO token",
                true,
            )
            .with_status(503),
        ),
        "LOGIN_REQUIRED" | "AGE_CHECK_REQUIRED" | "CONTENT_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED" => {
            Playability::Blocked(unavailable(
                codes::AUTH_REQUIRED,
                "video is age-restricted or needs a signed-in account",
                401,
            ))
        }
        _ => Playability::Final(unavailable(codes::UNAVAILABLE_REMOVED, "video is unavailable or was removed", 409)),
    }
}

fn nominal_kbps(itag: u32, bitrate: Option<u64>) -> u32 {
    match itag {
        251 => 160,
        250 => 70,
        249 => 50,
        140 => 128,
        139 => 48,
        141 | 774 => 256,
        _ => bitrate.map_or(0, |b| u32::try_from(b / 1000).unwrap_or(0)),
    }
}

fn parse_format(f: &Value) -> Option<Format> {
    let mime_raw = f.get("mimeType")?.as_str()?;
    let (container, codec, mime) =
        if mime_raw.starts_with("audio/webm") && mime_raw.contains("opus") {
            ("webm", "opus", "audio/webm")
        } else if mime_raw.starts_with("audio/mp4") && mime_raw.contains("mp4a") {
            ("mp4", "aac", "audio/mp4")
        } else {
            return None;
        };
    let itag = u32::try_from(f.get("itag")?.as_u64()?).ok()?;
    let num = |k: &str| {
        f.get(k)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    };
    Some(Format {
        itag,
        url: f.get("url").and_then(Value::as_str).map(str::to_owned),
        container,
        codec,
        mime,
        bitrate_kbps: nominal_kbps(itag, num("averageBitrate").or_else(|| num("bitrate"))),
        size: num("contentLength"),
        duration_ms: num("approxDurationMs"),
        sample_rate: num("audioSampleRate").and_then(|s| u32::try_from(s).ok()),
        channels: num("audioChannels").and_then(|c| u8::try_from(c).ok()),
    })
}

pub(crate) fn formats(resp: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = resp
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(parse_format).collect());
    out.sort_by_key(Format::rank);
    out
}

/// Host `accept` entries are preferences: matching formats go first.
pub(crate) fn choose(
    mut list: Vec<Format>,
    pin: Option<&str>,
    accept: &[(String, String)],
) -> Result<Format, PluginError> {
    if let Some(pin) = pin {
        return list
            .into_iter()
            .find(|f| f.itag.to_string() == pin || f.format_id() == pin)
            .ok_or_else(|| {
                PluginError::new(
                    codes::FORMAT_MISMATCH,
                    format!("pinned variant `{pin}` is no longer offered"),
                    false,
                )
                .with_status(409)
            });
    }
    if !accept.is_empty() {
        list.sort_by_key(|f| {
            !accept
                .iter()
                .any(|(c, k)| (c == f.container || c == f.container_label()) && k == f.codec)
        });
    }
    list.into_iter().next().ok_or_else(|| {
        unavailable(
            codes::UNAVAILABLE_REMOVED,
            "no audio-only formats are offered",
            409,
        )
    })
}

pub(crate) fn request(web: &WebClient, video_id: &str) -> Result<Value, PluginError> {
    let mut body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" } }
    });
    if let (Some(tok), Some(m)) = (web.cfg.po_token.as_deref(), body.as_object_mut()) {
        m.insert(
            "serviceIntegrityDimensions".into(),
            json!({ "poToken": tok }),
        );
    }
    web.post("player", &[], body, Client::AndroidVr, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(itag: u32, mime: &str) -> Value {
        json!({ "itag": itag, "mimeType": mime, "url": "https://media.invalid/x", "contentLength": "1000" })
    }

    #[test]
    fn prefers_opus_then_aac_and_honours_pins() -> Result<(), PluginError> {
        let resp = json!({ "streamingData": { "adaptiveFormats": [
            fmt(140, "audio/mp4; codecs=\"mp4a.40.2\""),
            fmt(137, "video/mp4; codecs=\"avc1\""),
            fmt(251, "audio/webm; codecs=\"opus\""),
            fmt(250, "audio/webm; codecs=\"opus\"")
        ] } });
        let list = formats(&resp);
        assert_eq!(
            list.iter().map(|f| f.itag).collect::<Vec<_>>(),
            [251, 250, 140]
        );
        assert_eq!(
            choose(list.clone(), None, &[])?.format_id(),
            "opus_webm_160"
        );
        let aac = [("mp4".to_owned(), "aac".to_owned())];
        assert_eq!(choose(list.clone(), None, &aac)?.itag, 140);
        assert_eq!(
            choose(list.clone(), Some("140"), &[])?.format_id(),
            "aac_m4a_128"
        );
        assert_eq!(
            choose(list, Some("774"), &[]).err().map(|e| e.code),
            Some("format.mismatch".into())
        );
        Ok(())
    }

    #[test]
    fn playability_maps_to_closed_codes() {
        let code = |status: &str, reason: &str| match playability(
            &json!({ "playabilityStatus": { "status": status, "reason": reason } }),
        ) {
            Playability::Ok => "ok".to_owned(),
            Playability::Blocked(e) | Playability::Final(e) => e.code,
        };
        assert_eq!(code("OK", ""), "ok");
        assert_eq!(
            code(
                "UNPLAYABLE",
                "The uploader has not made this video available in your country"
            ),
            "unavailable.geo"
        );
        assert_eq!(
            code("UNPLAYABLE", "Music Premium is required"),
            "unavailable.preview_only"
        );
        assert_eq!(code("ERROR", "Video unavailable"), "unavailable.removed");
        assert_eq!(
            code("LOGIN_REQUIRED", "Sign in to confirm your age"),
            "auth.required"
        );
        assert_eq!(
            code("LOGIN_REQUIRED", "Sign in to confirm you're not a bot"),
            "upstream.bot_check"
        );
    }
}
