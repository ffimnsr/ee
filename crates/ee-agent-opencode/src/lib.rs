//! OpenCode Zen and OpenCode Go agent with exact surface routing.
//!
//! OpenCode publishes two independent service surfaces whose model ids overlap
//! while their endpoints and protocol dialects differ, so a model id alone never
//! identifies a request shape. This crate therefore routes by exact
//! `(surface, model)` catalog data instead of assuming every model speaks one
//! OpenAI-shaped API.
//!
//! - [`routes`] is the auditable routing truth: the three dialect identities,
//!   the per-surface catalog, and [`routes::resolve_route`], which fails closed
//!   before any HTTP client, request body, or `Authorization` header exists.
//! - [`config`] defines [`config::ConfigError`], the explicit
//!   `OPENCODE_SURFACE` / `OPENCODE_MODEL` selection, and
//!   [`config::route_profile`], which turns one resolved route into the endpoint
//!   profile its codec sends with.
//! - [`responses`], [`messages`], and [`chat_completions`] are the three
//!   protocol codecs. Each one encodes a normalized transcript, decodes buffered
//!   and streamed output into the same normalized `ModelResponse`, and fails
//!   closed on malformed protocol data before any tool can run. The Responses and
//!   Messages codecs are dialect-specific; the Chat Completions codec is the
//!   shared `ee-chat-completions` client, so nothing is duplicated from
//!   OpenRouter.
//! - [`adapter`] is the production path: [`adapter::OpenCodeModelAdapter`]
//!   builds only the routed dialect's codec, preserves orchestrator cancellation
//!   and streamed-update ordering, and reports failures without a credential or
//!   a raw provider body. [`provider::opencode_provider`] wires one of those
//!   adapters plus every catalog route into `ee-agent-orchestrator` with the
//!   shared ee agent tool policy, and the binary runs that provider over
//!   `ee-agent-acp-server`'s stdio loop, so there is no second ACP loop, tool
//!   executor, or simple provider mode.
//! - Standard ACP `model` config options advertise every catalog route on the
//!   active surface, so the client can run a contrasting read-only critique on
//!   any model without provider-side critic code.
//! - [`family`] holds the declared vendor families contrast needs, and
//!   [`reasoning`] maps `OPENCODE_REASONING_EFFORT` onto the field each dialect
//!   documents.
//! - [`discovery`] is the bounded, display-only `/models` probe behind
//!   `--discover-models`: one explicit local action against the trusted surface
//!   root whose output can never select an endpoint, dialect, or route.
//! - [`config_file`] is the deprecated optional `agent-opencode.json` overlay:
//!   default and
//!   small-model selection, disabled models, allowlisted `${VAR}` interpolation,
//!   and bounded header/body overlays. Credential and endpoint overrides are
//!   rejected.
//! - [`usage`] is the explicit `--usage` probe for workspace budgets and the Go
//!   meter. No startup path calls it, and no result is cached.
//! - [`usage_command`] advertises the provider-scoped `/usage` ACP command from
//!   that probe and answers it before the orchestrator or model sees the
//!   prompt. Only this crate installs the wrapper, so other orchestrator-backed
//!   agents never advertise the command.
//!
//! `OPENCODE_API_KEY` is never read here: route resolution performs no I/O, and
//! no endpoint can be supplied through the environment, so a rejected model
//! cannot disclose a credential to an arbitrary origin.

pub mod adapter;
pub mod catalog;
pub mod chat_completions;
pub mod config;
pub mod config_file;
pub mod dialect;
pub mod discovery;
pub mod family;
pub mod messages;
pub mod provider;
pub mod reasoning;
pub mod responses;
pub mod routes;
pub mod usage;
pub mod usage_command;
