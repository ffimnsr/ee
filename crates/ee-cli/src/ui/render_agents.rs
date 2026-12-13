//! UI: render_agents rendering.
use super::*;

use crate::app::agent_pane::{current_effort, current_model_id};

pub(super) fn render_agents_pane(frame: &mut ratatui::Frame<'_>, area: Rect, app: &App) {
    use crate::app::ThreadUiState;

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

    // Transcript scrollback.
    let composer = if let Some(active_index) = app.agents.active_thread {
        let thread = &app.agents.threads[active_index];
        let lines =
            agent_transcript_lines(app, thread, transcript_area.width.saturating_sub(1) as usize);
        let visible_height = transcript_area.height as usize;
        let max_scroll = lines.len().saturating_sub(visible_height);
        // Scroll input reuses this instead of re-rendering the full transcript
        // on every wheel event.
        thread.last_scroll_max.set(Some(max_scroll));
        let top = if thread.stick_to_bottom { max_scroll } else { thread.scroll.min(max_scroll) };
        let mut window: Vec<Line<'static>> =
            lines.into_iter().skip(top).take(visible_height).collect();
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

        // Footer: nick, state, current mode, unread, stop reason (left), and
        // the session's ACP context-window usage (used/size tokens) right-aligned
        // — this is the row directly above the composer. The stop reason is omitted
        // because the evidence audit log records `turn completed (stop: …)`.
        let state_label = match thread.state {
            ThreadUiState::Starting => "starting".into(),
            ThreadUiState::Ready => "ready".into(),
            ThreadUiState::Queued => "queued".into(),
            ThreadUiState::Running => "running".into(),
            ThreadUiState::AwaitingPermission => "awaiting permission".into(),
            ThreadUiState::AwaitingElicitation => "awaiting elicitation".into(),
            ThreadUiState::Cancelling => "cancelling".into(),
            ThreadUiState::PausedRecoverable => thread.pending_recovery.as_ref().map_or_else(
                || std::borrow::Cow::Borrowed("paused (recoverable)"),
                |pending| {
                    std::borrow::Cow::Owned(format!("paused (recoverable: {})", pending.info.fault))
                },
            ),
            ThreadUiState::Closed => "closed".into(),
            ThreadUiState::Failed => "failed".into(),
        };
        let snapshot = thread.host.snapshot();
        let current_mode =
            snapshot.current_mode.map_or_else(|| String::from("unset"), |mode| mode.0.to_string());
        let agent_config =
            app.agents.host.as_ref().and_then(|host| host.manager.agent_config(&thread.agent_id));
        let model = current_model_id(
            &snapshot.config_options,
            thread.current_model.as_deref(),
            agent_config.as_ref(),
        );
        let effort = current_effort(&snapshot.config_options, agent_config.as_ref());
        let connection_active = app
            .agents
            .threads
            .iter()
            .filter(|candidate| {
                candidate.agent_id == thread.agent_id
                    && matches!(
                        candidate.state,
                        ThreadUiState::Running
                            | ThreadUiState::AwaitingPermission
                            | ThreadUiState::AwaitingElicitation
                            | ThreadUiState::Cancelling
                    )
            })
            .count();
        let connection_queued = app
            .agents
            .threads
            .iter()
            .filter(|candidate| {
                candidate.agent_id == thread.agent_id && candidate.state == ThreadUiState::Queued
            })
            .count();
        let connection = if connection_queued == 0 {
            format!("{connection_active}/{}", app.config.agents.max_concurrent_prompts)
        } else {
            format!(
                "{connection_active}/{} +{connection_queued} queued",
                app.config.agents.max_concurrent_prompts
            )
        };
        let last_label = thread
            .last_turn_metrics
            .as_ref()
            .map(crate::app::turn_metrics_label)
            .unwrap_or_else(|| String::from("—"));
        let footer_style = if matches!(
            thread.state,
            ThreadUiState::Queued
                | ThreadUiState::Running
                | ThreadUiState::AwaitingPermission
                | ThreadUiState::AwaitingElicitation
                | ThreadUiState::Cancelling
        ) {
            Style::default().fg(theme::FG_WARNING).bg(theme::BG_AGENT_STATUS)
        } else {
            Style::default().fg(theme::FG_AGENT_STATUS).bg(theme::BG_AGENT_STATUS)
        };
        let usage_label = thread.usage.as_deref().unwrap_or_default();
        let usage_width = usage_label.width().min(footer_area.width as usize) as u16;
        let footer_available = footer_area.width.saturating_sub(usage_width) as usize;
        let make_footer = |model: Option<&str>, effort: Option<&str>| {
            let extra = match (model, effort) {
                (Some(model), Some(effort)) => {
                    format!(" model:{model} | effort:{effort} |")
                }
                (Some(model), None) => format!(" model:{model} |"),
                (None, Some(effort)) => format!(" effort:{effort} |"),
                (None, None) => String::new(),
            };
            format!(
                "{} [{}] | agent:{} | conn:{} | mode:{} |{} session:{} / {} | thoughts:{} | unread:{} | last:{}",
                thread.nick,
                state_label,
                thread.agent_id,
                connection,
                current_mode,
                extra,
                active_index + 1,
                app.agents.threads.len(),
                if app.agents.show_thoughts { "on" } else { "off" },
                thread.unread,
                last_label,
            )
        };
        let mut candidates = vec![(model.as_deref(), effort.as_deref())];
        if effort.is_some() {
            candidates.push((None, effort.as_deref()));
        }
        if model.is_some() {
            candidates.push((model.as_deref(), None));
        }
        candidates.push((None, None));
        // Keep the existing footer when the pane is narrow; otherwise add
        // model/effort, preferring effort when only one extra fits.
        let footer_text = candidates
            .into_iter()
            .map(|(model, effort)| make_footer(model, effort))
            .find(|text| text.width() <= footer_available)
            .unwrap_or_else(|| make_footer(None, None));
        let footer_line = Line::from(Span::styled(footer_text, footer_style));
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_AGENT_STATUS)),
            footer_area,
        );
        if usage_width == 0 {
            frame.render_widget(
                Paragraph::new(footer_line).style(Style::default().bg(theme::BG_AGENT_STATUS)),
                footer_area,
            );
        } else {
            // Split the row: the left footer truncates independently so the
            // context usage always stays visible at the rightmost edge, even
            // in narrow panes where the left text overflows.
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(usage_width)])
                .split(footer_area);
            frame.render_widget(Paragraph::new(footer_line), cols[0]);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    usage_label.to_string(),
                    Style::default().fg(theme::FG_AGENT_STATUS).bg(theme::BG_AGENT_STATUS),
                )))
                .style(Style::default().bg(theme::BG_AGENT_STATUS)),
                cols[1],
            );
        }
        agents_composer_line(app, thread, composer_area.width as usize)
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
            let command_hint = crate::ui::composer::agents_command_hint(&thread.draft);
            let snippet = crate::ui::composer::agents_composer_draft(
                &thread.draft,
                composer_area.width as usize,
                command_hint,
            );
            if let Some(snippet) = snippet {
                // The prompt bar shows a collapsed snippet; the caret sits at
                // the end of the displayed text.
                crate::ui::composer::DRAFT_PREFIX_WIDTH + ratatui::text::Span::raw(snippet).width()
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
}
