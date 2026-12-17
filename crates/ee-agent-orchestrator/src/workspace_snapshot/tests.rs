use super::*;

fn store(dir: Option<PathBuf>) -> WorkspaceSnapshotStore {
    let log = match dir {
        Some(dir) => SessionLogConfig::durable(dir),
        None => SessionLogConfig::default(),
    };
    WorkspaceSnapshotStore::from_config(&WorkspaceSnapshotConfig::default(), &log)
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent dir");
    }
    std::fs::write(path, text).expect("write fixture");
}

#[test]
fn turn_diff_reports_exactly_the_changed_files() {
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    write(&root.join("a.rs"), "fn a() {}\n");
    write(&root.join("b.rs"), "fn b() {}\n");
    write(&root.join("c.rs"), "fn c() {}\n");
    let store = store(None);

    let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start capture");
    write(&root.join("a.rs"), "fn a() { changed(); }\n");
    write(&root.join("b.rs"), "fn b() { changed(); }\n");
    write(&root.join("c.rs"), "fn c() { changed(); }\n");
    store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end capture");

    let diff = store
        .turn_diff("session-a", record.turn, root)
        .expect("diff reads")
        .expect("turn has a diff");
    let paths: Vec<_> = diff.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, vec!["a.rs", "b.rs", "c.rs"]);
    assert!(diff.files.iter().all(|file| file.change == DiffChange::Modified));
    assert!(
        diff.files
            .iter()
            .all(|file| file.patch.as_deref().is_some_and(|patch| patch.contains("changed")))
    );
}

#[cfg(unix)]
#[test]
fn display_path_matches_a_symlinked_primary_root() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    let holder = tempfile::tempdir().expect("holder");
    let alias = holder.path().join("workspace-alias");
    symlink(root, &alias).expect("symlink workspace");
    let entry = SnapshotEntry {
        root: std::fs::canonicalize(root).expect("canonical root").to_string_lossy().into_owned(),
        path: "a.rs".to_string(),
        blob: "deadbeef".to_string(),
        size: 1,
    };
    assert_eq!(entry.display_path(&alias), "a.rs");
}

#[cfg(unix)]
#[test]
fn canonical_roots_dedupe_symlink_aliases() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    let holder = tempfile::tempdir().expect("holder");
    let alias = holder.path().join("workspace-alias");
    symlink(root, &alias).expect("symlink workspace");
    let roots = canonical_roots(&[root.to_path_buf(), alias]);
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0], std::fs::canonicalize(root).expect("canonical root"));
}

#[test]
fn selective_restore_restores_one_file_and_leaves_the_other() {
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    write(&root.join("a.rs"), "original-a\n");
    write(&root.join("b.rs"), "original-b\n");
    let store = store(None);
    let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start capture");
    write(&root.join("a.rs"), "changed-a\n");
    write(&root.join("b.rs"), "changed-b\n");
    store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end capture");

    store
        .restore_turn_files("session-a", record.turn, &["a.rs".to_string()], &[root.to_path_buf()])
        .expect("restore selected path");
    assert_eq!(std::fs::read_to_string(root.join("a.rs")).expect("a"), "original-a\n");
    assert_eq!(std::fs::read_to_string(root.join("b.rs")).expect("b"), "changed-b\n");
}

#[test]
fn selective_restore_removes_a_file_added_by_the_turn() {
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    write(&root.join("keep.rs"), "keep\n");
    let store = store(None);
    let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start capture");
    write(&root.join("added.rs"), "new file\n");
    store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end capture");

    store
        .restore_turn_files(
            "session-a",
            record.turn,
            &["added.rs".to_string()],
            &[root.to_path_buf()],
        )
        .expect("restore removes the added file");
    assert!(!root.join("added.rs").exists());
    assert!(root.join("keep.rs").exists());
}

#[test]
fn ignored_files_are_excluded_from_snapshots() {
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    write(&root.join(".ignore"), "ignored.txt\n");
    write(&root.join("tracked.rs"), "tracked\n");
    write(&root.join("ignored.txt"), "ignored\n");
    let store = store(None);
    store.begin_turn("session-a", &[root.to_path_buf()]).expect("capture");
    let latest = store.latest_turn("session-a").expect("latest").expect("turn exists");
    let record = store.turn_record("session-a", latest).expect("record").expect("exists");
    let snapshot =
        store.load_snapshot("session-a", &record.start).expect("load").expect("snapshot");
    let paths: Vec<_> = snapshot.entries.iter().map(|entry| entry.path.as_str()).collect();
    assert!(paths.contains(&"tracked.rs"));
    assert!(!paths.contains(&"ignored.txt"), "ignored file captured: {paths:?}");
}

#[test]
fn durable_snapshot_storage_is_pruned_with_the_session() {
    let state = tempfile::tempdir().expect("state");
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    write(&root.join("a.rs"), "a\n");
    let store = store(Some(state.path().to_path_buf()));
    let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("capture");
    store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end capture");
    let session_dir = state.path().join("snapshots").join(sanitize_component("session-a"));
    assert!(session_dir.exists(), "durable snapshot dir exists before purge");

    store.purge_session("session-a");
    assert!(!session_dir.exists(), "snapshot storage follows session lifecycle");
    assert!(store.turn_record("session-a", record.turn).expect("record read").is_none());
}
