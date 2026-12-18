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

fn extract_feedback_rows(hits: &[crate::mock_server::Hit]) -> Vec<Value> {
    hits.iter()
        .map(|h| {
            let body: Value = serde_json::from_str(&h.body).unwrap_or_default();
            let ts = body.get("timestamp").and_then(Value::as_str).unwrap_or("");
            assert!(
                ts.ends_with('Z') && ts.contains('T'),
                "expected ISO-8601 UTC timestamp, got {body}"
            );
            json!([
                body.get("type"),
                body.get("trackId"),
                body.get("totalPlayedSeconds"),
                h.query.get("batch-id")
            ])
        })
        .collect()
}

#[test]
fn my_wave_station_reports_feedback() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    let start = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "start", "seed": null }),
        )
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
    // Verify 200 OK with an empty body on /feedback is accepted cleanly.
    server
        .stats
        .empty_feedback_reply
        .store(true, std::sync::atomic::Ordering::Relaxed);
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
    let feedback = extract_feedback_rows(
        &server
            .stats
            .hits_on("/rotor/station/user:onyourwave/feedback"),
    );
    assert_eq!(
        feedback,
        [
            json!(["radioStarted", null, null, null]),
            json!(["trackStarted", "106", null, "wave-batch-2"]),
            json!(["skip", "106", 12, "wave-batch-2"]),
            json!(["trackFinished", "106", 180, "wave-batch-2"]),
            json!(["dislike", "106", null, "wave-batch-2"]),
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
fn mixes_lists_wave_generated_playlists_and_dashboard_stations() -> Result<(), String> {
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    let feed = p.rpc("mixes", Some(&acct), &json!({})).and_then(ok)?;
    let entries: Vec<(&str, &str)> = feed
        .get("mixes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m.get("mix").and_then(Value::as_str)?,
                m.pointer("/item/native").and_then(Value::as_str)?,
            ))
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("station", "st.user.onyourwave"),
            ("playlist", "pl.503.9001"),
            ("playlist", "pl.503.9002"),
            ("station", "st.mood.calm"),
        ]
    );
    let native = "st.user.onyourwave";
    let by_id = json!({ "action": "start", "station": { "native": native } });
    let start = p.rpc("station", Some(&acct), &by_id).and_then(ok)?;
    assert_eq!(natives(&start), ["t.101", "t.102"]);

    let mood_start = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "start", "station": { "native": "st.mood.calm" } }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&mood_start), ["t.102", "t.103"]);
    let mood_session = mood_start
        .get("session")
        .and_then(Value::as_str)
        .ok_or("mood session")?;
    let mood_next = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "next", "session": mood_session }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&mood_next), ["t.106", "t.107"]);

    let artist_start = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "start", "seed": { "native": "ar.7" } }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&artist_start), ["t.103", "t.102"]);

    let anonymous = p.rpc("mixes", None, &json!({})).and_then(ok)?;
    assert_eq!(anonymous, json!({ "mixes": [] }));
    let forged = json!({ "action": "start", "station": { "native": "st.user.../x" } });
    assert_eq!(
        err_code(p.rpc("station", Some(&acct), &forged)?).as_deref(),
        Some("invalid_request")
    );
    Ok(())
}

#[test]
fn my_wave_falls_back_to_rotor_session_api() -> Result<(), String> {
    let server = MockYmServer::start()?;
    server
        .stats
        .use_rotor_session
        .store(true, std::sync::atomic::Ordering::Relaxed);
    server
        .stats
        .empty_feedback_reply
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    let sess_start = p
        .rpc("station", Some(&acct), &json!({ "action": "start" }))
        .and_then(ok)?;
    assert_eq!(natives(&sess_start), ["t.101", "t.102"]);
    let rs_session = sess_start
        .get("session")
        .and_then(Value::as_str)
        .ok_or("rs session")?;
    assert!(rs_session.starts_with("s|rs-wave-7|"), "{rs_session}");
    let sess_next = p
        .rpc(
            "station",
            Some(&acct),
            &json!({ "action": "next", "session": rs_session }),
        )
        .and_then(ok)?;
    assert_eq!(natives(&sess_next), ["t.106"]);
    let rs_next_session = sess_next
        .get("session")
        .and_then(Value::as_str)
        .ok_or("rs next session")?;
    p.rpc(
        "station",
        Some(&acct),
        &json!({
            "action": "feedback",
            "session": rs_next_session,
            "event": "skip",
            "track": { "native": "t.106" },
            "position_ms": 9_000
        }),
    )
    .and_then(ok)?;
    let sess_fb = server.stats.hits_on("/rotor/session/rs-wave-7/feedback");
    assert_eq!(sess_fb.len(), 2);
    let first: Value =
        serde_json::from_str(sess_fb.first().map_or("", |h| h.body.as_str())).unwrap_or_default();
    assert_eq!(first.pointer("/event/type"), Some(&json!("radioStarted")));
    assert!(first.get("batchId").is_none());
    let second: Value =
        serde_json::from_str(sess_fb.get(1).map_or("", |h| h.body.as_str())).unwrap_or_default();
    assert_eq!(second.get("batchId"), Some(&json!("sess-batch-2")));
    assert_eq!(second.pointer("/event/type"), Some(&json!("skip")));
    assert_eq!(second.pointer("/event/totalPlayedSeconds"), Some(&json!(9)));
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

#[test]
fn mixes_survive_closed_shelves_and_fail_on_broken_ones() -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let server = MockYmServer::start()?;
    let mut p = spawn_with(&server, Some(TEST_SIGN_KEY))?;
    let acct = account();
    server.stats.fail_landing.store(true, Ordering::Relaxed);
    let broken = p.rpc("mixes", Some(&acct), &json!({})).and_then(ok);
    assert!(
        broken.is_err(),
        "an incomplete feed must not pass for the whole one"
    );
    server.stats.fail_landing.store(false, Ordering::Relaxed);

    server.stats.forbid_landing.store(true, Ordering::Relaxed);
    let partial = p.rpc("mixes", Some(&acct), &json!({})).and_then(ok)?;
    let partial_natives: Vec<&str> = partial
        .get("mixes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.pointer("/item/native").and_then(Value::as_str))
        .collect();
    assert_eq!(partial_natives, ["st.user.onyourwave", "st.mood.calm"]);

    server.stats.forbid_dashboard.store(true, Ordering::Relaxed);
    let closed = p.rpc("mixes", Some(&acct), &json!({})).and_then(ok)?;
    assert_eq!(
        closed.pointer("/mixes/0/item/native"),
        Some(&json!("st.user.onyourwave"))
    );
    assert_eq!(closed.pointer("/mixes/1"), None);
    Ok(())
}
