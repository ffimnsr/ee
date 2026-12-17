//! Detailed per-turn diff report for the read-only `session/turn_diff` query.
//!
//! Counts are computed from the full text diff before the patch byte cap, so a
//! truncated patch never shrinks the reported `+N -M` totals.  Binary or
//! non-UTF-8 files report zero line counts and no patch.  Patches are emitted
//! only when requested and stay bounded per file and across one response.

use super::*;
use similar::ChangeTag;

/// Maximum cumulative patch bytes returned in one report response.
pub(crate) const MAX_TURN_DIFF_PATCH_BYTES: usize = 256 * 1024;

/// Result of resolving one turn diff report request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnDiffReportLookup {
    /// A settled turn with a start/end snapshot pair.
    Ready(TurnDiffReport),
    /// The latest (or explicit) turn has no end snapshot yet.
    InProgress(u64),
    /// No such captured turn exists for the session.
    Missing,
}

/// One settled turn's changed-file report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnDiffReport {
    /// Snapshot turn sequence.
    pub(crate) turn: u64,
    /// Changed files in sorted display-path order.
    pub(crate) files: Vec<TurnDiffReportFile>,
    /// Capture was bounded or patches were dropped/truncated for size.
    pub(crate) truncated: bool,
}

/// One changed file row in a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnDiffReportFile {
    /// Display path relative to the primary root when inside it.
    pub(crate) path: String,
    /// Change kind.
    pub(crate) change: DiffChange,
    /// Added line count from the full text diff.
    pub(crate) additions: u64,
    /// Deleted line count from the full text diff.
    pub(crate) deletions: u64,
    /// File content is binary/non-UTF-8 and has no text patch.
    pub(crate) binary: bool,
    /// Unified patch when requested, representable, and within the cap.
    pub(crate) patch: Option<String>,
    /// The file's patch was truncated or dropped for size.
    pub(crate) patch_truncated: bool,
}

impl WorkspaceSnapshotStore {
    /// Builds a detailed report for one settled turn.
    ///
    /// `requested_turn` selects an explicit snapshot turn or the latest turn.
    /// `path_filter` narrows the report to one display path.  `include_patches`
    /// controls whether bounded unified patches are attached.
    pub(crate) fn turn_diff_report(
        &self,
        session_id: &str,
        requested_turn: Option<u64>,
        primary_root: &Path,
        include_patches: bool,
        path_filter: Option<&str>,
    ) -> Result<TurnDiffReportLookup, OrchestratorError> {
        let turn = match requested_turn {
            Some(turn) => turn,
            None => match self.latest_turn(session_id)? {
                Some(turn) => turn,
                None => return Ok(TurnDiffReportLookup::Missing),
            },
        };
        let Some(record) = self.turn_record(session_id, turn)? else {
            return Ok(TurnDiffReportLookup::Missing);
        };
        let Some(end) = record.end else { return Ok(TurnDiffReportLookup::InProgress(turn)) };
        let start_snapshot = self.load_snapshot(session_id, &record.start)?.ok_or_else(|| {
            OrchestratorError::InvalidState(format!("start snapshot {} is missing", record.start))
        })?;
        let end_snapshot = self.load_snapshot(session_id, &end)?.ok_or_else(|| {
            OrchestratorError::InvalidState(format!("end snapshot {end} is missing"))
        })?;
        let start_entries = entry_map(&start_snapshot);
        let end_entries = entry_map(&end_snapshot);
        let mut keys: Vec<(String, String)> =
            start_entries.keys().chain(end_entries.keys()).cloned().collect();
        keys.sort();
        keys.dedup();

        let mut files = Vec::new();
        let mut truncated = start_snapshot.truncated || end_snapshot.truncated;
        let mut patch_budget = MAX_TURN_DIFF_PATCH_BYTES;
        for key in keys {
            let before = start_entries.get(&key);
            let after = end_entries.get(&key);
            let change = match (before, after) {
                (None, Some(_)) => DiffChange::Added,
                (Some(_), None) => DiffChange::Deleted,
                (Some(before), Some(after)) if before.blob != after.blob => DiffChange::Modified,
                _ => continue,
            };
            let display =
                after.or(before).map(|entry| entry.display_path(primary_root)).unwrap_or_default();
            if path_filter.is_some_and(|path| path != display) {
                continue;
            }
            let before_bytes = match before {
                Some(entry) => self.load_object(session_id, &entry.blob)?,
                None => None,
            };
            let after_bytes = match after {
                Some(entry) => self.load_object(session_id, &entry.blob)?,
                None => None,
            };
            let before_text = text_side(before_bytes.as_deref());
            let after_text = text_side(after_bytes.as_deref());
            let binary = before_text.is_none() || after_text.is_none();
            let (additions, deletions, patch, patch_truncated) = if binary {
                (0, 0, None, false)
            } else {
                let before_text = before_text.unwrap_or(None).unwrap_or("");
                let after_text = after_text.unwrap_or(None).unwrap_or("");
                let diff = similar::TextDiff::from_lines(before_text, after_text);
                let mut additions = 0u64;
                let mut deletions = 0u64;
                for change in diff.iter_all_changes() {
                    match change.tag() {
                        ChangeTag::Insert => additions = additions.saturating_add(1),
                        ChangeTag::Delete => deletions = deletions.saturating_add(1),
                        ChangeTag::Equal => {}
                    }
                }
                let mut patch = None;
                let mut patch_truncated = false;
                if include_patches {
                    let rendered =
                        diff.unified_diff().context_radius(3).header("a", "b").to_string();
                    let mut text = rendered;
                    if text.len() > self.config.max_patch_bytes {
                        text = truncate_utf8(text, self.config.max_patch_bytes);
                        patch_truncated = true;
                    }
                    if text.len() <= patch_budget {
                        patch_budget -= text.len();
                        patch = Some(text);
                    } else {
                        patch_truncated = true;
                        truncated = true;
                    }
                }
                (additions, deletions, patch, patch_truncated)
            };
            files.push(TurnDiffReportFile {
                path: display,
                change,
                additions,
                deletions,
                binary,
                patch,
                patch_truncated,
            });
        }
        Ok(TurnDiffReportLookup::Ready(TurnDiffReport { turn, files, truncated }))
    }
}

/// Returns `Some(Some(text))` for valid text, `None` for binary/non-UTF-8
/// content, and `Some(None)` when the side is absent.
fn text_side(bytes: Option<&[u8]>) -> Option<Option<&str>> {
    let Some(bytes) = bytes else { return Some(None) };
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok().map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_log::SessionLogConfig;

    fn store() -> WorkspaceSnapshotStore {
        WorkspaceSnapshotStore::from_config(
            &WorkspaceSnapshotConfig::default(),
            &SessionLogConfig::default(),
        )
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(path, text).expect("write");
    }

    fn ready(lookup: TurnDiffReportLookup) -> TurnDiffReport {
        match lookup {
            TurnDiffReportLookup::Ready(report) => report,
            other => panic!("expected ready report, got {other:?}"),
        }
    }

    #[test]
    fn report_counts_additions_and_deletions_without_patches_for_summary() {
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path();
        write(&root.join("a.rs"), "one\ntwo\nthree\n");
        write(&root.join("gone.txt"), "bye\n");
        let store = store();
        let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start");
        write(&root.join("a.rs"), "one\nTWO\nthree\nfour\n");
        std::fs::remove_file(root.join("gone.txt")).expect("delete");
        write(&root.join("new.txt"), "hello\nworld\n");
        store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end");

        let report =
            ready(store.turn_diff_report("session-a", None, root, false, None).expect("report"));
        assert_eq!(report.turn, record.turn);
        let a = report.files.iter().find(|file| file.path == "a.rs").expect("a");
        assert_eq!(a.change, DiffChange::Modified);
        assert_eq!((a.additions, a.deletions), (2, 1));
        assert!(a.patch.is_none(), "summary omits patches");
        let added = report.files.iter().find(|file| file.path == "new.txt").expect("new");
        assert_eq!(added.change, DiffChange::Added);
        assert_eq!((added.additions, added.deletions), (2, 0));
        let deleted = report.files.iter().find(|file| file.path == "gone.txt").expect("gone");
        assert_eq!(deleted.change, DiffChange::Deleted);
        assert_eq!((deleted.additions, deleted.deletions), (0, 1));
    }

    #[test]
    fn report_path_filter_returns_only_that_patch() {
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path();
        write(&root.join("a.rs"), "before\n");
        write(&root.join("b.rs"), "before\n");
        let store = store();
        let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start");
        write(&root.join("a.rs"), "after\n");
        write(&root.join("b.rs"), "after\n");
        store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end");

        let report = ready(
            store.turn_diff_report("session-a", None, root, true, Some("b.rs")).expect("report"),
        );
        assert_eq!(report.files.len(), 1);
        let file = &report.files[0];
        assert_eq!(file.path, "b.rs");
        assert_eq!((file.additions, file.deletions), (1, 1));
        let patch = file.patch.as_deref().expect("patch included");
        assert!(patch.contains("-before"), "{patch}");
        assert!(patch.contains("+after"), "{patch}");
    }

    #[test]
    fn report_marks_binary_files_without_patch() {
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path();
        std::fs::write(root.join("img.bin"), [0u8, 1, 2, 3]).expect("seed");
        let store = store();
        let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start");
        std::fs::write(root.join("img.bin"), [0u8, 9, 8, 7]).expect("edit");
        store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end");

        let report =
            ready(store.turn_diff_report("session-a", None, root, true, None).expect("report"));
        let file = report.files.iter().find(|file| file.path == "img.bin").expect("binary");
        assert!(file.binary);
        assert!(file.patch.is_none());
        assert_eq!((file.additions, file.deletions), (0, 0));
    }

    #[test]
    fn truncated_patch_still_reports_full_counts() {
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path();
        let before: String = (0..4000).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..4000).map(|i| format!("changed {i}\n")).collect();
        write(&root.join("big.txt"), &before);
        let config = WorkspaceSnapshotConfig { max_patch_bytes: 512, ..Default::default() };
        let store = WorkspaceSnapshotStore::from_config(&config, &SessionLogConfig::default());
        let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start");
        write(&root.join("big.txt"), &after);
        store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end");

        let report = ready(
            store.turn_diff_report("session-a", None, root, true, Some("big.txt")).expect("report"),
        );
        let file = &report.files[0];
        assert!(file.patch_truncated);
        assert_eq!(file.additions, 4000);
        assert_eq!(file.deletions, 4000);
        assert!(file.patch.as_deref().is_some_and(|patch| patch.contains("patch truncated")));
    }

    #[test]
    fn in_progress_and_missing_turns_are_distinct() {
        let workspace = tempfile::tempdir().expect("workspace");
        let root = workspace.path();
        write(&root.join("a.rs"), "a\n");
        let store = store();
        assert_eq!(
            store.turn_diff_report("session-a", None, root, false, None).expect("lookup"),
            TurnDiffReportLookup::Missing
        );
        let record = store.begin_turn("session-a", &[root.to_path_buf()]).expect("start");
        assert_eq!(
            store.turn_diff_report("session-a", None, root, false, None).expect("lookup"),
            TurnDiffReportLookup::InProgress(record.turn)
        );
        store.finish_turn("session-a", record.turn, &[root.to_path_buf()]).expect("end");
        assert_eq!(
            store
                .turn_diff_report("session-a", Some(record.turn + 9), root, false, None)
                .expect("lookup"),
            TurnDiffReportLookup::Missing
        );
    }
}
