//! End-to-end CLI smoke test driving the real binary.
use std::process::Command;

fn codedb() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codedb"))
}

#[test]
fn init_then_status_reports_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");

    let out = codedb()
        .args(["init", store.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(store.join("objects").is_dir());

    let out = codedb()
        .args(["status", store.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("no snapshot") || s.contains("records"),
        "status output: {s}"
    );
}
