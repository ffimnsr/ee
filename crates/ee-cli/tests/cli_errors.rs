//! CLI error-surface regressions: failed commands must print one readable
//! `Display` line, never Rust's `Debug`-formatted `Error: Custom { .. }`.

use std::process::Command;

#[test]
fn top_level_failures_render_display_without_debug_wrappers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let missing = temp.path().join("missing-config.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_ee"))
        .arg("--config")
        .arg(&missing)
        .args(["do", "trust"])
        .output()
        .expect("run ee");

    assert!(!output.status.success(), "missing --config must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error:"), "friendly prefix missing: {stderr}");
    assert!(stderr.contains("--config"), "actionable context missing: {stderr}");
    assert!(!stderr.contains("ee: error:"), "redundant prefix stack leaked: {stderr}");
    assert!(!stderr.contains("Custom {"), "debug wrapper leaked: {stderr}");
    assert!(!stderr.contains("ValidationFailure("), "typed enum leaked: {stderr}");
}
