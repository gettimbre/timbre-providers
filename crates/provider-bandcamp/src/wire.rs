//! Bandcamp album/track pages, search hits and fan API entries into
//! Metadata v2 wire items.

use crate::model::{
    Native, art_key, art_url, calendar_date, image_id, native_of_url, permalink, whole, wire_id,
};
use crate::page::{attr_json, ld_json, strip_tags};
use serde_json::{Map, Value, json};

pub(crate) const PUBLIC: &str = "public";
pub(crate) const ACCOUNT: &str = "account";

pub(crate) fn mp3_formats() -> Value {
    json!([{ "codec": "mp3", "bitrate_kbps": 128, "lossless": false }])
}

pub(crate) fn finish(v: Value) -> Value {
    match v {
        Value::Object(mut m) => {
            m.retain(|_, x| !x.is_null() && x.as_array().is_none_or(|a| !a.is_empty()));
            Value::Object(m)
        }
        other => other,
    }
}

fn s<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
}

fn put_art(m: &mut Map<String, Value>, key: Option<String>) {
    if let Some(k) = key {
        m.insert("art_url".into(), json!(art_url(&k)));
        m.insert("art_key".into(), json!(k));
    }
}

fn artist_credit(sub: &str, name: &str) -> Value {
    json!([{ "id": wire_id(&Native::Artist(sub.to_owned())), "name": name, "role": "main" }])
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(x)) => x
            .split(',')
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// Parsed album or track page.
pub(crate) struct Release {
    pub(crate) native: Native,
    pub(crate) tralbum: Value,
    ld: Value,
    band: Value,
}

impl Release {
    pub(crate) fn parse(native: Native, html: &str) -> Option<Self> {
        let tralbum = attr_json(html, "data-tralbum")?;
        Some(Self {
            native,
            tralbum,
            ld: ld_json(html).unwrap_or(Value::Null),
            band: attr_json(html, "data-band").unwrap_or(Value::Null),
        })
    }

    pub(crate) fn sub(&self) -> &str {
        match &self.native {
            Native::Album(s, _)
            | Native::Track(s, _)
            | Native::AlbumTrack(s, _, _)
            | Native::Artist(s) => s,
            Native::Collection | Native::Wishlist => "",
        }
    }

    pub(crate) fn tracks_raw(&self) -> Vec<&Value> {
        self.tralbum
            .get("trackinfo")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect()
    }

    fn artist(&self) -> String {
        s(&self.tralbum, "/artist")
            .or_else(|| s(&self.ld, "/byArtist/name"))
            .or_else(|| s(&self.band, "/name"))
            .unwrap_or(self.sub())
            .to_owned()
    }

    fn art(&self) -> Option<String> {
        art_key(self.tralbum.get("art_id").and_then(Value::as_u64), true).or_else(|| {
            s(&self.ld, "/image")
                .and_then(image_id)
                .and_then(|(i, r)| art_key(Some(i), r))
        })
    }

    fn album_native(&self) -> Option<Native> {
        match &self.native {
            Native::Album(..) => Some(self.native.clone()),
            Native::AlbumTrack(sub, slug, _) => Some(Native::Album(sub.clone(), slug.clone())),
            _ => s(&self.tralbum, "/album_url").and_then(|u| native_of_url(u, Some(self.sub()))),
        }
    }

    /// Release-level metadata shared by the album item and a single-track page.
    fn common(&self, m: &mut Map<String, Value>) {
        let cur = self.tralbum.get("current").unwrap_or(&Value::Null);
        let date = s(cur, "/release_date")
            .or_else(|| s(&self.ld, "/datePublished"))
            .and_then(calendar_date);
        m.insert(
            "year".into(),
            json!(
                date.as_deref()
                    .and_then(|d| d.get(..4))
                    .and_then(|y| y.parse::<u32>().ok())
            ),
        );
        m.insert("release_date".into(), json!(date));
        let label = s(&self.ld, "/publisher/name")
            .filter(|p| *p != self.artist())
            .or_else(|| {
                (self.band.get("is_label").and_then(Value::as_bool) == Some(true))
                    .then(|| s(&self.band, "/name"))
                    .flatten()
            });
        m.insert("label".into(), json!(label));
        let mut tags = strings(self.ld.get("keywords"));
        tags.dedup();
        let genres = strings(self.ld.get("genre"))
            .into_iter()
            .map(|g| g.rsplit('/').next().unwrap_or(&g).replace('-', " "))
            .collect::<Vec<_>>();
        m.insert("tags".into(), json!(tags));
        m.insert("genres".into(), json!(genres));
        m.insert(
            "description".into(),
            json!(s(cur, "/about").map(strip_tags)),
        );
        m.insert("upc".into(), json!(s(cur, "/upc")));
        m.insert("permalink_url".into(), json!(permalink(&self.native)));
        m.insert("scope".into(), json!(PUBLIC));
        put_art(m, self.art());
    }

    pub(crate) fn album_item(&self) -> Option<Value> {
        let native = self.album_native()?;
        let title = s(&self.tralbum, "/current/title").or_else(|| s(&self.ld, "/name"))?;
        let mut m = Map::new();
        m.insert("kind".into(), json!("album"));
        m.insert("id".into(), json!(wire_id(&native)));
        m.insert("native".into(), json!(native.encode()));
        m.insert("title".into(), json!(title));
        m.insert("artists".into(), artist_credit(self.sub(), &self.artist()));
        self.common(&mut m);
        let count = self.tracks_raw().len() as u64;
        m.insert(
            "track_count".into(),
            json!(
                self.ld
                    .get("numTracks")
                    .and_then(Value::as_u64)
                    .unwrap_or(count)
            ),
        );
        m.insert(
            "album_type".into(),
            json!(if count <= 1 { "single" } else { "album" }),
        );
        Some(finish(Value::Object(m)))
    }

    pub(crate) fn track_native(&self, t: &Value) -> Option<Native> {
        if let Native::Track(..) = self.native {
            return Some(self.native.clone());
        }
        if let Some(n) = s(t, "/title_link").and_then(|l| native_of_url(l, Some(self.sub())))
            && matches!(n, Native::Track(..))
        {
            return Some(n);
        }
        let n = u32::try_from(t.get("track_num").and_then(Value::as_u64)?).ok()?;
        let Native::Album(sub, slug) = self.album_native()? else {
            return None;
        };
        Some(Native::AlbumTrack(sub, slug, n))
    }

    pub(crate) fn track_item(&self, t: &Value) -> Option<Value> {
        let native = self.track_native(t)?;
        let mut m = Map::new();
        if matches!(self.native, Native::Track(..)) {
            self.common(&mut m);
        } else {
            put_art(&mut m, self.art());
            m.insert("permalink_url".into(), json!(permalink(&native)));
            m.insert("scope".into(), json!(PUBLIC));
        }
        m.insert("kind".into(), json!("track"));
        m.insert("id".into(), json!(wire_id(&native)));
        m.insert("native".into(), json!(native.encode()));
        m.insert(
            "title".into(),
            json!(s(t, "/title").or_else(|| s(&self.tralbum, "/current/title"))?),
        );
        let artist = s(t, "/artist").map_or_else(|| self.artist(), str::to_owned);
        m.insert("artists".into(), artist_credit(self.sub(), &artist));
        if let Some(album) = self.album_native() {
            m.insert("album_ref".into(), json!(wire_id(&album)));
            let name = if matches!(self.native, Native::Track(..)) {
                None
            } else {
                s(&self.tralbum, "/current/title")
            };
            m.insert("album_name".into(), json!(name));
        }
        m.insert(
            "duration_ms".into(),
            json!(
                t.get("duration")
                    .and_then(Value::as_f64)
                    .and_then(|d| whole(d * 1000.0))
            ),
        );
        m.insert(
            "track_number".into(),
            json!(t.get("track_num").and_then(Value::as_u64)),
        );
        let playable = stream_url(t).is_some();
        m.insert(
            "playable_formats".into(),
            if playable { mp3_formats() } else { json!([]) },
        );
        m.insert(
            "formats".into(),
            if playable { mp3_formats() } else { json!([]) },
        );
        Some(finish(Value::Object(m)))
    }

    pub(crate) fn track_items(&self) -> Vec<Value> {
        self.tracks_raw()
            .into_iter()
            .filter_map(|t| self.track_item(t))
            .collect()
    }

    /// The `trackinfo` entry a track native points at.
    pub(crate) fn find_track(&self) -> Option<&Value> {
        let raw = self.tracks_raw();
        match &self.native {
            Native::AlbumTrack(_, _, n) => raw
                .into_iter()
                .find(|t| t.get("track_num").and_then(Value::as_u64) == Some(u64::from(*n))),
            _ => raw.into_iter().next(),
        }
    }
}

pub(crate) fn stream_url(t: &Value) -> Option<&str> {
    t.pointer("/file/mp3-128")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
}

/// `autocomplete_elastic` hit; `t` track, `a` album, `b` band.
pub(crate) fn search_hit(r: &Value) -> Option<Value> {
    let kind = match s(r, "/type")? {
        "t" => "track",
        "a" => "album",
        "b" => "artist",
        _ => return None,
    };
    let url = s(r, "/item_url_path").or_else(|| s(r, "/item_url_root"))?;
    let native = native_of_url(url, None)?;
    let sub = match &native {
        Native::Artist(x)
        | Native::Album(x, _)
        | Native::Track(x, _)
        | Native::AlbumTrack(x, _, _) => x.clone(),
        Native::Collection | Native::Wishlist => return None,
    };
    let fits = matches!(
        (kind, &native),
        ("track", Native::Track(..)) | ("album", Native::Album(..)) | ("artist", Native::Artist(_))
    );
    if !fits {
        return None;
    }
    let mut m = Map::new();
    m.insert("kind".into(), json!(kind));
    m.insert("id".into(), json!(wire_id(&native)));
    m.insert("native".into(), json!(native.encode()));
    m.insert("title".into(), json!(s(r, "/name")?));
    if kind != "artist" {
        m.insert(
            "artists".into(),
            artist_credit(&sub, s(r, "/band_name").unwrap_or(&sub)),
        );
    }
    if kind == "track" {
        m.insert("album_name".into(), json!(s(r, "/album_name")));
    }
    let art = r
        .get("art_id")
        .and_then(Value::as_u64)
        .and_then(|a| art_key(Some(a), true))
        .or_else(|| {
            r.get("img_id")
                .and_then(Value::as_u64)
                .and_then(|i| art_key(Some(i), false))
        })
        .or_else(|| {
            s(r, "/img")
                .and_then(image_id)
                .and_then(|(i, rel)| art_key(Some(i), rel))
        });
    put_art(&mut m, art);
    let mut tags = strings(r.get("tag_names"));
    if let Some(g) = s(r, "/genre_name") {
        m.insert("genres".into(), json!([g]));
        tags.retain(|t| t != g);
    }
    m.insert("tags".into(), json!(tags));
    m.insert("permalink_url".into(), json!(permalink(&native)));
    m.insert("scope".into(), json!(PUBLIC));
    Some(finish(Value::Object(m)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_hits_map_kinds_and_drop_foreign_urls() {
        let t = json!({"type":"t","name":"Dawn","band_name":"Synth","item_url_path":"https://synth.bandcamp.com/track/dawn","art_id":12,"genre_name":"ambient","tag_names":["ambient","drone"]});
        let item = search_hit(&t).unwrap_or_default();
        assert_eq!(item.get("native"), Some(&json!("t.synth.dawn")));
        assert_eq!(item.get("art_key"), Some(&json!("a0000000012")));
        assert_eq!(item.get("tags"), Some(&json!(["drone"])));
        let b = json!({"type":"b","name":"Synth","item_url_root":"https://synth.bandcamp.com","img":"https://f4.bcbits.com/img/0000099_3.jpg"});
        assert_eq!(
            search_hit(&b).and_then(|i| i.get("art_key").cloned()),
            Some(json!("0000000099"))
        );
        let custom =
            json!({"type":"a","name":"X","item_url_path":"https://music.example.com/album/x"});
        assert!(search_hit(&custom).is_none());
    }
}
