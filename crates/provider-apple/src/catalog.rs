//! Catalog operations: `search` (`/v1/catalog/{sf}/search`, honouring `kinds`),
//! batch `fetch` over catalog and library refs, and public Apple Music charts.

use crate::client::AppleClient;
use crate::codes;
use crate::meta::{self, PRIVATE, PUBLIC};
use crate::model::{Native, id_of, page_args, text};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::collections::HashMap;
use timbre_provider_sdk::PluginError;

const SEARCH_MAX_LIMIT: u64 = 25;
const FETCH_CHUNK_SIZE: usize = 25;

pub(crate) struct Api<'a> {
    pub(crate) client: &'a AppleClient,
    pub(crate) account_id: Option<&'a str>,
    pub(crate) user_token: Option<&'a str>,
    storefront: OnceCell<String>,
}

impl<'a> Api<'a> {
    pub(crate) const fn new(
        client: &'a AppleClient,
        account_id: Option<&'a str>,
        user_token: Option<&'a str>,
    ) -> Self {
        Self {
            client,
            account_id,
            user_token,
            storefront: OnceCell::new(),
        }
    }

    pub(crate) fn storefront(&self) -> &str {
        self.storefront
            .get_or_init(|| self.client.storefront_for(self.account_id, self.user_token))
    }

    pub(crate) fn require_user_token(&self, what: &str) -> Result<&'a str, PluginError> {
        self.user_token.ok_or_else(|| {
            PluginError::new(
                codes::AUTH_REQUIRED,
                format!("link an Apple Music media-user-token to {what}"),
                false,
            )
            .with_status(401)
        })
    }

    pub(crate) fn catalog_get(
        &self,
        subpath: &str,
        query: &[(&str, String)],
    ) -> Result<Value, PluginError> {
        let sf = self.storefront();
        self.client
            .get_json(&format!("/v1/catalog/{sf}{subpath}"), query, None)
    }

    pub(crate) fn catalog_get_with_user(
        &self,
        subpath: &str,
        query: &[(&str, String)],
    ) -> Result<Value, PluginError> {
        let sf = self.storefront();
        self.client.get_json(
            &format!("/v1/catalog/{sf}{subpath}"),
            query,
            self.user_token,
        )
    }

    pub(crate) fn me_get(
        &self,
        subpath: &str,
        query: &[(&str, String)],
        what: &str,
    ) -> Result<Value, PluginError> {
        let tok = self.require_user_token(what)?;
        self.client
            .get_json(&format!("/v1/me{subpath}"), query, Some(tok))
    }

    pub(crate) fn me_post(
        &self,
        subpath: &str,
        query: &[(&str, String)],
        body: &Value,
        what: &str,
    ) -> Result<Value, PluginError> {
        let tok = self.require_user_token(what)?;
        self.client
            .post_json(&format!("/v1/me{subpath}"), query, body, Some(tok))
    }

    pub(crate) fn art_base(&self) -> Option<&str> {
        self.client.art_base()
    }
}

const SECTIONS: [(&str, &str); 4] = [
    ("track", "songs"),
    ("album", "albums"),
    ("artist", "artists"),
    ("playlist", "playlists"),
];

fn requested_sections(params: &Value) -> Vec<&'static str> {
    let mut kinds: Vec<&str> = params
        .get("kinds")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect());
    if kinds.is_empty()
        && let Some(t) = params.get("type").and_then(Value::as_str)
    {
        kinds.push(t);
    }
    let picked: Vec<&'static str> = SECTIONS
        .iter()
        .filter(|(k, _)| kinds.contains(k))
        .map(|(_, section)| *section)
        .collect();
    if picked.is_empty() {
        SECTIONS.iter().map(|(_, section)| *section).collect()
    } else {
        picked
    }
}

pub(crate) fn search(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let query = params
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Ok(json!({ "items": [], "total": 0, "has_more": false }));
    }
    let (offset, limit) = page_args(params, 20, SEARCH_MAX_LIMIT);
    let wanted = requested_sections(params);
    let mut qs = vec![
        ("term", query.to_owned()),
        ("types", wanted.join(",")),
        ("limit", limit.to_string()),
    ];
    if offset > 0 {
        qs.push(("offset", offset.to_string()));
    }
    if wanted.contains(&"songs") {
        qs.push(("include[songs]", "artists,albums".to_owned()));
    }
    if wanted.contains(&"albums") {
        qs.push(("include[albums]", "artists".to_owned()));
    }
    let resp = api.catalog_get("/search", &qs)?;
    let sf = api.storefront();
    let art_base = api.art_base();
    let mut items = Vec::new();
    let mut has_more = false;
    for section in &wanted {
        let Some(block) = resp.pointer(&format!("/results/{section}")) else {
            continue;
        };
        if text(block, "/next").is_some() {
            has_more = true;
        }
        let Some(data) = block.get("data").and_then(Value::as_array) else {
            continue;
        };
        for raw in data {
            let mapped = match *section {
                "songs" => meta::track(raw, None, PUBLIC, sf, art_base),
                "albums" => meta::album(raw, PUBLIC, sf, art_base),
                "artists" => meta::artist(raw, PUBLIC, sf, art_base),
                "playlists" => meta::playlist(raw, PUBLIC, sf, art_base),
                _ => None,
            };
            if let Some(item) = mapped {
                items.push(item);
            }
        }
    }
    Ok(json!({ "items": items, "has_more": has_more }))
}

fn skip_missing(r: Result<Value, PluginError>) -> Result<Option<Value>, PluginError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.status, 400 | 404) => Ok(None),
        Err(e) => Err(e),
    }
}

fn batch_catalog(
    api: &Api<'_>,
    resource: &str,
    ids: &[String],
    include: Option<&str>,
    out: &mut HashMap<String, Value>,
) -> Result<(), PluginError> {
    for chunk in ids.chunks(FETCH_CHUNK_SIZE) {
        let mut qs = vec![("ids", chunk.join(","))];
        if let Some(inc) = include {
            qs.push(("include", inc.to_owned()));
        }
        if let Some(resp) = skip_missing(api.catalog_get(&format!("/{resource}"), &qs))?
            && let Some(data) = resp.get("data").and_then(Value::as_array)
        {
            for entry in data {
                if let Some(id) = id_of(entry) {
                    out.insert(id, entry.clone());
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn fetch(api: &Api<'_>, params: &Value) -> Result<Value, PluginError> {
    let refs = params
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_request("missing refs array"))?;
    let mut parsed: Vec<Native> = Vec::new();
    let mut song_ids = Vec::new();
    let mut album_ids = Vec::new();
    let mut artist_ids = Vec::new();
    let mut playlist_ids = Vec::new();

    for raw in refs.iter().take(100) {
        let id = raw
            .as_str()
            .or_else(|| raw.get("native").and_then(Value::as_str))
            .or_else(|| raw.get("id").and_then(Value::as_str));
        let Some(native) = id.and_then(Native::parse) else {
            continue;
        };
        match &native {
            Native::Track(i) if !song_ids.contains(i) => song_ids.push(i.clone()),
            Native::Album(i) if !album_ids.contains(i) => album_ids.push(i.clone()),
            Native::Artist(i) if !artist_ids.contains(i) => artist_ids.push(i.clone()),
            Native::Playlist(i) if !playlist_ids.contains(i) => playlist_ids.push(i.clone()),
            _ => {}
        }
        parsed.push(native);
    }

    let mut songs = HashMap::new();
    let mut albums = HashMap::new();
    let mut artists = HashMap::new();
    let mut playlists = HashMap::new();

    if !song_ids.is_empty() {
        batch_catalog(api, "songs", &song_ids, Some("artists,albums"), &mut songs)?;
    }
    if !album_ids.is_empty() {
        batch_catalog(api, "albums", &album_ids, Some("artists"), &mut albums)?;
    }
    if !artist_ids.is_empty() {
        batch_catalog(api, "artists", &artist_ids, None, &mut artists)?;
    }
    if !playlist_ids.is_empty() {
        batch_catalog(api, "playlists", &playlist_ids, None, &mut playlists)?;
    }

    let sf = api.storefront();
    let art_base = api.art_base();
    let mut items = Vec::new();

    for native in parsed {
        let mapped = match native {
            Native::Track(id) => songs
                .get(&id)
                .and_then(|v| meta::track(v, None, PUBLIC, sf, art_base)),
            Native::Album(id) => albums
                .get(&id)
                .and_then(|v| meta::album(v, PUBLIC, sf, art_base)),
            Native::Artist(id) => artists
                .get(&id)
                .and_then(|v| meta::artist(v, PUBLIC, sf, art_base)),
            Native::Playlist(id) => playlists
                .get(&id)
                .and_then(|v| meta::playlist(v, PUBLIC, sf, art_base)),
            Native::Favorites => Some(meta::favorites_wire()),
            Native::Charts => Some(meta::charts_wire(sf)),
            Native::LibraryTrack(id) => fetch_library_one(
                api,
                &format!("/library/songs/{id}"),
                &[
                    ("include", "catalog".to_owned()),
                    ("include[songs]", "artists,albums".to_owned()),
                ],
            )?
            .and_then(|v| meta::track(&v, None, PRIVATE, sf, art_base)),
            Native::LibraryAlbum(id) => fetch_library_one(
                api,
                &format!("/library/albums/{id}"),
                &[
                    ("include", "catalog".to_owned()),
                    ("include[albums]", "artists".to_owned()),
                ],
            )?
            .and_then(|v| meta::album(&v, PRIVATE, sf, art_base)),
            Native::LibraryArtist(id) => fetch_library_one(
                api,
                &format!("/library/artists/{id}"),
                &[("include", "catalog".to_owned())],
            )?
            .and_then(|v| meta::artist(&v, PRIVATE, sf, art_base)),
            Native::LibraryPlaylist(id) => fetch_library_one(
                api,
                &format!("/library/playlists/{id}"),
                &[("include", "catalog".to_owned())],
            )?
            .and_then(|v| meta::playlist(&v, PRIVATE, sf, art_base)),
        };
        if let Some(item) = mapped {
            items.push(item);
        }
    }
    Ok(json!({ "items": items }))
}

fn fetch_library_one(
    api: &Api<'_>,
    subpath: &str,
    query: &[(&str, String)],
) -> Result<Option<Value>, PluginError> {
    let resp = skip_missing(api.me_get(subpath, query, "fetch library items"))?;
    Ok(resp.and_then(|v| v.pointer("/data/0").cloned()))
}
