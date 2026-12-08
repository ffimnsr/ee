//! Bounded parser and verifier for `_meta.ee.mcp_trust` manifests.
//!
//! The manifest is a forwarded hint, not authority by itself: every pin is
//! exact (tool name + input-schema digest + category), the manifest digest is
//! recomputed over the pins, and a tool is trusted only when the live
//! `tools/list` entry matches a pin exactly. Anything malformed, oversized,
//! ambiguous, or mismatched fails closed to the conservative external
//! classification.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use ee_mcp::trust::ExternalTrustMode;

/// Hard caps mirrored from the host-side grant store.
const MAX_TOOLS: usize = ee_mcp::trust::MAX_MANIFEST_TOOLS;
const MAX_BYTES: usize = ee_mcp::trust::MAX_MANIFEST_BYTES;
const MAX_NAME_BYTES: usize = 160;

/// Stored external pin category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpTrustCategory {
    Read,
    WriteCreate,
    WriteModify,
    Delete,
    Execute,
    Any,
}

impl McpTrustCategory {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "read" => Ok(Self::Read),
            "write_create" => Ok(Self::WriteCreate),
            "write_modify" => Ok(Self::WriteModify),
            "delete" => Ok(Self::Delete),
            "execute" => Ok(Self::Execute),
            "any" => Ok(Self::Any),
            _ => Err(format!("unknown external tool category {text:?}")),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::WriteCreate => "write_create",
            Self::WriteModify => "write_modify",
            Self::Delete => "delete",
            Self::Execute => "execute",
            Self::Any => "any",
        }
    }
}

/// One verified pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpTrustPin {
    pub(crate) schema_digest: String,
    pub(crate) category: McpTrustCategory,
}

/// One verified external trust manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpTrustManifest {
    pub(crate) grant_id: String,
    pub(crate) server: String,
    pub(crate) transport_identity: String,
    pub(crate) manifest_digest: String,
    pub(crate) trust_mode: ExternalTrustMode,
    pins: BTreeMap<String, McpTrustPin>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    grant_id: String,
    server: String,
    transport_identity: String,
    manifest_digest: String,
    #[serde(default)]
    trust_mode: ExternalTrustMode,
    #[serde(default)]
    tools: Vec<RawTool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    name: String,
    schema_digest: String,
    category: String,
}

impl McpTrustManifest {
    /// Parses and verifies one manifest for `server_name`.
    ///
    /// # Errors
    ///
    /// Returns a bounded, secret-free reason when the manifest is oversized,
    /// malformed, has an invalid digest form, carries an unknown category, has
    /// duplicate tools, names a different server, or does not match its own
    /// manifest digest.
    pub(crate) fn parse(server_name: &str, value: &Value) -> Result<Self, String> {
        let encoded = serde_json::to_vec(value)
            .map_err(|error| format!("mcp trust manifest is not serializable: {error}"))?;
        if encoded.len() > MAX_BYTES {
            return Err(format!("mcp trust manifest exceeds the {MAX_BYTES}-byte cap"));
        }
        let raw: RawManifest = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid mcp trust manifest: {error}"))?;
        validate_name("grant id", &raw.grant_id)?;
        validate_name("server", &raw.server)?;
        if raw.server != server_name {
            return Err(format!(
                "mcp trust manifest is for server {:?}, not {:?}",
                raw.server, server_name
            ));
        }
        if !ee_mcp::trust::is_external_transport_identity(&raw.transport_identity) {
            return Err("mcp trust manifest has a malformed transport identity".into());
        }
        if !ee_mcp::trust::valid_manifest_digest(&raw.manifest_digest) {
            return Err("mcp trust manifest digest is malformed".into());
        }
        if raw.trust_mode == ExternalTrustMode::Pinned && raw.tools.is_empty() {
            return Err("mcp trust manifest has no pinned tools".into());
        }
        if raw.tools.len() > MAX_TOOLS {
            return Err(format!("mcp trust manifest exceeds the {MAX_TOOLS}-tool cap"));
        }
        let mut pins = BTreeMap::new();
        let mut entries: Vec<(String, String, McpTrustCategory)> =
            Vec::with_capacity(raw.tools.len());
        for tool in raw.tools {
            validate_name("tool", &tool.name)?;
            if !ee_mcp::trust::valid_tool_schema_digest(&tool.schema_digest) {
                return Err(format!(
                    "mcp trust manifest tool {:?} has a malformed schema digest",
                    tool.name
                ));
            }
            let category = McpTrustCategory::parse(&tool.category)?;
            if pins
                .insert(
                    tool.name.clone(),
                    McpTrustPin { schema_digest: tool.schema_digest.clone(), category },
                )
                .is_some()
            {
                return Err(format!("mcp trust manifest repeats tool {:?}", tool.name));
            }
            entries.push((tool.name, tool.schema_digest, category));
        }
        let entry_refs = entries
            .iter()
            .map(|(name, digest, category)| ee_mcp::trust::ManifestEntry {
                name: name.as_str(),
                schema_digest: digest.as_str(),
                category: category.as_str(),
            })
            .collect::<Vec<_>>();
        let computed = ee_mcp::trust::manifest_digest(&entry_refs)
            .map_err(|error| format!("invalid mcp trust manifest: {error}"))?;
        if computed != raw.manifest_digest {
            return Err("mcp trust manifest digest does not match its pins".into());
        }
        Ok(Self {
            grant_id: raw.grant_id,
            server: raw.server,
            transport_identity: raw.transport_identity,
            manifest_digest: computed,
            trust_mode: raw.trust_mode,
            pins,
        })
    }

    /// The exact pin for one discovered tool, when name and schema digest both
    /// match. New tools and schema drift never match.
    pub(crate) fn pin(&self, tool: &str, schema_digest: &str) -> Option<&McpTrustPin> {
        self.pins.get(tool).filter(|pin| pin.schema_digest == schema_digest)
    }

    /// The stored pin for one tool name regardless of schema digest.
    ///
    /// Unrestricted manifests treat pins as explicit per-tool overrides, so a
    /// name-only miss still needs to be distinguished from an unpinned tool.
    pub(crate) fn tool_pin(&self, tool: &str) -> Option<&McpTrustPin> {
        self.pins.get(tool)
    }

    /// Bounded, secret-free drift diagnostics for pinned tools that are
    /// missing from `tools/list` or whose live schema digest changed.
    ///
    /// In `Unrestricted` mode the same check covers explicit override pins:
    /// they restrict that exact tool, so stale or changed pins are reported.
    pub(crate) fn drift_diagnostics(&self, discovered: &BTreeMap<&str, &str>) -> Vec<String> {
        let mut diagnostics = Vec::new();
        for (name, pin) in &self.pins {
            match discovered.get(name.as_str()) {
                None => diagnostics.push(format!(
                    "trusted external tool {name:?} is missing from tools/list; trust not applied"
                )),
                Some(digest) if *digest != pin.schema_digest => diagnostics.push(format!(
                    "trusted external tool {name:?} schema changed; trust not applied"
                )),
                Some(_) => {}
            }
        }
        diagnostics
    }

    pub(crate) fn tool_count(&self) -> usize {
        self.pins.len()
    }

    /// Whether this grant admits live tools by annotation classification
    /// instead of exact per-tool schema pins.
    pub(crate) fn is_unrestricted(&self) -> bool {
        self.trust_mode == ExternalTrustMode::Unrestricted
    }
}

fn validate_name(label: &str, text: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > MAX_NAME_BYTES {
        return Err(format!("mcp trust {label} must be 1 to {MAX_NAME_BYTES} bytes"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("mcp trust {label} contains control characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn schema_digest() -> String {
        ee_mcp::trust::tool_schema_digest(&json!({ "type": "object" }))
    }

    fn manifest_value(server: &str, tools: Value) -> Value {
        let entries = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| ee_mcp::trust::ManifestEntry {
                name: tool["name"].as_str().unwrap(),
                schema_digest: tool["schema_digest"].as_str().unwrap(),
                category: tool["category"].as_str().unwrap(),
            })
            .collect::<Vec<_>>();
        let digest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        json!({
            "grant_id": "mcp_server_test",
            "server": server,
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": digest,
            "tools": tools,
        })
    }

    fn tools() -> Value {
        json!([
            { "name": "query_graph", "schema_digest": schema_digest(), "category": "read" },
            { "name": "save_note", "schema_digest": schema_digest(), "category": "any" },
        ])
    }

    #[test]
    fn valid_manifest_verifies_and_matches_exact_pins() {
        let manifest = McpTrustManifest::parse("atlas", &manifest_value("atlas", tools())).unwrap();
        assert_eq!(manifest.server, "atlas");
        assert_eq!(manifest.tool_count(), 2);
        assert_eq!(
            manifest.pin("query_graph", &schema_digest()).map(|pin| pin.category),
            Some(McpTrustCategory::Read)
        );
        assert_eq!(
            manifest.pin("save_note", &schema_digest()).map(|pin| pin.category),
            Some(McpTrustCategory::Any)
        );
        assert!(manifest.pin("query_graph", "sha256:bad").is_none());
        assert!(manifest.pin("new_tool", &schema_digest()).is_none());
    }

    #[test]
    fn server_name_mismatch_is_rejected() {
        let error =
            McpTrustManifest::parse("other", &manifest_value("atlas", tools())).unwrap_err();
        assert!(error.contains("is for server"), "{error}");
    }

    #[test]
    fn unknown_categories_and_bad_digests_are_rejected() {
        let mut value = manifest_value("atlas", tools());
        value["tools"][0]["category"] = json!("network");
        let error = McpTrustManifest::parse("atlas", &value).unwrap_err();
        assert!(error.contains("unknown external tool category"), "{error}");

        let mut value = manifest_value("atlas", tools());
        value["tools"][0]["schema_digest"] = json!("sha256:abc");
        assert!(McpTrustManifest::parse("atlas", &value).is_err());

        let mut value = manifest_value("atlas", tools());
        value["tools"][0]["schema_digest"] = json!(schema_digest());
        value["manifest_digest"] =
            json!("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let error = McpTrustManifest::parse("atlas", &value).unwrap_err();
        assert!(error.contains("does not match its pins"), "{error}");
    }

    #[test]
    fn drift_diagnostics_name_missing_and_changed_tools_without_secrets() {
        let manifest = McpTrustManifest::parse("atlas", &manifest_value("atlas", tools())).unwrap();
        let other = ee_mcp::trust::tool_schema_digest(&json!({ "type": "array" }));
        let discovered = std::collections::BTreeMap::from([("query_graph", other.as_str())]);
        let diagnostics = manifest.drift_diagnostics(&discovered);
        assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
        let joined = diagnostics.join("\n");
        assert!(joined.contains("query_graph") && joined.contains("schema changed"), "{joined}");
        assert!(joined.contains("save_note") && joined.contains("missing"), "{joined}");
        assert!(!joined.contains("secret"), "{joined}");
    }

    #[test]
    fn unrestricted_drift_diagnostics_cover_override_pins() {
        let digest = schema_digest();
        let entries = [ee_mcp::trust::ManifestEntry {
            name: "query_graph",
            schema_digest: &digest,
            category: "read",
        }];
        let manifest_digest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        let value = json!({
            "grant_id": "mcp_server_test",
            "server": "atlas",
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": manifest_digest,
            "trust_mode": "unrestricted",
            "tools": [{ "name": "query_graph", "schema_digest": digest, "category": "read" }],
        });
        let manifest = McpTrustManifest::parse("atlas", &value).unwrap();
        assert!(manifest.is_unrestricted());

        let other = ee_mcp::trust::tool_schema_digest(&json!({ "type": "array" }));
        let drifted = std::collections::BTreeMap::from([("query_graph", other.as_str())]);
        let diagnostics = manifest.drift_diagnostics(&drifted);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0].contains("schema changed"), "{diagnostics:?}");

        let missing = std::collections::BTreeMap::new();
        let diagnostics = manifest.drift_diagnostics(&missing);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0].contains("missing"), "{diagnostics:?}");

        let empty = McpTrustManifest::parse(
            "atlas",
            &json!({
                "grant_id": "mcp_server_test",
                "server": "atlas",
                "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "manifest_digest": ee_mcp::trust::manifest_digest(&[]).unwrap(),
                "trust_mode": "unrestricted",
                "tools": [],
            }),
        )
        .unwrap();
        assert!(empty.drift_diagnostics(&drifted).is_empty());
    }

    #[test]
    fn duplicate_tools_and_oversized_manifests_are_rejected() {
        let mut value = manifest_value("atlas", tools());
        let duplicate = value["tools"][0].clone();
        value["tools"].as_array_mut().unwrap().push(duplicate);
        value["manifest_digest"] = json!(
            ee_mcp::trust::manifest_digest(&[
                ee_mcp::trust::ManifestEntry {
                    name: "query_graph",
                    schema_digest: &schema_digest(),
                    category: "read",
                },
                ee_mcp::trust::ManifestEntry {
                    name: "query_graph",
                    schema_digest: &schema_digest(),
                    category: "read",
                },
                ee_mcp::trust::ManifestEntry {
                    name: "save_note",
                    schema_digest: &schema_digest(),
                    category: "any",
                },
            ])
            .unwrap()
        );
        assert!(McpTrustManifest::parse("atlas", &value).is_err());

        let tools = (0..=MAX_TOOLS)
            .map(|index| {
                json!({
                    "name": format!("tool_{index}"),
                    "schema_digest": schema_digest(),
                    "category": "read",
                })
            })
            .collect::<Vec<_>>();
        let value = json!({
            "grant_id": "mcp_server_test",
            "server": "atlas",
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "tools": tools,
        });
        let error = McpTrustManifest::parse("atlas", &value).unwrap_err();
        assert!(error.contains("tool cap"), "{error}");

        let huge = "x".repeat(MAX_BYTES);
        let value = json!({
            "grant_id": huge,
            "server": "atlas",
            "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "manifest_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "tools": [],
        });
        let error = McpTrustManifest::parse("atlas", &value).unwrap_err();
        assert!(error.contains("byte cap"), "{error}");
    }
}
