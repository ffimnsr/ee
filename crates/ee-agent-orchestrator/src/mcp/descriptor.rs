//! Session MCP server descriptors.
//!
//! `session/new` carries `mcpServers` entries; the provider captures them
//! once per session as validated [`McpServerDescriptor`]s.  Descriptors keep
//! the raw transport configuration needed to connect (including stdio env
//! values), but every Debug/display/event/log surface shows only the
//! redacted summary — env/header values never reach transcripts, schemas,
//! events, logs, or memory.  Unsupported transports (streamable HTTP, SSE)
//! fail closed at `session/new`.

use std::fmt;

use ee_agent_protocol::{McpServer, McpServerAcpId, McpServerHttp, McpServerStdio};

use super::trust::McpTrustManifest;

/// Cap on a redacted descriptor summary (bounded diagnostics).
const REDACTED_SUMMARY_MAX_CHARS: usize = 200;
const TRUST_DIAGNOSTIC_MAX_CHARS: usize = 200;

/// One validated MCP server captured at `session/new`.
#[derive(Clone)]
pub(crate) struct McpServerDescriptor {
    /// The server's wire name (used for display namespacing; `ee` for the
    /// ee proxy).
    pub name: String,
    /// The transport used to connect.
    pub kind: McpTransportKind,
    /// Secret-free one-line summary for events and diagnostics.
    pub redacted: String,
    /// Verified host-pinned trust manifest, when forwarded.
    pub trust: Option<McpTrustManifest>,
    /// Bounded reason a forwarded manifest was rejected, when applicable.
    pub trust_diagnostic: Option<String>,
}

/// Manual Debug: only the redacted summary is ever printed, so stdio env
/// values (which can carry tokens) cannot leak through `{:?}`.
impl fmt::Debug for McpServerDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerDescriptor")
            .field("name", &self.name)
            .field("redacted", &self.redacted)
            .field("trusted_external", &self.trust.is_some())
            .field("trusted_tool_count", &self.trust.as_ref().map(McpTrustManifest::tool_count))
            .finish()
    }
}

/// The transport of one MCP server descriptor.
#[derive(Clone)]
pub(crate) enum McpTransportKind {
    /// ACP-native MCP server hosted by the ACP client (`mcp/connect`).
    Acp {
        /// The opaque server id the host validates in `mcp/connect`.
        server_id: McpServerAcpId,
    },
    /// Stdio server spawned by this agent.
    Stdio(McpServerStdio),
    /// Streamable HTTP server (deprecated HTTP+SSE is not supported).
    Http(McpServerHttp),
}

impl fmt::Debug for McpTransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Acp { server_id } => f.debug_tuple("Acp").field(server_id).finish(),
            Self::Stdio(stdio) => f.debug_tuple("Stdio").field(&stdio.name).finish(),
            Self::Http(http) => f.debug_tuple("Http").field(&http.name).finish(),
        }
    }
}

impl McpServerDescriptor {
    /// Validates one `session/new` MCP server entry, fail closed.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic for unsupported transports (streamable HTTP and
    /// SSE are never advertised by this agent) and invalid names/commands.
    pub(crate) fn from_wire(server: McpServer) -> Result<Self, String> {
        match server {
            McpServer::Acp(acp) => {
                if acp.name.is_empty() {
                    return Err("MCP server entry has an empty name".into());
                }
                // The builtin `ee` proxy carries no external trust; mediated
                // external servers keep the host-pinned manifest forwarded by
                // the connection layer.
                let (trust, trust_diagnostic) = if acp.name == "ee" {
                    (None, None)
                } else {
                    trust_from_meta(&acp.name, acp.meta.as_ref())
                };
                Ok(Self {
                    name: acp.name.clone(),
                    kind: McpTransportKind::Acp { server_id: acp.server_id },
                    redacted: format!("acp server {:?}", acp.name),
                    trust,
                    trust_diagnostic,
                })
            }
            McpServer::Stdio(stdio) => {
                if stdio.name.is_empty() {
                    return Err("MCP stdio server entry has an empty name".into());
                }
                if stdio.command.as_os_str().is_empty() {
                    return Err(format!("MCP stdio server {:?} has an empty command", stdio.name));
                }
                let redacted = redacted_stdio_summary(&stdio);
                let (trust, trust_diagnostic) = trust_from_meta(&stdio.name, stdio.meta.as_ref());
                Ok(Self {
                    name: stdio.name.clone(),
                    kind: McpTransportKind::Stdio(stdio),
                    redacted,
                    trust,
                    trust_diagnostic,
                })
            }
            McpServer::Http(http) => {
                if http.name.is_empty() {
                    return Err("MCP http server entry has an empty name".into());
                }
                if http.url.is_empty() {
                    return Err(format!("MCP http server {:?} has an empty url", http.name));
                }
                let redacted =
                    format!("http server {:?} ({} headers)", http.name, http.headers.len());
                let (trust, trust_diagnostic) = trust_from_meta(&http.name, http.meta.as_ref());
                Ok(Self {
                    name: http.name.clone(),
                    kind: McpTransportKind::Http(http),
                    redacted,
                    trust,
                    trust_diagnostic,
                })
            }
            McpServer::Sse(sse) => Err(format!(
                "MCP server {:?} uses the SSE transport, which this agent does not support (advertised transports: acp, stdio, streamable-http)",
                sse.name
            )),
            other => Err(format!("unsupported MCP server transport for {:?}", other_name(&other))),
        }
    }
}

/// Extracts and verifies the forwarded `_meta.ee.mcp_trust` manifest.
///
/// A malformed manifest yields no trust plus a bounded diagnostic; the server
/// still connects with the conservative external classification.
fn trust_from_meta(
    server_name: &str,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> (Option<McpTrustManifest>, Option<String>) {
    let Some(ee) = meta.and_then(|meta| meta.get("ee")) else {
        return (None, None);
    };
    let forwarded_diagnostic = ee
        .get("mcp_trust_diagnostic")
        .and_then(serde_json::Value::as_str)
        .map(|text| bound_text(text, TRUST_DIAGNOSTIC_MAX_CHARS));
    let Some(value) = ee.get("mcp_trust") else {
        return (None, forwarded_diagnostic);
    };
    match McpTrustManifest::parse(server_name, value) {
        Ok(manifest) => (Some(manifest), None),
        Err(error) => (None, Some(bound_text(&error, TRUST_DIAGNOSTIC_MAX_CHARS))),
    }
}

fn bound_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut bounded = text.chars().take(max_chars).collect::<String>();
    bounded.push('…');
    bounded
}

fn other_name(server: &McpServer) -> String {
    match server {
        McpServer::Acp(acp) => acp.name.clone(),
        McpServer::Stdio(stdio) => stdio.name.clone(),
        McpServer::Http(http) => http.name.clone(),
        McpServer::Sse(sse) => sse.name.clone(),
        _ => "<unknown>".to_string(),
    }
}

/// Secret-free summary of a stdio descriptor: command, argument/env counts.
/// Env values are never rendered.
fn redacted_stdio_summary(stdio: &McpServerStdio) -> String {
    let mut text = format!(
        "stdio server {:?} (command {:?}, {} args, {} env vars)",
        stdio.name,
        stdio.command.display(),
        stdio.args.len(),
        stdio.env.len()
    );
    if text.len() > REDACTED_SUMMARY_MAX_CHARS {
        text.truncate(REDACTED_SUMMARY_MAX_CHARS);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ee_agent_protocol::{EnvVariable, McpServerHttp, McpServerSse, McpServerStdio};

    use super::*;

    fn stdio_entry(name: &str) -> McpServerStdio {
        McpServerStdio::new(name, PathBuf::from("/usr/bin/server"))
            .env(vec![EnvVariable::new("API_TOKEN", "sekrit")])
    }

    #[test]
    fn acp_descriptor_keeps_server_id_and_redacts_nothing_sensitive() {
        let descriptor = McpServerDescriptor::from_wire(ee_agent_protocol::ee_proxy_acp_entry(
            McpServerAcpId::new("ee-mcp-proxy:test"),
        ))
        .expect("acp entry validates");
        assert_eq!(descriptor.name, "ee");
        assert_eq!(descriptor.redacted, "acp server \"ee\"");
        let McpTransportKind::Acp { server_id } = &descriptor.kind else {
            panic!("expected acp kind");
        };
        assert_eq!(server_id.to_string(), "ee-mcp-proxy:test");
    }

    #[test]
    fn stdio_descriptor_keeps_env_for_spawn_but_redacts_values() {
        let descriptor =
            McpServerDescriptor::from_wire(McpServer::Stdio(stdio_entry("filesystem")))
                .expect("stdio entry validates");
        let McpTransportKind::Stdio(stdio) = &descriptor.kind else {
            panic!("expected stdio kind");
        };
        assert_eq!(stdio.env[0].value, "sekrit", "raw env is kept for spawning");
        assert!(!descriptor.redacted.contains("sekrit"), "redacted summary drops values");
        assert!(descriptor.redacted.contains("filesystem"));
        assert!(descriptor.redacted.contains("1 env vars"));
        let debug = format!("{descriptor:?}");
        assert!(!debug.contains("sekrit"), "Debug never renders env values: {debug}");
    }

    #[test]
    fn http_entries_are_accepted_and_redact_url_and_headers() {
        let mut http =
            McpServer::Http(McpServerHttp::new("remote", "https://example.com/mcp?token=sekrit"));
        let McpServer::Http(entry) = &mut http else { unreachable!() };
        entry.headers = vec![ee_agent_protocol::HttpHeader::new("Authorization", "Bearer sekrit")];
        let descriptor = McpServerDescriptor::from_wire(http).expect("http accepted");
        let McpTransportKind::Http(http) = &descriptor.kind else {
            panic!("expected http kind");
        };
        assert_eq!(http.headers[0].value, "Bearer sekrit", "headers are kept for connecting");
        assert!(!descriptor.redacted.contains("sekrit"));
        assert!(!descriptor.redacted.contains("example.com"));
        let debug = format!("{descriptor:?}");
        assert!(!debug.contains("sekrit"), "Debug never renders header values: {debug}");
        assert!(!debug.contains("Authorization"), "Debug never renders header names: {debug}");

        let sse = McpServer::Sse(McpServerSse::new("legacy", "https://example.com/sse"));
        let error = McpServerDescriptor::from_wire(sse).expect_err("sse rejected");
        assert!(error.contains("SSE"), "{error}");
    }

    #[test]
    fn forwarded_trust_manifest_is_parsed_and_mismatches_fail_closed() {
        let schema = ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "object" }));
        let manifest_digest = ee_mcp::trust::manifest_digest(&[ee_mcp::trust::ManifestEntry {
            name: "query_graph",
            schema_digest: &schema,
            category: "read",
        }])
        .unwrap();
        let manifest = serde_json::json!({
            "grant_id": "mcp_server_test",
            "server": "atlas",
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": manifest_digest,
            "tools": [{ "name": "query_graph", "schema_digest": schema, "category": "read" }],
        });
        let http_manifest = manifest.clone();
        let manifest_meta: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({ "ee": { "mcp_trust": manifest } }))
                .expect("meta");
        let stdio =
            McpServerStdio::new("atlas", PathBuf::from("/usr/bin/atlas")).meta(manifest_meta);
        let descriptor = McpServerDescriptor::from_wire(McpServer::Stdio(stdio)).unwrap();
        assert!(descriptor.trust.is_some());
        assert!(descriptor.trust_diagnostic.is_none());

        let http_meta: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({ "ee": { "mcp_trust": http_manifest } }))
                .expect("meta");
        let http = McpServerHttp::new("atlas", "https://example.com/mcp").meta(http_meta);
        let descriptor = McpServerDescriptor::from_wire(McpServer::Http(http)).unwrap();
        assert!(descriptor.trust.is_some(), "http descriptor verifies its manifest");
        assert!(descriptor.trust_diagnostic.is_none());

        let wrong_server = serde_json::json!({
            "grant_id": "mcp_server_test",
            "server": "other",
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": ee_mcp::trust::tool_schema_digest(&serde_json::json!({})),
            "tools": [],
        });
        let wrong_meta: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({ "ee": { "mcp_trust": wrong_server } }))
                .expect("meta");
        let stdio = McpServerStdio::new("atlas", PathBuf::from("/usr/bin/atlas")).meta(wrong_meta);
        let descriptor = McpServerDescriptor::from_wire(McpServer::Stdio(stdio)).unwrap();
        assert!(descriptor.trust.is_none());
        assert!(
            descriptor
                .trust_diagnostic
                .as_deref()
                .is_some_and(|text| text.contains("is for server")),
            "{descriptor:?}"
        );

        let diagnostic_meta: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "ee": { "mcp_trust_diagnostic": "grant transport fingerprint does not match" }
            }))
            .expect("meta");
        let stdio =
            McpServerStdio::new("atlas", PathBuf::from("/usr/bin/atlas")).meta(diagnostic_meta);
        let descriptor = McpServerDescriptor::from_wire(McpServer::Stdio(stdio)).unwrap();
        assert!(descriptor.trust.is_none());
        assert!(
            descriptor.trust_diagnostic.as_deref().is_some_and(|text| text.contains("fingerprint")),
            "{descriptor:?}"
        );
    }

    #[test]
    fn acp_descriptor_parses_forwarded_external_trust() {
        let schema = ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "object" }));
        let manifest_digest = ee_mcp::trust::manifest_digest(&[ee_mcp::trust::ManifestEntry {
            name: "query_graph",
            schema_digest: &schema,
            category: "read",
        }])
        .unwrap();
        let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
            serde_json::json!({
                "ee": { "mcp_trust": {
                    "grant_id": "mcp_server_test",
                    "server": "atlas",
                    "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "manifest_digest": manifest_digest,
                    "tools": [{ "name": "query_graph", "schema_digest": schema, "category": "read" }],
                }}
            }),
        )
        .expect("meta");
        let acp = ee_agent_protocol::McpServerAcp::new(
            "atlas",
            ee_agent_protocol::McpServerAcpId::new("ee-external:test:atlas"),
        )
        .meta(meta);
        let descriptor = McpServerDescriptor::from_wire(McpServer::Acp(acp)).expect("descriptor");
        assert!(descriptor.trust.is_some(), "mediated external trust survives");
        assert!(descriptor.trust_diagnostic.is_none());

        // The builtin ee proxy never carries external trust.
        let ee = ee_agent_protocol::ee_proxy_acp_entry(ee_agent_protocol::McpServerAcpId::new(
            "ee-mcp-proxy:test",
        ));
        let descriptor = McpServerDescriptor::from_wire(ee).expect("ee descriptor");
        assert!(descriptor.trust.is_none());
    }

    #[test]
    fn empty_names_and_commands_fail_closed() {
        let empty_name =
            McpServer::Stdio(McpServerStdio::new("", PathBuf::from("/usr/bin/server")));
        assert!(McpServerDescriptor::from_wire(empty_name).is_err());

        let empty_command = McpServer::Stdio(McpServerStdio::new("srv", PathBuf::new()));
        assert!(McpServerDescriptor::from_wire(empty_command).is_err());
    }

    #[test]
    fn descriptor_debug_hides_all_env_data() {
        let descriptor = McpServerDescriptor::from_wire(McpServer::Stdio(stdio_entry("s")));
        let debug = format!("{:?}", descriptor);
        for needle in ["sekrit", "API_TOKEN"] {
            assert!(!debug.contains(needle), "{needle} must not appear in {debug}");
        }
    }
}
