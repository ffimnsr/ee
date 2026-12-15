//! Agent host for ee agents mode: owns agent subprocess lifecycle, session
//! state, approval gates, and lazy MCP server startup.
//!
//! Protocol types and transport helpers come from the official ACP Rust SDK
//! (re-exported through `ee-agent-protocol`); this crate adds editor-facing
//! integration: session lifecycle, update reduction, the permission broker,
//! and connection lifecycle with timeouts and cancellation.  Agent
//! subprocesses must start lazily after the user enables agents mode and
//! opens the agents pane or runs an agents command.  All agent terminal
//! executions and file writes require an approval path before execution,
//! and agent file writes must route through existing buffer/edit/save
//! semantics (Phase 4 bridges implement those handlers).
//!
//! The crate is UI-free: it exposes deterministic [`AgentEvent`] values and
//! command methods; rendering lives in `ee-cli`.

pub mod connection;
pub mod critic;
pub mod critic_model;
mod critic_policy;
pub mod critic_pool;
pub mod critic_progress;
pub mod error;
pub mod events;
pub mod inbound;
pub mod manager;
pub mod mcp_over_acp;
pub mod permission;
/// Re-export of the shared ruleset evaluator. The orchestrator owns the
/// implementation so agent policy and the host broker cannot drift.
pub mod permission_rules {
    pub use ee_agent_orchestrator::permission_rules::*;
}
pub mod process;
pub mod redact;
pub mod reducer;
pub mod session;
pub mod turn_evidence;
pub mod v2_updates;
pub mod web_context;
mod workspace_memory;
mod workspace_verified_facts;

#[cfg(feature = "test-utils")]
pub mod fake;

pub use connection::{
    AgentConnection, AgentConnectionOptions, DEFAULT_HANDSHAKE_TIMEOUT,
    DEFAULT_MAX_CONCURRENT_PROMPTS, DEFAULT_REQUEST_TIMEOUT, ProtocolPreference,
};
pub use critic::{
    CriticAgentBroker, CriticRevisionObserver, ExternalCriticAttribution, ExternalCriticConfig,
    ExternalCriticPreview, ExternalCriticTrust, ExternalCriticUnavailable,
    ExternalCritiqueCompleted, ExternalCritiqueOutcome, ExternalCritiqueRequest,
    MAX_EXTERNAL_CRITIC_CONTEXT_BYTES, MAX_EXTERNAL_CRITIC_ROOTS,
};
pub use critic_model::{
    ModelChoice, current_model_value, model_choices, model_config_option, model_vendor_family,
    read_only_mode, select_contrasting_model,
};
pub use critic_pool::CriticWarmPool;
pub use critic_progress::CriticProgressEvent;
pub use ee_agent_memory::MemoryRetention;
pub use ee_agent_orchestrator::{
    CritiqueTarget, ReportEvidence, VerifiedCritiqueReport, finding_counts,
    format_critique_findings, format_critique_status,
};
pub use ee_agent_protocol::{
    MAX_RUBBER_DUCK_TIMEOUT, ResolvedRubberDuckConfig, RubberDuckBackend, RubberDuckConfig,
    RubberDuckConfigError, RubberDuckConfigUnavailable, RubberDuckMode,
};
pub use error::AgentError;
pub use events::{
    AgentConnectionState, AgentEvent, ConnectionCloseReason, PermissionCommand,
    PermissionRequestId, PermissionRequestInfo, ThreadCloseReason, TurnMetrics,
};
pub use inbound::{
    ClientRequest, ClientRequestHandler, ClientRequestResponse, ClientRequestResult,
    DenyAllHandler, HandlerCapabilities, ProxyTextEdit, RecordingHandler,
    WorkspaceMemoryMutationOperation,
};
#[cfg(feature = "test-utils")]
pub use manager::FakeTransportFactory;
pub use manager::{AgentManager, AgentManagerConfig, build_context_pack_with_workspace_recaller};
pub use mcp_over_acp::{EeProxyMode, EeProxyToolProfile, MCP_OVER_ACP_MAX_FRAME_BYTES};
pub use permission::{
    AcpPermissionContext, AcpPermissionDecider, AcpPermissionDecision, PermissionBroker,
};
pub use permission_rules::{
    PermissionEffect, PermissionRule, PermissionRuleError, PermissionRuleset, PermissionSideEffect,
    PermissionTarget, SAVED_PERMISSIONS_FILE, load_saved_permissions, saved_permissions_path,
    wildcard_match,
};
pub use process::{
    AgentProcessConfig, McpProcessSandbox, STDERR_MAX_LINE_BYTES, STDERR_MAX_LINES, StderrCapture,
};
pub use reducer::{
    MessageKind, ReducedMessage, SessionState, ToolCallState, UsageInfo, apply_update,
};
pub use session::AgentThread;
pub use turn_evidence::{
    EvidenceCheck, EvidenceRecord, EvidenceRevision, HostValidationRecord, MAX_EVIDENCE_FILES,
    MAX_TURN_OBSERVATIONS, PromptTerminalOutcome, SafeFollowUp, TurnBlocker, TurnEvidence,
    TurnEvidenceError, TurnEvidenceSummary, TurnKey, TurnObservation, TurnTerminalStatus,
    WriteEvidenceOutcome, WriteTransactionStage,
};
pub use web_context::{
    AgentWebContextConfig, BrowserRunRetryPolicy, ReqwestWebTransport, WebContextConfigError,
    WebContextError, WebContextErrorCode, WebContextLimits, WebContextService, WebFetchRequest,
    WebFetchResponse, WebSearchProvenance, WebSearchRequest, WebSearchResponse, WebSearchResult,
    WebTransport, WebTransportRequest, WebTransportResponse,
};
pub use workspace_memory::{
    DEFAULT_WORKSPACE_MEMORY_CANDIDATE_RETENTION_DAYS, DEFAULT_WORKSPACE_MEMORY_EXPIRY_DAYS,
    DEFAULT_WORKSPACE_MEMORY_STALE_RETENTION_DAYS,
    DEFAULT_WORKSPACE_MEMORY_SUPERSEDED_RETENTION_DAYS, WorkspaceMemoryAvailability,
    WorkspaceMemoryBulkMutationResult, WorkspaceMemoryExportDto, WorkspaceMemoryExportProvenance,
    WorkspaceMemoryExportedFact, WorkspaceMemoryHostConfig, WorkspaceMemoryHostError,
    WorkspaceMemoryHostErrorCode, WorkspaceMemoryHostStatus, WorkspaceMemoryMutationApproval,
    WorkspaceMemoryQuotas,
};
pub use workspace_verified_facts::{
    WorkspaceVerifiedFactAuthority, WorkspaceVerifiedFactCandidate,
    WorkspaceVerifiedFactCandidateError, WorkspaceVerifiedFactFreshness,
    WorkspaceVerifiedSourceIdentity, derive_workspace_verified_fact_candidates,
};

/// ACP version label the host speaks.
pub const ACP_VERSION: &str = ee_agent_protocol::SUPPORTED_ACP_VERSION;

/// MCP protocol version the host speaks (newest standard revision).
pub const MCP_PROTOCOL_VERSION: &str = ee_mcp::MCP_PROTOCOL_VERSION;

/// Standard MCP revision range the host negotiates.
pub const MCP_PROTOCOL_VERSION_RANGE: &str = ee_mcp::MCP_PROTOCOL_VERSION_RANGE;

/// Returns `(ACP version, MCP protocol version)` supported by this host build.
pub fn supported_protocol_versions() -> (&'static str, &'static str) {
    (ACP_VERSION, MCP_PROTOCOL_VERSION)
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_speaks_latest_acp_and_mcp_versions() {
        let (acp, mcp) = super::supported_protocol_versions();
        assert_eq!(acp, "v1/v2");
        assert_eq!(mcp, "2026-07-28");
    }
}
