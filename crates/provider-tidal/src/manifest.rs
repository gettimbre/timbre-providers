//! `playbackinfo` manifests: base64 BTS JSON (`application/vnd.tidal.bts`)
//! and DASH MPD (`application/dash+xml`) without DRM, as one direct file or
//! an init segment plus numbered media segments.

use crate::codes;
use serde_json::Value;
use timbre_provider_sdk::PluginError;

const MAX_SEGMENTS: u64 = 4_000;
const MAX_MANIFEST_B64_BYTES: usize = 2 * 1024 * 1024;
const MAX_NUMBER_WIDTH: usize = 32;
/// Signed segment URLs stay around 1 KiB.
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_REP_ID_BYTES: usize = 256;
/// One manifest repeats its template for every segment, so a small document
/// can ask for gigabytes of URLs.
const MAX_URLS_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Media {
    Single(String),
    Segmented(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) media: Media,
    pub(crate) codec: String,
    pub(crate) container: String,
    pub(crate) mime: String,
    pub(crate) sample_rate: Option<u32>,
    pub(crate) duration_ms: Option<u64>,
}

pub(crate) fn drm() -> PluginError {
    PluginError::new(
        codes::UNAVAILABLE_DRM,
        "TIDAL only offers this stream encrypted",
        false,
    )
    .with_status(409)
}

fn bad(msg: &str) -> PluginError {
    PluginError::new(codes::UPSTREAM_DECODE, msg, true).with_status(502)
}

pub(crate) fn b64_decode(raw: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 3 / 4);
    let (mut acc, mut bits) = (0_u32, 0_u32);
    for c in raw.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

fn codec_of(codecs: &str) -> &'static str {
    let c = codecs.to_ascii_lowercase();
    if c.starts_with("mp4a") {
        "aac"
    } else if c.contains("flac") || c.contains("mqa") {
        "flac"
    } else {
        "unknown"
    }
}

pub(crate) fn parse(mime: &str, b64: &str) -> Result<Manifest, PluginError> {
    if b64.len() > MAX_MANIFEST_B64_BYTES {
        return Err(bad("manifest exceeds maximum size"));
    }
    let bytes = b64_decode(b64).ok_or_else(|| bad("manifest is not base64"))?;
    let text = String::from_utf8(bytes).map_err(|_| bad("manifest is not UTF-8"))?;
    match mime {
        "application/vnd.tidal.bts" => bts(&text),
        "application/dash+xml" => dash(&text),
        other => Err(bad(&format!("unsupported manifest type `{other}`"))),
    }
}

fn bts(text: &str) -> Result<Manifest, PluginError> {
    let v: Value = serde_json::from_str(text).map_err(|_| bad("BTS manifest is not JSON"))?;
    let enc = v
        .get("encryptionType")
        .and_then(Value::as_str)
        .unwrap_or("NONE");
    if !enc.eq_ignore_ascii_case("NONE") || v.get("keyId").is_some_and(|k| !k.is_null()) {
        return Err(drm());
    }
    let url = v
        .pointer("/urls/0")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .ok_or_else(|| bad("BTS manifest has no URL"))?;
    let mime = v
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("audio/flac");
    let codec = codec_of(v.get("codecs").and_then(Value::as_str).unwrap_or(mime));
    let container = if mime.contains("mp4") { "mp4" } else { codec };
    Ok(Manifest {
        media: Media::Single(url.to_owned()),
        codec: codec.to_owned(),
        container: container.to_owned(),
        mime: mime.to_owned(),
        sample_rate: None,
        duration_ms: None,
    })
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Opening tag `<name ...>` text, attributes included.
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(i) = xml.get(from..)?.find(&open) {
        let start = from + i;
        let after = xml.get(start + open.len()..)?;
        if after.starts_with([' ', '>', '/', '\n', '\t', '\r']) {
            let end = after.find('>')?;
            return xml.get(start..start + open.len() + end + 1);
        }
        from = start + open.len();
    }
    None
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    let rest = tag.get(i..)?;
    Some(unescape(rest.get(..rest.find('"')?)?))
}

fn element_text(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let i = xml.find(&open)? + open.len();
    let rest = xml.get(i..)?;
    let end = rest.find(&format!("</{name}>"))?;
    Some(unescape(rest.get(..end)?.trim())).filter(|s| !s.is_empty())
}

/// `PT3M20.5S` into milliseconds.
pub(crate) fn iso_duration_ms(raw: &str) -> Option<u64> {
    let body = raw.trim().strip_prefix("PT")?;
    let (mut ms, mut acc) = (0.0_f64, String::new());
    for c in body.chars() {
        let unit = match c {
            'H' => 3_600_000.0,
            'M' => 60_000.0,
            'S' => 1_000.0,
            _ => {
                acc.push(c);
                continue;
            }
        };
        ms += acc.parse::<f64>().ok()? * unit;
        acc.clear();
    }
    crate::model::whole(ms)
}

fn fill(template: &str, number: u64, rep: &str) -> String {
    let mut out = template.to_owned();
    while let Some(i) = out.find("$Number") {
        let Some(len) = out.get(i + 1..).and_then(|r| r.find('$')) else {
            break;
        };
        let spec = out.get(i + 7..i + 1 + len).unwrap_or_default();
        let width = spec
            .strip_prefix("%0")
            .and_then(|w| w.strip_suffix('d'))
            .and_then(|w| w.parse::<usize>().ok())
            .map_or(0, |w| w.min(MAX_NUMBER_WIDTH));
        out.replace_range(i..i + len + 2, &format!("{number:0width$}"));
    }
    // Last, so that an id is never read as a template itself.
    out.replace("$RepresentationID$", rep)
}

fn resolve(base: Option<&str>, rel: &str) -> Result<String, PluginError> {
    if rel.starts_with("https://") || rel.starts_with("http://") {
        return Ok(rel.to_owned());
    }
    let base = base.ok_or_else(|| bad("relative DASH URL without BaseURL"))?;
    url::Url::parse(base)
        .and_then(|b| b.join(rel))
        .map(String::from)
        .map_err(|_| bad("bad DASH URL"))
}

/// Segment URLs of one manifest, bounded one by one and in total.
struct SegmentUrls<'a> {
    base: Option<&'a str>,
    rep_id: &'a str,
    urls: Vec<String>,
    bytes: usize,
}

impl SegmentUrls<'_> {
    fn push(&mut self, template: &str, number: u64) -> Result<(), PluginError> {
        let url = resolve(self.base, &fill(template, number, self.rep_id))?;
        self.bytes = self.bytes.saturating_add(url.len());
        if url.len() > MAX_URL_BYTES || self.bytes > MAX_URLS_BYTES {
            return Err(bad("DASH segment URLs are too long"));
        }
        self.urls.push(url);
        Ok(())
    }
}

fn segment_count(xml: &str, tmpl: &str, duration_ms: Option<u64>) -> Option<u64> {
    if xml.contains("<SegmentTimeline") {
        let mut n = 0_u64;
        let mut rest = xml;
        while let Some(i) = rest.find("<S ") {
            let t = tag(rest.get(i..)?, "S")?;
            let r = attr(t, "r")
                .and_then(|r| r.parse::<i64>().ok())
                .unwrap_or(0);
            n = n
                .checked_add(1)?
                .checked_add(u64::try_from(r.max(0)).ok()?)?;
            if n > MAX_SEGMENTS {
                return None;
            }
            rest = rest.get(i + 2..)?;
        }
        return (n > 0).then_some(n);
    }
    let seg = attr(tmpl, "duration")?.parse::<u64>().ok()?;
    let scale = attr(tmpl, "timescale")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);
    let total = duration_ms?.checked_mul(scale)?;
    let unit = seg.checked_mul(1000).filter(|u| *u > 0)?;
    Some(total.div_ceil(unit))
}

fn dash(xml: &str) -> Result<Manifest, PluginError> {
    if xml.contains("ContentProtection") || xml.contains("cenc:") {
        return Err(drm());
    }
    let rep = tag(xml, "Representation").ok_or_else(|| bad("MPD without Representation"))?;
    let set = tag(xml, "AdaptationSet").unwrap_or_default();
    let codecs = attr(rep, "codecs")
        .or_else(|| attr(set, "codecs"))
        .unwrap_or_default();
    let mime = attr(rep, "mimeType")
        .or_else(|| attr(set, "mimeType"))
        .unwrap_or_else(|| "audio/mp4".to_owned());
    let duration_ms = tag(xml, "MPD")
        .and_then(|m| attr(m, "mediaPresentationDuration"))
        .and_then(|d| iso_duration_ms(&d));
    let base = element_text(xml, "BaseURL");
    let media = match tag(xml, "SegmentTemplate") {
        Some(tmpl) => {
            let rep_id = attr(rep, "id").unwrap_or_default();
            let start = attr(tmpl, "startNumber")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1_u64);
            let count = segment_count(xml, tmpl, duration_ms)
                .filter(|n| *n <= MAX_SEGMENTS)
                .ok_or_else(|| bad("DASH manifest without a usable segment list"))?;
            let media = attr(tmpl, "media").ok_or_else(|| bad("SegmentTemplate without media"))?;
            let init = attr(tmpl, "initialization");
            if rep_id.len() > MAX_REP_ID_BYTES
                || media.len().max(init.as_ref().map_or(0, String::len)) > MAX_URL_BYTES
            {
                return Err(bad("DASH segment template is too long"));
            }
            let mut segments = SegmentUrls {
                base: base.as_deref(),
                rep_id: &rep_id,
                urls: Vec::new(),
                bytes: 0,
            };
            if let Some(init) = init {
                segments.push(&init, start)?;
            }
            let end = start
                .checked_add(count)
                .ok_or_else(|| bad("DASH segment range overflow"))?;
            for n in start..end {
                segments.push(&media, n)?;
            }
            Media::Segmented(segments.urls)
        }
        None => Media::Single(
            base.filter(|b| b.starts_with("https://") || b.starts_with("http://"))
                .ok_or_else(|| bad("DASH manifest without media URL"))?,
        ),
    };
    Ok(Manifest {
        media,
        codec: codec_of(&codecs).to_owned(),
        container: "mp4".to_owned(),
        mime,
        sample_rate: attr(rep, "audioSamplingRate").and_then(|s| s.parse().ok()),
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_durations_and_templates() {
        assert_eq!(b64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(b64_decode("aGk").as_deref(), Some(&b"hi"[..]));
        assert_eq!(b64_decode("**"), None);
        assert_eq!(iso_duration_ms("PT3M20.5S"), Some(200_500));
        assert_eq!(iso_duration_ms("PT1H"), Some(3_600_000));
        assert_eq!(fill("seg-$Number$.mp4", 7, "r"), "seg-7.mp4");
        assert_eq!(
            fill("$RepresentationID$/$Number%03d$.m4s", 7, "fl"),
            "fl/007.m4s"
        );
    }

    #[test]
    fn dash_variants() -> Result<(), PluginError> {
        let seg = r#"<MPD mediaPresentationDuration="PT8S"><Period><AdaptationSet mimeType="audio/mp4">
<Representation id="FLAC,24" codecs="flac" audioSamplingRate="96000" bandwidth="2000000">
<SegmentTemplate timescale="96000" initialization="https://m.invalid/i.mp4?a=1&amp;b=2" media="https://m.invalid/$Number$.mp4" startNumber="1">
<SegmentTimeline><S d="384000" r="1"/><S d="100"/></SegmentTimeline></SegmentTemplate></Representation></AdaptationSet></Period></MPD>"#;
        let m = dash(seg)?;
        assert_eq!(m.sample_rate, Some(96_000));
        assert_eq!(m.codec, "flac");
        let Media::Segmented(urls) = &m.media else {
            return Err(PluginError::internal("not segmented"));
        };
        assert_eq!(urls.len(), 4);
        assert_eq!(
            urls.first().map(String::as_str),
            Some("https://m.invalid/i.mp4?a=1&b=2")
        );
        assert_eq!(
            urls.get(3).map(String::as_str),
            Some("https://m.invalid/3.mp4")
        );
        let single = "<MPD><Representation id=\"a\" codecs=\"mp4a.40.2\"><BaseURL>https://m.invalid/f.mp4</BaseURL></Representation></MPD>";
        assert_eq!(
            dash(single)?.media,
            Media::Single("https://m.invalid/f.mp4".into())
        );
        let prot = "<MPD><ContentProtection schemeIdUri=\"x\"/><Representation id=\"a\"/></MPD>";
        assert_eq!(
            dash(prot).err().map(|e| e.code),
            Some("unavailable.drm".into())
        );
        Ok(())
    }

    #[test]
    fn a_small_manifest_cannot_expand_into_gigabytes_of_urls() {
        let mpd = |id: &str, pad: usize, repeat: u32| {
            let pad = "a".repeat(pad);
            format!(
                r#"<MPD><Representation id="{id}" codecs="flac"><SegmentTemplate media="https://m.invalid/{pad}/$RepresentationID$/$Number$.mp4"><SegmentTimeline><S d="1" r="{repeat}"/></SegmentTimeline></SegmentTemplate></Representation></MPD>"#
            )
        };
        assert!(dash(&mpd("a", 1_024, 3_000)).is_ok());
        assert!(dash(&mpd("a", 500 * 1024, 0)).is_err(), "one long URL");
        assert!(dash(&mpd("a", 7 * 1024, 3_000)).is_err(), "too much in all");
        assert!(dash(&mpd(&"i".repeat(1_024), 0, 0)).is_err());
        assert_eq!(
            fill("$RepresentationID$/$Number$", 7, "$Number$"),
            "$Number$/7"
        );
    }

    #[test]
    fn dash_bounds_width_overflow_and_size() {
        assert_eq!(fill("$Number%0999999999d$.m4s", 7, "r").len(), 36);
        let overflow = r#"<MPD><Representation id="a" codecs="flac"><SegmentTemplate media="https://m.invalid/$Number$.mp4"><SegmentTimeline><S d="1" r="9223372036854775807"/><S d="1" r="9223372036854775807"/></SegmentTimeline></SegmentTemplate></Representation></MPD>"#;
        assert!(dash(overflow).is_err());
        let start_overflow = format!(
            r#"<MPD><Representation id="a" codecs="flac"><SegmentTemplate media="https://m.invalid/$Number$.mp4" startNumber="{}"><SegmentTimeline><S d="1" r="1"/></SegmentTimeline></SegmentTemplate></Representation></MPD>"#,
            u64::MAX
        );
        assert!(dash(&start_overflow).is_err());
        let huge = "A".repeat(MAX_MANIFEST_B64_BYTES + 1);
        assert!(parse("application/dash+xml", &huge).is_err());
    }
}
