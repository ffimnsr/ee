//! Forward host-local external MCP grants to ee-spawned agents.
//!
//! `session/new` carries a bounded, secret-free `_meta.ee.mcp_trust` manifest
//! only when the workspace is trusted, the resolved server has a matching
//! external grant, and the grant's canonical transport fingerprint matches the
//! current resolved config. Grants never expand to newly advertised tools:
//! the orchestrator verifies each live tool name, schema digest, and category
//! against these pins before treating it as trusted.
//!
//! When a grant exists but cannot be forwarded (fingerprint change, cap, or
//! malformed pins), a bounded `_meta.ee.mcp_trust_diagnostic` explains why
//! without carrying env/header values, URLs, or secrets.

use serde_json::{Map, Value};

use crate::mcp_resolver::{ResolvedMcpServer, external_transport_identity};
use crate::policy::{McpGrantOrigin, McpServerGrant, McpServerTrust};

/// What one resolved server forwards for external trust.
#[derive(Debug, Default)]
pub(super) struct ExternalTrustForward {
    pub manifest: Option<Value>,
    pub diagnostic: Option<String>,
}

/// Builds the forwarded trust metadata for one resolved external server.
///
/// A missing grant or the builtin `ee` server forwards nothing. A grant for
/// this server whose fingerprint no longer matches (config repoint) or whose
/// manifest cannot be rendered fails closed with a bounded diagnostic.
pub(super) fn external_trust(
    server: &ResolvedMcpServer,
    trust: &McpServerTrust,
) -> ExternalTrustForward {
    if server.id == "ee" {
        return ExternalTrustForward::default();
    }
    let Some(grant) = trust.grants().iter().find(|grant| {
        grant.origin == McpGrantOrigin::External
            && grant.server == server.id
            && grant.transport_identity == external_transport_identity(server)
    }) else {
        // A grant for this server with a different fingerprint (config
        // repoint) is reported; no grant at all is a normal untrusted server.
        if trust
            .grants()
            .iter()
            .any(|grant| grant.origin == McpGrantOrigin::External && grant.server == server.id)
        {
            return ExternalTrustForward {
                manifest: None,
                diagnostic: Some(String::from(
                    "grant transport fingerprint does not match the resolved server config; trust not attached",
                )),
            };
        }
        return ExternalTrustForward::default();
    };
    match manifest_value(grant) {
        Ok(manifest) => ExternalTrustForward { manifest: Some(manifest), diagnostic: None },
        Err(reason) => ExternalTrustForward { manifest: None, diagnostic: Some(reason) },
    }
}

fn manifest_value(grant: &McpServerGrant) -> Result<Value, String> {
    if grant.tools.len() > ee_mcp::trust::MAX_MANIFEST_TOOLS {
        return Err(format!(
            "pinned tool list exceeds the {}-tool cap; trust not attached",
            ee_mcp::trust::MAX_MANIFEST_TOOLS
        ));
    }
    let mut tools = Vec::with_capacity(grant.tools.len());
    let mut entries = Vec::with_capacity(grant.tools.len());
    for pin in &grant.tools {
        let Some(schema_digest) = pin.schema_digest.as_deref() else {
            return Err(String::from("pinned tool is missing a schema digest; trust not attached"));
        };
        if !ee_mcp::trust::valid_tool_schema_digest(schema_digest) {
            return Err(String::from(
                "pinned tool has a malformed schema digest; trust not attached",
            ));
        }
        entries.push(ee_mcp::trust::ManifestEntry {
            name: pin.tool.as_str(),
            schema_digest,
            category: pin.category.as_str(),
        });
        let mut tool = Map::new();
        tool.insert(String::from("name"), Value::String(pin.tool.clone()));
        tool.insert(String::from("schema_digest"), Value::String(schema_digest.to_string()));
        tool.insert(String::from("category"), Value::String(pin.category.as_str().to_string()));
        tools.push(Value::Object(tool));
    }
    let computed = ee_mcp::trust::manifest_digest(&entries)
        .map_err(|error| format!("pinned manifest is invalid: {error}; trust not attached"))?;
    if grant.manifest_digest.as_deref() != Some(computed.as_str()) {
        return Err(String::from(
            "pinned manifest digest does not match its pins; trust not attached",
        ));
    }
    let mut manifest = Map::new();
    manifest.insert(String::from("grant_id"), Value::String(grant.id.clone()));
    manifest.insert(String::from("server"), Value::String(grant.server.clone()));
    manifest.insert(
        String::from("transport_identity"),
        Value::String(grant.transport_identity.clone()),
    );
    manifest
        .insert(String::from("trust_mode"), Value::String(grant.trust_mode.as_str().to_string()));
    manifest.insert(String::from("manifest_digest"), Value::String(computed));
    manifest.insert(String::from("tools"), Value::Array(tools));
    let manifest = Value::Object(manifest);
    let encoded = serde_json::to_vec(&manifest)
        .map_err(|error| format!("manifest is not serializable: {error}; trust not attached"))?;
    if encoded.len() > ee_mcp::trust::MAX_MANIFEST_BYTES {
        return Err(format!(
            "pinned manifest exceeds the {}-byte cap; trust not attached",
            ee_mcp::trust::MAX_MANIFEST_BYTES
        ));
    }
    Ok(manifest)
}
