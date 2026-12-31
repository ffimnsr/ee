//! UI: panels rendering.
use super::*;

pub(super) fn render_tab_bar(frame: &mut ratatui::Frame<'_>, area: Rect, app: &App) {
    let focused_idx = app.tabs.focused_idx();
    let spans: Vec<Span> = app
        .tabs
        .iter()
        .flat_map(|(i, tab)| {
            // Derive a display name from the focused window's buffer title.
            let buf_id = tab.windows.focused_window().buffer_id;
            let base_label = app
                .backend
                .all_bufs()
                .iter()
                .find(|b| b.id == buf_id)
                .map(|b| b.title())
                .unwrap_or_else(|| format!("[{}]", i + 1));
            let label = match tab.kind {
                crate::window::TabKind::Editor => base_label,
                crate::window::TabKind::Diff => format!("DIFF {base_label}"),
                crate::window::TabKind::Merge => format!("MERGE {base_label}"),
            };
            let style = if i == focused_idx {
                Style::default().fg(theme::BG_APP).bg(theme::FG_KEY).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::FG_TAB_INACTIVE).bg(theme::BG_CHROME)
            };
            [Span::styled(format!(" {} ", label), style), Span::raw(" ")]
        })
        .collect();

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::BG_APP)),
        area,
    );
}

fn nearest_logical_line(buf: &BufState, row: usize, wrap_lines: bool) -> Option<usize> {
    if let Some(logical) = buf.row_logical_line(row) {
        return Some(logical);
    }
    if !wrap_lines || row == 0 {
        return None;
    }
    let floor = if buf.is_vlf { buf.vlf_cache_start_line } else { row.saturating_sub(1024) };
    if row <= floor {
        return None;
    }
    (floor..row).rev().find_map(|idx| buf.row_logical_line(idx))
}

pub(super) fn render_gutter(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    buf: &BufState,
    vp: Viewport,
    app: &App,
) {
    let height = area.height as usize;
    let line_count = buf.line_count().max(1);
    let cursor_line = buf.cursor_line;
    let top = vp.top_line;
    let sign_col = app.config.sign_column;
    let num_digits = line_count.to_string().len().max(3);
    let cursor_line_bg = theme::BG_CURSOR_LINE;
    let vis_sel_bg = theme::BG_SELECTION;

    // Pre-compute visual selection line range for gutter highlight.
    let visual_line_range: Option<(usize, usize)> = if app.mode.is_visual() {
        let (al, _) = app.visual_anchor.unwrap_or((cursor_line, buf.cursor_col));
        let cl = cursor_line;
        let lo = al.min(cl);
        let hi = al.max(cl);
        Some((lo, hi))
    } else {
        None
    };

    let mut lines: Vec<Line> = Vec::with_capacity(height);
    let mut li = top;
    // Byte offset of `li` in the mirrored text, advanced as the loop walks
    // rows. Only needed when the sign column is enabled and diagnostics exist.
    let mut line_byte_start = if !sign_col || buf.is_vlf || buf.diagnostics.is_empty() {
        None
    } else {
        Some(buf.lines.iter().take(top).map(|line| line.len() + 1).sum::<usize>())
    };
    let tilde_style = Style::default().fg(theme::FG_TILDE).bg(theme::BG_CHROME);
    // Walk rows top-to-bottom carrying the last reported logical line forward.
    // The backend reports `ln` only on the first visual row of a logical line,
    // so a row without one after a known line is a wrapped continuation and
    // gets a blank gutter (like vim).
    let mut carried_logical: Option<usize> = nearest_logical_line(buf, top, app.config.wrap_lines);
    // Relative numbering measures logical-line distance: resolve the cursor's
    // logical line once only when relative numbering is active.
    let cursor_logical = match app.config.number_style {
        NumberStyle::Relative | NumberStyle::RelativeAbsolute => {
            nearest_logical_line(buf, cursor_line, app.config.wrap_lines)
                .map_or(cursor_line + 1, |n| n + 1)
        }
        NumberStyle::None | NumberStyle::Absolute => cursor_line + 1,
    };
    for _ in 0..height {
        if li >= line_count {
            lines.push(Line::from(Span::styled("~", tilde_style)));
            continue;
        }
        let is_cursor = li == cursor_line;
        let in_visual = visual_line_range.is_some_and(|(lo, hi)| li >= lo && li <= hi);
        let bg = if in_visual {
            vis_sel_bg
        } else if is_cursor && app.config.cursor_line {
            cursor_line_bg
        } else {
            theme::BG_CHROME
        };

        let logical_line = buf.row_logical_line(li);
        if logical_line.is_some() {
            carried_logical = logical_line;
        }
        // Wrapped continuation rows omit `ln`; vim leaves the gutter blank.
        let is_wrap_continuation = logical_line.is_none() && carried_logical.is_some();
        let number = carried_logical.map(|n| n + 1).unwrap_or(li + 1);

        // Sign column: show fold markers when applicable.
        let sign_spans = if sign_col {
            let diagnostic_severity = line_byte_start.and_then(|start| {
                let line = buf.lines.get(li)?;
                diagnostic_marker_in_range(buf, start, start + line.len())
            });
            let (marker, fg) = if let Some(severity) = diagnostic_severity {
                match severity {
                    DiagnosticSeverity::Error => ('E', theme::FG_ERROR),
                    DiagnosticSeverity::Warning => ('W', theme::FG_WARNING),
                    DiagnosticSeverity::Information => ('I', theme::FG_KEY),
                    DiagnosticSeverity::Hint => ('H', theme::FG_MARKER_HINT),
                }
            } else if app.folds.fold_at(buf.id, li).is_some() {
                ('▸', theme::FG_FOLD)
            } else {
                (' ', theme::FG_FOLD)
            };
            let (annotation_marker, annotation_fg) = app
                .git_status(buf.id)
                .and_then(|status| status.sign_for_line(li))
                .map(|sign| (sign.marker(), git_sign_color(sign)))
                .or_else(|| annotation_marker_for_line(buf, li))
                .unwrap_or((' ', theme::FG_GUTTER_DIM));
            vec![
                Span::styled(marker.to_string(), Style::default().fg(fg).bg(bg)),
                Span::styled(
                    annotation_marker.to_string(),
                    Style::default().fg(annotation_fg).bg(bg),
                ),
            ]
        } else {
            Vec::new()
        };

        let num_text = if is_wrap_continuation {
            // Blank gutter on wrapped continuation rows, like vim.
            format!("{:>width$} ", "", width = num_digits)
        } else {
            match app.config.number_style {
                NumberStyle::None => String::new(),
                NumberStyle::Absolute => format!("{:>width$} ", number, width = num_digits),
                NumberStyle::Relative => {
                    let dist = number.abs_diff(cursor_logical);
                    if dist == 0 {
                        format!("{:>width$} ", number, width = num_digits)
                    } else {
                        format!("{:>width$} ", dist, width = num_digits)
                    }
                }
                NumberStyle::RelativeAbsolute => {
                    if is_cursor {
                        format!("{:>width$} ", number, width = num_digits)
                    } else {
                        format!("{:>width$} ", number.abs_diff(cursor_logical), width = num_digits)
                    }
                }
            }
        };
        let num_fg = if is_cursor { theme::FG_TEXT } else { theme::FG_EMPTY };
        let num_span = Span::styled(num_text, Style::default().fg(num_fg).bg(bg));

        // Fold-aware: advance past fold body.
        let next_li =
            if let Some((_, end)) = app.folds.fold_at(buf.id, li) { end + 1 } else { li + 1 };
        if let Some(offset) = line_byte_start.as_mut() {
            *offset += buf
                .lines
                .get(li..next_li)
                .map_or(0, |lines| lines.iter().map(|line| line.len() + 1).sum::<usize>());
        }
        li = next_li;

        if sign_col {
            let mut row = sign_spans;
            row.push(num_span);
            lines.push(Line::from(row));
        } else {
            lines.push(Line::from(num_span));
        }
    }

    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme::BG_CHROME)), area);
}

pub(super) fn render_buffer(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    buf: &BufState,
    vp: Viewport,
    app: &App,
) {
    let content_area = buffer_content_area(area);
    let height = area.height as usize;
    let top = vp.top_line;
    let left = vp.left_col;
    let viewport_width = content_area.width as usize;
    let cursor_line = buf.cursor_line;
    let cursor_line_bg = theme::BG_CURSOR_LINE;
    let buf_bg = theme::BG_APP;
    let tab_width = app.config.tab_width;

    frame.render_widget(Block::default().style(Style::default().bg(buf_bg)), area);

    // Pre-compute visual selection bounds for this buffer.
    // Returns (anchor_line, anchor_col, cursor_line, cursor_col) in natural order.
    let visual_sel = if app.mode.is_visual() {
        let (al, ac) = app.visual_anchor.unwrap_or((cursor_line, buf.cursor_col));
        let (cl, cc) = (cursor_line, buf.cursor_col);
        Some((al, ac, cl, cc))
    } else {
        None
    };

    if buf.line_count() == 0 && top == 0 {
        if buf.pending_line_request
            || buf
                .path
                .as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .is_some_and(|metadata| metadata.len() > 0)
        {
            return;
        }
        let text = vec![Line::from(Span::styled(
            "empty buffer",
            Style::default().fg(theme::FG_EMPTY).add_modifier(Modifier::ITALIC),
        ))];
        frame.render_widget(
            Paragraph::new(text)
                .block(Block::default().borders(Borders::NONE))
                .style(Style::default().fg(theme::FG_BUFFER).bg(buf_bg)),
            content_area,
        );
        return;
    }

    // Compile the search highlight regex once per frame instead of per row.
    let search_regex = app.search_pattern.as_deref().and_then(search_highlight_regex);

    // Collect visible logical lines (fold-aware).  Use line_count() so VLF
    // buffers iterate over `line_cache` size rather than the empty `lines` vec.
    let mut visible: Vec<usize> = Vec::with_capacity(height);
    let mut li = top;
    while visible.len() < height && li < buf.line_count() {
        visible.push(li);
        if let Some((_, end)) = app.folds.fold_at(buf.id, li) {
            li = end + 1;
        } else {
            li += 1;
        }
    }

    // Indent guides (config-gated): one plan per pass, consulted per row.  The
    // plan follows the fold-aware rendered rows (a fold can jump the last
    // rendered row far past the viewport) and reads `indent_guides_max_lines`
    // rows beyond them, so a block ending outside the window is known to exceed
    // the cap.
    let guides = app.config.indent_guides.then(|| {
        let first = visible.first().copied().unwrap_or(top);
        let end = visible.last().map_or(first, |last| last + 1);
        indent_guides::plan(
            buf,
            first,
            end,
            app.config.tab_width,
            app.config.indent_guides_max_lines,
        )
    });

    let ctx = super::row_render::RowRenderContext {
        app,
        buf,
        left,
        viewport_width,
        cursor_line,
        cursor_line_bg,
        buf_bg,
        tab_width,
        visual_sel,
        search_regex,
        guides,
    };

    let text: Vec<Line> = visible
        .iter()
        .map(|&log_idx| super::row_render::render_buffer_row(&ctx, log_idx))
        .collect();

    // Core already wraps cache rows at the reported editor width, so the
    // paragraph wrap is normally a no-op — and ratatui's WordWrapper
    // duplicates whitespace-only lines (blank rows, cursor/annotation
    // markers), pushing every following row one terminal line down.  Only
    // enable wrapping when a row actually overflows the viewport width
    // (stale size until the next rewrap).
    let rows_overflow = text.iter().any(|line| line.width() > viewport_width);
    let mut widget = Paragraph::new(text)
        .block(Block::default().borders(Borders::NONE))
        .style(Style::default().fg(theme::FG_BUFFER).bg(buf_bg));
    if app.config.wrap_lines && rows_overflow {
        widget = widget.wrap(Wrap { trim: false });
    }

    frame.render_widget(widget, content_area);
}

pub(super) fn render_status(frame: &mut ratatui::Frame<'_>, area: Rect, app: &App) {
    let mode_label = if app.quickfix_focused {
        "QFX"
    } else if app.location_list_focused {
        "LOC"
    } else {
        app.mode.label()
    };
    let mode = Span::styled(
        format!(" {} ", mode_label),
        Style::default().fg(theme::BG_APP).bg(theme::FG_KEY),
    );
    let file = Span::styled(
        format!(" {}", app.backend.title()),
        Style::default().fg(theme::FG_STATUS_FILE).bg(theme::BG_STATUS),
    );
    let modified = if app.backend.pristine {
        Span::raw("")
    } else {
        Span::styled(" [+]", Style::default().fg(theme::FG_WARNING).bg(theme::BG_STATUS))
    };
    let vlf_gap = if app.backend.active().is_vlf {
        Span::styled(" ", Style::default().bg(theme::BG_STATUS))
    } else {
        Span::raw("")
    };
    let vlf = if app.backend.active().is_vlf {
        Span::styled(" VLF ", Style::default().fg(theme::BG_APP).bg(theme::BG_FIND))
    } else {
        Span::raw("")
    };
    let cursor_display_col = app.backend.active().byte_col_to_display_col(
        app.backend.cursor_line,
        app.backend.cursor_col,
        app.config.tab_width,
    );
    let position_text =
        format!("  Ln {}, Col {} ", app.backend.cursor_line + 1, cursor_display_col + 1);
    let position = Span::styled(
        position_text.as_str(),
        Style::default().fg(theme::FG_TAB_INACTIVE).bg(theme::BG_STATUS),
    );

    let mut spans = match app.config.statusline_format {
        StatuslineFormat::Minimal => {
            let mut spans = vec![mode, file, modified, vlf_gap, vlf];
            if let Some(git_span) = git_status_span(app) {
                spans.push(git_span);
            }
            spans
        }
        StatuslineFormat::Default => {
            let buf_count = app.backend.buf_count();
            let buf_indicator = if buf_count > 1 {
                Span::styled(
                    format!("  [{}/{}]", app.backend.current_idx() + 1, buf_count),
                    Style::default().fg(theme::FG_MUTED).bg(theme::BG_STATUS),
                )
            } else {
                Span::raw("")
            };
            // Show wrap/list/number indicators on the right.
            let flags = {
                let mut f = String::new();
                if app.config.wrap_lines {
                    f.push_str(" wrap");
                }
                if app.config.show_visible_whitespace {
                    f.push_str(" list");
                }
                f
            };
            let flag_span = if flags.is_empty() {
                Span::raw("")
            } else {
                Span::styled(
                    format!(" │{}", flags),
                    Style::default().fg(theme::FG_STATUS_FLAG).bg(theme::BG_STATUS),
                )
            };
            let mut spans = vec![mode, file, modified, vlf_gap, vlf];
            if let Some(git_span) = git_status_span(app) {
                spans.push(git_span);
            }
            spans.push(buf_indicator);
            spans.push(flag_span);
            spans
        }
    };
    let (plugin_left, plugin_right) =
        crate::plugin_ui::render::status_spans(&app.backend.plugin_ui);
    spans.extend(plugin_left);
    let lsp_badge = super::status_hover::lsp_status_badge(&app.backend.plugin_ui);
    let lsp_badge_width =
        lsp_badge.as_ref().map_or(0, |span| UnicodeWidthStr::width(span.content.as_ref()));
    let left_width =
        spans.iter().map(|span| UnicodeWidthStr::width(span.content.as_ref())).sum::<usize>();
    let position_width = UnicodeWidthStr::width(position_text.as_str());
    let status_width = area.width as usize;
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    let mut right_width = 0usize;
    for span in plugin_right {
        let width = UnicodeWidthStr::width(span.content.as_ref());
        if left_width + right_width + position_width + lsp_badge_width + width <= status_width {
            right_width += width;
            right_spans.push(span);
        }
    }
    let padding =
        status_width.saturating_sub(left_width + right_width + position_width + lsp_badge_width);
    if padding > 0 {
        spans.push(Span::styled(" ".repeat(padding), Style::default().bg(theme::BG_STATUS)));
    }
    spans.extend(right_spans);
    spans.push(position);
    if let Some(badge) = lsp_badge {
        spans.push(badge);
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::BG_STATUS)),
        area,
    );
}

pub(super) fn git_sign_color(sign: crate::git::GitSign) -> Color {
    match sign {
        crate::git::GitSign::Added => theme::FG_SUCCESS,
        crate::git::GitSign::Modified => theme::FG_WARNING,
        crate::git::GitSign::Deleted => theme::FG_ERROR,
    }
}

pub(super) fn git_status_span(app: &App) -> Option<Span<'static>> {
    if app.backend.active().is_vlf {
        return Some(Span::styled(
            "  git:off(vlf)",
            Style::default().fg(theme::FG_WARNING).bg(theme::BG_STATUS),
        ));
    }

    let status = app.current_git_status()?;
    let dirty = if status.dirty { '*' } else { ' ' };
    Some(Span::styled(
        format!("  git:{}{}", status.branch, dirty),
        Style::default().fg(theme::FG_SUCCESS).bg(theme::BG_STATUS),
    ))
}
