use std::path::Path;

use git2::{IndexEntry, IndexTime, Repository};

use crate::conflict::{
    ConflictMarkerKind, has_stray_conflict_markers, parse_conflict_markers, scan_conflict_markers,
};
use crate::merge::{ConflictResolution, MergeSession, MergeStages, load_git_stages};

fn text_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

fn marker_session() -> MergeSession {
    let text = "top
<<<<<<< HEAD
ours1
ours2
=======
theirs1
>>>>>>> branch
bottom";
    MergeSession::from_text(text)
}

#[test]
fn parses_standard_diff3_and_zdiff3_markers() {
    let standard = text_lines(
        "before
<<<<<<< HEAD
ours line
=======
theirs line
>>>>>>> branch
after",
    );
    let blocks = parse_conflict_markers(&standard).expect("standard markers");
    assert_eq!(blocks.len(), 1);
    assert_eq!((blocks[0].start_line, blocks[0].end_line), (1, 6));
    assert_eq!(blocks[0].ours, vec!["ours line"]);
    assert!(blocks[0].base.is_empty());
    assert!(!blocks[0].has_base);
    assert_eq!(blocks[0].theirs, vec!["theirs line"]);
    assert_eq!(blocks[0].marker_lines.len(), 5);

    let diff3 = text_lines(
        "shared
<<<<<<< HEAD
ours
||||||| base
base1
base2
=======
theirs
>>>>>>> branch
tail",
    );
    let blocks = parse_conflict_markers(&diff3).expect("diff3 markers");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].ours, vec!["ours"]);
    assert_eq!(blocks[0].base, vec!["base1", "base2"]);
    assert!(blocks[0].has_base);
    assert_eq!(blocks[0].theirs, vec!["theirs"]);

    let zdiff3 = text_lines(
        "common prefix
<<<<<<< HEAD
ours tail
||||||| base
base tail
=======
theirs tail
>>>>>>> branch
common suffix",
    );
    let blocks = parse_conflict_markers(&zdiff3).expect("zdiff3 markers");
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].has_base);
    assert_eq!(blocks[0].base, vec!["base tail"]);
    assert_eq!(blocks[0].ours, vec!["ours tail"]);
    assert_eq!(blocks[0].theirs, vec!["theirs tail"]);

    let unterminated = text_lines("<<<<<<< HEAD\nours\n=======\ntheirs");
    let error = parse_conflict_markers(&unterminated).expect_err("unterminated block");
    assert_eq!(error.line, 0);
}

#[test]
fn stray_marker_scanner_flags_only_well_formed_markers() {
    let lines = text_lines(
        "<<<<<<< HEAD
ours
=======
theirs
>>>>>>> branch
||||||| base
=======
<<<<<<
not a marker",
    );
    let markers = scan_conflict_markers(&lines);
    assert_eq!(
        markers.iter().map(|marker| marker.kind).collect::<Vec<_>>(),
        vec![
            ConflictMarkerKind::Start,
            ConflictMarkerKind::Separator,
            ConflictMarkerKind::End,
            ConflictMarkerKind::Base,
            ConflictMarkerKind::Separator,
        ]
    );
    assert_eq!(markers[0].line, 0);
    assert!(has_stray_conflict_markers(&lines));
    assert!(!has_stray_conflict_markers(&text_lines("plain\n========\n")));
}

#[test]
fn resolves_every_conflict_resolution_variant() {
    let expected = [
        (ConflictResolution::Ours, vec!["top", "ours1", "ours2", "bottom"]),
        (ConflictResolution::Theirs, vec!["top", "theirs1", "bottom"]),
        (ConflictResolution::BothOursFirst, vec!["top", "ours1", "ours2", "theirs1", "bottom"]),
        (ConflictResolution::BothTheirsFirst, vec!["top", "theirs1", "ours1", "ours2", "bottom"]),
        (ConflictResolution::Base, vec!["top", "bottom"]),
    ];
    for (resolution, expected_lines) in expected {
        let mut session = marker_session();
        assert!(session.has_pending_conflicts());
        let edit = session.resolve(0, resolution).expect("resolution edit");
        assert_eq!(edit.range, 1..7);
        assert_eq!(session.result_lines, expected_lines);
        assert_eq!(session.conflicts[0].resolution, resolution);
        assert!(!session.has_pending_conflicts());
        assert_eq!(session.result_text(), expected_lines.join("\n"));
    }

    let mut custom = marker_session();
    let before = custom.result_lines.clone();
    let edit = custom.resolve(0, ConflictResolution::Custom).expect("custom edit");
    assert_eq!(custom.result_lines, before);
    assert_eq!(edit.range, 1..7);
    assert_eq!(custom.conflicts[0].resolution, ConflictResolution::Custom);

    let mut restored = marker_session();
    restored.resolve(0, ConflictResolution::Ours);
    restored.resolve(0, ConflictResolution::Unresolved).expect("restore markers");
    assert_eq!(restored.result_lines, before);
    assert!(restored.has_pending_conflicts());
}

#[test]
fn resolving_earlier_hunk_shifts_later_anchor() {
    let text = "<<<<<<< HEAD
a
=======
A
>>>>>>> branch
mid
<<<<<<< HEAD
b
=======
B
>>>>>>> branch
end";
    let mut session = MergeSession::from_text(text);
    assert_eq!(session.conflicts.len(), 2);
    assert_eq!(session.conflicts[0].result_range, 0..5);
    assert_eq!(session.conflicts[1].result_range, 6..11);

    session.resolve(0, ConflictResolution::Ours).expect("resolve first");
    assert_eq!(session.conflicts[1].result_range, 2..7);
    assert_eq!(session.conflict_at_line(2), Some(1));

    session.resolve(1, ConflictResolution::Theirs).expect("resolve second");
    assert_eq!(session.result_lines, vec!["a", "mid", "B", "end"]);
    assert!(!session.has_pending_conflicts());
}

#[test]
fn manual_edits_shift_anchors_and_mark_custom() {
    let mut session = marker_session();
    let initial = session.conflicts[0].result_range.clone();
    assert_eq!(initial, 1..7);

    assert!(session.apply_result_edit(
        0,
        0,
        &[String::from("inserted 1"), String::from("inserted 2")]
    ));
    assert_eq!(session.conflicts[0].result_range, 3..9);
    assert_eq!(
        session.conflicts[0].resolution,
        ConflictResolution::Unresolved,
        "an edit outside the hunk shifts anchors without changing resolution"
    );

    let range = session.conflicts[0].result_range.clone();
    assert!(session.apply_result_edit(
        range.start + 1,
        range.start + 2,
        &[String::from("edited a"), String::from("edited b"),]
    ));
    assert_eq!(session.conflicts[0].result_range.start, range.start);
    assert_eq!(session.conflicts[0].result_range.end, range.end + 1);

    let range = session.conflicts[0].result_range.clone();
    assert!(session.apply_result_edit(range.end, range.end, &[String::from("after")]));
    assert_eq!(session.conflicts[0].result_range, range);

    let mut synced = marker_session();
    let mut new_lines = synced.result_lines.clone();
    new_lines.insert(0, String::from("prefix"));
    assert!(synced.sync_result_lines(&new_lines));
    assert_eq!(synced.conflicts[0].result_range, 2..8);
    assert_eq!(
        synced.conflicts[0].resolution,
        ConflictResolution::Unresolved,
        "an external edit above the hunk shifts anchors only"
    );
    assert!(!synced.sync_result_lines(&new_lines));
}

#[test]
fn crlf_result_line_endings_survive_resolution() {
    let text = "top\r\n<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> branch\r\nbottom\r\n";
    let mut session = MergeSession::from_text(text);
    assert_eq!(session.result_line_ending, crate::text::LineEnding::CrLf);
    session.resolve(0, ConflictResolution::Ours).expect("resolve CRLF");
    assert_eq!(session.result_text(), "top\r\nours\r\nbottom\r\n");
}

#[test]
fn empty_conflict_sections_and_missing_base_resolve_to_empty_lines() {
    let mut session =
        MergeSession::from_text("before\n<<<<<<< HEAD\n=======\n>>>>>>> branch\nafter");
    assert_eq!(session.conflicts.len(), 1);
    session.resolve(0, ConflictResolution::Ours).expect("empty ours");
    assert_eq!(session.result_lines, vec!["before", "after"]);
    assert_eq!(session.conflict_at_line(1), Some(0), "empty hunk keeps its anchor line");

    let stages = MergeStages {
        base: None,
        ours: Some(crate::merge::MergeSide::from_text("only ours\n")),
        theirs: Some(crate::merge::MergeSide::from_text("only theirs\n")),
    };
    let mut add_add = MergeSession::from_result(stages, "");
    assert_eq!(add_add.conflicts.len(), 1);
    assert_eq!(add_add.conflicts[0].result_range, 0..0);
    assert!(!add_add.conflicts[0].has_base);
    add_add.resolve(0, ConflictResolution::Base).expect("empty base");
    assert!(add_add.result_lines.is_empty());
    assert_eq!(add_add.result_text(), "");
}

fn add_stage(repository: &Repository, path: &str, stage: u16, content: &str) {
    let id = repository.blob(content.as_bytes()).expect("write blob");
    let mut index = repository.index().expect("open index");
    let entry = IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode: 0o100644,
        uid: 0,
        gid: 0,
        file_size: content.len() as u32,
        id,
        flags: stage << 12,
        flags_extended: 0,
        path: path.as_bytes().to_vec(),
    };
    index.add(&entry).expect("add stage entry");
    index.write().expect("write index");
}

#[test]
fn git_index_stage_loader_handles_base_ours_theirs_and_missing_stages() {
    let temp = tempfile::tempdir().expect("temp repo");
    let repository = Repository::init(temp.path()).expect("init repo");

    add_stage(&repository, "full.txt", 1, "base\n");
    add_stage(&repository, "full.txt", 2, "ours\n");
    add_stage(&repository, "full.txt", 3, "theirs\n");
    add_stage(&repository, "add-add.txt", 2, "ours only\n");
    add_stage(&repository, "add-add.txt", 3, "theirs only\n");
    add_stage(&repository, "delete-modify.txt", 1, "base\n");
    add_stage(&repository, "delete-modify.txt", 2, "modified\n");

    let full = load_git_stages(&repository, Path::new("full.txt")).expect("load full");
    assert_eq!(full.base.expect("base").lines, vec!["base", ""]);
    assert_eq!(full.ours.expect("ours").lines, vec!["ours", ""]);
    assert_eq!(full.theirs.expect("theirs").lines, vec!["theirs", ""]);

    let add_add = load_git_stages(&repository, Path::new("add-add.txt")).expect("load add/add");
    assert!(add_add.base.is_none());
    assert_eq!(add_add.ours.as_ref().expect("ours").lines, vec!["ours only", ""]);
    assert_eq!(add_add.theirs.as_ref().expect("theirs").lines, vec!["theirs only", ""]);
    assert!(add_add.has_conflict_entries());

    let delete_modify =
        load_git_stages(&repository, Path::new("delete-modify.txt")).expect("load delete/modify");
    assert!(delete_modify.theirs.is_none());
    assert_eq!(delete_modify.ours.as_ref().expect("ours").lines, vec!["modified", ""]);

    let mut delete_session = MergeSession::from_result(delete_modify, "modified\n");
    assert_eq!(delete_session.conflicts.len(), 1);
    let delete_edit =
        delete_session.resolve(0, ConflictResolution::Theirs).expect("delete via theirs");
    assert!(delete_edit.lines.is_empty());
    assert_eq!(delete_session.result_lines, Vec::<String>::new());
}

#[test]
fn from_git_index_reads_worktree_markers_and_stages() {
    let temp = tempfile::tempdir().expect("temp repo");
    let repository = Repository::init(temp.path()).expect("init repo");
    add_stage(&repository, "conflicted.txt", 1, "base\n");
    add_stage(&repository, "conflicted.txt", 2, "ours\n");
    add_stage(&repository, "conflicted.txt", 3, "theirs\n");
    std::fs::write(
        temp.path().join("conflicted.txt"),
        "top\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\nbottom\n",
    )
    .expect("write worktree conflict");

    let mut session = MergeSession::from_git_index(temp.path(), Path::new("conflicted.txt"))
        .expect("load session");
    assert_eq!(session.stages.ours.as_ref().expect("ours").lines, vec!["ours", ""]);
    assert_eq!(session.result_lines.len(), 8);
    assert_eq!(session.conflicts.len(), 1);
    assert_eq!(session.conflicts[0].result_range, 1..6);
    session.resolve(0, ConflictResolution::Ours).expect("resolve");
    assert_eq!(session.result_text(), "top\nours\nbottom\n");
}
