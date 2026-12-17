//! Compact agent status bar and hover-activated floating status overlay.

use std::borrow::Cow;

use super::*;
use crate::app::ThreadUiState;
use crate::app::agent_pane::{current_effort, current_model_id};

/// Snapshot of status fields for the active agent session.
pub(super) struct AgentStatusData<'a> {
    pub(super) nick: &'a str,
    pub(super) state: Cow<'a, str>,
    pub(super) is_active_state: bool,
    pub(super) agent_id: &'a str,
    pub(super) mode: String,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) session_index: usize,
    pub(super) session_total: usize,
    pub(super) conn_active: usize,
    pub(super) conn_max: usize,
    pub(super) conn_queued: usize,
    pub(super) show_thoughts: bool,
    pub(super) unread: usize,
    pub(super) last_turn_full: Option<String>,
    pub(super) usage: Option<&'a str>,
    pub(super) changes: Option<&'a crate::app::agent_pane::TurnChangesCache>,
    pub(super) changes_unavailable: bool,
}

impl<'a> AgentStatusData<'a> {
    pub(super) fn collect(app: &'a App, active_index: usize) -> Self {
        let thread = &app.agents.threads[active_index];
        let state: Cow<'a, str> = match thread.state {
            ThreadUiState::Starting => Cow::Borrowed("starting"),
            ThreadUiState::Ready => Cow::Borrowed("ready"),
            ThreadUiState::Queued => Cow::Borrowed("queued"),
            ThreadUiState::Running => Cow::Borrowed("running"),
            ThreadUiState::AwaitingPermission => Cow::Borrowed("awaiting permission"),
            ThreadUiState::AwaitingElicitation => Cow::Borrowed("awaiting elicitation"),
            ThreadUiState::Cancelling => Cow::Borrowed("cancelling"),
            ThreadUiState::PausedRecoverable => thread.pending_recovery.as_ref().map_or_else(
                || Cow::Borrowed("paused (recoverable)"),
                |pending| Cow::Owned(format!("paused (recoverable: {})", pending.info.fault)),
            ),
            ThreadUiState::Closed => Cow::Borrowed("closed"),
            ThreadUiState::Failed => Cow::Borrowed("failed"),
        };
        let is_active_state = matches!(
            thread.state,
            ThreadUiState::Queued
                | ThreadUiState::Running
                | ThreadUiState::AwaitingPermission
                | ThreadUiState::AwaitingElicitation
                | ThreadUiState::Cancelling
        );
        let mode = thread
            .host
            .current_mode()
            .map_or_else(|| String::from("unset"), |mode| mode.0.to_string());
        let agent_config =
            app.agents.host.as_ref().and_then(|host| host.manager.agent_config(&thread.agent_id));
        let (model, effort) = thread.host.with_config_options(|config_options| {
            (
                current_model_id(
                    config_options,
                    thread.current_model.as_deref(),
                    agent_config.as_ref(),
                ),
                current_effort(config_options, agent_config.as_ref()),
            )
        });
        let mut conn_active = 0usize;
        let mut conn_queued = 0usize;
        for candidate in &app.agents.threads {
            if candidate.agent_id != thread.agent_id {
                continue;
            }
            match candidate.state {
                ThreadUiState::Running
                | ThreadUiState::AwaitingPermission
                | ThreadUiState::AwaitingElicitation
                | ThreadUiState::Cancelling => conn_active += 1,
                ThreadUiState::Queued => conn_queued += 1,
                _ => {}
            }
        }

        Self {
            nick: &thread.nick,
            state,
            is_active_state,
            agent_id: &thread.agent_id,
            mode,
            model,
            effort,
            session_index: active_index + 1,
            session_total: app.agents.threads.len(),
            conn_active,
            conn_max: app.config.agents.max_concurrent_prompts,
            conn_queued,
            show_thoughts: app.agents.show_thoughts,
            unread: thread.unread,
            last_turn_full: thread.last_turn_metrics.as_ref().map(crate::app::turn_metrics_label),
            usage: thread.usage.as_deref(),
            changes: app.agents.turn_changes.cached(&thread.session_id),
            changes_unavailable: app.agents.turn_changes.is_unavailable(&thread.session_id),
        }
    }

    pub(super) fn connection_label(&self) -> String {
        if self.conn_queued == 0 {
            format!("{}/{}", self.conn_active, self.conn_max)
        } else {
            format!("{}/{} +{} queued", self.conn_active, self.conn_max, self.conn_queued)
        }
    }

    pub(super) fn session_label(&self) -> String {
        format!("{}/{}", self.session_index, self.session_total)
    }
}

/// Build the minimal single-line primary status bar text.
///
/// Keeps only high-signal essentials on the main row: `agent`, `[state]`,
/// `mode`, and (when space allows) `effort`, plus an actionable `conn` alert
/// only when prompts are queued. Context window size/limit renders
/// right-aligned beside this text. All secondary details (`nick`, `session:N/M`,
/// idle `conn:N/M`, `model`, `thoughts`, `unread`, `last`) live in the
/// hover-activated floating status bar.
pub(super) fn build_primary_footer_text(
    status: &AgentStatusData<'_>,
    available_width: usize,
) -> String {
    let mut core_parts = vec![
        format!("agent:{} [{}]", status.agent_id, status.state),
        format!("mode:{}", status.mode),
    ];
    if status.conn_queued > 0 {
        core_parts.push(format!("conn:{}", status.connection_label()));
    }
    let core = core_parts.join(" | ");

    if let Some(effort) = &status.effort {
        let with_effort = format!("{core} | effort:{effort}");
        if with_effort.width() <= available_width {
            return with_effort;
        }
    }

    core
}

/// Render the single-line agent status bar above the composer, keeping context
/// window usage pinned right-aligned even in narrow panes.
pub(super) fn render_agent_status_bar(
    frame: &mut ratatui::Frame<'_>,
    footer_area: Rect,
    status: &AgentStatusData<'_>,
) {
    let footer_style = if status.is_active_state {
        Style::default().fg(theme::FG_WARNING).bg(theme::BG_AGENT_STATUS)
    } else {
        Style::default().fg(theme::FG_AGENT_STATUS).bg(theme::BG_AGENT_STATUS)
    };
    let usage_label = status.usage.unwrap_or_default();
    let usage_width = usage_label.width().min(footer_area.width as usize) as u16;
    let footer_available = footer_area.width.saturating_sub(usage_width) as usize;
    let footer_text = build_primary_footer_text(status, footer_available);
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
}

/// Build the styled detail rows shown in the hover-activated floating bar.
pub(super) fn status_hover_lines(status: &AgentStatusData<'_>) -> Vec<Line<'static>> {
    let key_style = Style::default().fg(theme::FG_DIM).bg(theme::BG_PICKER);
    let val_style = Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER);
    let sep_style = Style::default().fg(theme::FG_SUBTLE).bg(theme::BG_PICKER);
    let warn_style = Style::default().fg(theme::FG_WARNING).bg(theme::BG_PICKER);
    let accent_style = Style::default().fg(theme::FG_KEY).bg(theme::BG_PICKER);

    let push_pair = |spans: &mut Vec<Span<'static>>, key: &str, value: String, style: Style| {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", sep_style));
        }
        spans.push(Span::styled(format!("{key}:"), key_style));
        spans.push(Span::styled(value, style));
    };

    let mut row1 = Vec::new();
    row1.push(Span::styled(status.nick.to_string(), val_style));
    push_pair(&mut row1, "session", status.session_label(), accent_style);
    push_pair(
        &mut row1,
        "conn",
        status.connection_label(),
        if status.conn_queued > 0 { warn_style } else { val_style },
    );
    if let Some(model) = &status.model {
        push_pair(&mut row1, "model", model.clone(), accent_style);
    }
    if let Some(effort) = &status.effort {
        push_pair(&mut row1, "effort", effort.clone(), val_style);
    }

    let mut row2 = Vec::new();
    push_pair(
        &mut row2,
        "thoughts",
        String::from(if status.show_thoughts { "on" } else { "off" }),
        val_style,
    );
    push_pair(
        &mut row2,
        "unread",
        status.unread.to_string(),
        if status.unread > 0 { warn_style } else { val_style },
    );
    push_pair(
        &mut row2,
        "last",
        status.last_turn_full.clone().unwrap_or_else(|| String::from("—")),
        val_style,
    );
    if let Some(usage) = status.usage {
        push_pair(&mut row2, "context", usage.to_string(), accent_style);
    }
    if let Some(changes) = status.changes {
        push_pair(&mut row2, "changes", changes.hover_label(), accent_style);
    } else if status.changes_unavailable {
        push_pair(&mut row2, "changes", String::from("unavailable"), warn_style);
    } else {
        push_pair(&mut row2, "changes", String::from("—"), val_style);
    }

    vec![Line::from(row1), Line::from(row2)]
}

/// Compute the floating status bar rectangle directly above `footer_area`.
pub(super) fn status_hover_rect(
    transcript_area: Rect,
    footer_area: Rect,
    lines: &[Line<'_>],
) -> Option<Rect> {
    if transcript_area.height < 3 || footer_area.width < 16 {
        return None;
    }
    let horizontal_margin: u16 = if footer_area.width >= 24 { 1 } else { 0 };
    let max_width = footer_area.width.saturating_sub(horizontal_margin * 2).max(16);
    let natural_width = lines.iter().map(|line| line.width()).max().unwrap_or(1).saturating_add(4); // 2 border + 2 horizontal padding
    let width = u16::try_from(natural_width).unwrap_or(max_width).min(max_width);
    let inner_width = usize::from(width.saturating_sub(4)).max(1);
    let wrapped_rows: usize = lines
        .iter()
        .map(|line| {
            let w = line.width().max(1);
            w.div_ceil(inner_width)
        })
        .sum();
    let max_height = transcript_area.height.min(8);
    let height =
        u16::try_from(wrapped_rows.saturating_add(2)).unwrap_or(max_height).min(max_height);
    if height < 3 {
        return None;
    }
    let y = footer_area.y.saturating_sub(height).max(transcript_area.y);
    let x = footer_area.x.saturating_add(horizontal_margin);
    Some(Rect { x, y, width, height })
}

/// Render the hover-activated floating status overlay directly above the
/// primary status bar.
pub(super) fn render_agent_status_hover_bar(
    frame: &mut ratatui::Frame<'_>,
    transcript_area: Rect,
    footer_area: Rect,
    status: &AgentStatusData<'_>,
) {
    let lines = status_hover_lines(status);
    let Some(rect) = status_hover_rect(transcript_area, footer_area, &lines) else {
        return;
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(Span::styled(
                        " status ",
                        Style::default().fg(theme::FG_KEY).bg(theme::BG_PICKER),
                    ))
                    .borders(Borders::ALL)
                    .padding(Padding::new(1, 1, 0, 0))
                    .border_style(Style::default().fg(theme::BORDER_PICKER))
                    .style(Style::default().bg(theme::BG_PICKER)),
            )
            .style(Style::default().fg(theme::FG_TEXT).bg(theme::BG_PICKER))
            .wrap(Wrap { trim: false }),
        rect,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_status<'a>() -> AgentStatusData<'a> {
        AgentStatusData {
            nick: "chat-1",
            state: Cow::Borrowed("ready"),
            is_active_state: false,
            agent_id: "opencode",
            mode: String::from("ask"),
            model: Some(String::from("claude-sonnet-4")),
            effort: Some(String::from("high")),
            session_index: 1,
            session_total: 1,
            conn_active: 0,
            conn_max: 4,
            conn_queued: 0,
            show_thoughts: true,
            unread: 0,
            last_turn_full: None,
            usage: Some("10k/100k tokens"),
            changes: None,
            changes_unavailable: false,
        }
    }

    #[test]
    fn primary_footer_keeps_only_essential_status_fields() {
        let mut status = sample_status();
        status.session_index = 2;
        status.session_total = 2;
        status.unread = 3;
        status.last_turn_full = Some(String::from("1.2s · 500 tokens (300 in / 200 out)"));

        let wide = build_primary_footer_text(&status, 140);
        assert_eq!(wide, "agent:opencode [ready] | mode:ask | effort:high");
        assert!(!wide.contains("conn:"), "idle conn belongs in hover bar: {wide}");
        assert!(!wide.contains("model:"), "long model id belongs in hover bar: {wide}");
        assert!(!wide.contains("session:"), "session counter belongs in hover bar: {wide}");
        assert!(!wide.contains("thoughts:"), "thoughts belongs in hover bar: {wide}");
        assert!(!wide.contains("unread:"), "unread belongs in hover bar: {wide}");
        assert!(!wide.contains("last:"), "last turn belongs in hover bar: {wide}");

        let narrow = build_primary_footer_text(&status, 36);
        assert_eq!(narrow, "agent:opencode [ready] | mode:ask");
    }

    #[test]
    fn primary_footer_surfaces_queued_connections_alert() {
        let mut status = sample_status();
        status.conn_active = 1;
        status.conn_max = 1;
        status.conn_queued = 2;

        let wide = build_primary_footer_text(&status, 140);
        assert_eq!(wide, "agent:opencode [ready] | mode:ask | conn:1/1 +2 queued | effort:high");

        let narrow = build_primary_footer_text(&status, 58);
        assert_eq!(narrow, "agent:opencode [ready] | mode:ask | conn:1/1 +2 queued");
    }

    #[test]
    fn hover_lines_carry_secondary_status_with_compact_counters() {
        let mut status = sample_status();
        status.session_index = 2;
        status.session_total = 2;
        status.last_turn_full = Some(String::from("3.2s · 8,431 tokens (6,120 in / 2,311 out)"));

        let text: String = status_hover_lines(&status)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("chat-1"), "{text}");
        assert!(text.contains("session:2/2"), "{text}");
        assert!(!text.contains("session:2 / 2"), "{text}");
        assert!(text.contains("conn:0/4"), "{text}");
        assert!(text.contains("model:claude-sonnet-4"), "{text}");
        assert!(text.contains("effort:high"), "{text}");
        assert!(text.contains("thoughts:on"), "{text}");
        assert!(text.contains("unread:0"), "{text}");
        assert!(text.contains("last:3.2s · 8,431 tokens (6,120 in / 2,311 out)"), "{text}");
        assert!(text.contains("context:10k/100k tokens"), "{text}");
        assert!(text.contains("changes:—"), "{text}");
    }

    #[test]
    fn hover_lines_show_cached_turn_change_stats_and_unavailable_state() {
        let response = ee_agent_protocol::SessionTurnDiffResponse::new("s-1", 4).files(vec![
            ee_agent_protocol::SessionTurnDiffFile::new(
                "a.rs",
                ee_agent_protocol::SessionTurnDiffChange::Modified,
                3,
                1,
            ),
            ee_agent_protocol::SessionTurnDiffFile::new(
                "new.rs",
                ee_agent_protocol::SessionTurnDiffChange::Added,
                5,
                0,
            ),
        ]);
        let cache = crate::app::agent_pane::TurnChangesCache::from_response_for_test(response);
        let mut status = sample_status();
        status.changes = Some(&cache);
        let text: String = status_hover_lines(&status)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("changes:2 files +8 -1"), "{text}");

        status.changes = None;
        status.changes_unavailable = true;
        let text: String = status_hover_lines(&status)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("changes:unavailable"), "{text}");
    }
}
