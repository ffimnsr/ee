//! Editor configuration loading for ee.
//!
//! Settings are resolved by merging layers in priority order (lowest first):
//!   1. built-in defaults
//!   2. `/etc/ee/config.toml`
//!   3. `$XDG_CONFIG_HOME/ee/config.toml` or `~/.config/ee/config.toml`
//!   4. fallback `~/.ee.toml` when XDG user config is missing
//!   5. every ancestor `.ee.toml` from outermost to innermost
//!   6. `.editorconfig` (walked up from the open file, per spec)
//!
//! Later layers override earlier ones for any key that is explicitly set.

use super::agent_references::AgentReferenceSettings;
use super::agent_servers::{AgentProtocol, AgentServerSettings};
use super::discovery::ConfigLayerKind;
#[cfg(feature = "agents")]
use super::discovery::{ConfigEnvironment, ConfigScope};
use super::raw::{
    AgentApprovalToml, AgentCompactionModeToml, AgentModelOverrideToml, AgentProcessSandboxToml,
    AgentSandboxToml, AgentServerToml, AgentTerminalSandboxToml, AgentsToml, RubberDuckToml,
    SandboxCommonToml, SandboxLimitsToml, WorkspaceMemoryToml,
};
use super::rubber_duck::RubberDuckSettings;
use super::secret_value::ConfigSecretValue;
#[cfg(feature = "agents")]
use super::value::{ensure_named_table, mutate_config_at_scope};
#[cfg(any(feature = "agents", test))]
use super::web_context::agent_web_context_settings_to_toml;
use super::workspace_memory::WorkspaceMemorySettings;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "agents")]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

#[cfg(any(feature = "agents", test))]
use ee_agent_host::AgentWebContextConfig;

mod sandbox;
mod writer;

pub(crate) use sandbox::{ClassifierMode, merge_sandbox};
#[allow(unused_imports)]
pub(crate) use writer::{
    AgentConfigWriteOptions, agents_settings_to_toml, configure_agent_server_with_env,
    configure_global_agent_server, configure_global_agent_server_with_env,
    configure_local_agent_server, configure_rubber_duck, configure_rubber_duck_with_env,
};

const DEFAULT_AGENT_MAX_CONCURRENT_PROMPTS: usize = 4;
pub(super) const MAX_AGENT_MAX_CONCURRENT_PROMPTS: usize = 32;
/// Maximum named read-only reference sources kept from config.
pub(crate) const MAX_AGENT_REFERENCES: usize = 16;

/// Agent modes that never receive trusted-workspace write auto-approval.
/// Read-only modes still get the read-only command allowlist; they only lose
/// the implicit write consent. Repository config layers may add modes but
/// never remove them.
pub(super) const DEFAULT_READ_ONLY_MODES: [&str; 2] = ["ask", "plan"];

/// Bridge-approval alignment with the agent's own permission prompt.
///
/// `exact` (default) reuses a decision only when the ee-validated operation
/// matches the bridge request exactly.  `heuristic` additionally lets one
/// agent-prompt decision cover the next bridge operation of the same kind
/// when the payload carries no verifiable identity.  `off` disables alignment
/// entirely.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AgentAlignmentMode {
    #[default]
    Exact,
    Heuristic,
    Off,
}

impl AgentAlignmentMode {
    /// Parses the configured value; unknown values fail closed to an error
    /// the caller reports while keeping the previous mode.
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "exact" => Ok(Self::Exact),
            "heuristic" => Ok(Self::Heuristic),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "unsupported alignment {other:?}; expected \"exact\", \"heuristic\", or \"off\""
            )),
        }
    }

    #[must_use]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Heuristic => "heuristic",
            Self::Off => "off",
        }
    }
}

/// Resolved agent-subprocess sandbox mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AgentProcessSandboxMode {
    /// Run the agent process without an OS sandbox.
    #[default]
    Off,
    /// Confine writes to the workspace and explicit grants while keeping
    /// network access for model calls.
    WorkspaceWrite,
}

impl AgentProcessSandboxMode {
    /// Parses a config value.
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "off" => Ok(Self::Off),
            "workspace-write" => Ok(Self::WorkspaceWrite),
            other => Err(format!(
                "agents.sandbox.agent_process.mode must be \"off\" or \"workspace-write\", got {other:?}"
            )),
        }
    }

    /// Config label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WorkspaceWrite => "workspace-write",
        }
    }
}

/// When the OS sandbox is applied to terminal commands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TerminalSandboxMode {
    /// Never sandbox terminal commands.
    Off,
    /// Sandbox commands auto-allowed by workspace terminal execution trust.
    #[default]
    Granted,
    /// Sandbox every native terminal command.
    All,
}

impl TerminalSandboxMode {
    /// Parses a config value.
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "off" => Ok(Self::Off),
            "granted" => Ok(Self::Granted),
            "all" => Ok(Self::All),
            other => Err(format!(
                "agents.sandbox.terminal.mode must be \"off\", \"granted\", or \"all\", got {other:?}"
            )),
        }
    }

    /// Config label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Granted => "granted",
            Self::All => "all",
        }
    }
}

/// Behavior when the sandbox backend is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SandboxUnavailable {
    /// Fall back to the explicit approval prompt (terminal scope).
    #[default]
    Prompt,
    /// Deny the request or process launch instead of running unsandboxed.
    Deny,
    /// Run unsandboxed with an explicit warning. Never a silent fail-open.
    Warn,
}

impl SandboxUnavailable {
    /// Parses a config value.
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "prompt" => Ok(Self::Prompt),
            "deny" => Ok(Self::Deny),
            "warn" => Ok(Self::Warn),
            other => Err(format!(
                "agents.sandbox.on_unavailable must be \"prompt\", \"deny\", or \"warn\", got {other:?}"
            )),
        }
    }

    /// Config label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Deny => "deny",
            Self::Warn => "warn",
        }
    }
}

/// Resolved `[agents.sandbox.terminal]` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalSandboxSettings {
    pub mode: TerminalSandboxMode,
    pub read: ee_sandbox::ReadAccess,
    pub network: ee_sandbox::NetworkAccess,
    pub on_unavailable: SandboxUnavailable,
    pub write_paths: Vec<PathBuf>,
    pub limits: ee_sandbox::ProcessLimits,
}

impl Default for TerminalSandboxSettings {
    fn default() -> Self {
        Self {
            mode: TerminalSandboxMode::Granted,
            read: ee_sandbox::ReadAccess::Broad,
            // Agent terminal commands routinely need package registries and APIs.
            network: ee_sandbox::NetworkAccess::Allow,
            on_unavailable: SandboxUnavailable::Prompt,
            write_paths: Vec::new(),
            limits: ee_sandbox::ProcessLimits::default(),
        }
    }
}

impl TerminalSandboxSettings {
    /// Shared containment policy for this scope.
    #[must_use]
    pub(crate) fn policy(&self) -> ee_sandbox::SandboxPolicy {
        ee_sandbox::SandboxPolicy {
            read: self.read,
            network: self.network,
            write_paths: self.write_paths.clone(),
            limits: self.limits,
        }
    }
}

/// Resolved `[agents.sandbox.agent_process]` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentProcessSandboxSettings {
    pub mode: AgentProcessSandboxMode,
    pub read: ee_sandbox::ReadAccess,
    pub network: ee_sandbox::NetworkAccess,
    pub on_unavailable: SandboxUnavailable,
    pub write_paths: Vec<PathBuf>,
    pub limits: ee_sandbox::ProcessLimits,
}

impl Default for AgentProcessSandboxSettings {
    fn default() -> Self {
        Self {
            mode: AgentProcessSandboxMode::Off,
            read: ee_sandbox::ReadAccess::Broad,
            // Agent processes need model calls, so allow network by default.
            network: ee_sandbox::NetworkAccess::Allow,
            // No prompt path exists at process launch: fail closed by default.
            on_unavailable: SandboxUnavailable::Deny,
            write_paths: Vec::new(),
            limits: ee_sandbox::ProcessLimits::default(),
        }
    }
}

impl AgentProcessSandboxSettings {
    /// Shared containment policy for this scope.
    #[must_use]
    pub(crate) fn policy(&self) -> ee_sandbox::SandboxPolicy {
        ee_sandbox::SandboxPolicy {
            read: self.read,
            network: self.network,
            write_paths: self.write_paths.clone(),
            limits: self.limits,
        }
    }
}

/// Resolved `[agents.sandbox]` surface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SandboxSettings {
    pub terminal: TerminalSandboxSettings,
    pub agent_process: AgentProcessSandboxSettings,
}

/// Mutable fields shared by both sandbox scopes.
struct SandboxFields<'a> {
    read: &'a mut ee_sandbox::ReadAccess,
    network: &'a mut ee_sandbox::NetworkAccess,
    on_unavailable: &'a mut SandboxUnavailable,
    write_paths: &'a mut Vec<PathBuf>,
    limits: &'a mut ee_sandbox::ProcessLimits,
}

/// Resolved `[agents.approval]` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentApprovalSettings {
    pub alignment: AgentAlignmentMode,
    /// Typed approval-classifier mode. `None` keeps whatever the agent server
    /// environment declares; `Some` overrides it for servers that expose the
    /// classifier capability.
    pub classifier: Option<ClassifierMode>,
    /// Typed classifier model slot (`default`, `rubber_duck`, or a registered
    /// model id). `None` keeps the server environment value.
    pub classifier_model: Option<String>,
    /// Countdown before an unanswered approval or agent permission prompt
    /// auto-resolves (default 30 seconds). `0` disables the timeout.
    pub prompt_timeout_ms: u64,
    /// Action used when the countdown expires. Default `Allow` keeps a stalled
    /// agent productive; set `"deny"` for a fail-closed posture.
    pub on_timeout: AgentApprovalTimeoutAction,
}

/// Default unanswered approval prompt countdown.
pub(crate) const DEFAULT_AGENT_APPROVAL_PROMPT_TIMEOUT_MS: u64 = 30_000;
/// Upper bound for the configurable approval prompt countdown (24 hours).
pub(crate) const MAX_AGENT_APPROVAL_PROMPT_TIMEOUT_MS: u64 = 86_400_000;

/// Resolution applied when an approval prompt countdown expires.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AgentApprovalTimeoutAction {
    /// Resolve as allow once; hard deny safeguards never reach a prompt.
    #[default]
    Allow,
    /// Resolve as deny once (fail closed).
    Deny,
}

impl AgentApprovalTimeoutAction {
    /// Parses a configured timeout action; unknown values return an error.
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            other => {
                Err(format!("unsupported on_timeout {other:?}; expected \"allow\" or \"deny\""))
            }
        }
    }

    /// Stable config label.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

impl Default for AgentApprovalSettings {
    fn default() -> Self {
        Self {
            alignment: AgentAlignmentMode::default(),
            classifier: None,
            classifier_model: None,
            prompt_timeout_ms: DEFAULT_AGENT_APPROVAL_PROMPT_TIMEOUT_MS,
            on_timeout: AgentApprovalTimeoutAction::Allow,
        }
    }
}

impl AgentApprovalSettings {
    /// Configured prompt countdown, or `None` when timeout is disabled.
    #[must_use]
    pub(crate) fn prompt_timeout(&self) -> Option<Duration> {
        (self.prompt_timeout_ms != 0).then(|| Duration::from_millis(self.prompt_timeout_ms))
    }

    /// Remaining countdown for a prompt armed at `started_at`.
    #[must_use]
    pub(crate) fn prompt_remaining(
        &self,
        started_at: SystemTime,
        now: SystemTime,
    ) -> Option<Duration> {
        let timeout = self.prompt_timeout()?;
        let elapsed = now.duration_since(started_at).unwrap_or(Duration::ZERO);
        Some(timeout.saturating_sub(elapsed))
    }

    /// Whether a prompt armed at `started_at` has reached its timeout.
    #[must_use]
    pub(crate) fn prompt_expired(&self, started_at: SystemTime, now: SystemTime) -> bool {
        self.prompt_remaining(started_at, now).is_some_and(|remaining| remaining.is_zero())
    }
}

/// Merges one `[agents.approval]` patch.  `heuristic` alignment is
/// host-global only: repository (ancestor) config may restrict to `exact` or
/// `off` but can never broaden approval reuse.  Invalid values keep the
/// previous mode and print a bounded warning.  Repository layers may also
/// only tighten the prompt timeout and its expiry action.
pub(super) fn merge_agent_approval(
    settings: &mut AgentApprovalSettings,
    patch: &AgentApprovalToml,
    kind: ConfigLayerKind,
) {
    if let Some(value) = patch.alignment.as_deref() {
        match AgentAlignmentMode::parse(value.trim()) {
            Ok(AgentAlignmentMode::Heuristic) if !kind.is_host_global() => {
                eprintln!(
                    "ee: warning: agents.approval.alignment = \"heuristic\" requires host-global config; keeping {} for {} config",
                    settings.alignment.label(),
                    kind.label()
                );
            }
            Ok(mode) => settings.alignment = mode,
            Err(error) => eprintln!(
                "ee: warning: invalid agents.approval.alignment: {error}; keeping {}",
                settings.alignment.label()
            ),
        }
    }
    if let Some(value) = patch.classifier.as_deref() {
        let mode = ClassifierMode::parse_or_off(value);
        // A checked-in repository layer may disable the classifier but can
        // never enable an approval shortcut.
        if kind.is_host_global() || mode == ClassifierMode::Off {
            settings.classifier = Some(mode);
        } else {
            eprintln!(
                "ee: warning: {kind} agents.approval.classifier may only disable the classifier; ignoring layer",
                kind = kind.label()
            );
        }
    }
    if let Some(value) = patch.classifier_model.as_deref() {
        if kind.is_host_global() {
            let value = value.trim();
            settings.classifier_model = (!value.is_empty()).then(|| value.to_string());
        } else {
            eprintln!(
                "ee: warning: {kind} agents.approval.classifier_model requires host-global config; ignoring layer",
                kind = kind.label()
            );
        }
    }
    if let Some(value) = patch.prompt_timeout_ms {
        if value > MAX_AGENT_APPROVAL_PROMPT_TIMEOUT_MS {
            eprintln!(
                "ee: warning: agents.approval.prompt_timeout_ms must not exceed {MAX_AGENT_APPROVAL_PROMPT_TIMEOUT_MS}; keeping {}",
                settings.prompt_timeout_ms
            );
        } else if kind.is_host_global()
            || value == 0
            || (settings.prompt_timeout_ms != 0 && value >= settings.prompt_timeout_ms)
        {
            settings.prompt_timeout_ms = value;
        } else {
            eprintln!(
                "ee: warning: {kind} agents.approval.prompt_timeout_ms may only lengthen or disable the host timeout; keeping {}",
                settings.prompt_timeout_ms,
                kind = kind.label()
            );
        }
    }
    if let Some(value) = patch.on_timeout.as_deref() {
        match AgentApprovalTimeoutAction::parse(value) {
            Ok(AgentApprovalTimeoutAction::Deny) => {
                settings.on_timeout = AgentApprovalTimeoutAction::Deny;
            }
            Ok(AgentApprovalTimeoutAction::Allow) if kind.is_host_global() => {
                settings.on_timeout = AgentApprovalTimeoutAction::Allow;
            }
            Ok(AgentApprovalTimeoutAction::Allow) => eprintln!(
                "ee: warning: {kind} agents.approval.on_timeout may only tighten to \"deny\"; keeping {}",
                settings.on_timeout.label(),
                kind = kind.label()
            ),
            Err(error) => eprintln!(
                "ee: warning: invalid agents.approval.on_timeout: {error}; keeping {}",
                settings.on_timeout.label()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentsSettings {
    /// Whether agents mode is enabled. On by default: the pane opens and
    /// reports that no agent is configured until `[agents.servers.<id>]`
    /// exists. Set `enabled = false` to opt out entirely.
    pub enabled: bool,
    pub default_agent: Option<String>,
    /// Opt-in git-worktree isolation for provider write subagents.
    pub worktree_isolation: Option<bool>,
    /// Keep completed child worktrees for host apply instead of pruning.
    pub keep_worktrees: Option<bool>,
    /// Maximum provider prompts in flight on each configured agent connection.
    pub max_concurrent_prompts: usize,
    /// Agent modes that never receive trusted-workspace write auto-approval.
    /// Built-in `ask`/`plan` are always read-only; this list adds
    /// provider-specific read-only ids, and unclassified advertised ids fail
    /// closed. An explicit empty list opts every advertised mode into trusted
    /// auto-approval. The session mode still owns which tool classes exist.
    pub read_only_modes: BTreeSet<String>,
    pub servers: BTreeMap<String, AgentServerSettings>,
    /// Server ids that any repository (ancestor) layer contributed to. These
    /// never launch until the workspace trust decision is `trusted`, even
    /// when a user layer supplied the executable.
    pub(crate) workspace_servers: BTreeSet<String>,
    /// Named read-only reference sources. Never workspace or write roots.
    pub references: BTreeMap<String, AgentReferenceSettings>,
    /// Reference names that any repository (ancestor) layer contributed to.
    /// They are inert until the workspace is trusted.
    pub(crate) workspace_references: BTreeSet<String>,
    /// Bridge-approval alignment with the agent's own permission prompt.
    pub approval: AgentApprovalSettings,
    /// Declarative permission rules for external agent permission requests.
    /// `None` keeps the default ask-every-time behavior.
    pub permissions: Option<serde_json::Value>,
    /// Remote approval posture for headless drivers.
    pub remote_permission_mode: Option<String>,
    /// Frontend-resolved critic policy; translated to backend policy on use.
    pub rubber_duck: RubberDuckSettings,
    /// OS sandbox policy for terminal commands and agent/helper processes.
    pub sandbox: SandboxSettings,
    /// Durable workspace memory with persistence. Enabled by default when
    /// agents mode is on; set `enabled = false` to opt out.
    pub workspace_memory: WorkspaceMemorySettings,
    /// Trusted web retrieval policy. This exists only in agents-enabled builds;
    /// raw config remains parseable in every build so schema validation is stable.
    #[cfg(any(feature = "agents", test))]
    pub web_context: AgentWebContextConfig,
}

impl Default for AgentsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_agent: None,
            worktree_isolation: None,
            keep_worktrees: None,
            max_concurrent_prompts: DEFAULT_AGENT_MAX_CONCURRENT_PROMPTS,
            read_only_modes: DEFAULT_READ_ONLY_MODES
                .iter()
                .map(|mode| (*mode).to_string())
                .collect(),
            servers: BTreeMap::new(),
            workspace_servers: BTreeSet::new(),
            references: BTreeMap::new(),
            workspace_references: BTreeSet::new(),
            approval: AgentApprovalSettings::default(),
            permissions: None,
            remote_permission_mode: None,
            rubber_duck: RubberDuckSettings::default(),
            sandbox: SandboxSettings::default(),
            workspace_memory: WorkspaceMemorySettings::default(),
            #[cfg(any(feature = "agents", test))]
            web_context: AgentWebContextConfig::default(),
        }
    }
}

/// One agent environment value with its config-layer provenance (phase 5).
///
/// Shared with MCP env/header values through [`ConfigSecretValue`]: an exact
/// `secret://<name>` value stays raw text through parsing, merging, schema
/// generation, and display, and resolves only at use time under the layer
/// rules documented on that type.
pub(crate) type AgentEnvValue = ConfigSecretValue;
