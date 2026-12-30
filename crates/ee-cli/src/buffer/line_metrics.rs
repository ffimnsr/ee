//! Per-buffer cached display-column metrics for long lines.
//!
//! Short lines (< 4 KiB) scan directly in sub-microsecond time. Long lines
//! (e.g. 100 KB–1 MB+ single-line data files or VLF rows) cache either an O(1)
//! plain-ASCII flag or sparse `(byte_offset, display_col)` checkpoints every
//! 4 KiB so scrolling, cursor positioning, and viewport slicing stay O(1) per
//! frame instead of O(line_len).

use std::cell::RefCell;
use std::collections::HashMap;

use unicode_width::UnicodeWidthChar;

use crate::text::{
    byte_col_to_display_col, display_col_to_byte, display_col_window, previous_char_boundary,
};

/// Minimum line byte length before caching display-column metrics.
const LONG_LINE_METRIC_THRESHOLD: usize = 4096;

/// Byte spacing between checkpoints on long lines that contain tabs or UTF-8.
const CHECKPOINT_BYTES: usize = 4096;

/// Bound the number of cached long lines per buffer so files with thousands of
/// long lines cannot grow cache memory without limit.
const MAX_CACHED_LINES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineFingerprint {
    ptr: usize,
    len: usize,
    sample: [u8; 24],
}

impl LineFingerprint {
    fn of(line: &str) -> Self {
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut sample = [0u8; 24];
        if len >= 8 {
            sample[0..8].copy_from_slice(&bytes[0..8]);
            let mid = len / 2;
            let mid_start = mid.saturating_sub(4).min(len - 8);
            sample[8..16].copy_from_slice(&bytes[mid_start..mid_start + 8]);
            sample[16..24].copy_from_slice(&bytes[len - 8..len]);
        } else {
            sample[..len].copy_from_slice(bytes);
        }
        Self { ptr: bytes.as_ptr() as usize, len, sample }
    }
}

#[derive(Clone, Debug)]
enum LineDisplayKind {
    /// Pure ASCII with no `\t`: byte offset equals display column everywhere,
    /// independent of `tab_width`.
    PlainAscii,
    /// Contains tabs or non-ASCII characters: sparse `(byte_offset, display_col)`
    /// checkpoints built for `tab_width`.
    Checkpoints { tab_width: usize, points: Vec<(usize, usize)> },
}

#[derive(Clone, Debug)]
struct LineDisplayEntry {
    fingerprint: LineFingerprint,
    kind: LineDisplayKind,
}

impl LineDisplayEntry {
    fn build(line: &str, tab_width: usize) -> Self {
        let tab_width = tab_width.max(1);
        let fingerprint = LineFingerprint::of(line);
        let bytes = line.as_bytes();
        if bytes.is_ascii() && !bytes.contains(&b'\t') {
            return Self { fingerprint, kind: LineDisplayKind::PlainAscii };
        }

        let mut points = Vec::with_capacity((bytes.len() / CHECKPOINT_BYTES) + 2);
        points.push((0, 0));
        let mut col = 0usize;
        let mut next_checkpoint = CHECKPOINT_BYTES;
        for (byte_idx, ch) in line.char_indices() {
            if byte_idx >= next_checkpoint {
                points.push((byte_idx, col));
                next_checkpoint = byte_idx.saturating_add(CHECKPOINT_BYTES);
            }
            if ch == '\t' {
                col += tab_width - (col % tab_width);
            } else {
                col += UnicodeWidthChar::width(ch).unwrap_or(0);
            }
        }
        points.push((bytes.len(), col));

        Self { fingerprint, kind: LineDisplayKind::Checkpoints { tab_width, points } }
    }

    fn matches(&self, fingerprint: LineFingerprint, tab_width: usize) -> bool {
        if self.fingerprint != fingerprint {
            return false;
        }
        match &self.kind {
            LineDisplayKind::PlainAscii => true,
            LineDisplayKind::Checkpoints { tab_width: cached_tab, .. } => {
                *cached_tab == tab_width.max(1)
            }
        }
    }

    fn byte_col_to_display_col(&self, line: &str, byte_col: usize, tab_width: usize) -> usize {
        let safe = previous_char_boundary(line, byte_col.min(line.len()));
        match &self.kind {
            LineDisplayKind::PlainAscii => safe,
            LineDisplayKind::Checkpoints { points, .. } => {
                let tab_width = tab_width.max(1);
                let idx = points.partition_point(|&(b, _)| b <= safe).saturating_sub(1);
                let (mut cur_byte, mut col) = points[idx];
                if cur_byte == safe {
                    return col;
                }
                for ch in line[cur_byte..safe].chars() {
                    if ch == '\t' {
                        col += tab_width - (col % tab_width);
                    } else {
                        col += UnicodeWidthChar::width(ch).unwrap_or(0);
                    }
                    cur_byte += ch.len_utf8();
                }
                debug_assert_eq!(cur_byte, safe);
                col
            }
        }
    }

    fn display_col_to_byte(&self, line: &str, display_col: usize, tab_width: usize) -> usize {
        match &self.kind {
            LineDisplayKind::PlainAscii => display_col.min(line.len()),
            LineDisplayKind::Checkpoints { points, .. } => {
                let tab_width = tab_width.max(1);
                let idx = points.partition_point(|&(_, c)| c <= display_col).saturating_sub(1);
                let (base_byte, mut col) = points[idx];
                for (rel_byte, ch) in line[base_byte..].char_indices() {
                    if col >= display_col {
                        return base_byte + rel_byte;
                    }
                    if ch == '\t' {
                        col += tab_width - (col % tab_width);
                    } else {
                        col += UnicodeWidthChar::width(ch).unwrap_or(0);
                    }
                }
                line.len()
            }
        }
    }

    fn display_col_window(
        &self,
        line: &str,
        left_col: usize,
        width: usize,
        tab_width: usize,
    ) -> (usize, usize, usize) {
        match &self.kind {
            LineDisplayKind::PlainAscii => {
                let byte_start = left_col.min(line.len());
                let byte_end = left_col.saturating_add(width).min(line.len());
                (byte_start, byte_start, byte_end)
            }
            LineDisplayKind::Checkpoints { points, .. } => {
                let tab_width = tab_width.max(1);
                let idx = points.partition_point(|&(_, c)| c <= left_col).saturating_sub(1);
                let (base_byte, mut col) = points[idx];
                let end_col = left_col.saturating_add(width);

                let mut byte_start = line.len();
                let mut start_col = col;
                let mut found_start = false;

                for (rel_byte, ch) in line[base_byte..].char_indices() {
                    let abs_byte = base_byte + rel_byte;
                    if !found_start && col >= left_col {
                        byte_start = abs_byte;
                        start_col = col;
                        found_start = true;
                    }
                    if found_start && col >= end_col {
                        return (byte_start, start_col, abs_byte);
                    }
                    if ch == '\t' {
                        col += tab_width - (col % tab_width);
                    } else {
                        col += UnicodeWidthChar::width(ch).unwrap_or(0);
                    }
                }
                if !found_start {
                    byte_start = line.len();
                    start_col = col;
                }
                (byte_start, start_col, line.len())
            }
        }
    }
}

/// Pure derived cache of display-column metrics for long lines in one buffer.
#[derive(Debug, Default)]
pub(crate) struct LongLineMetricCache {
    entries: RefCell<HashMap<usize, LineDisplayEntry>>,
}

impl LongLineMetricCache {
    pub(crate) fn clear(&self) {
        self.entries.borrow_mut().clear();
    }

    pub(crate) fn byte_col_to_display_col(
        &self,
        line_idx: usize,
        line: &str,
        byte_col: usize,
        tab_width: usize,
    ) -> usize {
        if line.len() < LONG_LINE_METRIC_THRESHOLD {
            return byte_col_to_display_col(line, byte_col, tab_width);
        }
        self.with_entry(line_idx, line, tab_width, |entry| {
            entry.byte_col_to_display_col(line, byte_col, tab_width)
        })
    }

    pub(crate) fn display_col_to_byte(
        &self,
        line_idx: usize,
        line: &str,
        display_col: usize,
        tab_width: usize,
    ) -> usize {
        if line.len() < LONG_LINE_METRIC_THRESHOLD {
            return display_col_to_byte(line, display_col, tab_width);
        }
        self.with_entry(line_idx, line, tab_width, |entry| {
            entry.display_col_to_byte(line, display_col, tab_width)
        })
    }

    pub(crate) fn display_col_window(
        &self,
        line_idx: usize,
        line: &str,
        left_col: usize,
        width: usize,
        tab_width: usize,
    ) -> (usize, usize, usize) {
        if line.len() < LONG_LINE_METRIC_THRESHOLD {
            return display_col_window(line, left_col, width, tab_width);
        }
        self.with_entry(line_idx, line, tab_width, |entry| {
            entry.display_col_window(line, left_col, width, tab_width)
        })
    }

    fn with_entry<R>(
        &self,
        line_idx: usize,
        line: &str,
        tab_width: usize,
        f: impl FnOnce(&LineDisplayEntry) -> R,
    ) -> R {
        let fingerprint = LineFingerprint::of(line);
        let tab_width = tab_width.max(1);
        {
            let entries = self.entries.borrow();
            if let Some(entry) = entries.get(&line_idx)
                && entry.matches(fingerprint, tab_width)
            {
                return f(entry);
            }
        }
        let entry = LineDisplayEntry::build(line, tab_width);
        let result = f(&entry);
        let mut entries = self.entries.borrow_mut();
        if entries.len() >= MAX_CACHED_LINES && !entries.contains_key(&line_idx) {
            entries.clear();
        }
        entries.insert(line_idx, entry);
        result
    }
}
