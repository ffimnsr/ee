//! `impl App` agents-pane tests: render_tests domain.
use super::*;

#[test]
fn agents_transcript_bottom_aligns_short_chat() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("m1", "answer")))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "question");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "chat lands", |app| app.agents.threads[0].message_pairs().len() >= 2);

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let rows = terminal.backend().buffer();
    let rendered: Vec<String> = (0..20)
        .map(|y| (0..80).map(|x| rows.cell((x, y)).unwrap().symbol()).collect::<String>())
        .collect();

    let first_transcript_row = rendered
        .iter()
        .position(|row| row.contains("session started"))
        .expect("first transcript row");
    let user_row = rendered.iter().position(|row| row.contains("question")).expect("user row");
    let agent_row = rendered.iter().position(|row| row.contains("answer")).expect("agent row");
    assert!(first_transcript_row >= 10, "short chat should sit near composer, rows={rendered:#?}");
    assert!(user_row < agent_row, "messages remain chronological");
}

#[test]
fn composer_shows_snippet_for_long_and_multiline_drafts() {
    let script = base_script().wait_for("session/prompt");
    let (mut app, _temp, fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    begin_fixture_turn(&mut app, &fake);

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let mut composer_row = |app: &App| -> String {
        terminal.draw(|frame| ui(frame, app)).unwrap();
        (0..20)
            .map(|y| {
                (0..80)
                    .map(|x| terminal.backend().buffer().cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .find(|row| row.contains("prompt>"))
            .expect("composer row")
    };

    // Multiline draft collapses to a first-line snippet with a line count.
    type_text(&mut app, "line one");
    press(&mut app, KeyCode::Enter, KeyModifiers::ALT);
    type_text(&mut app, "line two");
    let row = composer_row(&app);
    assert!(
        row.contains("line one") && row.contains("(2 lines)") && row.contains("\u{2026}"),
        "{row}"
    );

    // A long single line also collapses with a trailing ellipsis.
    app.agents.threads[0].draft = "x".repeat(80);
    app.agents.threads[0].draft_cursor = 80;
    let row = composer_row(&app);
    assert!(row.contains("\u{2026}") && !row.contains(&"x".repeat(80)), "{row}");

    // Short single-line drafts render verbatim (no snippet).
    app.agents.threads[0].draft = String::from("short");
    app.agents.threads[0].draft_cursor = 5;
    let row = composer_row(&app);
    assert!(row.contains("short") && !row.contains("\u{2026}"), "{row}");

    app.shutdown_agents();
}

#[test]
fn agents_transcript_preserves_agent_markdown_newlines() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update(
            "s1",
            wire::agent_message_chunk("m1", "first line\nsecond line"),
        ))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "question");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "multiline response lands", |app| {
        app.agents.threads[0]
            .message_pairs()
            .iter()
            .any(|(_, text)| text == "first line\nsecond line")
    });

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let rows = terminal.backend().buffer();
    let rendered: Vec<String> = (0..20)
        .map(|y| (0..80).map(|x| rows.cell((x, y)).unwrap().symbol()).collect::<String>())
        .collect();

    let first_row = rendered.iter().position(|row| row.contains("first line")).expect("first row");
    let second_row =
        rendered.iter().position(|row| row.contains("second line")).expect("second row");
    assert!(first_row < second_row, "newlines must render as separate rows: {rendered:#?}");
    assert!(
        rendered.iter().all(|row| !(row.contains("first line") && row.contains("second line"))),
        "newline collapsed onto one row: {rendered:#?}"
    );
    let first_col = rendered[first_row].find("first line").expect("first line column");
    let second_col = rendered[second_row].find("second line").expect("second line column");
    assert_eq!(first_col, second_col, "continuation rows must align: {rendered:#?}");
}

#[test]
fn agent_transcript_keeps_paragraph_gap_and_trims_trailing_blanks() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update(
            "s1",
            wire::agent_message_chunk("m1", "first line\n\nsecond line\n\n"),
        ))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "question");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "multiline response lands", |app| {
        app.agents.threads[0].state == ThreadUiState::Ready
            && app.agents.threads[0]
                .message_pairs()
                .iter()
                .any(|(_, text)| text == "first line\n\nsecond line\n\n")
    });

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let rows = terminal.backend().buffer();
    let rendered: Vec<String> = (0..20)
        .map(|y| (0..80).map(|x| rows.cell((x, y)).unwrap().symbol()).collect::<String>())
        .collect();
    let first_row = rendered.iter().position(|row| row.contains("first line")).expect("first row");
    let second_row =
        rendered.iter().position(|row| row.contains("second line")).expect("second row");

    assert_eq!(
        second_row,
        first_row + 2,
        "one paragraph gap row between paragraphs: {rendered:#?}"
    );
    assert!(
        rendered[first_row + 1].trim().is_empty(),
        "paragraph gap row must be blank: {rendered:#?}"
    );
    assert!(
        rendered[second_row + 1].contains("agent:fake [ready]"),
        "trailing blank source lines must not add visual rows: {rendered:#?}"
    );
}

#[test]
fn long_agent_responses_scroll_by_visual_rows() {
    let response = "wrapped response ".repeat(200);
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("m1", &response)))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    run_ex(&mut app, "agents_layout full");

    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "long assistant response lands", |app| {
        app.agents.threads[0]
            .message_pairs()
            .iter()
            .any(|(nick, text)| nick == "agent" && text == &response)
    });

    let pane = crate::ui::agents_pane_rect_for(
        ratatui::layout::Rect { x: 0, y: 0, width: 40, height: 12 },
        &app,
    )
    .expect("full agents pane");
    let max_scroll = crate::ui::agents_transcript_scroll_max(&app, pane);
    let transcript_item_max = app.agents.threads[0].transcript.len().saturating_sub(1);
    assert!(
        max_scroll > transcript_item_max,
        "long wrapped response needs more visual scroll rows than transcript items"
    );

    let thread = &mut app.agents.threads[0];
    // Regression: pinned views keep a stale `scroll` offset while the renderer
    // follows `max_scroll`. One upward step must move exactly one row from the
    // rendered bottom, not jump to the stale offset (often the top).
    thread.scroll = 0;
    thread.stick_to_bottom = true;
    thread.scroll_by(-1, max_scroll);
    assert_eq!(thread.scroll, max_scroll - 1, "first upward step starts from the rendered bottom");
    assert!(!thread.stick_to_bottom, "scrolling up unpins the view");
    thread.scroll_by(1, max_scroll);
    assert_eq!(thread.scroll, max_scroll, "one downward step advances one rendered row");
    assert!(thread.stick_to_bottom, "returning to the last row re-pins the view");
    thread.scroll_to(usize::MAX, max_scroll);
    assert_eq!(thread.scroll, max_scroll, "scroll stays within visual-row bounds");
    assert!(thread.stick_to_bottom, "last rendered row re-pins the view");
}

#[test]
fn scroll_max_is_cached_from_the_last_render() {
    let response = "wrapped response ".repeat(200);
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("m1", &response)))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);
    run_ex(&mut app, "agents_layout full");

    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "long assistant response lands", |app| {
        app.agents.threads[0]
            .message_pairs()
            .iter()
            .any(|(nick, text)| nick == "agent" && text == &response)
    });

    let backend = TestBackend::new(40, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let max_scroll = app.agents.threads[0]
        .last_scroll_max
        .get()
        .expect("transcript render caches the scroll bound");

    app.agents.threads[0].scroll = 0;
    app.agents.threads[0].stick_to_bottom = true;
    app.agents_scroll(-1);
    assert_eq!(
        app.agents.threads[0].scroll,
        max_scroll - 1,
        "wheel scroll reuses the cached bound without re-rendering"
    );

    app.agents.threads[0].push_system("content changed");
    assert_eq!(
        app.agents.threads[0].last_scroll_max.get(),
        None,
        "new transcript content invalidates the cached bound"
    );
}

#[test]
fn scrollback_pins_to_bottom_until_user_scrolls_up() {
    let script = base_script()
        .wait_for("session/prompt")
        .emit(wire::session_update("s1", wire::agent_message_chunk("m1", "one")))
        .respond(json!({ "stopReason": "end_turn" }));
    let (mut app, _temp, _fake) = fake_agents_app(script);
    open_pane_and_wait_ready(&mut app);

    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "assistant message lands", |app| {
        app.agents.threads[0].message_pairs().len() >= 2
    });

    assert!(app.agents.threads[0].stick_to_bottom, "new content must pin to bottom");

    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert!(!app.agents.threads[0].stick_to_bottom, "scrolling up unpins the view");
    let max_scroll = app.agents.threads[0].transcript.len().saturating_sub(1);
    assert!(
        app.agents.threads[0].scroll <= max_scroll,
        "scroll offset must stay within the transcript"
    );

    press(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    assert!(app.agents.threads[0].stick_to_bottom, "Ctrl-End re-pins the view");

    press(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(app.agents.threads[0].scroll, 0);

    press(&mut app, KeyCode::PageDown, KeyModifiers::CONTROL);
    assert!(app.agents.threads[0].stick_to_bottom, "Ctrl-PageDown re-pins the view");

    press(&mut app, KeyCode::PageUp, KeyModifiers::CONTROL);
    assert_eq!(app.agents.threads[0].scroll, 0, "Ctrl-PageUp jumps to the top");

    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert!(app.agents.threads[0].stick_to_bottom, "scrolling to the end re-pins");
}

#[test]
fn transcript_render_cache_reuses_unchanged_items_and_invalidates_changes() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    app.agents.threads[0].transcript.push(TranscriptItem::Message {
        nick: String::from("think"),
        text: String::from("alpha"),
        kind: MessageRenderKind::Thought,
        message_id: Some(String::from("th-1")),
        response_group: Some(1),
        at: SystemTime::UNIX_EPOCH,
    });

    let lines = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80);
    assert!(lines.iter().any(|line| line.to_string().contains("alpha")));
    let (renders_initial, items_initial) = app.agents.transcript_render_cache.debug_counts();
    assert!(renders_initial >= 1 && items_initial >= 1);

    // An identical redraw is a full cache hit: no transcript or item reprocessing.
    let _ = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80);
    assert_eq!(app.agents.transcript_render_cache.debug_counts(), (renders_initial, items_initial));

    // Appending one item renders the full transcript once but parses only the new row.
    app.agents.threads[0].transcript.push(TranscriptItem::Message {
        nick: String::from("think"),
        text: String::from("beta"),
        kind: MessageRenderKind::Thought,
        message_id: Some(String::from("th-2")),
        response_group: Some(1),
        at: SystemTime::UNIX_EPOCH,
    });
    let lines = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80);
    assert!(lines.iter().any(|line| line.to_string().contains("beta")));
    let (renders_after_append, items_after_append) =
        app.agents.transcript_render_cache.debug_counts();
    // One incremental update happens for the appended item without rebuilding
    // the whole flattened render; only the new item is parsed.
    assert_eq!(
        renders_after_append, renders_initial,
        "append updates the cached transcript incrementally"
    );
    assert_eq!(items_after_append, items_initial + 1, "only the appended item is newly parsed");

    // In-place same-length mutation must still update the cached item.
    app.agents.threads[0].sync_whole_message(
        "think",
        MessageRenderKind::Thought,
        "th-1",
        Some(String::from("omega")),
        Some(1),
    );
    let lines = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80);
    assert!(lines.iter().any(|line| line.to_string().contains("omega")));
    assert!(!lines.iter().any(|line| line.to_string().contains("alpha")));
    let (renders_after_mutation, item_misses_after_mutation) =
        app.agents.transcript_render_cache.debug_counts();
    assert_eq!(renders_after_mutation, renders_after_append);
    assert_eq!(
        item_misses_after_mutation,
        items_after_append + 1,
        "in-place content change re-parses only that item"
    );

    // View-state changes rebuild headers/visibility without reparsing items.
    app.agents.threads[0].collapsed_response_groups.insert(1);
    let collapsed =
        crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80);
    assert!(collapsed.iter().any(|line| line.to_string().contains("[+] response:")));
    assert_eq!(
        app.agents.transcript_render_cache.debug_counts(),
        (renders_after_mutation + 1, item_misses_after_mutation)
    );
}

#[test]
fn oversized_legacy_tool_detail_renders_bounded_and_cached() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    run_ex(&mut app, "agents_layout full");
    app.agents.threads[0].transcript.push(TranscriptItem::ToolCall {
        id: String::from("call_huge"),
        title: String::from("huge"),
        status: String::from("completed"),
        detail: "x".repeat(500_000),
        response_group: 1,
        at: SystemTime::UNIX_EPOCH,
    });
    app.agents.threads[0].expanded_tool_details.insert(1);

    let lines = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 79);
    let rendered: String = lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    assert!(rendered.contains("[truncated]"), "oversized legacy detail is clipped");
    assert!(
        rendered.len() < 100_000,
        "rendered legacy detail stays bounded, len={}",
        rendered.len()
    );
    let counts = app.agents.transcript_render_cache.debug_counts();

    // The fixed-size terminal draw uses the same cache and only clones the viewport.
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    assert_eq!(app.agents.transcript_render_cache.debug_counts(), counts);
}

#[test]
fn transcript_cache_metadata_tracks_incremental_group_changes() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    app.agents.threads[0].transcript.push(TranscriptItem::Message {
        nick: String::from("think"),
        text: String::from("plan"),
        kind: MessageRenderKind::Thought,
        message_id: Some(String::from("th-meta")),
        response_group: Some(7),
        at: SystemTime::UNIX_EPOCH,
    });
    app.agents.threads[0].transcript.push(TranscriptItem::ToolCall {
        id: String::from("call_meta"),
        title: String::from("edit"),
        status: String::from("completed"),
        detail: String::from("kind: edit · content: diff: src/old.rs"),
        response_group: 7,
        at: SystemTime::UNIX_EPOCH,
    });

    let rendered = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("response: 1 reasoning, 1 tools"), "{rendered}");
    assert!(rendered.contains("changes: src/old.rs"), "{rendered}");
    let (_, items_before) = app.agents.transcript_render_cache.debug_counts();

    let tool_index = app.agents.threads[0]
        .transcript
        .iter()
        .position(|item| matches!(item, TranscriptItem::ToolCall { id, .. } if id == "call_meta"))
        .expect("tool call item");
    if let TranscriptItem::ToolCall { detail, .. } =
        &mut app.agents.threads[0].transcript[tool_index]
    {
        *detail = String::from("kind: edit · content: diff: src/new.rs");
    }
    app.agents.threads[0].mark_transcript_item_changed(tool_index);

    let rendered = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("response: 1 reasoning, 1 tools"), "{rendered}");
    assert!(rendered.contains("changes: src/new.rs"), "{rendered}");
    assert!(!rendered.contains("src/old.rs"), "{rendered}");
    let (_, items_after) = app.agents.transcript_render_cache.debug_counts();
    assert_eq!(items_after, items_before + 1, "only the edited tool call re-renders");
}

#[test]
fn transcript_cache_labels_post_write_validation_group_header() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    app.agents.threads[0].transcript.push(TranscriptItem::ToolCall {
        id: String::from("validation-task-1"),
        title: String::from("cargo_check"),
        status: String::from("failed"),
        detail: String::from("kind: execute"),
        response_group: 8,
        at: SystemTime::UNIX_EPOCH,
    });

    let rendered = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("post-write validation: 0 reasoning, 1 tools"), "{rendered}");
    assert!(!rendered.contains("response: 0 reasoning, 1 tools"), "{rendered}");

    app.agents.threads[0].transcript.push(TranscriptItem::ToolCall {
        id: String::from("validation-task-2"),
        title: String::from("cargo_check"),
        status: String::from("completed"),
        detail: String::from("kind: execute"),
        response_group: 8,
        at: SystemTime::UNIX_EPOCH,
    });
    let rendered = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("post-write validation: 0 reasoning, 2 tools"), "{rendered}");
}

#[test]
fn scrolled_viewport_applies_range_highlight_at_absolute_row_offset() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);
    for index in 0..30 {
        app.agents.threads[0].transcript.push(TranscriptItem::Message {
            nick: String::from("agent"),
            text: format!("message {index}"),
            kind: MessageRenderKind::Assistant,
            message_id: None,
            response_group: None,
            at: SystemTime::UNIX_EPOCH,
        });
    }
    let width = 80;
    let lines = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], width);
    let target_line = lines
        .iter()
        .position(|line| line.to_string().contains("message 20"))
        .expect("target message row");
    let scroll = target_line.saturating_sub(2);
    app.agents.threads[0].scroll = scroll;
    app.agents.threads[0].stick_to_bottom = false;
    app.agents.threads[0].selection = Some(crate::app::TranscriptSelection::Range {
        anchor: crate::app::Cell { line: target_line, col: 0 },
        cursor: crate::app::Cell { line: target_line, col: 79 },
    });

    let (window, _) =
        crate::ui::agents_pane::agent_transcript_viewport(&app, &app.agents.threads[0], width, 6);
    let local_row = target_line - scroll;
    let row = window.get(local_row).expect("target visible in window");
    assert!(row.to_string().contains("message 20"), "{row:?}");
    assert!(
        row.spans.iter().any(|span| span.style.bg == Some(crate::ui::theme::BG_SELECTION)),
        "viewport selection must highlight the target row: {row:?}"
    );
}
