//! Irssi-style agents pane: transcript scrollback, status footer, and
//! composer input.
//!
//! The pane is frontend-owned: all agent state arrives as deterministic
//! AgentEvent's from `ee-agent-host` and is rendered from the local
//! transcript model.  This module never crafts ACP JSON; prompt, permission,
//! and elicitation responses go through host APIs only.
//!
//! The host bridge runs on a dedicated worker thread over a single-threaded
//! tokio runtime so the TUI loop never blocks on subprocess or session I/O.
//! Everything here is gated by the `agents` cargo feature; without it the
//! pane state is absent and `:agents` reports the compile-time disabled
//! message.
//!
//! Module layout (this module stays below the 1K LOC threshold; the pane is
//! split into focused submodules):
//! - `constants.rs`  — pane geometry and transcript limits
//! - `thread_ui.rs`  — thread transcript model: `AgentThreadUi`, `TranscriptItem`
//! - `state.rs`      — `AgentPaneState`, layout, prompt structs, session lifecycle types
//! - `elicitation.rs`— elicitation prompts and field schemas
//! - `host.rs`       — host worker bridge and command enum
//! - `format.rs`     — display formatting and slash-command tables
//! - `pump.rs`       — main-loop bridge/event/reply pump (pre-existing)
//! - `app_*.rs`      — `impl App` blocks grouped by concern
//!
//! Privacy note: items moved from this single module into the submodules
//! below keep `pub(crate)`/`pub(super)` visibility tailored to where they are
//! consumed.  Submodules reach each other via `use super::<submodule>::item;`
//! exactly as they used to via `use super::*`.  Tests live beside the code
//! they exercise.

use super::*;

mod app_commands;
mod app_context;
mod app_events;
mod app_host;

pub(crate) use app_host::{acp_permission_store, import_legacy_acp_permissions};
mod app_draft;
mod app_key_aliases;
mod app_keys;
mod app_mentions;
mod app_mode;
mod app_models;
mod app_persist;
mod app_prompt;
mod app_queue;
mod app_replies;
mod app_session_acp;
mod app_sessions;
mod app_setup;
mod app_thread_sync;
mod app_workflow;
mod archive_picker;
mod composer;
mod constants;
mod elicitation;
mod event_batch;
mod format;
mod host;
mod key_help;
mod mention_catalog;
mod notice_table;
mod prompt_timeout;
mod pump;
mod rubber_duck_command;
mod rubber_duck_context;
mod rubber_duck_progress;
mod rubber_duck_route;
mod rubber_duck_transcript;
mod secret_values;
mod selection;
mod state;
mod terminal_attach;
mod thread_ui;
#[cfg(test)]
mod thread_ui_tests;
mod tool_detail;
mod transcript_index;
mod turn_changes;

// Re-exports consumed by `crate::app` (see `app/mod.rs`) and by `state.rs`
// (`crate::app::agent_pane::AgentPaneState`).  `unused_imports` is allowed
// here on purpose: `cargo fix` would otherwise strip names that are only
// referenced through `crate::app` re-exports or from test code.
#[allow(unused_imports)]
pub(crate) use app_models::{current_effort, current_model_id};
#[allow(unused_imports)]
pub(crate) use constants::{
    AGENT_DISPLAY_NAME, AGENTS_NICK_COL_WIDTH, AGENTS_PANE_BOTTOM_HEIGHT, AGENTS_PANE_RIGHT_WIDTH,
};
#[allow(unused_imports)]
pub(crate) use format::{format_duration, format_usage_info, turn_metrics_label};
#[allow(unused_imports)]
pub(crate) use rubber_duck_route::RubberDuckRoute;
#[allow(unused_imports)]
pub(crate) use selection::{Cell, TranscriptSelection};
#[allow(unused_imports)]
pub(crate) use state::{
    AgentPaneLayout, AgentPaneState, ApprovalModeConfirmation, ModeSelectionPrompt,
    PendingExternalCritic, WorkspaceTrustCacheEntry,
};
#[allow(unused_imports)]
pub(crate) use terminal_attach::{TerminalAttachState, TerminalAttachView};
#[allow(unused_imports)]
pub(crate) use thread_ui::{
    AgentThreadUi, MessageRenderKind, ResponseGroupId, ThreadUiState, TranscriptChange,
    TranscriptItem,
};
pub(crate) use turn_changes::{
    TurnChangesCache, TurnChangesDialog, TurnDiffLine, TurnDiffLineKind, TurnDiffOverlay,
};
