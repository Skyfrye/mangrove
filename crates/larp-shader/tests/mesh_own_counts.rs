//! `LARP_MESH_OWN_COUNTS` and the shader cache's keys: off, no program's rules digest
//! (`emit::rules_for`, part of each translation's key) changes; on, the mesh programs' do and no
//! other's. The switch is read once per process, so the second half runs in a child process
//! with it set.

mod support;

use larp_shader::emit;
use support::*;

const SWITCH: &str = "LARP_MESH_OWN_COUNTS";
const NO_RULES: [u8; 32] = [0; 32];

#[test]
fn off_no_key_changes() {
    if std::env::var_os(SWITCH).is_some() {
        println!("skipped: {SWITCH} is set");
        return;
    }
    assert!(!emit::mesh_own_counts());
    for (name, container) in minimal_containers() {
        assert_eq!(emit::rules_for(&container), NO_RULES, "{name}");
    }
    assert_eq!(emit::mesh_own_counts_report(), (0, 0));
}

/// Run by [`on_only_mesh_keys_change`] with the switch set.
#[test]
#[ignore = "run by on_only_mesh_keys_change with LARP_MESH_OWN_COUNTS=1"]
fn child_on() {
    assert!(emit::mesh_own_counts());
    for (name, container) in minimal_containers() {
        assert_eq!(emit::rules_for(&container) != NO_RULES, name == "ms", "{name}");
    }
}

#[test]
fn on_only_mesh_keys_change() {
    let exe = std::env::current_exe().expect("the test's own path");
    let out = std::process::Command::new(exe)
        .args(["--exact", "child_on", "--ignored", "--test-threads=1"])
        .env(SWITCH, "1")
        .output()
        .expect("the child test");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
}
