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

use crate::config::{ConfigLayerKind, ConfigSecretValue, McpServerSettings};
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
    let mut env = BTreeMap::new();
    let mut headers = BTreeMap::new();
    let mut secrets = Vec::new();
    match settings {
        McpServerSettings::Stdio { env: configured, .. } => {
            for (key, value) in configured {
                if crate::secrets::is_secret_reference_text(&value.raw) {
                    let Some(store) = store else {
                        return Err(String::from("secrets store unavailable"));
                    };
                    let resolved =
                        crate::secrets::resolve::resolve_exact_value(store, value, workspace_refs)
                            .map_err(|error| error.to_string())?;
                    secrets.extend(resolved.secret);
                    env.insert(key.clone(), resolved.resolved);
                } else {
                    if value.raw.contains(crate::secrets::SECRET_REFERENCE_PREFIX) {
                        return Err(format!(
                            "mcp server {id:?} env {key:?} embeds a secret reference; \
                             stdio env accepts exact references only"
                        ));
                    }
                    let expanded = expand_env_templates_tracked(value, workspace_refs)?;
                    secrets.extend(expanded.secret_values);
                    env.insert(key.clone(), expanded.value);
                }
            }
        }
        McpServerSettings::StreamableHttp { headers: configured, .. } => {
            for (key, value) in configured {
                if crate::secrets::resolve::header_value_has_reference(value) {
                    if value.raw.contains("${") {
                        return Err(format!(
                            "mcp server {id:?} header {key:?} mixes a `secret://` reference with \
                             an `${{VAR}}` template; use one form"
                        ));
                    }
                    let Some(store) = store else {
                        return Err(String::from("secrets store unavailable"));
                    };
                    match crate::secrets::resolve::resolve_embedded_reference(
                        store,
                        value,
                        workspace_refs,
                    ) {
                        Ok(resolved) => {
                            headers.insert(key.clone(), resolved.resolved);
                            secrets.extend(resolved.secret);
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                } else {
                    let expanded = expand_env_templates_tracked(value, workspace_refs)?;
                    secrets.extend(expanded.secret_values);
                    headers.insert(key.clone(), expanded.value);
                }
            }
        }
    }
    Ok(ResolvedMcpServer { id: id.to_owned(), settings: settings.clone(), env, headers, secrets })
}

/// One expanded template plus any referenced secret-like variable values that
/// must feed stderr/diagnostic redaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpandedEnvTemplate {
    pub(crate) value: String,
    pub(crate) secret_values: Vec<String>,
}

/// Expands `${ENV_VAR}` references in one MCP env/header value and returns
/// the secret-like values it read. Workspace (`Ancestor`) values require a
/// trusted workspace before the process environment is read; a missing
/// variable fails that server closed. Values are never logged.
///
/// A reference such as `Authorization: Bearer ${API_TOKEN}` is a secret even
/// when the target key is not secret-like, so callers add every returned value
/// to their redaction set.
pub(crate) fn expand_env_templates_tracked(
    value: &ConfigSecretValue,
    workspace_refs: WorkspaceRefPolicy,
) -> Result<ExpandedEnvTemplate, String> {
    expand_env_templates_with(value, workspace_refs, |name| {
        std::env::var(name).map_err(|_| {
            format!("environment variable `{name}` is referenced by config but not set")
        })
    })
}

/// Testable template expansion core: `lookup` resolves one variable name.
fn expand_env_templates_with(
    value: &ConfigSecretValue,
    workspace_refs: WorkspaceRefPolicy,
    lookup: impl Fn(&str) -> Result<String, String>,
) -> Result<ExpandedEnvTemplate, String> {
    if !value.raw.contains("${") {
        return Ok(ExpandedEnvTemplate { value: value.raw.clone(), secret_values: Vec::new() });
    }
    if value.layer == ConfigLayerKind::Ancestor && workspace_refs == WorkspaceRefPolicy::Deny {
        return Err(String::from(
            "workspace is not trusted; workspace `${VAR}` templates are blocked \
             (trust this workspace with `ee trust workspace grant`)",
        ));
    }
    let mut resolved = String::with_capacity(value.raw.len());
    let mut secret_values = Vec::new();
    let mut rest = value.raw.as_str();
    while let Some(start) = rest.find("${") {
        resolved.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err(String::from("unterminated `${...}` environment template"));
        };
        let name = &after[..end];
        crate::config::validate_env_template(&rest[start..start + 2 + end + 1])?;
        let looked_up = lookup(name)?;
        if ee_agent_host::redact::is_secret_key(name) {
            secret_values.push(looked_up.clone());
        }
        resolved.push_str(&looked_up);
        rest = &after[end + 1..];
    }
    resolved.push_str(rest);
    Ok(ExpandedEnvTemplate { value: resolved, secret_values })
}

/// Canonical external transport fingerprint for one configured server.
///
/// Uses only command/args/cwd and env/header *names*, so trust listing never
/// resolves secret references or reads credential values.
pub(crate) fn external_transport_identity_for_settings(settings: &McpServerSettings) -> String {
    match settings {
        McpServerSettings::Stdio { command, args, cwd, env } => {
            let resolved_cwd = cwd
                .as_ref()
                .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()));
            let env_names = env.keys().cloned().collect::<Vec<_>>();
            ee_mcp::trust::stdio_transport_identity(
                std::path::Path::new(command),
                args,
                resolved_cwd.as_deref(),
                &env_names,
            )
        }
        McpServerSettings::StreamableHttp { url, headers, .. } => {
            let header_names = headers.keys().cloned().collect::<Vec<_>>();
            ee_mcp::trust::http_transport_identity(url, &header_names)
        }
    }
}

/// Canonical external transport fingerprint for one resolved server.
///
/// Stdio hashes command, argv, resolved cwd, and sorted env *names*; HTTP
/// hashes the full URL plus sorted header *names*. Values never enter the
/// identity.
pub(crate) fn external_transport_identity(server: &ResolvedMcpServer) -> String {
    external_transport_identity_for_settings(&server.settings)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigLayerKind;

    fn value(layer: ConfigLayerKind, raw: &str) -> ConfigSecretValue {
        ConfigSecretValue::new(layer, raw)
    }

    #[test]
    fn env_templates_expand_every_reference() {
        let expanded = expand_env_templates_with(
            &value(ConfigLayerKind::UserXdg, "https://${HOST}/${PATH}"),
            WorkspaceRefPolicy::Deny,
            |name| match name {
                "HOST" => Ok(String::from("example.test")),
                "PATH" => Ok(String::from("mcp")),
                other => panic!("unexpected lookup {other}"),
            },
        )
        .expect("expand");
        assert_eq!(expanded.value, "https://example.test/mcp");
        assert!(expanded.secret_values.is_empty());
    }

    #[test]
    fn secret_like_template_references_are_tracked_for_redaction() {
        let expanded = expand_env_templates_with(
            &value(ConfigLayerKind::UserXdg, "Bearer ${API_TOKEN}"),
            WorkspaceRefPolicy::Deny,
            |name| match name {
                "API_TOKEN" => Ok(String::from("tok-1234")),
                other => panic!("unexpected lookup {other}"),
            },
        )
        .expect("expand");
        assert_eq!(expanded.value, "Bearer tok-1234");
        assert_eq!(expanded.secret_values, vec![String::from("tok-1234")]);
    }

    #[test]
    fn workspace_env_templates_are_denied_before_lookup() {
        let error = expand_env_templates_with(
            &value(ConfigLayerKind::Ancestor, "${TOKEN}"),
            WorkspaceRefPolicy::Deny,
            |_| panic!("denied workspace template must not read the environment"),
        )
        .expect_err("workspace template denied");
        assert!(error.contains("workspace is not trusted"), "{error}");
    }

    #[test]
    fn missing_env_template_variable_fails_closed_with_its_name() {
        let error = expand_env_templates_with(
            &value(ConfigLayerKind::UserXdg, "${MISSING_TOKEN}"),
            WorkspaceRefPolicy::Resolve,
            |_| {
                Err(String::from(
                    "environment variable `MISSING_TOKEN` is referenced by config but not set",
                ))
            },
        )
        .expect_err("missing variable rejected");
        assert!(error.contains("MISSING_TOKEN"), "{error}");
    }

    #[test]
    fn invalid_template_grammar_fails_closed() {
        let error = expand_env_templates_with(
            &value(ConfigLayerKind::UserXdg, "${BAD-NAME}"),
            WorkspaceRefPolicy::Resolve,
            |_| Ok(String::from("unused")),
        )
        .expect_err("invalid name rejected");
        assert!(error.contains("invalid environment template"), "{error}");
    }
}
