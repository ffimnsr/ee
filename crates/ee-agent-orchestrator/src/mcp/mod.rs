//! Bridge session-advertised MCP servers into the orchestrated
//! tool registry.
//!
//! The host appends the ee MCP proxy to `session/new` — ACP-native
//! `McpServer::Acp` when the agent advertises `mcp_capabilities.acp`, the
//! stdio fallback otherwise.  This module gives the orchestrator provider a
//! per-prompt `McpSessionManager` that:
//!
//! - connects each advertised server (ACP-native through the framework
//!   `ClientBridge` `mcp/*` methods; stdio through an rmcp child-process
//!   transport), bounded by a per-request timeout and the prompt's
//!   cancellation watch;
//! - lists tools and translates them into provider-compatible
//!   [`ToolDefinition`](crate::tools::ToolDefinition)s with a reversible
//!   display → (server, original) dispatch mapping;
//! - classifies side effects from the *original* MCP tool names and
//!   configured metadata (never sanitized display names), defaulting unknown
//!   external tools to a conservative write/overwrite class that policy
//!   denies by default;
//! - executes model tool intents through MCP `tools/call`, mapping `isError`
//!   results to failed [`ToolResult`](crate::tools::ToolResult)s without
//!   crashing the turn;
//! - closes every connection on prompt end (disconnect / child kill).
//!
//! Secrets in server configuration (stdio env values, headers) are redacted
//! from every event, log, diagnostic, schema, and transcript surface.
//!
//! Transport policy: the official `rmcp` SDK is the only MCP wire
//! implementation.  The ACP bridge (`acp_transport`) is transport
//! plumbing only — it maps the SDK's ACP `mcp/*` types onto rmcp's
//! `Transport<RoleClient>` trait, mirroring the host's server-side bridge in
//! `ee-agent-host`; no ACP or MCP wire structs are handrolled.
//!
//! # External server trust contract
//!
//! - Enforced for external stdio and Streamable HTTP servers forwarded by ee
//!   to an ee-spawned agent (`session/new` `mcpServers`).
//! - External ACP agents (opencode and similar) spawn their own MCP servers
//!   and own their tool calls; no ee grant can be enforced there.
//! - Workspace trust is the outer gate: an undecided or untrusted workspace
//!   makes every external grant inert.
//! - A grant pins the canonical workspace identity, server id, canonical
//!   transport fingerprint, exact tool name, input-schema digest, and
//!   category. New tools, schema changes, or transport changes never inherit
//!   trust; `tools/list` annotations are display-only.
//! - Tiers: `read` works in Ask/Plan/Write after scope checks;
//!   `write_create`/`write_modify`/`delete` need Write mode; `execute` needs an
//!   explicit per-tool opt-in and Write mode. `--all-tools` pins the exact
//!   advertised list as `any` (Write mode) and never expands to future tools.
//! - No `network` or `unknown` categories. Trust is a pinned authority grant,
//!   not a sandbox: the external server stays outside ee's process boundary.
//! - Permission rules, workspace scope, and mandatory safeguards still win.

mod acp_transport;
mod descriptor;
mod manager;
mod names;
mod policy;
mod resolve;
mod resource_tools;
mod schema;
mod transport;
mod trust;

pub(crate) use descriptor::McpServerDescriptor;
pub(crate) use manager::{McpDiscoveryDiagnostic, McpSessionManager};
/// Provider-facing MCP tool classification knobs (also re-exported from the
/// crate root for provider configuration).
pub use policy::{McpToolClassSpec, McpToolPolicy};
pub(crate) use resolve::{McpBackedTool, policy_filters_all};
pub(crate) use resource_tools::resource_tools;
