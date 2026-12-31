//! Applying an `update` payload onto the frontend line cache.
//!
//! Two frontends keep the same line-cache state in step with the core's `update`
//! stream: `BufState` for an open buffer and `Backend`, which mirrors the active
//! view. The op walk and the VLF window replacement therefore live here once, as
//! functions that compute a result without touching the caller's state, so both
//! callers commit the same way and neither can diverge from the other.
//!
//! Rejection contract: a malformed payload must leave the caller's cache exactly
//! as it was. Both callers take their caches before applying, and returning early
//! with them emptied would strand the buffer — the next payload's `copy`/`skip`
//! ops would fail against an empty cache, no range would read as invalid, and the
//! app would never re-request the rows. The VLF helper therefore restores the
//! cache itself, and the rope walk is pure.
//!
//! Scope names are resolved once per payload into shared `Arc<str>`s, so spans of
//! one scope cost one allocation rather than one per span.

use std::io;

use crate::backend::update::{
    decode_spans, row_text, scope_table, take_op_rows, validate_blob_ops,
};
use crate::backend::{
    CoreSyntaxSpan, CoreUpdateKind, CoreUpdateOp, LineSlot, checked_advance, normalize_line_text,
};

use super::{line_text_for_slot, vlf_window_from_ops};

/// Outcome of applying a rope `update` payload onto `(line_cache, lines)`.
pub(crate) struct RopeUpdateOutcome {
    /// `true` when any line text or line count changed (invalidating per-line
    /// display-column metric caches).
    pub(crate) text_changed: bool,
    /// First authoritative `(line_index, cursor_col)` reported by an `insert`
    /// or `update` op in this payload, avoiding a full-buffer cursor scan.
    pub(crate) first_cursor: Option<(usize, usize)>,
}

enum ValidatedUpdateRow {
    PatchKnown {
        text: Option<String>,
        cursors: Vec<usize>,
        spans: Option<Vec<CoreSyntaxSpan>>,
        logical_line: Option<usize>,
    },
    ReplaceInvalid(LineSlot),
}

enum ValidatedOp {
    Copy { src: usize, n: usize },
    Invalidate { n: usize },
    Insert { dst: usize, slots: Vec<LineSlot> },
    Update { src: usize, rows: Vec<ValidatedUpdateRow> },
}

fn is_single_empty_line(line_cache: &[LineSlot]) -> bool {
    matches!(line_cache, [LineSlot::Known(line)] if line.text.is_empty())
}

fn apply_validated_update_row(
    slot: &mut LineSlot,
    line_text: Option<&mut String>,
    row: ValidatedUpdateRow,
) {
    match row {
        ValidatedUpdateRow::PatchKnown { text, cursors, spans, logical_line } => {
            let LineSlot::Known(cached) = slot else {
                unreachable!("validated against known slot");
            };
            if let Some(new_text) = text {
                if let Some(mirror) = line_text {
                    mirror.clone_from(&new_text);
                }
                cached.text = new_text;
            }
            cached.cursors = cursors;
            if let Some(spans) = spans {
                cached.syntax_spans = spans;
            }
            if logical_line.is_some() {
                cached.logical_line = logical_line;
            }
        }
        ValidatedUpdateRow::ReplaceInvalid(new_slot) => {
            if let Some(mirror) = line_text {
                *mirror = line_text_for_slot(&new_slot);
            }
            *slot = new_slot;
        }
    }
}

/// Validates and applies a rope `update` payload onto `line_cache` and `lines`
/// without cloning untouched rows.
///
/// All ops, blob frames, UTF-8 rows, and span scope ids are validated before
/// mutating either vector so a malformed payload leaves both untouched.
/// Same-length edits (`Copy` + `Update`/`Skip+Insert` + `Copy`) patch slots in
/// place with zero vector reallocations; line insertions/deletions move
/// untouched `LineSlot`s and `String`s out of the previous vectors instead of
/// cloning them.
pub(crate) fn apply_rope_update(
    line_cache: &mut Vec<LineSlot>,
    lines: &mut Vec<String>,
    ops: Vec<CoreUpdateOp>,
    scopes: &[String],
    blob: Option<&[u8]>,
) -> io::Result<RopeUpdateOutcome> {
    let mut frame_rows = validate_blob_ops(&ops, blob)?;
    let scopes = scope_table(scopes);

    let prev_len = line_cache.len();
    let mut validated = Vec::with_capacity(ops.len());
    let mut src = 0usize;
    let mut dst = 0usize;
    let mut in_place = true;
    let mut text_changed = false;
    let mut first_cursor: Option<(usize, usize)> = None;

    for op in ops {
        let mut op_rows = take_op_rows(&mut frame_rows, &op).into_iter();
        match op.op {
            CoreUpdateKind::Copy => {
                let end = checked_advance(src, op.n, prev_len, "copy")?;
                if src != dst {
                    in_place = false;
                }
                validated.push(ValidatedOp::Copy { src, n: op.n });
                src = end;
                dst += op.n;
            }
            CoreUpdateKind::Skip => {
                src = checked_advance(src, op.n, prev_len, "skip")?;
                text_changed = true;
            }
            CoreUpdateKind::Invalidate => {
                in_place = false;
                text_changed = true;
                validated.push(ValidatedOp::Invalidate { n: op.n });
                dst += op.n;
            }
            CoreUpdateKind::Insert => {
                if op.lines.len() != op.n {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "insert op length mismatch: expected {}, got {}",
                            op.n,
                            op.lines.len()
                        ),
                    ));
                }
                let mut slots = Vec::with_capacity(op.n);
                for (offset, line) in op.lines.into_iter().enumerate() {
                    let bytes = op_rows.next().flatten();
                    let slot = LineSlot::from_core_line(line, &scopes, bytes)?;
                    if first_cursor.is_none()
                        && let LineSlot::Known(cached) = &slot
                        && let Some(&col) = cached.cursors.first()
                    {
                        first_cursor = Some((dst + offset, col));
                    }
                    slots.push(slot);
                }
                text_changed = true;
                validated.push(ValidatedOp::Insert { dst, slots });
                dst += op.n;
            }
            CoreUpdateKind::Update => {
                if op.lines.len() != op.n {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "update op length mismatch: expected {}, got {}",
                            op.n,
                            op.lines.len()
                        ),
                    ));
                }
                let end = checked_advance(src, op.n, prev_len, "update")?;
                if src != dst {
                    in_place = false;
                }
                let mut rows = Vec::with_capacity(op.n);
                for (offset, line) in op.lines.into_iter().enumerate() {
                    let bytes = op_rows.next().flatten();
                    let row = match &line_cache[src + offset] {
                        LineSlot::Known(cached) => {
                            let crate::backend::update::CoreLine {
                                text,
                                cursor,
                                spans,
                                logical_line,
                            } = line;
                            let raw_text = row_text(text, bytes, "update")?;
                            let normalized = raw_text.map(|t| normalize_line_text(Some(t)));
                            let line_len =
                                normalized.as_deref().map_or(cached.text.len(), str::len);
                            let decoded_spans = match spans {
                                Some(flat) => Some(decode_spans(&flat, &scopes, line_len)?),
                                None => None,
                            };
                            if normalized.is_some() {
                                text_changed = true;
                            }
                            if first_cursor.is_none()
                                && let Some(&col) = cursor.first()
                            {
                                first_cursor = Some((dst + offset, col));
                            }
                            ValidatedUpdateRow::PatchKnown {
                                text: normalized,
                                cursors: cursor,
                                spans: decoded_spans,
                                logical_line,
                            }
                        }
                        LineSlot::Invalid => {
                            let slot = LineSlot::Invalid.merge(line, &scopes, bytes)?;
                            text_changed = true;
                            if first_cursor.is_none()
                                && let LineSlot::Known(cached) = &slot
                                && let Some(&col) = cached.cursors.first()
                            {
                                first_cursor = Some((dst + offset, col));
                            }
                            ValidatedUpdateRow::ReplaceInvalid(slot)
                        }
                    };
                    rows.push(row);
                }
                validated.push(ValidatedOp::Update { src, rows });
                src = end;
                dst += op.n;
            }
        }
    }

    in_place = in_place && dst == prev_len;

    if in_place {
        let lines_aligned = lines.len() == line_cache.len();
        for op in validated {
            match op {
                ValidatedOp::Copy { src, n } => {
                    for slot in &mut line_cache[src..src + n] {
                        if let LineSlot::Known(cached) = slot
                            && !cached.cursors.is_empty()
                        {
                            cached.cursors.clear();
                        }
                    }
                }
                ValidatedOp::Insert { dst, slots } => {
                    for (offset, slot) in slots.into_iter().enumerate() {
                        if lines_aligned {
                            lines[dst + offset] = line_text_for_slot(&slot);
                        }
                        line_cache[dst + offset] = slot;
                    }
                }
                ValidatedOp::Update { src, rows } => {
                    for (offset, row) in rows.into_iter().enumerate() {
                        let mirror =
                            if lines_aligned { Some(&mut lines[src + offset]) } else { None };
                        apply_validated_update_row(&mut line_cache[src + offset], mirror, row);
                    }
                }
                ValidatedOp::Invalidate { .. } => unreachable!("invalidate disables in_place"),
            }
        }
        if is_single_empty_line(line_cache) {
            lines.clear();
        } else if !lines_aligned {
            *lines = line_texts_for_cache(line_cache);
        }
        return Ok(RopeUpdateOutcome { text_changed, first_cursor });
    }

    let mut old_cache = std::mem::take(line_cache);
    let mut old_lines = std::mem::take(lines);
    let old_lines_aligned = old_lines.len() == old_cache.len();
    let mut next_cache = Vec::with_capacity(dst);
    let mut next_lines = Vec::with_capacity(dst);

    for op in validated {
        match op {
            ValidatedOp::Copy { src, n } => {
                for i in src..src + n {
                    let mut slot = std::mem::replace(&mut old_cache[i], LineSlot::Invalid);
                    if let LineSlot::Known(cached) = &mut slot
                        && !cached.cursors.is_empty()
                    {
                        cached.cursors.clear();
                    }
                    let text = if old_lines_aligned {
                        std::mem::take(&mut old_lines[i])
                    } else {
                        line_text_for_slot(&slot)
                    };
                    next_cache.push(slot);
                    next_lines.push(text);
                }
            }
            ValidatedOp::Invalidate { n } => {
                next_cache.extend(std::iter::repeat_n(LineSlot::Invalid, n));
                next_lines.extend(std::iter::repeat_with(String::new).take(n));
            }
            ValidatedOp::Insert { slots, .. } => {
                for slot in slots {
                    next_lines.push(line_text_for_slot(&slot));
                    next_cache.push(slot);
                }
            }
            ValidatedOp::Update { src, rows } => {
                for (offset, row) in rows.into_iter().enumerate() {
                    let i = src + offset;
                    let mut slot = std::mem::replace(&mut old_cache[i], LineSlot::Invalid);
                    let mut text = if old_lines_aligned {
                        std::mem::take(&mut old_lines[i])
                    } else {
                        line_text_for_slot(&slot)
                    };
                    apply_validated_update_row(&mut slot, Some(&mut text), row);
                    next_cache.push(slot);
                    next_lines.push(text);
                }
            }
        }
    }

    if is_single_empty_line(&next_cache) {
        next_lines.clear();
    }
    *line_cache = next_cache;
    *lines = next_lines;
    Ok(RopeUpdateOutcome { text_changed, first_cursor })
}

/// Flattens a line cache into the per-index text vector the frontend renders from.
///
/// A cache holding a single empty line yields no texts at all: that is the
/// "empty document" shape the renderer and the scroll math already treat as
/// zero-height, and materializing one empty string there shifted every row.
pub(crate) fn line_texts_for_cache(line_cache: &[LineSlot]) -> Vec<String> {
    if is_single_empty_line(line_cache) {
        return Vec::new();
    }
    line_cache.iter().map(line_text_for_slot).collect()
}

/// Replaces the bounded VLF window from one payload's insert segments.
///
/// Returns the applied window bounds, or `None` when the payload carried no
/// insert rows (copy/skip-only updates keep the window and only refresh cursors
/// and annotations). On rejection the caller's cache is restored, so a malformed
/// payload cannot strand the window.
pub(crate) fn replace_vlf_window(
    line_cache: &mut Vec<LineSlot>,
    lines: &mut Vec<String>,
    ops: Vec<CoreUpdateOp>,
    window_start: usize,
    scopes: &[String],
    blob: Option<&[u8]>,
) -> io::Result<Option<(usize, usize)>> {
    validate_blob_ops(&ops, blob)?;
    let old_cache = std::mem::take(line_cache);
    match vlf_window_from_ops(ops, &old_cache, window_start, scopes, blob) {
        Ok(Some((start, end, cache))) => {
            // VLF buffers read from `line_cache` directly; keep `lines` empty
            // instead of cloning every visible row (including multi-MB lines).
            lines.clear();
            *line_cache = cache;
            Ok(Some((start, end)))
        }
        Ok(None) => {
            *line_cache = old_cache;
            Ok(None)
        }
        Err(err) => {
            *line_cache = old_cache;
            Err(err)
        }
    }
}
