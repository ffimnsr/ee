use std::ops::ControlFlow;
use std::path::Path;
#[cfg(test)]
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use tree_sitter::{
    Node, ParseOptions, Parser, Point, Query, QueryCursor, QueryPredicateArg, StreamingIterator,
    Tree,
};
use xi_rope::Rope;

use crate::runtime_loader::{
    IndentQueryCapture, RuntimeQueryKind, with_default_runtime_loader_mut,
};
use crate::selection::SelRegion;
use crate::text_store::DocumentMode;
use crate::tree_sitter_support::resolve_ts_language;

pub(crate) const DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndentOutcome {
    Inherit,
    IndentOneLevel,
    DedentOneLevel,
    /// Absolute alignment to a column (from an `@align`/`@anchor` match).
    AlignTo(usize),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SyntaxIndentContext<'a> {
    pub(crate) language_name: &'a str,
    pub(crate) file_path: Option<&'a Path>,
    pub(crate) document_mode: DocumentMode,
}

impl<'a> SyntaxIndentContext<'a> {
    pub(crate) fn new(
        language_name: &'a str,
        file_path: Option<&'a Path>,
        document_mode: DocumentMode,
    ) -> Self {
        Self { language_name, file_path, document_mode }
    }
}

pub(crate) fn syntax_indent_outcome(
    text: &Rope,
    region: &SelRegion,
    context: &SyntaxIndentContext<'_>,
) -> Option<IndentOutcome> {
    if context.language_name.is_empty() || !context.document_mode.feature_gates().whole_doc_ops {
        return None;
    }

    let anchor = region.min().min(text.len());
    let end = region.max().min(text.len());
    if text.line_of_offset(anchor) != text.line_of_offset(end) {
        return None;
    }

    let anchor_line = text.line_of_offset(anchor);
    let line_start = text.offset_of_line(anchor_line);
    let snapshot = text.slice_to_cow(0..text.len());
    syntax_indent_outcome_at(
        context.language_name,
        context.file_path,
        &snapshot,
        anchor,
        anchor_line,
        line_start,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    )
}

#[cfg(test)]
fn syntax_indent_outcome_for_text(
    language_name: &str,
    file_path: Option<&Path>,
    text: &str,
    anchor: usize,
    timeout: Duration,
) -> Option<IndentOutcome> {
    let anchor = anchor.min(text.len());
    let anchor_line = line_of_offset(text, anchor);
    let line_start = line_start_offset(text, anchor_line);
    syntax_indent_outcome_at(
        language_name,
        file_path,
        text,
        anchor,
        anchor_line,
        line_start,
        timeout,
    )
}

fn syntax_indent_outcome_at(
    language_name: &str,
    file_path: Option<&Path>,
    text: &str,
    anchor: usize,
    anchor_line: usize,
    line_start: usize,
    timeout: Duration,
) -> Option<IndentOutcome> {
    let compiled = with_default_runtime_loader_mut(|loader| {
        loader.compile_query_kind_render(language_name, RuntimeQueryKind::Indents).ok()
    })
    .flatten()?;
    let tree = parse_tree_with_timeout(language_name, file_path, text, timeout)?;
    let anchor = anchor.min(text.len());
    let line_start = line_start.min(text.len());
    let line_end = line_end_offset(text, line_start);
    let line_text = &text[line_start..line_end];
    let anchor_in_line = anchor.saturating_sub(line_start).min(line_text.len());
    let indent_end = line_text
        .char_indices()
        .find_map(|(idx, ch)| (!ch.is_whitespace()).then_some(idx))
        .unwrap_or(line_text.len());
    let dedent_allowed = anchor_in_line <= indent_end;

    // Only the anchor line can contribute indent, dedent, anchor, or opaque
    // captures to this outcome. Scoping the query to that line keeps every
    // newline's query walk local even in a large document. The deadline also
    // caps the query pass at the same budget as the parse.
    let line_range_end = line_end.saturating_add(1).min(text.len()).max(line_start);
    let window = IndentQueryWindow {
        line_range: line_start..line_range_end,
        deadline: Instant::now() + timeout,
    };
    let (indent, dedent, align) = query_indent_signals(
        &compiled.query,
        &tree,
        text,
        anchor,
        anchor_line,
        dedent_allowed,
        window,
    )?;

    if indent {
        Some(IndentOutcome::IndentOneLevel)
    } else if dedent {
        Some(IndentOutcome::DedentOneLevel)
    } else if let Some(column) = align {
        Some(IndentOutcome::AlignTo(column))
    } else {
        Some(IndentOutcome::Inherit)
    }
}

// Evaluate the user-defined predicates shared with Helix/nvim indent queries:
// `#one-line?`/`#not-one-line?` and `#same-line?`/`#not-same-line?`. A failed
// predicate rejects the whole match (its indent *and* dedent captures). Unknown
// operators and malformed or absent arguments leave the match intact, matching
// Helix's lenient handling.
fn match_predicates_satisfied(
    query: &Query,
    query_match: &tree_sitter::QueryMatch<'_, '_>,
) -> bool {
    for predicate in query.general_predicates(query_match.pattern_index) {
        // The `#` prefix is consumed by the C parser, so operators arrive as
        // e.g. `not-same-line?`.
        match predicate.operator.as_ref() {
            "one-line?" | "not-one-line?" => {
                let Some(QueryPredicateArg::Capture(capture_id)) = predicate.args.first() else {
                    continue;
                };
                let Some(node) = capture_node_for_id(query_match, *capture_id) else {
                    continue;
                };
                // `#not-one-line?`: reject single-line nodes so single-line
                // yaml sequence items (`- a`) never indent.
                let one_line = node.start_position().row == node.end_position().row;
                if one_line == (predicate.operator.as_ref() == "not-one-line?") {
                    return false;
                }
            }
            "same-line?" | "not-same-line?" => {
                let mut args = predicate.args.iter().filter_map(|arg| match arg {
                    QueryPredicateArg::Capture(id) => Some(*id),
                    QueryPredicateArg::String(_) => None,
                });
                let (Some(first), Some(second)) = (args.next(), args.next()) else {
                    continue;
                };
                let (Some(node1), Some(node2)) = (
                    capture_node_for_id(query_match, first),
                    capture_node_for_id(query_match, second),
                ) else {
                    continue;
                };
                // `#not-same-line?`: reject pairs whose key and value start on
                // the same line so `foo: bar` never indents while `foo:` with a
                // block beneath does.
                let same_line = node1.start_position().row == node2.start_position().row;
                if same_line == (predicate.operator.as_ref() == "not-same-line?") {
                    return false;
                }
            }
            _ => {
                // Unknown user-defined predicate: does not gate the match.
            }
        }
    }
    true
}

fn capture_node_for_id<'tree>(
    query_match: &tree_sitter::QueryMatch<'_, 'tree>,
    capture_id: u32,
) -> Option<Node<'tree>> {
    query_match
        .captures
        .iter()
        .find(|capture| capture.index == capture_id)
        .map(|capture| capture.node)
}

struct IndentQueryWindow {
    line_range: std::ops::Range<usize>,
    deadline: Instant,
}

fn query_indent_signals(
    query: &Query,
    tree: &Tree,
    text: &str,
    anchor: usize,
    anchor_line: usize,
    dedent_allowed: bool,
    window: IndentQueryWindow,
) -> Option<(bool, bool, Option<usize>)> {
    let bytes = text.as_bytes();
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(window.line_range);
    let mut matches = cursor.matches(query, tree.root_node(), bytes);
    let capture_names = query.capture_names();
    let mut indent = false;
    let mut dedent = false;
    let mut align = None;
    // (start_byte, end_byte, start_row, end_row) of every `@opaque` node.
    let mut opaque_ranges: Vec<(usize, usize, usize, usize)> = Vec::new();

    loop {
        if Instant::now() >= window.deadline {
            return None;
        }
        matches.advance();
        let Some(query_match) = matches.get() else {
            break;
        };
        if !match_predicates_satisfied(query, query_match) {
            continue;
        }
        // Resolve the match's `@anchor` first so an `@align` in the same match
        // sees it regardless of capture order.
        let match_anchor = query_match.captures.iter().find_map(|capture| {
            let is_anchor = capture_names
                .get(capture.index as usize)
                .and_then(|name| IndentQueryCapture::from_capture_name(name))
                == Some(IndentQueryCapture::Anchor);
            is_anchor.then_some(capture.node)
        });
        for capture in query_match.captures.iter().copied() {
            let Some(kind) = capture_names
                .get(capture.index as usize)
                .and_then(|name| IndentQueryCapture::from_capture_name(name))
            else {
                continue;
            };

            match kind {
                // `@indent.always` uses the same opening-line gate as `@indent`:
                // the delta model computes one level relative to the caret's
                // line, and a node opens a scope exactly on the line it starts
                // on (see `IndentQueryCapture` docs).
                IndentQueryCapture::Indent | IndentQueryCapture::IndentAlways => {
                    if indent_capture_applies(capture.node, anchor, anchor_line) {
                        indent = true;
                    }
                }
                // `@outdent`/`@outdent.always` are Helix spellings of the same
                // token-style dedent.
                IndentQueryCapture::Dedent
                | IndentQueryCapture::Outdent
                | IndentQueryCapture::OutdentAlways => {
                    if dedent_allowed && dedent_capture_applies(capture.node, anchor, anchor_line) {
                        dedent = true;
                    }
                }
                IndentQueryCapture::Extend
                | IndentQueryCapture::ExtendPreventOnce
                | IndentQueryCapture::Anchor => {
                    // Accepted for Helix query compatibility: `@extend` needs
                    // no repositioning in this caret-gated engine (and
                    // `@extend.prevent-once` stops no propagation of it) while
                    // `@anchor` only feeds `@align` in the same match
                    // (resolved above).
                }
                IndentQueryCapture::Align => {
                    if let Some(anchor_node) = match_anchor {
                        if anchor_node.start_position().row == anchor_line && align.is_none() {
                            align = Some(anchor_node.start_position().column);
                        }
                    }
                }
                IndentQueryCapture::Opaque => {
                    opaque_ranges.push((
                        capture.node.start_byte(),
                        capture.node.end_byte(),
                        capture.node.start_position().row,
                        capture.node.end_position().row,
                    ));
                }
            }
        }
        // No early exit on `indent`: a later match may still carry an `@opaque`
        // range containing the caret, which suppresses every signal below.
    }

    // Lines strictly inside an `@opaque` node are literal content (strings,
    // heredocs, block comments): suppress every signal there.
    if opaque_ranges.iter().any(|&(start_byte, end_byte, start_row, end_row)| {
        start_byte <= anchor
            && anchor < end_byte
            && start_row < anchor_line
            && anchor_line <= end_row
    }) {
        return Some((false, false, None));
    }

    Some((indent, dedent, align))
}

fn indent_capture_applies(node: Node<'_>, anchor: usize, anchor_line: usize) -> bool {
    node.start_position().row == anchor_line
        && anchor <= node.end_byte()
        && node.end_position().row >= anchor_line
}

fn dedent_capture_applies(node: Node<'_>, _anchor: usize, anchor_line: usize) -> bool {
    node.start_position().row == anchor_line && node.end_position().row >= anchor_line
}

fn parse_tree_with_timeout(
    language_name: &str,
    file_path: Option<&Path>,
    text: &str,
    timeout: Duration,
) -> Option<Tree> {
    if timeout.is_zero() {
        return None;
    }

    let language = resolve_ts_language(Some(language_name), file_path)?;
    let started = Instant::now();
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;

    let mut progress = |_: &tree_sitter::ParseState| {
        if started.elapsed() > timeout { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    };
    let bytes = text.as_bytes();
    let mut read = |offset: usize, _: Point| bytes.get(offset..).unwrap_or_default();
    let options = ParseOptions { progress_callback: Some(&mut progress) };
    let tree = parser.parse_with_options(&mut read, None, Some(options))?;
    (started.elapsed() <= timeout).then_some(tree)
}

#[cfg(test)]
fn line_of_offset(text: &str, offset: usize) -> usize {
    text.as_bytes()[..offset.min(text.len())].iter().filter(|&&byte| byte == b'\n').count()
}

#[cfg(test)]
fn line_start_offset(text: &str, target_line: usize) -> usize {
    if target_line == 0 {
        return 0;
    }

    let mut line = 0usize;
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            line += 1;
            if line == target_line {
                return idx + 1;
            }
        }
    }
    text.len()
}

fn line_end_offset(text: &str, line_start: usize) -> usize {
    text[line_start.min(text.len())..]
        .find('\n')
        .map(|offset| line_start + offset)
        .unwrap_or(text.len())
}

#[cfg(test)]
#[path = "indent_tests.rs"]
mod tests;
