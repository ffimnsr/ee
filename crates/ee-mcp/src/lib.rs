//! MCP (Model Context Protocol) client integration for ee agents mode.
//!
//! Repository policy: prefer the official [`rmcp`] SDK crate over handrolled
//! wire/protocol/transport code.  This crate is a thin adapter around `rmcp`
//! for the standard MCP revisions `2024-11-05` through `2026-07-28`; custom
//! MCP code is allowed only where `rmcp` lacks required behavior, isolated
//! behind thin adapters with tests proving why SDK coverage was insufficient.
//!
//! Protocol boundary: the client negotiates the newest mutually supported
//! standard revision (`2024-11-05`, `2025-03-26`, `2025-06-18`, `2025-11-25`,
//! `2026-07-28`). Revision `2026-07-28` uses the `server/discover` lifecycle;
//! older servers fall back to a legacy `initialize` handshake. Unknown
//! versions fail closed. Deprecated MCP features are intentionally not
//! implemented as client features: `roots`, `sampling`, protocol `logging`,
//! dynamic client registration, and sampling `includeContext:
//! "thisServer"` / `"allServers"`. Transports are stdio and Streamable HTTP
//! only; legacy HTTP+SSE has no fallback and reports [HTTP_SSE_GUIDANCE].
//! Migration paths: workspace files/directories pass through tool parameters,
//! resource URIs, or server config; direct LLM provider APIs replace sampling;
//! stderr or OpenTelemetry replace MCP logging; Client ID Metadata Documents
//! replace dynamic registration.
//!
//! # SDK coverage
//!
//! `rmcp` 3.4 models the full 2026-07-28 protocol: `server/discover`
//! ([`ClientLifecycleMode::Discover`]), per-request `_meta` client context,
//! `ttlMs`/`cacheScope` response caching, MRTR `input_required` rounds with
//! `elicitation/create`, `subscriptions/listen`, Streamable HTTP, and the
//! legacy `initialize` handshake used by older revisions. This crate
//! therefore contains no handrolled JSON-RPC plumbing; ee-owned code is
//! limited to configuration, version negotiation, deprecated-capability
//! policy, secret rejection, primitive namespacing/validation, host events,
//! and lifecycle orchestration.
//!
//! # ee proxy contract
//!
//! Editor proxy tool names are stable `ee_` identifiers. Clients should call
//! `ee_tools_manifest` once per MCP session with no arguments and cache its
//! versioned response. Each entry defines its input schema, side-effect class,
//! approval behavior, transport availability, required host capabilities,
//! output caps, redaction rules, typed error classes, deprecation/replacement
//! metadata, and a minimal schema-valid example. Hosts may advertise a partial
//! tool set, and known disabled tools fail closed as tool-level errors. New
//! incompatible schemas require a new tool name; complex arguments should
//! become smaller focused tools. Paths, sensitive values, and diagnostics stay
//! subject to host validation, bounds, and redaction.
//!
//! [`rmcp`]: https://docs.rs/rmcp
//! [`ClientLifecycleMode::Discover`]: rmcp::service::ClientLifecycleMode

pub mod classify;
pub mod config;
pub mod discovery;
pub mod error;
pub mod events;
#[cfg(feature = "test-utils")]
pub mod fake;
pub mod handler;
pub mod manager;
pub mod proxy;
pub mod registry;
pub mod tool_governance;
pub mod tool_names;
pub mod transport;
pub mod trust;

pub use classify::{SideEffectClass, cacheable_read, exact_trust_eligible, side_effect_class};
pub use config::{
    McpServerConfig, McpServerKind, RawMcpServerSettings, RawStdioSettings,
    RawStreamableHttpSettings, StdioMcpConfig, StreamableHttpConfig,
};
pub use discovery::{CapabilitySnapshot, DiscoveryCache, DiscoverySnapshot};
pub use error::McpError;
pub use events::{ElicitationHandle, McpEvent, McpServerState};
pub use handler::{EeClientHandler, ElicitationBroker};
pub use manager::{McpClientManager, McpSubscription, NamespacedPrimitive};
pub use proxy::{
    BrowserRunAction, BrowserRunRequest, BrowserRunResult, ChangedFileEntry, ChangedFilesResult,
    CodeActionEntry, CodeActionsResult, DEFAULT_GIT_LOG_LIMIT, DEFAULT_TERMINAL_WAIT_ACTIVITY_MS,
    DiagnosticEntry, DiagnosticsResult, DirectoryEntry, DirectoryEntryAll, DocumentSymbolEntry,
    DocumentSymbolsResult, EditTextResult, EeMcpProxy, EeProxyBackend, FetchUrlRequest,
    FetchUrlResult, FileDependencyEdge, FileDependencyMapResult, FileMatch, FilesystemResult,
    GitDiffResult, GitLogEntry, GitLogResult, GitStatusResult, ListDirectoryAllResult,
    ListDirectoryResult, MAX_GIT_LOG_LIMIT, MAX_TERMINAL_COLS, MAX_TERMINAL_ID_BYTES,
    MAX_TERMINAL_INPUT_BYTES, MAX_TERMINAL_LIST_RESULTS, MAX_TERMINAL_NAME_BYTES,
    MAX_TERMINAL_ROWS, MAX_TERMINAL_WAIT_ACTIVITY_MS, MAX_TOOL_ARGUMENT_BYTES,
    MAX_WORKSPACE_FACT_KEY_BYTES, MAX_WORKSPACE_FACT_LIST_RESULTS, MAX_WORKSPACE_FACT_QUERY_BYTES,
    MAX_WORKSPACE_FACT_VALUE_BYTES, MAX_WORKSPACE_MEMORY_IMPORT_BYTES, MIN_TERMINAL_COLS,
    MIN_TERMINAL_ROWS, OpenBufferEntry, OpenBuffersResult, PlannedFileEdit, PlannedTextEdit,
    ProjectInstructionSource, ProjectInstructionsResult, ProxyToolError, ReferenceEntry,
    ReferencesResult, RenamePreviewResult, ReviewContextResult, SearchFilesAllResult,
    SearchFilesResult, SearchTextResult, SessionNoteDeletion, SessionNoteResult,
    SessionNotesResult, SymbolDependencyLocation, SymbolDependencyMapResult,
    SymbolDependencyModuleHint, SymbolDependencyRelatedFile, SymbolDependencyRelation,
    SymbolDependencyTotals, TerminalInputResult, TerminalListResult, TerminalOpenParams,
    TerminalOutputChunk, TerminalOutputResult, TerminalResizeResult, TerminalScreenResult,
    TerminalSummary, TerminalWaitActivityResult, TerminalWaitResult, TextEdit, TextMatch,
    TextRange, ToolManifestEntry, ToolOutputCap, ToolsManifestResult, WebSearchEntry,
    WebSearchRequest, WebSearchResult, WebToolError, WebToolErrorCode, WorkspaceEditResult,
    WorkspaceFact, WorkspaceFactMutationResult, WorkspaceFactProvenance, WorkspaceFactsResult,
    WorkspaceRootsResult,
};
pub use registry::{
    NamespacedPrompt, NamespacedResource, NamespacedTool, PrimitiveRegistry, PrimitiveSummary,
    prompt_text,
};
pub use rmcp::model::{
    ElicitRequestParams as McpElicitRequestParams, ElicitResult as McpElicitResult,
    ElicitationAction as McpElicitationAction,
};
pub use tool_governance::{
    AGENT_KNOWLEDGE_WRITE_TOOL_NAMES, EE_TOOL_SCHEMA_VERSION, STABLE_TOOL_NAMES, ToolGovernance,
    ToolTransport, critic_read_only_tool_names, governance, is_agent_knowledge_write_tool,
    supports_transport, tool_names_for_transport,
};
pub use tool_names::{
    EE_PROXY_SERVER_NAME, EXTERNAL_MCP_TOOL_PREFIX, has_disallowed_tool_name_character,
    provider_tool_name,
};

/// The newest MCP protocol version implemented by the ee MCP client.
pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

/// Every standard MCP revision the ee client and servers accept, oldest
/// first.
pub const MCP_PROTOCOL_VERSIONS: &[&str] =
    &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25", "2026-07-28"];

/// Human-readable supported revision range.
pub const MCP_PROTOCOL_VERSION_RANGE: &str = "2024-11-05..2026-07-28";

/// Revision used for the legacy `initialize` fallback when a server has no
/// `server/discover` endpoint. The server may negotiate down from here.
pub const MCP_LEGACY_FALLBACK_VERSION: &str = "2025-11-25";

/// Operator guidance for servers that only speak the retired HTTP+SSE
/// transport.
pub const HTTP_SSE_GUIDANCE: &str = "legacy HTTP+SSE transport is not supported; use a Streamable HTTP endpoint or a stdio bridge (for example an npx/uvx MCP wrapper) instead";

/// Newest-first negotiation order for the ee MCP client.
#[must_use]
pub fn preferred_protocol_versions() -> Vec<rmcp::model::ProtocolVersion> {
    rmcp::model::ProtocolVersion::known_up_to(&rmcp::model::ProtocolVersion::V_2026_07_28)
        .iter()
        .rev()
        .cloned()
        .collect()
}

/// The revision used for a legacy `initialize` fallback.
#[must_use]
pub fn legacy_fallback_protocol_version() -> rmcp::model::ProtocolVersion {
    rmcp::model::ProtocolVersion::V_2025_11_25
}

/// Whether `version` is one of the standard revisions ee accepts.
#[must_use]
pub fn is_supported_protocol_version(version: &rmcp::model::ProtocolVersion) -> bool {
    rmcp::model::ProtocolVersion::known_up_to(&rmcp::model::ProtocolVersion::V_2026_07_28)
        .contains(version)
}

/// Selects the server's initialize response version: echo a supported
/// request, otherwise offer the newest supported revision so rmcp can
/// negotiate down to the newest legacy revision.
#[must_use]
pub fn negotiate_server_protocol_version(
    requested: &rmcp::model::ProtocolVersion,
) -> rmcp::model::ProtocolVersion {
    if is_supported_protocol_version(requested) {
        requested.clone()
    } else {
        rmcp::model::ProtocolVersion::V_2026_07_28
    }
}

/// Client implementation identity sent in `initialize` and `_meta`.
pub const CLIENT_NAME: &str = "ee";

/// Client implementation version sent in `initialize` and `_meta`.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default per-request timeout when the server config does not set one.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// Default cap on retained stderr diagnostics bytes per server process.
pub const DEFAULT_STDERR_DIAGNOSTICS_CAP: usize = 64 * 1024;
