//! Integration cases that share one test binary.
//!
//! `autotests = false` keeps cargo from linking every file under `tests/` as
//! its own executable; the files listed here are modules of this binary.
//! Tests that need their own process (a global allocator, a custom harness)
//! stay declared as separate `[[test]]` targets.
//!
//! Run a subset with the libtest filter:
//! `cargo test -p <crate> --test all -- <name>`.

#[path = "pipeline.rs"]
mod pipeline;
#[path = "plugin_migration.rs"]
mod plugin_migration;
#[path = "plugin_render_exit.rs"]
mod plugin_render_exit;
#[path = "randomize.rs"]
mod randomize;
#[path = "render.rs"]
mod render;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The `ocp` under test, with its media and derived caches in a per-process
/// scratch directory. The child is the normal binary, so `cfg(test)` never
/// reaches it; the harness supplies the existing overrides instead.
pub fn ocp() -> Command {
    // The profile must have an existing parent and a single initializer.
    static NEXT_PROFILE: AtomicUsize = AtomicUsize::new(0);
    let scratch = oc_audio::private_fs::test_root();
    let profile = scratch.join(format!(
        "cli-profile-{}",
        NEXT_PROFILE.fetch_add(1, Ordering::Relaxed)
    ));
    let root = scratch.join("cli-process");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocp"));
    command
        .env("OPENCOMPOSE_CONFIG_DIR", profile)
        .env("OCP_PLUGIN_SCAN_HELPER", env!("CARGO_BIN_EXE_ocp"))
        .env(oc_host::TEST_PLUGIN_ROOT, root.join("plugins"))
        .env("OCP_MEDIA_CACHE_DIR", root.join("media"))
        .env("OCP_DERIVED_CACHE_DIR", root.join("derived"))
        .env(
            "OCP_PLUGIN_SCAN_RECEIPTS",
            root.join("plugin-scan-receipts.json"),
        );
    command
}

#[test]
fn session_start_reports_invalid_configuration_profile() {
    use std::fs;
    let directory = tempfile::tempdir_in(oc_audio::private_fs::test_root()).unwrap();
    let existing = directory.path().join("existing");
    fs::create_dir(&existing).unwrap();
    let fixture = existing.join("keep.txt");
    fs::write(&fixture, "untouched").unwrap();
    let output = ocp()
        .env("OPENCOMPOSE_CONFIG_DIR", &existing)
        .args(["session", "start"])
        .output()
        .unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(reply["code"], "configuration");
    assert_eq!(reply["reason"], "not_private_directory");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("dedicated private OpenCompose profile directory"));
    assert!(!message.contains(&*existing.to_string_lossy()));
    assert_eq!(fs::read_to_string(fixture).unwrap(), "untouched");
    assert_eq!(fs::read_dir(existing).unwrap().count(), 1);
}

#[test]
fn session_call_explains_malformed_input_without_a_host() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project.ocp");
    std::fs::write(&project, "@project Test").unwrap();
    let input = directory.path().join("request.json");
    std::fs::write(&input, "{ malformed request").unwrap();
    let output = ocp()
        .args(["session", "call", "project_get", "--id", "summary"])
        .arg("--workspace")
        .arg(directory.path())
        .arg("--project")
        .arg(project)
        .args(["--host", "host", "--session", "conversation", "--file"])
        .arg(input)
        .output()
        .unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(reply["code"], "invalid_json");
    assert!(reply["message"].as_str().unwrap().contains("--file"));
    assert!(!reply.to_string().contains("malformed request"));
}

/// Score-only engine fixtures enter the CLI as explicit playback snapshots.
fn snapshot(source: &str) -> Vec<u8> {
    oc_dsl::diff::compressed::encode_project(&oc_dsl::parse(source).unwrap()).unwrap()
}

#[path = "suite/authored.rs"]
mod authored;
