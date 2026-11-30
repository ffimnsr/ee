//! Shared resolution of configured MCP servers.
//!
//! Configured `[mcp.servers.<id>]` entries carry `secret://` references in
//! env values and HTTP headers.  This module resolves one server exactly like
//! the agents pane does: literal values pass through, references resolve
//! through the host-local secret store only under the workspace trust policy,
//! and every failure is reported without leaking a value.
//!
//! Both the agents pane and the external MCP trust CLI use this module so
//! there is exactly one resolution path and one secret-redaction boundary.

use std::collections::BTreeMap;

use crate::config::McpServerSettings;
use crate::secrets::resolve::WorkspaceRefPolicy;

/// One MCP server with env/headers resolved for use, plus the bare secret
/// values that must feed stderr/diagnostic redaction.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedMcpServer {
    pub(crate) id: String,
    pub(crate) settings: McpServerSettings,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) secrets: Vec<String>,
}

/// Resolves one MCP server's env/headers. Returns `Err` (fail closed, server
/// skipped and reported) when references cannot resolve: missing store,
/// denied workspace trust, malformed reference, or a missing/foreign secret.
/// Literal-only servers never touch the store.
pub(crate) fn resolve_mcp_values(
    id: &str,
    settings: &McpServerSettings,
    store: Option<&crate::secrets::SecretStore>,
    workspace_refs: WorkspaceRefPolicy,
) -> Result<ResolvedMcpServer, String> {
    use crate::secrets::resolve::{
        header_value_has_reference, resolve_embedded_reference, resolve_secret_values_collect,
    };

    let mut env = BTreeMap::new();
    let mut headers = BTreeMap::new();
    let mut secrets = Vec::new();
    match settings {
        McpServerSettings::Stdio { env: configured, .. } => {
            if crate::secrets::resolve::mcp_server_has_references(settings) {
                // Exact references resolve from the store; a literal that
                // embeds the prefix fails closed instead of reaching the
                // server as an unresolved template.
                let Some(store) = store else {
                    return Err(String::from("secrets store unavailable"));
                };
                (env, secrets) = resolve_secret_values_collect(store, configured, workspace_refs)
                    .map_err(|error| error.to_string())?;
            } else {
                env = configured
                    .iter()
                    .map(|(key, value)| (key.clone(), value.raw.clone()))
                    .collect();
            }
        }
        McpServerSettings::StreamableHttp { headers: configured, .. } => {
            for (key, value) in configured {
                if header_value_has_reference(value) {
                    let Some(store) = store else {
                        return Err(String::from("secrets store unavailable"));
                    };
                    match resolve_embedded_reference(store, value, workspace_refs) {
                        Ok(resolved) => {
                            headers.insert(key.clone(), resolved.resolved);
                            secrets.extend(resolved.secret);
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                } else {
                    headers.insert(key.clone(), value.raw.clone());
                }
            }
        }
    }
    Ok(ResolvedMcpServer { id: id.to_owned(), settings: settings.clone(), env, headers, secrets })
}

/// Canonical external transport fingerprint for one resolved server.
///
/// Stdio hashes command, argv, resolved cwd, and sorted env *names*; HTTP
/// hashes the full URL plus sorted header *names*. Values never enter the
/// identity.
pub(crate) fn external_transport_identity(server: &ResolvedMcpServer) -> String {
    match &server.settings {
        McpServerSettings::Stdio { command, args, cwd, .. } => {
            let resolved_cwd = cwd
                .as_ref()
                .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()));
            let env_names = server.env.keys().cloned().collect::<Vec<_>>();
            ee_mcp::trust::stdio_transport_identity(
                std::path::Path::new(command),
                args,
                resolved_cwd.as_deref(),
                &env_names,
            )
        }
        McpServerSettings::StreamableHttp { url, .. } => {
            let header_names = server.headers.keys().cloned().collect::<Vec<_>>();
            ee_mcp::trust::http_transport_identity(url, &header_names)
        }
    }
}

/// Builds raw MCP settings from one resolved server for ee's own client host.
pub(crate) fn raw_server_settings(server: &ResolvedMcpServer) -> ee_mcp::RawMcpServerSettings {
    match &server.settings {
        McpServerSettings::Stdio { command, args, cwd, .. } => ee_mcp::RawMcpServerSettings {
            stdio: Some(ee_mcp::RawStdioSettings {
                command: command.clone(),
                args: args.clone(),
                env: server.env.clone(),
                cwd: cwd.clone(),
                stderr_cap: None,
            }),
            streamable_http: None,
            timeout_ms: None,
        },
        McpServerSettings::StreamableHttp { url, timeout_ms, .. } => ee_mcp::RawMcpServerSettings {
            stdio: None,
            streamable_http: Some(ee_mcp::RawStreamableHttpSettings {
                url: url.clone(),
                headers: server.headers.clone(),
            }),
            timeout_ms: Some(*timeout_ms),
        },
    }
}

/// Resolves one server's validated [`ee_mcp::McpServerConfig`], the same way
/// the agents pane builds its client host.
pub(crate) fn mcp_client_config(
    server: &ResolvedMcpServer,
) -> Result<ee_mcp::McpServerConfig, String> {
    let raw = BTreeMap::from([(server.id.clone(), raw_server_settings(server))]);
    let mut configs =
        ee_mcp::config::resolve_server_configs(raw).map_err(|error| error.to_string())?;
    configs.remove(&server.id).ok_or_else(|| format!("mcp server {:?} did not resolve", server.id))
}
