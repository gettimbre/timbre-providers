//! `timbre-plugin-conformance --mock-network --format json` against the mock
//! in `proxied` delivery, requiring `pass` on every capability check.

use crate::fixtures::{ALBUM, PL_PRIVATE, V_GEO, V_GONE, V_OK, V_PREM, V_TWO};
use crate::mock_server::MockYtm;
use crate::{GOOD_COOKIE, account, env_for};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn passes_timbre_plugin_conformance_cli() -> Result<(), String> {
    let bin = locate_conformance_binary()
        .ok_or("timbre-plugin-conformance not found (run `just conformance` or set TIMBRE_CONFORMANCE_BIN)")?;
    let server = MockYtm::start()?;
    let tmp = std::env::temp_dir().join(format!("ytm-conformance-{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);
    let fixtures_path = tmp.join("fixtures.json");
    let account_path = tmp.join("account.json");
    let tracks: Vec<String> = [V_OK, V_TWO, V_GEO, V_PREM, V_GONE]
        .iter()
        .map(|t| format!("t.{t}"))
        .collect();
    let fixtures = json!({
        "queries": ["synth"],
        "track_ids": tracks,
        "collection_ids": ["pl.LM", format!("pl.{PL_PRIVATE}"), format!("al.{ALBUM}")]
    });
    fs::write(&fixtures_path, fixtures.to_string()).map_err(|e| e.to_string())?;
    let acct = serde_json::to_string(&account(GOOD_COOKIE)).map_err(|e| e.to_string())?;
    fs::write(&account_path, acct).map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&bin);
    cmd.arg("--mock-network");
    for (k, v) in env_for(&server, "proxied", false) {
        cmd.args(["--env", &format!("{k}={v}")]);
    }
    let output = cmd
        .arg("--fixtures")
        .arg(&fixtures_path)
        .arg("--account-file")
        .arg(&account_path)
        .args(["--format", "json"])
        .arg(env!("CARGO_BIN_EXE_provider-ytm"))
        .output()
        .map_err(|e| format!("run conformance: {e}"))?;
    let _ = fs::remove_dir_all(&tmp);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let _ = std::fs::write(
        std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ytm-conformance.json"),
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
