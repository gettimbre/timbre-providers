//! Line-timed lyrics from the music app client.
//!
//! The music app answers a lyrics browse with cue times only for some
//! anonymous visitor ids, an upstream experiment bucket; every other visitor
//! gets the same lines as a static layout. So a visitor that got cues is kept
//! for the life of the process, and until one is found each call tries a
//! couple of new ones. The linked session never goes to this client.

use crate::catalog::Api;
use crate::client::Client;
use crate::parse::find_key;
use serde_json::{Value, json};

const LYRIC_LINES_MAX: usize = 2_000;
/// New visitors tried per call while none is known; each answer is ~600 KB.
const NEW_VISITOR_TRIES: usize = 2;

fn cue_start_ms(entry: &Value) -> Option<u64> {
    let start = entry.pointer("/cueRange/startTimeMilliseconds")?;
    start
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| start.as_u64())
}

/// The `lyrics` answer with `lines[].start_ms` from a music app lyrics page,
/// or `None` unless every line has a cue.
pub(crate) fn timed_answer(resp: &Value) -> Option<Value> {
    let data = find_key(resp, "timedLyricsData", 0)?.as_array()?;
    let lines = data
        .iter()
        .take(LYRIC_LINES_MAX)
        .map(|entry| {
            let text = entry.get("lyricLine").and_then(Value::as_str)?;
            Some(json!({ "start_ms": cue_start_ms(entry)?, "text": text }))
        })
        .collect::<Option<Vec<Value>>>()
        .filter(|lines| !lines.is_empty())?;
    let body = lines
        .iter()
        .filter_map(|l| l.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let source = find_key(resp, "sourceMessage", 0)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    Some(json!({ "lyrics": [{ "text": body, "lines": lines, "description": source }] }))
}

/// Timed lyrics for `browse_id`, or `None` to fall back to the web text.
pub(crate) fn timed(api: &Api<'_>, browse_id: &str) -> Option<Value> {
    let web = api.web;
    let known = web
        .cfg
        .visitor_data
        .clone()
        .or_else(|| web.lyrics_visitor.lock().ok().and_then(|slot| slot.clone()));
    let tries = if known.is_some() {
        1
    } else {
        NEW_VISITOR_TRIES
    };
    for _ in 0..tries {
        let resp = web
            .post_as(
                "browse",
                &[],
                json!({ "browseId": browse_id }),
                Client::AndroidMusic,
                None,
                known.as_deref(),
            )
            .ok()?;
        if let Some(answer) = timed_answer(&resp) {
            if known.is_none() {
                remember(api, &resp);
            }
            return Some(answer);
        }
    }
    None
}

fn remember(api: &Api<'_>, resp: &Value) {
    let visitor = resp
        .pointer("/responseContext/visitorData")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= 1024);
    if let (Some(visitor), Ok(mut slot)) = (visitor, api.web.lyrics_visitor.lock()) {
        *slot = Some(visitor.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::timed_answer;
    use serde_json::json;

    #[test]
    fn every_line_needs_a_cue() {
        let page = |data| {
            json!({ "contents": { "lyricsData": {
            "timedLyricsData": data, "sourceMessage": " Source: X " } } })
        };
        let timed = page(json!([
            { "lyricLine": "a", "cueRange": { "startTimeMilliseconds": "0" } },
            { "lyricLine": "b", "cueRange": { "startTimeMilliseconds": 1500 } }
        ]));
        assert_eq!(
            timed_answer(&timed),
            Some(
                json!({ "lyrics": [{ "text": "a\nb", "description": "Source: X",
                "lines": [{ "start_ms": 0, "text": "a" }, { "start_ms": 1500, "text": "b" }] }] })
            )
        );
        let one_missing = page(json!([
            { "lyricLine": "a", "cueRange": { "startTimeMilliseconds": "0" } },
            { "lyricLine": "b" }
        ]));
        assert_eq!(timed_answer(&one_missing), None);
        let bad_number = page(json!([
            { "lyricLine": "a", "cueRange": { "startTimeMilliseconds": "-5" } }
        ]));
        assert_eq!(timed_answer(&bad_number), None);
        assert_eq!(timed_answer(&page(json!([]))), None);
    }
}
