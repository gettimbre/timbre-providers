//! Account-side operations: typed `collections`, «Моя волна» stations and
//! `library.write` request bodies.

use crate::mock_server::{MockYmServer, TEST_SIGN_KEY};
use crate::{account, err_code, natives, ok, spawn_with};
use serde_json::{Value, json};
use timbre_provider_sdk::AccountContext;

fn scopes(v: &Value) -> Vec<String> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| i.get("scope").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

#[test]
fn typed_collections_list_each_kind_as_account() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    for (kind, expected) in [
        ("liked_tracks", vec!["t.102", "t.101"]),
        ("saved_albums", vec!["al.55", "al.56"]),
        ("followed_artists", vec!["ar.7"]),
    ] {
        let page = p
            .rpc(
                "collections",
                Some(&acct),
                &json!({ "collection_kind": kind }),
            )
            .and_then(ok)?;
        assert_eq!(natives(&page), expected, "{kind}");
        assert!(scopes(&page).iter().all(|s| s == "account"), "{kind}");
    }
    let lists = p
        .rpc(
            "collections",
            Some(&acct),
            &json!({ "collection_kind": "playlists" }),
        )
        .and_then(ok)?;
    assert_eq!(
        natives(&lists),
        [
            "pl.likes",
            "pl.42.1003",
            "pl.503.9001",
            "pl.503.9002",
            "pl.77.3"
        ]
    );
    let items = lists
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        items.get(2).and_then(|v| v.get("title")),
        Some(&json!("Плейлист дня"))
    );
    assert_eq!(
        items.get(2).and_then(|v| v.get("generated")),
        Some(&json!("playlistOfTheDay"))
    );
    assert_eq!(
        items.get(4).and_then(|v| v.get("provider_liked")),
        Some(&json!(true))
    );
    server
        .stats
        .fail_extra_lists
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let degraded = p
        .rpc(
            "collections",
            Some(&acct),
            &json!({ "collection_kind": "playlists" }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&degraded), ["pl.likes", "pl.42.1003"]);
    let bad = p.rpc(
        "collections",
        Some(&acct),
        &json!({ "collection_kind": "podcasts" }),
    )?;
    assert_eq!(err_code(bad).as_deref(), Some("invalid_request"));
    let anon = p.rpc(
        "collections",
        None,
        &json!({ "collection_kind": "saved_albums" }),
    )?;
    assert_eq!(err_code(anon).as_deref(), Some("auth.required"));
    Ok(())
}

#[test]
fn my_wave_station_reports_feedback() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    let start = p
        .rpc("station", Some(&acct), &json!({ "action": "start" }))
        .and_then(ok)?;
    assert_eq!(natives(&start), ["t.101", "t.102"]);
    assert_eq!(scopes(&start), ["account", "account"]);
    let session = start
        .get("session")
        .and_then(Value::as_str)
        .ok_or("session")?;
    let next = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "next", "session": session }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&next), ["t.106", "t.101"]);
    let session = next
        .get("session")
        .and_then(Value::as_str)
        .ok_or("session")?;
    for (event, pos) in [("started", 0_u64), ("skip", 12_000), ("finished", 180_000)] {
        let fb = json!({ "action": "feedback", "session": session, "event": event,
            "track": { "native": "t.106" }, "position_ms": pos });
        let r = p.rpc("station", Some(&acct), &fb).and_then(ok)?;
        assert_eq!(r.get("items"), Some(&json!([])));
    }
    let like = json!({ "action": "feedback", "session": session, "event": "dislike",
        "track": { "native": "t.106" } });
    p.rpc("station", Some(&acct), &like).and_then(ok)?;

    let tracks = server
        .stats
        .hits_on("/rotor/station/user:onyourwave/tracks");
    assert_eq!(
        tracks
            .get(1)
            .and_then(|h| h.query.get("queue"))
            .map(String::as_str),
        Some("102")
    );
    let feedback: Vec<Value> = server
        .stats
        .hits_on("/rotor/station/user:onyourwave/feedback")
        .iter()
        .map(|h| {
            let body: Value = serde_json::from_str(&h.body).unwrap_or_default();
            json!([
                body.get("type"),
                body.get("trackId"),
                body.get("totalPlayedSeconds"),
                h.query.get("batch-id")
            ])
        })
        .collect();
    assert_eq!(
        feedback,
        [
            json!(["radioStarted", null, null, "wave-batch-1"]),
            json!(["trackStarted", "106", null, "wave-batch-2"]),
            json!(["skip", "106", 12, "wave-batch-2"]),
            json!(["trackFinished", "106", 180, "wave-batch-2"]),
        ]
    );
    let dislikes = server
        .stats
        .hits_on("/users/42/dislikes/tracks/add-multiple");
    assert_eq!(
        dislikes
            .first()
            .and_then(|h| h.form.get("track-ids"))
            .map(String::as_str),
        Some("106")
    );

    let seeded = json!({ "action": "start", "seed": { "native": "t.101" } });
    let s = p.rpc("station", Some(&acct), &seeded).and_then(ok)?;
    assert_eq!(natives(&s), ["t.102", "t.106"]);
    let anon = p.rpc("station", None, &json!({ "action": "start" }))?;
    assert_eq!(err_code(anon).as_deref(), Some("auth.required"));
    let forged = json!({ "action": "next", "session": "user:onyourwave|../x|" });
    assert_eq!(
        err_code(p.rpc("station", Some(&acct), &forged)?).as_deref(),
        Some("invalid_request")
    );
    Ok(())
}

#[test]
fn library_write_sends_yandex_bodies() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    let write =
        |p: &mut crate::ipc::PluginHarness, body: Value| p.rpc("library.write", Some(&acct), &body);
    write(
        &mut p,
        json!({ "action": "like", "target": { "native": "al.55" } }),
    )
    .and_then(ok)?;
    write(
        &mut p,
        json!({ "action": "unlike", "target": { "native": "pl.42.1003" } }),
    )
    .and_then(ok)?;
    let liked = server.stats.hits_on("/users/42/likes/albums/add-multiple");
    assert_eq!(
        liked
            .first()
            .and_then(|h| h.form.get("album-ids"))
            .map(String::as_str),
        Some("55")
    );
    let unliked = server.stats.hits_on("/users/42/likes/playlists/remove");
    assert_eq!(
        unliked
            .first()
            .and_then(|h| h.form.get("playlist-ids"))
            .map(String::as_str),
        Some("42:1003")
    );

    let add = json!({ "action": "playlist_add", "playlist": { "native": "pl.42.1003" },
        "tracks": [{ "native": "t.102" }] });
    write(&mut p, add).and_then(ok)?;
    let remove = json!({ "action": "playlist_remove", "playlist": { "native": "pl.42.1003" },
        "tracks": ["t.101", { "native": "t.103" }] });
    write(&mut p, remove).and_then(ok)?;
    let edits = server
        .stats
        .hits_on("/users/42/playlists/1003/change-relative");
    let diffs: Vec<Value> = edits
        .iter()
        .map(|h| {
            assert_eq!(h.form.get("revision").map(String::as_str), Some("7"));
            serde_json::from_str(h.form.get("diff").map_or("", String::as_str)).unwrap_or_default()
        })
        .collect();
    assert_eq!(
        diffs,
        [
            json!([{ "op": "insert", "at": 4, "tracks": [{ "id": "102", "albumId": "55" }] }]),
            json!([
                { "op": "delete", "from": 3, "to": 4, "tracks": [{ "id": "103", "albumId": null }] },
                { "op": "delete", "from": 0, "to": 1, "tracks": [{ "id": "101", "albumId": "55" }] }
            ]),
        ]
    );

    let foreign = json!({ "action": "playlist_add", "playlist": { "native": "pl.43.1" },
        "tracks": ["t.101"] });
    assert_eq!(
        err_code(write(&mut p, foreign)?).as_deref(),
        Some("auth.forbidden")
    );
    let anon = p.rpc(
        "library.write",
        None,
        &json!({ "action": "like", "target": { "native": "t.1" } }),
    )?;
    assert_eq!(err_code(anon).as_deref(), Some("auth.required"));
    let stale = AccountContext {
        credential: "revoked".into(),
        ..account()
    };
    let r = p.rpc(
        "library.write",
        Some(&stale),
        &json!({ "action": "like", "target": { "native": "t.1" } }),
    )?;
    let e = r.err().ok_or("expected 401")?;
    assert_eq!(e.get("status").and_then(Value::as_u64), Some(401));
    Ok(())
}
