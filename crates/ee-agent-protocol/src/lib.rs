//! ACP (Agent Client Protocol) wire protocol facade for ee agents mode.
//!
//! Per repository policy, protocol code prefers official SDK crates over
//! handrolled wire code.  All ACP wire structs, method metadata, and routing
//! enums come from the official [`agent-client-protocol`] SDK (Apache-2.0)
//! and are re-exported here so that `ee-cli` and `xi-core-lib` never
//! duplicate protocol types.  This crate owns only the ee-specific
//! boundaries the SDK does not cover:
//!
//! - [`version`] — strict v1+v2 version negotiation (fail closed).
//! - [`validate`] — absolute-path and 1-based line invariants at the protocol
//!   boundary; editor-relative coordinates are converted only inside editors.
//! - [`ordering`] — session-update ordering checks (SDK gap: documented in
//!   module docs and tests).
//! - [`capabilities`] — unknown-capability capture for diagnostics that never
//!   enables unsupported behavior, plus v1→v2 capability conversion.
//! - [`registry`] — typed JSON-RPC method registry whose constants are
//!   derived from the SDK's `AGENT_METHOD_NAMES` / `CLIENT_METHOD_NAMES`;
//!   per-method params validation stays local because the SDK's untagged
//!   routing enums cannot validate params by method (documented in tests).
//!
//! Target protocol: ACP v1 (the legacy surface, still spoken by
//! [`ee-agent-host`](https://crates.io/crates/ee-agent-host)) and the draft
//! ACP v2 (agent-side, gated behind the SDK's `unstable_protocol_v2`
//! feature).  Legacy v0 and unknown future versions fail closed everywhere.
//!
//! Both schema generations are re-exported: v1 types at the crate root (the
//! long-standing `ee_agent_protocol::*` surface) and both generations as
//! explicit modules ([`v1`], [`v2`]) for code that must name its wire
//! generation.
//!
//! [`agent-client-protocol`]: https://docs.rs/agent-client-protocol

pub mod approval_meta;
pub mod approval_mode;
pub mod approval_safety;
pub mod backoff;
pub mod capabilities;
pub mod elicitation;
pub mod mcp_over_acp;
pub mod mode;
pub mod ordering;
pub mod prompt_delivery;
pub mod provider_runtime;
pub mod recovery;
pub mod registry;
pub mod rubber_duck_config;
pub mod session_model;
pub mod setup;
pub mod slash_command;
pub mod turn_diff;
pub mod validate;
pub mod version;
pub mod workspace_instructions;

// Convenience re-exports of the boundary helpers at the crate root.
pub use approval_meta::*;
pub use approval_mode::{ApprovalClassifierMode, ToolApprovalMode};
pub use approval_safety::{ApprovalRiskClass, HardBlock, HardBlockCategory, inspect_arguments};
pub use backoff::{RetryBackoff, exponential_backoff};
pub use capabilities::*;
pub use elicitation::*;
pub use ordering::*;
pub use prompt_delivery::PromptDelivery;
pub use provider_runtime::RuntimeOverrides;
pub use recovery::*;
pub use registry::*;
pub use rubber_duck_config::*;
pub use session_model::{
    SESSION_SET_MODEL_METHOD_NAME, SetSessionModelRequest, SetSessionModelResponse,
};
pub use slash_command::*;
pub use turn_diff::{
    SESSION_TURN_DIFF_METHOD_NAME, SessionTurnDiffChange, SessionTurnDiffFile,
    SessionTurnDiffRequest, SessionTurnDiffResponse,
};
pub use validate::*;
pub use version::*;
pub use workspace_instructions::{
    INSTRUCTION_CANDIDATES, INSTRUCTION_SOURCE_BYTES, INSTRUCTION_TOTAL_BYTES, InstructionSource,
    ROOT_INSTRUCTION_CANDIDATES, canonical_or_owned, discover_instruction_sources,
    load_instruction_source,
};

// The MCP-over-ACP facade (Phase 6b) lives in its own module: its runtime
// [`McpServer`](mcp_over_acp::McpServer) re-export shares the `McpServer`
// name with the schema enum re-exported below, so it is never glob-imported.
pub use mcp_over_acp::{EE_PROXY_SERVER_NAME, ee_proxy_acp_entry};
pub use mode::{
    ASK_MODE_ID, BUILTIN_MODE_IDS, ModeClassification, ModeClassificationSource, ModeReadOnlyClass,
    PLAN_MODE_ID, WRITE_MODE_ID, classify as classify_mode,
};

// ── Re-exports from the official SDK ──────────────────────────────────────────

/// All ACP v1 wire types (requests, responses, notifications, updates,
/// content blocks, capabilities, and shared identifiers).
pub use agent_client_protocol::schema::v1::*;

/// The SDK schema modules, re-exported so consumers can name their wire
/// generation explicitly (`ee_agent_protocol::v1`, `ee_agent_protocol::v2`).
pub use agent_client_protocol::schema::{v1, v2};

/// The ACP protocol version marker type (shared across v1/v2 schema).
pub use agent_client_protocol::schema::ProtocolVersion;

/// JSON-RPC error type, error codes, and convenience result alias.
pub use agent_client_protocol::{Error, ErrorCode, Result};

/// JSON-RPC 2.0 envelope types.
pub use agent_client_protocol::schema::v1::{
    JsonRpcBatch, JsonRpcMessage, Notification, Request, RequestId, Response,
};

/// Raw JSON-RPC wire envelope (request / notification / response) used at
/// transport boundaries.  `JsonRpcMessage` above is the typed-message trait;
/// this is the serializable by-value frame exchanged over transports, with
/// `RawJsonRpcParams` as its raw params payload.
pub use agent_client_protocol::{RawJsonRpcMessage, RawJsonRpcParams};

/// High-level SDK entry points (role traits, stdio transport, handlers).
pub use agent_client_protocol::{
    AcpAgent, Agent, Builder, ByteStreams, Channel, Client, ConnectTo, ConnectionTo, DynConnectTo,
    HandleConnectionClose, HandleDispatchFrom, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, Lines, Responder, Role, RunWithConnectionTo, SentRequest, Stdio,
};

/// Handler-registration glue macros used with [`Builder::on_receive_request`]
/// and [`Builder::on_receive_notification`].
pub use agent_client_protocol::{on_receive_notification, on_receive_request};

/// Assistant message-id namespace EE providers reserve for the
/// evidence-derived final-response summary they append at the end of a turn.
///
/// ACP has no terminal-state field, so providers carry the summary as one
/// extra `agent_message_chunk` under this prefix.  Clients that separate model
/// prose from host diagnostics match the prefix instead of rendering the
/// summary as chat content.
pub const FINAL_RESPONSE_MESSAGE_ID_PREFIX: &str = "ee-final-response-";

/// Human-readable list of ACP versions this build implements, for
/// user-facing status.
///
/// The wire representation is the numeric [`ProtocolVersion`]; this string
/// form exists for messages like the `:agents` status line and doctor reports.
/// The host auto-negotiates v2 and falls back to v1 (see [`version`]); both
/// versions remain supported end to end.
pub const SUPPORTED_ACP_VERSION: &str = "v1/v2";
