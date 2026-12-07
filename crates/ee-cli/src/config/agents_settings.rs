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
    SandboxLimitsToml, WorkspaceMemoryToml,
};
use super::rubber_duck::{RubberDuckModeSetting, RubberDuckSettings};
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

#[cfg(any(feature = "agents", test))]
use ee_agent_host::AgentWebContextConfig;

const DEFAULT_AGENT_MAX_CONCURRENT_PROMPTS: usize = 4;
pub(super) const MAX_AGENT_MAX_CONCURRENT_PROMPTS: usize = 32;
/// Maximum named read-only reference sources kept from config.
pub(crate) const MAX_AGENT_REFERENCES: usize = 16;
/// Maximum reference-name length.
const MAX_AGENT_REFERENCE_NAME_CHARS: usize = 64;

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
            network: ee_sandbox::NetworkAccess::Deny,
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

impl SandboxSettings {
    /// Terminal containment policy.
    #[must_use]
    pub(crate) fn terminal_policy(&self) -> ee_sandbox::SandboxPolicy {
        self.terminal.policy()
    }

    /// Agent-process containment policy.
    #[must_use]
    pub(crate) fn agent_process_policy(&self) -> ee_sandbox::SandboxPolicy {
        self.agent_process.policy()
    }
}

/// Mutable fields shared by both sandbox scopes.
struct SandboxFields<'a> {
    read: &'a mut ee_sandbox::ReadAccess,
    network: &'a mut ee_sandbox::NetworkAccess,
    on_unavailable: &'a mut SandboxUnavailable,
    write_paths: &'a mut Vec<PathBuf>,
    limits: &'a mut ee_sandbox::ProcessLimits,
}

/// Merges one `[agents.sandbox]` patch. Only host-global config may change
/// containment: a checked-in workspace file must not disable it.
pub(super) fn merge_sandbox(
    settings: &mut SandboxSettings,
    patch: &AgentSandboxToml,
    kind: ConfigLayerKind,
) {
    if !kind.is_host_global() {
        eprintln!(
            "ee: warning: {kind} agents.sandbox is host-global only; ignoring layer",
            kind = kind.label()
        );
        return;
    }
    merge_sandbox_fields(
        "agents.sandbox",
        patch.read.as_deref(),
        patch.network.as_deref(),
        patch.on_unavailable.as_deref(),
        patch.write_paths.as_ref(),
        patch.limits.as_ref(),
        SandboxFields {
            read: &mut settings.terminal.read,
            network: &mut settings.terminal.network,
            on_unavailable: &mut settings.terminal.on_unavailable,
            write_paths: &mut settings.terminal.write_paths,
            limits: &mut settings.terminal.limits,
        },
    );
    merge_sandbox_fields(
        "agents.sandbox",
        patch.read.as_deref(),
        patch.network.as_deref(),
        patch.on_unavailable.as_deref(),
        patch.write_paths.as_ref(),
        patch.limits.as_ref(),
        SandboxFields {
            read: &mut settings.agent_process.read,
            network: &mut settings.agent_process.network,
            on_unavailable: &mut settings.agent_process.on_unavailable,
            write_paths: &mut settings.agent_process.write_paths,
            limits: &mut settings.agent_process.limits,
        },
    );
    if let Some(terminal) = &patch.terminal {
        merge_terminal_sandbox(&mut settings.terminal, terminal);
    }
    if let Some(agent_process) = &patch.agent_process {
        merge_agent_process_sandbox(&mut settings.agent_process, agent_process);
    }
}

fn merge_terminal_sandbox(
    settings: &mut TerminalSandboxSettings,
    patch: &AgentTerminalSandboxToml,
) {
    if let Some(mode) = patch.mode.as_deref() {
        match TerminalSandboxMode::parse(mode) {
            Ok(mode) => settings.mode = mode,
            Err(error) => eprintln!("ee: warning: invalid agents.sandbox.terminal.mode: {error}"),
        }
    }
    merge_sandbox_fields(
        "agents.sandbox.terminal",
        patch.read.as_deref(),
        patch.network.as_deref(),
        patch.on_unavailable.as_deref(),
        patch.write_paths.as_ref(),
        patch.limits.as_ref(),
        SandboxFields {
            read: &mut settings.read,
            network: &mut settings.network,
            on_unavailable: &mut settings.on_unavailable,
            write_paths: &mut settings.write_paths,
            limits: &mut settings.limits,
        },
    );
}

fn merge_agent_process_sandbox(
    settings: &mut AgentProcessSandboxSettings,
    patch: &AgentProcessSandboxToml,
) {
    if let Some(mode) = patch.mode.as_deref() {
        match AgentProcessSandboxMode::parse(mode) {
            Ok(mode) => settings.mode = mode,
            Err(error) => {
                eprintln!("ee: warning: invalid agents.sandbox.agent_process.mode: {error}")
            }
        }
    }
    merge_sandbox_fields(
        "agents.sandbox.agent_process",
        patch.read.as_deref(),
        patch.network.as_deref(),
        patch.on_unavailable.as_deref(),
        patch.write_paths.as_ref(),
        patch.limits.as_ref(),
        SandboxFields {
            read: &mut settings.read,
            network: &mut settings.network,
            on_unavailable: &mut settings.on_unavailable,
            write_paths: &mut settings.write_paths,
            limits: &mut settings.limits,
        },
    );
}

fn merge_sandbox_fields(
    label: &str,
    read: Option<&str>,
    network: Option<&str>,
    on_unavailable: Option<&str>,
    write_paths: Option<&Vec<String>>,
    limits: Option<&SandboxLimitsToml>,
    fields: SandboxFields<'_>,
) {
    if let Some(read) = read {
        match ee_sandbox::ReadAccess::parse(read) {
            Ok(value) => *fields.read = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.read: {error}"),
        }
    }
    if let Some(network) = network {
        match ee_sandbox::NetworkAccess::parse(network) {
            Ok(value) => *fields.network = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.network: {error}"),
        }
    }
    if let Some(value) = on_unavailable {
        match SandboxUnavailable::parse(value) {
            Ok(value) => *fields.on_unavailable = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.on_unavailable: {error}"),
        }
    }
    if let Some(paths) = write_paths {
        *fields.write_paths =
            paths.iter().filter(|path| !path.trim().is_empty()).map(PathBuf::from).collect();
    }
    if let Some(limits) = limits {
        *fields.limits = parse_terminal_limits(limits);
    }
}

fn parse_terminal_limits(limits: &SandboxLimitsToml) -> ee_sandbox::ProcessLimits {
    let positive = |value: Option<u64>| value.filter(|value| *value > 0);
    ee_sandbox::ProcessLimits {
        wall_seconds: positive(limits.wall_seconds),
        max_rss_bytes: positive(limits.max_rss_bytes),
        max_cpu_seconds: positive(limits.max_cpu_seconds),
        max_open_files: positive(limits.max_open_files),
        max_file_bytes: positive(limits.max_file_bytes),
        max_processes: positive(limits.max_processes),
    }
}

/// Approval-classifier mode selector (`off` or `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ClassifierMode {
    #[default]
    Off,
    Auto,
}

impl ClassifierMode {
    /// Parses the only two enabled values; everything else stays `off`.
    pub(crate) fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("auto") { Self::Auto } else { Self::Off }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
        }
    }
}

/// Resolved `[agents.approval]` policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentApprovalSettings {
    pub alignment: AgentAlignmentMode,
    /// Typed approval-classifier mode. `None` keeps whatever the agent server
    /// environment declares; `Some` overrides it for servers that expose the
    /// classifier capability.
    pub classifier: Option<ClassifierMode>,
    /// Typed classifier model slot (`default`, `rubber_duck`, or a registered
    /// model id). `None` keeps the server environment value.
    pub classifier_model: Option<String>,
}

/// Merges one `[agents.approval]` patch.  `heuristic` alignment is
/// host-global only: repository (ancestor) config may restrict to `exact` or
/// `off` but can never broaden approval reuse.  Invalid values keep the
/// previous mode and print a bounded warning.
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
        let mode = ClassifierMode::parse(value);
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

pub(super) fn agents_settings_to_toml(agents: &AgentsSettings) -> Option<AgentsToml> {
    Some(AgentsToml {
        enabled: Some(agents.enabled),
        default_agent: agents.default_agent.clone(),
        worktree_isolation: agents.worktree_isolation,
        keep_worktrees: agents.keep_worktrees,
        max_concurrent_prompts: Some(agents.max_concurrent_prompts),
        read_only_modes: Some(agents.read_only_modes.iter().cloned().collect()),
        approval: Some(AgentApprovalToml {
            alignment: Some(agents.approval.alignment.label().to_string()),
            classifier: agents.approval.classifier.map(|mode| mode.label().to_string()),
            classifier_model: agents.approval.classifier_model.clone(),
        }),
        permissions: agents.permissions.clone(),
        remote_permission_mode: agents.remote_permission_mode.clone(),
        references: (!agents.references.is_empty()).then(|| {
            agents
                .references
                .iter()
                .map(|(name, reference)| {
                    let value = match reference {
                        AgentReferenceSettings::Local(path) => {
                            serde_json::Value::String(path.display().to_string())
                        }
                        AgentReferenceSettings::Remote { repository, branch } => {
                            let mut map = serde_json::Map::new();
                            map.insert(
                                String::from("repository"),
                                serde_json::Value::String(repository.clone()),
                            );
                            if let Some(branch) = branch {
                                map.insert(
                                    String::from("branch"),
                                    serde_json::Value::String(branch.clone()),
                                );
                            }
                            serde_json::Value::Object(map)
                        }
                    };
                    (name.clone(), value)
                })
                .collect()
        }),
        workspace_memory: Some(WorkspaceMemoryToml {
            enabled: Some(agents.workspace_memory.enabled),
            persist_notes: Some(agents.workspace_memory.persist_notes),
            max_value_bytes: Some(agents.workspace_memory.max_value_bytes),
            max_active_facts: Some(agents.workspace_memory.max_active_facts),
            max_active_bytes: Some(agents.workspace_memory.max_active_bytes),
            max_total_facts: Some(agents.workspace_memory.max_total_facts),
            max_total_bytes: Some(agents.workspace_memory.max_total_bytes),
            max_recall_results: Some(agents.workspace_memory.max_recall_results),
            busy_timeout_ms: Some(agents.workspace_memory.busy_timeout_ms),
            default_expiry_days: Some(agents.workspace_memory.default_expiry_days),
            candidate_retention_days: Some(agents.workspace_memory.candidate_retention_days),
            stale_retention_days: Some(agents.workspace_memory.stale_retention_days),
            superseded_retention_days: Some(agents.workspace_memory.superseded_retention_days),
        }),
        rubber_duck: Some(RubberDuckToml {
            mode: Some(
                match agents.rubber_duck.mode {
                    RubberDuckModeSetting::Off => "off",
                    RubberDuckModeSetting::Manual => "manual",
                    RubberDuckModeSetting::Automatic => "automatic",
                }
                .to_string(),
            ),
            external_agent_id: agents.rubber_duck.external_agent_id.clone(),
            max_calls: Some(agents.rubber_duck.max_calls),
            max_context_bytes: Some(agents.rubber_duck.max_context_bytes),
            max_output_bytes: Some(agents.rubber_duck.max_output_bytes),
            timeout_ms: Some(agents.rubber_duck.timeout_ms),
        }),
        sandbox: Some(AgentSandboxToml {
            read: None,
            network: None,
            on_unavailable: None,
            write_paths: None,
            limits: None,
            terminal: Some(AgentTerminalSandboxToml {
                mode: Some(agents.sandbox.terminal.mode.label().to_string()),
                read: Some(agents.sandbox.terminal.read.label().to_string()),
                network: Some(agents.sandbox.terminal.network.label().to_string()),
                on_unavailable: Some(agents.sandbox.terminal.on_unavailable.label().to_string()),
                write_paths: Some(
                    agents
                        .sandbox
                        .terminal
                        .write_paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect(),
                ),
                limits: Some(SandboxLimitsToml {
                    wall_seconds: agents.sandbox.terminal.limits.wall_seconds,
                    max_rss_bytes: agents.sandbox.terminal.limits.max_rss_bytes,
                    max_cpu_seconds: agents.sandbox.terminal.limits.max_cpu_seconds,
                    max_open_files: agents.sandbox.terminal.limits.max_open_files,
                    max_file_bytes: agents.sandbox.terminal.limits.max_file_bytes,
                    max_processes: agents.sandbox.terminal.limits.max_processes,
                }),
            }),
            agent_process: Some(AgentProcessSandboxToml {
                mode: Some(agents.sandbox.agent_process.mode.label().to_string()),
                read: Some(agents.sandbox.agent_process.read.label().to_string()),
                network: Some(agents.sandbox.agent_process.network.label().to_string()),
                on_unavailable: Some(
                    agents.sandbox.agent_process.on_unavailable.label().to_string(),
                ),
                write_paths: Some(
                    agents
                        .sandbox
                        .agent_process
                        .write_paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect(),
                ),
                limits: Some(SandboxLimitsToml {
                    wall_seconds: agents.sandbox.agent_process.limits.wall_seconds,
                    max_rss_bytes: agents.sandbox.agent_process.limits.max_rss_bytes,
                    max_cpu_seconds: agents.sandbox.agent_process.limits.max_cpu_seconds,
                    max_open_files: agents.sandbox.agent_process.limits.max_open_files,
                    max_file_bytes: agents.sandbox.agent_process.limits.max_file_bytes,
                    max_processes: agents.sandbox.agent_process.limits.max_processes,
                }),
            }),
        }),
        web_context: {
            #[cfg(any(feature = "agents", test))]
            {
                agent_web_context_settings_to_toml(&agents.web_context)
            }
            #[cfg(not(any(feature = "agents", test)))]
            {
                None
            }
        },
        servers: agents
            .servers
            .iter()
            .map(|(id, server)| {
                (
                    id.clone(),
                    AgentServerToml {
                        label: server.label.clone(),
                        command: Some(server.command.clone()),
                        args: Some(server.args.clone()),
                        // Display paths keep the raw text: literals and
                        // `secret://` references exactly as configured.
                        env: server
                            .env
                            .iter()
                            .map(|(key, value)| (key.clone(), value.raw.clone()))
                            .collect(),
                        cwd: server.cwd.clone(),
                        protocol: (server.protocol != AgentProtocol::Auto)
                            .then(|| server.protocol.label().to_string()),
                        mcp_servers: super::agent_mcp_allowlist::to_toml(server),
                        model: server.runtime.model.clone(),
                        base_url: server.runtime.base_url.clone(),
                        compaction_mode: server.runtime.compaction_mode.as_deref().and_then(
                            |value| match value {
                                "local" => Some(AgentCompactionModeToml::Local),
                                "native" => Some(AgentCompactionModeToml::Native),
                                "auto" => Some(AgentCompactionModeToml::Auto),
                                _ => None,
                            },
                        ),
                        timeout_ms: server.runtime.timeout_ms,
                        headers_timeout_ms: server.runtime.headers_timeout_ms,
                        chunk_timeout_ms: server.runtime.chunk_timeout_ms,
                        retry_max_attempts: server.runtime.retry_max_attempts,
                        retry_base_delay_ms: server.runtime.retry_base_delay_ms,
                        retry_max_delay_ms: server.runtime.retry_max_delay_ms,
                        small_model: server.runtime.small_model.clone(),
                        disable_free_models: server.runtime.disable_free_models,
                        org_id: server.runtime.org_id.clone(),
                        models: (!server.runtime.model_overrides.is_empty()).then(|| {
                            server
                                .runtime
                                .model_overrides
                                .iter()
                                .map(|(id, entry)| {
                                    (
                                        id.clone(),
                                        AgentModelOverrideToml {
                                            disabled: entry.disabled,
                                            variant: entry.variant.clone(),
                                            headers: entry.headers.clone(),
                                            body: entry.body.clone(),
                                        },
                                    )
                                })
                                .collect()
                        }),
                    },
                )
            })
            .collect(),
    })
}

#[cfg(feature = "agents")]
/// Writes one complete agent-server definition to the user config layer.
///
/// Agent setup is deliberately global when the user asks for `--user`:
/// workspace config must never receive machine-local executable paths or
/// encrypted secret references.
pub(crate) fn configure_global_agent_server(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
) -> Result<PathBuf, String> {
    configure_global_agent_server_with_env(
        agent_id,
        command,
        args,
        env_values,
        make_default,
        &ConfigEnvironment::from_process(),
    )
}

#[cfg(feature = "agents")]
pub(super) fn configure_global_agent_server_with_env(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    configure_agent_server_with_env(
        ConfigScope::Global,
        agent_id,
        command,
        args,
        env_values,
        make_default,
        env,
    )
}

#[cfg(feature = "agents")]
/// Writes one complete agent-server definition to the workspace config layer.
/// Secret `secret://` references are written as-is; they resolve only when
/// the workspace trust decision recorded for this repository allows it.
pub(crate) fn configure_local_agent_server(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
) -> Result<PathBuf, String> {
    configure_agent_server_with_env(
        ConfigScope::Local,
        agent_id,
        command,
        args,
        env_values,
        make_default,
        &ConfigEnvironment::from_process(),
    )
}

#[cfg(feature = "agents")]
pub(super) fn configure_agent_server_with_env(
    scope: ConfigScope,
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    let command =
        command.to_str().ok_or_else(|| String::from("agent executable path is not valid UTF-8"))?;
    let split = split_provider_env(command, env_values);
    mutate_config_at_scope(scope, env, |root| {
        let agents = ensure_named_table(root, "agents", "agents")?;
        agents.insert(String::from("enabled"), toml::Value::Boolean(true));
        if make_default {
            agents.insert(String::from("default_agent"), toml::Value::String(agent_id.to_owned()));
        }
        // Setup is authoritative for every input it asks, but it must not
        // wipe settings it does not collect (typed runtime fields, cwd, MCP
        // allowlists, labels). Start from the existing table and overwrite the
        // setup-owned keys below.
        let existing = servers_table(agents, agent_id);
        let mut server = existing.cloned().unwrap_or_default();
        server.insert(String::from("command"), toml::Value::String(command.to_owned()));
        server.insert(
            String::from("protocol"),
            server
                .get("protocol")
                .cloned()
                .unwrap_or_else(|| toml::Value::String(String::from(AgentProtocol::Auto.label()))),
        );
        server.insert(
            String::from("args"),
            toml::Value::Array(args.iter().cloned().map(toml::Value::String).collect()),
        );
        server.insert(
            String::from("env"),
            toml::Value::Table(
                split
                    .env
                    .iter()
                    .map(|(name, value)| (name.clone(), toml::Value::String(value.clone())))
                    .collect(),
            ),
        );
        insert_optional_string(&mut server, "model", split.runtime.model.as_deref());
        insert_optional_string(&mut server, "base_url", split.runtime.base_url.as_deref());
        insert_optional_string(
            &mut server,
            "compaction_mode",
            split.runtime.compaction_mode.as_deref(),
        );
        insert_optional_integer(&mut server, "timeout_ms", split.runtime.timeout_ms);
        insert_optional_integer(
            &mut server,
            "headers_timeout_ms",
            split.runtime.headers_timeout_ms,
        );
        insert_optional_integer(&mut server, "chunk_timeout_ms", split.runtime.chunk_timeout_ms);
        insert_optional_integer(
            &mut server,
            "retry_max_attempts",
            split.runtime.retry_max_attempts.map(u64::from),
        );
        insert_optional_integer(
            &mut server,
            "retry_base_delay_ms",
            split.runtime.retry_base_delay_ms,
        );
        insert_optional_integer(
            &mut server,
            "retry_max_delay_ms",
            split.runtime.retry_max_delay_ms,
        );
        let servers = ensure_named_table(agents, "servers", "agents.servers")?;
        servers.insert(agent_id.to_owned(), toml::Value::Table(server));
        // The approval classifier is a host-global policy even though setup
        // reaches it through one server's manifest. Mirror the collected value
        // into `[agents.approval]` so `ee do config` and the launcher share one
        // typed source; keep the server env as the capability marker.
        if let Some(value) = env_values.get("EE_APPROVAL_CLASSIFIER").map(String::as_str) {
            let approval = ensure_named_table(agents, "approval", "agents.approval")?;
            approval.insert(
                String::from("classifier"),
                toml::Value::String(value.trim().to_ascii_lowercase()),
            );
        }
        if let Some(value) = env_values.get("EE_APPROVAL_CLASSIFIER_MODEL").map(String::as_str) {
            let approval = ensure_named_table(agents, "approval", "agents.approval")?;
            approval.insert(
                String::from("classifier_model"),
                toml::Value::String(value.trim().to_owned()),
            );
        }
        Ok(())
    })
}

fn servers_table<'a>(
    agents: &'a toml::map::Map<String, toml::Value>,
    id: &str,
) -> Option<&'a toml::map::Map<String, toml::Value>> {
    agents.get("servers")?.as_table()?.get(id)?.as_table()
}

fn insert_optional_string(
    table: &mut toml::map::Map<String, toml::Value>,
    key: &str,
    value: Option<&str>,
) {
    if let Some(value) = value {
        table.insert(key.to_owned(), toml::Value::String(value.to_owned()));
    }
}

fn insert_optional_integer(
    table: &mut toml::map::Map<String, toml::Value>,
    key: &str,
    value: Option<u64>,
) {
    if let Some(value) = value {
        // TOML integers are signed; manifests bound these fields well below
        // i64::MAX.
        table
            .insert(key.to_owned(), toml::Value::Integer(i64::try_from(value).unwrap_or(i64::MAX)));
    }
}

/// Setup inputs that predate typed runtime settings arrive as provider-prefixed
/// environment variables. For built-in providers, move the shared runtime knobs
/// into the typed server table and drop them from `env` so the configuration is
/// visible to `ee do config|validate|doctor` and to the canonical `EE_AGENT_*`
/// launch contract. External agents keep their environment untouched.
fn split_provider_env(command: &str, env: &BTreeMap<String, String>) -> ProviderEnvSplit {
    let file = Path::new(command).file_name().and_then(|name| name.to_str()).unwrap_or("");
    if !(file.starts_with("ee-agent-opencode") || file.starts_with("ee-agent-openrouter")) {
        return ProviderEnvSplit {
            env: env.clone(),
            runtime: ee_agent_protocol::RuntimeOverrides::default(),
        };
    }
    let mut env = env.clone();
    let runtime = ee_agent_protocol::RuntimeOverrides {
        model: take_string(&mut env, &["OPENCODE_MODEL", "OPENROUTER_MODEL"]),
        base_url: take_string(&mut env, &["OPENROUTER_API_URL"]),
        compaction_mode: take_string(
            &mut env,
            &["OPENCODE_COMPACTION_MODE", "OPENROUTER_COMPACTION_MODE"],
        ),
        timeout_ms: take_parsed(
            &mut env,
            &[
                "OPENCODE_TIMEOUT_TOTAL_MS",
                "OPENCODE_TIMEOUT_MS",
                "OPENROUTER_TIMEOUT_TOTAL_MS",
                "OPENROUTER_TIMEOUT_MS",
            ],
        ),
        headers_timeout_ms: take_parsed(
            &mut env,
            &["OPENCODE_TIMEOUT_HEADERS_MS", "OPENROUTER_TIMEOUT_HEADERS_MS"],
        ),
        chunk_timeout_ms: take_parsed(
            &mut env,
            &["OPENCODE_TIMEOUT_CHUNK_MS", "OPENROUTER_TIMEOUT_CHUNK_MS"],
        ),
        retry_max_attempts: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_MAX_ATTEMPTS", "OPENROUTER_RETRY_MAX_ATTEMPTS"],
        ),
        retry_base_delay_ms: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_BASE_DELAY_MS", "OPENROUTER_RETRY_BASE_DELAY_MS"],
        ),
        retry_max_delay_ms: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_MAX_DELAY_MS", "OPENROUTER_RETRY_MAX_DELAY_MS"],
        ),
        small_model: take_string(
            &mut env,
            &["OPENCODE_CRITIC_MODEL", "OPENROUTER_RUBBER_DUCK_MODEL"],
        ),
        disable_free_models: take_string(&mut env, &["OPENCODE_DISABLE_FREE_MODELS"]).map(
            |value| {
                matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
            },
        ),
        org_id: take_string(&mut env, &["OPENCODE_ORG_ID"]),
        model_overrides: BTreeMap::new(),
    };
    ProviderEnvSplit { env, runtime }
}

struct ProviderEnvSplit {
    env: BTreeMap<String, String>,
    runtime: ee_agent_protocol::RuntimeOverrides,
}

fn take_string(env: &mut BTreeMap<String, String>, names: &[&str]) -> Option<String> {
    let value = names.iter().find_map(|name| env.remove(*name));
    // A duplicate spelling from an older setup must not stay behind and
    // compete with the typed value at launch time.
    for name in names {
        env.remove(*name);
    }
    value.filter(|value| !value.trim().is_empty())
}

fn take_parsed<T: std::str::FromStr>(
    env: &mut BTreeMap<String, String>,
    names: &[&str],
) -> Option<T> {
    let value = names.iter().find_map(|name| env.get(*name).cloned());
    let parsed = value.and_then(|value| value.trim().parse::<T>().ok());
    if parsed.is_some() {
        for name in names {
            env.remove(*name);
        }
    }
    parsed
}

#[cfg(feature = "agents")]
/// Writes `[agents.rubber_duck]` mode and the external critic agent id into the
/// chosen config layer. Limits stay at defaults unless already configured; the
/// retired `internal_model_id` key is removed so an upgraded file cannot keep a
/// dead backend.
pub(crate) fn configure_rubber_duck(
    scope: ConfigScope,
    mode: RubberDuckModeSetting,
    external_agent_id: Option<&str>,
) -> Result<PathBuf, String> {
    configure_rubber_duck_with_env(
        scope,
        mode,
        external_agent_id,
        &ConfigEnvironment::from_process(),
    )
}

#[cfg(feature = "agents")]
pub(super) fn configure_rubber_duck_with_env(
    scope: ConfigScope,
    mode: RubberDuckModeSetting,
    external_agent_id: Option<&str>,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    if matches!(mode, RubberDuckModeSetting::Off) {
        return Err(String::from("rubber duck setup cannot write mode `off`"));
    }
    if external_agent_id.is_none() {
        return Err(String::from("rubber duck external agent backend is required"));
    }
    mutate_config_at_scope(scope, env, |root| {
        let agents = ensure_named_table(root, "agents", "agents")?;
        let duck = ensure_named_table(agents, "rubber_duck", "agents.rubber_duck")?;
        duck.insert(
            String::from("mode"),
            toml::Value::String(
                match mode {
                    RubberDuckModeSetting::Manual => "manual",
                    RubberDuckModeSetting::Automatic => "automatic",
                    RubberDuckModeSetting::Off => unreachable!("rejected above"),
                }
                .to_owned(),
            ),
        );
        duck.remove("internal_model_id");
        if let Some(agent_id) = external_agent_id {
            duck.insert(
                String::from("external_agent_id"),
                toml::Value::String(agent_id.to_owned()),
            );
        }
        Ok(())
    })
}
