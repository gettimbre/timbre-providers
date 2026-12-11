//! Synthetic Bandcamp pages and API payloads. HTML mirrors the live layout:
//! entity-escaped `data-tralbum` / `data-band`, an ld+json block and the
//! `/music` grid with a `data-client-items` overflow.

use serde_json::{Value, json};

pub(crate) const SUB: &str = "nightglass";
pub(crate) const GOOD_COOKIE: &str = "7%09mockIdentity%3D%3D";
pub(crate) const FAN_ID: u64 = 4242;
pub(crate) const LEAK: &str = "redownload-secret-sig";

pub(crate) fn media_size(id: u64) -> u64 {
    150_000 + id * 7
}

pub(crate) fn media(id: u64) -> Vec<u8> {
    (0..media_size(id))
        .map(|i| u8::try_from((i * 31 + id) % 251).unwrap_or(0))
        .collect()
}

fn esc(v: &Value) -> String {
    v.to_string()
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
}

fn stream(base: &str, id: u64, ts: u64) -> Value {
    json!({ "mp3-128": format!("{base}/stream/{id}?p=0&ts={ts}&t=sig{id}") })
}

fn track(
    base: &str,
    ts: u64,
    id: u64,
    n: u64,
    title: &str,
    link: Option<&str>,
    playable: bool,
) -> Value {
    json!({
        "id": id, "track_id": id, "track_num": n, "title": title, "duration": 200.4 + f64::from(u32::try_from(n).unwrap_or(0)),
        "title_link": link, "streaming": u8::from(playable),
        "file": if playable { stream(base, id, ts) } else { Value::Null },
        "artist": null,
    })
}

fn release_page(tralbum: &Value, ld: &Value, title: &str) -> String {
    let band = json!({ "id": 77, "name": "Night Glass", "image_id": 5_550_001 });
    format!(
        r#"<!DOCTYPE html><html><head><title>{title} | Night Glass</title>
<meta property="og:title" content="{title}, by Night Glass">
<script type="application/ld+json">
{ld}
</script>
<script type="text/javascript" data-tralbum="{tralbum}" data-band="{band}" data-embed="{{}}"></script>
</head><body><h2 class="trackTitle">{title}</h2></body></html>"#,
        tralbum = esc(tralbum),
        band = esc(&band),
    )
}

fn album_ld(name: &str, n: u64) -> Value {
    json!({
        "@type": "MusicAlbum", "name": name, "datePublished": "15 Mar 2024 00:00:00 GMT",
        "byArtist": { "@type": "MusicGroup", "name": "Night Glass" },
        "publisher": { "@type": "MusicGroup", "name": "Lumen Records" },
        "keywords": ["synthwave", "ambient", "Berlin"], "genre": "https://bandcamp.com/discover/electronic",
        "numTracks": n, "image": "https://f4.bcbits.com/img/a0000000901_10.jpg",
    })
}

/// `/album/first-light`: Dawn (own page), Noon (streaming off), Dusk (no page).
pub(crate) fn first_light(base: &str, ts: u64) -> String {
    let tralbum = json!({
        "art_id": 901, "artist": "Night Glass", "item_type": "album", "is_purchased": null,
        "url": "https://nightglass.bandcamp.com/album/first-light",
        "current": {
            "title": "First Light", "release_date": "15 Mar 2024 00:00:00 GMT",
            "about": "Recorded <b>at night</b> &amp; mixed at dawn.", "credits": "All by Night Glass",
            "upc": "0123456789012", "minimum_price": 7.0, "type": "album",
        },
        "packages": [{ "title": "Cassette", "price": 10.0 }],
        "trackinfo": [
            track(base, ts, 101, 1, "Dawn", Some("/track/dawn"), true),
            track(base, ts, 102, 2, "Noon", Some("/track/noon"), false),
            track(base, ts, 103, 3, "Dusk", None, true),
        ],
    });
    release_page(&tralbum, &album_ld("First Light", 3), "First Light")
}

pub(crate) fn late_hours(base: &str, ts: u64) -> String {
    let tralbum = json!({
        "art_id": 902, "artist": "Night Glass", "item_type": "album",
        "current": { "title": "Late Hours", "release_date": "02 Jan 2021 00:00:00 GMT" },
        "trackinfo": [track(base, ts, 201, 1, "Late", Some("/track/late"), true)],
    });
    release_page(
        &tralbum,
        &json!({ "@type": "MusicAlbum", "name": "Late Hours" }),
        "Late Hours",
    )
}

pub(crate) fn track_page(base: &str, ts: u64, slug: &str) -> Option<String> {
    let (id, title, playable) = match slug {
        "dawn" => (101, "Dawn", true),
        "noon" => (102, "Noon", false),
        "late" => (201, "Late", true),
        _ => return None,
    };
    let tralbum = json!({
        "art_id": 901, "artist": "Night Glass", "item_type": "track",
        "album_url": "/album/first-light",
        "current": { "title": title, "release_date": "15 Mar 2024 00:00:00 GMT", "about": null },
        "trackinfo": [track(base, ts, id, 1, title, None, playable)],
    });
    let ld = json!({ "@type": "MusicRecording", "name": title, "keywords": "synthwave, night" });
    Some(release_page(&tralbum, &ld, title))
}

pub(crate) fn music_page() -> String {
    let band = json!({ "id": 77, "name": "Night Glass", "image_id": 5_550_001 });
    let overflow = json!([{ "page_url": "/album/late-hours", "title": "Late Hours", "art_id": 902, "type": "album" }]);
    format!(
        r#"<!DOCTYPE html><html><head><meta property="og:description" content="Synth duo from Nowhere.">
<script data-band="{band}"></script></head><body>
<p id="band-name-location"><span class="title">Night Glass</span><span class="location">Nowhere</span></p>
<div id="bio-container"><p id="bio-text">Two synths &amp; a <i>tape</i> machine.</p></div>
<ol id="music-grid" data-client-items="{overflow}">
<li data-item-id="album-901" class="music-grid-item square"><a href="/album/first-light">
<div class="art"><img src="https://f4.bcbits.com/img/a0000000901_2.jpg" alt=""></div>
<p class="title">First Light</p></a></li>
<li data-item-id="track-101" class="music-grid-item square"><a href="/track/dawn">
<div class="art"><img class="lazy" src="/img/0.gif" data-original="https://f4.bcbits.com/img/a0000000901_2.jpg"></div>
<p class="title">Dawn <span class="artist-override">Night Glass feat. Echo</span></p></a></li>
</ol></body></html>"#,
        band = esc(&band),
        overflow = esc(&overflow),
    )
}

pub(crate) fn search(filter: &str) -> Value {
    let all = [
        json!({ "type": "t", "id": 101, "name": "Dawn", "band_name": "Night Glass", "album_name": "First Light",
            "item_url_root": "https://nightglass.bandcamp.com", "item_url_path": "https://nightglass.bandcamp.com/track/dawn",
            "art_id": 901, "genre_name": "electronic", "tag_names": ["electronic", "synthwave"] }),
        json!({ "type": "t", "id": 102, "name": "Noon", "band_name": "Night Glass",
            "item_url_path": "https://nightglass.bandcamp.com/track/noon", "art_id": 901 }),
        json!({ "type": "a", "id": 901, "name": "First Light", "band_name": "Night Glass",
            "item_url_path": "https://nightglass.bandcamp.com/album/first-light", "img": "https://f4.bcbits.com/img/a0000000901_3.jpg" }),
        json!({ "type": "b", "id": 77, "name": "Night Glass", "item_url_root": "https://nightglass.bandcamp.com",
            "img": "https://f4.bcbits.com/img/0005550001_3.jpg", "genre_name": "electronic" }),
        json!({ "type": "a", "id": 999, "name": "Custom Domain", "band_name": "Elsewhere",
            "item_url_path": "https://music.example.org/album/custom" }),
        json!({ "type": "f", "id": 5, "name": "a fan" }),
    ];
    let results: Vec<Value> = all
        .into_iter()
        .filter(|r| filter.is_empty() || r.get("type").and_then(Value::as_str) == Some(filter))
        .collect();
    json!({ "auto": { "results": results, "stat_params_for_tag": "" } })
}

/// Purchased collection, newest first; `token` drives `older_than_token`.
pub(crate) fn collection(base_ts: u64) -> Vec<Value> {
    let row = |i: u64, ty: &str, url: &str, title: &str, sale: (&str, u64), item_type: &str| {
        json!({
            "token": format!("{}:{}:{ty}::", base_ts - i, 9000 + i), "tralbum_type": ty, "tralbum_id": 9000 + i,
            "item_type": item_type, "item_title": title, "band_name": "Night Glass", "band_id": 77,
            "item_url": url, "item_art_id": 901, "album_title": "First Light",
            "sale_item_type": sale.0, "sale_item_id": sale.1, "purchased": "10 Apr 2024 12:00:00 GMT",
        })
    };
    vec![
        row(
            1,
            "a",
            "https://nightglass.bandcamp.com/album/first-light",
            "First Light",
            ("p", 1),
            "album",
        ),
        row(
            2,
            "t",
            "https://nightglass.bandcamp.com/track/dawn",
            "Dawn",
            ("p", 2),
            "track",
        ),
        row(
            3,
            "a",
            "https://nightglass.bandcamp.com/album/late-hours",
            "Late Hours",
            ("p", 3),
            "package",
        ),
        row(
            4,
            "t",
            "https://nightglass.bandcamp.com/track/late",
            "Late",
            ("p", 4),
            "track",
        ),
        row(
            5,
            "t",
            "https://nightglass.bandcamp.com/track/noon",
            "Noon",
            ("p", 5),
            "track",
        ),
    ]
}

/// Links exist for p1, p2, p4; p3 (package not yet shipped) has none.
pub(crate) fn redownload_urls() -> Value {
    json!({
        "p1": format!("https://bandcamp.com/download?from=collection&payment_id=1&sig={LEAK}"),
        "p2": format!("https://bandcamp.com/download?from=collection&payment_id=2&sig={LEAK}"),
        "p4": format!("https://bandcamp.com/download?from=collection&payment_id=4&sig={LEAK}"),
    })
}

pub(crate) fn wishlist(base_ts: u64) -> Vec<Value> {
    vec![json!({
        "token": format!("{}:1:a::", base_ts - 1), "tralbum_type": "a", "item_type": "album",
        "item_title": "Late Hours", "band_name": "Night Glass", "item_url": "https://nightglass.bandcamp.com/album/late-hours",
        "item_art_id": 902,
    })]
}

pub(crate) fn following(base_ts: u64) -> Vec<Value> {
    vec![json!({
        "token": format!("{}:77", base_ts - 1), "band_id": 77, "name": "Night Glass", "image_id": 5_550_001,
        "url_hints": { "subdomain": SUB, "custom_domain": null },
    })]
}
