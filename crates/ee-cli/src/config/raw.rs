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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[cfg(any(feature = "agents", test))]
use ee_agent_host::web_context::{
    BraveFreshness, BraveSafeSearchMode, BraveThresholdMode, ExaSearchMode, TavilySearchDepth,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use xi_core_lib::runtime_loader::RuntimeLanguageConfig;

/// Raw `.ee.toml` shape; all fields optional so partial files work.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EeToml {
    pub root: Option<bool>,
    /// `"spaces"` or `"tabs"` (aliases: `"space"`, `"tab"`).
    pub indent_style: Option<String>,
    /// Number of spaces per indent level.
    pub indent_size: Option<usize>,
    /// Visual width of a hard-tab character.
    pub tab_width: Option<usize>,
    /// `"lf"`, `"crlf"`, or `"cr"`.
    pub end_of_line: Option<String>,
    /// Expected charset, e.g. `"utf-8"`.
    pub charset: Option<String>,
    pub trim_trailing_whitespace: Option<bool>,
    pub insert_final_newline: Option<bool>,
    pub format_on_save: Option<bool>,
    pub auto_indent: Option<bool>,
    pub smart_indent: Option<bool>,
    // ── Display options ───────────────────────────────────────────────────
    /// `"absolute"`, `"relative"`, or `"relative_absolute"`.
    pub number_style: Option<String>,
    /// Column position for the color column guide (e.g. `80`).  Omit to disable.
    pub color_column: Option<usize>,
    /// Render visible whitespace markers: `·` space, `→` tab, `╎` leading
    /// whitespace, `•` trailing whitespace, `␣` non-breaking space, `↵` end of
    /// line, and `<`/`>` at clipped left/right edges.  Characters are fixed.
    pub show_visible_whitespace: Option<bool>,
    /// Draw indent guides (a vertical rule at each indent level).
    pub indent_guides: Option<bool>,
    /// Safety cap for indent guides: a block (function or scope) spanning more
    /// lines than this draws no guides.  `0` disables the cap.
    pub indent_guides_max_lines: Option<usize>,
    /// Minimum rows between cursor and screen top/bottom edge.
    pub scroll_offset: Option<usize>,
    pub wrap_lines: Option<bool>,
    pub sign_column: Option<bool>,
    pub cursor_line: Option<bool>,
    /// `"default"` or `"minimal"`.
    pub statusline_format: Option<String>,
    // ── Clipboard options (frontend only) ─────────────────────────────────
    /// Vim-style `clipboard` option: `"unnamedplus"`, `"unnamed"`, `"off"`,
    /// or empty. A comma-separated list is accepted; `unnamedplus` wins.
    pub clipboard: Option<String>,
    /// `"auto"`, `"arboard"`, or `"osc52"`.
    pub clipboard_backend: Option<String>,
    /// Max raw bytes mirrored through OSC 52, measured before base64.
    pub clipboard_osc52_max_bytes: Option<usize>,
    /// Hold the selection briefly on exit so the last yank survives.
    pub clipboard_wait_on_exit: Option<bool>,
    pub lsp: Option<LspToml>,
    #[serde(default)]
    pub formatters: BTreeMap<String, FormatterToml>,
    #[serde(default)]
    pub languages: BTreeMap<String, RuntimeLanguageConfig>,
    pub keymap: Option<KeymapToml>,
    pub agents: Option<AgentsToml>,
    pub mcp: Option<McpToml>,
    pub diff: Option<DiffToml>,
    pub merge: Option<MergeToml>,
    /// Per-plugin enablement and configuration tables.
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginSettingsToml>,
}

/// Raw `[plugins.<name>]` table consumed by the v2 plugin runtime.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginSettingsToml {
    /// When `false`, the plugin is discovered but never activated.
    pub enabled: Option<bool>,
    /// Plugin-owned configuration; validated by the plugin's manifest schema.
    pub config: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LspToml {
    #[serde(default)]
    pub servers: BTreeMap<String, LspServerToml>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LspServerToml {
    pub language_name: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub extensions: Option<Vec<String>>,
    pub filenames: Option<Vec<String>>,
    pub supports_single_file: Option<bool>,
    pub workspace_identifier: Option<String>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub initialization_options: Option<Value>,
}

/// Raw `[formatters.<id>]` table: shared formatter definition.
///
/// One definition can be attached to many languages via
/// `[languages.<id>].formatter = "<id>"` (or `false` to disable formatting).
/// `command`/`args` drive the external runner; `timeout_ms` and
/// `max_output_bytes` are optional runner bounds.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormatterToml {
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentApprovalToml {
    /// Bridge-approval alignment policy: `"exact"` (default),
    /// `"heuristic"`, or `"off"`.
    pub alignment: Option<String>,
    /// Optional approval-classifier override: `"off"` or `"auto"`. Only
    /// agent servers that expose the classifier capability honor it; a
    /// repository layer may only set `off`.
    pub classifier: Option<String>,
    /// Optional classifier model slot (`default`, `rubber_duck`, or a
    /// registered model id). Host-global config only.
    pub classifier_model: Option<String>,
    /// Milliseconds an unanswered approval or agent permission prompt waits
    /// before its configured timeout action runs (default `30000`). `0`
    /// disables the countdown and timeout. Host-global config sets any value;
    /// repository layers may only lengthen or disable it.
    pub prompt_timeout_ms: Option<u64>,
    /// Action applied when an unanswered prompt's timeout expires: `"allow"`
    /// (default) or `"deny"`. Hard deny safeguards and policy denials never
    /// reach a prompt and are unaffected. Host-global config sets either;
    /// repository layers may only tighten to `"deny"`.
    pub on_timeout: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentsToml {
    /// Runtime switch for agents mode.  Defaults to `true`; no agent
    /// subprocess runs until `[agents.servers.<id>]` is configured. Set
    /// `false` to opt out entirely.
    pub enabled: Option<bool>,
    /// Agent server id used when the user starts a session without choosing
    /// an explicit agent.
    pub default_agent: Option<String>,
    /// Opt-in git-worktree isolation for provider write subagents. Applies to
    /// every launched provider; host-global layers only.
    pub worktree_isolation: Option<bool>,
    /// Keep completed child worktrees for host apply instead of pruning them.
    /// Host-global layers only.
    pub keep_worktrees: Option<bool>,
    /// Per-connection prompt concurrency. Valid range: 1 through 32.
    pub max_concurrent_prompts: Option<usize>,
    /// Agent modes that never receive trusted-workspace write auto-approval.
    /// Built-in `ask` and `plan` are always read-only and `write` is the only
    /// built-in writable mode. This list adds provider-specific read-only mode
    /// ids; any other advertised id is unclassified and fails closed for
    /// trusted writes and terminal. An explicit empty list is the documented
    /// opt-out: every advertised mode then permits trusted auto-approval.
    /// Defaults to `["ask", "plan"]`; repository layers may only add modes.
    pub read_only_modes: Option<Vec<String>>,
    /// Bridge-approval alignment policy (`[agents.approval]` table).
    pub approval: Option<AgentApprovalToml>,
    /// Declarative `allow`/`ask`/`deny` permission rules for external agent
    /// `session/request_permission` calls (`[agents.permissions]` table).
    pub permissions: Option<serde_json::Value>,
    /// Remote approval posture for headless drivers: `ask` (default) surfaces
    /// to the client, `rules` uses stored rules only, and `deny` refuses
    /// immediately. Session modes still gate tool classes. Repository layers
    /// may narrow but not widen it.
    pub remote_permission_mode: Option<String>,
    #[serde(default)]
    pub servers: BTreeMap<String, AgentServerToml>,
    /// Named read-only reference sources (`[agents.references]`): a local
    /// path string or `{ repository, branch }` for a cached clone.
    #[serde(default)]
    pub references: Option<BTreeMap<String, serde_json::Value>>,
    /// Optional bounded critic policy.
    pub rubber_duck: Option<RubberDuckToml>,
    /// Explicit opt-in and quotas for durable canonical-workspace memory.
    pub workspace_memory: Option<WorkspaceMemoryToml>,
    /// Trusted configuration for agent web retrieval. Direct fetch is enabled by
    /// default; only user-global config can grant search-provider access. Workspace
    /// files can only disable or restrict web context.
    pub web_context: Option<AgentWebContextToml>,
    /// OS sandbox policy shared by terminal commands and agent/MCP helper
    /// processes (`[agents.sandbox]`).
    pub sandbox: Option<AgentSandboxToml>,
}

/// Raw `[agents.sandbox]` table.
///
/// Root `read`, `write_paths`, and `limits` apply to both scopes. Root
/// `network` and `on_unavailable` apply only to terminal commands; agent
/// processes keep their own defaults. The `terminal` and `agent_process`
/// sub-tables select the scope mode and may override any shared field.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub(crate) struct AgentSandboxToml {
    #[serde(flatten)]
    pub common: SandboxCommonToml,
    /// Prompt-free native terminal commands.
    pub terminal: Option<AgentTerminalSandboxToml>,
    /// Agent subprocesses and host-spawned helper processes.
    pub agent_process: Option<AgentProcessSandboxToml>,
}

/// Shared sandbox fields used by the root table and both scope sub-tables.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub(crate) struct SandboxCommonToml {
    /// `broad` (default) or `workspace`.
    pub read: Option<String>,
    /// `allow` (default) or `deny`.
    pub network: Option<String>,
    /// `prompt` (default), `deny`, or `warn` when the backend is unavailable.
    pub on_unavailable: Option<String>,
    /// Additional host write paths; each must exist and canonicalize.
    pub write_paths: Option<Vec<String>>,
    /// Resource ceilings for sandboxed processes.
    pub limits: Option<SandboxLimitsToml>,
}

/// Raw `[agents.sandbox.terminal]` table.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub(crate) struct AgentTerminalSandboxToml {
    /// `off`, `granted` (default), or `all`.
    pub mode: Option<String>,
    #[serde(flatten)]
    pub common: SandboxCommonToml,
}

/// Raw `[agents.sandbox.agent_process]` table.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub(crate) struct AgentProcessSandboxToml {
    /// `off` (default) or `workspace-write`.
    pub mode: Option<String>,
    #[serde(flatten)]
    pub common: SandboxCommonToml,
}

/// Raw sandbox resource limits table (`[agents.sandbox[.<scope>].limits]`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SandboxLimitsToml {
    pub wall_seconds: Option<u64>,
    pub max_rss_bytes: Option<u64>,
    pub max_cpu_seconds: Option<u64>,
    pub max_open_files: Option<u64>,
    pub max_file_bytes: Option<u64>,
    pub max_processes: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceMemoryToml {
    /// Enables durable workspace memory. Defaults to `true` when agents
    /// mode is enabled; set `false` to opt out.
    pub enabled: Option<bool>,
    /// Persists session notes to the host state directory. Defaults to
    /// `false`; notes stay in-memory only when disabled.
    pub persist_notes: Option<bool>,
    /// Maximum UTF-8 bytes in one fact value.
    pub max_value_bytes: Option<usize>,
    /// Maximum active facts in one canonical workspace scope.
    pub max_active_facts: Option<usize>,
    /// Maximum combined UTF-8 bytes across active facts.
    pub max_active_bytes: Option<usize>,
    /// Maximum retained fact rows, including candidates and history.
    pub max_total_facts: Option<usize>,
    /// Maximum retained fact value bytes, including candidates and history.
    pub max_total_bytes: Option<usize>,
    /// Maximum facts returned by one recall operation.
    pub max_recall_results: Option<usize>,
    /// SQLite busy timeout in milliseconds.
    pub busy_timeout_ms: Option<u64>,
    /// Default fact lifetime in days. `0` disables implicit expiry.
    pub default_expiry_days: Option<u64>,
    /// Days to retain unverified agent candidates.
    pub candidate_retention_days: Option<u64>,
    /// Days to retain stale and retracted facts.
    pub stale_retention_days: Option<u64>,
    /// Days to retain superseded fact history.
    pub superseded_retention_days: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RubberDuckToml {
    /// Enables the one EE rubber duck critic. Defaults to `true`.
    pub enabled: Option<bool>,
    /// `auto`, `agent:<id>` for another configured agent, or `model:<id>` for
    /// a contrasting model on the active provider. Defaults to `auto`.
    pub target: Option<String>,
    /// Optional non-zero timeout in milliseconds. Omitted means no forced
    /// cutoff; the user can still cancel the review.
    pub timeout_ms: Option<u64>,
}

/// Raw `[agents.web_context]` definition. A user-global opaque provider secret
/// reference is resolved only when web search service construction needs it.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentWebContextToml {
    /// Enables optional web retrieval. Defaults to `true`.
    pub enabled: Option<bool>,
    /// Selected trusted search provider. Omitted defaults to `keyless`, the
    /// public keyless provider pool. Set `searxng`, `exa`, `brave_llm_context`,
    /// or `tavily` to use a configured provider.
    pub backend: Option<WebContextBackendToml>,
    /// HTTPS endpoint for SearXNG only.
    #[serde(alias = "search_endpoint")]
    pub endpoint: Option<String>,
    /// Exact hosts preapproved by user-global configuration.
    #[serde(alias = "preapproved_hosts")]
    pub hosts: Option<BTreeSet<String>>,
    /// Bounded response, text, search-result, redirect, timeout, and concurrency limits.
    pub limits: Option<WebContextLimitsToml>,
    /// Exact `secret://<name>` reference accepted only from user-global config.
    /// It remains opaque until lazy web-search service construction.
    pub provider_secret_reference: Option<String>,
    /// Cloudflare account id for Browser Run. Browser Run stays disabled unless
    /// this and `browser_run_api_token_reference` are configured user-globally.
    pub browser_run_account_id: Option<String>,
    /// Exact `secret://<name>` reference for Cloudflare Browser Run API token.
    pub browser_run_api_token_reference: Option<String>,
    /// Total Browser Run attempts, including initial request. Defaults to 3; max 5.
    pub browser_run_max_attempts: Option<u8>,
    /// Exponential fallback delay before first retry. Defaults to 500 ms.
    pub browser_run_base_delay_ms: Option<u64>,
    /// Cap for Retry-After and exponential retry delay. Defaults to 10_000 ms.
    pub browser_run_max_delay_ms: Option<u64>,
    /// Exa-specific search options. Valid only when `backend = "exa"`.
    pub exa: Option<ExaSearchOptionsToml>,
    /// Brave LLM Context-specific search options. Valid only when
    /// `backend = "brave_llm_context"`.
    pub brave_llm_context: Option<BraveLlmContextOptionsToml>,
    /// Tavily-specific search options. Valid only when `backend = "tavily"`.
    pub tavily: Option<TavilySearchOptionsToml>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WebContextBackendToml {
    // Default keyless public search pool (Exa, Parallel, TinyFish, Tavily).
    #[default]
    Keyless,
    Searxng,
    Exa,
    BraveLlmContext,
    Tavily,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExaSearchOptionsToml {
    /// Maximum results. Defaults to bounded host result limit.
    pub max_results: Option<usize>,
    /// Exa search mode. Defaults to `auto`; result highlights remain enabled by adapter policy.
    pub search_mode: Option<ExaSearchModeToml>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExaSearchModeToml {
    #[default]
    Auto,
    Neural,
    Fast,
}

#[cfg(any(feature = "agents", test))]
impl From<ExaSearchModeToml> for ExaSearchMode {
    fn from(value: ExaSearchModeToml) -> Self {
        match value {
            ExaSearchModeToml::Auto => Self::Auto,
            ExaSearchModeToml::Neural => Self::Neural,
            ExaSearchModeToml::Fast => Self::Fast,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TavilySearchOptionsToml {
    /// Maximum results. Defaults to bounded host result limit.
    pub max_results: Option<usize>,
    /// Chunks per source. Defaults to `3` and cannot exceed it.
    pub chunks_per_source: Option<usize>,
    /// Search depth. Defaults to `advanced`.
    pub search_depth: Option<TavilySearchDepthToml>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TavilySearchDepthToml {
    #[default]
    Basic,
    Advanced,
}

#[cfg(any(feature = "agents", test))]
impl From<TavilySearchDepthToml> for TavilySearchDepth {
    fn from(value: TavilySearchDepthToml) -> Self {
        match value {
            TavilySearchDepthToml::Basic => Self::Basic,
            TavilySearchDepthToml::Advanced => Self::Advanced,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BraveLlmContextOptionsToml {
    /// Bounded cited result count.
    pub max_results: Option<usize>,
    /// Bounded grounding token budget, clamped to host text limit.
    pub max_tokens: Option<usize>,
    /// Bounded cited URL count.
    pub max_urls: Option<usize>,
    /// Bounded grounding snippet count.
    pub max_snippets: Option<usize>,
    pub threshold_mode: Option<BraveThresholdModeToml>,
    pub freshness: Option<BraveFreshnessToml>,
    /// Safe-search mode. Local recall is deliberately unavailable.
    pub safe_search: Option<BraveSafeSearchModeToml>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BraveThresholdModeToml {
    #[default]
    Balanced,
    Strict,
}

#[cfg(any(feature = "agents", test))]
impl From<BraveThresholdModeToml> for BraveThresholdMode {
    fn from(value: BraveThresholdModeToml) -> Self {
        match value {
            BraveThresholdModeToml::Balanced => Self::Balanced,
            BraveThresholdModeToml::Strict => Self::Strict,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BraveFreshnessToml {
    #[default]
    Any,
    Day,
    Week,
    Month,
}

#[cfg(any(feature = "agents", test))]
impl From<BraveFreshnessToml> for BraveFreshness {
    fn from(value: BraveFreshnessToml) -> Self {
        match value {
            BraveFreshnessToml::Any => Self::Any,
            BraveFreshnessToml::Day => Self::Day,
            BraveFreshnessToml::Week => Self::Week,
            BraveFreshnessToml::Month => Self::Month,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BraveSafeSearchModeToml {
    Off,
    #[default]
    Moderate,
    Strict,
}

#[cfg(any(feature = "agents", test))]
impl From<BraveSafeSearchModeToml> for BraveSafeSearchMode {
    fn from(value: BraveSafeSearchModeToml) -> Self {
        match value {
            BraveSafeSearchModeToml::Off => Self::Off,
            BraveSafeSearchModeToml::Moderate => Self::Moderate,
            BraveSafeSearchModeToml::Strict => Self::Strict,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebContextLimitsToml {
    pub max_response_bytes: Option<usize>,
    pub max_text_bytes: Option<usize>,
    pub max_search_results: Option<usize>,
    pub max_redirects: Option<usize>,
    /// Total request timeout in milliseconds.
    pub request_timeout_ms: Option<u64>,
    /// Maximum simultaneous web requests.
    pub max_concurrent_requests: Option<usize>,
}

/// Raw `[agents.servers.<id>]` definition.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentServerToml {
    /// Optional display label. Never used as subprocess identity.
    pub label: Option<String>,
    /// Executable invoked to start the ACP agent subprocess.
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    /// Environment variables for the agent subprocess. An exact
    /// `secret://<name>` value is resolved from the host-bound encrypted
    /// secrets store (`ee secrets`) only when the agent launches.
    /// User-layer values resolve unconditionally; workspace (`Ancestor`)
    /// values resolve only when the host-local workspace trust decision
    /// allows it (`ee trust workspace`), and system-layer references are rejected.
    /// Env values are exact-reference-only: a value that merely embeds the
    /// prefix is rejected so a mistaken template never reaches the agent
    /// process unresolved.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Working directory for the agent subprocess; inherits `ee` when unset.
    pub cwd: Option<PathBuf>,
    /// ACP protocol preference for this agent: `auto` (default) probes v2
    /// and falls back to v1; `v1`/`v2` pin the surface. ACP v2 is Preview and
    /// requires an MCP route for client tools.
    pub protocol: Option<String>,
    /// Optional allowlist of configured MCP server ids forwarded to this
    /// agent. Omitted forwards every configured server; an explicit empty
    /// list forwards none. The built-in `ee` proxy is always attached and is
    /// not governed by this list.
    pub mcp_servers: Option<Vec<String>>,
    /// Provider model id override. Passed to built-in providers through the
    /// canonical `EE_AGENT_MODEL` contract; provider-prefixed variables are
    /// deprecated for host-launched agents.
    pub model: Option<String>,
    /// Provider endpoint override. Must be an absolute `http(s)` URL without
    /// embedded credentials. Providers whose endpoints are catalog-derived
    /// (OpenCode) reject it at startup.
    pub base_url: Option<String>,
    /// `/compact` strategy: `local` (default), `native`, or `auto`.
    pub compaction_mode: Option<AgentCompactionModeToml>,
    /// Whole-exchange timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Budget until response headers arrive, in milliseconds.
    pub headers_timeout_ms: Option<u64>,
    /// Idle budget between streamed chunks, in milliseconds.
    pub chunk_timeout_ms: Option<u64>,
    /// Maximum transient retries per model call.
    pub retry_max_attempts: Option<u32>,
    /// Initial retry backoff in milliseconds.
    pub retry_base_delay_ms: Option<u64>,
    /// Retry backoff cap in milliseconds.
    pub retry_max_delay_ms: Option<u64>,
    /// Optional critic/small model id (provider native critic).
    pub small_model: Option<String>,
    /// Reject free catalog models for the primary route.
    pub disable_free_models: Option<bool>,
    /// Provider organization id (OpenCode usage probe).
    pub org_id: Option<String>,
    /// Typed per-model overrides keyed by exact provider model id. Replaces the
    /// deprecated provider JSON files for disabled models, variants, headers,
    /// and request-body overlays.
    #[serde(default)]
    pub models: Option<BTreeMap<String, AgentModelOverrideToml>>,
}

/// Typed per-model provider override for one `[agents.servers.<id>]` block.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentModelOverrideToml {
    /// Exclude this model from flag, environment, and default selection.
    pub disabled: Option<bool>,
    /// Reasoning variant appended when the selector carries none.
    pub variant: Option<String>,
    /// Extra request headers for this model.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Request-body fields deep-merged into this model's requests.
    pub body: Option<Value>,
}

/// Typed `/compact` strategy for a provider server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentCompactionModeToml {
    Local,
    Native,
    Auto,
}

impl AgentCompactionModeToml {
    /// Stable lowercase config label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Native => "native",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpToml {
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerToml>,
    /// ee MCP proxy mode. Raw layers may omit it; agents mode defaults it on
    /// unless a layer explicitly sets `enabled = false`.
    #[serde(default)]
    pub proxy: Option<McpProxyToml>,
}

/// Raw `[mcp.proxy]` settings.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpProxyToml {
    /// Whether the ee MCP proxy starts with agents mode.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpServerToml {
    /// Transport discriminator: `"stdio"` or `"streamable_http"`.
    pub transport: McpTransportToml,
    /// Whether the effective server is active. Defaults to `true`; an
    /// explicit `false` in a higher layer disables a lower-layer definition,
    /// and a still higher layer can re-enable it. Standard MCP JSON
    /// `disabled = true` / `enabled = false` imports as this flag.
    pub enabled: Option<bool>,
    // ── stdio transport fields ─────────────────────────────────────────────
    /// Executable invoked to start the MCP server.
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    /// Environment variables for the stdio server. An exact
    /// `secret://<name>` value resolves from the host-bound encrypted
    /// secrets store only when the server starts; workspace (`Ancestor`)
    /// references resolve only for a trusted workspace, and system-layer
    /// references are rejected. Env values are exact-reference-only: a value
    /// that merely embeds the prefix is rejected.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Working directory for the MCP server; inherits `ee` when unset.
    pub cwd: Option<PathBuf>,
    // ── streamable_http transport fields ───────────────────────────────────
    /// Absolute `http(s)` endpoint URL of the MCP server.
    pub url: Option<String>,
    /// HTTP headers for the streamable_http server. A header value may be an
    /// exact `secret://<name>` reference or a template embedding exactly one
    /// reference token (for example `Bearer secret://mcp-token`); either
    /// resolves only when the server starts, under the same workspace trust
    /// rule as `env`.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Request timeout in milliseconds; defaults to 30 000.
    pub timeout_ms: Option<u64>,
}

/// Raw `[diff]` settings for the interactive diff viewer.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiffToml {
    /// Preferred layout: `"auto"`, `"side_by_side"`, or `"unified"`.
    pub layout: Option<String>,
    /// Line alignment algorithm: `"histogram"`, `"patience"`, or `"myers"`.
    pub algorithm: Option<String>,
    /// Unchanged context lines shown around hunks.
    pub context_lines: Option<usize>,
    /// Compute bounded intra-line word/char spans for modified pairs.
    pub inline_diff: Option<bool>,
    /// Whitespace comparison mode: `"exact"`, `"ignore_changes"`, or `"ignore_all"`.
    pub whitespace: Option<String>,
    /// Scroll both panes horizontally together.
    pub sync_horizontal_scroll: Option<bool>,
    /// Open the changed-files sidebar by default.
    pub sidebar_open: Option<bool>,
    /// Maximum file size (bytes) rendered as a diff before showing a summary card.
    pub max_file_bytes: Option<u64>,
}

/// Raw `[merge]` settings for the three-way merge workspace.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeToml {
    /// Initial layout: `"3+1"`, `"2+1"`, or `"inline"`.
    pub layout: Option<String>,
    /// Show the BASE reference pane when available.
    pub show_base: Option<bool>,
    /// Move to the next unresolved conflict after each resolution pick.
    pub auto_advance_conflict: Option<bool>,
    /// Block saves when stray conflict markers remain in the result.
    pub guard_conflict_markers: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum McpTransportToml {
    Stdio,
    StreamableHttp,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeymapToml {
    pub inherit_defaults: Option<bool>,
    pub sequence_timeout_ms: Option<u64>,
    #[serde(default)]
    pub unbind: Vec<KeyBindingTargetToml>,
    #[serde(default)]
    pub bindings: Vec<KeyBindingEntryToml>,
    #[serde(default)]
    pub sequence_bindings: Vec<KeySequenceBindingToml>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyBindingTargetToml {
    pub mode: String,
    pub key: String,
    pub prefix: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyBindingEntryToml {
    pub mode: String,
    pub key: String,
    pub prefix: Option<String>,
    pub action: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeySequenceBindingToml {
    pub mode: String,
    pub keys: Vec<String>,
    pub action: String,
    pub description: Option<String>,
}

/// Fields shared by `[agents.sandbox]` and its scope sub-tables. `serde`
/// rejects `deny_unknown_fields` together with `flatten`, so the loader
/// validates the raw table before deserializing.
const SANDBOX_COMMON_KEYS: &[&str] =
    &["read", "network", "on_unavailable", "write_paths", "limits"];
const SANDBOX_LIMIT_KEYS: &[&str] = &[
    "wall_seconds",
    "max_rss_bytes",
    "max_cpu_seconds",
    "max_open_files",
    "max_file_bytes",
    "max_processes",
];

fn validate_sandbox_table(value: &toml::Value, label: &str, extra: &[&str]) -> Result<(), String> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    for key in table.keys() {
        if !SANDBOX_COMMON_KEYS.contains(&key.as_str()) && !extra.contains(&key.as_str()) {
            return Err(format!("unknown field `{key}` in {label}"));
        }
    }
    if let Some(limits) = table.get("limits") {
        let Some(limits) = limits.as_table() else {
            return Ok(());
        };
        for key in limits.keys() {
            if !SANDBOX_LIMIT_KEYS.contains(&key.as_str()) {
                return Err(format!("unknown field `{key}` in {label}.limits"));
            }
        }
    }
    Ok(())
}

fn validate_sandbox_keys(root: &toml::Value) -> Result<(), String> {
    let Some(sandbox) = root.get("agents").and_then(|agents| agents.get("sandbox")) else {
        return Ok(());
    };
    validate_sandbox_table(sandbox, "agents.sandbox", &["terminal", "agent_process"])?;
    for (scope, extra) in [("terminal", &["mode"][..]), ("agent_process", &["mode"][..])] {
        if let Some(table) = sandbox.get(scope) {
            validate_sandbox_table(table, &format!("agents.sandbox.{scope}"), extra)?;
        }
    }
    Ok(())
}

/// Parse one `.ee.toml` file if it exists and is readable.
pub(super) fn parse_ee_toml(path: &Path) -> Option<EeToml> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return None,
    };
    let value: toml::Value = match toml::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("ee: warning: failed to parse {}: {}", path.display(), error);
            return None;
        }
    };
    if let Err(error) = validate_sandbox_keys(&value) {
        eprintln!("ee: warning: failed to parse {}: {error}", path.display());
        return None;
    }
    match value.try_into::<EeToml>() {
        Ok(patch) => Some(patch),
        Err(error) => {
            // Surface parse errors so users can fix them, but don't abort.
            eprintln!("ee: warning: failed to parse {}: {}", path.display(), error);
            None
        }
    }
}

pub(super) fn keymap_settings_to_toml(
    keymap: &crate::keymap::KeymapSettings,
) -> Option<KeymapToml> {
    let mut unbind = Vec::new();
    let mut bindings = Vec::new();
    for operation in &keymap.operations {
        match operation {
            crate::keymap::KeymapOperation::Unbind(binding) => unbind.push(KeyBindingTargetToml {
                mode: crate::keymap::format_binding_mode(binding.mode).to_string(),
                key: crate::keymap::format_key_press(crate::keymap::KeyPress {
                    key: binding.key,
                    modifiers: binding.modifiers,
                }),
                prefix: binding.prefix.map(|prefix| prefix.to_string()),
            }),
            crate::keymap::KeymapOperation::Bind { binding, action } => {
                bindings.push(KeyBindingEntryToml {
                    mode: crate::keymap::format_binding_mode(binding.mode).to_string(),
                    key: crate::keymap::format_key_press(crate::keymap::KeyPress {
                        key: binding.key,
                        modifiers: binding.modifiers,
                    }),
                    prefix: binding.prefix.map(|prefix| prefix.to_string()),
                    action: crate::keymap::format_action_spec(action),
                })
            }
        }
    }
    let sequence_bindings = keymap
        .sequence_bindings
        .iter()
        .map(|binding| KeySequenceBindingToml {
            mode: crate::keymap::format_binding_mode(binding.mode).to_string(),
            keys: binding.sequence.iter().copied().map(crate::keymap::format_key_press).collect(),
            action: crate::keymap::format_action_spec(&binding.action),
            description: Some(binding.description.clone()),
        })
        .collect::<Vec<_>>();
    let keymap = KeymapToml {
        inherit_defaults: Some(keymap.inherit_defaults),
        sequence_timeout_ms: Some(keymap.sequence_timeout_ms),
        unbind,
        bindings,
        sequence_bindings,
    };
    Some(keymap)
}

pub(super) fn parse_config_document(path: &Path) -> Result<toml::Value, String> {
    match fs::read_to_string(path) {
        Ok(contents) => toml::from_str::<toml::Value>(&contents)
            .map_err(|err| format!("Config parse error in {}: {err}", path.display())),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            Ok(toml::Value::Table(toml::map::Map::new()))
        }
        Err(err) => Err(format!("Cannot read {}: {err}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_unknown_keys_are_rejected_at_every_level() {
        for document in [
            "[agents.sandbox]\nbogus = true\n",
            "[agents.sandbox.terminal]\nbogus = true\n",
            "[agents.sandbox.agent_process]\nbogus = true\n",
            "[agents.sandbox.limits]\nbogus = 1\n",
        ] {
            let value: toml::Value = toml::from_str(document).unwrap();
            assert!(validate_sandbox_keys(&value).is_err(), "{document}");
        }
        let value: toml::Value =
            toml::from_str("[agents.sandbox]\nread = \"workspace\"\n").unwrap();
        assert!(validate_sandbox_keys(&value).is_ok());
    }

    #[test]
    fn flattened_common_fields_parse_on_the_root_and_both_scopes() {
        let patch: EeToml = toml::from_str(
            "[agents.sandbox]\nread = \"workspace\"\nwrite_paths = [\"/tmp/cache\"]\n\n[agents.sandbox.terminal]\nmode = \"all\"\nnetwork = \"allow\"\n\n[agents.sandbox.agent_process]\nmode = \"workspace-write\"\nlimits = { wall_seconds = 5 }\n",
        )
        .unwrap();
        let sandbox = patch.agents.unwrap().sandbox.unwrap();
        assert_eq!(sandbox.common.read.as_deref(), Some("workspace"));
        assert_eq!(sandbox.common.write_paths.as_deref(), Some(&[String::from("/tmp/cache")][..]));
        let terminal = sandbox.terminal.unwrap();
        assert_eq!(terminal.mode.as_deref(), Some("all"));
        assert_eq!(terminal.common.network.as_deref(), Some("allow"));
        let agent_process = sandbox.agent_process.unwrap();
        assert_eq!(
            agent_process.common.limits.as_ref().and_then(|limits| limits.wall_seconds),
            Some(5)
        );
    }
}
