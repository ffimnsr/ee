//! UI rendering tests.
use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

#[cfg(feature = "agents")]
#[test]
fn transcript_timestamps_use_local_wall_clock() {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let expected = chrono::DateTime::<chrono::Local>::from(at).format("%H:%M").to_string();
    assert_eq!(fmt_hhmm(at), expected);
}

#[cfg(feature = "agents")]
#[test]
fn agents_system_notices_wrap_inside_transcript_width() {
    let item = crate::app::TranscriptItem::System {
        text: String::from(
            "commands: /compact — Summarize session history, /discard — Discard paused work",
        ),
        response_group: None,
        at: std::time::SystemTime::UNIX_EPOCH,
    };

    let lines = transcript_lines(&item, 24, false);
    assert!(lines.len() > 1, "long notice must wrap");
    assert!(lines.iter().all(|line| line.width() <= 24));
    assert_eq!(lines[0].spans[0].content, "-!- ");
    assert_eq!(lines[1].spans[0].content, "    ");
}

#[cfg(feature = "agents")]
#[test]
fn agents_system_tables_keep_column_alignment() {
    let item = crate::app::TranscriptItem::System {
        text: String::from(
            "Agents keys:\n\n┌─────┬──────┐\n│ Key │ Action │\n│ F2  │ Foo    │\n└─────┴──────┘",
        ),
        response_group: None,
        at: std::time::SystemTime::UNIX_EPOCH,
    };

    let lines = transcript_lines(&item, 80, false);
    let rows: Vec<String> = lines
        .iter()
        .filter(|line| line.spans.iter().any(|span| span.content.contains('│')))
        .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert_eq!(rows.len(), 2, "header and body row: {rows:?}");
    let width = rows[0].chars().count();
    assert!(
        rows.iter().all(|row| row.chars().count() == width),
        "table columns must stay aligned: {rows:?}"
    );
}

#[cfg(feature = "agents")]
#[test]
fn assistant_paragraphs_keep_a_visual_blank_row() {
    let item = crate::app::TranscriptItem::Message {
        nick: String::from("agent"),
        text: String::from("first paragraph\n\nsecond paragraph"),
        kind: crate::app::MessageRenderKind::Assistant,
        message_id: None,
        response_group: None,
        at: std::time::SystemTime::UNIX_EPOCH,
    };

    let lines = transcript_lines(&item, 80, false);
    let bodies: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    assert!(
        bodies.iter().any(|line| line.trim().is_empty()),
        "paragraph gap must render as a blank row: {bodies:?}"
    );
    assert!(bodies.iter().any(|line| line.contains("first paragraph")));
    assert!(bodies.iter().any(|line| line.contains("second paragraph")));
}

#[cfg(feature = "agents")]
#[test]
fn assistant_markdown_tables_render_boxed_and_aligned() {
    let item = crate::app::TranscriptItem::Message {
        nick: String::from("agent"),
        text: String::from("| Key | Action |\n|---|---|\n| F2 | prompt editor |"),
        kind: crate::app::MessageRenderKind::Assistant,
        message_id: None,
        response_group: None,
        at: std::time::SystemTime::UNIX_EPOCH,
    };

    let lines = transcript_lines(&item, 80, false);
    let boxed: Vec<String> = lines
        .iter()
        .map(|line| line.to_string())
        .filter_map(|line| {
            let start = line.find(['┌', '│', '├', '└'])?;
            Some(line[start..].to_string())
        })
        .collect();
    assert!(boxed.len() >= 5, "box rows render: {boxed:?}");
    let width = boxed[0].chars().count();
    assert!(
        boxed.iter().all(|line| line.chars().count() == width),
        "table columns stay aligned in the transcript: {boxed:?}"
    );
}

#[test]
fn apply_annotation_overlay_styles_target_range() {
    let spans = vec![Span::styled("alpha", Style::default().fg(theme::BORDER_PICKER_RESULTS))];
    let visual = annotation_visual("find");

    let out = apply_annotation_overlay(spans, 1, 3, 0, visual, 4);

    assert_eq!(out.len(), 3);
    assert_eq!(out[0].content, "a");
    assert_eq!(out[1].content, "lp");
    assert_eq!(out[2].content, "ha");
    assert_eq!(
        out[1].style,
        Style::default().fg(theme::BG_APP).bg(visual.bg).add_modifier(Modifier::BOLD)
    );
}

#[test]
fn apply_core_annotations_maps_byte_ranges_to_display_cols() {
    let spans = vec![Span::styled("abcdef", Style::default())];
    let annotations = vec![CoreAnnotation {
        annotation_type: String::from("other"),
        ranges: vec![[0, 2, 0, 5]],
        payloads: None,
    }];

    let out = apply_core_annotations(spans, "abcdef", 0, &annotations, 0, 4);

    assert_eq!(out.len(), 3);
    assert_eq!(out[0].content, "ab");
    assert_eq!(out[1].content, "cde");
    assert_eq!(
        out[1].style,
        Style::default().bg(theme::BG_ANNOTATION).add_modifier(Modifier::UNDERLINED)
    );
}

#[test]
fn collect_line_annotation_segments_merges_same_priority_overlaps() {
    let annotations = vec![
        CoreAnnotation {
            annotation_type: String::from("lint"),
            ranges: vec![[0, 1, 0, 3]],
            payloads: None,
        },
        CoreAnnotation {
            annotation_type: String::from("lint"),
            ranges: vec![[0, 2, 0, 5]],
            payloads: None,
        },
    ];

    let segments = collect_line_annotation_segments("abcdef", 0, &annotations, 4);

    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].start_display, 1);
    assert_eq!(segments[0].end_display, 5);
}

#[test]
fn collect_line_annotation_segments_sorts_by_priority() {
    let annotations = vec![
        CoreAnnotation {
            annotation_type: String::from("find"),
            ranges: vec![[0, 1, 0, 2]],
            payloads: None,
        },
        CoreAnnotation {
            annotation_type: String::from("selection"),
            ranges: vec![[0, 1, 0, 2]],
            payloads: None,
        },
    ];

    let segments = collect_line_annotation_segments("abcdef", 0, &annotations, 4);

    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].priority, annotation_priority("selection"));
    assert_eq!(segments[1].priority, annotation_priority("find"));
}

#[test]
fn annotation_marker_for_line_prefers_payload_backed_plugin_annotations() {
    let buf = BufState {
        id: 1,
        path: None,
        display_name: None,
        view_id: String::new(),
        editor_config_synced: true,
        pending_line_request: false,
        line_cache: Vec::new(),
        lines: vec![String::from("alpha")],
        cursor_line: 0,
        cursor_col: 0,
        pristine: true,
        save_complete: true,
        last_save_generation: 0,
        completed_save_generation: 0,
        last_save_result_generation: 0,
        last_save_succeeded: true,
        last_save_permission_denied: false,
        last_save_error_message: None,
        status_message: None,
        last_scroll: None,
        mtime: None,
        externally_modified: false,
        diagnostics: Vec::new(),
        annotations: vec![CoreAnnotation {
            annotation_type: String::from("lint"),
            ranges: vec![[0, 0, 0, 3]],
            payloads: Some(vec![serde_json::Value::String(String::from("todo"))]),
        }],
        is_vlf: false,
        vlf_cache_start_line: 0,
        vlf_approx_line_count: 0,
        vlf_line_count_exact: false,
        vlf_index_progress: 0.0,
        pending_vlf_tail_jump: false,
        vlf_tail_jump_cursor: None,
        vlf_tail_jump_viewport: None,
        vlf_requested_viewport: None,
        vlf_search_ranges: Vec::new(),
        long_line_metrics: Default::default(),
    };

    assert_eq!(annotation_marker_for_line(&buf, 0), Some(('T', theme::FG_MARKER_HINT)));
}

#[test]
fn status_messages_render_as_top_right_toasts_not_prompt_text() {
    let mut app = App::from_path(None).unwrap();
    app.backend.status_message = Some(String::from("saved /tmp/example.rs"));
    app.sync_status_toast();

    let width = 80;
    let height = 10;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let buffer = terminal.backend().buffer();
    let rect = toast_rect(Rect::new(0, 0, width, height), "saved /tmp/example.rs").unwrap();
    let row_text = |y| {
        (rect.x + 1..rect.right() - 1)
            .map(|x| buffer.cell((x, y)).unwrap().symbol())
            .collect::<String>()
    };
    let content_row = row_text(rect.y + 1);
    let prompt_row =
        (0..width).map(|x| buffer.cell((x, height - 1)).unwrap().symbol()).collect::<String>();

    assert!(content_row.contains("saved /tmp/example.rs"), "toast row: {content_row:?}");
    assert_eq!(buffer.cell((rect.x + 1, rect.y + 1)).unwrap().symbol(), " ");
    assert_eq!(buffer.cell((rect.right() - 2, rect.y + 1)).unwrap().symbol(), " ");
    assert!(prompt_row.trim().is_empty(), "prompt row: {prompt_row:?}");
    assert_eq!(buffer.cell((rect.x + 1, rect.y + 1)).unwrap().bg, theme::BG_CHROME);
}

#[test]
fn command_line_cursor_advances_by_display_width() {
    let mut app = App::from_path(None).unwrap();
    app.mode = Mode::CommandLine;
    app.command_buffer = String::from("日");

    let pos = cursor_position_for(
        app.backend.active(),
        app.viewport,
        &app,
        Rect { x: 0, y: 0, width: 20, height: 4 },
        Rect { x: 0, y: 7, width: 20, height: 1 },
    );

    // Prompt prefix (1 cell) plus the wide glyph's two columns.
    assert_eq!(pos, Position::new(3, 7));
}

#[test]
fn static_mode_prompts_are_blank() {
    let mut app = App::from_path(None).unwrap();
    let modes = [
        Mode::Insert,
        Mode::Visual,
        Mode::VisualLine,
        Mode::VisualBlock,
        Mode::Picker,
        Mode::Quickfix,
        Mode::LocationList,
        Mode::OperatorPending,
        Mode::Agent,
    ];

    for mode in modes {
        app.mode = mode;
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| ui(frame, &app)).unwrap();
        let prompt_row = (0..80)
            .map(|x| terminal.backend().buffer().cell((x, 9)).unwrap().symbol())
            .collect::<String>();

        assert!(prompt_row.trim().is_empty(), "{mode:?} prompt: {prompt_row:?}");
    }
}

#[test]
fn toast_rect_is_top_right_and_content_sized() {
    let area = Rect { x: 10, y: 4, width: 120, height: 40 };
    let rect = toast_rect(area, "saved /tmp/example.rs").expect("space for toast");

    assert_eq!(rect.x, 104);
    assert_eq!(rect.y, 5);
    assert_eq!(rect.width, 25);
    assert_eq!(rect.height, 3);
}

#[test]
fn toast_hard_wraps_long_paths_and_accounts_for_horizontal_padding() {
    let area = Rect { x: 0, y: 0, width: 58, height: 20 };
    let message = "saved\n/home/pastel/Projects/ee/test_assets/sample-program/sample-program.rs";
    let rect = toast_rect(area, message).expect("space for toast");
    let lines =
        toast_content_lines(message, rect.width, rect.height.saturating_sub(TOAST_FRAME_HEIGHT));

    assert_eq!(rect.x, 1);
    assert_eq!(rect.y, 1);
    assert_eq!(rect.width, 56);
    assert_eq!(rect.height, lines.len() as u16 + TOAST_FRAME_HEIGHT);
    assert_eq!(lines[0], "saved");
    assert_eq!(lines[1..].concat(), message.lines().nth(1).unwrap());
}

#[test]
fn vlf_search_ranges_render_with_find_highlight() {
    let mut app = App::from_path(None).unwrap();
    app.backend.is_vlf = true;
    app.backend.line_cache = vec![LineSlot::Known(crate::backend::CachedLine {
        text: String::from("alpha needle omega"),
        cursors: vec![],
        syntax_spans: vec![],
        logical_line: None,
    })];
    app.backend.vlf_search_ranges = vec![VlfSearchRange { line: 0, start_col: 6, end_col: 12 }];

    let width: u16 = 40;
    let height: u16 = 8;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let buf = terminal.backend().buffer();

    let find_bg = theme::BG_FIND;
    let gutter_width: u16 = 5;
    let highlighted =
        (gutter_width + 6..gutter_width + 12).any(|x| buf.cell((x, 0)).unwrap().bg == find_bg);

    assert!(highlighted, "VLF search range should render using find highlight");
    assert_eq!(buf.cell((1, 0)).unwrap().symbol(), "•");
}

#[test]
fn vlf_cursor_position_uses_line_cache_text() {
    let mut app = App::from_path(None).unwrap();
    app.backend.is_vlf = true;
    app.backend.cursor_line = 0;
    app.backend.cursor_col = 3;
    app.backend.line_cache = vec![LineSlot::Known(crate::backend::CachedLine {
        text: String::from("abcdef"),
        cursors: vec![],
        syntax_spans: vec![],
        logical_line: None,
    })];

    let pos = cursor_position_for(
        app.backend.active(),
        app.viewport,
        &app,
        buffer_content_area(Rect { x: 5, y: 2, width: 20, height: 4 }),
        Rect { x: 0, y: 7, width: 20, height: 1 },
    );

    assert_eq!(pos, Position::new(9, 2));
}

#[cfg(feature = "agents")]
#[test]
fn plan_modal_floats_at_top_right() {
    let area = Rect { x: 10, y: 4, width: 120, height: 40 };

    let modal = plan_modal_rect(area, 2);

    assert_eq!(modal, Rect { x: 56, y: 6, width: 72, height: 6 });
}

#[test]
fn rendered_spans_pad_to_viewport_width() {
    let spans = vec![Span::styled("short", Style::default().fg(Color::Green))];
    let padded = pad_spans_to_width(spans, 8, Style::default().bg(Color::Black));
    let joined = padded.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "short   ");
    assert_eq!(padded.last().unwrap().style.bg, Some(Color::Black));
}

#[test]
fn rendered_spans_expand_tabs_to_spaces() {
    let spans = vec![Span::styled("ab\tcd", Style::default().fg(Color::Green))];
    let expanded = expand_tabs_in_spans(spans, 4, 0);
    let joined = expanded.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "ab  cd");
    assert_eq!(expanded[0].style.fg, Some(Color::Green));
}

#[test]
fn rendered_spans_expand_tabs_from_the_absolute_scroll_column() {
    // Scrolled to column 2 the tab still lands on the next multiple of 4.
    let spans = vec![Span::styled("\tcd", Style::default())];
    let expanded = expand_tabs_in_spans(spans, 4, 2);
    let joined = expanded.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "  cd");
}

#[test]
fn visible_whitespace_expands_tabs_to_tab_stops() {
    let spans = vec![Span::styled("ab\tcd", Style::default().fg(Color::Green))];
    let layout =
        WhitespaceLayout { start_col: 0, lead_end_col: 0, trail_start_col: None, eol: false };
    let out = apply_visible_whitespace(spans, 4, layout);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    // `ab` + `→` + one pad cell to reach the next 4-column stop + `cd`.
    assert_eq!(joined, "ab→·cd");
    assert_eq!(out[1].style.fg, Some(theme::FG_SUBTLE));
}

#[test]
fn visible_whitespace_keeps_tab_stops_when_scrolled() {
    let layout = WhitespaceLayout { start_col: 2, ..Default::default() };
    let out = apply_visible_whitespace(vec![Span::styled("\tcd", Style::default())], 4, layout);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "→·cd");
}

#[test]
fn visible_whitespace_marks_lead_trail_nbsp_and_eol() {
    let layout =
        WhitespaceLayout { start_col: 0, lead_end_col: 2, trail_start_col: Some(3), eol: true };
    let out = apply_visible_whitespace(vec![Span::styled("  a  ", Style::default())], 4, layout);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "╎╎a••↵");

    let out = apply_visible_whitespace(
        vec![Span::styled("a\u{a0}b", Style::default())],
        4,
        WhitespaceLayout::default(),
    );
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "a␣b");
}

#[test]
fn visible_whitespace_only_line_prefers_the_lead_marker() {
    let layout =
        WhitespaceLayout { start_col: 0, lead_end_col: 2, trail_start_col: None, eol: false };
    let out = apply_visible_whitespace(vec![Span::styled("  ", Style::default())], 4, layout);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "╎╎");
}

#[test]
fn search_highlight_paints_multiple_matches_in_one_overlay() {
    let spans = vec![Span::styled("one two one", Style::default())];
    let out = apply_search_highlights(spans, "one two one", "one", 0, 11, 0, 4);
    let highlighted = paint_contents(&out, theme::BG_FIND);

    assert_eq!(highlighted, vec!["one", "one"]);
}

#[test]
fn search_highlight_clips_matches_to_horizontally_scrolled_view() {
    // The render path passes spans already sliced to the visible bytes; the
    // match intervals still use absolute display columns and subtract `left`.
    let spans = vec![Span::styled("two one", Style::default())];
    let out = apply_search_highlights(spans, "one two one", "one", 4, 11, 4, 4);
    let highlighted = paint_contents(&out, theme::BG_FIND);

    assert_eq!(highlighted, vec!["one"]);
}

#[test]
fn search_highlight_follows_display_columns_after_markers_expand_tabs() {
    // Rendered spans stop being byte-identical to the line once tabs expand
    // into `→` plus padding, so the highlight must work in display columns.
    let spans = apply_visible_whitespace(
        vec![Span::styled("ab\tcd", Style::default())],
        4,
        WhitespaceLayout::default(),
    );
    let out = apply_search_highlights(spans, "ab\tcd", "cd", 0, 6, 0, 4);
    let highlighted = paint_contents(&out, theme::BG_FIND);

    assert_eq!(highlighted, vec!["cd"]);

    let spans = apply_visible_whitespace(
        vec![Span::styled("ab\tcd", Style::default())],
        4,
        WhitespaceLayout::default(),
    );
    let out = apply_search_highlights(spans, "ab\tcd", "ab", 0, 6, 0, 4);
    let highlighted = paint_contents(&out, theme::BG_FIND);

    assert_eq!(highlighted, vec!["ab"]);
}

#[test]
fn color_column_paints_the_wide_glyph_covering_the_column() {
    let spans = vec![Span::styled("日本語", Style::default())];
    let out = apply_color_column(spans, 3);

    // Column 3 falls inside `本` (columns 2-3), which is painted whole.
    assert_eq!(paint_contents(&out, theme::BG_COLOR_COLUMN), vec!["本"]);
}

#[test]
fn visual_highlight_marks_whole_wide_glyphs() {
    let spans = vec![Span::styled("日本語", Style::default())];
    let out = apply_visual_highlight(spans, Some(1), Some(2), 0, 4);

    // Columns 1..=2 cannot be split out of `日` (0-1), so the highlight starts
    // at the next glyph boundary and covers `本` whole.
    assert_eq!(paint_contents(&out, theme::BG_SELECTION), vec!["本"]);
}

/// Contents of every span carrying `bg`, in render order.
fn paint_contents<'a>(spans: &'a [Span<'static>], bg: Color) -> Vec<&'a str> {
    spans
        .iter()
        .filter(|span| span.style.bg == Some(bg))
        .map(|span| span.content.as_ref())
        .collect()
}

#[test]
fn edge_markers_clip_and_mark_both_edges() {
    let spans = vec![Span::styled("abcdefgh", Style::default())];
    let out = apply_edge_markers(spans, 6, true, true);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "<abcd>");
    assert_eq!(UnicodeWidthStr::width(joined.as_str()), 6);
}

#[test]
fn edge_markers_leave_fitting_lines_untouched() {
    let spans = vec![Span::styled("abc", Style::default())];
    let out = apply_edge_markers(spans, 6, false, false);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    assert_eq!(joined, "abc");
}

#[test]
fn clip_spans_to_width_never_splits_wide_glyphs() {
    let spans = vec![Span::styled("日本語", Style::default())];
    let out = clip_spans_to_width(spans, 3);
    let joined = out.iter().map(|span| span.content.as_ref()).collect::<String>();

    // `本` would straddle the 3-cell limit, so it is dropped whole.
    assert_eq!(joined, "日");
}

#[test]
fn list_markers_render_through_buffer_render() {
    let mut app = App::from_path(None).unwrap();
    app.config.show_visible_whitespace = true;
    app.backend.lines = vec![String::from("ab\tcd")];

    let width = 40;
    let height = 6;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();

    let row: String =
        (0..width).map(|x| terminal.backend().buffer().cell((x, 0)).unwrap().symbol()).collect();
    let marker = "ab→·cd↵";

    assert!(row.contains(marker), "row: {row:?}");
    let start = row.find(marker).expect("marker row");
    let content = row.find("cd").expect("content");
    assert_eq!(
        UnicodeWidthStr::width(&row[start..content]),
        4,
        "tab pads to the next 4-column stop"
    );
}

#[cfg(feature = "agents")]
#[test]
fn draft_snippet_only_elides_when_draft_exceeds_composer_width() {
    let draft = "fix the prompt section and keep everything visible";
    // Wide composer: full draft fits, no elision.
    assert_eq!(agents_draft_snippet(draft, 100), None);
    // Same draft in a narrow pane: elided, trailing marker visible, and the
    // snippet never exceeds the handed-in column count.
    let snippet = agents_draft_snippet(draft, 40).expect("narrow pane elides");
    assert!(snippet.ends_with('…'), "snippet: {snippet}");
    assert!(snippet.width() <= 40, "snippet width {} > 40", snippet.width());
}

#[cfg(feature = "agents")]
#[test]
fn draft_snippet_boundary_elides_only_after_the_width_is_exceeded() {
    // Draft exactly as wide as the reserved room stays unelided.
    assert_eq!(agents_draft_snippet("abcdefgh", 10), None);
    // One column more flips it into a `…` snippet that still fits the width.
    let snippet = agents_draft_snippet("abcdefghi", 10).expect("overflow elides");
    assert_eq!(snippet, "abcdefgh …");
    assert_eq!(snippet.width(), 10);
}

#[cfg(feature = "agents")]
#[test]
fn draft_snippet_trims_wide_glyphs_without_splitting_chars() {
    // CJK glyphs occupy two columns; truncation must stay on char boundaries.
    let draft = "日本語のプロンプトテキスト";
    let snippet = agents_draft_snippet(draft, 12).expect("overflow elides");
    assert!(snippet.width() <= 12, "snippet width {} > 12", snippet.width());
    assert_eq!(snippet, "日本語のプ …");
}

#[cfg(feature = "agents")]
#[test]
fn draft_snippet_multiline_shows_line_count_and_elides_first_line_only() {
    // Short first line: indicator fits, first line untouched.
    assert_eq!(agents_draft_snippet("one\ntwo three", 100), Some(String::from("one … (2 lines)")));
    // Long first line: elided while the marker stays visible.
    let snippet =
        agents_draft_snippet("abcdefghijklmnopqrstuvwxyz\nmore", 20).expect("overflow elides");
    assert_eq!(snippet, "abcdefgh … (2 lines)");
    assert_eq!(snippet.width(), 20);
}

#[cfg(feature = "agents")]
#[test]
fn agents_draft_limit_reserves_prompt_marker_and_tab_hint() {
    assert_eq!(agents_draft_limit(100, false), 91, "marker only");
    assert_eq!(agents_draft_limit(100, true), 69, "marker plus tab hint");
    assert_eq!(agents_draft_limit(3, false), 4, "floors instead of dropping");
    assert!(agents_command_hint("/compact"), "slash command detected");
    assert!(!agents_command_hint("/compact now"), "multi-token hint");
    assert!(!agents_command_hint("plain text"), "plain draft");
}

#[cfg(feature = "agents")]
#[test]
fn composer_draft_shows_full_draft_when_it_fits() {
    // 100-col composer, no tab hint: budget is 91 columns.
    let draft = "x".repeat(89);
    assert_eq!(agents_composer_draft(&draft, 100, false), None, "full draft fits");
}

#[cfg(feature = "agents")]
#[test]
fn composer_draft_elides_with_insert_hint_that_always_fits() {
    let long = "y".repeat(100);
    let snippet = agents_composer_draft(&long, 100, false).expect("overlong draft elides");
    assert!(snippet.ends_with('…'), "snippet: {snippet}");
    // Marker + snippet + the INSERT hint all fit inside the composer width.
    assert!(
        DRAFT_PREFIX_WIDTH + snippet.width() + DRAFT_INSERT_HINT.width() <= 100,
        "composer line overflows"
    );
}

#[cfg(feature = "agents")]
#[test]
fn composer_draft_multiline_always_elides_and_reserves_hint() {
    let draft = "one\ntwo three four five";
    let snippet = agents_composer_draft(draft, 100, false).expect("multiline elides");
    assert!(snippet.contains("(2 lines)"), "snippet: {snippet}");
    assert!(
        DRAFT_PREFIX_WIDTH + snippet.width() + DRAFT_INSERT_HINT.width() <= 100,
        "composer line overflows"
    );
}
