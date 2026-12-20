//! UI: render_agents rendering.
use super::*;

pub(super) fn render_agents_pane(frame: &mut ratatui::Frame<'_>, area: Rect, app: &App) {
    let inner = area;
    frame.render_widget(Paragraph::new("").style(Style::default().bg(theme::BG_CHROME)), inner);

    // Disabled-state message (defensive; commands never open the pane while
    // agents are disabled).
    if !app.config.agents.enabled {
        let message = "agents mode disabled (set `agents.enabled = true` to enable)";
        let mut lines = Vec::new();
        for segment in crate::app::wrap_text(message, inner.width.saturating_sub(4) as usize) {
            lines.push(Line::from(Span::styled(segment, Style::default().fg(theme::FG_WARNING))));
        }
        let paragraph = Paragraph::new(lines).alignment(Alignment::Center);
        frame.render_widget(paragraph, inner);
        return;
    }

    let expanded_composer = session_deletion_confirmation_composer_lines(app)
        .or_else(|| additional_directory_confirmation_composer_lines(app))
        .or_else(|| terminal_stop_confirmation_composer_lines(app))
        .or_else(|| approval_mode_confirmation_composer_lines(app))
        .or_else(|| approval_composer_lines(app, inner.width as usize))
        .or_else(|| mode_selection_composer_lines(app, inner.width as usize));
    // Keep one transcript row and the footer visible. Expanded composer prompts
    // consume remaining space so every choice stays readable.
    let rows = agents_pane_rows(app, inner);
    let transcript_area = rows[0];
    let footer_area = rows[1];
    let composer_area = rows[2];
    app.agents.trust_banner_visible.set(
        (app.agents.setup_trust_pending.is_some() || app.agents.pending_workspace_trust.is_some())
            && transcript_area.height > 0,
    );

    // Transcript scrollback. Render only the visible window from cached rows:
    // long turns must never re-parse or clone the whole transcript per frame.
    let draft_state = if expanded_composer.is_none() {
        app.agents.active_thread.map(|active_index| {
            let thread = &app.agents.threads[active_index];
            crate::ui::composer::agents_composer_draft_state(
                &thread.draft,
                composer_area.width as usize,
            )
        })
    } else {
        None
    };
    let composer = if let Some(active_index) = app.agents.active_thread {
        let thread = &app.agents.threads[active_index];
        let visible_height = transcript_area.height as usize;
        let (mut window, max_scroll) = agent_transcript_viewport(
            app,
            thread,
            transcript_area.width.saturating_sub(1) as usize,
            visible_height,
        );
        // Scroll input reuses this instead of re-rendering the full transcript
        // on every wheel event.
        thread.last_scroll_max.set(Some(max_scroll));
        if thread.stick_to_bottom && window.len() < visible_height {
            let mut bottom_aligned = vec![Line::default(); visible_height - window.len()];
            bottom_aligned.append(&mut window);
            window = bottom_aligned;
        }
        frame.render_widget(Paragraph::new(window).scroll((0, 0)), transcript_area);

        // An inline trust answer can only be captured while its banner is
        // visible. Once a thread is active the pre-session banner disappears,
        // so render the same prompt over the transcript bottom row and tell
        // the user when a non-empty draft is holding the keys.
        if (app.agents.setup_trust_pending.is_some()
            || app.agents.pending_workspace_trust.is_some())
            && transcript_area.height > 0
        {
            let draft_empty = thread.draft.trim().is_empty();
            let text = if draft_empty {
                "-!- workspace trust needed: [y]es trust / [n]o untrusted / [s]ession only"
            } else {
                "-!- workspace trust pending; clear the composer draft to answer [y]es / [n]o / [s]ession"
            };
            let banner = Rect {
                x: transcript_area.x,
                y: transcript_area.bottom().saturating_sub(1),
                width: transcript_area.width,
                height: 1,
            };
            frame.render_widget(Clear, banner);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    text,
                    Style::default().fg(theme::FG_WARNING).bg(theme::BG_CHROME),
                )))
                .style(Style::default().bg(theme::BG_CHROME)),
                banner,
            );
        }

        // Footer: compact high-signal essentials on the primary row, with
        // context-window usage right-aligned. Secondary details (`thoughts`,
        // idle `conn`, `session:1/1`, `unread:0`, full token breakdown) surface
        // in the hover-activated floating status bar above the footer.
        let status = AgentStatusData::collect(app, active_index);
        render_agent_status_bar(frame, footer_area, &status);
        let trust_banner_active = app.agents.setup_trust_pending.is_some()
            || app.agents.pending_workspace_trust.is_some();
        if app.agents.status_bar_hovered
            && !trust_banner_active
            && app.picker.is_none()
            && app.hover_popup.is_none()
            && !app.agents.turn_changes.modal_open()
            && !app.agents.terminal_attach.is_open()
        {
            render_agent_status_hover_bar(frame, transcript_area, footer_area, &status);
        }
        if expanded_composer.is_some() {
            Vec::new()
        } else {
            agents_composer_line(app, thread, composer_area.width as usize, draft_state.as_ref())
        }
    } else {
        let mut lines = vec![Line::from(vec![
            Span::styled("-!- ", theme_style(theme::FG_DIM)),
            Span::styled("no agent session", theme_style(theme::FG_WARNING)),
        ])];
        // The inline trust gate renders before and alongside session startup;
        // it must never be hidden behind the "starting session" line while
        // y/n/s are captured from the composer.
        if app.agents.setup_trust_pending.is_some() {
            lines.push(Line::from(Span::styled(
                "-!- workspace trust needed: [y]es trust / [n]o untrusted / [s]ession only",
                theme_style(theme::FG_WARNING),
            )));
        }
        if app.agents.pending_workspace_trust.is_some() {
            lines.push(Line::from(Span::styled(
                "-!- workspace trust needed: [y]es trust / [n]o untrusted / [s]ession only",
                theme_style(theme::FG_WARNING),
            )));
        }
        if !app.agents.pending_sessions.is_empty() {
            lines.push(Line::from(Span::styled(
                if app.agents.setup_trust_pending.is_some() {
                    "-!- starting session… answer workspace trust first with y/n/s; typed draft is kept"
                } else {
                    "-!- starting session… type now; draft carries into session"
                },
                theme_style(theme::FG_DIM),
            )));
        } else if let Some(error) = &app.agents.error {
            lines.push(Line::from(vec![
                Span::styled("-!- ", theme_style(theme::FG_DIM)),
                Span::styled(error.clone(), theme_style(theme::FG_WARNING)),
            ]));
        } else {
            lines.push(Line::from(Span::styled(
                "-!- no agent session; Ctrl-K opens the setup picker (detected agents + ACP registry)",
                theme_style(theme::FG_DIM),
            )));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), transcript_area);
        let footer_style = Style::default().fg(theme::FG_AGENT_STATUS).bg(theme::BG_AGENT_STATUS);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "agents [no session] | mode:unset",
                footer_style,
            )))
            .style(footer_style),
            footer_area,
        );
        agents_pending_composer_line(app)
    };

    // Expanded composer prompts render one visible row per choice. Everything else
    // stays single-line to preserve editor space.
    if let Some((lines, selected_row)) = expanded_composer {
        frame.render_widget(Paragraph::new(lines), composer_area);
        if app.agents_focused() {
            frame.set_cursor_position(Position {
                x: composer_area.x,
                y: composer_area.y.saturating_add(
                    selected_row.min(composer_area.height.saturating_sub(1) as usize) as u16,
                ),
            });
        }
    } else {
        // The composer caret sits inside the draft (chars left/right/word
        // movement); overlays keep the end-of-line placement.
        let cursor_col = if let Some(active_index) = app.agents.active_thread {
            let thread = &app.agents.threads[active_index];
            let state = match draft_state.as_ref() {
                Some(state) => state,
                None => &crate::ui::composer::agents_composer_draft_state(
                    &thread.draft,
                    composer_area.width as usize,
                ),
            };
            if let Some(snippet) = &state.snippet {
                // The prompt bar shows a collapsed snippet; the caret sits at
                // the end of the displayed text.
                crate::ui::composer::DRAFT_PREFIX_WIDTH
                    + ratatui::text::Span::raw(snippet.as_str()).width()
            } else {
                let byte = thread.draft_byte_at_cursor().min(thread.draft.len());
                let prefix = &thread.draft[..byte];
                let line_prefix = prefix.rsplit_once('\n').map_or(prefix, |(_, rest)| rest);
                crate::ui::composer::DRAFT_PREFIX_WIDTH
                    + ratatui::text::Span::raw(line_prefix).width()
            }
        } else {
            composer.iter().map(|span| span.width()).sum::<usize>()
        };
        let cursor_col = cursor_col.min(composer_area.width.saturating_sub(1) as usize);
        frame.render_widget(Paragraph::new(Line::from(composer)), composer_area);
        if app.agents_focused() {
            frame.set_cursor_position(Position {
                x: composer_area.x.saturating_add(cursor_col as u16),
                y: composer_area.y,
            });
        }
    }

    if let Some(active_index) = app.agents.active_thread {
        let thread = &app.agents.threads[active_index];
        if thread.plan_modal_open && !thread.current_plan.is_empty() {
            render_plan_modal(frame, inner, &thread.current_plan);
        }
        if thread.prompt_editor_snapshot.is_some() {
            crate::ui::composer::render_prompt_editor(frame, inner, thread);
        }
    }
    super::turn_changes::render_turn_changes_overlay(frame, inner, app);
    super::terminal_attach::render_terminal_attach_overlay(frame, inner, app);
}
