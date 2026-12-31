//! Single-row buffer span pipeline extracted from `panels::render_buffer`.
use super::*;

pub(super) struct RowRenderContext<'a> {
    pub(super) app: &'a App,
    pub(super) buf: &'a BufState,
    pub(super) left: usize,
    pub(super) viewport_width: usize,
    pub(super) cursor_line: usize,
    pub(super) cursor_line_bg: Color,
    pub(super) buf_bg: Color,
    pub(super) tab_width: usize,
    pub(super) visual_sel: Option<(usize, usize, usize, usize)>,
    pub(super) search_regex: Option<regex::Regex>,
    pub(super) guides: Option<indent_guides::GuidePlan>,
}

struct RowSlice<'a> {
    log_idx: usize,
    line: &'a str,
    byte_start: usize,
    start_col: usize,
    byte_end: usize,
    is_fold_header: bool,
    is_cursor: bool,
    bg: Color,
}

pub(super) fn render_buffer_row(ctx: &RowRenderContext<'_>, log_idx: usize) -> Line<'static> {
    let is_cursor = log_idx == ctx.cursor_line;
    let bg = if is_cursor && ctx.app.config.cursor_line { ctx.cursor_line_bg } else { ctx.buf_bg };

    // Unloaded VLF rows render blank while the window fills so the editor
    // never flashes distracting placeholder text during scroll.
    let line_opt = ctx.buf.get_line(log_idx);
    if ctx.buf.is_vlf && line_opt.is_none() {
        return render_blank_row(is_cursor, ctx.app.config.cursor_line, ctx.viewport_width, bg);
    }

    let line = line_opt.unwrap_or("");
    let is_fold_header = ctx.app.folds.fold_at(ctx.buf.id, log_idx).is_some();
    let guide_mask = ctx.guides.as_ref().map_or(0, |plan| plan.mask(log_idx));
    let (byte_start, start_col, byte_end) = ctx.buf.display_col_window(
        log_idx,
        ctx.left,
        ctx.viewport_width.saturating_add(1),
        ctx.tab_width,
    );
    let slice =
        RowSlice { log_idx, line, byte_start, start_col, byte_end, is_fold_header, is_cursor, bg };

    let mut spans = build_base_row_spans(ctx, &slice);
    let continues_right = apply_row_whitespace(ctx, &slice, &mut spans);

    if !is_fold_header {
        spans = apply_core_annotations_for_buf(
            spans,
            ctx.buf,
            &LineAnnotationWindow {
                line,
                log_idx,
                byte_start,
                byte_end,
                left: ctx.left,
                tab_width: ctx.tab_width,
            },
        );
        if ctx.buf.is_vlf {
            spans = apply_vlf_search_ranges(
                spans,
                log_idx,
                &ctx.buf.vlf_search_ranges,
                ctx.left,
                ctx.tab_width,
            );
        }
        if let (Some(re), Some(pattern)) =
            (ctx.search_regex.as_ref(), ctx.app.search_pattern.as_deref())
            && !ctx.buf.is_vlf
        {
            spans = apply_search_highlights_regex(
                spans,
                ctx.buf,
                log_idx,
                &SearchHighlightParams {
                    line,
                    re,
                    pattern_len: pattern.len(),
                    byte_start,
                    byte_end,
                    left: ctx.left,
                    tab_width: ctx.tab_width,
                },
            );
        }
    }

    spans = sanitize_control_chars(spans);

    if let Some(cc) = ctx.app.config.color_column
        && cc >= ctx.left
    {
        spans = apply_color_column(spans, cc - ctx.left);
    }

    if let Some(sel) = ctx.visual_sel {
        spans = apply_row_visual_selection(ctx, spans, log_idx, sel);
    }

    if let Some(swift_motion) = ctx.app.swift_motion.as_ref() {
        let line_targets = swift_motion
            .targets
            .iter()
            .filter(|target| target.line == log_idx)
            .cloned()
            .collect::<Vec<_>>();
        if !line_targets.is_empty() {
            spans = apply_swift_motion_targets(spans, &line_targets, ctx.left, ctx.tab_width);
        }
    }

    if guide_mask != 0 && !is_fold_header {
        spans = indent_guides::overlay(
            spans,
            guide_mask,
            ctx.app.config.tab_width,
            ctx.left,
            ctx.app.config.show_visible_whitespace,
        );
    }

    if ctx.app.config.show_visible_whitespace && !ctx.app.config.wrap_lines && !is_fold_header {
        let continues_left = ctx.left > 0;
        if continues_left || continues_right {
            spans = apply_edge_markers(spans, ctx.viewport_width, continues_left, continues_right);
        }
    }

    spans = pad_spans_to_width(spans, ctx.viewport_width, Style::default().bg(bg));

    let mut row = Line::from(spans);
    if is_cursor && ctx.app.config.cursor_line {
        row = row.style(Style::default().bg(bg));
    }
    row
}

fn render_blank_row(
    is_cursor: bool,
    cursor_line_enabled: bool,
    viewport_width: usize,
    bg: Color,
) -> Line<'static> {
    let spans = if is_cursor && cursor_line_enabled {
        pad_spans_to_width(Vec::new(), viewport_width, Style::default().bg(bg))
    } else {
        Vec::new()
    };
    let mut row = Line::from(spans);
    if is_cursor && cursor_line_enabled {
        row = row.style(Style::default().bg(bg));
    }
    row
}

fn build_base_row_spans(ctx: &RowRenderContext<'_>, slice: &RowSlice<'_>) -> Vec<Span<'static>> {
    if slice.is_fold_header {
        let preview: String = slice.line.chars().take(40).collect();
        return vec![Span::styled(
            format!("{preview}  ··· (folded)"),
            Style::default().fg(theme::FG_FOLD).bg(slice.bg).add_modifier(Modifier::ITALIC),
        )];
    }

    let backend_syntax = match ctx.buf.line_slot(slice.log_idx) {
        Some(LineSlot::Known(cached_line)) if !cached_line.syntax_spans.is_empty() => {
            Some(cached_line.syntax_spans.as_slice())
        }
        _ => None,
    };

    if let Some(syntax_spans) = backend_syntax {
        let mut rendered = crate::highlight::Highlighter::scope_spans_in_range(
            slice.line,
            syntax_spans,
            slice.byte_start,
            slice.byte_end,
        );
        if slice.is_cursor && ctx.app.config.cursor_line {
            for span in &mut rendered {
                span.style = span.style.bg(slice.bg);
            }
        }
        rendered
    } else {
        vec![Span::styled(
            slice.line[slice.byte_start..slice.byte_end].to_owned(),
            Style::default().bg(slice.bg),
        )]
    }
}

fn apply_row_whitespace(
    ctx: &RowRenderContext<'_>,
    slice: &RowSlice<'_>,
    spans: &mut Vec<Span<'static>>,
) -> bool {
    let taken = std::mem::take(spans);
    if ctx.app.config.show_visible_whitespace && !slice.is_fold_header {
        let lead_end_byte = slice.line.len() - slice.line.trim_start_matches([' ', '\t']).len();
        let lead_end_col = if lead_end_byte <= slice.byte_start {
            0
        } else {
            ctx.buf.byte_col_to_display_col(slice.log_idx, lead_end_byte, ctx.tab_width)
        };
        let trail_start_byte = slice.line.trim_end_matches([' ', '\t']).len();
        let trail_start_col = (trail_start_byte > 0
            && trail_start_byte < slice.line.len()
            && trail_start_byte < slice.byte_end)
            .then(|| {
                ctx.buf.byte_col_to_display_col(slice.log_idx, trail_start_byte, ctx.tab_width)
            });
        let (continues_right, eol) = if slice.byte_end < slice.line.len() {
            (true, false)
        } else {
            let end_col =
                ctx.buf.byte_col_to_display_col(slice.log_idx, slice.line.len(), ctx.tab_width);
            (
                end_col > ctx.left + ctx.viewport_width,
                ctx.left <= end_col && end_col < ctx.left + ctx.viewport_width,
            )
        };
        *spans = apply_visible_whitespace(
            taken,
            ctx.tab_width,
            WhitespaceLayout { start_col: slice.start_col, lead_end_col, trail_start_col, eol },
        );
        continues_right
    } else {
        *spans = expand_tabs_in_spans(taken, ctx.tab_width, slice.start_col);
        false
    }
}

fn apply_row_visual_selection(
    ctx: &RowRenderContext<'_>,
    spans: Vec<Span<'static>>,
    log_idx: usize,
    (al, ac, cl, cc): (usize, usize, usize, usize),
) -> Vec<Span<'static>> {
    let (sel_top_line, sel_top_col) =
        if al < cl || (al == cl && ac <= cc) { (al, ac) } else { (cl, cc) };
    let (sel_bot_line, sel_bot_col) =
        if al < cl || (al == cl && ac <= cc) { (cl, cc) } else { (al, ac) };

    if log_idx < sel_top_line || log_idx > sel_bot_line {
        return spans;
    }

    let (col_start, col_end) = match ctx.app.mode {
        crate::app::Mode::VisualLine => (None, None),
        crate::app::Mode::VisualBlock => {
            let d1 = ctx.buf.byte_col_to_display_col(al, ac, ctx.tab_width);
            let d2 = ctx.buf.byte_col_to_display_col(cl, cc, ctx.tab_width);
            (Some(d1.min(d2)), Some(d1.max(d2)))
        }
        _ => {
            let cs = if log_idx == sel_top_line {
                Some(ctx.buf.byte_col_to_display_col(log_idx, sel_top_col, ctx.tab_width))
            } else {
                Some(0)
            };
            let ce = if log_idx == sel_bot_line {
                Some(ctx.buf.byte_col_to_display_col(log_idx, sel_bot_col, ctx.tab_width))
            } else {
                None
            };
            (cs, ce)
        }
    };
    apply_visual_highlight(spans, col_start, col_end, ctx.left, ctx.tab_width)
}
