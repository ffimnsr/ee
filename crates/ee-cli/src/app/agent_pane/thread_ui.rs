//! Thread transcript model: `AgentThreadUi`, `TranscriptItem`, queued prompts.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use ee_agent_host::events::{RecoverableInfo, TurnMetrics};
use ee_agent_host::{AgentThread, EvidenceRevision, TurnEvidenceSummary};
use ee_agent_protocol::{AvailableCommand, ContentBlock};

use super::constants::AGENT_PROMPT_HISTORY_MAX;
use super::selection::TranscriptSelection;

// ── Transcript model ─────────────────────────────────────────────────────────

/// How a chat message line is attributed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum MessageRenderKind {
    User,
    Assistant,
    Thought,
}

/// Stable local identifier for reasoning and tool calls from one agent turn.
pub(crate) type ResponseGroupId = u64;

/// One locally queued follow-up. It is never an ACP-side queue: EE dispatches
/// it only after current turn reaches a terminal ready state.
#[derive(Debug, Clone)]
pub(crate) struct QueuedPrompt {
    pub(crate) text: String,
    /// One-turn snapshots travel with their queued prompt and never enter
    /// transcript, export, history, or another session.
    pub(crate) next_prompt_context_files: Vec<AgentContextFile>,
}

/// Frontend handoff request for editing one draft outside the TUI. The terminal
/// owning loop consumes it; this pane never spawns an interactive process.
#[derive(Debug, Clone)]
pub(crate) struct ExternalEditorRequest {
    pub(crate) session_id: Option<String>,
    pub(crate) draft: String,
}

/// One line in the IRC-style scrollback.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum TranscriptItem {
    /// A chat message with a nick column.
    Message {
        nick: String,
        text: String,
        kind: MessageRenderKind,
        message_id: Option<String>,
        response_group: Option<ResponseGroupId>,
        at: SystemTime,
    },
    /// IRC-style tool notice (`* title [status]`).
    ToolCall {
        id: String,
        title: String,
        status: String,
        detail: String,
        response_group: ResponseGroupId,
        at: SystemTime,
    },
    /// A permission request shown in the transcript.
    Permission {
        title: String,
        options: Vec<String>,
        /// Defaulted for documents written before Phase 2, which persisted
        /// permission items without a preview member.
        #[serde(default = "legacy_permission_preview")]
        preview: crate::app::agent_bridge::AgentPermissionPreview,
        at: SystemTime,
    },
    /// An elicitation request shown in the transcript.
    Elicitation {
        agent: String,
        message: String,
        url: Option<String>,
        url_host: Option<String>,
        at: SystemTime,
    },
    /// `-!-` system notice. Automatic turn chatter (trust decisions, client
    /// requests, native file dispatch) carries the active response group so it
    /// hides with the rest of the turn; lifecycle notices stay global.
    System {
        text: String,
        /// Defaulted for journals written before grouped notices existed.
        #[serde(default)]
        response_group: Option<ResponseGroupId>,
        at: SystemTime,
    },
    /// `-!-` stderr/debug line.
    Stderr { text: String, at: SystemTime },
}

/// Serde default for permission items persisted before the `preview` member
/// existed: `Unverifiable` claims nothing, so an old transcript line never
/// renders as ee-verified or heuristically aligned after a restore.
fn legacy_permission_preview() -> crate::app::agent_bridge::AgentPermissionPreview {
    crate::app::agent_bridge::AgentPermissionPreview::Unverifiable
}

/// Thread lifecycle state shown in the channel list and footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadUiState {
    Starting,
    Ready,
    Queued,
    Running,
    AwaitingPermission,
    AwaitingElicitation,
    Cancelling,
    PausedRecoverable,
    Closed,
    Failed,
}

/// A paused turn awaiting a resume/discard decision.
#[derive(Debug, Clone)]
pub(crate) struct PendingRecovery {
    /// Structured payload from the agent's JSON-RPC error `data`.
    pub(crate) info: RecoverableInfo,
    /// The prompt blocks the paused turn was started with, re-sent verbatim
    /// on Resume.
    pub(crate) prompt: Vec<ContentBlock>,
}

/// Immutable user-selected context snapshot for one agent session.
#[derive(Debug, Clone)]
pub(crate) struct AgentContextFile {
    /// Canonical absolute path, used only for replacement within this session.
    pub(crate) path: PathBuf,
    /// Canonical primary-workspace-relative path shown to user and agent.
    pub(crate) relative_path: String,
    /// Redacted file content captured at attachment time.
    pub(crate) content: String,
}

/// Shape of transcript mutations since the UI last reconciled its render cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TranscriptChange {
    #[default]
    Clean,
    /// One existing item changed in place at this index.
    Item(usize),
    /// One or more items were appended without touching earlier items.
    Append,
    /// Remove, clear, or mixed mutations: reconcile from scratch.
    Full,
}

/// One open agent session thread (IRC channel equivalent).
#[derive(Debug)]
pub(crate) struct AgentThreadUi {
    /// Stable per-pane channel number (used by tests and channel rendering).
    #[allow(dead_code)]
    pub(crate) index: usize,
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    /// Parent session for locally seeded forks. Never sent as an ACP mutation.
    pub(crate) fork_parent_session_id: Option<String>,
    /// Nick shown in the transcript (`you` is reserved for the user).
    pub(crate) nick: String,
    pub(crate) display_name: String,
    pub(crate) state: ThreadUiState,
    /// Unread messages since the thread was last focused.
    pub(crate) unread: usize,
    /// Activity marker: new content arrived while unfocused.
    pub(crate) activity: bool,
    /// Host handle for prompts, cancels, and permission responses.
    pub(crate) host: AgentThread,
    pub(crate) transcript: Vec<TranscriptItem>,
    /// Monotonic revision bumped on every transcript mutation so the render
    /// cache never has to re-hash unchanged frames.
    pub(crate) transcript_revision: Cell<u64>,
    /// Coalesced description of mutations since the render cache last read.
    pub(crate) transcript_change: Cell<TranscriptChange>,
    /// True while a transcript loaded from the durable journal should ignore
    /// the bounded ACP `session/load` replay, so the journal stays
    /// authoritative at restore time. Cleared when a user turn starts, because
    /// chunks for that turn are live transcript rather than replay.
    pub(crate) transcript_archive_loaded: bool,
    /// Index of the optimistic `you` message waiting for the agent echo.
    pub(crate) optimistic_message: Option<usize>,
    /// Per-thread composer draft (preserved across switches).
    pub(crate) draft: String,
    /// Composer caret position in chars (0 = start, `draft.len()` in chars =
    /// end). Word/char movement and insert/backspace operate relative to it.
    pub(crate) draft_cursor: usize,
    /// Submitted plain prompt text. Context snapshots are intentionally absent.
    pub(crate) prompt_history: Vec<String>,
    /// Selected history item while navigating/searching.
    pub(crate) prompt_history_cursor: Option<usize>,
    /// Draft preserved before history navigation so Down can restore it.
    pub(crate) prompt_history_restore_draft: Option<String>,
    /// Local follow-ups waiting for current agent turn to finish.
    pub(crate) queued_prompts: VecDeque<QueuedPrompt>,
    /// Explicit user stash for a long composer draft. Session-local only.
    pub(crate) stashed_draft: Option<String>,
    /// Scrollback mode suppresses response-group UI and shows safe tool detail.
    pub(crate) transcript_raw: bool,
    /// Show sanitized tool summaries for every response group.
    pub(crate) transcript_detail: bool,
    /// Visual-row offset from the top of rendered transcript.
    pub(crate) scroll: usize,
    /// When true new content keeps the view pinned to the newest line.
    pub(crate) stick_to_bottom: bool,
    /// Maximum scroll offset from the last transcript render. Scroll input
    /// reuses it instead of re-rendering every item on each wheel event.
    pub(crate) last_scroll_max: Cell<Option<usize>>,
    /// Rendered usage summary (tokens / cost) from the latest update.
    pub(crate) usage: Option<String>,
    /// Model selected through `session/set_model` on this connection. Agents
    /// without an advertised model config option never echo the switch back
    /// over ACP, so the pane remembers it until reconnect.
    pub(crate) current_model: Option<String>,
    /// Stop reason of the last completed turn.
    pub(crate) stop_reason: Option<String>,
    /// When the current turn started (live elapsed rendering while running).
    pub(crate) turn_started_at: Option<Instant>,
    /// Metrics of completed turns, keyed by their response group.
    pub(crate) turn_metrics: BTreeMap<ResponseGroupId, TurnMetrics>,
    /// Metrics of the most recent completed turn (footer rendering).
    pub(crate) last_turn_metrics: Option<TurnMetrics>,
    /// Host-derived completion state; distinct from ACP `stopReason`.
    pub(crate) terminal_evidence: Option<TurnEvidenceSummary>,
    /// Current turn's agent-written paths and aggregate evidence revision.
    /// Remains pane-local; host evidence stores only redacted opaque ids.
    pub(crate) verification_paths: Vec<PathBuf>,
    pub(crate) verification_revision: Option<EvidenceRevision>,
    /// Active local group for the currently streaming agent turn.
    pub(crate) active_response_group: Option<ResponseGroupId>,
    /// Whether the active group already produced an assistant response. The
    /// next thought/tool starts a new group so each agent response keeps its
    /// own reasoning and tool detail.
    pub(crate) active_response_group_answered: bool,
    /// Assistant message id that last answered the active group, so streaming
    /// chunks of the same message stay in one group.
    pub(crate) active_response_message_id: Option<Option<String>>,
    /// Response groups created during the current turn; they collapse together
    /// when the turn finishes.
    pub(crate) turn_response_groups: Vec<ResponseGroupId>,
    /// Next response-group identifier for this thread.
    pub(crate) next_response_group: ResponseGroupId,
    /// Response group selected for keyboard collapse control.
    pub(crate) selected_response_group: Option<ResponseGroupId>,
    /// Active transcript selection: keyboard block (Ctrl-Up/Ctrl-Down) or a
    /// live mouse drag range. One slot so render and copy always agree.
    pub(crate) selection: Option<TranscriptSelection>,
    /// Render width captured when a mouse range begins; copy reuses it so
    /// display columns map back to the same wrapped rows the user saw.
    pub(crate) selection_width: usize,
    /// Response groups whose reasoning and tools are hidden.
    pub(crate) collapsed_response_groups: BTreeSet<ResponseGroupId>,
    /// While a restored or reconnected transcript is still arriving, every
    /// newly created response group starts collapsed. Cleared when the next
    /// user turn begins.
    pub(crate) collapse_incoming_response_groups: bool,
    /// Response groups whose tool input/output detail is expanded.
    pub(crate) expanded_tool_details: BTreeSet<ResponseGroupId>,
    /// Per-tool detail overrides: response group -> tool-call id -> expanded.
    /// Mouse clicks set these so one row can be toggled without affecting its
    /// siblings; group-wide Ctrl-E clears them.
    pub(crate) tool_detail_overrides: BTreeMap<ResponseGroupId, BTreeMap<String, bool>>,
    /// Latest agent plan snapshot, rendered in a modal instead of scrollback.
    pub(crate) current_plan: Vec<(String, char)>,
    /// Whether the user has opened the current plan modal.
    pub(crate) plan_modal_open: bool,
    /// Floating prompt-editor snapshot: the draft at open time, kept so Esc
    /// can cancel cleanly. `None` means the prompt editor is closed.
    pub(crate) prompt_editor_snapshot: Option<String>,
    /// Last turn error, when any.
    pub(crate) last_error: Option<String>,
    /// Paused turn awaiting resume/discard, when the agent reported a
    /// recoverable interruption.
    pub(crate) pending_recovery: Option<PendingRecovery>,
    /// Prompt blocks of the most recent turn, kept for resume until the turn
    /// reaches a terminal state.
    pub(crate) last_prompt: Option<Vec<ContentBlock>>,
    /// Explicit, bounded file snapshots included with future turns in this session.
    pub(crate) context_files: Vec<AgentContextFile>,
    /// Bounded file snapshots attached to only next submitted prompt.
    /// Never persisted, exported, or copied to child sessions.
    pub(crate) next_prompt_context_files: Vec<AgentContextFile>,
    /// Slash commands currently advertised by the agent.
    pub(crate) available_commands: Vec<AvailableCommand>,
    /// User-selected local name, persisted with the reconnect record.
    pub(crate) session_name: Option<String>,
    /// Session title from `session_info_update`, when present.
    pub(crate) session_title: Option<String>,
    /// Session metadata timestamp from `session_info_update`, when present.
    pub(crate) session_updated_at: Option<String>,
}

impl AgentThreadUi {
    pub(crate) fn transcript_revision(&self) -> u64 {
        self.transcript_revision.get()
    }

    pub(crate) fn take_transcript_change(&self) -> TranscriptChange {
        self.transcript_change.replace(TranscriptChange::Clean)
    }

    fn record_transcript_change(&self, change: TranscriptChange) {
        self.transcript_revision.set(self.transcript_revision.get().wrapping_add(1));
        let merged = match (self.transcript_change.get(), change) {
            (TranscriptChange::Clean, next) => next,
            (TranscriptChange::Append, TranscriptChange::Append) => TranscriptChange::Append,
            (TranscriptChange::Item(previous), TranscriptChange::Item(current))
                if previous == current =>
            {
                TranscriptChange::Item(current)
            }
            _ => TranscriptChange::Full,
        };
        self.transcript_change.set(merged);
    }

    pub(crate) fn mark_transcript_item_changed(&mut self, index: usize) {
        self.record_transcript_change(TranscriptChange::Item(index));
    }

    pub(crate) fn mark_transcript_appended(&mut self) {
        self.record_transcript_change(TranscriptChange::Append);
    }

    pub(crate) fn mark_transcript_changed(&mut self) {
        self.record_transcript_change(TranscriptChange::Full);
    }

    /// Transcript chat messages as `(nick, text)` pairs, in stream order.
    /// (test assertion surface; the renderer walks the raw transcript)
    #[allow(dead_code)]
    pub(crate) fn message_pairs(&self) -> Vec<(String, String)> {
        self.transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Message { nick, text, .. } => Some((nick.clone(), text.clone())),
                _ => None,
            })
            .collect()
    }

    /// System notices in transcript order.
    #[allow(dead_code)]
    pub(crate) fn system_notices(&self) -> Vec<String> {
        self.transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::System { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Tool call notices in transcript order.
    #[allow(dead_code)]
    pub(crate) fn tool_notices(&self) -> Vec<(String, String)> {
        self.transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::ToolCall { title, status, .. } => {
                    Some((title.clone(), status.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Plan markers in transcript order (`content`, `marker`).
    #[allow(dead_code)]
    pub(crate) fn plan_entries(&self) -> Vec<(String, char)> {
        self.current_plan.clone()
    }

    /// Moves within transcript visual rows, clamped to rendered scroll bounds.
    pub(crate) fn scroll_by(&mut self, delta: isize, max_scroll: usize) {
        // While pinned to the bottom the rendered window follows `max_scroll`,
        // so `scroll` can be stale (often 0). Start an upward step from the
        // row actually on screen instead of jumping to that stale offset.
        let base = if self.stick_to_bottom { max_scroll } else { self.scroll.min(max_scroll) };
        self.scroll = (base as isize + delta).clamp(0, max_scroll as isize) as usize;
        // Keep the user's explicit upward-scroll intent even when transcript
        // currently fits viewport; later streamed rows must not pull view down.
        self.stick_to_bottom = delta >= 0 && self.scroll == max_scroll;
    }

    /// Moves to a transcript visual row, clamped to rendered scroll bounds.
    pub(crate) fn scroll_to(&mut self, offset: usize, max_scroll: usize) {
        self.scroll = offset.min(max_scroll);
        self.stick_to_bottom = self.scroll == max_scroll;
    }

    /// Slash command names currently advertised by the agent.
    #[allow(dead_code)]
    pub(crate) fn command_names(&self) -> Vec<String> {
        self.available_commands.iter().map(|command| command.name.clone()).collect()
    }

    /// Appends a message item, merging chunks that continue the same message.
    ///
    /// A `User` chunk arriving while an optimistic `you` message is pending
    /// replaces that optimistic item (the agent echo of the user's prompt).
    pub(super) fn push_message(
        &mut self,
        nick: &str,
        text: &str,
        kind: MessageRenderKind,
        message_id: Option<String>,
        response_group: Option<ResponseGroupId>,
    ) {
        if text.trim().is_empty() {
            return;
        }
        self.last_scroll_max.set(None);
        if kind == MessageRenderKind::User
            && let Some(index) = self.optimistic_message.take()
            && let Some(TranscriptItem::Message { text: target, .. }) =
                self.transcript.get_mut(index)
        {
            *target = text.to_string();
            self.mark_transcript_item_changed(index);
            return;
        }
        if let Some(message_id) = message_id.as_ref() {
            let merge_index = self.transcript.iter().rposition(|item| {
                matches!(
                    item,
                    TranscriptItem::Message {
                        kind: existing_kind,
                        message_id: Some(existing_id),
                        response_group: existing_response_group,
                        ..
                    } if *existing_kind == kind
                        && existing_id == message_id
                        && *existing_response_group == response_group
                )
            });
            if let Some(index) = merge_index
                && let Some(TranscriptItem::Message { text: target, .. }) =
                    self.transcript.get_mut(index)
            {
                target.push_str(text);
                self.mark_transcript_item_changed(index);
                return;
            }
        } else if kind != MessageRenderKind::User
            && self.transcript.last().is_some_and(|item| {
                matches!(
                    item,
                    TranscriptItem::Message {
                        kind: existing_kind,
                        message_id: None,
                        ..
                    } if *existing_kind == kind
                )
            })
        {
            // Id-less merge applies only to streamed assistant/thought chunks.
            // User prompts are always distinct turns: merging them would
            // concatenate separate prompts into one message.
            let index = self.transcript.len() - 1;
            if let Some(TranscriptItem::Message { text: target, .. }) =
                self.transcript.get_mut(index)
            {
                target.push_str(text);
                self.mark_transcript_item_changed(index);
                return;
            }
        }
        self.transcript.push(TranscriptItem::Message {
            nick: nick.to_string(),
            text: text.to_string(),
            kind,
            message_id,
            response_group,
            at: SystemTime::now(),
        });
        self.mark_transcript_appended();
    }

    /// Replaces or clears one whole message by id (v2 upsert semantics).
    ///
    /// The UI previously kept the first chunk-accumulated text because the
    /// v1 chunk pipeline is append-only; this syncs the authoritative
    /// replacement so a whole-message update cannot duplicate or strand text.
    pub(crate) fn sync_whole_message(
        &mut self,
        nick: &str,
        kind: MessageRenderKind,
        message_id: &str,
        text: Option<String>,
        response_group: Option<ResponseGroupId>,
    ) {
        self.last_scroll_max.set(None);
        let position = self
            .transcript
            .iter()
            .rposition(|item| {
                matches!(
                    item,
                    TranscriptItem::Message {
                        kind: existing_kind,
                        message_id: Some(existing_id),
                        ..
                    } if *existing_kind == kind && existing_id == message_id
                )
            })
            .or_else(|| {
                if kind != MessageRenderKind::User {
                    return None;
                }
                self.transcript.iter().rposition(|item| {
                    matches!(
                        item,
                        TranscriptItem::Message {
                            kind: MessageRenderKind::User,
                            message_id: None,
                            ..
                        }
                    )
                })
            });
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            if let Some(position) = position {
                self.transcript.remove(position);
                self.mark_transcript_changed();
            }
            return;
        };
        if let Some(position) = position
            && let Some(TranscriptItem::Message { text: target, message_id: target_id, .. }) =
                self.transcript.get_mut(position)
        {
            *target = text;
            if target_id.is_none() {
                *target_id = Some(message_id.to_string());
            }
            self.mark_transcript_item_changed(position);
            return;
        }
        self.transcript.push(TranscriptItem::Message {
            nick: nick.to_string(),
            text,
            kind,
            message_id: Some(message_id.to_string()),
            response_group,
            at: SystemTime::now(),
        });
        self.mark_transcript_appended();
    }

    /// Upserts a tool call notice by id.
    pub(super) fn push_tool_call(
        &mut self,
        id: &str,
        title: &str,
        status: &str,
        detail: &str,
        response_group: ResponseGroupId,
    ) {
        self.last_scroll_max.set(None);
        let existing = self.transcript.iter().position(
            |item| matches!(item, TranscriptItem::ToolCall { id: existing, .. } if existing == id),
        );
        if let Some(index) = existing
            && let Some(TranscriptItem::ToolCall {
                title: existing_title,
                status: existing_status,
                detail: existing_detail,
                ..
            }) = self.transcript.get_mut(index)
        {
            if !title.is_empty() {
                *existing_title = title.to_string();
            }
            if !status.is_empty() {
                *existing_status = status.to_string();
            }
            if !detail.is_empty() {
                *existing_detail = detail.to_string();
            }
            self.mark_transcript_item_changed(index);
            return;
        }
        self.transcript.push(TranscriptItem::ToolCall {
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            detail: detail.to_string(),
            response_group,
            at: SystemTime::now(),
        });
        self.mark_transcript_appended();
    }

    pub(super) fn ensure_response_group(&mut self) -> ResponseGroupId {
        if let Some(group) = self.active_response_group {
            return group;
        }

        let group = self.next_response_group;
        self.next_response_group += 1;
        self.active_response_group = Some(group);
        self.active_response_group_answered = false;
        self.active_response_message_id = None;
        self.turn_response_groups.push(group);
        self.selected_response_group = Some(group);
        self.clear_block_selection();
        if self.collapse_incoming_response_groups {
            self.collapsed_response_groups.insert(group);
        }
        group
    }

    /// Existing group for an assistant/thought message id inside the current
    /// turn. Late chunks or whole-message syncs for a message that already
    /// belongs to a group must reuse that group instead of re-marking the
    /// currently active one. Message ids are provider-scoped and can repeat in
    /// later turns, so older groups never match.
    pub(super) fn response_group_for_message(
        &self,
        kind: MessageRenderKind,
        message_id: Option<&str>,
    ) -> Option<ResponseGroupId> {
        let message_id = message_id?;
        self.transcript.iter().find_map(|item| match item {
            TranscriptItem::Message {
                kind: existing_kind,
                message_id: Some(existing_id),
                response_group: Some(group),
                ..
            } if *existing_kind == kind
                && existing_id == message_id
                && self.turn_response_groups.contains(group) =>
            {
                Some(*group)
            }
            _ => None,
        })
    }

    /// Group for a reasoning/tool/system row. A row that arrives after the
    /// group's assistant response belongs to the next response.
    pub(super) fn ensure_response_group_for_detail(&mut self) -> ResponseGroupId {
        if self.active_response_group_answered {
            self.active_response_group = None;
        }
        self.ensure_response_group()
    }

    /// Group for an assistant message. Streaming chunks of the same message id
    /// stay together; a new response after an answer starts a new group.
    pub(super) fn ensure_response_group_for_assistant(
        &mut self,
        message_id: Option<&str>,
    ) -> ResponseGroupId {
        let same_message = self.active_response_group.is_some()
            && match (&self.active_response_message_id, message_id) {
                (Some(Some(previous)), Some(current)) => previous == current,
                (Some(None), None) => true,
                _ => false,
            };
        if self.active_response_group_answered && !same_message {
            self.active_response_group = None;
        }
        let group = self.ensure_response_group();
        self.active_response_group_answered = true;
        self.active_response_message_id = Some(message_id.map(str::to_string));
        group
    }

    /// Collapses every response group from the finished turn and returns the
    /// group that finished (for attaching per-turn metrics).
    pub(super) fn finish_response_group(&mut self) -> Option<ResponseGroupId> {
        let group = self.active_response_group.take();
        self.collapsed_response_groups.extend(self.turn_response_groups.drain(..));
        self.active_response_group_answered = false;
        self.active_response_message_id = None;
        self.last_scroll_max.set(None);
        group
    }

    /// Records the metrics of the just-finished turn against its response
    /// group, then collapses the group.
    pub(super) fn record_turn_metrics(&mut self, metrics: TurnMetrics) {
        if let Some(group) = self.finish_response_group() {
            self.turn_metrics.insert(group, metrics.clone());
        }
        self.last_turn_metrics = Some(metrics);
    }

    pub(super) fn response_group_for_tool_call(&mut self, tool_call_id: &str) -> ResponseGroupId {
        self.transcript
            .iter()
            .find_map(|item| match item {
                TranscriptItem::ToolCall { id, response_group, .. } if id == tool_call_id => {
                    Some(*response_group)
                }
                _ => None,
            })
            .unwrap_or_else(|| self.ensure_response_group_for_detail())
    }

    pub(crate) fn response_group_ids(&self) -> Vec<ResponseGroupId> {
        self.transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Message {
                    kind: MessageRenderKind::Thought,
                    response_group,
                    ..
                } => *response_group,
                TranscriptItem::ToolCall { response_group, .. } => Some(*response_group),
                TranscriptItem::System { response_group, .. } => *response_group,
                _ => None,
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Whether one tool call's input/output detail is visible. Raw transcript
    /// and detail modes always show it; otherwise a per-tool override wins over
    /// the group-wide expansion flag.
    pub(crate) fn tool_call_detail_visible(
        &self,
        group: ResponseGroupId,
        tool_call_id: &str,
    ) -> bool {
        if self.transcript_raw || self.transcript_detail {
            return true;
        }
        self.tool_detail_overrides
            .get(&group)
            .and_then(|overrides| overrides.get(tool_call_id))
            .copied()
            .unwrap_or_else(|| self.expanded_tool_details.contains(&group))
    }

    /// Toggles detail for one tool call without changing its siblings.
    pub(crate) fn toggle_tool_call_detail(&mut self, group: ResponseGroupId, tool_call_id: &str) {
        if !self.response_group_ids().contains(&group) {
            return;
        }
        let expanded = !self.tool_call_detail_visible(group, tool_call_id);
        self.tool_detail_overrides
            .entry(group)
            .or_default()
            .insert(tool_call_id.to_string(), expanded);
        self.last_scroll_max.set(None);
    }

    /// Collapses every response group currently in the transcript and keeps
    /// groups created by late load-replay chunks collapsed as well. Restored
    /// sessions start compact instead of replaying all reasoning and tool
    /// rows that the user had already finished reading.
    pub(super) fn collapse_restored_response_groups(&mut self) {
        self.last_scroll_max.set(None);
        self.collapse_incoming_response_groups = true;
        self.collapsed_response_groups = self.response_group_ids().into_iter().collect();
    }

    /// Whether any transcript item still belongs to `group`. Used to reject a
    /// stale selection before forking from it.
    pub(crate) fn has_response_group(&self, group: ResponseGroupId) -> bool {
        self.transcript.iter().any(|item| match item {
            TranscriptItem::Message { response_group: Some(item_group), .. } => {
                *item_group == group
            }
            TranscriptItem::ToolCall { response_group: item_group, .. } => *item_group == group,
            TranscriptItem::System { response_group: Some(item_group), .. } => *item_group == group,
            _ => false,
        })
    }

    /// Completed assistant response groups, oldest first, excluding the group
    /// still streaming. Shared numbering source for `/copy [N]` and fork
    /// cutoffs (both count positions most-recent-first).
    pub(crate) fn completed_assistant_response_groups(&self) -> Vec<ResponseGroupId> {
        let mut groups = BTreeSet::new();
        for item in &self.transcript {
            if let TranscriptItem::Message {
                kind: MessageRenderKind::Assistant,
                response_group: Some(group),
                ..
            } = item
                && self.active_response_group != Some(*group)
            {
                groups.insert(*group);
            }
        }
        groups.into_iter().collect()
    }

    /// Visible final assistant text for one completed response group.
    pub(crate) fn assistant_response_text(&self, group: ResponseGroupId) -> String {
        self.transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Message {
                    text,
                    kind: MessageRenderKind::Assistant,
                    response_group: Some(item_group),
                    ..
                } if *item_group == group => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn response_group_counts(&self, group: ResponseGroupId) -> (usize, usize) {
        self.transcript.iter().fold((0, 0), |(thoughts, tools), item| match item {
            TranscriptItem::Message {
                kind: MessageRenderKind::Thought,
                response_group: Some(item_group),
                ..
            } if *item_group == group => (thoughts + 1, tools),
            TranscriptItem::ToolCall { response_group, .. } if *response_group == group => {
                (thoughts, tools + 1)
            }
            _ => (thoughts, tools),
        })
    }

    pub(crate) fn response_group_for_item(&self, item: &TranscriptItem) -> Option<ResponseGroupId> {
        match item {
            TranscriptItem::Message {
                kind: MessageRenderKind::Thought, response_group, ..
            } => *response_group,
            TranscriptItem::ToolCall { response_group, .. } => Some(*response_group),
            TranscriptItem::System { response_group, .. } => *response_group,
            _ => None,
        }
    }

    /// Replaces the plan snapshot wholesale (ACP plans are complete snapshots).
    pub(super) fn replace_plan(&mut self, entries: Vec<(String, char)>) {
        self.current_plan = entries;
    }

    /// Appends a global system notice.
    pub(crate) fn push_system(&mut self, text: impl Into<String>) {
        self.last_scroll_max.set(None);
        self.transcript.push(TranscriptItem::System {
            text: text.into(),
            response_group: None,
            at: SystemTime::now(),
        });
        self.mark_transcript_appended();
    }

    /// Appends an automatic turn notice inside the active response group.
    ///
    /// Trust decisions, client requests, and native dispatch are turn detail:
    /// collapsing the group hides them with the reasoning and tool rows. Falls
    /// back to a global notice outside a turn.
    pub(crate) fn push_turn_notice(&mut self, text: impl Into<String>) {
        self.last_scroll_max.set(None);
        self.transcript.push(TranscriptItem::System {
            text: text.into(),
            response_group: self.active_response_group,
            at: SystemTime::now(),
        });
        self.mark_transcript_appended();
    }
}

// ── Composer draft editing ───────────────────────────────────────────────────

/// Byte offset in `text` for the `char_index`-th char (clamped to the end).
fn draft_char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices().nth(char_index).map(|(index, _)| index).unwrap_or(text.len())
}

fn draft_char_count(text: &str) -> usize {
    text.chars().count()
}

/// Char index of the start of the word before `cursor` (skips whitespace).
fn draft_word_start_left(text: &str, cursor: usize) -> usize {
    let mut index = cursor;
    while index > 0
        && text[..draft_char_to_byte(text, index)]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace)
    {
        index -= 1;
    }
    while index > 0 {
        let Some(previous) = text[..draft_char_to_byte(text, index)].chars().next_back() else {
            break;
        };
        if previous.is_whitespace() {
            break;
        }
        index -= 1;
    }
    index
}

/// Char index just past the next word after `cursor`. From the middle of a
/// word it lands at the word end; from whitespace it lands at the start of
/// the next word.
fn draft_word_end_right(text: &str, cursor: usize) -> usize {
    let mut index = cursor;
    let count = draft_char_count(text);
    let at_word = index < count
        && !text[draft_char_to_byte(text, index)..].chars().next().is_some_and(char::is_whitespace);
    if at_word {
        while index < count
            && !text[draft_char_to_byte(text, index)..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace)
        {
            index += 1;
        }
    } else {
        while index < count
            && text[draft_char_to_byte(text, index)..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace)
        {
            index += 1;
        }
    }
    index
}

impl AgentThreadUi {
    /// Byte offset of the composer caret in the draft string.
    pub(crate) fn draft_byte_at_cursor(&self) -> usize {
        draft_char_to_byte(&self.draft, self.draft_cursor)
    }

    /// Inserts text at the caret and advances it.
    pub(crate) fn draft_insert_at_cursor(&mut self, text: &str) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.insert_str(byte, text);
        self.draft_cursor += text.chars().count();
    }

    /// Removes the char before the caret.
    pub(crate) fn draft_backspace_at_cursor(&mut self) {
        if self.draft_cursor == 0 {
            return;
        }
        let start = draft_char_to_byte(&self.draft, self.draft_cursor - 1);
        let end = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.drain(start..end);
        self.draft_cursor -= 1;
    }

    /// Removes the char at the caret (forward delete); the caret stays put.
    pub(crate) fn draft_delete_forward_at_cursor(&mut self) {
        let count = draft_char_count(&self.draft);
        if self.draft_cursor >= count {
            return;
        }
        let start = draft_char_to_byte(&self.draft, self.draft_cursor);
        let end = draft_char_to_byte(&self.draft, self.draft_cursor + 1);
        self.draft.drain(start..end);
    }

    /// Moves the caret one char; clamps at the draft edges.
    pub(crate) fn draft_cursor_move(&mut self, delta: isize) {
        let count = draft_char_count(&self.draft);
        self.draft_cursor = (self.draft_cursor as isize + delta).clamp(0, count as isize) as usize;
    }

    /// Moves the caret to the previous/next word boundary.
    pub(crate) fn draft_cursor_move_word(&mut self, delta: isize) {
        if delta < 0 {
            self.draft_cursor = draft_word_start_left(&self.draft, self.draft_cursor);
        } else {
            self.draft_cursor = draft_word_end_right(&self.draft, self.draft_cursor);
        }
    }

    /// Deletes the word before the caret.
    pub(crate) fn draft_delete_word_backward(&mut self) {
        let start = draft_word_start_left(&self.draft, self.draft_cursor);
        if start == self.draft_cursor {
            return;
        }
        let end = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.drain(start..end);
        self.draft_cursor = start;
    }

    /// Pins the caret to the end (used after whole-draft replacements such as
    /// history navigation, stash/restore, and mention completion).
    pub(crate) fn draft_cursor_to_end(&mut self) {
        self.draft_cursor = draft_char_count(&self.draft);
    }

    /// Moves the caret to the start of the current line.
    pub(crate) fn draft_cursor_line_start(&mut self) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        let line_start = self.draft[..byte].rfind('\n').map_or(0, |index| index + 1);
        self.draft_cursor = self.draft[..line_start].chars().count();
    }

    /// Moves the caret to the end of the current line.
    pub(crate) fn draft_cursor_line_end(&mut self) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        let line_end = self.draft[byte..].find('\n').map_or(self.draft.len(), |index| byte + index);
        self.draft_cursor = self.draft[..line_end].chars().count();
    }
}

impl AgentThreadUi {
    /// Appends a stderr/debug line. The full transcript is retained; the
    /// durable journal is responsible for bounding disk growth by rotation.
    pub(super) fn push_stderr(&mut self, line: impl Into<String>) {
        self.last_scroll_max.set(None);
        self.transcript.push(TranscriptItem::Stderr { text: line.into(), at: SystemTime::now() });
        self.mark_transcript_appended();
    }

    pub(super) fn clear_transcript_state(&mut self) {
        self.last_scroll_max.set(None);
        self.transcript.clear();
        self.mark_transcript_changed();
        self.optimistic_message = None;
        self.scroll = 0;
        self.stick_to_bottom = true;
        self.active_response_group = None;
        self.active_response_group_answered = false;
        self.active_response_message_id = None;
        self.turn_response_groups.clear();
        self.next_response_group = 1;
        self.selected_response_group = None;
        self.selection = None;
        self.selection_width = 0;
        self.collapsed_response_groups.clear();
        self.expanded_tool_details.clear();
        self.tool_detail_overrides.clear();
        self.turn_metrics.clear();
        self.last_turn_metrics = None;
    }

    pub(super) fn record_prompt_history(&mut self, prompt: &str) {
        self.prompt_history_cursor = None;
        self.prompt_history_restore_draft = None;
        if self.prompt_history.last().is_some_and(|previous| previous == prompt) {
            return;
        }
        self.prompt_history.push(prompt.to_string());
        if self.prompt_history.len() > AGENT_PROMPT_HISTORY_MAX {
            self.prompt_history.remove(0);
        }
    }

    pub(crate) fn response_group_change_summary(&self, group: ResponseGroupId) -> Option<String> {
        let mut paths = Vec::new();
        for item in &self.transcript {
            let TranscriptItem::ToolCall { detail, response_group, .. } = item else { continue };
            if *response_group != group {
                continue;
            }
            for part in detail.split(" · ") {
                let path = part
                    .strip_prefix("content: diff: new file ")
                    .or_else(|| part.strip_prefix("content: diff: "));
                if let Some(path) = path.filter(|path| !path.is_empty())
                    && !paths.iter().any(|existing| existing == path)
                {
                    paths.push(path.to_string());
                }
            }
        }
        (!paths.is_empty()).then(|| {
            let overflow = paths.len().saturating_sub(4);
            let mut summary = format!(
                "changes: {}",
                paths.iter().take(4).cloned().collect::<Vec<_>>().join(", ")
            );
            if overflow > 0 {
                summary.push_str(&format!(" +{overflow}"));
            }
            summary
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::app::agent_bridge::AgentPermissionPreview;

    fn permission_item() -> TranscriptItem {
        TranscriptItem::Permission {
            title: String::from("legacy prompt"),
            options: vec![String::from("allow once"), String::from("reject once")],
            preview: AgentPermissionPreview::Verified(String::from(
                "write /w/a.txt · 2 bytes · sha256:00",
            )),
            at: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        }
    }

    #[test]
    fn legacy_permission_item_without_preview_restores_as_unverifiable() {
        let mut value = serde_json::to_value(permission_item()).unwrap();
        let fields = value["Permission"].as_object_mut().unwrap();
        assert!(fields.remove("preview").is_some(), "fixture removes the preview member");

        let restored: TranscriptItem = serde_json::from_value(value).unwrap();
        match restored {
            TranscriptItem::Permission { title, options, preview, .. } => {
                assert_eq!(title, "legacy prompt");
                assert_eq!(options.len(), 2);
                assert_eq!(preview, AgentPermissionPreview::Unverifiable);
            }
            other => panic!("unexpected restored item: {other:?}"),
        }
    }

    #[test]
    fn permission_item_preview_round_trips_the_verified_summary() {
        let restored: TranscriptItem =
            serde_json::from_value(serde_json::to_value(permission_item()).unwrap()).unwrap();
        match restored {
            TranscriptItem::Permission { preview, .. } => {
                assert_eq!(
                    preview,
                    AgentPermissionPreview::Verified(String::from(
                        "write /w/a.txt · 2 bytes · sha256:00"
                    ))
                );
            }
            other => panic!("unexpected restored item: {other:?}"),
        }
    }
}
