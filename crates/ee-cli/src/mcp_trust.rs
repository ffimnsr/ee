//! Host-local MCP server trust store and CLI.
//!
//! The store is the `[mcp]` section of the unified per-workspace trust
//! document (`policy::store_layout::unified_document_path`), next to the
//! decision and rules sections.  It never lives inside the repository, and
//! every grant is pinned to the canonical workspace identity.
//!
//! Fail-closed rules mirror the existing trust stores:
//! - missing file is an empty grant set,
//! - unreadable, malformed, wrong-identity, symlinked, or non-owner-only files
//!   yield no effective grants,
//! - a grant is inert unless the workspace trust decision is `trusted`,
//! - unknown fields, duplicate grants, duplicate tools, non-manifest execute
//!   pins, network/unknown categories, and empty tool lists are rejected at
//!   load.

use std::path::{Path, PathBuf};

use crate::policy::store_layout;
use crate::policy::{
    McpGrantOrigin, McpServerGrant, McpServerToolGrant, McpServerTrust, TrustCategory,
    TrustStoreError, WorkspaceIdentity,
};

/// Schema version of the MCP server trust document.
pub(crate) const MCP_TRUST_SCHEMA_VERSION: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSection {
    #[serde(default)]
    servers: Vec<RawGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocument {
    schema_version: u64,
    workspace: RawWorkspace,
    #[serde(default)]
    servers: Vec<RawGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGrant {
    id: String,
    server: String,
    transport_identity: String,
    granted_at: String,
    /// Missing in v1/v2 documents; defaults to the builtin manifest origin.
    #[serde(default)]
    origin: McpGrantOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_digest: Option<String>,
    /// Missing in older documents; pinned is the safe default.
    #[serde(default)]
    trust_mode: ee_mcp::trust::ExternalTrustMode,
    tools: Vec<RawTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    tool: String,
    category: TrustCategory,
    tool_schema_version: u64,
    #[serde(default)]
    unrestricted: bool,
    /// External pins only; missing in v1/v2 documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_digest: Option<String>,
}

/// Owner-only MCP server trust store for one canonical workspace.
#[derive(Debug)]
pub(crate) struct McpTrustStore {
    path: PathBuf,
    workspace: WorkspaceIdentity,
}

impl McpTrustStore {
    pub(crate) fn at(
        base_state_dir: &Path,
        workspace_root: &Path,
    ) -> Result<Self, TrustStoreError> {
        let workspace = store_layout::canonical_workspace_identity(workspace_root)?;
        Ok(Self {
            path: store_layout::unified_document_path(base_state_dir, &workspace),
            workspace,
        })
    }

    pub(crate) fn default_for(workspace_root: &Path) -> Result<Self, TrustStoreError> {
        let state_dir = crate::logs::state_dir().ok_or(TrustStoreError::StateDirUnavailable)?;
        Self::at(&state_dir, workspace_root)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn workspace(&self) -> &WorkspaceIdentity {
        &self.workspace
    }

    /// Effective grants. A missing document is an empty grant set; every
    /// document-level problem is an error so callers fail closed.
    pub(crate) fn load(&self) -> Result<McpServerTrust, TrustStoreError> {
        let section =
            store_layout::load_section(&self.path, &self.workspace, store_layout::Section::Mcp)?;
        let Some(section) = section else {
            return Ok(McpServerTrust::empty());
        };
        parse_mcp_section(&section, self.workspace)
    }

    /// Replaces the `[mcp]` section atomically.
    #[cfg(test)]
    pub(crate) fn save(&self, trust: &McpServerTrust) -> Result<(), TrustStoreError> {
        let replacement = trust.clone();
        self.update_trust(move |current| {
            *current = replacement;
            Ok(())
        })
    }

    /// Adds one grant, replacing the previous grant for the same server and
    /// transport. The workspace identity is checked before anything is written.
    pub(crate) fn add_grant(&self, grant: McpServerGrant) -> Result<(), TrustStoreError> {
        if grant.workspace != self.workspace {
            return Err(TrustStoreError::IdentityMismatch);
        }
        self.update_trust(move |trust| {
            let mut grants = trust.grants().to_vec();
            let mut grant = grant.clone();
            if let Some(existing) = grants.iter().find(|existing| {
                existing.server == grant.server
                    && existing.transport_identity == grant.transport_identity
            }) {
                // Legacy builtin execute pins are not carried forward: terminal
                // execution authority now comes only from the workspace terminal
                // grant. Pinned external grants still preserve their own execute
                // pins; an Unrestricted replacement must not resurrect authority
                // the caller deliberately dropped.
                if grant.origin == McpGrantOrigin::External
                    && grant.trust_mode == ee_mcp::trust::ExternalTrustMode::Pinned
                {
                    grant.preserve_execute_pins(existing);
                }
                grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
            }
            grants.retain(|existing| {
                !(existing.server == grant.server
                    && existing.transport_identity == grant.transport_identity)
            });
            grants.push(grant);
            *trust = McpServerTrust::new(grants);
            Ok(())
        })
    }

    /// Removes matching grants and returns the number removed.
    pub(crate) fn revoke(
        &self,
        server: &str,
        transport_identity: Option<&str>,
    ) -> Result<usize, TrustStoreError> {
        let server = server.to_string();
        let transport_identity = transport_identity.map(str::to_string);
        self.update_trust_optional(move |trust| {
            let before = trust.grants().len();
            let grants = trust
                .grants()
                .iter()
                .filter(|grant| {
                    grant.server != server
                        || transport_identity
                            .as_deref()
                            .is_some_and(|transport| grant.transport_identity != transport)
                })
                .cloned()
                .collect::<Vec<_>>();
            let removed = before.saturating_sub(grants.len());
            if removed == 0 {
                return Ok(None);
            }
            *trust = McpServerTrust::new(grants);
            Ok(Some(removed))
        })
        .map(Option::unwrap_or_default)
    }

    /// Removes one grant by stable id and returns how many were removed.
    pub(crate) fn revoke_id(&self, id: &str) -> Result<usize, TrustStoreError> {
        let id = id.to_string();
        self.update_trust_optional(move |trust| {
            let before = trust.grants().len();
            let grants =
                trust.grants().iter().filter(|grant| grant.id != id).cloned().collect::<Vec<_>>();
            let removed = before.saturating_sub(grants.len());
            if removed == 0 {
                return Ok(None);
            }
            *trust = McpServerTrust::new(grants);
            Ok(Some(removed))
        })
        .map(Option::unwrap_or_default)
    }

    /// Removes terminal-execution pins for one server transport, preserving
    /// the rest of the grant. Returns how many pins were removed.
    #[cfg(test)]
    pub(crate) fn revoke_execute(
        &self,
        server: &str,
        transport_identity: &str,
    ) -> Result<usize, TrustStoreError> {
        let server = server.to_string();
        let transport_identity = transport_identity.to_string();
        self.update_trust_optional(move |trust| {
            let mut grants = trust.grants().to_vec();
            let mut removed = 0usize;
            for grant in grants.iter_mut().filter(|grant| {
                grant.server == server && grant.transport_identity == transport_identity
            }) {
                let before = grant.tools.len();
                grant.tools.retain(|tool| tool.category != TrustCategory::Execute);
                let removed_now = before.saturating_sub(grant.tools.len());
                if removed_now > 0 {
                    grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
                }
                removed = removed.saturating_add(removed_now);
            }
            if removed == 0 {
                return Ok(None);
            }
            grants.retain(|grant| {
                !grant.tools.is_empty()
                    || grant.trust_mode == ee_mcp::trust::ExternalTrustMode::Unrestricted
            });
            *trust = McpServerTrust::new(grants);
            Ok(Some(removed))
        })
        .map(Option::unwrap_or_default)
    }

    /// Removes every terminal-execution pin for `server` across transports,
    /// preserving the other pinned tools. Returns how many pins were removed.
    #[cfg(test)]
    pub(crate) fn revoke_execute_server(&self, server: &str) -> Result<usize, TrustStoreError> {
        let server = server.to_string();
        self.update_trust_optional(move |trust| {
            let mut grants = trust.grants().to_vec();
            let mut removed = 0usize;
            for grant in grants.iter_mut().filter(|grant| grant.server == server) {
                let before = grant.tools.len();
                grant.tools.retain(|tool| tool.category != TrustCategory::Execute);
                let removed_now = before.saturating_sub(grant.tools.len());
                if removed_now > 0 {
                    grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
                }
                removed = removed.saturating_add(removed_now);
            }
            if removed == 0 {
                return Ok(None);
            }
            grants.retain(|grant| {
                !grant.tools.is_empty()
                    || grant.trust_mode == ee_mcp::trust::ExternalTrustMode::Unrestricted
            });
            *trust = McpServerTrust::new(grants);
            Ok(Some(removed))
        })
        .map(Option::unwrap_or_default)
    }

    /// Removes every grant document for this workspace. Used by explicit
    /// `/permissions reset confirm`.
    #[cfg(test)]
    pub(crate) fn clear(&self) -> Result<(), TrustStoreError> {
        self.update_trust_optional(|trust| {
            if trust.grants().is_empty() {
                return Ok(None);
            }
            *trust = McpServerTrust::empty();
            Ok(Some(()))
        })
        .map(|_| ())
    }

    fn update_trust<T>(
        &self,
        operation: impl FnOnce(&mut McpServerTrust) -> Result<T, TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        self.update_trust_optional(|trust| operation(trust).map(Some))
            .map(|output| output.expect("an infallible mcp update always writes"))
    }

    fn update_trust_optional<T>(
        &self,
        operation: impl FnOnce(&mut McpServerTrust) -> Result<Option<T>, TrustStoreError>,
    ) -> Result<Option<T>, TrustStoreError> {
        store_layout::update_section_optional(
            &self.path,
            &self.workspace,
            store_layout::Section::Mcp,
            |current| {
                let mut trust = match current {
                    Some(section) => parse_mcp_section(&section, self.workspace)?,
                    None => McpServerTrust::empty(),
                };
                let Some(output) = operation(&mut trust)? else {
                    return Ok((None, None));
                };
                let section = mcp_section_value(&trust)?;
                parse_mcp_section(&section, self.workspace)?;
                Ok((Some(section), Some(output)))
            },
        )
    }
}

/// Counts grants in one `[mcp]` section without mutating anything.
pub(crate) fn section_grant_count(
    section: &toml::Value,
    workspace: WorkspaceIdentity,
) -> Result<usize, TrustStoreError> {
    Ok(parse_mcp_section(section, workspace)?.grants().len())
}

/// Serializes the empty `[mcp]` section used by a full workspace reset.
pub(crate) fn empty_section_value() -> Result<toml::Value, TrustStoreError> {
    mcp_section_value(&McpServerTrust::empty())
}

/// Serializes grants into the current `[mcp]` section value.
fn mcp_section_value(trust: &McpServerTrust) -> Result<toml::Value, TrustStoreError> {
    let section = RawSection {
        servers: trust
            .grants()
            .iter()
            .map(|grant| RawGrant {
                id: grant.id.clone(),
                server: grant.server.clone(),
                transport_identity: grant.transport_identity.clone(),
                granted_at: grant.granted_at.clone(),
                origin: grant.origin,
                manifest_digest: grant.manifest_digest.clone(),
                trust_mode: grant.trust_mode,
                tools: grant
                    .tools
                    .iter()
                    .map(|tool| RawTool {
                        tool: tool.tool.clone(),
                        category: tool.category,
                        tool_schema_version: tool.tool_schema_version,
                        unrestricted: tool.unrestricted,
                        schema_digest: tool.schema_digest.clone(),
                    })
                    .collect(),
            })
            .collect(),
    };
    toml::Value::try_from(&section).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("cannot serialize mcp trust section: {error}"))
    })
}

/// Migration helper: parses one legacy mcp grants document and returns the
/// current-shape `[mcp]` section value for the unified document.
pub(crate) fn legacy_mcp_section(
    bytes: &[u8],
    expected: WorkspaceIdentity,
) -> Result<toml::Value, TrustStoreError> {
    let trust = parse_legacy_document(bytes, expected)?;
    mcp_section_value(&trust)
}

/// Parses the current `[mcp]` section directly. The section never carries a
/// schema version or workspace identity.
fn parse_mcp_section(
    section: &toml::Value,
    expected: WorkspaceIdentity,
) -> Result<McpServerTrust, TrustStoreError> {
    let table = section
        .as_table()
        .ok_or_else(|| TrustStoreError::ParseFailure("mcp section must be a table".into()))?;
    if table.keys().any(|key| key != "servers") {
        return Err(TrustStoreError::ValidationFailure(
            "[mcp] may contain only the servers table".into(),
        ));
    }
    let raw: RawSection = section.clone().try_into().map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid mcp trust section: {error}"))
    })?;
    grants_from_raw(raw.servers, expected)
}

fn parse_legacy_document(
    bytes: &[u8],
    expected: WorkspaceIdentity,
) -> Result<McpServerTrust, TrustStoreError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| TrustStoreError::ParseFailure("mcp trust file is not UTF-8".into()))?;
    let document = toml::from_str::<RawDocument>(text).map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid mcp trust TOML: {error}"))
    })?;
    if !(1..=MCP_TRUST_SCHEMA_VERSION).contains(&document.schema_version) {
        return Err(TrustStoreError::UnsupportedSchemaVersion(document.schema_version));
    }
    let workspace = WorkspaceIdentity::parse(&document.workspace.identity).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("invalid workspace identity: {error}"))
    })?;
    if workspace != expected {
        return Err(TrustStoreError::IdentityMismatch);
    }
    grants_from_raw(document.servers, expected)
}

fn grants_from_raw(
    servers: Vec<RawGrant>,
    workspace: WorkspaceIdentity,
) -> Result<McpServerTrust, TrustStoreError> {
    let mut grants = Vec::with_capacity(servers.len());
    let mut seen = std::collections::BTreeSet::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    for raw in servers {
        if !seen.insert((raw.server.clone(), raw.transport_identity.clone())) {
            return Err(TrustStoreError::ValidationFailure(
                "duplicate mcp server grant for one transport".into(),
            ));
        }
        if !seen_ids.insert(raw.id.clone()) {
            return Err(TrustStoreError::ValidationFailure("duplicate mcp server grant id".into()));
        }
        let tools = raw
            .tools
            .into_iter()
            .map(|tool| McpServerToolGrant {
                tool: tool.tool,
                category: tool.category,
                tool_schema_version: tool.tool_schema_version,
                unrestricted: tool.unrestricted,
                schema_digest: tool.schema_digest,
            })
            .collect::<Vec<_>>();
        grants.push(
            McpServerGrant::from_spec(crate::policy::McpGrantSpec {
                id: raw.id,
                workspace,
                server: raw.server,
                transport_identity: raw.transport_identity,
                granted_at: raw.granted_at,
                tools,
                origin: raw.origin,
                manifest_digest: raw.manifest_digest,
                trust_mode: raw.trust_mode,
            })
            .map_err(TrustStoreError::ValidationFailure)?,
        );
    }
    Ok(McpServerTrust::new(grants))
}

mod cli;
mod discovery;
pub(crate) use cli::{
    ExternalTrustReport, GrantOptions, cmd_mcp_trust_grant, cmd_mcp_trust_revoke,
    cmd_mcp_trust_tools, inspect_external_server, trust_external_server,
    trust_external_server_unrestricted,
};

#[cfg(test)]
mod tests;
