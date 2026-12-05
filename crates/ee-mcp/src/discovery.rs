//! `server/discover` snapshot parsing, version negotiation, and caching.
//!
//! The wire types come from [`rmcp`] (`DiscoverResult`, `ServerPeerInfo`,
//! `ServerCapabilities`, `CacheScope`); ee-owned code adds standard-version
//! validation, the deprecated-capability analysis, and the TTL cache.

use std::time::{Duration, Instant};

use rmcp::model::{
    CacheScope, DiscoverResult, Implementation, ProtocolVersion, ServerCapabilities, ServerPeerInfo,
};

use crate::{McpError, is_supported_protocol_version};

/// The newest standard protocol version constant as an `rmcp` value.
pub fn pinned_protocol_version() -> ProtocolVersion {
    ProtocolVersion::V_2026_07_28
}

/// Selects the newest standard revision both ee and `server_supported`
/// advertise.
fn negotiated_version(server_supported: &[ProtocolVersion]) -> Result<ProtocolVersion, McpError> {
    server_supported
        .iter()
        .filter(|version| is_supported_protocol_version(version))
        .max_by(|left, right| left.as_str().cmp(right.as_str()))
        .cloned()
        .ok_or_else(|| McpError::UnsupportedProtocolVersion {
            server_supported: server_supported.iter().map(ToString::to_string).collect(),
        })
}

/// Analyzed capability view of one server after `server/discover`.
///
/// Deprecated capabilities (`logging`, and anything under `experimental` /
/// `extensions` that would enable roots/sampling/dynamic registration) are
/// never exposed here: `logging` is surfaced only as a diagnostics flag, and
/// roots/sampling/registration have no snapshot fields at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilitySnapshot {
    /// Whether the server offers `tools` primitives.
    pub tools: bool,
    /// Whether the server offers `resources` primitives.
    pub resources: bool,
    /// Whether the server advertises `resources.listChanged`.
    pub resources_list_changed: bool,
    /// Whether the server offers `prompts` primitives.
    pub prompts: bool,
    /// Whether the server advertises `prompts.listChanged`.
    pub prompts_list_changed: bool,
    /// Whether the server advertises `tools.listChanged`.
    pub tools_list_changed: bool,
    /// Whether the server advertises `completions`.
    pub completions: bool,
    /// Deprecated `logging` capability present — treated as diagnostics-only.
    pub logging_diagnostics_only: bool,
}

impl CapabilitySnapshot {
    /// Builds the snapshot from negotiated server capabilities.
    #[must_use]
    pub fn from_capabilities(capabilities: &ServerCapabilities) -> Self {
        Self {
            tools: capabilities.tools.is_some(),
            tools_list_changed: capabilities
                .tools
                .as_ref()
                .and_then(|tools| tools.list_changed)
                .unwrap_or(false),
            resources: capabilities.resources.is_some(),
            resources_list_changed: capabilities
                .resources
                .as_ref()
                .and_then(|resources| resources.list_changed)
                .unwrap_or(false),
            prompts: capabilities.prompts.is_some(),
            prompts_list_changed: capabilities
                .prompts
                .as_ref()
                .and_then(|prompts| prompts.list_changed)
                .unwrap_or(false),
            completions: capabilities.completions.is_some(),
            logging_diagnostics_only: capabilities.logging.is_some(),
        }
    }

    /// Whether any primitive list-changed capability is advertised.
    #[must_use]
    pub fn any_list_changed(&self) -> bool {
        self.tools_list_changed || self.resources_list_changed || self.prompts_list_changed
    }
}

/// The parsed and validated result of one `server/discover` round.
#[derive(Debug, Clone)]
pub struct DiscoverySnapshot {
    /// Server implementation identity, when provided.
    pub server_info: Option<Implementation>,
    /// Negotiated capability view.
    pub capabilities: CapabilitySnapshot,
    /// The revision selected for this connection.
    pub protocol_version: ProtocolVersion,
    /// Versions the server advertised.
    pub supported_versions: Vec<String>,
    /// Server-provided instructions, when provided.
    pub instructions: Option<String>,
    /// Server-provided cache lifetime hint.
    pub ttl_ms: u64,
    /// Server-provided cache scope.
    pub cache_scope: CacheScope,
}

impl DiscoverySnapshot {
    /// Parses and validates a discovery result.
    ///
    /// # Errors
    ///
    /// Rejects servers that advertise no standard MCP revision ee accepts.
    pub fn parse(result: DiscoverResult) -> Result<Self, McpError> {
        let protocol_version = negotiated_version(&result.supported_versions)?;
        Self::parse_with_version(result, protocol_version)
    }

    /// Parses a discovery result using the revision rmcp negotiated at the
    /// handshake.
    ///
    /// # Errors
    ///
    /// Rejects versions outside the supported standard range.
    pub fn parse_with_version(
        result: DiscoverResult,
        protocol_version: ProtocolVersion,
    ) -> Result<Self, McpError> {
        if !is_supported_protocol_version(&protocol_version) {
            return Err(McpError::UnsupportedProtocolVersion {
                server_supported: result
                    .supported_versions
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            });
        }
        let supported: Vec<String> =
            result.supported_versions.iter().map(ToString::to_string).collect();
        Ok(Self {
            server_info: result.server_info(),
            capabilities: CapabilitySnapshot::from_capabilities(&result.capabilities),
            protocol_version,
            supported_versions: supported,
            instructions: result.instructions,
            ttl_ms: result.ttl_ms,
            cache_scope: result.cache_scope,
        })
    }

    /// Builds a snapshot from a legacy `initialize` handshake, where no
    /// discovery response exists and the server supplied no cache hints.
    ///
    /// # Errors
    ///
    /// Rejects versions outside the supported standard range.
    pub fn from_peer_info(info: &ServerPeerInfo) -> Result<Self, McpError> {
        if !is_supported_protocol_version(&info.protocol_version) {
            return Err(McpError::UnsupportedProtocolVersion {
                server_supported: vec![info.protocol_version.to_string()],
            });
        }
        Ok(Self {
            server_info: info.server_info.clone(),
            capabilities: CapabilitySnapshot::from_capabilities(&info.capabilities),
            protocol_version: info.protocol_version.clone(),
            supported_versions: vec![info.protocol_version.to_string()],
            instructions: info.instructions.clone(),
            ttl_ms: 0,
            cache_scope: CacheScope::Private,
        })
    }

    /// The revision this connection negotiated.
    #[must_use]
    pub fn protocol_version(&self) -> &ProtocolVersion {
        &self.protocol_version
    }

    /// Whether this connection uses the modern `server/discover` lifecycle.
    #[must_use]
    pub fn is_modern(&self) -> bool {
        self.protocol_version == ProtocolVersion::V_2026_07_28
    }

    /// Effective freshness window for this discovery result.
    #[must_use]
    pub fn ttl(&self) -> Duration {
        Duration::from_millis(self.ttl_ms)
    }

    /// Cache scope is `Public` when the server allows sharing across
    /// authorization contexts.
    #[must_use]
    pub fn shareable(&self) -> bool {
        self.cache_scope == CacheScope::Public
    }
}

/// TTL cache for one server's discovery snapshot.
#[derive(Debug, Default)]
pub struct DiscoveryCache {
    snapshot: Option<DiscoverySnapshot>,
    discovered_at: Option<Instant>,
}

impl DiscoveryCache {
    /// Stores a fresh snapshot.
    pub fn store(&mut self, snapshot: DiscoverySnapshot) {
        self.discovered_at = Some(Instant::now());
        self.snapshot = Some(snapshot);
    }

    /// The cached snapshot, if any.
    #[must_use]
    pub fn get(&self) -> Option<&DiscoverySnapshot> {
        self.snapshot.as_ref()
    }

    /// Whether the cached snapshot is still within its server-provided TTL.
    ///
    /// A zero TTL means the server asked for no caching (always stale).
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        let (Some(snapshot), Some(discovered_at)) = (&self.snapshot, self.discovered_at) else {
            return false;
        };
        let ttl = snapshot.ttl();
        !ttl.is_zero() && discovered_at.elapsed() < ttl
    }

    /// Forces the snapshot stale (list-changed notification).
    pub fn invalidate(&mut self) {
        self.discovered_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{
        CacheScope, DiscoverResult, PromptsCapability, ProtocolVersion, ResourcesCapability,
        ResultType, ServerCapabilities, ServerPeerInfo, ToolsCapability,
    };

    fn discover_result(versions: Vec<ProtocolVersion>) -> DiscoverResult {
        let mut result = DiscoverResult::new(versions, ServerCapabilities::default());
        result.cache_scope = CacheScope::Public;
        result.ttl_ms = 5000;
        result
    }

    #[test]
    fn parse_selects_newest_supported_version() {
        let ok =
            discover_result(vec![ProtocolVersion::V_2025_06_18, ProtocolVersion::V_2026_07_28]);
        let snapshot = DiscoverySnapshot::parse(ok).expect("accepted");
        assert_eq!(snapshot.protocol_version, ProtocolVersion::V_2026_07_28);
        assert_eq!(snapshot.supported_versions, vec!["2025-06-18", "2026-07-28"]);
        assert!(snapshot.shareable());
        assert!(snapshot.is_modern());
    }

    #[test]
    fn parse_accepts_legacy_standard_versions() {
        let ok =
            discover_result(vec![ProtocolVersion::V_2024_11_05, ProtocolVersion::V_2025_11_25]);
        let snapshot = DiscoverySnapshot::parse(ok).expect("accepted");
        assert_eq!(snapshot.protocol_version, ProtocolVersion::V_2025_11_25);
        assert!(!snapshot.is_modern());
    }

    #[test]
    fn parse_rejects_unknown_versions() {
        let unknown = serde_json::from_value::<ProtocolVersion>(serde_json::json!("1999-01-01"))
            .expect("protocol version deserializes");
        let bad = discover_result(vec![unknown]);
        let error = DiscoverySnapshot::parse(bad).expect_err("rejected");
        assert!(error.is_unsupported_version());
    }

    #[test]
    fn legacy_peer_info_becomes_a_zero_ttl_snapshot() {
        let info =
            ServerPeerInfo::new(ProtocolVersion::V_2024_11_05, ServerCapabilities::default())
                .with_server_info(Implementation::new("legacy", "1.0"))
                .with_instructions("old server");
        let snapshot = DiscoverySnapshot::from_peer_info(&info).expect("legacy accepted");
        assert_eq!(snapshot.protocol_version, ProtocolVersion::V_2024_11_05);
        assert_eq!(snapshot.instructions.as_deref(), Some("old server"));
        assert_eq!(snapshot.ttl_ms, 0);
        assert!(!snapshot.is_modern());
    }

    #[test]
    fn deprecated_logging_is_diagnostics_only() {
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(ToolsCapability::default());
        capabilities.logging = Some(serde_json::Map::new());
        let snapshot = CapabilitySnapshot::from_capabilities(&capabilities);
        assert!(snapshot.tools);
        assert!(snapshot.logging_diagnostics_only);
        assert!(!snapshot.any_list_changed());
    }

    #[test]
    fn list_changed_flags_are_parsed() {
        let mut capabilities = ServerCapabilities::default();
        let mut tools = ToolsCapability::default();
        tools.list_changed = Some(true);
        capabilities.tools = Some(tools);
        let mut prompts = PromptsCapability::default();
        prompts.list_changed = Some(true);
        capabilities.prompts = Some(prompts);
        let mut resources = ResourcesCapability::default();
        resources.list_changed = Some(true);
        capabilities.resources = Some(resources);
        let snapshot = CapabilitySnapshot::from_capabilities(&capabilities);
        assert!(snapshot.tools_list_changed);
        assert!(snapshot.prompts_list_changed);
        assert!(snapshot.resources_list_changed);
        assert!(snapshot.any_list_changed());
    }

    #[test]
    fn cache_ttl_and_invalidation() {
        let mut cache = DiscoveryCache::default();
        assert!(!cache.is_fresh());
        cache.store(
            DiscoverySnapshot::parse(discover_result(vec![ProtocolVersion::V_2026_07_28]))
                .expect("snapshot"),
        );
        assert!(cache.is_fresh());
        cache.invalidate();
        assert!(!cache.is_fresh());
        let _ = ResultType::COMPLETE;
    }
}
