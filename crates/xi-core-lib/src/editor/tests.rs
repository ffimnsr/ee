use super::*;
use crate::text_store::TextStore;
use crate::vlf::store::VlfStore;
use std::io::Write;
use tempfile::NamedTempFile;

fn insert_text(editor: &mut Editor, text: &str) {
    let mut builder = DeltaBuilder::new(editor.get_buffer().len());
    builder.replace(editor.get_buffer().len()..editor.get_buffer().len(), text.into());
    editor.this_edit_type = EditType::InsertChars;
    editor.add_delta(builder.build());
    let _ = editor.commit_delta();
    editor.update_edit_type();
}

fn vlf_editor(content: &str) -> (Editor, NamedTempFile) {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(content.as_bytes()).unwrap();
    file.flush().unwrap();

    let store = VlfStore::open(file.path()).unwrap();
    store.enable_editing();
    (Editor::with_vlf_store(store), file)
}

#[test]
fn commit_undo_checkpoint_starts_new_undo_group() {
    let mut editor = Editor::new();

    insert_text(&mut editor, "a");
    editor.commit_undo_checkpoint();
    insert_text(&mut editor, "b");

    editor.do_undo();
    assert_eq!(editor.get_buffer().to_string(), "a");

    editor.do_undo();
    assert_eq!(editor.get_buffer().to_string(), "");
}

#[test]
fn text_store_snapshot_preserves_constrained_mode() {
    let editor = Editor::with_text_mode("alpha\nbeta", DocumentMode::ConstrainedNormal);
    let store = editor.text_store_snapshot();

    assert_eq!(store.mode(), DocumentMode::ConstrainedNormal);
}

#[test]
fn set_pristine_if_equivalent_revision_preserves_dirty_newer_head() {
    let mut editor = Editor::with_text("alpha");
    let saved_rev_id = editor.get_head_rev_id();

    insert_text(&mut editor, "!");

    assert!(!editor.set_pristine_if_equivalent_revision(saved_rev_id));
    assert!(!editor.is_pristine());
}

#[test]
fn vlf_overlay_context_reuses_editor_undo_grouping() {
    let (mut editor, _file) = vlf_editor("hello");

    let first = editor.next_vlf_overlay_edit_context(EditType::InsertChars).unwrap();
    editor.vlf_store.as_ref().unwrap().apply_insert(5, " world", first).unwrap();
    editor.commit_vlf_overlay_revision(first.revision_id);
    editor.update_edit_type();

    let second = editor.next_vlf_overlay_edit_context(EditType::InsertChars).unwrap();
    editor.vlf_store.as_ref().unwrap().apply_insert(11, "!", second).unwrap();
    editor.commit_vlf_overlay_revision(second.revision_id);
    editor.update_edit_type();

    assert_eq!(first.undo_group, second.undo_group);
    let delta = editor.vlf_overlay_delta_for_undo_group(first.undo_group).unwrap();
    assert_eq!(delta.undo_group, first.undo_group);
    assert_eq!(delta.revision_id, first.revision_id);
    assert_eq!(delta.ops.len(), 2);

    editor.commit_undo_checkpoint();
    let third = editor.next_vlf_overlay_edit_context(EditType::InsertChars).unwrap();
    assert_ne!(third.undo_group, first.undo_group);
}

#[test]
fn vlf_overlay_history_gcs_with_editor_undo_gc() {
    let (mut editor, _file) = vlf_editor("hello");
    let mut first_group = None;

    for index in 0..=MAX_UNDOS {
        editor.commit_undo_checkpoint();
        let ctx = editor.next_vlf_overlay_edit_context(EditType::InsertChars).unwrap();
        if first_group.is_none() {
            first_group = Some(ctx.undo_group);
        }
        editor.vlf_store.as_ref().unwrap().apply_insert(5 + index as u64, "x", ctx).unwrap();
        editor.commit_vlf_overlay_revision(ctx.revision_id);
        editor.update_edit_type();
    }

    let first_group = first_group.unwrap();
    assert!(editor.vlf_overlay_delta_for_undo_group(first_group).is_some());

    editor.gc_undos();

    assert!(editor.vlf_overlay_delta_for_undo_group(first_group).is_none());
}

#[test]
fn editable_vlf_pristine_tracks_overlay_revisions() {
    let (mut editor, _file) = vlf_editor("hello");
    assert!(editor.is_pristine(), "fresh VLF editor should start pristine");

    let ctx = editor.next_vlf_overlay_edit_context(EditType::InsertChars).unwrap();
    editor.vlf_store.as_ref().unwrap().apply_insert(5, " world", ctx).unwrap();
    editor.commit_vlf_overlay_revision(ctx.revision_id);
    assert!(!editor.is_pristine(), "overlay edit should mark editor dirty");

    editor.set_pristine();
    assert!(editor.is_pristine(), "successful VLF save should reset pristine state");
}

#[test]
fn commit_delta_returns_cached_previous_text() {
    let mut editor = Editor::with_text("first");

    insert_text(&mut editor, " second");
    let mut builder = DeltaBuilder::new(editor.get_buffer().len());
    builder.replace(editor.get_buffer().len()..editor.get_buffer().len(), " third".into());
    editor.this_edit_type = EditType::InsertChars;
    editor.add_delta(builder.build());

    let (_, previous_text, _) = editor.commit_delta().expect("pending edit");
    assert_eq!(String::from(previous_text), "first second");
}

#[test]
fn yank_distributes_lines_across_matching_carets() {
    let mut editor = Editor::with_text("ab");
    let mut view = View::new(1.into(), crate::tabs::BufferId::new(2));
    let mut selection = Selection::new();
    selection.add_region(SelRegion::caret(0));
    selection.add_region(SelRegion::caret(2));
    view.set_selection(editor.get_buffer(), selection);

    editor.do_yank(&view, &Rope::from("one\ntwo"));

    assert_eq!(editor.get_buffer().to_string(), "oneabtwo");
}

#[test]
fn plugin_after_cursor_selects_priority_band() {
    assert!(plugin_edit_priority(u64::MAX, false) < CORE_EDIT_PRIORITY);
    assert!(plugin_edit_priority(u64::MAX, true) > CORE_EDIT_PRIORITY);

    fn apply_concurrent_plugin_edit(after_cursor: bool) -> String {
        let mut editor = Editor::with_text("ab");
        let plugin_rev = editor.get_head_rev_token();

        let mut core_builder = DeltaBuilder::new(2);
        core_builder.replace(1..1, "X".into());
        editor.add_delta(core_builder.build());

        let mut plugin_builder = DeltaBuilder::new(2);
        plugin_builder.replace(1..1, "P".into());
        assert!(
            editor
                .apply_external_edit(plugin_rev, plugin_builder.build(), 0, after_cursor, None,)
                .applied
        );
        editor.get_buffer().to_string()
    }

    assert_eq!(apply_concurrent_plugin_edit(false), "aPXb");
    assert_eq!(apply_concurrent_plugin_edit(true), "aXPb");
}

#[test]
fn plugin_edit() {
    let base_text = "hello";
    let mut editor = Editor::with_text(base_text);
    let mut builder = DeltaBuilder::new(base_text.len());
    builder.replace(0..0, "s".into());
    let delta = builder.build();
    let rev = editor.get_head_rev_token();

    editor.apply_external_edit(rev, delta.clone(), 55, false, None);
    editor.apply_external_edit(rev, delta, 55, false, None);

    assert_eq!(editor.get_buffer().to_string(), "sshello");
}
