//! `timbre-plugin-conformance --mock-network --format json` run against the
//! mock Yandex server, requiring every capability check to pass.

use crate::account;
use crate::mock_server::{MockYmServer, TEST_SIGN_KEY};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn passes_timbre_plugin_conformance_cli() -> Result<(), String> {
    let conformance_bin = locate_conformance_binary().ok_or(
        "timbre-plugin-conformance not found (run `just conformance` or set TIMBRE_CONFORMANCE_BIN)",
    )?;
    let server = MockYmServer::start()?;
    let base = server.base_url();
    let tmp = std::env::temp_dir().join(format!("ym-conformance-{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);
    let fixtures_path = tmp.join("fixtures.json");
    let account_path = tmp.join("account.json");
    let fixtures = json!({
        "queries": ["ambient"],
        "track_ids": ["t.101", "t.102", "t.103", "t.104", "t.105", "t.106", "t.107"],
        "collection_ids": ["pl.42.1003", "pl.likes", "al.55"]
    });
    fs::write(&fixtures_path, fixtures.to_string()).map_err(|e| format!("fixtures: {e}"))?;
    let acct = serde_json::to_string(&account()).map_err(|e| format!("acct: {e}"))?;
    fs::write(&account_path, acct).map_err(|e| format!("account: {e}"))?;

    let output = Command::new(&conformance_bin)
        .arg("--mock-network")
        .args(["--env", &format!("TIMBRE_YM_API_BASE={base}")])
        .args(["--env", "TIMBRE_YM_ART_BASE=https://avatars.yandex.net"])
        .args(["--env", &format!("TIMBRE_YM_SIGN_KEY={TEST_SIGN_KEY}")])
        .arg("--fixtures")
        .arg(&fixtures_path)
        .arg("--account-file")
        .arg(&account_path)
        .args(["--format", "json"])
        .arg(env!("CARGO_BIN_EXE_provider-yandex"))
        .output()
        .map_err(|e| format!("run conformance: {e}"))?;
    let _ = fs::remove_dir_all(&tmp);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = std::fs::write(
        std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("yandex-conformance.json"),
        stdout.as_bytes(),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "conformance failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    let report: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("parse report: {e}\n{stdout}"))?;
    assert_eq!(
        report.get("failed").and_then(Value::as_u64),
        Some(0),
        "{stdout}"
    );
    assert!(
        report.get("passed").and_then(Value::as_u64).unwrap_or(0) >= 11,
        "{stdout}"
    );
    let status_of = |id: &str| {
        report
            .get("checks")
            .and_then(Value::as_array)
            .and_then(|c| {
                c.iter()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(id))
            })
            .and_then(|x| x.get("status").and_then(Value::as_str))
            .map(str::to_owned)
    };
    for id in [
        "ops.search",
        "setup.config_fields",
        "setup.auth_hints",
        "ops.fetch",
        "ops.collections",
        "ops.locate",
        "stream.read_window_backpressure",
        "items.metadata_types",
        "ops.lyrics",
        "ops.album",
        "ops.artist",
        "ops.related",
        "ops.station",
        "ops.mixes",
        "ops.typed_collections",
    ] {
        assert_eq!(status_of(id).as_deref(), Some("pass"), "{id}: {stdout}");
    }
    Ok(())
}

fn locate_conformance_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TIMBRE_CONFORMANCE_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let exe = format!("timbre-plugin-conformance{}", std::env::consts::EXE_SUFFIX);
    // `just conformance` installs into target/conformance; the sibling path
    // serves a local `[patch]` checkout of the SDK.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    [
        root.join("target/conformance/bin"),
        root.join("../timbre/plugin-sdk/target/debug"),
    ]
    .into_iter()
    .map(|dir| dir.join(&exe))
    .find(|p| p.is_file())
}
