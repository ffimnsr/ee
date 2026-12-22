//! Transcript assembly order for one turn.
//!
//! `TurnSystemContext` owns every message that precedes the current prompt,
//! keeping static planes ahead of growing conversation history so KV-cache
//! prefixes remain stable across turns:
//! 1. stable system prefix (cache breakpoint)
//! 2. trusted global instructions
//! 3. workspace instructions (cache breakpoint on last static plane)
//! 4. MCP server instructions
//! 5. memory facts
//! 6. retained full runtime snapshot (delta base)
//! 7. retained conversation history
//! 8. current runtime snapshot (full on turn 1, non-empty delta on later turns)
//! 9. current prompt messages

use sha2::{Digest, Sha256};

use crate::context_planner::ContextPlan;
use crate::model::{ModelMessage, ModelRole, Transcript};
use crate::prompt::mcp::McpInstructionMessage;
use crate::trust::TrustLevel;

/// Exact prefix of the full runtime-context snapshot message.
pub(crate) const RUNTIME_CONTEXT_HEADER: &str =
    "Current runtime context. This snapshot supersedes earlier runtime-context snapshots.";

/// Exact prefix of a delta runtime-context message.
pub(crate) const RUNTIME_CONTEXT_DELTA_HEADER: &str = concat!(
    "Current runtime context delta. Sections marked unchanged retain the values ",
    "from the retained runtime snapshot above."
);

/// Whether a runtime snapshot is complete or a delta against a retained one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuntimeSnapshotMode {
    /// Complete runtime snapshot.
    #[default]
    Full,
    /// Only changed sections plus the names of unchanged sections.
    Delta,
}

/// One rendered runtime-context section with a stable content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSection {
    /// DSH-compatible slot name.
    pub name: String,
    /// Numeric slot order.
    pub order: i32,
    /// Rendered section body.
    pub text: String,
    /// SHA-256 hex digest of `text`.
    pub hash: String,
}

impl RuntimeSection {
    /// Creates a section and computes its content hash.
    #[must_use]
    pub fn new(name: impl Into<String>, order: i32, text: impl Into<String>) -> Self {
        let text = text.into();
        let hash = section_hash(&text);
        Self { name: name.into(), order, text, hash }
    }
}

/// Host-authored runtime facts delivered as one user-role snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSnapshot {
    /// Rendered context text. Full snapshots contain every section; delta
    /// snapshots contain changed sections plus the unchanged-section list.
    pub text: String,
    /// Sections contributing to this snapshot. Delta snapshots contain only
    /// the changed sections.
    pub sections: Vec<RuntimeSection>,
    /// Whether `text` is complete or incremental.
    pub mode: RuntimeSnapshotMode,
    /// Section names omitted from a delta because their values did not change.
    pub unchanged: Vec<String>,
}

impl RuntimeSnapshot {
    /// Appends one rendered block without section identity.
    ///
    /// Used by repair context, which is rebuilt per loop and never emitted as
    /// a delta.
    pub(crate) fn push_block(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if !self.text.trim().is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(text);
    }

    /// Appends one identified section and its rendered text.
    pub(crate) fn push_section(&mut self, section: RuntimeSection) {
        let text = section.text.trim();
        if text.is_empty() {
            return;
        }
        if !self.text.trim().is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(text);
        self.sections.push(section);
    }

    /// Whether this snapshot is a delta with no changed or removed sections.
    #[must_use]
    pub(crate) fn is_noop_delta(&self) -> bool {
        self.mode == RuntimeSnapshotMode::Delta
            && self.sections.is_empty()
            && !self.text.contains("Removed sections:")
    }

    /// Captures the full snapshot state retained for the next turn.
    #[must_use]
    pub(crate) fn full_state(&self) -> RuntimeSnapshotState {
        RuntimeSnapshotState { sections: self.sections.clone(), full_text: self.text.clone() }
    }

    /// Builds a delta against a retained full snapshot.
    ///
    /// Returns `None` when the snapshot has no identified sections or the
    /// retained state has no full text, because a delta without a retained
    /// base would hide unchanged facts from the model.
    #[must_use]
    pub(crate) fn delta_against(&self, previous: &RuntimeSnapshotState) -> Option<Self> {
        if self.sections.is_empty() || previous.sections.is_empty() || previous.full_text.is_empty()
        {
            return None;
        }
        let mut changed = Vec::new();
        let mut unchanged = Vec::new();
        for section in &self.sections {
            match previous.sections.iter().find(|candidate| candidate.name == section.name) {
                Some(before) if before.hash == section.hash => unchanged.push(section.name.clone()),
                _ => changed.push(section.clone()),
            }
        }
        let removed: Vec<String> = previous
            .sections
            .iter()
            .filter(|before| !self.sections.iter().any(|section| section.name == before.name))
            .map(|before| before.name.clone())
            .collect();
        let mut blocks = changed
            .iter()
            .map(|section| format!("{}:\n{}", section.name, section.text.trim()))
            .collect::<Vec<_>>();
        if !removed.is_empty() {
            blocks.push(format!("Removed sections: {}", removed.join(", ")));
        }
        let unchanged_line = if unchanged.is_empty() {
            "Unchanged sections: none".to_string()
        } else {
            format!("Unchanged sections: {}", unchanged.join(", "))
        };
        blocks.push(unchanged_line);
        Some(Self {
            text: blocks.join("\n\n"),
            sections: changed,
            mode: RuntimeSnapshotMode::Delta,
            unchanged,
        })
    }
}

/// Full runtime snapshot retained per session for delta projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSnapshotState {
    /// Every section of the retained full snapshot.
    pub sections: Vec<RuntimeSection>,
    /// Complete rendered text delivered to the model.
    pub full_text: String,
}

/// One workspace instruction message with its source path.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceMessage {
    /// Source path used for precedence and dedupe diagnostics.
    pub path: String,
    /// Pre-labeled message. Phase 3 supplies the workspace trust label.
    pub message: ModelMessage,
}

/// Messages and context prepended before one model/tool loop.
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnSystemContext {
    /// Prior normalized user, assistant, and tool messages from this session.
    pub history: Vec<ModelMessage>,
    /// Durable log ids aligned with `history`; empty when unknown.
    pub history_ids: Vec<Option<String>>,
    /// Compact memory facts from the runtime store.
    pub memory: Option<String>,
    /// Fresh task context. Repository and tool content retain their untrusted
    /// transcript role; this must never be flattened into system context.
    pub task_context: Option<ContextPlan>,
    /// Stable system prompt. Rendered first so it stays a cacheable prefix.
    pub stable: Option<String>,
    /// Trusted user-level instructions delivered after the stable prefix.
    pub global: Vec<WorkspaceMessage>,
    /// Previous full runtime snapshot retained for delta mode.
    pub retained_runtime: Option<String>,
    /// Runtime context snapshot delivered after retained history.
    pub runtime: Option<RuntimeSnapshot>,
    /// Workspace instruction messages delivered before retained history.
    pub workspace: Vec<WorkspaceMessage>,
    /// Per-turn mention/attachment instructions delivered after history and
    /// runtime delta, immediately before `prompt_messages`.
    pub prompt_instructions: Vec<WorkspaceMessage>,
    /// MCP server instruction messages delivered before retained history.
    pub mcp: Vec<McpInstructionMessage>,
}

impl TurnSystemContext {
    /// Applies the documented transcript order.
    ///
    /// `prompt_messages` is the current prompt only. Retained history lives in
    /// [`TurnSystemContext::history`], so callers cannot interleave runtime
    /// facts after the current user prompt.
    pub(crate) fn apply_to_transcript(
        mut self,
        transcript: &mut Transcript,
        prompt_messages: Vec<ModelMessage>,
    ) {
        let mut messages = Vec::new();
        let mut ids: Vec<Option<String>> = Vec::new();
        if let Some(stable) = self.stable.filter(|text| !text.trim().is_empty()) {
            // The stable system prompt is the first cacheable plane: providers
            // reuse the KV prefix across every turn.
            messages.push(ModelMessage::text(ModelRole::System, stable).with_cache_breakpoint());
            ids.push(None);
        }
        // The last static instruction message closes the second cacheable
        // plane (trusted global + workspace instructions), placed ahead of
        // growing history so KV-cache prefixes stay stable across turns.
        let last_static_global = self.global.len().saturating_sub(1);
        let has_workspace = !self.workspace.is_empty();
        for (index, instruction) in self.global.into_iter().enumerate() {
            let message = if !has_workspace && index == last_static_global {
                instruction.message.with_cache_breakpoint()
            } else {
                instruction.message
            };
            messages.push(message);
            ids.push(None);
        }
        let last_workspace = self.workspace.len().saturating_sub(1);
        for (index, workspace) in self.workspace.into_iter().enumerate() {
            let message = if index == last_workspace {
                workspace.message.with_cache_breakpoint()
            } else {
                workspace.message
            };
            messages.push(message);
            ids.push(None);
        }
        for instruction in self.mcp {
            messages.push(instruction.message);
            ids.push(None);
        }
        if let Some(facts) = self.memory.filter(|text| !text.trim().is_empty()) {
            messages.push(ModelMessage::text(ModelRole::System, format!("Memory facts:\n{facts}")));
            ids.push(None);
        }
        // Retained full runtime sits immediately before `history` so it stays at
        // the exact same prefix position as turn 1's full runtime snapshot.
        if let Some(retained) = self.retained_runtime.filter(|text| !text.trim().is_empty()) {
            messages.push(retained_runtime_message(&retained));
            ids.push(None);
        }
        // History ids stay aligned with retained history; refreshable prompt
        // planes drop their ids with the message because they are rebuilt.
        let history_ids = std::mem::take(&mut self.history_ids);
        let mut history_ids = history_ids.into_iter().chain(std::iter::repeat(None));
        for message in self.history {
            let id = history_ids.next().flatten();
            if is_refreshable_prompt(&message) {
                continue;
            }
            messages.push(message);
            ids.push(id);
        }
        if let Some(runtime) = self
            .runtime
            .filter(|snapshot| !snapshot.text.trim().is_empty() && !snapshot.is_noop_delta())
        {
            messages.push(runtime_message(&runtime));
            ids.push(None);
        }
        for instruction in self.prompt_instructions {
            messages.push(instruction.message);
            ids.push(None);
        }
        for message in prompt_messages {
            messages.push(message);
            ids.push(None);
        }
        transcript.replace_messages_with_ids(messages, ids);
        if let Some(task_context) = self.task_context {
            task_context.apply_to_transcript(transcript);
        }
    }
}

/// Prompt-plane messages that the current turn rebuilds from live state.
///
/// A resumed transcript or replayed session log can contain earlier system,
/// memory, workspace, global, catalog, or runtime planes. Keeping them would
/// duplicate stale facts after the fresh planes are inserted, so every
/// rebuildable plane is stripped while preserving mid-turn notices
/// (`repeat_reminder`, `steer`, `stop_gate_repair`) and opaque provider
/// compaction checkpoints.
pub(crate) fn is_rebuildable_prompt_plane(message: &ModelMessage) -> bool {
    if matches!(
        message.metadata.get("ee_prompt").map(String::as_str),
        Some(
            "runtime_context"
                | "runtime_context_retained"
                | "workspace_instructions"
                | "global_instructions"
                | "mcp_server_instructions"
                | "guardrails"
                | "skills_catalog"
                | "memories_catalog"
                | "experience_catalog"
                | "scripts_catalog"
                | "mention"
                | "user_agent_prompt"
                | "tool_guidance_override"
                | "compaction"
                | "compaction_summary"
                | "host_context"
                | "max_steps"
                | "output_limit_continue"
        )
    ) {
        return true;
    }
    message.role == ModelRole::System
        && message.metadata.get("ee_prompt").map(String::as_str) != Some("stop_gate_repair")
        && !message
            .content
            .iter()
            .any(|block| matches!(block, crate::model::ModelContent::CompactionCheckpoint(_)))
}

/// Canonical predicate for model-visible conversation history messages
/// (excludes system prompts and `ee_prompt`-tagged planes/notices).
pub(crate) fn is_conversation_history_message(message: &ModelMessage) -> bool {
    message.role != ModelRole::System && !message.metadata.contains_key("ee_prompt")
}

fn is_refreshable_prompt(message: &ModelMessage) -> bool {
    is_rebuildable_prompt_plane(message)
}

/// Builds a full runtime snapshot as host policy, not user input.
fn runtime_message(snapshot: &RuntimeSnapshot) -> ModelMessage {
    let header = match snapshot.mode {
        RuntimeSnapshotMode::Full => RUNTIME_CONTEXT_HEADER,
        RuntimeSnapshotMode::Delta => RUNTIME_CONTEXT_DELTA_HEADER,
    };
    ModelMessage::text(ModelRole::User, format!("{header}\n\n{}", snapshot.text))
        .with_trust(TrustLevel::SystemPolicy)
        .with_metadata([("ee_prompt".to_string(), "runtime_context".to_string())])
}

/// Preserves the previous full snapshot as the delta base.
fn retained_runtime_message(text: &str) -> ModelMessage {
    ModelMessage::text(ModelRole::User, format!("{RUNTIME_CONTEXT_HEADER}\n\n{text}"))
        .with_trust(TrustLevel::SystemPolicy)
        .with_metadata([("ee_prompt".to_string(), "runtime_context_retained".to_string())])
}

fn section_hash(text: &str) -> String {
    let digest = Sha256::digest(text.trim().as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Transcript;

    fn text(message: &ModelMessage) -> String {
        message.text_content()
    }

    fn section(name: &str, order: i32, text: &str) -> RuntimeSection {
        RuntimeSection::new(name, order, text)
    }

    #[test]
    fn history_ids_stay_aligned_for_log_replay() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            history: vec![
                ModelMessage::text(ModelRole::User, "old"),
                ModelMessage::text(ModelRole::Assistant, "answer"),
            ],
            history_ids: vec![Some("msg-1".into()), Some("msg-2".into())],
            memory: Some("facts".into()),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );
        assert_eq!(
            transcript.log_ids,
            vec![None, Some("msg-1".into()), Some("msg-2".into()), None]
        );
    }

    #[test]
    fn stable_global_memory_history_prompt_order() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            history: vec![ModelMessage::text(ModelRole::User, "old")],
            memory: Some("facts".into()),
            stable: Some("stable".into()),
            global: vec![WorkspaceMessage {
                path: "(global) AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "global")
                    .with_trust(TrustLevel::UserInstructionTrusted),
            }],
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let roles: Vec<_> = transcript.messages.iter().map(|message| message.role).collect();
        assert_eq!(
            roles,
            vec![
                ModelRole::System,
                ModelRole::User,
                ModelRole::System,
                ModelRole::User,
                ModelRole::User
            ]
        );
        assert_eq!(text(&transcript.messages[0]), "stable");
        assert_eq!(text(&transcript.messages[1]), "global");
        assert_eq!(transcript.messages[1].trust, TrustLevel::UserInstructionTrusted);
        assert_eq!(text(&transcript.messages[2]), "Memory facts:\nfacts");
        assert_eq!(text(&transcript.messages[3]), "old");
        assert_eq!(text(&transcript.messages[4]), "current");
    }

    #[test]
    fn workspace_and_runtime_precede_the_prompt() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            history: vec![ModelMessage::text(ModelRole::Assistant, "done")],
            workspace: vec![WorkspaceMessage {
                path: "AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "workspace"),
            }],
            runtime: Some(RuntimeSnapshot { text: "cwd".into(), ..RuntimeSnapshot::default() }),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "workspace".to_string(),
                "done".to_string(),
                format!("{RUNTIME_CONTEXT_HEADER}\n\ncwd"),
                "current".to_string(),
            ]
        );
    }

    #[test]
    fn retained_runtime_precedes_history_and_delta_follows_history() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            history: vec![ModelMessage::text(ModelRole::User, "turn 1")],
            retained_runtime: Some("old full".into()),
            workspace: vec![WorkspaceMessage {
                path: "AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "workspace"),
            }],
            runtime: Some(RuntimeSnapshot {
                text: "WORKING_DIRECTORY:\n/new".into(),
                sections: vec![section("WORKING_DIRECTORY", 100, "new")],
                mode: RuntimeSnapshotMode::Delta,
                unchanged: vec!["APPROVAL_POLICY".into()],
            }),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "workspace".to_string(),
                format!("{RUNTIME_CONTEXT_HEADER}\n\nold full"),
                "turn 1".to_string(),
                format!("{RUNTIME_CONTEXT_DELTA_HEADER}\n\nWORKING_DIRECTORY:\n/new"),
                "current".to_string(),
            ]
        );
        assert_eq!(
            transcript.messages[3].metadata.get("ee_prompt").map(String::as_str),
            Some("runtime_context")
        );
        assert_eq!(
            transcript.messages[1].metadata.get("ee_prompt").map(String::as_str),
            Some("runtime_context_retained"),
            "retained base sits before history at turn-1 slot"
        );
    }

    #[test]
    fn mcp_instructions_precede_history_and_runtime_delta() {
        use crate::prompt::mcp::McpInstructionMessage;
        use crate::trust::TrustLevel;

        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            runtime: Some(RuntimeSnapshot { text: "cwd".into(), ..RuntimeSnapshot::default() }),
            mcp: vec![McpInstructionMessage {
                server: "docs".into(),
                message: ModelMessage::text(ModelRole::User, "server instructions")
                    .with_trust(TrustLevel::McpServerUntrusted)
                    .with_metadata([("ee_prompt".into(), "mcp_server_instructions".into())]),
            }],
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "server instructions".to_string(),
                format!("{RUNTIME_CONTEXT_HEADER}\n\ncwd"),
                "current".to_string(),
            ]
        );
        assert_eq!(transcript.messages[0].trust, TrustLevel::McpServerUntrusted);
    }

    #[test]
    fn stale_mcp_instructions_are_replaced_by_the_fresh_snapshot() {
        use crate::prompt::mcp::McpInstructionMessage;

        let stale = ModelMessage::text(ModelRole::User, "old server instructions")
            .with_metadata([("ee_prompt".into(), "mcp_server_instructions".into())]);
        let context = TurnSystemContext {
            history: vec![stale],
            mcp: vec![McpInstructionMessage {
                server: "docs".into(),
                message: ModelMessage::text(ModelRole::User, "new server instructions"),
            }],
            ..TurnSystemContext::default()
        };
        let mut transcript = Transcript::new();
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );
        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(texts, vec!["new server instructions".to_string(), "current".to_string()]);
    }

    #[test]
    fn runtime_snapshot_is_system_policy_not_user_prompt() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            runtime: Some(RuntimeSnapshot { text: "cwd".into(), ..RuntimeSnapshot::default() }),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let runtime = &transcript.messages[0];
        assert_eq!(runtime.role, ModelRole::User);
        assert_eq!(runtime.trust, TrustLevel::SystemPolicy);
        assert_eq!(runtime.metadata.get("ee_prompt").map(String::as_str), Some("runtime_context"));
        assert!(runtime.text_content().starts_with(RUNTIME_CONTEXT_HEADER));
    }

    #[test]
    fn stale_prompt_planes_are_replaced_by_the_fresh_snapshot() {
        let mut transcript = Transcript::new();
        let stale_workspace = ModelMessage::text(ModelRole::User, "old workspace")
            .with_trust(TrustLevel::WorkspaceInstructionUntrusted)
            .with_metadata([("ee_prompt".into(), "workspace_instructions".into())]);
        let stale_global = ModelMessage::text(ModelRole::User, "old global")
            .with_trust(TrustLevel::UserInstructionTrusted)
            .with_metadata([("ee_prompt".into(), "global_instructions".into())]);
        let stale_runtime = ModelMessage::text(ModelRole::User, "old cwd")
            .with_metadata([("ee_prompt".into(), "runtime_context".into())]);
        let repeat = ModelMessage::text(ModelRole::User, "repeat reminder")
            .with_metadata([("ee_prompt".into(), "repeat_reminder".into())]);
        let context = TurnSystemContext {
            history: vec![stale_global, stale_workspace, stale_runtime, repeat],
            global: vec![WorkspaceMessage {
                path: "(global) AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "new global")
                    .with_trust(TrustLevel::UserInstructionTrusted),
            }],
            workspace: vec![WorkspaceMessage {
                path: "AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "new workspace")
                    .with_trust(TrustLevel::WorkspaceInstructionUntrusted),
            }],
            runtime: Some(RuntimeSnapshot { text: "new cwd".into(), ..RuntimeSnapshot::default() }),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "new global".to_string(),
                "new workspace".to_string(),
                "repeat reminder".to_string(),
                format!("{RUNTIME_CONTEXT_HEADER}\n\nnew cwd"),
                "current".to_string(),
            ]
        );
    }

    #[test]
    fn static_prefix_and_retained_runtime_stay_identical_across_turns() {
        let full = RuntimeSnapshot {
            text: "WORKING_DIRECTORY:\n/repo".into(),
            sections: vec![section("WORKING_DIRECTORY", 100, "/repo")],
            ..RuntimeSnapshot::default()
        };
        let state = full.full_state();
        let unchanged_delta = full.delta_against(&state).expect("delta");
        let workspace = || {
            vec![WorkspaceMessage {
                path: "AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "workspace rules"),
            }]
        };
        let mut turn1 = Transcript::new();
        TurnSystemContext {
            stable: Some("stable".into()),
            workspace: workspace(),
            memory: Some("fact".into()),
            runtime: Some(full),
            ..TurnSystemContext::default()
        }
        .apply_to_transcript(&mut turn1, vec![ModelMessage::text(ModelRole::User, "first")]);

        let mut turn2 = Transcript::new();
        TurnSystemContext {
            stable: Some("stable".into()),
            workspace: workspace(),
            memory: Some("fact".into()),
            retained_runtime: Some(state.full_text),
            history: vec![
                ModelMessage::text(ModelRole::User, "first"),
                ModelMessage::text(ModelRole::Assistant, "answer 1"),
            ],
            runtime: Some(unchanged_delta),
            ..TurnSystemContext::default()
        }
        .apply_to_transcript(&mut turn2, vec![ModelMessage::text(ModelRole::User, "second")]);

        let t1: Vec<(ModelRole, String)> =
            turn1.messages.iter().map(|m| (m.role, text(m))).collect();
        let t2: Vec<(ModelRole, String)> =
            turn2.messages.iter().map(|m| (m.role, text(m))).collect();
        // Every message from turn 1 is an exact wire prefix of turn 2, and the
        // unchanged runtime delta emits no extra noise message.
        assert_eq!(&t2[..t1.len()], t1.as_slice());
        assert_eq!(
            &t2[t1.len()..],
            &[
                (ModelRole::Assistant, "answer 1".to_string()),
                (ModelRole::User, "second".to_string()),
            ]
        );
    }

    #[test]
    fn prompt_instructions_follow_history_without_moving_static_breakpoint() {
        let mut transcript = Transcript::new();
        TurnSystemContext {
            stable: Some("stable".into()),
            workspace: vec![WorkspaceMessage {
                path: "AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "static workspace"),
            }],
            history: vec![ModelMessage::text(ModelRole::User, "earlier turn")],
            prompt_instructions: vec![WorkspaceMessage {
                path: "@src/lib.rs".into(),
                message: ModelMessage::text(ModelRole::User, "one-turn mention")
                    .with_metadata([("ee_prompt".into(), "mention".into())]),
            }],
            ..TurnSystemContext::default()
        }
        .apply_to_transcript(&mut transcript, vec![ModelMessage::text(ModelRole::User, "current")]);

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "stable".to_string(),
                "static workspace".to_string(),
                "earlier turn".to_string(),
                "one-turn mention".to_string(),
                "current".to_string(),
            ]
        );
        let marks: Vec<usize> = transcript
            .messages()
            .iter()
            .enumerate()
            .filter(|(_, message)| message.is_cache_breakpoint())
            .map(|(index, _)| index)
            .collect();
        assert_eq!(marks, vec![0, 1], "cache breakpoint stays on static workspace, not mention");
    }

    #[test]
    fn cache_breakpoints_mark_stable_and_last_static_plane() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            stable: Some("stable".into()),
            global: vec![WorkspaceMessage {
                path: "(global) AGENTS.md".into(),
                message: ModelMessage::text(ModelRole::User, "global"),
            }],
            workspace: vec![
                WorkspaceMessage {
                    path: "AGENTS.md".into(),
                    message: ModelMessage::text(ModelRole::User, "root rules"),
                },
                WorkspaceMessage {
                    path: "crates/foo/AGENTS.md".into(),
                    message: ModelMessage::text(ModelRole::User, "nested rules"),
                },
            ],
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        let marks: Vec<usize> = transcript
            .messages()
            .iter()
            .enumerate()
            .filter(|(_, message)| message.is_cache_breakpoint())
            .map(|(index, _)| index)
            .collect();
        assert_eq!(marks, vec![0, 3], "stable system and last static instruction");
        assert_eq!(transcript.messages()[0].text_content(), "stable");
        assert_eq!(transcript.messages()[3].text_content(), "nested rules");
    }

    #[test]
    fn empty_optional_context_is_dropped() {
        let mut transcript = Transcript::new();
        let context = TurnSystemContext {
            stable: Some("  ".into()),
            memory: Some("\n".into()),
            retained_runtime: Some(" ".into()),
            runtime: Some(RuntimeSnapshot { text: " ".into(), ..RuntimeSnapshot::default() }),
            ..TurnSystemContext::default()
        };
        context.apply_to_transcript(
            &mut transcript,
            vec![ModelMessage::text(ModelRole::User, "current")],
        );

        assert_eq!(transcript.messages.len(), 1);
        assert_eq!(text(&transcript.messages[0]), "current");
    }

    #[test]
    fn push_block_preserves_blank_line_join() {
        let mut snapshot = RuntimeSnapshot::default();
        snapshot.push_block("first");
        snapshot.push_block("  ");
        snapshot.push_block("second");
        assert_eq!(snapshot.text, "first\n\nsecond");
    }

    #[test]
    fn first_full_snapshot_and_unchanged_delta() {
        let full = RuntimeSnapshot {
            text: "cwd\n\nsandbox".into(),
            sections: vec![
                section("WORKING_DIRECTORY", 100, "cwd"),
                section("SANDBOX_POLICY", 110, "sandbox"),
            ],
            ..RuntimeSnapshot::default()
        };
        let state = full.full_state();
        let delta = full.delta_against(&state).expect("delta");
        assert_eq!(delta.mode, RuntimeSnapshotMode::Delta);
        assert!(delta.sections.is_empty(), "no changed sections");
        assert_eq!(delta.text, "Unchanged sections: WORKING_DIRECTORY, SANDBOX_POLICY");
        assert_eq!(delta.unchanged, vec!["WORKING_DIRECTORY", "SANDBOX_POLICY"]);
    }

    #[test]
    fn changed_cwd_emits_only_that_section() {
        let previous = RuntimeSnapshot {
            text: "old cwd\n\nsandbox".into(),
            sections: vec![
                section("WORKING_DIRECTORY", 100, "old cwd"),
                section("SANDBOX_POLICY", 110, "sandbox"),
            ],
            ..RuntimeSnapshot::default()
        }
        .full_state();
        let current = RuntimeSnapshot {
            text: "new cwd\n\nsandbox".into(),
            sections: vec![
                section("WORKING_DIRECTORY", 100, "new cwd"),
                section("SANDBOX_POLICY", 110, "sandbox"),
            ],
            ..RuntimeSnapshot::default()
        };
        let delta = current.delta_against(&previous).expect("delta");
        assert_eq!(delta.sections.len(), 1);
        assert_eq!(delta.sections[0].name, "WORKING_DIRECTORY");
        assert!(!delta.text.contains("sandbox"), "{}", delta.text);
        assert!(delta.text.contains("WORKING_DIRECTORY:\nnew cwd"));
        assert!(delta.text.contains("Unchanged sections: SANDBOX_POLICY"));
    }

    #[test]
    fn delta_requires_retained_state() {
        let current = RuntimeSnapshot {
            text: "cwd".into(),
            sections: vec![section("WORKING_DIRECTORY", 100, "cwd")],
            ..RuntimeSnapshot::default()
        };
        assert!(current.delta_against(&RuntimeSnapshotState::default()).is_none());
    }

    #[test]
    fn refreshable_planes_strip_all_catalogs_guardrails_and_stale_system_planes() {
        let mut transcript = Transcript::new();
        let history = vec![
            ModelMessage::text(ModelRole::System, "old stable prompt"),
            ModelMessage::text(ModelRole::System, "Memory facts:\nold fact"),
            ModelMessage::text(ModelRole::User, "old guardrails")
                .with_metadata([("ee_prompt".into(), "guardrails".into())]),
            ModelMessage::text(ModelRole::User, "old skills")
                .with_metadata([("ee_prompt".into(), "skills_catalog".into())]),
            ModelMessage::text(ModelRole::User, "old memories")
                .with_metadata([("ee_prompt".into(), "memories_catalog".into())]),
            ModelMessage::text(ModelRole::User, "old experience")
                .with_metadata([("ee_prompt".into(), "experience_catalog".into())]),
            ModelMessage::text(ModelRole::User, "old scripts")
                .with_metadata([("ee_prompt".into(), "scripts_catalog".into())]),
            ModelMessage::text(ModelRole::User, "old mention")
                .with_metadata([("ee_prompt".into(), "mention".into())]),
            ModelMessage::text(ModelRole::User, "old user agent")
                .with_metadata([("ee_prompt".into(), "user_agent_prompt".into())]),
            ModelMessage::text(ModelRole::User, "old override")
                .with_metadata([("ee_prompt".into(), "tool_guidance_override".into())]),
            ModelMessage::text(ModelRole::User, "old retained runtime")
                .with_metadata([("ee_prompt".into(), "runtime_context_retained".into())]),
            ModelMessage::text(ModelRole::User, "real user turn"),
            ModelMessage::text(ModelRole::User, "mid-turn steer")
                .with_metadata([("ee_prompt".into(), "steer".into())]),
            ModelMessage::text(ModelRole::System, "repair notice")
                .with_metadata([("ee_prompt".into(), "stop_gate_repair".into())]),
        ];
        TurnSystemContext {
            stable: Some("fresh stable".into()),
            history,
            ..TurnSystemContext::default()
        }
        .apply_to_transcript(&mut transcript, Vec::new());

        let texts: Vec<_> = transcript.messages.iter().map(text).collect();
        assert_eq!(
            texts,
            vec![
                "fresh stable".to_string(),
                "real user turn".to_string(),
                "mid-turn steer".to_string(),
                "repair notice".to_string(),
            ]
        );
    }
}
