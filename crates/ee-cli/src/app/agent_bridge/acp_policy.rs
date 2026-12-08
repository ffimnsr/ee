//! Unified ACP permission policy.
//!
//! The host broker consults this policy before it asks the client. It runs the
//! same pure evaluator as the bridge approval path, so built-in safeguards,
//! deny > ask > allow precedence, workspace identity, and agent scope cannot
//! drift between the agent's own permission prompt and the host bridge.
//!
//! Saved `AllowAlways`/`RejectAlways` permits live in the unified trust
//! document. Configured `[agents.permissions]` entries are layered on top as
//! in-memory wildcard patterns; they are never persisted.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ee_agent_host::{
    AcpPermissionContext, AcpPermissionDecider, AcpPermissionDecision, PermissionEffect,
    PermissionRuleset, PermissionSideEffect, PermissionTarget,
};
use ee_agent_protocol::{ToolCallUpdate, ToolCallUpdateFields};

use super::approval::ToolApprovalMode;

use crate::policy::{
    ACP_PERMISSION_IDENTITY_VERSION, DecisionReason, OperationIdentity, PolicyInput,
    SafeguardMatch, SessionPolicy, TransportKind, TrustCategory, TrustEffect, TrustOperation,
    TrustOutcome, TrustRule, TrustRuleScope, TrustStoreDocument, UsageSnapshot, WorkspaceIdentity,
    evaluate, inspect_path_escape, inspect_protected_state_path, inspect_special_file,
    inspect_terminal_command, parse_terminal_command, resolve_command_cwd,
};

/// Snapshot-based decider built from the effective trust document and the
/// layered `[agents.permissions]` config.
#[derive(Debug)]
pub(crate) struct UnifiedAcpPermissionPolicy {
    workspace: WorkspaceIdentity,
    primary_root: PathBuf,
    workspace_roots: Vec<PathBuf>,
    protected_paths: Vec<PathBuf>,
    home: Option<PathBuf>,
    trusted: bool,
    document: TrustStoreDocument,
    configured: Vec<TrustRule>,
    session: SessionPolicy,
    safe_read_enabled: bool,
    trusted_write_enabled: bool,
    workspace_execute_enabled: bool,
    workspace_execute_unrestricted: bool,
    mcp_server_trust: Option<crate::policy::McpServerTrust>,
    /// Per-session `/approval` mode. `default` leaves every decision to the
    /// unified evaluator; `autopilot`/`bypass` may lift a `Confirm` to `Allow`
    /// only when the workspace is trusted and the agent mode allows side
    /// effects. `Deny` is never lifted.
    approval_modes: BTreeMap<String, ToolApprovalMode>,
}

impl UnifiedAcpPermissionPolicy {
    /// Builds one decider snapshot. Callers rebuild it after any trust,
    /// config, or workspace mutation so the host never serves stale authority.
    fn from_inputs(inputs: AcpPolicyInputs) -> Self {
        let configured = configured_patterns(inputs.workspace, &inputs.configured);
        Self {
            workspace: inputs.workspace,
            primary_root: inputs.primary_root,
            workspace_roots: inputs.workspace_roots,
            protected_paths: inputs.protected_paths,
            home: inputs.home,
            trusted: inputs.trusted,
            document: inputs.document,
            configured,
            session: inputs.session,
            safe_read_enabled: inputs.safe_read_enabled,
            trusted_write_enabled: inputs.trusted_write_enabled,
            workspace_execute_enabled: inputs.workspace_execute_enabled,
            workspace_execute_unrestricted: inputs.workspace_execute_unrestricted,
            mcp_server_trust: inputs.mcp_server_trust,
            approval_modes: inputs.approval_modes,
        }
    }

    fn operation(&self, context: &AcpPermissionContext<'_>) -> TrustOperation {
        let target = PermissionTarget::from_tool_call(context.tool_call);
        TrustOperation {
            workspace: self.workspace,
            agent: context.agent.map(str::to_string),
            transport: TransportKind::Acp,
            category: TrustCategory::AcpPermission,
            identity: OperationIdentity::AcpPermission {
                action: target.action,
                resource: target.resource,
                class: target.side_effect.label().to_string(),
            },
        }
    }

    /// Maps the ACP tool call onto the shared operation vocabulary so the
    /// command/write/read rules and grants apply to agent-owned prompts too.
    fn real_operation(&self, context: &AcpPermissionContext<'_>) -> TrustOperation {
        let target = PermissionTarget::from_tool_call(context.tool_call);
        let fields = &context.tool_call.fields;
        let (category, identity) = match fields.kind {
            Some(ee_agent_protocol::ToolKind::Execute) => match command_parts(context.tool_call) {
                Some((executable, argv, _cwd)) => {
                    (TrustCategory::Execute, OperationIdentity::Command { executable, argv })
                }
                None => (
                    TrustCategory::Execute,
                    OperationIdentity::native_tool(&target.action)
                        .unwrap_or(OperationIdentity::Unknown),
                ),
            },
            Some(
                ee_agent_protocol::ToolKind::Read
                | ee_agent_protocol::ToolKind::Search
                | ee_agent_protocol::ToolKind::Think
                | ee_agent_protocol::ToolKind::Fetch,
            ) => {
                match path_argument(context.tool_call).and_then(|path| self.relative_path(&path)) {
                    Some(relative_path) => (
                        TrustCategory::Read,
                        OperationIdentity::ReadPath { relative_path, byte_count: None },
                    ),
                    None => (
                        TrustCategory::Read,
                        OperationIdentity::native_tool(&target.action)
                            .unwrap_or(OperationIdentity::Unknown),
                    ),
                }
            }
            Some(ee_agent_protocol::ToolKind::Edit) => {
                match path_argument(context.tool_call).and_then(|path| self.relative_path(&path)) {
                    Some(relative_path) => (
                        TrustCategory::WriteModify,
                        OperationIdentity::Write {
                            relative_path,
                            file_count: 1,
                            total_bytes: None,
                            max_file_bytes: None,
                        },
                    ),
                    None => (
                        TrustCategory::WriteModify,
                        OperationIdentity::native_tool(&target.action)
                            .unwrap_or(OperationIdentity::Unknown),
                    ),
                }
            }
            Some(ee_agent_protocol::ToolKind::Delete) => {
                match path_argument(context.tool_call).and_then(|path| self.relative_path(&path)) {
                    Some(source_path) => (
                        TrustCategory::Delete,
                        OperationIdentity::Filesystem {
                            operation: crate::policy::FilesystemOperationKind::Delete,
                            source_path: Some(source_path),
                            destination_path: None,
                        },
                    ),
                    None => (
                        TrustCategory::Delete,
                        OperationIdentity::native_tool(&target.action)
                            .unwrap_or(OperationIdentity::Unknown),
                    ),
                }
            }
            Some(ee_agent_protocol::ToolKind::Move) => move_identity(context.tool_call, self)
                .unwrap_or_else(|| {
                    (
                        TrustCategory::WriteModify,
                        OperationIdentity::native_tool(&target.action)
                            .unwrap_or(OperationIdentity::Unknown),
                    )
                }),
            _ => (
                match target.side_effect {
                    PermissionSideEffect::Read => TrustCategory::Read,
                    PermissionSideEffect::Write => TrustCategory::WriteModify,
                    PermissionSideEffect::Execute => TrustCategory::Execute,
                    _ => TrustCategory::Unknown,
                },
                OperationIdentity::native_tool(&target.action)
                    .unwrap_or(OperationIdentity::Unknown),
            ),
        };
        TrustOperation {
            workspace: self.workspace,
            agent: context.agent.map(str::to_string),
            transport: TransportKind::Acp,
            category,
            identity,
        }
    }

    fn relative_path(&self, path: &std::path::Path) -> Option<String> {
        let absolute =
            if path.is_absolute() { path.to_path_buf() } else { self.primary_root.join(path) };
        let root =
            std::fs::canonicalize(&self.primary_root).unwrap_or_else(|_| self.primary_root.clone());
        let canonical = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        let relative = canonical.strip_prefix(&root).ok()?;
        if relative.as_os_str().is_empty() {
            return None;
        }
        Some(
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
        )
    }

    fn evaluate_operation(
        &self,
        operation: &TrustOperation,
        rules: &[TrustRule],
        built_in_deny: Option<SafeguardMatch>,
        session_id: &str,
        fingerprint: &str,
    ) -> crate::policy::TrustDecision {
        let usage = UsageSnapshot::new(std::collections::BTreeMap::new());
        let tool_key = operation.tool_key();
        evaluate(&PolicyInput {
            session_id,
            fingerprint,
            operation,
            session: &self.session,
            rules,
            now: std::time::SystemTime::now(),
            usage: &usage,
            workspace_enabled: self.trusted,
            safe_read_enabled: self.safe_read_enabled,
            trusted_write_enabled: self.trusted_write_enabled,
            workspace_execute_enabled: self.workspace_execute_enabled,
            workspace_execute_unrestricted: self.workspace_execute_unrestricted,
            mcp_server_trust: self.mcp_server_trust.as_ref(),
            built_in_deny,
            tool_default: self
                .document
                .tool_defaults
                .iter()
                .find(|rule| rule.tool == tool_key)
                .map(|rule| rule.effect),
            category_default: self
                .document
                .category_defaults
                .iter()
                .find(|rule| rule.category == operation.category)
                .map(|rule| rule.effect),
            global_default: Some(self.document.global_default),
        })
    }

    fn safeguard(&self, tool_call: &ToolCallUpdate) -> Option<SafeguardMatch> {
        if let Some((command, args, cwd)) = command_parts(tool_call) {
            let cwd = cwd.unwrap_or_else(|| self.primary_root.clone());
            if let Ok(cwd) = resolve_command_cwd(&cwd, &self.workspace_roots)
                && let Some(safeguard) = inspect_terminal_command(
                    &command,
                    &args,
                    &cwd,
                    &self.workspace_roots,
                    self.home.as_deref(),
                    &self.protected_paths,
                )
            {
                return Some(safeguard);
            }
        }
        if let Some(path) = path_argument(tool_call) {
            let path = if path.is_absolute() { path } else { self.primary_root.join(path) };
            if let Some(safeguard) = inspect_protected_state_path(&path, &self.protected_paths)
                .or_else(|| inspect_special_file(&path))
                .or_else(|| inspect_path_escape(&path, &self.workspace_roots))
            {
                return Some(safeguard);
            }
        }
        None
    }
}

impl AcpPermissionDecider for UnifiedAcpPermissionPolicy {
    fn decide(&self, context: &AcpPermissionContext<'_>) -> AcpPermissionDecision {
        let target = PermissionTarget::from_tool_call(context.tool_call);
        let side_effects_blocked = !context.side_effects_allowed
            && !matches!(target.side_effect, PermissionSideEffect::Read);
        let mut rules = self.document.rules.clone();
        if self.trusted {
            rules.extend(self.configured.iter().cloned());
        } else {
            // Untrusted workspaces strip every persistent `Allow` rule and
            // every configured allow pattern; only host denies and
            // mandatory-confirm patterns stay active.
            rules.retain(|rule| rule.effect() != TrustEffect::Allow);
            rules.extend(
                self.configured.iter().filter(|rule| rule.effect() != TrustEffect::Allow).cloned(),
            );
        }
        let (acp_rules, real_rules): (Vec<TrustRule>, Vec<TrustRule>) = rules
            .into_iter()
            .partition(|rule| matches!(rule.untemplated(), TrustRule::AcpPermission(_)));
        let acp_operation = self.operation(context);
        let real_operation = self.real_operation(context);
        let safeguard = self.safeguard(context.tool_call);
        // Live session identity: a session-scoped bridge decision recorded for
        // the same operation must reach the ACP preflight instead of a
        // hardcoded pseudo-session.
        let session_id = context.session_id.map_or("acp-preflight", |id| id.0.as_ref());
        let acp_fingerprint = session_fingerprint(&acp_operation, &self.primary_root);
        let real_fingerprint = session_fingerprint(&real_operation, &self.primary_root);
        let acp_decision = self.evaluate_operation(
            &acp_operation,
            &acp_rules,
            safeguard,
            session_id,
            &acp_fingerprint,
        );
        let real_decision = self.evaluate_operation(
            &real_operation,
            &real_rules,
            safeguard,
            session_id,
            &real_fingerprint,
        );
        let mut outcome = combine_outcomes(acp_decision.outcome, real_decision.outcome);
        // `/approval` is a host tool-approval mode, not a new achieve-anything
        // switch: it only lifts `Confirm`, and only for a trusted workspace
        // whose agent mode permits implicit side effects. Built-in denies and
        // mandatory confirms always win.
        if outcome == TrustOutcome::Confirm
            && self.trusted
            && context.side_effects_allowed
            && real_decision.reason != DecisionReason::MandatoryConfirm
        {
            match self.approval_modes.get(session_id).copied().unwrap_or_default() {
                ToolApprovalMode::Bypass => outcome = TrustOutcome::Allow,
                ToolApprovalMode::Autopilot
                    if matches!(
                        real_operation.category,
                        TrustCategory::WriteCreate
                            | TrustCategory::WriteModify
                            | TrustCategory::Delete
                            | TrustCategory::Execute
                    ) =>
                {
                    outcome = TrustOutcome::Allow;
                }
                ToolApprovalMode::Default | ToolApprovalMode::Autopilot => {}
            }
        }
        let reason = if real_decision.outcome != TrustOutcome::Confirm {
            real_decision.reason
        } else {
            acp_decision.reason
        };
        match outcome {
            TrustOutcome::Deny => AcpPermissionDecision::Deny,
            TrustOutcome::Allow if side_effects_blocked => AcpPermissionDecision::Ask,
            TrustOutcome::Allow => AcpPermissionDecision::Allow,
            TrustOutcome::Confirm
                if side_effects_blocked && reason != DecisionReason::MandatoryConfirm =>
            {
                AcpPermissionDecision::Ask
            }
            TrustOutcome::Confirm => AcpPermissionDecision::Ask,
        }
    }
}

/// Stable per-session fingerprint for one operation. Mirrors the bridge's
/// `approval_fingerprint` where the two paths can overlap (`terminal:` and
/// `write:`), so a session decision made in the bridge reaches the ACP
/// preflight for the equivalent operation.
fn session_fingerprint(operation: &TrustOperation, primary_root: &std::path::Path) -> String {
    match &operation.identity {
        OperationIdentity::Command { executable, argv } => {
            let mut command = executable.clone();
            for token in argv {
                command.push('\u{1f}');
                command.push_str(token);
            }
            format!("terminal:{command}")
        }
        OperationIdentity::Write { relative_path, .. } => {
            format!("write:{}", primary_root.join(relative_path).display())
        }
        identity => format!("acp:{identity:?}"),
    }
}

/// Deny wins over allow; either engine allowing is enough when the other has
/// no matching rule (a saved ACP permit and a real command rule are additive).
fn combine_outcomes(left: TrustOutcome, right: TrustOutcome) -> TrustOutcome {
    if left == TrustOutcome::Deny || right == TrustOutcome::Deny {
        TrustOutcome::Deny
    } else if left == TrustOutcome::Allow || right == TrustOutcome::Allow {
        TrustOutcome::Allow
    } else {
        TrustOutcome::Confirm
    }
}

/// Converts one `[agents.permissions]` value into in-memory pattern rules.
fn configured_patterns(workspace: WorkspaceIdentity, value: &serde_json::Value) -> Vec<TrustRule> {
    let Ok(ruleset) = PermissionRuleset::from_value(value) else {
        // A malformed configured ruleset must never grant authority. The host
        // bridge builder already fails closed deny-all for its own layer; the
        // preflight simply ignores unparsable patterns.
        return Vec::new();
    };
    ruleset
        .rules()
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            TrustRule::AcpPermission(crate::policy::AcpPermissionRule {
                id: format!("config_permission_{index:04}"),
                effect: match rule.effect {
                    PermissionEffect::Allow => TrustEffect::Allow,
                    PermissionEffect::Ask => TrustEffect::Confirm,
                    PermissionEffect::Deny => TrustEffect::Deny,
                },
                scope: TrustRuleScope {
                    workspace,
                    agent: rule.agent.clone(),
                    expires_at: None,
                    max_uses: None,
                },
                action: rule.action.clone(),
                resource: rule.resource.clone(),
                identity_version: ACP_PERMISSION_IDENTITY_VERSION,
                legacy: false,
                pattern: true,
            })
        })
        .collect()
}

fn command_parts(tool_call: &ToolCallUpdate) -> Option<(String, Vec<String>, Option<PathBuf>)> {
    let raw = tool_call.fields.raw_input.as_ref()?;
    let cwd = raw.get("cwd").and_then(serde_json::Value::as_str).map(PathBuf::from);
    match raw.get("command")? {
        serde_json::Value::String(text) => {
            let (executable, argv) = parse_terminal_command(text, &[]).ok()?;
            Some((executable, argv, cwd))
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
            Some((executable, tokens, cwd))
        }
        _ => None,
    }
}

fn path_argument(tool_call: &ToolCallUpdate) -> Option<PathBuf> {
    let fields: &ToolCallUpdateFields = &tool_call.fields;
    if let Some(input) = fields.raw_input.as_ref().and_then(serde_json::Value::as_object) {
        for key in ["file_path", "filePath", "path"] {
            if let Some(value) = input.get(key).and_then(serde_json::Value::as_str) {
                return Some(PathBuf::from(value));
            }
        }
    }
    fields.locations.as_ref()?.first().map(|location| location.path.clone())
}

fn move_identity(
    tool_call: &ToolCallUpdate,
    policy: &UnifiedAcpPermissionPolicy,
) -> Option<(TrustCategory, OperationIdentity)> {
    let source = path_argument(tool_call).and_then(|path| policy.relative_path(&path))?;
    let input = tool_call.fields.raw_input.as_ref()?.as_object()?;
    let destination = ["destination", "destination_path", "destinationPath", "new_path", "to"]
        .into_iter()
        .find_map(|key| input.get(key).and_then(serde_json::Value::as_str))
        .and_then(|path| policy.relative_path(&PathBuf::from(path)))?;
    Some((
        TrustCategory::WriteModify,
        OperationIdentity::Filesystem {
            operation: crate::policy::FilesystemOperationKind::Rename,
            source_path: Some(source),
            destination_path: Some(destination),
        },
    ))
}

/// App-owned policy snapshot inputs, collected on the editor thread.
pub(crate) struct AcpPolicyInputs {
    pub workspace: WorkspaceIdentity,
    pub primary_root: PathBuf,
    pub workspace_roots: Vec<PathBuf>,
    pub protected_paths: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub trusted: bool,
    pub document: TrustStoreDocument,
    pub configured: serde_json::Value,
    pub session: SessionPolicy,
    pub safe_read_enabled: bool,
    pub trusted_write_enabled: bool,
    pub workspace_execute_enabled: bool,
    pub workspace_execute_unrestricted: bool,
    pub mcp_server_trust: Option<crate::policy::McpServerTrust>,
    /// Current per-session `/approval` modes (`app.agents.approval_modes`).
    pub approval_modes: BTreeMap<String, ToolApprovalMode>,
}

impl AcpPolicyInputs {
    pub(crate) fn build(self) -> UnifiedAcpPermissionPolicy {
        UnifiedAcpPermissionPolicy::from_inputs(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{
        ACP_PERMISSION_IDENTITY_VERSION, AcpPermissionRule, FallbackEffect, TrustEffect, TrustRule,
        TrustRuleScope, WorkspaceIdentity,
    };
    use ee_agent_protocol::SessionId;

    fn workspace() -> WorkspaceIdentity {
        WorkspaceIdentity::from_canonical_root_bytes(b"/workspace")
    }

    fn rule(effect: TrustEffect, action: &str, resource: &str, agent: Option<&str>) -> TrustRule {
        TrustRule::AcpPermission(AcpPermissionRule {
            id: format!("rule_{action}_{resource}"),
            effect,
            scope: TrustRuleScope {
                workspace: workspace(),
                agent: agent.map(str::to_string),
                expires_at: None,
                max_uses: None,
            },
            action: action.to_string(),
            resource: resource.to_string(),
            identity_version: ACP_PERMISSION_IDENTITY_VERSION,
            legacy: false,
            pattern: false,
        })
    }

    fn document(rules: Vec<TrustRule>) -> TrustStoreDocument {
        TrustStoreDocument {
            workspace: workspace(),
            workspace_enabled: true,
            rules,
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: FallbackEffect::Confirm,
        }
    }

    fn tool_call(title: &str, kind: &str, raw: serde_json::Value) -> ToolCallUpdate {
        serde_json::from_value(serde_json::json!({
            "toolCallId": "call-1",
            "title": title,
            "name": "bash",
            "kind": kind,
            "rawInput": raw,
        }))
        .expect("tool call")
    }

    fn policy(
        document: TrustStoreDocument,
        configured: serde_json::Value,
    ) -> UnifiedAcpPermissionPolicy {
        policy_with_trust(document, configured, true)
    }

    fn policy_with_trust(
        document: TrustStoreDocument,
        configured: serde_json::Value,
        trusted: bool,
    ) -> UnifiedAcpPermissionPolicy {
        AcpPolicyInputs {
            workspace: workspace(),
            primary_root: PathBuf::from("/workspace"),
            workspace_roots: vec![PathBuf::from("/workspace")],
            protected_paths: Vec::new(),
            home: None,
            trusted,
            document,
            configured,
            session: SessionPolicy::default(),
            safe_read_enabled: trusted,
            trusted_write_enabled: trusted,
            workspace_execute_enabled: false,
            workspace_execute_unrestricted: false,
            mcp_server_trust: None,
            approval_modes: BTreeMap::new(),
        }
        .build()
    }

    fn command_rule(effect: TrustEffect, executable: &str, argv: &[&str]) -> TrustRule {
        TrustRule::Command(crate::policy::CommandRule {
            id: format!("command_{executable}"),
            effect,
            scope: TrustRuleScope {
                workspace: workspace(),
                agent: None,
                expires_at: None,
                max_uses: None,
            },
            executable: executable.to_string(),
            match_mode: crate::policy::MatchMode::ArgvExact,
            argv: argv.iter().map(|value| (*value).to_string()).collect(),
        })
    }

    fn decide(
        policy: &UnifiedAcpPermissionPolicy,
        call: &ToolCallUpdate,
        side_effects_allowed: bool,
    ) -> AcpPermissionDecision {
        let session = SessionId::new("s1");
        policy.decide(&AcpPermissionContext {
            session_id: Some(&session),
            agent: Some("opencode"),
            tool_call: call,
            side_effects_allowed,
        })
    }

    #[test]
    fn saved_allow_and_deny_match_exactly_with_agent_scope() {
        let call = tool_call("run", "execute", serde_json::json!({ "command": "cargo test" }));
        let allow = policy(
            document(vec![rule(TrustEffect::Allow, "bash", "cargo test", Some("opencode"))]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&allow, &call, true), AcpPermissionDecision::Allow);

        let other_agent = policy(
            document(vec![rule(TrustEffect::Allow, "bash", "cargo test", Some("other"))]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&other_agent, &call, true), AcpPermissionDecision::Ask);

        let deny = policy(
            document(vec![rule(TrustEffect::Deny, "bash", "cargo test", None)]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&deny, &call, true), AcpPermissionDecision::Deny);
    }

    #[test]
    fn read_only_mode_blocks_auto_allowed_side_effects_but_not_denies() {
        let call = tool_call("run", "execute", serde_json::json!({ "command": "cargo test" }));
        let allow = policy(
            document(vec![rule(TrustEffect::Allow, "bash", "cargo test", None)]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&allow, &call, false), AcpPermissionDecision::Ask);

        let deny = policy(
            document(vec![rule(TrustEffect::Deny, "bash", "cargo test", None)]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&deny, &call, false), AcpPermissionDecision::Deny);
    }

    #[test]
    fn configured_patterns_use_wildcards_and_class_aliases() {
        let call = tool_call("edit", "edit", serde_json::json!({ "path": "src/a.rs" }));
        let configured = serde_json::json!({ "class:write": "allow" });
        let decider = policy(document(Vec::new()), configured);
        assert_eq!(decide(&decider, &call, true), AcpPermissionDecision::Allow);

        let wildcard =
            policy(document(Vec::new()), serde_json::json!({ "bash": { "cargo *": "deny" } }));
        let terminal = tool_call("run", "execute", serde_json::json!({ "command": "cargo test" }));
        assert_eq!(decide(&wildcard, &terminal, true), AcpPermissionDecision::Deny);
    }

    #[test]
    fn real_command_rules_apply_to_acp_execute_requests() {
        let call = tool_call("run", "execute", serde_json::json!({ "command": "cargo test" }));
        let decider = policy(
            document(vec![command_rule(TrustEffect::Allow, "cargo", &["test"])]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&decider, &call, true), AcpPermissionDecision::Allow);

        let untrusted = policy_with_trust(
            document(vec![command_rule(TrustEffect::Allow, "cargo", &["test"])]),
            serde_json::Value::Null,
            false,
        );
        assert_eq!(decide(&untrusted, &call, true), AcpPermissionDecision::Ask);
    }

    #[test]
    fn real_command_deny_wins_over_saved_acp_allow() {
        let call = tool_call("run", "execute", serde_json::json!({ "command": "cargo test" }));
        let decider = policy(
            document(vec![
                rule(TrustEffect::Allow, "bash", "cargo test", None),
                command_rule(TrustEffect::Deny, "cargo", &["test"]),
            ]),
            serde_json::Value::Null,
        );
        assert_eq!(decide(&decider, &call, true), AcpPermissionDecision::Deny);
    }

    #[test]
    fn live_session_policy_reaches_the_acp_preflight_for_the_real_session() {
        let mut policy = policy_with_trust(document(Vec::new()), serde_json::Value::Null, true);
        policy.session.record(
            "s1",
            "terminal:cargo\u{1f}test",
            crate::policy::SessionChoice::Allow,
        );
        let call = tool_call("Run", "execute", serde_json::json!({ "command": "cargo test" }));
        assert_eq!(
            decide(&policy, &call, true),
            AcpPermissionDecision::Allow,
            "a session allow recorded for the live session id must be reachable"
        );
        let other = SessionId::new("s2");
        assert_eq!(
            policy.decide(&AcpPermissionContext {
                session_id: Some(&other),
                agent: None,
                tool_call: &call,
                side_effects_allowed: true,
            }),
            AcpPermissionDecision::Ask,
            "a session allow must never leak to a different session"
        );
    }

    #[test]
    fn bypass_mode_lifts_confirm_but_never_a_deny() {
        let mut policy = policy_with_trust(document(Vec::new()), serde_json::Value::Null, true);
        policy.approval_modes.insert(String::from("s1"), ToolApprovalMode::Bypass);
        let write = tool_call(
            "Edit",
            "edit",
            serde_json::json!({ "path": "/workspace/src/main.rs", "content": "x" }),
        );
        assert_eq!(decide(&policy, &write, true), AcpPermissionDecision::Allow);
        assert_eq!(
            decide(&policy, &write, false),
            AcpPermissionDecision::Ask,
            "bypass still respects a read-only agent mode"
        );

        let mut denied = policy_with_trust(document(Vec::new()), serde_json::json!("deny"), true);
        denied.approval_modes.insert(String::from("s1"), ToolApprovalMode::Bypass);
        assert_eq!(decide(&denied, &write, true), AcpPermissionDecision::Deny);
    }

    #[test]
    fn built_in_safeguards_run_before_any_allow_rule() {
        let call = tool_call(
            "write",
            "edit",
            serde_json::json!({ "path": "/workspace/.git/hooks/pre-commit", "content": "x" }),
        );
        let decider = AcpPolicyInputs {
            workspace: workspace(),
            primary_root: PathBuf::from("/workspace"),
            workspace_roots: vec![PathBuf::from("/workspace")],
            protected_paths: vec![PathBuf::from("/workspace/.git/hooks/pre-commit")],
            home: None,
            trusted: true,
            document: document(vec![rule(TrustEffect::Allow, "*", "*", None)]),
            configured: serde_json::Value::Null,
            session: SessionPolicy::default(),
            safe_read_enabled: true,
            trusted_write_enabled: true,
            workspace_execute_enabled: false,
            workspace_execute_unrestricted: false,
            mcp_server_trust: None,
            approval_modes: BTreeMap::new(),
        }
        .build();
        // The rule is exact (`*` is not a wildcard for persisted permits), but
        // the safeguard still runs first and returns a hard deny.
        assert_eq!(decide(&decider, &call, true), AcpPermissionDecision::Deny);
    }
}
