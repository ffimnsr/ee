//! Conservative default tool policy.
//!
//! Read tools are allowed by default; write, execute, and delegate tools
//! fail closed unless explicitly allowed.  Delegate tools are additionally
//! bounded by subagent depth and parallel-count limits (subagent phase).

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::destructive_policy::SideEffectSubclass;
use crate::permission_rules::{PermissionEffect, PermissionSideEffect, PermissionTarget};
use crate::tools::{SideEffectClass, ToolDefinition};
use crate::workspace_scope::WorkspaceScope;

mod external;

/// Policy knobs for side-effect classes.
///
/// Defaults fail closed: only read-class tools are allowed, and delegate
/// tools are denied outright until explicitly enabled.  Destructive
/// side-effect subclasses (delete, overwrite, terminal kill, ...) are denied
/// by default even when their class is allowed, and terminal kills require
/// the target terminal to be owned by the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPolicy {
    /// Whether read-class tools are allowed.
    pub allow_read: bool,
    /// Whether write-class tools are allowed.
    pub allow_write: bool,
    /// Whether execute-class tools are allowed.
    pub allow_execute: bool,
    /// Whether delegate-class tools are allowed.
    pub allow_delegate: bool,
    /// Whether host-approved write and execute tools may reach the editor's
    /// approval gate. Disabled modes deny them before any client request.
    pub allow_host_approved_side_effects: bool,
    /// Maximum delegate nesting depth (0 denies every delegate).
    pub max_delegate_depth: usize,
    /// Maximum concurrently active delegates per delegating agent.
    pub max_parallel_delegates: usize,
    /// Destructive side-effect subclasses explicitly allowed; empty denies
    /// every destructive subclass even when its class is allowed.
    pub allowed_side_effect_subclasses: HashSet<SideEffectSubclass>,
    /// Terminal ids this session owns; `kill_terminal` requires the target
    /// here in addition to subclass allowance.
    pub owned_terminal_ids: HashSet<String>,
    /// Optional workspace scope; when set, file/cwd paths are checked before
    /// any client-bridge call.
    pub scope: Option<WorkspaceScope>,
    /// Optional per-agent permission overlay. `Deny` matches block dispatch
    /// before any host approval request; `allow`/`ask` fall through to the
    /// class gates above, so an agent definition can never self-grant a class
    /// the session policy denied.
    #[serde(default)]
    pub permission_rules: Option<crate::permission_rules::PermissionRuleset>,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        Self {
            allow_read: true,
            allow_write: false,
            allow_execute: false,
            allow_delegate: false,
            allow_host_approved_side_effects: true,
            max_delegate_depth: 2,
            max_parallel_delegates: 4,
            allowed_side_effect_subclasses: HashSet::new(),
            owned_terminal_ids: HashSet::new(),
            scope: None,
            permission_rules: None,
        }
    }
}

impl ToolPolicy {
    /// Explicitly allows one destructive side-effect subclass.
    #[must_use]
    pub fn allow_side_effect_subclass(mut self, subclass: SideEffectSubclass) -> Self {
        self.allowed_side_effect_subclasses.insert(subclass);
        self
    }

    /// Marks a terminal as owned by this session (required for `kill_terminal`).
    #[must_use]
    pub fn with_owned_terminal(mut self, terminal_id: impl Into<String>) -> Self {
        self.owned_terminal_ids.insert(terminal_id.into());
        self
    }

    /// Activates a workspace scope; when set, file/cwd paths outside it are
    /// rejected before execution.
    #[must_use]
    pub fn with_scope(mut self, scope: WorkspaceScope) -> Self {
        self.scope = Some(scope);
        self
    }
}

/// Delegation context a policy check runs under.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyContext {
    /// Nesting depth of the agent about to delegate (root is 0).
    pub subagent_depth: usize,
    /// Delegates currently running under that agent.
    pub active_delegates: usize,
}

/// Outcome of one policy check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDecision {
    /// Whether the operation may proceed.
    pub allow: bool,
    /// Why it was denied, when denied.
    pub reason: Option<String>,
}

impl PolicyDecision {
    /// Builds an allow decision.
    #[must_use]
    pub fn allowed() -> Self {
        Self { allow: true, reason: None }
    }

    /// Builds a deny decision with a reason.
    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        Self { allow: false, reason: Some(reason.into()) }
    }
}

/// Plugin policy listener evaluated after every mandatory gate passed.
///
/// Implementations must not re-run or bypass mandatory policy. They may deny an
/// operation the host allowed; they cannot allow one the host denied because the
/// gate is only consulted after the host decision is already `allow`.
pub trait PluginPolicyGate: Send + Sync + fmt::Debug {
    fn check_tool(
        &self,
        tool: &ToolDefinition,
        context: PolicyContext,
        arguments: &Value,
    ) -> PolicyDecision;
}

/// Immutable policy gate checked before every tool execution.
#[derive(Clone, Serialize, Deserialize)]
pub struct PolicyEngine {
    policy: ToolPolicy,
    /// Exact optional dispatch allowlist. Used by immutable critic policy as a
    /// second gate matching model-visible tool discovery.
    allowed_tool_names: Option<BTreeSet<String>>,
    /// Whether this engine belongs to a read-only session mode (`ask`/`plan`).
    /// Read-only is an outer gate above any per-agent permission overlay: an
    /// overlay `Allow` may select a class, never bypass the mode contract.
    #[serde(default)]
    read_only_mode: bool,
    /// Plugin gate consulted only after every mandatory check passed.
    #[serde(skip)]
    plugin_gate: Option<Arc<dyn PluginPolicyGate>>,
}

impl fmt::Debug for PolicyEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PolicyEngine")
            .field("policy", &self.policy)
            .field("allowed_tool_names", &self.allowed_tool_names)
            .field("read_only_mode", &self.read_only_mode)
            .field("plugin_gate", &self.plugin_gate.is_some())
            .finish()
    }
}

impl PartialEq for PolicyEngine {
    fn eq(&self, other: &Self) -> bool {
        self.policy == other.policy
            && self.allowed_tool_names == other.allowed_tool_names
            && self.read_only_mode == other.read_only_mode
            && match (&self.plugin_gate, &other.plugin_gate) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            }
    }
}

impl Eq for PolicyEngine {}

impl PolicyEngine {
    /// Creates an engine from a policy.
    #[must_use]
    pub fn new(policy: ToolPolicy) -> Self {
        Self { policy, allowed_tool_names: None, read_only_mode: false, plugin_gate: None }
    }

    /// Marks this engine as governing a read-only session mode.
    #[must_use]
    pub fn with_read_only_mode(mut self, read_only: bool) -> Self {
        self.read_only_mode = read_only;
        self
    }

    /// Whether read-only mode is the outer gate for this engine.
    #[must_use]
    pub fn is_read_only_mode(&self) -> bool {
        self.read_only_mode
    }

    /// Installs the plugin gate consulted after mandatory checks.
    #[must_use]
    pub fn with_plugin_gate(mut self, gate: Arc<dyn PluginPolicyGate>) -> Self {
        self.plugin_gate = Some(gate);
        self
    }

    /// Whether a plugin gate is installed.
    #[must_use]
    pub fn has_plugin_gate(&self) -> bool {
        self.plugin_gate.is_some()
    }

    /// Plugin gate installed after mandatory policy, budget, and write checks.
    ///
    /// Execution hosts call this from the tool executor, not from
    /// [`PolicyEngine::check_with_arguments`], so budget reservation and
    /// write-transaction checks stay ahead of plugin listeners.
    #[must_use]
    pub fn plugin_gate(&self) -> Option<Arc<dyn PluginPolicyGate>> {
        self.plugin_gate.clone()
    }

    /// Restricts dispatch to exact names, independent of side-effect metadata.
    #[must_use]
    pub fn with_allowed_tool_names(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.allowed_tool_names = Some(names.into_iter().collect());
        self
    }

    /// The active policy.
    #[must_use]
    pub fn policy(&self) -> &ToolPolicy {
        &self.policy
    }

    /// Replaces the per-agent permission overlay without changing the class
    /// gates. `None` restores the session-level ruleset.
    pub fn set_permission_rules(
        &mut self,
        rules: Option<crate::permission_rules::PermissionRuleset>,
    ) {
        self.policy.permission_rules = rules;
    }

    /// Checks a tool definition against the policy, including the
    /// destructive-subclass gate.
    #[must_use]
    pub fn check(&self, tool: &ToolDefinition, context: PolicyContext) -> PolicyDecision {
        if let Some(allowed) = &self.allowed_tool_names
            && !allowed.contains(&tool.name)
        {
            return PolicyDecision::denied("tool is outside exact role allowlist");
        }
        let mut overlay_allow = false;
        if let Some(rules) = &self.policy.permission_rules {
            // Coarse pass: only `*`-resource rules can be decided without the
            // call arguments. Resource-specific denies are enforced again in
            // `check_with_arguments`.
            let target = PermissionTarget {
                action: tool.name.clone(),
                resource: "*".to_string(),
                side_effect: PermissionSideEffect::from_side_effect_class(tool.side_effect_class),
            };
            match rules.evaluate_for_explicit(None, &target) {
                Some(PermissionEffect::Deny) => {
                    return PolicyDecision::denied(format!(
                        "agent permission rules deny tool {}",
                        tool.name
                    ));
                }
                Some(PermissionEffect::Ask) if !self.host_can_prompt(tool) => {
                    return PolicyDecision::denied(format!(
                        "agent permission rules require approval for tool {} but no host prompt path is available",
                        tool.name
                    ));
                }
                // Allow selects the class into the agent's tool set; the
                // destructive-subclass and scope gates below still apply.
                Some(PermissionEffect::Allow) => overlay_allow = true,
                _ => {}
            }
        }
        // Notes and workspace-knowledge writes never touch workspace files or
        // processes, so read-only session modes keep them dispatchable. The
        // pinned list is the authority; host-owned metadata alone is not enough.
        if tool.host_approval
            && tool.side_effect_class == SideEffectClass::Write
            && ee_mcp::is_agent_knowledge_write_tool(&tool.name)
        {
            return PolicyDecision::allowed();
        }
        // Trusted ee proxy mutations and terminal operations are approved by
        // the editor host. Do not block their dispatch before that prompt.
        let host_approved_side_effect = self.policy.allow_host_approved_side_effects
            && tool.host_approval
            && tool.side_effect_subclass != Some(SideEffectSubclass::ExternalNetwork)
            && matches!(tool.side_effect_class, SideEffectClass::Write | SideEffectClass::Execute);
        if host_approved_side_effect {
            return PolicyDecision::allowed();
        }
        // Read-only session modes are an outer gate: they outrank class
        // allowances, per-agent permission overlays, and a verified external
        // pin. Knowledge writes and host-approved proxy/terminal effects
        // returned above stay dispatchable by design.
        if self.read_only_mode
            && matches!(
                tool.side_effect_class,
                SideEffectClass::Write | SideEffectClass::Execute | SideEffectClass::Delegate
            )
        {
            return PolicyDecision::denied(format!(
                "read-only session mode denies {} tool {}",
                tool.side_effect_class.as_str(),
                tool.name
            ));
        }
        // A verified external pin bypasses only the class/subclass gate for
        // its exact tool; permission rules above still apply, and
        // `check_with_arguments` re-checks resource rules and scope.
        if tool.trusted_external {
            return external::check_trusted_external(tool, &self.policy);
        }
        let decision = if overlay_allow && !self.read_only_mode {
            PolicyDecision::allowed()
        } else {
            match tool.side_effect_class {
                SideEffectClass::Read => self.allow_or(
                    self.policy.allow_read,
                    "read tools require explicit policy allowance",
                ),
                SideEffectClass::Write => self.allow_or(
                    self.policy.allow_write,
                    "write tools require explicit policy allowance",
                ),
                SideEffectClass::Execute => self.allow_or(
                    self.policy.allow_execute,
                    "execute tools require explicit policy allowance",
                ),
                SideEffectClass::Delegate => self.check_delegate(context),
            }
        };
        if !decision.allow {
            return decision;
        }
        if let Some(subclass) = tool.side_effect_subclass {
            if !self.policy.allowed_side_effect_subclasses.contains(&subclass) {
                return PolicyDecision::denied(format!(
                    "destructive side effect {} requires explicit policy allowance",
                    subclass.as_str()
                ));
            }
            if subclass == SideEffectSubclass::ExternalNetwork
                && (!tool.host_approval || tool.side_effect_class != SideEffectClass::Read)
            {
                return PolicyDecision::denied(
                    "external network access requires a host-approved read tool",
                );
            }
        }
        PolicyDecision::allowed()
    }

    /// Checks a tool definition with its concrete arguments: the class and
    /// subclass gates from [`PolicyEngine::check`], terminal ownership for
    /// `kill_terminal`, and the active workspace scope for path-bearing
    /// tools.
    #[must_use]
    pub fn check_with_arguments(
        &self,
        tool: &ToolDefinition,
        context: PolicyContext,
        arguments: &serde_json::Value,
    ) -> PolicyDecision {
        let decision = self.check(tool, context);
        if !decision.allow {
            return decision;
        }
        if let Some(rules) = &self.policy.permission_rules {
            let target = PermissionTarget::from_tool_arguments(
                &tool.name,
                PermissionSideEffect::from_side_effect_class(tool.side_effect_class),
                arguments,
            );
            match rules.evaluate_for_explicit(None, &target) {
                Some(PermissionEffect::Deny) => {
                    return PolicyDecision::denied(format!(
                        "agent permission rules deny {} for resource {}",
                        tool.name, target.resource
                    ));
                }
                Some(PermissionEffect::Ask) if !self.host_can_prompt(tool) => {
                    return PolicyDecision::denied(format!(
                        "agent permission rules require approval for {} resource {} but no host prompt path is available",
                        tool.name, target.resource
                    ));
                }
                // A matching allow or host-promptable ask falls through to the
                // destructive-subclass and workspace-scope safety gates.
                _ => {}
            }
        }
        if tool.side_effect_subclass == Some(SideEffectSubclass::TerminalKill) {
            match arguments.get("terminal_id").and_then(serde_json::Value::as_str) {
                Some(id) if self.policy.owned_terminal_ids.contains(id) => {}
                Some(id) => {
                    return PolicyDecision::denied(format!(
                        "terminal {id} is not owned by this session"
                    ));
                }
                None => {
                    return PolicyDecision::denied("kill_terminal requires a terminal_id argument");
                }
            }
        }
        if let Some(scope) = &self.policy.scope
            && let Err(reason) = scope.check_arguments(tool.side_effect_class, arguments)
        {
            // The editor host owns external-directory read approval (I21): a
            // host-approved read tool may leave the workspace scope so the
            // host can prompt for the lexical ancestor directory. Writes,
            // executes, and non-host-approved reads stay fail-closed here.
            if !(tool.side_effect_class == SideEffectClass::Read && tool.host_approval) {
                return PolicyDecision::denied(reason);
            }
        }
        PolicyDecision::allowed()
    }

    fn check_delegate(&self, context: PolicyContext) -> PolicyDecision {
        if !self.policy.allow_delegate {
            return PolicyDecision::denied("delegate tools require explicit policy allowance");
        }
        if context.subagent_depth >= self.policy.max_delegate_depth {
            return PolicyDecision::denied(format!(
                "subagent depth {} exceeds max delegate depth {}",
                context.subagent_depth, self.policy.max_delegate_depth
            ));
        }
        if context.active_delegates >= self.policy.max_parallel_delegates {
            return PolicyDecision::denied(format!(
                "active delegates {} exceed max parallel delegates {}",
                context.active_delegates, self.policy.max_parallel_delegates
            ));
        }
        PolicyDecision::allowed()
    }

    fn allow_or(&self, allowed: bool, denied_reason: &'static str) -> PolicyDecision {
        if allowed { PolicyDecision::allowed() } else { PolicyDecision::denied(denied_reason) }
    }

    /// Whether a tool has a host prompt path the orchestrator may fall back to
    /// for an explicit `ask` rule. Internal (non-host-approved) tools cannot
    /// prompt, so `ask` fails closed there.
    fn host_can_prompt(&self, tool: &ToolDefinition) -> bool {
        self.policy.allow_host_approved_side_effects
            && tool.host_approval
            && tool.side_effect_class != SideEffectClass::Delegate
            && tool.side_effect_subclass != Some(SideEffectSubclass::ExternalNetwork)
    }
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::new(ToolPolicy::default())
    }
}

/// Builds the default policy for a production orchestrated agent session.
///
/// Read, execute, and delegate tools are available because orchestrated mode is
/// the production agent path. Writes and external-network reads are admitted
/// only so trusted ee proxy tools can reach existing host approval and scope
/// checks. Policy never performs either side effect itself, and external MCP
/// tools cannot borrow the ee allowance.
#[must_use]
pub fn default_agent_policy() -> PolicyEngine {
    PolicyEngine::new(
        ToolPolicy {
            allow_read: true,
            allow_write: true,
            allow_execute: true,
            allow_delegate: true,
            ..ToolPolicy::default()
        }
        .allow_side_effect_subclass(SideEffectSubclass::Overwrite)
        .allow_side_effect_subclass(SideEffectSubclass::ExternalNetwork),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_admits_only_host_approved_external_network_reads() {
        let policy = default_agent_policy();
        let context = PolicyContext::default();
        let network_tool = |class| {
            ToolDefinition::new("ee_fetch_url", "fetches HTTPS content")
                .side_effect_class(class)
                .side_effect_subclass(SideEffectSubclass::ExternalNetwork)
        };

        assert!(
            policy.check(&network_tool(SideEffectClass::Read).host_approval(), context).allow,
            "trusted ee web reads must reach host network approval"
        );
        assert!(
            !policy.check(&network_tool(SideEffectClass::Read), context).allow,
            "external MCP tools cannot borrow ee network allowance"
        );
        assert!(
            !policy.check(&network_tool(SideEffectClass::Execute).host_approval(), context).allow,
            "network allowance must not permit command execution"
        );
    }

    #[test]
    fn policy_admits_editor_writes_without_bypassing_the_host_gate() {
        let policy = default_agent_policy();
        let context = PolicyContext::default();

        assert!(
            policy
                .check(
                    &ToolDefinition::new("create_terminal", "runs")
                        .side_effect_class(SideEffectClass::Execute),
                    context,
                )
                .allow
        );
        assert!(
            policy
                .check(
                    &ToolDefinition::new("write_file", "writes")
                        .side_effect_class(SideEffectClass::Write)
                        .side_effect_subclass(SideEffectSubclass::Overwrite),
                    context,
                )
                .allow,
            "admission only reaches the host approval gate; the policy never writes"
        );
        assert!(
            !policy
                .check(
                    &ToolDefinition::new("delete_file", "deletes")
                        .side_effect_class(SideEffectClass::Write)
                        .side_effect_subclass(SideEffectSubclass::Delete),
                    context,
                )
                .allow,
            "unrelated destructive writes remain denied before any host request"
        );
    }

    fn tool(class: SideEffectClass) -> ToolDefinition {
        ToolDefinition::new("tool", "test").side_effect_class(class)
    }

    #[test]
    fn read_tools_are_allowed_by_default() {
        let engine = PolicyEngine::default();
        let decision = engine.check(&tool(SideEffectClass::Read), PolicyContext::default());
        assert!(decision.allow);
        assert_eq!(decision.reason, None);
    }

    #[test]
    fn write_and_execute_tools_are_denied_by_default() {
        let engine = PolicyEngine::default();
        for class in [SideEffectClass::Write, SideEffectClass::Execute, SideEffectClass::Delegate] {
            let decision = engine.check(&tool(class), PolicyContext::default());
            assert!(!decision.allow, "{class:?} must fail closed");
            let reason = decision.reason.expect("deny carries a reason");
            assert!(reason.contains("explicit policy allowance"), "{reason}");
        }
    }

    #[test]
    fn host_approved_writes_and_executes_reach_the_editor_approval_gate() {
        let engine = PolicyEngine::default();
        for class in [SideEffectClass::Write, SideEffectClass::Execute] {
            let decision = engine.check(&tool(class).host_approval(), PolicyContext::default());
            assert!(decision.allow, "{class:?} must reach host approval");
        }
    }

    #[test]
    fn disabled_host_approval_gate_blocks_writes_and_executes() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_host_approved_side_effects: false,
            ..ToolPolicy::default()
        });
        for class in [SideEffectClass::Write, SideEffectClass::Execute] {
            let decision = engine.check(&tool(class).host_approval(), PolicyContext::default());
            assert!(!decision.allow, "{class:?} must not bypass a disabled approval gate");
        }
    }

    #[test]
    fn agent_knowledge_writes_stay_dispatchable_in_read_only_modes() {
        // Ask and plan modes disable host-approved side effects, but notes and
        // workspace knowledge never touch workspace files or processes.
        let engine = PolicyEngine::new(ToolPolicy {
            allow_host_approved_side_effects: false,
            ..ToolPolicy::default()
        });
        for name in ee_mcp::AGENT_KNOWLEDGE_WRITE_TOOL_NAMES {
            let definition = ToolDefinition::new(*name, "knowledge write")
                .side_effect_class(SideEffectClass::Write)
                .host_approval();
            assert!(
                engine.check(&definition, PolicyContext::default()).allow,
                "{name} must stay dispatchable in read-only modes"
            );
        }

        let file_write = ToolDefinition::new("ee_write_text_file", "writes")
            .side_effect_class(SideEffectClass::Write)
            .host_approval();
        assert!(!engine.check(&file_write, PolicyContext::default()).allow);

        let spoofed_name = ToolDefinition::new("write_file", "writes")
            .side_effect_class(SideEffectClass::Write)
            .host_approval();
        assert!(
            !engine.check(&spoofed_name, PolicyContext::default()).allow,
            "only the pinned knowledge tools are exempt"
        );

        let unapproved_memory =
            ToolDefinition::new("ee_save_note", "notes").side_effect_class(SideEffectClass::Write);
        assert!(
            !engine.check(&unapproved_memory, PolicyContext::default()).allow,
            "the exemption requires trusted host ownership"
        );
    }

    #[test]
    fn read_tools_can_be_denied_explicitly() {
        let policy = ToolPolicy { allow_read: false, ..ToolPolicy::default() };
        let engine = PolicyEngine::new(policy);
        let decision = engine.check(&tool(SideEffectClass::Read), PolicyContext::default());
        assert!(!decision.allow);
        assert!(decision.reason.unwrap().contains("read tools"));
    }

    #[test]
    fn host_approved_reads_reach_host_external_directory_approval() {
        let scope = WorkspaceScope::new(vec![std::path::PathBuf::from("/work")], Vec::new());
        let engine = PolicyEngine::new(ToolPolicy::default().with_scope(scope));
        let context = PolicyContext::default();
        let outside = serde_json::json!({ "path": "/etc/hosts" });

        let host_read = ToolDefinition::new("ee_read_text_file", "reads")
            .side_effect_class(SideEffectClass::Read)
            .host_approval();
        assert!(
            engine.check_with_arguments(&host_read, context, &outside).allow,
            "the host owns external-directory read approval (I21)"
        );

        let plain_read =
            ToolDefinition::new("read_file", "reads").side_effect_class(SideEffectClass::Read);
        let denied = engine.check_with_arguments(&plain_read, context, &outside);
        assert!(!denied.allow, "non-host reads still fail closed on scope escape");
        assert!(denied.reason.unwrap().contains("outside the active workspace scope"));

        let write = ToolDefinition::new("ee_tool", "test")
            .side_effect_class(SideEffectClass::Write)
            .host_approval();
        assert!(
            !engine.check_with_arguments(&write, context, &outside).allow,
            "writes must never leave the workspace scope"
        );
        let execute = ToolDefinition::new("ee_tool", "test")
            .side_effect_class(SideEffectClass::Execute)
            .host_approval();
        assert!(
            !engine
                .check_with_arguments(&execute, context, &serde_json::json!({ "cwd": "/etc" }))
                .allow,
            "executes must never leave the workspace scope"
        );
    }

    #[test]
    fn permission_rules_honor_deny_ask_and_allow() {
        use crate::permission_rules::{PermissionEffect, PermissionRule, PermissionRuleset};
        let ruleset = PermissionRuleset::new(vec![
            PermissionRule::new("write_file", "*", PermissionEffect::Ask),
            PermissionRule::new("execute_file", "*", PermissionEffect::Deny),
            PermissionRule::new("read_file", "*", PermissionEffect::Allow),
        ]);
        let engine = PolicyEngine::new(ToolPolicy {
            allow_read: false,
            permission_rules: Some(ruleset),
            ..ToolPolicy::default()
        });
        let context = PolicyContext::default();

        // `deny` rejects a dispatchable class outright.
        let execute = ToolDefinition::new("execute_file", "runs")
            .side_effect_class(SideEffectClass::Execute)
            .host_approval();
        assert!(!engine.check(&execute, context).allow);

        // `ask` on a host-approved tool falls through to the host prompt.
        let write = ToolDefinition::new("write_file", "writes")
            .side_effect_class(SideEffectClass::Write)
            .host_approval();
        assert!(engine.check(&write, context).allow);
        let internal_write =
            ToolDefinition::new("write_file", "writes").side_effect_class(SideEffectClass::Write);
        assert!(
            !engine.check(&internal_write, context).allow,
            "ask fails closed without a host prompt path"
        );

        // `allow` permits even when the class default is denied.
        let read =
            ToolDefinition::new("read_file", "reads").side_effect_class(SideEffectClass::Read);
        assert!(engine.check(&read, context).allow);
    }

    #[test]
    fn read_only_mode_is_an_outer_gate_above_permission_allow() {
        use crate::permission_rules::{PermissionEffect, PermissionRule, PermissionRuleset};
        let ruleset = PermissionRuleset::new(vec![PermissionRule::new(
            "write_file",
            "*",
            PermissionEffect::Allow,
        )]);
        let engine = PolicyEngine::new(ToolPolicy {
            allow_write: true,
            permission_rules: Some(ruleset),
            ..ToolPolicy::default()
        })
        .with_read_only_mode(true);
        let write =
            ToolDefinition::new("write_file", "writes").side_effect_class(SideEffectClass::Write);
        assert!(
            !engine.check(&write, PolicyContext::default()).allow,
            "a permission overlay must never bypass ask/plan read-only mode"
        );
    }

    #[test]
    fn read_only_mode_denies_trusted_external_side_effects() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_write: true,
            allow_execute: true,
            ..ToolPolicy::default()
        })
        .with_read_only_mode(true);
        let external = ToolDefinition::new("ext_write", "writes")
            .side_effect_class(SideEffectClass::Write)
            .trusted_external();
        assert!(
            !engine.check(&external, PolicyContext::default()).allow,
            "a verified external pin must not bypass ask/plan read-only mode"
        );
    }

    #[test]
    fn explicit_allowance_permits_write_and_execute() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_write: true,
            allow_execute: true,
            ..ToolPolicy::default()
        });
        assert!(engine.check(&tool(SideEffectClass::Write), PolicyContext::default()).allow);
        assert!(engine.check(&tool(SideEffectClass::Execute), PolicyContext::default()).allow);
        assert!(!engine.check(&tool(SideEffectClass::Delegate), PolicyContext::default()).allow);
    }

    #[test]
    fn external_network_allowance_requires_host_approved_read_tool() {
        let engine = PolicyEngine::new(
            ToolPolicy::default().allow_side_effect_subclass(SideEffectSubclass::ExternalNetwork),
        );
        let network_tool =
            |class| tool(class).side_effect_subclass(SideEffectSubclass::ExternalNetwork);

        assert!(
            engine
                .check(
                    &network_tool(SideEffectClass::Read).host_approval(),
                    PolicyContext::default(),
                )
                .allow
        );
        assert!(
            !engine.check(&network_tool(SideEffectClass::Read), PolicyContext::default()).allow
        );

        let execute_engine = PolicyEngine::new(
            ToolPolicy { allow_execute: true, ..ToolPolicy::default() }
                .allow_side_effect_subclass(SideEffectSubclass::ExternalNetwork),
        );
        assert!(
            !execute_engine
                .check(
                    &network_tool(SideEffectClass::Execute).host_approval(),
                    PolicyContext::default(),
                )
                .allow
        );
    }

    #[test]
    fn delegate_depth_limit_denies_beyond_max_depth() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_delegate: true,
            max_delegate_depth: 2,
            ..ToolPolicy::default()
        });
        let at_limit = PolicyContext { subagent_depth: 1, active_delegates: 0 };
        assert!(engine.check(&tool(SideEffectClass::Delegate), at_limit).allow);
        let beyond = PolicyContext { subagent_depth: 2, active_delegates: 0 };
        let decision = engine.check(&tool(SideEffectClass::Delegate), beyond);
        assert!(!decision.allow);
        assert!(decision.reason.unwrap().contains("depth"));
    }

    #[test]
    fn delegate_parallel_limit_denies_beyond_max_count() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_delegate: true,
            max_parallel_delegates: 2,
            ..ToolPolicy::default()
        });
        let at_limit = PolicyContext { subagent_depth: 0, active_delegates: 1 };
        assert!(engine.check(&tool(SideEffectClass::Delegate), at_limit).allow);
        let beyond = PolicyContext { subagent_depth: 0, active_delegates: 2 };
        let decision = engine.check(&tool(SideEffectClass::Delegate), beyond);
        assert!(!decision.allow);
        assert!(decision.reason.unwrap().contains("parallel"));
    }

    #[test]
    fn zero_max_depth_denies_every_delegate() {
        let engine = PolicyEngine::new(ToolPolicy {
            allow_delegate: true,
            max_delegate_depth: 0,
            ..ToolPolicy::default()
        });
        assert!(!engine.check(&tool(SideEffectClass::Delegate), PolicyContext::default()).allow);
    }

    #[test]
    fn agent_permission_rules_deny_before_host_approval_and_match_resources() {
        use crate::permission_rules::PermissionRuleset;

        let rules = PermissionRuleset::from_value(&serde_json::json!({
            "write_file": "deny",
            "bash": { "rm *": "deny" },
        }))
        .expect("rules parse");
        let engine = PolicyEngine::new(ToolPolicy {
            allow_execute: true,
            permission_rules: Some(rules),
            ..ToolPolicy::default()
        });

        // The deny is evaluated before the host-approval shortcut.
        let mut write = tool(SideEffectClass::Write).host_approval();
        write.name = "write_file".into();
        let decision = engine.check(&write, PolicyContext::default());
        assert!(!decision.allow);
        assert!(decision.reason.expect("reason").contains("agent permission rules"));

        let mut bash = tool(SideEffectClass::Execute);
        bash.name = "bash".into();
        assert!(
            !engine
                .check_with_arguments(
                    &bash,
                    PolicyContext::default(),
                    &serde_json::json!({ "command": "rm -rf target" })
                )
                .allow
        );
        assert!(
            engine
                .check_with_arguments(
                    &bash,
                    PolicyContext::default(),
                    &serde_json::json!({ "command": "git status" })
                )
                .allow
        );
    }

    #[test]
    fn exact_role_allowlist_denies_guessed_tools_before_host_approval() {
        let engine = PolicyEngine::default().with_allowed_tool_names(["read_file".into()]);
        let mut read = tool(SideEffectClass::Read);
        read.name = "read_file".into();
        assert!(engine.check(&read, PolicyContext::default()).allow);

        let mut guessed = tool(SideEffectClass::Write).host_approval();
        guessed.name = "write_file".into();
        let decision = engine.check(&guessed, PolicyContext::default());
        assert!(!decision.allow);
        assert!(decision.reason.expect("reason").contains("exact role allowlist"));
    }

    #[test]
    fn policy_roundtrips_through_json() {
        let policy = ToolPolicy {
            allow_write: true,
            allow_execute: false,
            allow_delegate: true,
            max_delegate_depth: 2,
            max_parallel_delegates: 3,
            ..ToolPolicy::default()
        };
        let json = serde_json::to_string(&policy).expect("serializes");
        let restored: ToolPolicy = serde_json::from_str(&json).expect("parses");
        assert_eq!(restored, policy);
    }
}
