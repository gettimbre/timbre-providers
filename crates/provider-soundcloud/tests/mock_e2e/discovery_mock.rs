//! Mock api-v2 routes behind the discovery ops: user profile, `toptracks`,
//! `albums`, `relatedartists`, `/tracks/{id}/related`, `followings`, an
//! album set and the label artist search.

use crate::fixtures::{label_track_json, track_json};
use crate::mock_server::{MockStats, VALID_OAUTH_TOKEN};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

type Reply = (u16, &'static str, Option<&'static str>, String);

fn ok(v: &Value) -> Reply {
    (200, "application/json", None, v.to_string())
}

fn user(id: u64, name: &str) -> Value {
    json!({
        "kind": "user", "id": id, "username": name, "full_name": format!("{name} Real Name"),
        "avatar_url": format!("https://i1.sndcdn.com/avatars-{id}-abc-large.jpg"),
        "permalink_url": format!("https://soundcloud.invalid/user-{id}"),
        "description": format!("{name} biography"), "followers_count": 1200 + id
    })
}

/// Free-tier upload as served today: only `aac_96k` HLS plus `abr_sq`.
pub(crate) fn aac96_only_json(id: u64, base: &str) -> Value {
    let mut t = track_json(id, "Standard Quality Upload", base);
    if let Some(m) = t.as_object_mut() {
        m.insert(
            "media".into(),
            json!({ "transcodings": [
                { "url": format!("{base}/media/hls_aac"), "preset": "aac_96k", "snipped": false,
                  "format": { "protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" } },
                { "url": format!("{base}/media/abr"), "preset": "abr_sq", "snipped": false,
                  "format": { "protocol": "hls", "mime_type": "audio/mpegurl" } }
            ] }),
        );
    }
    t
}

pub(crate) fn album_set(base: &str) -> Value {
    json!({
        "kind": "playlist", "id": 601, "title": "Synthetic EP", "set_type": "ep", "is_album": true,
        "release_date": "2024-02-09T00:00:00Z", "track_count": 3, "duration": 540_000,
        "genre": "Techno", "tag_list": "\"dark techno\" warehouse", "likes_count": 77,
        "permalink_url": "https://soundcloud.invalid/demo/sets/synthetic-ep",
        "description": "Three synthetic cuts", "user": user(7, "Demo Artist"),
        "artwork_url": "https://i1.sndcdn.com/artworks-ep601-x-large.jpg",
        "tracks": [track_json(101, "EP Cut One", base), { "id": 102 }, { "id": 103 }]
    })
}

fn page(items: &[Value], next: Option<&str>) -> Value {
    json!({ "collection": items, "next_href": next })
}

pub(crate) fn label_search(base: &str) -> Reply {
    let other = track_json(111, "Unrelated Upload", base);
    ok(&page(&[other, label_track_json(109, base)], None))
}

fn followings(query: &HashMap<String, String>, base: &str) -> Value {
    let all = [
        user(7, "Demo Artist"),
        user(8, "Second Artist"),
        user(9, "Third Artist"),
    ];
    let start: usize = query
        .get("cursor")
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let items: Vec<Value> = all.iter().skip(start).take(2).cloned().collect();
    let next = (start + 2 < all.len())
        .then(|| format!("{base}/users/42/followings?cursor={}&limit=2", start + 2));
    json!({ "collection": items, "next_href": next, "total_results": all.len() })
}

/// Mixed `/search` results for ordinary queries.
pub(crate) fn mixed_search(base: &str) -> Reply {
    ok(&page(
        &[
            track_json(101, "Synthetic AAC Track", base),
            album_set(base),
            user(7, "Demo Artist"),
            track_json(103, "Synthetic Progressive Track", base),
        ],
        None,
    ))
}

pub(crate) fn route(
    path: &str,
    query: &HashMap<String, String>,
    auth: Option<&str>,
    base: &str,
) -> Option<Reply> {
    let reply = match path {
        "/search/users" if query.get("q").is_some_and(|q| q == "Real Performer") => ok(&page(
            &[user(7, "Demo Artist"), user(10, "Real Performer")],
            None,
        )),
        "/search/users" => ok(&page(
            &[user(7, "Demo Artist"), user(8, "Second Artist")],
            None,
        )),
        "/users/8/playlists" => ok(&page(
            &[
                json!({ "kind": "playlist", "id": 701, "title": "Second Mixtape", "user": user(8, "Second Artist") }),
            ],
            None,
        )),
        "/tracks/103/related" => ok(&page(
            &[
                track_json(101, "Related By Demo", base),
                label_track_json(109, base),
            ],
            None,
        )),
        "/users/7" => ok(&user(7, "Demo Artist")),
        "/users/7/toptracks" => ok(&page(
            &[
                track_json(101, "Top One", base),
                track_json(103, "Top Two", base),
            ],
            None,
        )),
        "/users/7/albums" | "/users/10/albums" | "/search/albums" => {
            ok(&page(&[album_set(base)], None))
        }
        "/users/7/relatedartists" | "/users/10/relatedartists" => {
            ok(&page(&[user(8, "Second Artist")], None))
        }
        "/users/8" => ok(&user(8, "Second Artist")),
        "/users/8/toptracks" => ok(&page(&[], None)),
        "/users/8/tracks" => ok(&page(&[track_json(103, "Fallback Upload", base)], None)),
        "/playlists/601" => ok(&album_set(base)),
        "/mixed-selections" => {
            if auth != Some(format!("OAuth {VALID_OAUTH_TOKEN}").as_str()) {
                return Some((401, "application/json", None, "{}".to_owned()));
            }
            ok(&json!({
                "collection": [{
                    "urn": "soundcloud:selections:personalized",
                    "title": "Made for you",
                    "items": {
                        "collection": [
                            {
                                "urn": "soundcloud:system-playlists:daily-drops:42",
                                "title": "Daily Drops",
                                "description": "Fresh picks"
                            },
                            {
                                "urn": "soundcloud:system-playlists:weekly-wave:42",
                                "title": "Weekly Wave",
                                "description": "Your week in sound"
                            }
                        ]
                    }
                }]
            }))
        }
        p if p.starts_with("/system-playlists/soundcloud:system-playlists:") => ok(&json!({
            "kind": "system-playlist",
            "id": p.trim_start_matches("/system-playlists/"),
            "title": "System Station",
            "user": user(7, "SoundCloud"),
            "tracks": [
                track_json(101, "Station Track One", base),
                track_json(103, "Station Track Two", base)
            ]
        })),
        "/tracks/101/related" => {
            let offset: usize = query
                .get("offset")
                .and_then(|o| o.parse().ok())
                .unwrap_or(0);
            let all = [101_u64, 102, 103, 108];
            let items: Vec<Value> = all
                .iter()
                .skip(offset)
                .take(2)
                .map(|id| track_json(*id, &format!("Related {id}"), base))
                .collect();
            let next = (offset + 2 < all.len())
                .then(|| format!("{base}/tracks/101/related?offset={}", offset + 2));
            ok(&page(&items, next.as_deref()))
        }
        "/users/42/followings" => {
            if auth != Some(format!("OAuth {VALID_OAUTH_TOKEN}").as_str()) {
                return Some((401, "application/json", None, "{}".to_owned()));
            }
            ok(&followings(query, base))
        }
        _ => return None,
    };
    Some(reply)
}

pub(crate) fn route_tracks_batch(
    query: &HashMap<String, String>,
    base: &str,
    stats: &MockStats,
) -> Reply {
    stats.batch_fetches.fetch_add(1, Ordering::Relaxed);
    let ids = query.get("ids").map_or("", String::as_str);
    let mut out = Vec::new();
    for raw in ids.split(',').filter(|s| !s.is_empty()) {
        if let Ok(id) = raw.parse::<u64>()
            && id != 9999
        {
            out.push(match id {
                112 => aac96_only_json(id, base),
                113 => crate::mock_server::mp3_both_track_json(id, base),
                _ => track_json(id, &format!("Hydrated Track {id}"), base),
            });
        }
    }
    (200, "application/json", None, Value::Array(out).to_string())
}
