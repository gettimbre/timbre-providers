//! Zero-dependency Apple Music TTML parser.
//!
//! Converts Apple Music `syllable-lyrics` (word/syllable-timed TTML) and
//! `lyrics` (line-timed or plain TTML) into Timbre's monotonic `LyricLine`
//! representation, preserving word spacing, joining syllables within a word,
//! keeping background vocal cues (`x-bg`), and skipping inline translation /
//! transliteration overlays (`x-translation`, `x-roman`).

use timbre_provider_sdk::LyricLine;

const MAX_TTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_LYRIC_LINES: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedTtml {
    pub(crate) language: Option<String>,
    pub(crate) timing: TtmlTiming,
    pub(crate) lines: Vec<LyricLine>,
    pub(crate) plain_text: String,
    pub(crate) songwriters: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TtmlTiming {
    Word,
    Line,
    Plain,
}

/// Parse an Apple Music TTML document into timed lines and/or plain text.
pub(crate) fn parse_ttml(xml: &str) -> Option<ParsedTtml> {
    if xml.is_empty() || xml.len() > MAX_TTML_BYTES {
        return None;
    }

    let mut parser = XmlCursor::new(xml);
    let mut acc = TtmlAccumulator::default();

    while let Some(tok) = parser.next_token() {
        acc.step(tok);
    }

    acc.finish()
}

#[derive(Default)]
struct TtmlAccumulator {
    language: Option<String>,
    declared_timing: Option<TtmlTiming>,
    songwriters: Vec<String>,
    timed_lines: Vec<LyricLine>,
    plain_lines: Vec<String>,
    in_body: bool,
    in_songwriter: bool,
    songwriter_buf: String,
    p_state: Option<ParagraphState>,
}

impl TtmlAccumulator {
    fn step(&mut self, tok: Token<'_>) {
        match tok {
            Token::StartTag {
                name,
                attrs,
                self_closing,
            } => self.on_start(local_name(name), &attrs, self_closing),
            Token::EndTag { name } => self.on_end(local_name(name)),
            Token::Text(raw) => self.on_text(raw),
        }
    }

    fn on_start(&mut self, local: &str, attrs: &[(&str, &str)], self_closing: bool) {
        if local == "tt" {
            if let Some(lang) = attr(attrs, "xml:lang").or_else(|| attr(attrs, "lang")) {
                let decoded = decode_entities(lang).trim().to_owned();
                if !decoded.is_empty() {
                    self.language = Some(decoded);
                }
            }
            if let Some(timing) = attr(attrs, "itunes:timing").or_else(|| attr(attrs, "timing")) {
                self.declared_timing = match timing.trim().to_ascii_lowercase().as_str() {
                    "word" | "syllable" => Some(TtmlTiming::Word),
                    "line" => Some(TtmlTiming::Line),
                    "none" => Some(TtmlTiming::Plain),
                    _ => None,
                };
            }
        } else if local == "body" && !self_closing {
            self.in_body = true;
        } else if local == "songwriter" && !self_closing {
            self.in_songwriter = true;
            self.songwriter_buf.clear();
        } else if self.in_body && local == "p" && !self_closing {
            let begin_ms = attr(attrs, "begin").and_then(parse_timestamp_ms);
            self.p_state = Some(ParagraphState::new(begin_ms));
        } else if let Some(ref mut ps) = self.p_state {
            if local == "span" {
                let role = attr(attrs, "ttm:role")
                    .or_else(|| attr(attrs, "role"))
                    .unwrap_or("");
                let skip = matches!(role, "x-translation" | "x-roman");
                let is_bg = role == "x-bg";
                if !skip && let Some(ms) = attr(attrs, "begin").and_then(parse_timestamp_ms) {
                    ps.note_span_begin(ms);
                }
                if is_bg && !ps.is_skipping() {
                    ps.prepare_bg_span();
                }
                if !self_closing {
                    ps.push_span(skip);
                }
            } else if local == "br" && !ps.is_skipping() {
                ps.push_break();
            }
        }
    }

    fn on_end(&mut self, local: &str) {
        if local == "body" {
            self.in_body = false;
        } else if local == "songwriter" && self.in_songwriter {
            self.in_songwriter = false;
            let sw = self.songwriter_buf.trim();
            if !sw.is_empty() && self.songwriters.len() < 16 {
                self.songwriters.push(sw.to_owned());
            }
            self.songwriter_buf.clear();
        } else if local == "p"
            && let Some(ps) = self.p_state.take()
        {
            let start_ms = ps.effective_begin();
            let text = ps.finish_text();
            if !text.is_empty() {
                if self.plain_lines.len() < MAX_LYRIC_LINES {
                    self.plain_lines.push(text.clone());
                }
                if let Some(start_ms) = start_ms
                    && self.timed_lines.len() < MAX_LYRIC_LINES
                {
                    self.timed_lines.push(LyricLine { start_ms, text });
                }
            }
        } else if local == "span"
            && let Some(ref mut ps) = self.p_state
        {
            ps.pop_span();
        }
    }

    fn on_text(&mut self, raw: &str) {
        if self.in_songwriter {
            self.songwriter_buf.push_str(&decode_entities(raw));
        } else if let Some(ref mut ps) = self.p_state
            && !ps.is_skipping()
        {
            ps.push_text(&decode_entities(raw));
        }
    }

    fn finish(mut self) -> Option<ParsedTtml> {
        if self.plain_lines.is_empty() && self.timed_lines.is_empty() {
            return None;
        }
        let timing =
            if self.timed_lines.is_empty() || self.declared_timing == Some(TtmlTiming::Plain) {
                self.timed_lines.clear();
                TtmlTiming::Plain
            } else {
                self.declared_timing.unwrap_or(TtmlTiming::Line)
            };
        self.timed_lines.sort_by_key(|line| line.start_ms);
        let plain_text = if self.plain_lines.is_empty() {
            self.timed_lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            self.plain_lines.join("\n")
        };
        Some(ParsedTtml {
            language: self.language,
            timing,
            lines: self.timed_lines,
            plain_text,
            songwriters: self.songwriters,
        })
    }
}

/// Format parsed synced lines as standard `[mm:ss.xx]` LRC text.
#[cfg(test)]
pub(crate) fn to_lrc(lines: &[LyricLine]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    for line in lines {
        let mins = line.start_ms / 60_000;
        let secs = (line.start_ms % 60_000) / 1_000;
        let centis = (line.start_ms % 1_000) / 10;
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = write!(out, "[{mins:02}:{secs:02}.{centis:02}]{}", line.text);
    }
    out
}

/// Parse TTML clock/offset timestamps:
/// - `HH:MM:SS.mmm`
/// - `MM:SS.mmm` / `MM:SS`
/// - `SS.mmm` / `SSs` / `NNNms`
pub(crate) fn parse_timestamp_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(ms_str) = s.strip_suffix("ms") {
        let (whole, _) = ms_str.split_once('.').unwrap_or((ms_str, ""));
        return whole.trim().parse::<u64>().ok();
    }
    if let Some(sec_str) = s.strip_suffix('s') {
        return parse_seconds_ms(sec_str);
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [sec] => parse_seconds_ms(sec),
        [min, sec] => {
            let m: u64 = min.trim().parse().ok()?;
            let s_ms = parse_seconds_ms(sec)?;
            Some(m.saturating_mul(60_000).saturating_add(s_ms))
        }
        [hour, min, sec] => {
            let h: u64 = hour.trim().parse().ok()?;
            let m: u64 = min.trim().parse().ok()?;
            let s_ms = parse_seconds_ms(sec)?;
            Some(
                h.saturating_mul(3_600_000)
                    .saturating_add(m.saturating_mul(60_000))
                    .saturating_add(s_ms),
            )
        }
        _ => None,
    }
}

fn parse_seconds_ms(raw: &str) -> Option<u64> {
    let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
    let secs: u64 = whole.trim().parse().ok()?;
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<u64>().ok()?.saturating_mul(100),
        2 => frac.parse::<u64>().ok()?.saturating_mul(10),
        _ => frac.get(..3)?.parse::<u64>().ok()?,
    };
    Some(secs.saturating_mul(1_000).saturating_add(frac_ms))
}

struct ParagraphState {
    p_begin: Option<u64>,
    earliest_span_begin: Option<u64>,
    buf: String,
    skip_stack: Vec<bool>,
    pending_space: bool,
}

impl ParagraphState {
    fn new(p_begin: Option<u64>) -> Self {
        Self {
            p_begin,
            earliest_span_begin: None,
            buf: String::new(),
            skip_stack: Vec::new(),
            pending_space: false,
        }
    }

    fn note_span_begin(&mut self, ms: u64) {
        self.earliest_span_begin = Some(match self.earliest_span_begin {
            Some(prev) => prev.min(ms),
            None => ms,
        });
    }

    fn effective_begin(&self) -> Option<u64> {
        self.p_begin.or(self.earliest_span_begin)
    }

    fn is_skipping(&self) -> bool {
        self.skip_stack.iter().any(|&skip| skip)
    }

    fn push_span(&mut self, skip: bool) {
        if self.skip_stack.len() < 32 {
            self.skip_stack.push(skip);
        }
    }

    fn pop_span(&mut self) {
        let _ = self.skip_stack.pop();
    }

    fn prepare_bg_span(&mut self) {
        if !self.buf.is_empty() {
            self.pending_space = true;
        }
    }

    fn push_break(&mut self) {
        if !self.buf.is_empty() {
            self.pending_space = true;
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let leading_ws = text.chars().next().is_some_and(char::is_whitespace);
        let trailing_ws = text.chars().last().is_some_and(char::is_whitespace);
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            if !self.buf.is_empty() {
                self.pending_space = true;
            }
            return;
        }
        if (self.pending_space || leading_ws) && !self.buf.is_empty() {
            self.buf.push(' ');
        }
        self.pending_space = false;
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                self.buf.push(' ');
            }
            self.buf.push_str(w);
        }
        if trailing_ws {
            self.pending_space = true;
        }
    }

    fn finish_text(self) -> String {
        self.buf.trim().to_owned()
    }
}

enum Token<'a> {
    StartTag {
        name: &'a str,
        attrs: Vec<(&'a str, &'a str)>,
        self_closing: bool,
    },
    EndTag {
        name: &'a str,
    },
    Text(&'a str),
}

struct XmlCursor<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlCursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn next_token(&mut self) -> Option<Token<'a>> {
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                let slice = rest.get(..end).unwrap_or("");
                self.pos = self.pos.saturating_add(end);
                return Some(Token::Text(slice));
            }
            if rest.starts_with("<!--") {
                if let Some(end) = rest.find("-->") {
                    self.pos = self.pos.saturating_add(end + 3);
                } else {
                    self.pos = self.src.len();
                }
                continue;
            }
            if rest.starts_with("<![CDATA[") {
                if let Some(end) = rest.find("]]>") {
                    let body = rest.get(9..end).unwrap_or("");
                    self.pos = self.pos.saturating_add(end + 3);
                    return Some(Token::Text(body));
                }
                self.pos = self.src.len();
                return None;
            }
            if rest.starts_with("<?") || rest.starts_with("<!") {
                if let Some(end) = rest.find('>') {
                    self.pos = self.pos.saturating_add(end + 1);
                } else {
                    self.pos = self.src.len();
                }
                continue;
            }
            let close = find_tag_end(rest)?;
            let inside = rest.get(1..close).unwrap_or("").trim();
            self.pos = self.pos.saturating_add(close + 1);
            if inside.is_empty() {
                continue;
            }
            if let Some(end_name) = inside.strip_prefix('/') {
                let name = end_name
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('/');
                return Some(Token::EndTag { name });
            }
            let (body, self_closing) = match inside.strip_suffix('/') {
                Some(stripped) => (stripped.trim_end(), true),
                None => (inside, false),
            };
            let (name, attr_src) = split_tag_name(body);
            let attrs = parse_attrs(attr_src);
            return Some(Token::StartTag {
                name,
                attrs,
                self_closing,
            });
        }
    }
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            Some(_) | None => {}
        }
    }
    None
}

fn split_tag_name(body: &str) -> (&str, &str) {
    let end = body
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(body.len());
    (body.get(..end).unwrap_or(""), body.get(end..).unwrap_or(""))
}

fn parse_attrs(mut s: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    while out.len() < 32 {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let Some(eq) = s.find('=') else {
            break;
        };
        let key = s.get(..eq).unwrap_or("").trim();
        let after_eq = s.get(eq + 1..).unwrap_or("").trim_start();
        let Some(quote) = after_eq
            .bytes()
            .next()
            .filter(|b| *b == b'"' || *b == b'\'')
        else {
            break;
        };
        let val_rest = after_eq.get(1..).unwrap_or("");
        let Some(end) = val_rest.find(char::from(quote)) else {
            break;
        };
        let val = val_rest.get(..end).unwrap_or("");
        if !key.is_empty() {
            out.push((key, val));
        }
        s = val_rest.get(end + 1..).unwrap_or("");
    }
    out
}

fn attr<'a>(attrs: &[(&'a str, &'a str)], wanted: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(wanted))
        .map(|(_, v)| *v)
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

pub(crate) fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(rest.get(..amp).unwrap_or(""));
        let tail = rest.get(amp + 1..).unwrap_or("");
        if let Some(semi) = tail.find(';').filter(|&i| i <= 12) {
            let ent = tail.get(..semi).unwrap_or("");
            if let Some(decoded) = decode_entity(ent) {
                out.push(decoded);
                rest = tail.get(semi + 1..).unwrap_or("");
                continue;
            }
        }
        out.push('&');
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn decode_entity(ent: &str) -> Option<char> {
    match ent {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let num_str = ent.strip_prefix('#')?;
            let code = if let Some(hex) = num_str
                .strip_prefix('x')
                .or_else(|| num_str.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num_str.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_syllable_level_ttml_preserving_word_and_syllable_boundaries() -> Result<(), String> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="Word" xml:lang="en">
  <head>
    <metadata>
      <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
        <songwriters>
          <songwriter>Jane Doe</songwriter>
          <songwriter>John Smith</songwriter>
        </songwriters>
      </iTunesMetadata>
    </metadata>
  </head>
  <body dur="03:12.000">
    <div begin="00:12.340" end="00:25.000">
      <p begin="00:12.340" end="00:15.500" itunes:key="L1">
        <span begin="00:12.340" end="00:12.700">Hel</span><span begin="00:12.700" end="00:13.100">lo</span>
        <span begin="00:13.200" end="00:14.000">world &amp; sky</span>
        <span ttm:role="x-bg" begin="00:14.100" end="00:15.400">(<span begin="00:14.100" end="00:14.700">oh</span> <span begin="00:14.800" end="00:15.400">yeah</span>)</span>
        <span ttm:role="x-translation" xml:lang="es">hola mundo</span>
      </p>
      <p end="00:20.000" itunes:key="L2"><span begin="00:16.050" end="00:17.000">Sec</span><span begin="00:17.000" end="00:18.000">ond</span> <span begin="00:18.100" end="00:19.500">line&#39;s here</span></p>
    </div>
  </body>
</tt>"#;

        let parsed = parse_ttml(xml).ok_or("expected parsed TTML")?;
        assert_eq!(parsed.language.as_deref(), Some("en"));
        assert_eq!(parsed.timing, TtmlTiming::Word);
        assert_eq!(parsed.songwriters, vec!["Jane Doe", "John Smith"]);
        assert_eq!(
            parsed.lines,
            vec![
                LyricLine {
                    start_ms: 12_340,
                    text: "Hello world & sky (oh yeah)".to_owned(),
                },
                LyricLine {
                    start_ms: 16_050,
                    text: "Second line's here".to_owned(),
                },
            ]
        );
        assert_eq!(
            to_lrc(&parsed.lines),
            "[00:12.34]Hello world & sky (oh yeah)\n[00:16.05]Second line's here"
        );
        Ok(())
    }

    #[test]
    fn parses_line_level_and_sorts_out_of_order_cues() -> Result<(), String> {
        let xml = r#"<tt itunes:timing="Line" xml:lang="ru">
          <body><div>
            <p begin="1:02.5">Later</p>
            <p begin="00:05.125">First</p>
            <p begin="01:02:03.456">Hour mark</p>
          </div></body>
        </tt>"#;
        let parsed = parse_ttml(xml).ok_or("expected parsed TTML")?;
        assert_eq!(parsed.timing, TtmlTiming::Line);
        assert_eq!(parsed.language.as_deref(), Some("ru"));
        assert_eq!(
            parsed.lines,
            vec![
                LyricLine {
                    start_ms: 5_125,
                    text: "First".to_owned(),
                },
                LyricLine {
                    start_ms: 62_500,
                    text: "Later".to_owned(),
                },
                LyricLine {
                    start_ms: 3_723_456,
                    text: "Hour mark".to_owned(),
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn parses_plain_ttml_without_timestamps() -> Result<(), String> {
        let xml = r#"<tt itunes:timing="None" xml:lang="en">
          <body><div>
            <p>Line one</p>
            <p>Line two<br/>continued</p>
          </div></body>
        </tt>"#;
        let parsed = parse_ttml(xml).ok_or("expected plain TTML")?;
        assert_eq!(parsed.timing, TtmlTiming::Plain);
        assert_eq!(parsed.lines, Vec::new());
        assert_eq!(parsed.plain_text, "Line one\nLine two continued");
        Ok(())
    }

    #[test]
    fn parses_various_timestamp_formats_and_entities() {
        assert_eq!(parse_timestamp_ms("00:12.34"), Some(12_340));
        assert_eq!(parse_timestamp_ms("00:12.345"), Some(12_345));
        assert_eq!(parse_timestamp_ms("00:12.3"), Some(12_300));
        assert_eq!(parse_timestamp_ms("00:12"), Some(12_000));
        assert_eq!(parse_timestamp_ms("12.5s"), Some(12_500));
        assert_eq!(parse_timestamp_ms("1250ms"), Some(1_250));
        assert_eq!(parse_timestamp_ms("1:02:03.4"), Some(3_723_400));
        assert_eq!(parse_timestamp_ms("bad"), None);
        assert_eq!(
            decode_entities("Rock &amp; Roll &quot;&#x2605;&quot; &#39;ok&#39;"),
            "Rock & Roll \"\u{2605}\" 'ok'"
        );
    }

    #[test]
    fn malformed_or_empty_xml_does_not_panic() {
        assert_eq!(parse_ttml(""), None);
        assert_eq!(parse_ttml("<<<not xml"), None);
        assert_eq!(parse_ttml("<tt><body><p begin=\"0\">unclosed"), None);
    }
}
