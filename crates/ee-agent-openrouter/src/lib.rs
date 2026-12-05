//! OpenRouter ACP agent provider built on `ee-agent-acp-server`.
//!
//! [`orchestrated::OpenRouterModelAdapter`] feeds OpenRouter into
//! `ee-agent-orchestrator`'s bounded model–tool loop; the framework owns
//! JSON-RPC dispatch, version negotiation, the session store, typed updates,
//! and agent → client requests. The binary in `main.rs` only parses arguments
//! and runs the framework over stdio.
//!
//! All `OPENROUTER_*` configuration variables are documented on
//! [`config::Args`]; `.env` parsing lives in [`dotenv`] and never mutates
//! the process environment.  `OPENROUTER_API_KEY` is used only for the
//! Authorization header and is never logged. [`config_file`] adds the optional
//! `agent-openrouter.json` overlay (deprecated; prefer typed
//! `[agents.servers.<id>]` model/base_url/compaction/timeouts/retry fields in
//! `ee.toml`) for default/small model, disabled models,
//! allowlisted `${VAR}` interpolation, bounded header/body and endpoint
//! overrides).
//!
//! Orchestration is the only provider mode: [`orchestrated::OpenRouterModelAdapter`]
//! feeds OpenRouter into `ee-agent-orchestrator`'s bounded model–tool loop.
//!
//! The transport speaks OpenAI-compatible Chat Completions through
//! `ee-chat-completions`, the provider-neutral transport, codec, SSE decoding,
//! retry boundary, and normalized adapter mapping shared with other
//! OpenAI-compatible providers.  [`openrouter`] keeps only what is OpenRouter's
//! own: the `OPENROUTER_*` names, the `HTTP-Referer` / `X-Title` headers,
//! reasoning-effort request shaping, and error wording.
//!
//! # MCP servers
//!
//! Orchestrated sessions discover session-advertised MCP servers and bridge
//! their tools into the model–tool loop:
//!
//! - The provider advertises `mcp_capabilities.acp`, so the host appends the
//!   ee MCP proxy as an ACP-native `McpServer::Acp` entry and the agent
//!   drives it with `mcp/connect` / `mcp/message` / `mcp/disconnect`.
//! - Stdio `mcpServers` entries are spawned by the agent (the ee proxy stdio
//!   fallback is the same path).  Streamable-HTTP and SSE entries fail
//!   closed at `session/new` (never advertised).
//! - MCP tools reach the model under provider-compatible names: the ee proxy
//!   keeps its `ee_*` names (`ee_workspace_roots`, `ee_search_text`, edit,
//!   format, rename, and terminal tools); external servers are namespaced
//!   `mcp_<server>_<tool>`.  Side effects are classified from the original
//!   MCP names. Default orchestrated policy admits trusted ee proxy writes and
//!   external-network reads only to existing host approval gates; unrelated
//!   destructive operations remain denied.
//! - Server configuration secrets (stdio env values) are redacted from every
//!   transcript, schema, event, log, diagnostic, and error surface.
//! - Discovery failures surface as bounded diagnostics; the turn continues
//!   without the failed server's tools.

pub mod catalog;
pub mod config;
pub mod config_file;
mod options;
mod route_plan;
/// Non-mutating `.env` parsing.
///
/// The parser lives in `ee-agent-acp-server` so every ee agent binary shares one
/// implementation; this module keeps the historical path working.
pub mod dotenv {
    pub use ee_agent_acp_server::dotenv::{
        env_or_dotenv, load_dotenv, load_workspace_dotenv, parse_dotenv,
    };
}
pub mod openrouter;
pub mod orchestrated;
pub mod usage;
