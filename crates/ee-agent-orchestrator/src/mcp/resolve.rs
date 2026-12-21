//! MCP tool resolution, classification, and provider-facing definitions.
//!
//! Discovery resolves every wire tool exactly once: sanitize the
//! provider-compatible display name, validate and convert the input schema,
//! classify side effects from the *original* MCP name (never the sanitized
//! display name), and keep the reversible display → original dispatch map.
//! Unclassified external tools keep the conservative default class so policy
//! denies them unless a grant pins them.

use std::sync::Arc;

use ee_agent_acp_server::ClientBridge;
use rmcp::model::Tool;
use serde_json::Value;
use tokio::sync::watch;

use crate::destructive_policy::SideEffectSubclass;
use crate::policy::{PolicyContext, PolicyEngine};
use crate::tools::{SideEffectClass, ToolDefinition, ToolErrorKind, ToolResult};

use super::manager::McpSessionManager;
use super::names::{EE_SERVER_NAME, has_disallowed_character, resolve_tool_name};
use super::policy::{
    McpToolPolicy, classify_tool, conservative_default, is_cacheable_read_tool, is_ee_proxy_tool,
};
use super::schema::convert_input_schema;
use super::trust::{McpTrustCategory, McpTrustManifest};

/// One discovered MCP tool, still unallocated to a display name.
#[derive(Debug)]
pub(super) struct ResolvedMcpTool {
    pub(super) display_name: String,
    pub(super) original_name: String,
    pub(super) server_id: String,
    pub(super) description: String,
    pub(super) input_schema: Value,
    pub(super) schema_digest: String,
    pub(super) class: SideEffectClass,
    pub(super) subclass: Option<SideEffectSubclass>,
    pub(super) host_approval: bool,
    pub(super) trusted_external: bool,
}

/// One MCP tool registered with the orchestrator.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct McpToolInfo {
    /// Provider-compatible name advertised to the model.
    pub display_name: String,
    /// The original MCP tool name used on the wire.
    pub original_name: String,
    /// The server's wire name.
    pub server_id: String,
    /// Human-readable description.
    pub description: String,
    /// The tool's argument JSON schema.
    pub input_schema: Value,
    /// Side-effect class driving policy decisions.
    pub class: SideEffectClass,
    /// Destructive side-effect subclass, when classified.
    pub subclass: Option<SideEffectSubclass>,
    /// Whether trusted editor host approval controls this tool's mutation.
    pub host_approval: bool,
    /// Whether this external tool matched a host-pinned trust manifest.
    pub trusted_external: bool,
}

impl McpToolInfo {
    pub(super) fn to_definition(&self) -> ToolDefinition {
        let mut definition =
            ToolDefinition::new(self.display_name.clone(), self.description.clone())
                .input_schema(self.input_schema.clone())
                .side_effect_class(self.class);
        if let Some(subclass) = self.subclass {
            definition = definition.side_effect_subclass(subclass);
        }
        if self.host_approval {
            definition = definition.host_approval();
        }
        if self.trusted_external {
            definition = definition.trusted_external();
        }
        if is_cacheable_read_tool(&self.server_id, &self.original_name) {
            definition = definition.cacheable_read();
        }
        definition
    }
}

impl ResolvedMcpTool {
    pub(super) fn into_info(self) -> McpToolInfo {
        McpToolInfo {
            display_name: self.display_name,
            original_name: self.original_name,
            server_id: self.server_id,
            description: self.description,
            input_schema: self.input_schema,
            class: self.class,
            subclass: self.subclass,
            host_approval: self.host_approval,
            trusted_external: self.trusted_external,
        }
    }
}

/// Converts one rmcp `Tool` into a resolved, classified tool entry.
///
/// Fails closed (with a diagnostic) when the name sanitizes to empty or the
/// input schema is invalid; unclassified tools get the conservative default
/// class (see [`super::policy::conservative_default`]).
pub(super) fn resolve_mcp_tool(
    server_name: &str,
    tool: &Tool,
    policy: &McpToolPolicy,
    trust: Option<&McpTrustManifest>,
) -> Result<ResolvedMcpTool, String> {
    let resolved = resolve_tool_name(server_name, &tool.name).ok_or_else(|| {
        format!("MCP tool name {:?} sanitizes to an empty provider-compatible name", tool.name)
    })?;
    if has_disallowed_character(&resolved.display_name) {
        return Err(format!(
            "MCP tool name {:?} is not provider-compatible",
            resolved.display_name
        ));
    }
    let advertised_schema = Value::Object((*tool.input_schema).clone());
    let input_schema = convert_input_schema(&advertised_schema)?;
    let schema_digest = ee_mcp::trust::tool_schema_digest(&advertised_schema);
    let pin = trust.and_then(|manifest| manifest.pin(&tool.name, &schema_digest));
    let (spec, trusted_external) = match pin {
        Some(pin) => (trusted_classification(pin.category), true),
        None if trust.is_some_and(McpTrustManifest::is_unrestricted) => {
            // An explicit per-tool override pin inside an unrestricted grant
            // still requires its exact schema digest. A drifted override must
            // fail closed instead of falling back to server-supplied
            // annotations (for example `readOnlyHint: true`).
            let manifest = trust.expect("unrestricted trust checked above");
            if manifest.tool_pin(&tool.name).is_some() {
                (conservative_default(), false)
            } else {
                // Unrestricted external trust admits live tools, but
                // classification still comes from advertised annotations and
                // unknown/ambiguous hints stay conservative Write-only.
                let annotations = tool.annotations.as_ref();
                let class = ee_mcp::trust::classify_tool_annotations(
                    annotations.and_then(|hints| hints.read_only_hint),
                    annotations.and_then(|hints| hints.destructive_hint),
                    annotations.and_then(|hints| hints.idempotent_hint),
                );
                (annotated_classification(class), true)
            }
        }
        None => (classify_tool(server_name, &tool.name, policy), false),
    };
    Ok(ResolvedMcpTool {
        display_name: resolved.display_name,
        original_name: resolved.original_name,
        server_id: resolved.server_id,
        description: tool.description.as_deref().unwrap_or_default().to_string(),
        input_schema,
        schema_digest,
        class: spec.class,
        subclass: spec.subclass,
        host_approval: server_name == EE_SERVER_NAME && is_ee_proxy_tool(&tool.name),
        trusted_external,
    })
}

/// Maps one annotation-derived trust class to the policy classification.
fn annotated_classification(
    class: ee_mcp::trust::ToolTrustClass,
) -> super::policy::McpToolClassSpec {
    use crate::destructive_policy::SideEffectSubclass;
    use crate::tools::SideEffectClass;
    use ee_mcp::trust::ToolTrustClass;

    let (class, subclass) = match class {
        ToolTrustClass::Read => (SideEffectClass::Read, None),
        ToolTrustClass::WriteCreate => (SideEffectClass::Write, None),
        ToolTrustClass::WriteModify => {
            (SideEffectClass::Write, Some(SideEffectSubclass::Overwrite))
        }
        ToolTrustClass::Delete => (SideEffectClass::Write, Some(SideEffectSubclass::Delete)),
        ToolTrustClass::Any => (SideEffectClass::Write, Some(SideEffectSubclass::Overwrite)),
    };
    super::policy::McpToolClassSpec { class, subclass }
}

/// Maps one verified external pin category to the policy classification.
fn trusted_classification(category: McpTrustCategory) -> super::policy::McpToolClassSpec {
    use crate::destructive_policy::SideEffectSubclass;
    use crate::tools::SideEffectClass;

    let (class, subclass) = match category {
        McpTrustCategory::Read => (SideEffectClass::Read, None),
        McpTrustCategory::WriteCreate => (SideEffectClass::Write, None),
        McpTrustCategory::WriteModify => {
            (SideEffectClass::Write, Some(SideEffectSubclass::Overwrite))
        }
        McpTrustCategory::Delete => (SideEffectClass::Write, Some(SideEffectSubclass::Delete)),
        McpTrustCategory::Execute => (SideEffectClass::Execute, None),
        McpTrustCategory::Any => (SideEffectClass::Write, Some(SideEffectSubclass::Overwrite)),
    };
    super::policy::McpToolClassSpec { class, subclass }
}

/// Renders a `CallToolResult`'s content blocks as text (bounded join).
fn content_text(content: &[rmcp::model::ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in content {
        if let rmcp::model::ContentBlock::Text(text) = block {
            parts.push(text.text.clone());
        }
    }
    parts.join("\n")
}

/// Normalizes an MCP `CallToolResult` into an orchestrator [`ToolResult`]:
/// `isError` results become failed results, never panics.
pub(super) fn normalize_call_tool_result(
    name: &str,
    result: rmcp::model::CallToolResult,
) -> ToolResult {
    let text = content_text(&result.content);
    if result.is_error == Some(true) {
        let text = if text.is_empty() {
            format!("MCP tool {name:?} returned an error")
        } else {
            format!("MCP tool {name:?} error: {text}")
        };
        return ToolResult::failure(ToolErrorKind::Backend, text);
    }
    match result.structured_content {
        Some(structured) if !text.is_empty() => ToolResult::success_structured(text, structured),
        Some(structured) => ToolResult::success_structured(structured.to_string(), structured),
        None if !text.is_empty() => ToolResult::success(text),
        None => ToolResult::success(format!("MCP tool {name:?} completed")),
    }
}

/// Whether the active policy would deny every listed MCP tool (used for the
/// "policy filtered all tools" diagnostic).
#[must_use]
pub(crate) fn policy_filters_all(policy: &PolicyEngine, definitions: &[ToolDefinition]) -> bool {
    !definitions.is_empty()
        && definitions
            .iter()
            .all(|definition| !policy.check(definition, PolicyContext::default()).allow)
}

/// A [`ServerTool`](crate::tools::ServerTool) executing one MCP tool through
/// the session manager.
///
/// The manager outlives the tool: it is owned by the session and stays alive
/// across turns, so a call racing session shutdown resolves as a failed
/// result instead of touching a dropped connection.
pub(crate) struct McpBackedTool {
    definition: ToolDefinition,
    manager: Arc<McpSessionManager>,
}

impl McpBackedTool {
    /// Creates a tool bound to the display name and its session manager.
    #[must_use]
    pub(crate) fn new(definition: ToolDefinition, manager: Arc<McpSessionManager>) -> Self {
        Self { definition, manager }
    }
}

impl crate::tools::ServerTool for McpBackedTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        _client: ClientBridge,
        _cancel: watch::Receiver<bool>,
        _context: crate::tools::ToolCallContext,
    ) -> crate::tools::ToolFuture<crate::tools::ToolResult> {
        let manager = self.manager.clone();
        let name = self.definition.name.clone();
        Box::pin(async move { manager.call_tool(&name, arguments).await })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn schema() -> Value {
        json!({ "type": "object", "properties": { "query": { "type": "string" } } })
    }

    fn tool(name: &str, schema: Value, read_only_hint: Option<bool>) -> Tool {
        let mut value = json!({
            "name": name,
            "description": format!("{name} tool"),
            "inputSchema": schema,
        });
        if let Some(hint) = read_only_hint {
            value["annotations"] = json!({ "readOnlyHint": hint });
        }
        serde_json::from_value(value).expect("tool deserializes")
    }

    fn manifest(category: McpTrustCategory, schema: &Value) -> McpTrustManifest {
        let digest = ee_mcp::trust::tool_schema_digest(schema);
        let entries = [ee_mcp::trust::ManifestEntry {
            name: "query_graph",
            schema_digest: &digest,
            category: category.as_str(),
        }];
        let manifest_digest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        McpTrustManifest::parse(
            "atlas",
            &json!({
                "grant_id": "mcp_server_test",
                "server": "atlas",
                "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "manifest_digest": manifest_digest,
                "tools": [{ "name": "query_graph", "schema_digest": digest, "category": category.as_str() }],
            }),
        )
        .unwrap()
    }

    #[test]
    fn only_allowlisted_ee_reads_are_cacheable_definitions() {
        let policy = McpToolPolicy::default();
        for name in [
            "ee_read_text_file",
            "ee_read_buffer",
            "ee_list_directory",
            "ee_list_directory_all",
            "ee_search_files",
            "ee_search_files_all",
            "ee_search_text",
            "ee_search_text_regex",
            "ee_search_text_in_files",
        ] {
            let definition =
                resolve_mcp_tool("ee", &tool(name, schema(), Some(true)), &policy, None)
                    .unwrap()
                    .into_info()
                    .to_definition();
            assert_eq!(definition.side_effect_class, SideEffectClass::Read, "{name}");
            assert!(definition.is_cacheable_read(), "{name} must be cacheable");
        }
        for name in [
            "ee_terminal_output",
            "ee_get_diagnostics",
            "ee_diagnostics",
            "ee_git_status",
            "ee_recall_workspace_facts",
            "ee_read_workspace_fact",
            "ee_list_workspace_facts",
            "ee_web_search",
            "ee_fetch_url",
            "ee_browser_run_content",
            "ee_read_buffer_lines",
            "ee_workspace_roots",
        ] {
            let definition =
                resolve_mcp_tool("ee", &tool(name, schema(), Some(true)), &policy, None)
                    .unwrap()
                    .into_info()
                    .to_definition();
            assert!(!definition.is_cacheable_read(), "{name} must never be cacheable");
        }

        let external = resolve_mcp_tool(
            "filesystem",
            &tool("ee_read_text_file", schema(), Some(true)),
            &policy,
            None,
        )
        .unwrap()
        .into_info()
        .to_definition();
        assert!(!external.is_cacheable_read(), "external servers never enter the ee allowlist");

        let unrestricted = unrestricted_manifest();
        let trusted = resolve_mcp_tool(
            "atlas",
            &tool("query_graph", schema(), Some(true)),
            &policy,
            Some(&unrestricted),
        )
        .unwrap()
        .into_info()
        .to_definition();
        assert!(!trusted.is_cacheable_read(), "trusted external reads stay volatile");
    }

    #[test]
    fn trusted_categories_map_to_policy_classes() {
        let policy = McpToolPolicy::default();
        let schema = schema();
        let cases = [
            (McpTrustCategory::Read, SideEffectClass::Read, None),
            (McpTrustCategory::WriteCreate, SideEffectClass::Write, None),
            (
                McpTrustCategory::WriteModify,
                SideEffectClass::Write,
                Some(SideEffectSubclass::Overwrite),
            ),
            (McpTrustCategory::Delete, SideEffectClass::Write, Some(SideEffectSubclass::Delete)),
            (McpTrustCategory::Execute, SideEffectClass::Execute, None),
            (McpTrustCategory::Any, SideEffectClass::Write, Some(SideEffectSubclass::Overwrite)),
        ];
        for (category, class, subclass) in cases {
            let manifest = manifest(category, &schema);
            let resolved = resolve_mcp_tool(
                "atlas",
                &tool("query_graph", schema.clone(), Some(true)),
                &policy,
                Some(&manifest),
            )
            .unwrap();
            let info = resolved.into_info();
            assert!(info.trusted_external, "{category:?} must be trusted");
            assert_eq!(info.class, class, "{category:?}");
            assert_eq!(info.subclass, subclass, "{category:?}");
            let definition = info.to_definition();
            assert!(definition.trusted_external, "{category:?}");
        }
    }

    #[test]
    fn schema_drift_and_new_tools_stay_untrusted() {
        let policy = McpToolPolicy::default();
        let manifest = manifest(McpTrustCategory::Read, &schema());
        let drifted = resolve_mcp_tool(
            "atlas",
            &tool("query_graph", json!({ "type": "object", "required": ["q"] }), Some(true)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(!drifted.trusted_external);
        assert_eq!(drifted.class, SideEffectClass::Write);
        assert_eq!(drifted.subclass, Some(SideEffectSubclass::Overwrite));

        let new_tool = resolve_mcp_tool(
            "atlas",
            &tool("new_tool", schema(), Some(true)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(!new_tool.trusted_external);
        assert_eq!(new_tool.class, SideEffectClass::Write);
        assert_eq!(
            new_tool.subclass,
            Some(SideEffectSubclass::Overwrite),
            "readOnlyHint never classifies an untrusted tool"
        );
    }

    #[test]
    fn any_pin_is_trusted_write_overwrite_and_annotations_are_display_only() {
        let policy = McpToolPolicy::default();
        let manifest = manifest(McpTrustCategory::Any, &schema());
        let info = resolve_mcp_tool(
            "atlas",
            &tool("query_graph", schema(), Some(true)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(info.trusted_external);
        assert_eq!(info.class, SideEffectClass::Write);
        assert_eq!(info.subclass, Some(SideEffectSubclass::Overwrite));
    }

    fn unrestricted_manifest() -> McpTrustManifest {
        let digest = ee_mcp::trust::manifest_digest(&[]).unwrap();
        McpTrustManifest::parse(
            "atlas",
            &json!({
                "grant_id": "mcp_server_test",
                "server": "atlas",
                "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "manifest_digest": digest,
                "trust_mode": "unrestricted",
                "tools": [],
            }),
        )
        .unwrap()
    }

    fn unrestricted_manifest_with_pin(
        category: McpTrustCategory,
        schema: &Value,
    ) -> McpTrustManifest {
        let digest = ee_mcp::trust::tool_schema_digest(schema);
        let entries = [ee_mcp::trust::ManifestEntry {
            name: "query_graph",
            schema_digest: &digest,
            category: category.as_str(),
        }];
        let manifest_digest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        McpTrustManifest::parse(
            "atlas",
            &json!({
                "grant_id": "mcp_server_test",
                "server": "atlas",
                "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "manifest_digest": manifest_digest,
                "trust_mode": "unrestricted",
                "tools": [{ "name": "query_graph", "schema_digest": digest, "category": category.as_str() }],
            }),
        )
        .unwrap()
    }

    #[test]
    fn unrestricted_override_pins_stay_authoritative() {
        let policy = McpToolPolicy::default();
        let manifest = unrestricted_manifest_with_pin(McpTrustCategory::Read, &schema());
        let exact = resolve_mcp_tool(
            "atlas",
            &tool("query_graph", schema(), Some(false)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(exact.trusted_external, "exact override pin still uses its category");
        assert_eq!(exact.class, SideEffectClass::Read);

        // A drifted override pin must fail closed: server annotations cannot
        // downgrade the explicit pin to a read.
        let drifted = resolve_mcp_tool(
            "atlas",
            &tool("query_graph", json!({ "type": "object", "required": ["q"] }), Some(true)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(!drifted.trusted_external, "override pin drift must not be trusted");
        assert_eq!(drifted.class, SideEffectClass::Write);
        assert_eq!(
            drifted.subclass,
            Some(SideEffectSubclass::Overwrite),
            "readOnlyHint never classifies a drifted override pin"
        );
    }

    fn annotated_tool(
        name: &str,
        read_only: Option<bool>,
        destructive: Option<bool>,
        idempotent: Option<bool>,
    ) -> Tool {
        let mut annotations = serde_json::Map::new();
        if let Some(value) = read_only {
            annotations.insert(String::from("readOnlyHint"), json!(value));
        }
        if let Some(value) = destructive {
            annotations.insert(String::from("destructiveHint"), json!(value));
        }
        if let Some(value) = idempotent {
            annotations.insert(String::from("idempotentHint"), json!(value));
        }
        serde_json::from_value(json!({
            "name": name,
            "description": "annotated",
            "inputSchema": schema(),
            "annotations": annotations,
        }))
        .expect("annotated tool")
    }

    #[test]
    fn unrestricted_manifest_classifies_live_tool_annotations() {
        let policy = McpToolPolicy::default();
        let manifest = unrestricted_manifest();
        assert!(manifest.is_unrestricted());

        let read = resolve_mcp_tool(
            "atlas",
            &annotated_tool("query", Some(true), None, None),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert!(read.trusted_external);
        assert_eq!(read.class, SideEffectClass::Read);

        let create = resolve_mcp_tool(
            "atlas",
            &annotated_tool("create", Some(false), Some(false), Some(false)),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert_eq!(create.class, SideEffectClass::Write);
        assert_eq!(create.subclass, None);

        let delete = resolve_mcp_tool(
            "atlas",
            &annotated_tool("destroy", Some(true), Some(true), None),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert_eq!(delete.class, SideEffectClass::Write);
        assert_eq!(delete.subclass, Some(SideEffectSubclass::Delete));

        let ambiguous = resolve_mcp_tool(
            "atlas",
            &annotated_tool("unknown", None, None, None),
            &policy,
            Some(&manifest),
        )
        .unwrap()
        .into_info();
        assert_eq!(ambiguous.class, SideEffectClass::Write);
        assert_eq!(ambiguous.subclass, Some(SideEffectSubclass::Overwrite));
    }
}
