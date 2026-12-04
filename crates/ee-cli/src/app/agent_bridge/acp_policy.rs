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

use std::path::PathBuf;

use ee_agent_host::{
    AcpPermissionContext, AcpPermissionDecider, AcpPermissionDecision, PermissionEffect,
    PermissionRuleset, PermissionSideEffect, PermissionTarget,
};
use ee_agent_protocol::{ToolCallUpdate, ToolCallUpdateFields};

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
        let operation = self.operation(context);
        let target = PermissionTarget::from_tool_call(context.tool_call);
        // Read-only or unclassified modes keep side effects on the explicit
        // approval path. Deny rules below still win.
        let side_effects_blocked = !context.side_effects_allowed
            && !matches!(target.side_effect, PermissionSideEffect::Read);
        let mut rules = self.document.rules.clone();
        if self.trusted {
            rules.extend(self.configured.iter().cloned());
        } else {
            // Untrusted workspaces keep host denies and bounded allows; the
            // configured host-global patterns still apply (they are user
            // authority, not repository authority).
            rules.retain(|rule| {
                !(rule.effect() == TrustEffect::Allow
                    && rule.scope().expires_at.is_none()
                    && rule.scope().max_uses.is_none())
            });
            rules.extend(self.configured.iter().cloned());
        }
        let usage = UsageSnapshot::new(std::collections::BTreeMap::new());
        let session = SessionPolicy::default();
        let document = &self.document;
        let tool_key = operation.tool_key();
        let decision = evaluate(&PolicyInput {
            session_id: context.session_id.map(|id| id.0.as_ref()).unwrap_or("acp-preflight"),
            fingerprint: "acp-permission",
            operation: &operation,
            session: &session,
            rules: &rules,
            now: std::time::SystemTime::now(),
            usage: &usage,
            workspace_enabled: self.trusted,
            safe_read_enabled: false,
            trusted_write_enabled: false,
            workspace_execute_enabled: false,
            workspace_execute_unrestricted: false,
            mcp_server_trust: None,
            built_in_deny: self.safeguard(context.tool_call),
            tool_default: document
                .tool_defaults
                .iter()
                .find(|rule| rule.tool == tool_key)
                .map(|rule| rule.effect),
            category_default: document
                .category_defaults
                .iter()
                .find(|rule| rule.category == operation.category)
                .map(|rule| rule.effect),
            global_default: Some(document.global_default),
        });
        match decision.outcome {
            TrustOutcome::Deny => AcpPermissionDecision::Deny,
            TrustOutcome::Allow if side_effects_blocked => AcpPermissionDecision::Ask,
            TrustOutcome::Allow => AcpPermissionDecision::Allow,
            TrustOutcome::Confirm
                if side_effects_blocked && decision.reason != DecisionReason::MandatoryConfirm =>
            {
                AcpPermissionDecision::Ask
            }
            TrustOutcome::Confirm => AcpPermissionDecision::Ask,
        }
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
        AcpPolicyInputs {
            workspace: workspace(),
            primary_root: PathBuf::from("/workspace"),
            workspace_roots: vec![PathBuf::from("/workspace")],
            protected_paths: Vec::new(),
            home: None,
            trusted: true,
            document,
            configured,
        }
        .build()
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
        }
        .build();
        // The rule is exact (`*` is not a wildcard for persisted permits), but
        // the safeguard still runs first and returns a hard deny.
        assert_eq!(decide(&decider, &call, true), AcpPermissionDecision::Deny);
    }
}
