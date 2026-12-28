//! Cached document snapshot with revision-checked delta application.

use ee_plugin_api::model::{DeltaOp, PluginUpdate};

/// Failure modes for cache updates.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CacheError {
    #[error("revision mismatch: expected {expected}, got {found}")]
    RevisionMismatch { expected: u64, found: u64 },
    #[error("update carries no delta; fetch a fresh snapshot")]
    NeedsSnapshot,
    #[error("delta produced an unexpected document size or line count")]
    InvalidDelta,
}

/// One reversible text edit, used to roll back a failed update.
enum UndoOp {
    DeleteInserted { offset: usize, len: usize },
    ReinsertRemoved { offset: usize, text: String },
}

/// Cached document text and derived counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentCache {
    rev: u64,
    text: String,
    len: usize,
    line_count: usize,
    /// Byte offset of each line start, ascending. `line_starts[0]` is always 0
    /// and `line_starts.len() == line_count`.
    line_starts: Vec<usize>,
}

impl DocumentCache {
    /// Build a cache from a full snapshot.
    pub fn new(rev: u64, text: impl Into<String>) -> Self {
        let text = text.into();
        let len = text.len();
        let line_starts = line_starts_from_text(&text);
        let line_count = line_starts.len();
        Self { rev, text, len, line_count, line_starts }
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    /// Zero-based logical line containing `offset`, if `offset` is a valid
    /// UTF-8 boundary in the cached text.
    pub fn line_of_offset(&self, offset: usize) -> Option<usize> {
        if offset > self.text.len() || !self.text.is_char_boundary(offset) {
            return None;
        }
        let line = self.line_starts.partition_point(|&start| start <= offset);
        Some(line.saturating_sub(1))
    }

    /// Byte offset where logical `line` starts, if the line exists.
    pub fn offset_of_line(&self, line: usize) -> Option<usize> {
        self.line_starts.get(line).copied()
    }

    /// Text of logical `line` without its trailing newline character.
    pub fn line_text(&self, line: usize) -> Option<&str> {
        let start = self.offset_of_line(line)?;
        let end = match self.line_starts.get(line + 1) {
            Some(&next_start) => next_start.saturating_sub(1),
            None => self.text.len(),
        };
        self.text.get(start..end.max(start))
    }

    /// Apply a sequential update.
    ///
    /// Updates must advance the revision by exactly one. A missing delta means
    /// the host could not stream the change, so the caller must fetch a full
    /// snapshot instead of guessing.
    ///
    /// The delta mutates the cached text and line index in place; a rejected
    /// update is rolled back so the cache stays byte-identical.
    pub fn apply_update(&mut self, update: &PluginUpdate) -> Result<(), CacheError> {
        if update.rev != self.rev + 1 {
            return Err(CacheError::RevisionMismatch { expected: self.rev + 1, found: update.rev });
        }
        let delta = update.delta.as_ref().ok_or(CacheError::NeedsSnapshot)?;
        let mut undo = Vec::with_capacity(delta.ops.len());

        let applied = delta.ops.iter().all(|op| match op {
            DeltaOp::Insert { offset, text } => {
                let offset = *offset;
                if offset > self.text.len() || !self.text.is_char_boundary(offset) {
                    return false;
                }
                self.text.insert_str(offset, text);
                self.line_starts_insert(offset, text);
                undo.push(UndoOp::DeleteInserted { offset, len: text.len() });
                true
            }
            DeltaOp::Delete { start, end } => {
                let (start, end) = (*start, *end);
                if start > end
                    || end > self.text.len()
                    || !self.text.is_char_boundary(start)
                    || !self.text.is_char_boundary(end)
                {
                    return false;
                }
                let removed = self.text[start..end].to_owned();
                self.text.replace_range(start..end, "");
                self.line_starts_delete(start, end);
                undo.push(UndoOp::ReinsertRemoved { offset: start, text: removed });
                true
            }
        });

        let len = self.text.len();
        let line_count = self.line_starts.len();
        if !applied || len != update.new_len || line_count != update.new_line_count {
            for op in undo.into_iter().rev() {
                match op {
                    UndoOp::DeleteInserted { offset, len } => {
                        self.text.replace_range(offset..offset + len, "");
                    }
                    UndoOp::ReinsertRemoved { offset, text } => {
                        self.text.insert_str(offset, &text);
                    }
                }
            }
            self.rebuild_line_index();
            return Err(CacheError::InvalidDelta);
        }

        self.len = len;
        self.line_count = line_count;
        self.rev = update.rev;
        Ok(())
    }

    fn rebuild_line_index(&mut self) {
        self.len = self.text.len();
        self.line_starts = line_starts_from_text(&self.text);
        self.line_count = self.line_starts.len();
    }

    fn line_starts_insert(&mut self, offset: usize, inserted: &str) {
        let inserted_len = inserted.len();
        let first_after = self.line_starts.partition_point(|&start| start <= offset);
        for start in &mut self.line_starts[first_after..] {
            *start += inserted_len;
        }
        let new_starts = inserted
            .bytes()
            .enumerate()
            .filter_map(|(index, byte)| (byte == b'\n').then_some(offset + index + 1))
            .collect::<Vec<_>>();
        if !new_starts.is_empty() {
            self.line_starts.splice(first_after..first_after, new_starts);
        }
    }

    fn line_starts_delete(&mut self, start: usize, end: usize) {
        let remove_from = self.line_starts.partition_point(|&line_start| line_start <= start);
        let remove_to = self.line_starts.partition_point(|&line_start| line_start <= end);
        if remove_to > remove_from {
            self.line_starts.drain(remove_from..remove_to);
        }
        let delta = end - start;
        for line_start in &mut self.line_starts[remove_from..] {
            *line_start -= delta;
        }
    }
}

fn line_starts_from_text(text: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(text.bytes().filter(|byte| *byte == b'\n').count() + 1);
    starts.push(0);
    starts.extend(
        text.bytes().enumerate().filter_map(|(index, byte)| (byte == b'\n').then_some(index + 1)),
    );
    starts
}

#[cfg(test)]
mod tests {
    use super::*;
    use ee_plugin_api::model::{DeltaOp, DocumentDelta, ViewId};

    fn update(rev: u64, ops: Vec<DeltaOp>, new_len: usize, new_line_count: usize) -> PluginUpdate {
        PluginUpdate {
            view_id: ViewId(1),
            delta: Some(DocumentDelta { ops }),
            new_len,
            new_line_count,
            rev,
            undo_group: None,
            edit_type: "insert".to_owned(),
            author: "core".to_owned(),
        }
    }

    #[test]
    fn applies_insert_and_delete() {
        let mut cache = DocumentCache::new(0, "hello");
        cache
            .apply_update(&update(
                1,
                vec![
                    DeltaOp::Insert { offset: 0, text: "> ".to_owned() },
                    DeltaOp::Delete { start: 2, end: 3 },
                ],
                6,
                1,
            ))
            .unwrap();
        assert_eq!(cache.text(), "> ello");
        assert_eq!(cache.rev(), 1);
        assert_eq!(cache.len(), 6);
        assert_eq!(cache.line_count(), 1);
    }

    #[test]
    fn rejects_stale_revision() {
        let mut cache = DocumentCache::new(4, "hello");
        let err = cache.apply_update(&update(4, vec![], 5, 1)).unwrap_err();
        assert_eq!(err, CacheError::RevisionMismatch { expected: 5, found: 4 });
    }

    #[test]
    fn missing_delta_requires_snapshot() {
        let mut cache = DocumentCache::new(0, "hello");
        let mut update = update(1, vec![], 5, 1);
        update.delta = None;
        assert_eq!(cache.apply_update(&update).unwrap_err(), CacheError::NeedsSnapshot);
    }

    #[test]
    fn inconsistent_counters_are_rejected() {
        let mut cache = DocumentCache::new(0, "hello");
        let err = cache
            .apply_update(&update(
                1,
                vec![DeltaOp::Insert { offset: 0, text: "!".to_owned() }],
                999,
                1,
            ))
            .unwrap_err();
        assert_eq!(err, CacheError::InvalidDelta);
        // Failed updates must not mutate the cache.
        assert_eq!(cache.text(), "hello");
        assert_eq!(cache.rev(), 0);
    }

    #[test]
    fn empty_document_has_one_line() {
        let cache = DocumentCache::new(0, "");
        assert_eq!(cache.line_count(), 1);
    }

    #[test]
    fn line_index_tracks_multiline_insert_and_delete() {
        let mut cache = DocumentCache::new(0, "alpha\nbeta\ngamma");
        assert_eq!(cache.line_count(), 3);
        assert_eq!(cache.offset_of_line(1), Some(6));
        assert_eq!(cache.line_text(1), Some("beta"));
        assert_eq!(cache.line_of_offset(7), Some(1));

        cache
            .apply_update(&update(
                1,
                vec![DeltaOp::Insert { offset: 3, text: "X\nYY".to_owned() }],
                20,
                4,
            ))
            .unwrap();
        assert_eq!(cache.text(), "alpX\nYYha\nbeta\ngamma");
        assert_eq!(cache.line_count(), 4);
        assert_eq!(cache.offset_of_line(1), Some(5));
        assert_eq!(cache.offset_of_line(2), Some(10));
        assert_eq!(cache.offset_of_line(3), Some(15));
        assert_eq!(cache.line_text(1), Some("YYha"));
        assert_eq!(cache.line_text(2), Some("beta"));
        assert_eq!(cache.line_of_offset(7), Some(1));

        cache.apply_update(&update(2, vec![DeltaOp::Delete { start: 4, end: 5 }], 19, 3)).unwrap();
        assert_eq!(cache.text(), "alpXYYha\nbeta\ngamma");
        assert_eq!(cache.line_count(), 3);
        assert_eq!(cache.offset_of_line(1), Some(9));
        assert_eq!(cache.line_text(0), Some("alpXYYha"));
        assert_eq!(cache.line_text(1), Some("beta"));
        assert_eq!(cache.line_text(2), Some("gamma"));
    }

    #[test]
    fn failed_update_rolls_back_earlier_ops_and_line_index() {
        let mut cache = DocumentCache::new(0, "hello\nworld");
        let err = cache
            .apply_update(&update(
                1,
                vec![
                    DeltaOp::Insert { offset: 0, text: "!".to_owned() },
                    DeltaOp::Delete { start: 0, end: 999 },
                ],
                12,
                2,
            ))
            .unwrap_err();
        assert_eq!(err, CacheError::InvalidDelta);
        assert_eq!(cache.text(), "hello\nworld");
        assert_eq!(cache.rev(), 0);
        assert_eq!(cache.len(), 11);
        assert_eq!(cache.line_count(), 2);
        assert_eq!(cache.line_text(1), Some("world"));
    }
}
