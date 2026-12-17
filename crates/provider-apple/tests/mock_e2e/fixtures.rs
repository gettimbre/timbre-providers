//! Trimmed synthetic Apple Music Web API JSON and TTML fixtures. All ids,
//! ISRCs, JWTs and user tokens are made up.

use serde_json::{Value, json};

/// Synthetic JWT #1: `{"alg":"ES256","kid":"MOCKKEY1"}` +
/// `{"iss":"MOCKTEAM1","iat":1700000000,"exp":4102444800}`.
pub(crate) const DEV_JWT_V1: &str = "eyJhbGciOiJFUzI1NiIsImtpZCI6Ik1PQ0tLRVkxIn0.eyJpc3MiOiJNT0NLVEVBTTExIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjQxMDI0NDQ4MDB9.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// Synthetic JWT #2 used to test automatic token rotation after 401.
pub(crate) const DEV_JWT_V2: &str = "eyJhbGciOiJFUzI1NiIsImtpZCI6Ik1PQ0tLRVkyIn0.eyJpc3MiOiJNT0NLVEVBTTIyIiwiaWF0IjoxNzAwMDAwMDAxLCJleHAiOjQxMDI0NDQ4MDB9.BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

pub(crate) const GOOD_USER_TOKEN: &str = "AtzaSyntheticAppleMediaUserToken0123456789==";
pub(crate) const BAD_USER_TOKEN: &str = "AtzaExpiredAppleMediaUserToken0000000000==";

pub(crate) const PLAYLIST_ID: &str = "pl.f4d106fed2bd41149aaacabb233eb5eb";
pub(crate) const LIB_PLAYLIST_ID: &str = "p.V7VYV9ZCr3k9P8";

fn art(path: &str) -> Value {
    json!({
        "width": 3000,
        "height": 3000,
        "url": format!("https://is1-ssl.mzstatic.com/image/thumb/{path}/{{w}}x{{h}}bb.jpg"),
    })
}

pub(crate) fn song_dawn(sf: &str) -> Value {
    json!({
        "id": "1001",
        "type": "songs",
        "attributes": {
            "name": "Dawn",
            "artistName": "Night Glass",
            "albumName": "First Light",
            "durationInMillis": 201_400,
            "isrc": "USAM12400001",
            "trackNumber": 1,
            "discNumber": 1,
            "releaseDate": "2024-03-15",
            "contentRating": "clean",
            "genreNames": ["Electronic", "Music", "Synthwave"],
            "hasLyrics": true,
            "hasTimeSyncedLyrics": true,
            "audioTraits": ["lossless", "hi-res-lossless", "atmos"],
            "composerName": "N. Glass",
            "url": format!("https://music.apple.com/{sf}/song/dawn/1001"),
            "artwork": art("Music125/v4/aa/11/dawn"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "201", "type": "artists", "attributes": { "name": "Night Glass" } }] },
            "albums": { "data": [{ "id": "5001", "type": "albums" }] }
        }
    })
}

pub(crate) fn song_noon(sf: &str) -> Value {
    json!({
        "id": "1002",
        "type": "songs",
        "attributes": {
            "name": "Noon",
            "artistName": "Night Glass",
            "albumName": "First Light",
            "durationInMillis": 185_000,
            "isrc": "USAM12400002",
            "trackNumber": 2,
            "discNumber": 1,
            "releaseDate": "2024-03-15",
            "contentRating": "explicit",
            "genreNames": ["Electronic", "Music"],
            "hasLyrics": true,
            "hasTimeSyncedLyrics": true,
            "audioTraits": ["lossless"],
            "url": format!("https://music.apple.com/{sf}/song/noon/1002"),
            "artwork": art("Music125/v4/aa/11/dawn"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "201", "type": "artists", "attributes": { "name": "Night Glass" } }] },
            "albums": { "data": [{ "id": "5001", "type": "albums" }] }
        }
    })
}

pub(crate) fn song_dusk(sf: &str) -> Value {
    json!({
        "id": "1003",
        "type": "songs",
        "attributes": {
            "name": "Dusk",
            "artistName": "Night Glass",
            "albumName": "First Light",
            "durationInMillis": 240_000,
            "isrc": "USAM12400003",
            "trackNumber": 1,
            "discNumber": 2,
            "releaseDate": "2024-03-15",
            "genreNames": ["Ambient", "Music"],
            "hasLyrics": true,
            "hasTimeSyncedLyrics": false,
            "url": format!("https://music.apple.com/{sf}/song/dusk/1003"),
            "artwork": art("Music125/v4/aa/11/dawn"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "201", "type": "artists", "attributes": { "name": "Night Glass" } }] },
            "albums": { "data": [{ "id": "5001", "type": "albums" }] }
        }
    })
}

pub(crate) fn song_starlight(sf: &str) -> Value {
    json!({
        "id": "1004",
        "type": "songs",
        "attributes": {
            "name": "Starlight",
            "artistName": "Echo Wave",
            "albumName": "Horizon",
            "durationInMillis": 198_000,
            "isrc": "USAM12400004",
            "trackNumber": 1,
            "discNumber": 1,
            "releaseDate": "2023-11-01",
            "genreNames": ["Synthwave", "Music"],
            "hasLyrics": false,
            "hasTimeSyncedLyrics": false,
            "url": format!("https://music.apple.com/{sf}/song/starlight/1004"),
            "artwork": art("Music125/v4/bb/22/starlight"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "202", "type": "artists", "attributes": { "name": "Echo Wave" } }] },
            "albums": { "data": [{ "id": "5003", "type": "albums" }] }
        }
    })
}

pub(crate) fn album_first_light(sf: &str, with_tracks: bool) -> Value {
    let mut obj = json!({
        "id": "5001",
        "type": "albums",
        "attributes": {
            "name": "First Light",
            "artistName": "Night Glass",
            "releaseDate": "2024-03-15",
            "recordLabel": "Lumen Records",
            "upc": "0123456789012",
            "trackCount": 3,
            "isSingle": false,
            "isCompilation": false,
            "contentRating": "explicit",
            "genreNames": ["Electronic", "Music"],
            "audioTraits": ["lossless", "hi-res-lossless"],
            "editorialNotes": {
                "standard": "<p>Recorded at night &amp; mixed at dawn.</p>"
            },
            "url": format!("https://music.apple.com/{sf}/album/first-light/5001"),
            "artwork": art("Music125/v4/aa/11/dawn"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "201", "type": "artists", "attributes": { "name": "Night Glass" } }] }
        }
    });
    if with_tracks
        && let Some(rels) = obj
            .pointer_mut("/relationships")
            .and_then(Value::as_object_mut)
    {
        rels.insert(
            "tracks".into(),
            json!({
                "data": [song_dawn(sf), song_noon(sf)],
                "next": format!("/v1/catalog/{sf}/albums/5001/tracks?offset=2"),
            }),
        );
    }
    obj
}

pub(crate) fn album_foreign_next(sf: &str) -> Value {
    json!({
        "id": "5002",
        "type": "albums",
        "attributes": {
            "name": "Trap Album",
            "artistName": "Night Glass",
            "releaseDate": "2024-04-01",
            "trackCount": 2,
            "artwork": art("Music125/v4/aa/11/dawn"),
        },
        "relationships": {
            "artists": { "data": [{ "id": "201", "type": "artists", "attributes": { "name": "Night Glass" } }] },
            "tracks": {
                "data": [song_dawn(sf)],
                "next": "https://evil.example/v1/steal-token"
            }
        }
    })
}

pub(crate) fn artist_night_glass(sf: &str, with_views: bool) -> Value {
    let mut obj = json!({
        "id": "201",
        "type": "artists",
        "attributes": {
            "name": "Night Glass",
            "genreNames": ["Electronic", "Music"],
            "artistBio": "<p>Two synths &amp; a tape machine.</p>",
            "url": format!("https://music.apple.com/{sf}/artist/night-glass/201"),
            "artwork": art("Features125/v4/cc/33/ng"),
        }
    });
    if with_views && let Some(m) = obj.as_object_mut() {
        m.insert(
            "views".into(),
            json!({
                "top-songs": { "data": [song_dawn(sf), song_noon(sf)] },
                "similar-artists": { "data": [artist_echo_wave(sf, false)] },
                "full-albums": { "data": [album_first_light(sf, false)] },
                "singles": { "data": [album_first_light(sf, false)] },
            }),
        );
    }
    obj
}

pub(crate) fn artist_echo_wave(sf: &str, with_views: bool) -> Value {
    let mut obj = json!({
        "id": "202",
        "type": "artists",
        "attributes": {
            "name": "Echo Wave",
            "genreNames": ["Synthwave"],
            "url": format!("https://music.apple.com/{sf}/artist/echo-wave/202"),
            "artwork": art("Features125/v4/dd/44/ew"),
        }
    });
    if with_views && let Some(m) = obj.as_object_mut() {
        m.insert(
            "views".into(),
            json!({
                "top-songs": { "data": [song_starlight(sf)] },
            }),
        );
    }
    obj
}

pub(crate) fn catalog_playlist(sf: &str) -> Value {
    json!({
        "id": PLAYLIST_ID,
        "type": "playlists",
        "attributes": {
            "name": "Synthwave Essentials",
            "description": { "standard": "Curated analog classics." },
            "url": format!("https://music.apple.com/{sf}/playlist/synthwave/{PLAYLIST_ID}"),
            "artwork": {
                "width": 1080,
                "height": 1080,
                "url": "https://is1-ssl.mzstatic.com/image/thumb/Features125/v4/ee/55/pl.png/{w}x{h}SC.DN02.jpg?l=en-US",
            },
        }
    })
}

pub(crate) fn library_song_linked(sf: &str) -> Value {
    json!({
        "id": "i.lib1",
        "type": "library-songs",
        "attributes": {
            "name": "Dawn",
            "artistName": "Night Glass",
            "albumName": "First Light",
            "durationInMillis": 201_400,
            "playParams": { "id": "i.lib1", "catalogId": "1001" }
        },
        "relationships": {
            "catalog": { "data": [song_dawn(sf)] }
        }
    })
}

pub(crate) fn library_song_uploaded() -> Value {
    json!({
        "id": "i.uploaded9",
        "type": "library-songs",
        "attributes": {
            "name": "Tape Demo",
            "artistName": "Night Glass",
            "albumName": "Demos",
            "durationInMillis": 142_000,
            "trackNumber": 1
        }
    })
}

pub(crate) fn library_album(sf: &str, with_tracks: bool) -> Value {
    let mut obj = json!({
        "id": "l.libal1",
        "type": "library-albums",
        "attributes": {
            "name": "First Light",
            "artistName": "Night Glass",
            "trackCount": 1,
            "playParams": { "id": "l.libal1", "catalogId": "5001" }
        },
        "relationships": {
            "catalog": { "data": [album_first_light(sf, false)] }
        }
    });
    if with_tracks
        && let Some(rels) = obj
            .pointer_mut("/relationships")
            .and_then(Value::as_object_mut)
    {
        rels.insert(
            "tracks".into(),
            json!({ "data": [library_song_linked(sf), library_song_uploaded()] }),
        );
    }
    obj
}

pub(crate) fn library_artist(sf: &str) -> Value {
    json!({
        "id": "r.libar1",
        "type": "library-artists",
        "attributes": { "name": "Night Glass" },
        "relationships": {
            "catalog": { "data": [artist_night_glass(sf, false)] }
        }
    })
}

pub(crate) fn library_playlist() -> Value {
    json!({
        "id": LIB_PLAYLIST_ID,
        "type": "library-playlists",
        "attributes": {
            "name": "Late Night Drive",
            "description": { "standard": "Personal favorites." }
        }
    })
}

pub(crate) const SYLLABLE_TTML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="Word" xml:lang="en">
  <head>
    <metadata>
      <iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">
        <songwriters><songwriter>Night Glass</songwriter></songwriters>
      </iTunesMetadata>
    </metadata>
  </head>
  <body dur="03:21.400">
    <div>
      <p begin="00:10.500" end="00:14.000">
        <span begin="00:10.500" end="00:11.000">First</span>
        <span begin="00:11.100" end="00:11.600">sun</span><span begin="00:11.600" end="00:12.200">light</span>
        <span ttm:role="x-bg" begin="00:12.300" end="00:13.800">(<span begin="00:12.300" end="00:13.800">fading</span>)</span>
      </p>
      <p begin="00:15.250" end="00:19.000">
        <span begin="00:15.250" end="00:16.500">Into</span> <span begin="00:16.600" end="00:18.500">dawn</span>
      </p>
    </div>
  </body>
</tt>"#;

pub(crate) const LINE_TTML: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="Line" xml:lang="en">
  <body><div>
    <p begin="00:08.000" end="00:12.000">High noon shadows</p>
    <p begin="00:13.500" end="00:18.000">Moving slow</p>
  </div></body>
</tt>"#;

pub(crate) const PLAIN_TTML: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="None" xml:lang="en">
  <body><div>
    <p>Quiet horizon</p>
    <p>Night falls again</p>
  </div></body>
</tt>"#;
