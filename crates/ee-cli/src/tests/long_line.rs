use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::backend::update::{CoreLine, VlfTotalLines};
use crate::backend::{
    CachedLine, CoreSyntaxSpan, CoreUpdate, CoreUpdateKind, CoreUpdateOp, LineSlot,
};
use crate::highlight::Highlighter;
use crate::tests::helpers::test_buf_state;
use crate::text::{byte_col_to_display_col, display_col_to_byte, display_col_window};
use crate::ui::ui;

#[test]
fn cursor_only_update_preserves_line_buffers_without_cloning() {
    let mut buf = test_buf_state();
    let long_text = "3".repeat(200_000);
    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: None,
            op: CoreUpdateKind::Insert,
            n: 1,
            lines: vec![CoreLine {
                text: Some(long_text),
                cursor: vec![0],
                spans: None,
                logical_line: Some(0),
            }],
        }],
    })
    .unwrap();

    let cache_ptr_before = match &buf.line_cache[0] {
        LineSlot::Known(line) => line.text.as_ptr(),
        LineSlot::Invalid => panic!("expected known line"),
    };
    let lines_ptr_before = buf.lines[0].as_ptr();

    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: None,
            op: CoreUpdateKind::Update,
            n: 1,
            lines: vec![CoreLine {
                text: None,
                cursor: vec![42],
                spans: None,
                logical_line: Some(0),
            }],
        }],
    })
    .unwrap();

    let cache_ptr_after = match &buf.line_cache[0] {
        LineSlot::Known(line) => line.text.as_ptr(),
        LineSlot::Invalid => panic!("expected known line"),
    };
    assert_eq!(
        cache_ptr_after, cache_ptr_before,
        "in-place cursor update must not reallocate text"
    );
    assert_eq!(
        buf.lines[0].as_ptr(),
        lines_ptr_before,
        "in-place cursor update must not rebuild lines"
    );
    assert_eq!((buf.cursor_line, buf.cursor_col), (0, 42));

    // Malformed span update must reject cleanly without mutating the cursor.
    let err = buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: None,
            op: CoreUpdateKind::Update,
            n: 1,
            lines: vec![CoreLine {
                text: None,
                cursor: vec![99],
                spans: Some(vec![0, 5, 7]),
                logical_line: Some(0),
            }],
        }],
    });
    assert!(err.is_err(), "invalid scope id must reject in-place update");
    assert_eq!((buf.cursor_line, buf.cursor_col), (0, 42));
}

#[test]
fn vlf_window_update_keeps_lines_mirror_empty() {
    let mut buf = test_buf_state();
    buf.is_vlf = true;
    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        annotations: Vec::new(),
        scopes: Vec::new(),
        vlf_total_lines: Some(VlfTotalLines { count: 2, exact: true, index_progress: 1.0 }),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: None,
            op: CoreUpdateKind::Insert,
            n: 1,
            lines: vec![CoreLine {
                text: Some("x".repeat(50_000)),
                cursor: Vec::new(),
                spans: None,
                logical_line: Some(0),
            }],
        }],
    })
    .unwrap();

    assert!(buf.lines.is_empty(), "VLF buffers must not duplicate cached rows into `lines`");
    assert_eq!(buf.get_line(0).map(str::len), Some(50_000));
}

#[test]
fn vlf_horizontal_navigation_steps_utf8_characters() {
    let mut app = App::from_path(None).unwrap();
    app.backend.is_vlf = true;
    app.backend.vlf_approx_line_count = 1;
    app.backend.vlf_line_count_exact = true;
    app.backend.line_cache = vec![LineSlot::Known(CachedLine {
        text: String::from("a界é!"),
        cursors: Vec::new(),
        syntax_spans: Vec::new(),
        logical_line: Some(0),
    })];
    app.backend.lines.clear();
    app.backend.cursor_line = 0;
    app.backend.cursor_col = 0;

    let right = Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let left = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));

    // Step forward across 'a' (1B), '界' (3B), 'é' (2B), '!' (1B).
    app.handle_event(right.clone());
    assert_eq!(app.backend.cursor_col, 1);
    app.handle_event(right.clone());
    assert_eq!(app.backend.cursor_col, 4);
    app.handle_event(right.clone());
    assert_eq!(app.backend.cursor_col, 6);
    app.handle_event(right);
    assert_eq!(app.backend.cursor_col, 7);

    // Step backward across the exact same boundaries.
    app.handle_event(left.clone());
    assert_eq!(app.backend.cursor_col, 6);
    app.handle_event(left.clone());
    assert_eq!(app.backend.cursor_col, 4);
    app.handle_event(left.clone());
    assert_eq!(app.backend.cursor_col, 1);
    app.handle_event(left);
    assert_eq!(app.backend.cursor_col, 0);
}

#[test]
fn long_line_display_metrics_match_exact_for_ascii_tabs_and_utf8() {
    let mut buf = test_buf_state();
    let ascii = "3".repeat(20_000);
    let mixed = format!("{}界\t{}", "ab\t界".repeat(2_000), "z".repeat(4_000));
    buf.lines = vec![ascii.clone(), mixed.clone()];

    for tab_width in [2usize, 4, 8] {
        for byte_col in [0usize, 1, 17, 4095, 4096, 8192, 12345, ascii.len()] {
            assert_eq!(
                buf.byte_col_to_display_col(0, byte_col, tab_width),
                byte_col_to_display_col(&ascii, byte_col, tab_width),
            );
        }
        for display_col in [0usize, 10, 4096, 9999, 19950, 20050] {
            assert_eq!(
                buf.display_col_to_byte(0, display_col, tab_width),
                display_col_to_byte(&ascii, display_col, tab_width),
            );
            assert_eq!(
                buf.display_col_window(0, display_col, 80, tab_width),
                display_col_window(&ascii, display_col, 80, tab_width),
            );
        }

        for byte_col in [0usize, 3, 500, 4097, 8195, mixed.len() / 2, mixed.len()] {
            assert_eq!(
                buf.byte_col_to_display_col(1, byte_col, tab_width),
                byte_col_to_display_col(&mixed, byte_col, tab_width),
            );
        }
        for display_col in [0usize, 5, 100, 5000, 12000, 18000, 50000] {
            assert_eq!(
                buf.display_col_to_byte(1, display_col, tab_width),
                display_col_to_byte(&mixed, display_col, tab_width),
            );
            assert_eq!(
                buf.display_col_window(1, display_col, 80, tab_width),
                display_col_window(&mixed, display_col, 80, tab_width),
            );
        }
    }
}

#[test]
fn scope_spans_in_range_binary_search_matches_sliced_window() {
    let line = "let x = 1; ".repeat(2_000);
    let mut spans = Vec::with_capacity(4_000);
    for i in 0..2_000 {
        let base = i * 11;
        spans.push(CoreSyntaxSpan {
            start_byte: base,
            end_byte: base + 3,
            scope: "keyword.control.rust".into(),
        });
        spans.push(CoreSyntaxSpan {
            start_byte: base + 8,
            end_byte: base + 9,
            scope: "constant.numeric.decimal.rust".into(),
        });
    }

    let start = 11_000 + 2;
    let end = start + 35;
    let rendered = Highlighter::scope_spans_in_range(&line, &spans, start, end);
    let joined: String = rendered.iter().map(|span| span.content.as_ref()).collect();
    assert_eq!(joined, &line[start..end]);
    assert!(rendered.len() >= 3, "window should include styled and unstyled segments");
}

#[test]
fn long_line_left_right_roundtrip_and_direction_reversal_stays_fast() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("pi_1mb.txt");
    let content = format!("3.{}", "1415926535".repeat(100_000));
    std::fs::write(&path, &content).expect("write fixture");

    let mut app = App::from_path(Some(path)).expect("open long-line file");
    app.backend
        .pump_until(|buf| buf.get_line(0).is_some_and(|l| l.len() == content.len()))
        .unwrap();
    app.config.show_visible_whitespace = true;
    app.search_pattern = Some(String::from("14159"));

    let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("terminal");
    let right = Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let left = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));

    let wait_for_col = |app: &mut App, expected: usize| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.backend.cursor_col != expected && Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            app.backend.drain_events_waiting_counted(rem).unwrap();
        }
        assert_eq!(app.backend.cursor_col, expected);
    };

    let started = Instant::now();
    for step in 1..=50 {
        app.handle_event(right.clone());
        wait_for_col(&mut app, step);
        app.scroll_into_view(18, 110);
        terminal.draw(|frame| ui(frame, &app)).unwrap();
    }
    for step in (25..50).rev() {
        app.handle_event(left.clone());
        wait_for_col(&mut app, step);
        app.scroll_into_view(18, 110);
        terminal.draw(|frame| ui(frame, &app)).unwrap();
    }
    let elapsed = started.elapsed();

    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 25));
    assert!(
        elapsed < Duration::from_secs(5),
        "75 left/right roundtrips on 1 MB line took {:?}, expected < 5s",
        elapsed
    );
}

#[test]
fn vlf_window_copy_before_insert_keeps_overlapping_rows() {
    let old_start = 500_010;
    let old: Vec<LineSlot> = (0..30)
        .map(|i| {
            let line = old_start + i;
            LineSlot::Known(CachedLine {
                text: format!("line-{line}"),
                cursors: Vec::new(),
                syntax_spans: Vec::new(),
                logical_line: Some(line),
            })
        })
        .collect();

    // Core sends a Copy spanning 500_000..500_030 (ln = 500_001, 1-based)
    // followed by an Insert at 500_030..500_035. The overlapping cached tail
    // 500_010..500_030 must be preserved instead of dropped as Invalid.
    let ops = vec![
        CoreUpdateOp {
            blob: false,
            first_line_number: Some(500_001),
            op: CoreUpdateKind::Copy,
            n: 30,
            lines: Vec::new(),
        },
        CoreUpdateOp {
            blob: false,
            first_line_number: Some(500_031),
            op: CoreUpdateKind::Insert,
            n: 5,
            lines: (500_030..500_035)
                .map(|line| CoreLine {
                    text: Some(format!("fresh-{line}")),
                    cursor: Vec::new(),
                    spans: None,
                    logical_line: Some(line),
                })
                .collect(),
        },
    ];

    let (start, end, slots) = crate::buffer::vlf_window_from_ops(ops, &old, old_start, &[], None)
        .unwrap()
        .expect("insert op should produce a VLF window");

    assert_eq!(start, 500_010);
    assert_eq!(end, 500_035);
    assert_eq!(slots.len(), 25);
    for line in 500_010..500_030 {
        let slot = &slots[line - start];
        match slot {
            LineSlot::Known(cached) => assert_eq!(cached.text, format!("line-{line}")),
            LineSlot::Invalid => panic!("expected copied row {line} to remain Known"),
        }
    }
    for line in 500_030..500_035 {
        let slot = &slots[line - start];
        match slot {
            LineSlot::Known(cached) => assert_eq!(cached.text, format!("fresh-{line}")),
            LineSlot::Invalid => panic!("expected inserted row {line} to be Known"),
        }
    }
}

#[test]
fn vlf_apply_window_preserves_viewport_scroll_dedupe_key() {
    let mut buf = test_buf_state();
    buf.is_vlf = true;
    buf.last_scroll = Some((100, 180));

    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        annotations: Vec::new(),
        scopes: Vec::new(),
        vlf_total_lines: Some(VlfTotalLines { count: 1_000, exact: true, index_progress: 1.0 }),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: Some(121),
            op: CoreUpdateKind::Insert,
            n: 2,
            lines: vec![
                CoreLine {
                    text: Some(String::from("row-120")),
                    cursor: Vec::new(),
                    spans: None,
                    logical_line: Some(120),
                },
                CoreLine {
                    text: Some(String::from("row-121")),
                    cursor: Vec::new(),
                    spans: None,
                    logical_line: Some(121),
                },
            ],
        }],
    })
    .unwrap();

    assert_eq!(
        buf.last_scroll,
        Some((100, 180)),
        "apply_vlf_update_window must not overwrite the viewport scroll dedupe key"
    );
}

#[test]
fn editor_render_never_shows_loading_placeholder_in_vlf_or_initial_open() {
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");

    // 1. Initial non-empty file before first core update arrives.
    let mut app = App::from_path(None).unwrap();
    app.backend.path = Some(std::path::PathBuf::from("big.txt"));
    app.backend.line_cache.clear();
    app.backend.lines.clear();
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let initial_screen: String =
        terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
    assert!(
        !initial_screen.contains("Loading"),
        "editor mode must not render Loading placeholder on initial open: {initial_screen:?}"
    );

    // 2. VLF buffer with unloaded rows outside the cached window.
    app.backend.is_vlf = true;
    app.backend.vlf_approx_line_count = 500_000;
    app.backend.vlf_line_count_exact = true;
    app.backend.vlf_cache_start_line = 499_900;
    app.backend.line_cache = vec![LineSlot::Invalid; 10];
    app.viewport.top_line = 499_800;
    app.backend.cursor_line = 499_800;
    terminal.draw(|frame| ui(frame, &app)).unwrap();
    let vlf_screen: String =
        terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
    assert!(
        !vlf_screen.contains("Loading"),
        "editor mode must not render Loading placeholder on unloaded VLF rows: {vlf_screen:?}"
    );
}

#[test]
fn vlf_buffer_manager_drop_exits_promptly_under_queued_scrolls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("vlf_exit.txt");
    // ~11.5 MiB CRLF file so core opens it in VLF mode.
    let row = "0123456789abcdefghij\r\n";
    let total_lines = 550_000usize;
    let mut bytes = Vec::with_capacity(row.len() * total_lines);
    for _ in 0..total_lines {
        bytes.extend_from_slice(row.as_bytes());
    }
    std::fs::write(&path, &bytes).expect("write VLF fixture");

    let mut app = App::from_path(Some(path)).expect("open VLF file");
    app.backend.pump_until(|buf| buf.is_vlf && !buf.line_cache.is_empty()).unwrap();
    assert!(app.backend.is_vlf, "fixture must open in VLF mode");

    // Queue a burst of backward scrolls near the tail, then drop immediately.
    for i in 0..100usize {
        let top = 500_000usize.saturating_sub(i * 40);
        app.backend.notify_scroll(top, top + 80).unwrap();
    }

    let started = Instant::now();
    drop(app);
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(1),
        "dropping VLF BufferManager under queued scrolls took {elapsed:?}, expected < 1s"
    );
}

#[test]
fn rope_edits_and_line_inserts_preserve_untouched_line_allocations() {
    let mut buf = test_buf_state();
    let big_line = "a".repeat(120_000);
    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: true,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![CoreUpdateOp {
            blob: false,
            first_line_number: None,
            op: CoreUpdateKind::Insert,
            n: 3,
            lines: vec![
                CoreLine {
                    text: Some(big_line),
                    cursor: Vec::new(),
                    spans: None,
                    logical_line: Some(0),
                },
                CoreLine {
                    text: Some(String::from("middle")),
                    cursor: vec![0],
                    spans: None,
                    logical_line: Some(1),
                },
                CoreLine {
                    text: Some(String::from("tail")),
                    cursor: Vec::new(),
                    spans: None,
                    logical_line: Some(2),
                },
            ],
        }],
    })
    .unwrap();

    let cache0_ptr = match &buf.line_cache[0] {
        LineSlot::Known(l) => l.text.as_ptr(),
        LineSlot::Invalid => panic!("expected known line 0"),
    };
    let lines0_ptr = buf.lines[0].as_ptr();

    // 1. Same-length single-line edit (Copy + Skip + Insert + Copy) mutates in place.
    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: false,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Copy,
                n: 1,
                lines: Vec::new(),
            },
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Skip,
                n: 1,
                lines: Vec::new(),
            },
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Insert,
                n: 1,
                lines: vec![CoreLine {
                    text: Some(String::from("middle-edited")),
                    cursor: vec![13],
                    spans: None,
                    logical_line: Some(1),
                }],
            },
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Copy,
                n: 1,
                lines: Vec::new(),
            },
        ],
    })
    .unwrap();

    assert_eq!(buf.lines[1], "middle-edited");
    assert_eq!((buf.cursor_line, buf.cursor_col), (1, 13));
    assert_eq!(buf.lines[0].as_ptr(), lines0_ptr, "untouched lines[0] must not reallocate");
    match &buf.line_cache[0] {
        LineSlot::Known(l) => {
            assert_eq!(l.text.as_ptr(), cache0_ptr, "untouched line_cache[0] must not reallocate")
        }
        LineSlot::Invalid => panic!("expected known line 0"),
    }

    // 2. Line insertion (Copy + Insert + Copy) moves untouched strings without cloning.
    buf.apply_update(CoreUpdate {
        blob: None,
        pristine: false,
        vlf_total_lines: None,
        annotations: Vec::new(),
        scopes: Vec::new(),
        ops: vec![
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Copy,
                n: 1,
                lines: Vec::new(),
            },
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Insert,
                n: 1,
                lines: vec![CoreLine {
                    text: Some(String::from("inserted")),
                    cursor: vec![8],
                    spans: None,
                    logical_line: Some(1),
                }],
            },
            CoreUpdateOp {
                blob: false,
                first_line_number: None,
                op: CoreUpdateKind::Copy,
                n: 2,
                lines: Vec::new(),
            },
        ],
    })
    .unwrap();

    assert_eq!(buf.lines.len(), 4);
    assert_eq!(buf.lines[1], "inserted");
    assert_eq!((buf.cursor_line, buf.cursor_col), (1, 8));
    assert_eq!(buf.lines[0].as_ptr(), lines0_ptr, "line insert must move lines[0] without cloning");
    match &buf.line_cache[0] {
        LineSlot::Known(l) => assert_eq!(
            l.text.as_ptr(),
            cache0_ptr,
            "line insert must move line_cache[0] without cloning"
        ),
        LineSlot::Invalid => panic!("expected known line 0"),
    }
}

#[test]
fn visual_selection_and_status_column_align_on_tabs_and_utf8() {
    let mut app = App::from_path(None).unwrap();
    app.config.tab_width = 4;
    // '\t' (1B -> 4 cols) + '界' (3B -> 2 cols) + "abc" (3B -> 3 cols).
    // Byte offset 4 ('a') sits at display column 6 (1-based Col 7).
    let text = String::from("\t界abc");
    app.backend.line_cache = vec![LineSlot::Known(CachedLine {
        text: text.clone(),
        cursors: vec![4],
        syntax_spans: Vec::new(),
        logical_line: Some(0),
    })];
    app.backend.lines = vec![text];
    app.backend.cursor_line = 0;
    app.backend.cursor_col = 4;
    app.mode = crate::app::Mode::Visual;
    app.visual_anchor = Some((0, 1)); // '界' starts at display col 4

    let mut terminal = Terminal::new(TestBackend::new(80, 10)).expect("terminal");
    terminal.draw(|frame| ui(frame, &app)).unwrap();

    let buf = terminal.backend().buffer();
    let status_y = buf.area.height - 2;
    let status: String = (0..buf.area.width).map(|x| buf[(x, status_y)].symbol()).collect();
    assert!(
        status.contains("Ln 1, Col 7"),
        "statusline must report 1-based display column (Col 7), got {status:?}"
    );

    // Find 'a' cell on row 0 and confirm it has selection background.
    let a_cell = (0..buf.area.width)
        .map(|x| &buf[(x, 0)])
        .find(|cell| cell.symbol() == "a")
        .expect("rendered 'a' cell");
    assert_eq!(
        a_cell.bg,
        crate::theme::ui::BG_SELECTION,
        "visual selection must cover display column of 'a' after tab + wide char"
    );
}

#[test]
fn vlf_word_char_and_batched_delete_motions_work_in_cached_window() {
    use std::sync::mpsc;

    let (tx, rx) = mpsc::channel();
    let (_backend_tx, backend_rx) = mpsc::channel();
    let mut app = App::from_path(None).unwrap();
    app.backend = crate::buffer::BufferManager::test_new(tx, backend_rx, String::from("view-id-1"));
    app.backend.is_vlf = true;
    app.backend.vlf_approx_line_count = 2;
    app.backend.vlf_line_count_exact = true;
    app.backend.line_cache = vec![
        LineSlot::Known(CachedLine {
            text: String::from("  alpha beta gamma"),
            cursors: Vec::new(),
            syntax_spans: Vec::new(),
            logical_line: Some(0),
        }),
        LineSlot::Known(CachedLine {
            text: String::from("delta epsilon"),
            cursors: Vec::new(),
            syntax_spans: Vec::new(),
            logical_line: Some(1),
        }),
    ];
    app.backend.lines.clear();
    app.backend.cursor_line = 0;
    app.backend.cursor_col = 0;

    // `^` jumps to first non-whitespace ('a' at col 2).
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('^'), KeyModifiers::NONE)));
    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 2));

    // `w` jumps to "beta" (col 8), `e` jumps to 'a' of "beta" (col 11), `b` back to 'b' (col 8).
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)));
    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 8));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)));
    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 11));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)));
    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 8));

    // `f` + `g` jumps to 'g' of "gamma" (col 13).
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)));
    assert_eq!((app.backend.cursor_line, app.backend.cursor_col), (0, 13));

    // `3x` sends ONE batched vlf_replace_range removing 3 chars ("gam").
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
    assert_eq!(app.backend.get_line(0), Some("  alpha beta ma"));

    let first: serde_json::Value =
        serde_json::from_str(&rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
    assert_eq!(first["params"]["method"], "vlf_replace_range");
    assert_eq!(first["params"]["params"]["start_col"], 13);
    assert_eq!(first["params"]["params"]["end_col"], 16);
    assert_eq!(first["params"]["params"]["text"], "");

    // Next message is the single viewport refresh, not a second delete RPC.
    let second: serde_json::Value =
        serde_json::from_str(&rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
    assert_eq!(second["params"]["method"], "scroll");
}
