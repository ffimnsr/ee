//! Agent-permission alignment (Phases 1–3).
//!
//! When an external agent asks the user for permission through ACP
//! (`session/request_permission`) and the user grants it, the bridge must not
//! immediately ask for the same operation again (`fs/write_text_file`,
//! `terminal/create`).  This ledger remembers the user's decision keyed by the
//! ee-validated operation — never by agent-supplied display text — and the
//! approval pump resolves a matching bridge prompt without UI.
//!
//! Modes (`[agents.approval] alignment`):
//! - `exact` (default): only a byte-exact operation match resolves.
//! - `heuristic`: a decision whose payload had no ee-validated identity covers
//!   the next bridge operation of the same coarse class.
//! - `off`: alignment is disabled entirely.
//!
//! Fail closed: in `exact` mode, payloads that cannot be normalized to an
//! ee-validated operation record no grant; `*_once` grants are single-use and
//! expire; `*_always` grants last for the session; grants never cross
//! sessions, and mandatory-confirm rules, safeguards, deny rules, unknown
//! operations, mismatched batches, shell command text, and non-matching
//! requests always keep the explicit prompt.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ee_agent_protocol::{
    CreateTerminalRequest, PermissionOptionKind, SessionId, ToolCallUpdate, ToolKind,
};

use super::super::*;

use crate::config::AgentAlignmentMode;
use crate::policy::{DecisionReason, TrustDecision, TrustOperation};

use super::approval::{ApprovalChoice, ApprovalKind};
use super::prompt::ApprovalPrompt;

/// How long a single-use alignment grant stays valid.  The bridge request the
/// agent proposed permission for normally follows immediately; anything later
/// is treated as a fresh operation and prompts again.
const ONCE_GRANT_TTL: Duration = Duration::from_secs(120);

/// Upper bound on remembered grants; the oldest entry is dropped first so a
/// misbehaving agent cannot grow the ledger without bound.
const MAX_GRANTS: usize = 64;

/// ee-validated identity of one agent-proposed operation.
///
/// Matching is exact on both sides: full content for writes (a different
/// payload at the same path never aligns), structured argv for terminals, and
/// the ordered edit list for patches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentOperationKey {
    /// Full-file write: canonical in-workspace path plus exact content.
    Write { path: PathBuf, content: String },
    /// Multi-file write: canonical paths plus exact content per file.
    WriteBatch { writes: Vec<(PathBuf, String)> },
    /// Structured terminal invocation: executable plus argv tokens.
    Terminal { executable: String, argv: Vec<String> },
    /// Structured filesystem mutation: canonical paths and operation name.
    Filesystem { operation: String, source: Option<PathBuf>, destination: Option<PathBuf> },
    /// Literal patch: canonical path plus the ordered edit list.
    Patch { path: PathBuf, edits: Vec<(String, String)> },
}

/// One alignment decision recorded from the agent's own permission prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentGrantDecision {
    Allow,
    Deny,
}

/// Coarse operation class used by heuristic alignment when a payload carries
/// no ee-validated identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum AgentGrantClass {
    Write,
    Terminal,
}

impl AgentGrantClass {
    /// Short label shown in the permission prompt.
    #[must_use]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Terminal => "terminal",
        }
    }
}

impl AgentOperationKey {
    /// Coarse class of a verified operation.
    #[must_use]
    pub(crate) fn class(&self) -> AgentGrantClass {
        match self {
            Self::Write { .. }
            | Self::WriteBatch { .. }
            | Self::Filesystem { .. }
            | Self::Patch { .. } => AgentGrantClass::Write,
            Self::Terminal { .. } => AgentGrantClass::Terminal,
        }
    }
}

/// Coarse class of an agent-proposed operation from the ACP tool kind.
/// `None` means the class is unknown; such payloads only produce a
/// counting-only candidate, never a session-wide grant.
#[must_use]
fn class_from_tool_kind(kind: Option<ToolKind>) -> Option<AgentGrantClass> {
    match kind? {
        ToolKind::Execute => Some(AgentGrantClass::Terminal),
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Some(AgentGrantClass::Write),
        _ => None,
    }
}

/// Grant identity: an exact ee-validated operation, or a heuristic class slot.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GrantKey {
    Exact(AgentOperationKey),
    /// `None` is a counting-only candidate (the payload gave no tool kind).
    Heuristic {
        class: Option<AgentGrantClass>,
    },
}

/// Result of one heuristic-class lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeuristicMatch {
    None,
    Grant,
    Candidate,
}

#[derive(Debug, Clone)]
struct AgentGrant {
    session_id: String,
    key: GrantKey,
    decision: AgentGrantDecision,
    /// Single-use grant (expires); `false` = rest of the session.
    once: bool,
    /// Counting-only entry: never resolves, only measures how often heuristic
    /// alignment would have applied.
    candidate: bool,
    recorded_at: SystemTime,
}

/// Maps a permission option kind onto grant decisions.  `once` = single-use,
/// otherwise the grant lasts for the session.  Unknown kinds record nothing.
#[must_use]
pub(crate) fn grant_for_option_kind(
    kind: PermissionOptionKind,
) -> Option<(AgentGrantDecision, bool)> {
    match kind {
        PermissionOptionKind::AllowOnce => Some((AgentGrantDecision::Allow, true)),
        PermissionOptionKind::AllowAlways => Some((AgentGrantDecision::Allow, false)),
        PermissionOptionKind::RejectOnce => Some((AgentGrantDecision::Deny, true)),
        PermissionOptionKind::RejectAlways => Some((AgentGrantDecision::Deny, false)),
        _ => None,
    }
}

/// Bounded, session-scoped ledger of agent-proposed decisions.
#[derive(Debug, Default)]
pub(crate) struct AgentPermissionLedger {
    grants: Vec<AgentGrant>,
}

impl AgentPermissionLedger {
    /// Records the decision the user made on the agent's own permission
    /// request.  `*_once` options become single-use grants; `*_always`
    /// options last for the rest of the session.  Unknown option kinds record
    /// nothing.
    pub(crate) fn record_agent_option(
        &mut self,
        session_id: &str,
        key: AgentOperationKey,
        kind: PermissionOptionKind,
        now: SystemTime,
    ) {
        let Some((decision, once)) = grant_for_option_kind(kind) else {
            return;
        };
        self.prune(now);
        // An identical re-request replaces the old grant instead of stacking
        // duplicates.
        let key = GrantKey::Exact(key);
        self.grants.retain(|grant| {
            !(grant.session_id == session_id && grant.key == key && grant.decision == decision)
        });
        if self.grants.len() >= MAX_GRANTS {
            self.grants.remove(0);
        }
        self.grants.push(AgentGrant {
            session_id: session_id.to_string(),
            key,
            decision,
            once,
            candidate: false,
            recorded_at: now,
        });
    }

    /// Records a heuristic grant — or a counting-only candidate — for one
    /// agent-prompt decision whose payload had no ee-validated identity.
    /// Candidates never resolve anything; they only measure how often
    /// heuristic alignment would have applied in `exact` mode.
    pub(crate) fn record_heuristic_decision(
        &mut self,
        session_id: &str,
        class: Option<AgentGrantClass>,
        decision: AgentGrantDecision,
        once: bool,
        candidate: bool,
        now: SystemTime,
    ) {
        // A class-less decision has no ee-validated operation class. It may
        // only be counted; it must never become a session-wide wildcard grant.
        if class.is_none() && !candidate {
            return;
        }
        self.prune(now);
        let key = GrantKey::Heuristic { class };
        self.grants.retain(|grant| {
            !(grant.session_id == session_id
                && grant.key == key
                && grant.decision == decision
                && grant.candidate == candidate)
        });
        if self.grants.len() >= MAX_GRANTS {
            self.grants.remove(0);
        }
        self.grants.push(AgentGrant {
            session_id: session_id.to_string(),
            key,
            decision,
            once,
            candidate,
            recorded_at: now,
        });
    }

    /// Matches and consumes one exact grant.  Single-use grants are removed on
    /// the first match; session grants stay.  Callers check denies first so a
    /// deny always wins over an allow for the same key.
    pub(crate) fn take_matching(
        &mut self,
        session_id: &str,
        key: &AgentOperationKey,
        decision: AgentGrantDecision,
        now: SystemTime,
    ) -> bool {
        self.prune(now);
        let Some(index) = self.grants.iter().position(|grant| {
            grant.session_id == session_id
                && grant.decision == decision
                && grant.key == GrantKey::Exact(key.clone())
        }) else {
            return false;
        };
        if self.grants[index].once {
            self.grants.remove(index);
        }
        true
    }

    /// Matches one heuristic grant (or candidate) by class: a class-less
    /// entry is a counting-only candidate.  Candidates and single-use grants
    /// are consumed on first match; session grants stay.
    pub(crate) fn take_matching_heuristic(
        &mut self,
        session_id: &str,
        class: AgentGrantClass,
        decision: AgentGrantDecision,
        now: SystemTime,
    ) -> HeuristicMatch {
        self.prune(now);
        let Some(index) = self.grants.iter().position(|grant| {
            grant.session_id == session_id
                && grant.decision == decision
                && heuristic_grant_covers(&grant.key, class)
        }) else {
            return HeuristicMatch::None;
        };
        let grant = &self.grants[index];
        let outcome =
            if grant.candidate { HeuristicMatch::Candidate } else { HeuristicMatch::Grant };
        if grant.candidate || grant.once {
            self.grants.remove(index);
        }
        outcome
    }

    /// Counting-only probe: consumes a matching candidate and reports it.
    /// Real heuristic grants are never touched, so switching modes cannot
    /// leak a heuristic grant into `exact` behaviour.
    pub(crate) fn observe_candidate(
        &mut self,
        session_id: &str,
        class: AgentGrantClass,
        decision: AgentGrantDecision,
        now: SystemTime,
    ) -> bool {
        self.prune(now);
        let Some(index) = self.grants.iter().position(|grant| {
            grant.session_id == session_id
                && grant.decision == decision
                && grant.candidate
                && heuristic_grant_covers(&grant.key, class)
        }) else {
            return false;
        };
        self.grants.remove(index);
        true
    }

    /// Drops every grant recorded for `session_id` (session close / deletion).
    pub(crate) fn invalidate_session(&mut self, session_id: &str) {
        self.grants.retain(|grant| grant.session_id != session_id);
    }

    /// Drops every grant (host rebuild).
    pub(crate) fn clear(&mut self) {
        self.grants.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.grants.len()
    }

    fn prune(&mut self, now: SystemTime) {
        self.grants.retain(|grant| {
            if !grant.once && !grant.candidate {
                return true;
            }
            match now.duration_since(grant.recorded_at) {
                Ok(elapsed) => elapsed <= ONCE_GRANT_TTL,
                // Clock skew: keep the grant; it still requires an exact
                // operation match and is consumed on first use.
                Err(_) => true,
            }
        });
    }
}

/// Whether one heuristic key covers the requested operation class.
fn heuristic_grant_covers(key: &GrantKey, class: AgentGrantClass) -> bool {
    match key {
        // Real grants are always class-scoped; a class-less entry is a
        // counting-only candidate and matches solely for dry-run counts.
        GrantKey::Heuristic { class: granted } => granted.is_none_or(|granted| granted == class),
        GrantKey::Exact(_) => false,
    }
}

/// Outcome of consulting the ledger for one queued bridge approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentPermissionAlignment {
    None,
    Allow,
    Deny,
}

/// Terminal request from an agent permission payload (`rawInput`).
///
/// Accepts a plain command string or an argv array; both are then validated
/// with `terminal_trust_invocation`, the same helper the bridge prompt uses,
/// so `cd <workspace-dir> && <simple command>` and other safe compound shapes
/// produce one shared identity.
fn terminal_request_from_raw_input(raw_input: &serde_json::Value) -> Option<CreateTerminalRequest> {
    let command = raw_input.get("command")?;
    let cwd = raw_input.get("cwd").and_then(serde_json::Value::as_str).map(PathBuf::from);
    let request = match command {
        serde_json::Value::String(text) => {
            CreateTerminalRequest::new(SessionId::new("permission"), text.clone())
        }
        serde_json::Value::Array(items) => {
            let mut tokens = items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            if tokens.is_empty() {
                return None;
            }
            let executable = tokens.remove(0);
            CreateTerminalRequest::new(SessionId::new("permission"), executable).args(tokens)
        }
        _ => return None,
    };
    Some(match cwd {
        Some(cwd) => request.cwd(Some(cwd)),
        None => request,
    })
}

/// Keys recorded for an applied patch permission. Both forms are safe: the
/// later `fs/write_text_file` bridge request carries the derived final
/// content (`Write`), while an `ee_apply_patch` bridge request carries the
/// same ordered edits (`Patch`). Recording both prevents a second prompt on
/// either route.
fn patch_permission_keys(
    path: PathBuf,
    final_content: Option<String>,
    edits: Vec<(String, String)>,
) -> Vec<AgentOperationKey> {
    let mut keys = Vec::with_capacity(2);
    if let Some(content) = final_content {
        keys.push(AgentOperationKey::Write { path: path.clone(), content });
    }
    keys.push(AgentOperationKey::Patch { path, edits });
    keys
}

/// Literal patch identity from an agent payload: canonical path plus ordered
/// `old`/`new` text edits.
fn patch_edits_from_raw_input(
    raw_input: &serde_json::Value,
) -> Option<(PathBuf, Vec<(String, String)>)> {
    let path = ["file_path", "filePath", "path"]
        .iter()
        .find_map(|key| raw_input.get(*key).and_then(|value| value.as_str()))
        .map(PathBuf::from)?;
    let edits = raw_input.get("edits")?;
    let items = edits.as_array()?;
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let old = ["old_text", "oldText", "old_string", "oldString"]
            .iter()
            .find_map(|key| item.get(*key).and_then(|value| value.as_str()))?;
        let new = ["new_text", "newText", "new_string", "newString"]
            .iter()
            .find_map(|key| item.get(*key).and_then(|value| value.as_str()))?;
        parsed.push((old.to_string(), new.to_string()));
    }
    Some((path, parsed))
}

fn filesystem_parts_from_raw_input(
    raw_input: &serde_json::Value,
) -> Option<(String, Option<PathBuf>, Option<PathBuf>)> {
    let operation = raw_input.get("operation")?.as_str()?.to_string();
    let operation = normalize_filesystem_operation(&operation);
    let source = ["source_path", "source", "path"]
        .iter()
        .find_map(|key| raw_input.get(*key).and_then(|value| value.as_str()))
        .map(PathBuf::from);
    let destination = ["destination_path", "destination"]
        .iter()
        .find_map(|key| raw_input.get(*key).and_then(|value| value.as_str()))
        .map(PathBuf::from);
    Some((operation, source, destination))
}

/// Maps provider spellings onto the ee filesystem tool names used by bridge
/// prompts, so one permission decision aligns with the later operation.
fn normalize_filesystem_operation(operation: &str) -> String {
    match operation.trim().to_ascii_lowercase().as_str() {
        "move" | "rename" | "moved" | "ee_move_path" => "ee_move_path".to_string(),
        "copy" | "copied" | "ee_copy_path" => "ee_copy_path".to_string(),
        "delete" | "remove" | "deleted" | "ee_delete_path" => "ee_delete_path".to_string(),
        "create" | "create_directory" | "mkdir" | "ee_create_directory" => {
            "ee_create_directory".to_string()
        }
        other => other.to_string(),
    }
}

fn batch_writes_from_raw_input(raw_input: &serde_json::Value) -> Option<Vec<(PathBuf, String)>> {
    let files = raw_input.get("files")?.as_array()?;
    let mut writes = Vec::with_capacity(files.len());
    for file in files {
        let path = ["file_path", "filePath", "path"]
            .iter()
            .find_map(|key| file.get(*key).and_then(|value| value.as_str()))?;
        let content = file.get("content")?.as_str()?.to_string();
        writes.push((PathBuf::from(path), content));
    }
    Some(writes)
}

/// Write payload from an agent permission payload: a path plus the full
/// content the agent claims it will write.  A payload without content can
/// never align (fail closed).
fn write_payload_from_raw_input(raw_input: &serde_json::Value) -> Option<(PathBuf, String)> {
    let path = ["file_path", "filePath", "path"]
        .iter()
        .find_map(|key| raw_input.get(*key).and_then(|value| value.as_str()))
        .map(PathBuf::from)?;
    let content = raw_input.get("content")?.as_str()?.to_string();
    Some((path, content))
}

/// Privacy-safe alignment counters surfaced by `/permissions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AgentAlignmentStats {
    /// Exact grants resolved a bridge request without UI.
    pub(crate) exact_resolved: u64,
    /// Heuristic grants resolved a bridge request without UI.
    pub(crate) heuristic_resolved: u64,
    /// Keyless agent decisions recorded as would-resolve candidates.
    pub(crate) heuristic_candidates: u64,
    /// Candidates a bridge request actually matched (dry-run count).
    pub(crate) heuristic_would_resolve: u64,
    /// Bridge approvals that reached the explicit UI prompt.
    pub(crate) prompts_queued: u64,
}

impl AgentAlignmentStats {
    /// One-line summary for `/permissions`; counts only, never paths or text.
    #[must_use]
    pub(crate) fn summary_line(self, mode: AgentAlignmentMode) -> String {
        format!(
            "alignment mode:{} exact-resolved:{} heuristic-resolved:{} heuristic-candidates:{} heuristic-would-resolve:{} bridge-prompts:{}",
            mode.label(),
            self.exact_resolved,
            self.heuristic_resolved,
            self.heuristic_candidates,
            self.heuristic_would_resolve,
            self.prompts_queued,
        )
    }
}

/// Terminal operation key from an agent permission payload (`rawInput`).
impl App {
    /// Canonical in-workspace path for one agent-proposed path, or `None`
    /// when it is relative, inaccessible, or outside every allowed root.
    fn agent_operation_write_path(&self, path: &Path) -> Option<PathBuf> {
        let candidate = self.canonical_workspace_path(path).ok()?;
        self.allowed_fs_roots().iter().any(|root| candidate.starts_with(root)).then_some(candidate)
    }

    /// Best-effort ee-validated identity of the operation the agent just asked
    /// permission for.  `None` means "unknown": no grant is recorded and the
    /// bridge always prompts.
    pub(crate) fn agent_operation_key_for_tool_call(
        &self,
        tool_call: &ToolCallUpdate,
    ) -> Option<AgentOperationKey> {
        let fields = &tool_call.fields;
        if let Some(raw_input) = fields.raw_input.as_ref() {
            if let Some(request) = terminal_request_from_raw_input(raw_input)
                && let Some(invocation) = self.terminal_trust_invocation(&request)
            {
                return Some(AgentOperationKey::Terminal {
                    executable: invocation.executable,
                    argv: invocation.argv,
                });
            }
            if let Some((path, edits)) = patch_edits_from_raw_input(raw_input)
                && let Some(path) = self.agent_operation_write_path(&path)
            {
                // Patch alignment: derive the final content the bridge write
                // will carry by applying the ordered literal edits to the
                // current file. If any edit no longer applies, keep the raw
                // patch identity (the bridge then prompts again).
                let final_content = std::fs::read_to_string(&path).ok().and_then(|mut content| {
                    for (old, new) in &edits {
                        let position = content.find(old)?;
                        content.replace_range(position..position + old.len(), new);
                    }
                    Some(content)
                });
                return patch_permission_keys(path, final_content, edits).into_iter().next();
            }
            if let Some(filesystem) = filesystem_parts_from_raw_input(raw_input)
                && let Some(key) = self.filesystem_operation_key(filesystem)
            {
                return Some(key);
            }
            if let Some(writes) = batch_writes_from_raw_input(raw_input)
                && let Some(key) = self.write_batch_operation_key(writes)
            {
                return Some(key);
            }
            if let Some((path, content)) = write_payload_from_raw_input(raw_input)
                && let Some(path) = self.agent_operation_write_path(&path)
            {
                return Some(AgentOperationKey::Write { path, content });
            }
        }
        let content = fields
            .raw_input
            .as_ref()
            .and_then(|raw| raw.get("content"))
            .and_then(|content| content.as_str())?;
        let path = self.agent_operation_write_path(&fields.locations.as_ref()?.first()?.path)?;
        Some(AgentOperationKey::Write { path, content: content.to_string() })
    }

    /// Every ee-validated identity one agent permission covers: the primary
    /// operation key plus the companion patch key when a write payload carries
    /// an ordered edit list, matching `record_auto_resolved_permission`.
    pub(crate) fn agent_operation_keys_for_tool_call(
        &self,
        tool_call: &ToolCallUpdate,
    ) -> Vec<AgentOperationKey> {
        let Some(primary) = self.agent_operation_key_for_tool_call(tool_call) else {
            return Vec::new();
        };
        let mut keys = vec![primary.clone()];
        if matches!(primary, AgentOperationKey::Write { .. })
            && let Some(raw_input) = tool_call.fields.raw_input.as_ref()
            && let Some((path, edits)) = patch_edits_from_raw_input(raw_input)
            && let Some(path) = self.agent_operation_write_path(&path)
        {
            for key in patch_permission_keys(path, None, edits) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    fn filesystem_operation_key(
        &self,
        (operation, source, destination): (String, Option<PathBuf>, Option<PathBuf>),
    ) -> Option<AgentOperationKey> {
        let source = source.and_then(|path| self.agent_operation_write_path(&path));
        let destination = destination.and_then(|path| self.agent_operation_write_path(&path));
        if source.is_none() && destination.is_none() {
            return None;
        }
        Some(AgentOperationKey::Filesystem { operation, source, destination })
    }

    fn write_batch_operation_key(
        &self,
        writes: Vec<(PathBuf, String)>,
    ) -> Option<AgentOperationKey> {
        let writes = writes
            .into_iter()
            .map(|(path, content)| {
                self.agent_operation_write_path(&path).map(|path| (path, content))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(AgentOperationKey::WriteBatch { writes })
    }

    /// Coarse class of the operation the agent asked permission for (from the
    /// structured tool kind); used only by heuristic alignment.
    pub(crate) fn agent_operation_class_for_tool_call(
        &self,
        tool_call: &ToolCallUpdate,
    ) -> Option<AgentGrantClass> {
        class_from_tool_kind(tool_call.fields.kind)
    }

    /// ee-validated identity of one queued bridge approval, when the prompt
    /// covers exactly one write or one structured terminal invocation.
    fn agent_operation_key_for_prompt(&self, prompt: &ApprovalPrompt) -> Option<AgentOperationKey> {
        match &prompt.kind {
            ApprovalKind::Write { path, content, .. } => {
                let path = self.agent_operation_write_path(path)?;
                if let Some(edits) = prompt.patch_edits.clone() {
                    return Some(AgentOperationKey::Patch { path, edits });
                }
                Some(AgentOperationKey::Write { path, content: content.clone() })
            }
            ApprovalKind::WriteBatch { writes, .. } => {
                let writes = writes
                    .iter()
                    .map(|write| {
                        self.agent_operation_write_path(&write.path)
                            .map(|path| (path, write.content.clone()))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(AgentOperationKey::WriteBatch { writes })
            }
            ApprovalKind::Filesystem { operation } => {
                use crate::app::agent_filesystem::FilesystemOperation;
                let (source, destination) = match operation {
                    FilesystemOperation::CreateDirectory { path }
                    | FilesystemOperation::DeletePath { path } => (Some(path.clone()), None),
                    FilesystemOperation::CopyPath { source, destination }
                    | FilesystemOperation::MovePath { source, destination } => {
                        (Some(source.clone()), Some(destination.clone()))
                    }
                };
                let source = source.and_then(|path| self.agent_operation_write_path(&path));
                let destination =
                    destination.and_then(|path| self.agent_operation_write_path(&path));
                Some(AgentOperationKey::Filesystem {
                    operation: operation.tool_name().to_string(),
                    source,
                    destination,
                })
            }
            ApprovalKind::TerminalCreate { request } => {
                let invocation = self.terminal_trust_invocation(request)?;
                Some(AgentOperationKey::Terminal {
                    executable: invocation.executable,
                    argv: invocation.argv,
                })
            }
            _ => None,
        }
    }

    /// Consumes one alignment grant for the queued prompt, if any, according
    /// to the configured `[agents.approval] alignment` mode.  Denies win over
    /// allows for the same operation, matching session-policy precedence.
    /// `exact` mode never resolves on a heuristic grant; it only records
    /// would-resolve candidate counts.
    pub(super) fn agent_permission_alignment(
        &mut self,
        prompt: &ApprovalPrompt,
    ) -> AgentPermissionAlignment {
        let mode = self.config.agents.approval.alignment;
        if mode == AgentAlignmentMode::Off {
            return AgentPermissionAlignment::None;
        }
        // Do not consume an alignment grant for a terminal that cannot be
        // dispatched under the configured sandbox policy; the bridge keeps the
        // explicit approval path instead of running unsandboxed.
        if matches!(prompt.kind, ApprovalKind::TerminalCreate { .. })
            && !self.terminal_auto_dispatch_allowed(prompt)
        {
            return AgentPermissionAlignment::None;
        }
        let Some(key) = self.agent_operation_key_for_prompt(prompt) else {
            return AgentPermissionAlignment::None;
        };
        let now = self.trust_clock.now();
        let session_id = prompt.session_id.as_str();
        if self.agents.agent_permissions.take_matching(
            session_id,
            &key,
            AgentGrantDecision::Deny,
            now,
        ) {
            self.agents.alignment_stats.exact_resolved += 1;
            return AgentPermissionAlignment::Deny;
        }
        if self.agents.agent_permissions.take_matching(
            session_id,
            &key,
            AgentGrantDecision::Allow,
            now,
        ) {
            self.agents.alignment_stats.exact_resolved += 1;
            return AgentPermissionAlignment::Allow;
        }
        let class = key.class();
        if mode == AgentAlignmentMode::Heuristic {
            match self.agents.agent_permissions.take_matching_heuristic(
                session_id,
                class,
                AgentGrantDecision::Deny,
                now,
            ) {
                HeuristicMatch::Grant => {
                    self.agents.alignment_stats.heuristic_resolved += 1;
                    return AgentPermissionAlignment::Deny;
                }
                HeuristicMatch::Candidate => {
                    self.agents.alignment_stats.heuristic_would_resolve += 1;
                }
                HeuristicMatch::None => {}
            }
            match self.agents.agent_permissions.take_matching_heuristic(
                session_id,
                class,
                AgentGrantDecision::Allow,
                now,
            ) {
                HeuristicMatch::Grant => {
                    self.agents.alignment_stats.heuristic_resolved += 1;
                    return AgentPermissionAlignment::Allow;
                }
                HeuristicMatch::Candidate => {
                    self.agents.alignment_stats.heuristic_would_resolve += 1;
                }
                HeuristicMatch::None => {}
            }
            return AgentPermissionAlignment::None;
        }
        // Exact mode: candidates only measure what heuristic mode would do.
        let deny_hit = self.agents.agent_permissions.observe_candidate(
            session_id,
            class,
            AgentGrantDecision::Deny,
            now,
        );
        let allow_hit = !deny_hit
            && self.agents.agent_permissions.observe_candidate(
                session_id,
                class,
                AgentGrantDecision::Allow,
                now,
            );
        if deny_hit || allow_hit {
            self.agents.alignment_stats.heuristic_would_resolve += 1;
        }
        AgentPermissionAlignment::None
    }

    /// Records an ACP preflight decision that settled without a UI prompt.
    /// Saved/configured `AllowAlways` and `RejectAlways` decisions then cover
    /// the matching bridge operation instead of prompting a second time.
    pub(crate) fn record_auto_resolved_permission(
        &mut self,
        session_id: &str,
        tool_call: &ToolCallUpdate,
        option_kind: Option<PermissionOptionKind>,
    ) {
        let mode = self.config.agents.approval.alignment;
        if mode == AgentAlignmentMode::Off {
            return;
        }
        let Some(option_kind) = option_kind else {
            return;
        };
        let now = self.trust_clock.now();
        let keys = self.agent_operation_keys_for_tool_call(tool_call);
        if !keys.is_empty() {
            for key in keys {
                self.agents.agent_permissions.record_agent_option(
                    session_id,
                    key,
                    option_kind,
                    now,
                );
            }
            return;
        }
        let Some((decision, once)) = grant_for_option_kind(option_kind) else {
            return;
        };
        // No ee-validated identity: `heuristic` records a class-scoped grant
        // only; a payload with no known class records a counting-only
        // candidate and never a session-wide wildcard.
        let class = self.agent_operation_class_for_tool_call(tool_call);
        let candidate = mode == AgentAlignmentMode::Exact;
        self.agents
            .agent_permissions
            .record_heuristic_decision(session_id, class, decision, once, candidate, now);
        if candidate {
            self.agents.alignment_stats.heuristic_candidates += 1;
        }
    }

    /// Dispatches an aligned allow with its own audit reason and transcript
    /// notice so the automatic decision stays visible.
    pub(super) fn resolve_agent_permission_allow(
        &mut self,
        mut prompt: ApprovalPrompt,
        operation: &TrustOperation,
        session_id: &str,
    ) {
        let decision = TrustDecision::allow(DecisionReason::AgentPermissionAllow, None);
        self.push_trust_audit(operation, &decision, session_id);
        let summary = String::from("auto-approved (agent permission already granted)");
        if let Some(thread_index) = prompt.thread_index
            && let Some(thread) = self.agents.threads.get_mut(thread_index)
        {
            thread.push_turn_notice(summary.clone());
        }
        self.backend.status_message = Some(summary);
        prompt.auto_sandboxed = self.terminal_auto_sandboxed(&prompt);
        self.resolve_approval(prompt, ApprovalChoice::AllowOnce);
    }

    /// Denies a bridge request the user already rejected on the agent's own
    /// permission prompt.
    pub(super) fn resolve_agent_permission_deny(
        &mut self,
        prompt: ApprovalPrompt,
        operation: &TrustOperation,
        session_id: &str,
    ) {
        let decision = TrustDecision::deny(DecisionReason::AgentPermissionDeny, None);
        self.push_trust_audit(operation, &decision, session_id);
        self.resolve_policy_deny(prompt, &decision);
    }
}

#[cfg(test)]
#[path = "agent_permissions_tests.rs"]
mod tests;
