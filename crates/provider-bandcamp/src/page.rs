//! Scraping helpers for Bandcamp HTML: entity-escaped `data-*` JSON
//! attributes, `application/ld+json`, meta tags and the `/music` grid.

use serde_json::Value;

/// Decodes the named and numeric HTML entities Bandcamp emits.
pub(crate) fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(rest.get(..i).unwrap_or(""));
        let tail = rest.get(i..).unwrap_or("");
        let Some(end) = tail.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = tail.get(1..).unwrap_or("");
            continue;
        };
        let ent = tail.get(1..end).unwrap_or("");
        let ch = match ent {
            "quot" => Some('"'),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        if let Some(c) = ch {
            out.push(c);
            rest = tail.get(end + 1..).unwrap_or("");
        } else {
            out.push('&');
            rest = tail.get(1..).unwrap_or("");
        }
    }
    out.push_str(rest);
    out
}

/// Raw value of the first `name="..."` (or single-quoted) attribute in `html`.
pub(crate) fn attr<'a>(html: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(pos) = html.get(from..)?.find(name) {
        let at = from + pos;
        let before_ok = at == 0
            || html
                .as_bytes()
                .get(at - 1)
                .is_some_and(u8::is_ascii_whitespace);
        let after = html.get(at + name.len()..)?;
        if before_ok && let Some(after) = after.strip_prefix('=') {
            let quote = after.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = after.get(1..)?;
                return body.find(quote).and_then(|e| body.get(..e));
            }
        }
        from = at + name.len();
    }
    None
}

/// JSON carried by an entity-escaped attribute such as `data-tralbum`.
pub(crate) fn attr_json(html: &str, name: &str) -> Option<Value> {
    serde_json::from_str(&unescape(attr(html, name)?)).ok()
}

/// First `application/ld+json` script block.
pub(crate) fn ld_json(html: &str) -> Option<Value> {
    let start = html.find("application/ld+json")?;
    let open = html.get(start..)?.find('>')? + start + 1;
    let close = html.get(open..)?.find("</script>")? + open;
    serde_json::from_str(html.get(open..close)?.trim()).ok()
}

/// `content` of `<meta property|name="{key}">`.
pub(crate) fn meta(html: &str, key: &str) -> Option<String> {
    tags(html, "<meta").find_map(|tag| {
        let hit = [attr(tag, "property"), attr(tag, "name")]
            .into_iter()
            .flatten()
            .any(|v| v == key);
        hit.then(|| attr(tag, "content").map(unescape))?
    })
}

/// Every opening tag starting with `open` (e.g. `<meta`), up to its `>`.
fn tags<'a>(html: &'a str, open: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    html.match_indices(open).filter_map(move |(i, _)| {
        let rest = html.get(i..)?;
        rest.find('>').and_then(|e| rest.get(..=e))
    })
}

pub(crate) fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let text = unescape(&out);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Inner text of the first element carrying `marker` (an id or class).
pub(crate) fn element_text(html: &str, marker: &str, close: &str) -> Option<String> {
    let at = html.find(marker)?;
    let open = html.get(at..)?.find('>')? + at + 1;
    let end = html.get(open..)?.find(close)? + open;
    Some(strip_tags(html.get(open..end)?)).filter(|s| !s.is_empty())
}

/// One release tile of the `/music` grid.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GridItem {
    pub(crate) href: String,
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
    pub(crate) art: Option<String>,
}

/// Tiles from `<li class="music-grid-item">` plus the JSON overflow in
/// `data-client-items` that Bandcamp lazily renders.
pub(crate) fn grid(html: &str) -> Vec<GridItem> {
    let mut out: Vec<GridItem> = html
        .split("<li")
        .skip(1)
        .filter(|chunk| chunk.contains("music-grid-item"))
        .filter_map(|chunk| {
            let chunk = chunk.split("</li>").next().unwrap_or(chunk);
            let href = unescape(attr(chunk, "href")?);
            let title_html = chunk.split("class=\"title\"").nth(1)?;
            let title_html = title_html.get(title_html.find('>')? + 1..)?;
            let title_html = title_html.split("</p>").next().unwrap_or(title_html);
            let artist = element_text(title_html, "artist-override", "</span>");
            let title = match title_html.find("<span") {
                Some(i) => strip_tags(title_html.get(..i).unwrap_or("")),
                None => strip_tags(title_html),
            };
            let art = attr(chunk, "data-original")
                .or_else(|| attr(chunk, "src"))
                .map(unescape);
            Some(GridItem {
                href,
                title,
                artist,
                art,
            })
        })
        .collect();
    let extra = attr_json(html, "data-client-items");
    for v in extra
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(href) = v.get("page_url").and_then(Value::as_str) else {
            continue;
        };
        if out.iter().any(|g| g.href == href) {
            continue;
        }
        out.push(GridItem {
            href: href.to_owned(),
            title: v
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            artist: v.get("artist").and_then(Value::as_str).map(str::to_owned),
            art: v
                .get("art_id")
                .and_then(Value::as_u64)
                .map(|a| format!("https://f4.bcbits.com/img/a{a:010}_2.jpg")),
        });
    }
    out.retain(|g| !g.title.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_attrs_and_grid() {
        assert_eq!(
            unescape("a &amp; b &quot;c&quot; &#39;d&#x27; &bogus x"),
            "a & b \"c\" 'd' &bogus x"
        );
        let html = r#"<div data-tralbum="{&quot;art_id&quot;:7,&quot;t&quot;:&quot;A &amp; B&quot;}" data-band='{"id":1}'>"#;
        let tr = attr_json(html, "data-tralbum").unwrap_or_default();
        assert_eq!(tr.get("t").and_then(Value::as_str), Some("A & B"));
        assert!(attr_json(html, "data-band").is_some());
        let page = r#"<meta property="og:title" content="X &amp; Y"><script type="application/ld+json">{"@type":"MusicAlbum"}</script>
<ol id="music-grid" data-client-items="[{&quot;page_url&quot;:&quot;/album/late&quot;,&quot;title&quot;:&quot;Late&quot;,&quot;art_id&quot;:5}]">
<li class="music-grid-item" data-item-id="album-1"><a href="/album/one"><div class="art"><img src="https://f4.bcbits.com/img/a0000000001_2.jpg"></div>
<p class="title">One <span class="artist-override">Guest</span></p></a></li></ol>"#;
        assert_eq!(meta(page, "og:title").as_deref(), Some("X & Y"));
        assert!(ld_json(page).is_some());
        let g = grid(page);
        assert_eq!(g.len(), 2);
        assert_eq!(g.first().map(|x| x.title.as_str()), Some("One"));
        assert_eq!(g.first().and_then(|x| x.artist.as_deref()), Some("Guest"));
        assert_eq!(g.get(1).map(|x| x.href.as_str()), Some("/album/late"));
    }
}
