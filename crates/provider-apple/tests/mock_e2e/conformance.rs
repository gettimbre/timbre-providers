//! Runs `timbre-plugin-conformance --mock-network --format json` against the
//! real `provider-apple` binary and asserts every declared capability check
//! passes.

use crate::account;
use crate::env_for;
use crate::fixtures::{GOOD_USER_TOKEN, LIB_PLAYLIST_ID, PLAYLIST_ID};
use crate::mock_server::MockApple;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn passes_timbre_plugin_conformance_cli() -> Result<(), String> {
    let bin = locate_conformance_binary().ok_or(
        "timbre-plugin-conformance not found (run `just conformance` or set TIMBRE_CONFORMANCE_BIN)",
    )?;
    let server = MockApple::start()?;
    let tmp = std::env::temp_dir().join(format!("apple-conformance-{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);
    let fixtures_path = tmp.join("fixtures.json");
    let account_path = tmp.join("account.json");
    let fixtures = json!({
        "queries": ["night"],
        "slow_query": "slow",
        "track_ids": ["t.1001", "t.1002"],
        "collection_ids": ["pl.favorites", PLAYLIST_ID, format!("lpl.{LIB_PLAYLIST_ID}")]
    });
    fs::write(&fixtures_path, fixtures.to_string()).map_err(|e| e.to_string())?;
    let acct = serde_json::to_string(&account(GOOD_USER_TOKEN)).map_err(|e| e.to_string())?;
    fs::write(&account_path, acct).map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&bin);
    cmd.arg("--mock-network");
    for (k, v) in env_for(&server, None, Some("us")) {
        cmd.args(["--env", &format!("{k}={v}")]);
    }
    let output = cmd
        .arg("--fixtures")
        .arg(&fixtures_path)
        .arg("--account-file")
        .arg(&account_path)
        .args(["--format", "json"])
        .arg(env!("CARGO_BIN_EXE_provider-apple"))
        .output()
        .map_err(|e| format!("run conformance: {e}"))?;
    let _ = fs::remove_dir_all(&tmp);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = fs::write(
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("apple-conformance.json"),
        stdout.as_bytes(),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "conformance failed:\n{stdout}\n{stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).map_err(|e| format!("{e}\n{stdout}"))?;
    assert_eq!(
        report.get("failed").and_then(Value::as_u64),
        Some(0),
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
        "handshake.hello_valid",
        "setup.config_fields",
        "setup.auth_hints",
        "ops.search",
        "ops.fetch",
        "ops.collections",
        "ops.typed_collections",
        "ops.locate",
        "ops.lyrics",
        "ops.album",
        "ops.artist",
        "ops.related",
        "ops.station",
        "ops.mixes",
        "items.metadata_types",
        "stream.cancel_race",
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
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    [
        root.join("target/conformance/bin"),
        root.join("../timbre/plugin-sdk/target/debug"),
    ]
    .into_iter()
    .map(|dir| dir.join(&exe))
    .find(|p| p.is_file())
}
