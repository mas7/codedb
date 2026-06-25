//! Differential crash-safety: at any interrupted publish, `current` resolves to
//! exactly one COMPLETE manifest (old before the flip, new after), and every
//! segment it names verifies.
use codedb_store::{
    begin_commit, publish, put_segment_bytes, read_current, segment, FactKind, Manifest,
    ObjectStore, RawFact, SourceMeta,
};

fn src() -> SourceMeta {
    SourceMeta {
        repo_path: "/x".into(),
        git_commit: "a".repeat(40),
        git_dirty: false,
        extractor_version: "0".into(),
        resolver_version: "0".into(),
    }
}

fn assert_complete_snapshot(os: &ObjectStore, root_dir: &std::path::Path) {
    let root = read_current(root_dir).expect("current resolves");
    let man = Manifest::decode(&os.get(root).expect("manifest object present"))
        .expect("manifest decodes");
    for s in &man.fact_segments {
        let h = codedb_store::Hash::from_hex(&s.hash).expect("seg hash");
        os.verify(h).expect("segment verifies");
    }
}

#[test]
fn crash_before_flip_keeps_old_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();

    // First snapshot (the "old" complete state).
    let seg_old = segment::encode_segment(
        1,
        &[RawFact {
            kind: FactKind::File,
            payload: b"old".to_vec(),
        }],
    );
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg_old, 1).unwrap();
    let old_root = publish(c, &os, root_dir).unwrap();

    // Simulate a second commit that wrote new objects but CRASHED before the
    // `current` flip: store the new segment object, but do NOT publish.
    let seg_new = segment::encode_segment(
        1,
        &[RawFact {
            kind: FactKind::File,
            payload: b"new".to_vec(),
        }],
    );
    let _new_seg_hash = os.put(&seg_new).unwrap();
    // recovery: current still points at old_root and it is complete.
    assert_eq!(read_current(root_dir).unwrap(), old_root);
    assert_complete_snapshot(&os, root_dir);
}

#[test]
fn crash_after_flip_keeps_new_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();

    let seg = segment::encode_segment(
        1,
        &[RawFact {
            kind: FactKind::Symbol,
            payload: b"s".to_vec(),
        }],
    );
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg, 1).unwrap();
    let new_root = publish(c, &os, root_dir).unwrap(); // includes the flip

    assert_eq!(read_current(root_dir).unwrap(), new_root);
    assert_complete_snapshot(&os, root_dir);
}

#[test]
fn torn_current_tmp_does_not_corrupt_live_root() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();
    let seg = segment::encode_segment(
        1,
        &[RawFact {
            kind: FactKind::File,
            payload: b"x".to_vec(),
        }],
    );
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg, 1).unwrap();
    let root = publish(c, &os, root_dir).unwrap();

    // Write a torn (partial/garbage) current.tmp — it must NOT affect `current`.
    std::fs::write(root_dir.join("current.tmp"), b"deadbe").unwrap();
    assert_eq!(read_current(root_dir).unwrap(), root); // live root intact
    assert_complete_snapshot(&os, root_dir);
}
