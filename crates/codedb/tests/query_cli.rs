//! CLI smoke test for `codedb query`.
//!
//! Builds a real store via the library (extract_commit + resolve_snapshot),
//! then runs the `codedb` binary with `query callers <store> --symbol` and
//! asserts the output is valid JSON containing `"items"` and `"meta"`.

use codedb_extract::extract_commit;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use std::process::Command;

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git")
            .success(),
        "git {args:?} failed"
    );
}

/// Build the same two-file fixture used by the query property tests.
fn build_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");
    std::fs::write(
        repo.join("src/net.rs"),
        b"pub struct Client;\n\
          impl Client {\n\
              pub fn connect(&self) -> bool { self.decode(); true }\n\
              pub fn decode(&self) -> Vec<u8> { vec![] }\n\
          }\n",
    )
    .expect("write net.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve");

    (tmp, store)
}

#[test]
fn query_callers_outputs_json_with_items_and_meta() {
    let codedb_bin = env!("CARGO_BIN_EXE_codedb");
    let (_tmp, store) = build_fixture();

    let output = Command::new(codedb_bin)
        .args([
            "query",
            "callers",
            store.to_str().expect("store path utf8"),
            "--symbol",
            "crate::net::Client::connect",
        ])
        .output()
        .expect("run codedb binary");

    assert!(
        output.status.success(),
        "codedb query callers exited with non-zero status: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");

    assert!(
        parsed.get("items").is_some(),
        "JSON response must contain an 'items' key; got: {parsed}"
    );
    assert!(
        parsed.get("meta").is_some(),
        "JSON response must contain a 'meta' key; got: {parsed}"
    );
}
