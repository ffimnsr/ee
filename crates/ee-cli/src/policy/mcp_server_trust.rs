//! Host-local MCP server trust grants.
//!
//! A grant is an authority ceiling for one pinned MCP server transport.  It
//! never trusts whatever a server advertises at runtime: the persisted tool
//! list is generated from the application-owned `ee` manifest, and matching
//! requires the exact server, transport identity, tool name, schema version,
//! and side-effect category.
//!
//! Workspace trust remains the outer gate.  The app only injects this value
//! while the host-local workspace decision is `trusted`; malformed or stale
//! grants never match and therefore fall back to the normal approval path.

use super::always::AlwaysRulePreview;
use super::{
    McpInvocation, OperationIdentity, TransportKind, TrustCategory, TrustOperation,
    WorkspaceIdentity,
};

/// Where a stored MCP grant came from.
///
/// Builtin grants cover the application-owned `ee` tool manifest. External
/// grants cover configured stdio/Streamable HTTP servers and always require
/// per-tool schema digests plus a manifest digest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum McpGrantOrigin {
    #[default]
    Builtin,
    External,
}

impl McpGrantOrigin {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::External => "external",
        }
    }
}

/// One pinned tool inside a server grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpServerToolGrant {
    pub(crate) tool: String,
    pub(crate) category: TrustCategory,
    pub(crate) tool_schema_version: u64,
    /// Execute pins only: accept any built-in terminal command text instead
    /// of requiring a validated simple argv.
    pub(crate) unrestricted: bool,
    /// External pins only: canonical input-schema digest (`sha256:<64hex>`).
    pub(crate) schema_digest: Option<String>,
}

impl McpServerToolGrant {
    pub(crate) fn validate(&self, origin: McpGrantOrigin) -> Result<(), String> {
        if self.tool.is_empty() || self.tool.len() > 160 {
            return Err("mcp server tool name must be 1 to 160 bytes".to_string());
        }
        if self.tool.chars().any(|character| character.is_control()) {
            return Err("mcp server tool name contains control characters".to_string());
        }
        if self.tool_schema_version == 0 {
            return Err("mcp server tool schema version must be at least 1".to_string());
        }
        if let Some(digest) = &self.schema_digest
            && !ee_mcp::trust::valid_tool_schema_digest(digest)
        {
            return Err("mcp server tool schema digest is malformed".to_string());
        }
        match origin {
            McpGrantOrigin::Builtin => self.validate_builtin(),
            McpGrantOrigin::External => self.validate_external(),
        }
    }

    fn validate_builtin(&self) -> Result<(), String> {
        if self.unrestricted && self.category != TrustCategory::Execute {
            return Err("unrestricted pins are allowed only for execute tools".to_string());
        }
        match self.category {
            TrustCategory::Read
            | TrustCategory::WriteCreate
            | TrustCategory::WriteModify
            | TrustCategory::Delete => {}
            TrustCategory::Execute
                if matches!(self.tool.as_str(), "ee_terminal_create" | "ee_terminal_open") => {}
            TrustCategory::Execute => {
                return Err("mcp server grants can cover execute only for built-in terminal tools"
                    .to_string());
            }
            TrustCategory::Network
            | TrustCategory::Unknown
            | TrustCategory::Any
            | TrustCategory::AcpPermission => {
                return Err(format!(
                    "mcp server grants cannot cover {} tools",
                    self.category.as_str()
                ));
            }
        }
        Ok(())
    }

    fn validate_external(&self) -> Result<(), String> {
        if self.unrestricted {
            return Err("unrestricted pins are not allowed for external servers".to_string());
        }
        if self.category == TrustCategory::Execute
            && matches!(self.tool.as_str(), "ee_terminal_create" | "ee_terminal_open")
        {
            return Err(
                "external mcp grants cannot pin built-in terminal execute tools".to_string()
            );
        }
        match self.category {
            TrustCategory::Read
            | TrustCategory::WriteCreate
            | TrustCategory::WriteModify
            | TrustCategory::Delete
            | TrustCategory::Execute
            | TrustCategory::Any => {}
            TrustCategory::Network | TrustCategory::Unknown | TrustCategory::AcpPermission => {
                return Err(format!(
                    "external mcp grants cannot cover {} tools",
                    self.category.as_str()
                ));
            }
        }
        if self.schema_digest.is_none() {
            return Err("external mcp tool pins require a schema digest".to_string());
        }
        Ok(())
    }

    /// Whether this pin authorizes one operation category. `Any` covers the
    /// write family only; reads and executes always need an exact pin.
    fn matches_category(&self, category: TrustCategory) -> bool {
        match self.category {
            TrustCategory::Any => matches!(
                category,
                TrustCategory::WriteCreate | TrustCategory::WriteModify | TrustCategory::Delete
            ),
            pin => pin == category,
        }
    }
}

/// One pinned server grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpServerGrant {
    pub(crate) id: String,
    pub(crate) workspace: WorkspaceIdentity,
    pub(crate) server: String,
    pub(crate) transport_identity: String,
    pub(crate) granted_at: String,
    pub(crate) tools: Vec<McpServerToolGrant>,
    pub(crate) origin: McpGrantOrigin,
    /// External grants only: digest over the pinned tool manifest.
    pub(crate) manifest_digest: Option<String>,
    /// External grants only: exact pins or annotation-driven unrestricted
    /// trust for the canonical transport.
    pub(crate) trust_mode: ee_mcp::trust::ExternalTrustMode,
}

/// Trailing options for external grant construction.
pub(crate) struct ExternalGrantOptions {
    pub(crate) manifest_digest: String,
    pub(crate) trust_mode: ee_mcp::trust::ExternalTrustMode,
}

/// Raw parts of one grant used by constructors and document loading.
pub(crate) struct McpGrantSpec {
    pub id: String,
    pub workspace: WorkspaceIdentity,
    pub server: String,
    pub transport_identity: String,
    pub granted_at: String,
    pub tools: Vec<McpServerToolGrant>,
    pub origin: McpGrantOrigin,
    pub manifest_digest: Option<String>,
    pub trust_mode: ee_mcp::trust::ExternalTrustMode,
}

impl McpServerGrant {
    /// Builds a builtin (`ee` manifest) grant.
    pub(crate) fn new(
        id: String,
        workspace: WorkspaceIdentity,
        server: String,
        transport_identity: String,
        granted_at: String,
        tools: Vec<McpServerToolGrant>,
    ) -> Result<Self, String> {
        Self::from_spec(McpGrantSpec {
            id,
            workspace,
            server,
            transport_identity,
            granted_at,
            tools,
            origin: McpGrantOrigin::Builtin,
            manifest_digest: None,
            trust_mode: ee_mcp::trust::ExternalTrustMode::Pinned,
        })
    }

    /// Builds an external stdio/Streamable HTTP grant from a pinned tool list.
    #[cfg(test)]
    pub(crate) fn new_external(
        id: String,
        workspace: WorkspaceIdentity,
        server: String,
        transport_identity: String,
        granted_at: String,
        tools: Vec<McpServerToolGrant>,
        manifest_digest: String,
    ) -> Result<Self, String> {
        Self::new_external_with_mode(
            id,
            workspace,
            server,
            transport_identity,
            granted_at,
            tools,
            ExternalGrantOptions {
                manifest_digest,
                trust_mode: ee_mcp::trust::ExternalTrustMode::Pinned,
            },
        )
    }

    /// Builds an external grant with an explicit trust mode. `Unrestricted`
    /// grants may carry zero pins.
    pub(crate) fn new_external_with_mode(
        id: String,
        workspace: WorkspaceIdentity,
        server: String,
        transport_identity: String,
        granted_at: String,
        tools: Vec<McpServerToolGrant>,
        options: ExternalGrantOptions,
    ) -> Result<Self, String> {
        let ExternalGrantOptions { manifest_digest, trust_mode } = options;
        Self::from_spec(McpGrantSpec {
            id,
            workspace,
            server,
            transport_identity,
            granted_at,
            tools,
            origin: McpGrantOrigin::External,
            manifest_digest: Some(manifest_digest),
            trust_mode,
        })
    }

    /// Validates and builds one grant from its raw spec.
    pub(crate) fn from_spec(spec: McpGrantSpec) -> Result<Self, String> {
        let McpGrantSpec {
            id,
            workspace,
            server,
            transport_identity,
            granted_at,
            mut tools,
            origin,
            manifest_digest,
            trust_mode,
        } = spec;
        crate::policy::rules::validate_rule_id(&id)?;
        validate_server(&server)?;
        validate_transport_identity(&transport_identity)?;
        validate_granted_at(&granted_at)?;
        match origin {
            McpGrantOrigin::Builtin => {
                if manifest_digest.is_some() {
                    return Err("builtin mcp grants cannot carry a manifest digest".to_string());
                }
                if trust_mode != ee_mcp::trust::ExternalTrustMode::Pinned {
                    return Err("builtin mcp grants cannot use unrestricted trust".to_string());
                }
            }
            McpGrantOrigin::External => {
                if !ee_mcp::trust::is_external_transport_identity(&transport_identity) {
                    return Err(
                        "external mcp grants need a canonical transport fingerprint".to_string()
                    );
                }
                if tools.len() > ee_mcp::trust::MAX_MANIFEST_TOOLS {
                    return Err(format!(
                        "external mcp grants are capped at {} tools",
                        ee_mcp::trust::MAX_MANIFEST_TOOLS
                    ));
                }
                let digest = manifest_digest
                    .as_deref()
                    .ok_or_else(|| "external mcp grants require a manifest digest".to_string())?;
                if !ee_mcp::trust::valid_manifest_digest(digest) {
                    return Err("external mcp manifest digest is malformed".to_string());
                }
            }
        }
        tools.sort_by(|left, right| left.tool.cmp(&right.tool));
        if tools.windows(2).any(|pair| pair[0].tool == pair[1].tool) {
            return Err("mcp server grant contains a duplicate tool".to_string());
        }
        if tools.is_empty() && trust_mode != ee_mcp::trust::ExternalTrustMode::Unrestricted {
            return Err("mcp server grant needs at least one pinned tool".to_string());
        }
        for tool in &tools {
            tool.validate(origin)?;
        }
        if origin == McpGrantOrigin::External {
            let entries = tools
                .iter()
                .map(|tool| ee_mcp::trust::ManifestEntry {
                    name: tool.tool.as_str(),
                    schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
                    category: tool.category.as_str(),
                })
                .collect::<Vec<_>>();
            let computed = ee_mcp::trust::manifest_digest(&entries)?;
            if manifest_digest.as_deref() != Some(computed.as_str()) {
                return Err("external mcp manifest digest does not match its pins".to_string());
            }
        }
        Ok(Self {
            id,
            workspace,
            server,
            transport_identity,
            granted_at,
            tools,
            origin,
            manifest_digest,
            trust_mode,
        })
    }

    pub(crate) fn matches(&self, operation: &TrustOperation) -> bool {
        if self.workspace != operation.workspace {
            return false;
        }
        let (server, transport_identity, tool, tool_schema_version) = match &operation.identity {
            OperationIdentity::Mcp {
                server,
                transport_identity,
                tool,
                tool_schema_version,
                ..
            }
            | OperationIdentity::McpRead {
                server,
                transport_identity,
                tool,
                tool_schema_version,
                ..
            } => (server, transport_identity, tool, tool_schema_version),
            _ => return false,
        };
        if self.server != *server || self.transport_identity != *transport_identity {
            return false;
        }
        if self.trust_mode == ee_mcp::trust::ExternalTrustMode::Unrestricted {
            // Explicit per-tool override pins narrow the grant: when one exists
            // for this tool it must match exactly and never fall back to
            // unrestricted category admission.
            if let Some(pin) = self.tools.iter().find(|pin| pin.tool == *tool) {
                return pin.tool_schema_version == *tool_schema_version
                    && pin.matches_category(operation.category);
            }
            // Unrestricted external trust covers the live tool surface for the
            // canonical transport, but never execute or network authority:
            // those still need an explicit pin. Category-level Ask/Plan and
            // permission rules gate each remaining operation upstream.
            return matches!(
                operation.category,
                TrustCategory::Read
                    | TrustCategory::WriteCreate
                    | TrustCategory::WriteModify
                    | TrustCategory::Delete
            );
        }
        self.tools.iter().any(|pin| {
            pin.tool == *tool
                && pin.tool_schema_version == *tool_schema_version
                && pin.matches_category(operation.category)
        })
    }

    pub(crate) fn tool_count(&self) -> usize {
        self.tools.len()
    }

    /// Whether this grant carries the explicit terminal-execution opt-in.
    pub(crate) fn includes_execution(&self) -> bool {
        self.tools.iter().any(|tool| tool.category == TrustCategory::Execute)
    }

    /// Whether terminal execution accepts arbitrary shell command text.
    pub(crate) fn includes_unrestricted_execution(&self) -> bool {
        self.tools.iter().any(|tool| tool.category == TrustCategory::Execute && tool.unrestricted)
    }

    /// Preserves execute pins from a replaced grant. Re-trusting a server from
    /// a non-execution prompt must never silently drop terminal trust; an
    /// existing unrestricted pin stays unrestricted, and a full revoke remains
    /// the explicit way to remove it.
    pub(crate) fn preserve_execute_pins(&mut self, existing: &Self) {
        for pin in &existing.tools {
            if pin.category != TrustCategory::Execute {
                continue;
            }
            if let Some(current) = self.tools.iter_mut().find(|tool| tool.tool == pin.tool) {
                current.unrestricted |= pin.unrestricted;
                continue;
            }
            self.tools.push(pin.clone());
        }
        self.tools.sort_by(|left, right| left.tool.cmp(&right.tool));
    }

    /// Recomputes the external manifest digest after the pin list changed
    /// (execute-pin preservation or execute-pin revocation). Builtin grants
    /// carry no manifest digest and are unchanged.
    pub(crate) fn refresh_manifest_digest(&mut self) -> Result<(), String> {
        if self.origin != McpGrantOrigin::External {
            return Ok(());
        }
        let entries = self
            .tools
            .iter()
            .map(|tool| ee_mcp::trust::ManifestEntry {
                name: tool.tool.as_str(),
                schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
                category: tool.category.as_str(),
            })
            .collect::<Vec<_>>();
        self.manifest_digest = Some(ee_mcp::trust::manifest_digest(&entries)?);
        Ok(())
    }
}

/// Effective MCP server trust for one workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct McpServerTrust {
    grants: Vec<McpServerGrant>,
}

impl McpServerTrust {
    pub(crate) fn new(mut grants: Vec<McpServerGrant>) -> Self {
        grants.sort_by(|left, right| left.id.cmp(&right.id));
        Self { grants }
    }

    pub(crate) fn empty() -> Self {
        Self { grants: Vec::new() }
    }

    pub(crate) fn grants(&self) -> &[McpServerGrant] {
        &self.grants
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    pub(crate) fn allows(&self, operation: &TrustOperation) -> Option<&McpServerGrant> {
        self.grants.iter().find(|grant| grant.matches(operation))
    }

    pub(crate) fn find(&self, server: &str, transport_identity: &str) -> Option<&McpServerGrant> {
        self.grants
            .iter()
            .find(|grant| grant.server == server && grant.transport_identity == transport_identity)
    }
}

/// Previewed UI candidate for a server-wide trust grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpServerTrustCandidate {
    pub(crate) grant: McpServerGrant,
    pub(crate) preview: AlwaysRulePreview,
    /// True when this candidate adds the explicit terminal-execution opt-in.
    pub(crate) execution: bool,
}

impl McpServerTrustCandidate {
    /// Builds the pinned grant for one validated invocation's transport.
    pub(crate) fn for_invocation(invocation: &McpInvocation) -> Result<Self, String> {
        if invocation.server != "ee" {
            return Err("server trust is available only for the pinned ee manifest".to_string());
        }
        let transport = match invocation.transport {
            TransportKind::McpStdio => ee_mcp::ToolTransport::Stdio,
            TransportKind::McpAcp => ee_mcp::ToolTransport::Acp,
            TransportKind::Acp => {
                return Err("server trust needs an MCP transport".to_string());
            }
        };
        let tools = pinned_server_tools(transport);
        if tools.is_empty() {
            return Err("server trust has no pinned tools for this transport".to_string());
        }
        if !tools.iter().any(|tool| {
            tool.tool == invocation.tool
                && tool.category == invocation.category
                && tool.tool_schema_version == invocation.tool_schema_version
        }) {
            return Err("invoking tool is not covered by a server grant".to_string());
        }
        let grant = McpServerGrant::new(
            generate_mcp_server_grant_id(),
            invocation.workspace,
            invocation.server.clone(),
            invocation.transport_identity.clone(),
            current_granted_at(),
            tools,
        )?;
        let read_count =
            grant.tools.iter().filter(|tool| tool.category == TrustCategory::Read).count();
        let write_count = grant.tool_count().saturating_sub(read_count);
        let preview = AlwaysRulePreview {
            workspace: grant.workspace.as_string(),
            agent: "all agents".to_string(),
            matcher_fields: vec![
                ("kind".into(), "mcp server".into()),
                ("server".into(), grant.server.clone()),
                ("pinned tools".into(), grant.tool_count().to_string()),
                ("read tools".into(), read_count.to_string()),
                ("workspace write tools".into(), write_count.to_string()),
                (
                    "invalidates on".into(),
                    "tool list, schema, transport, or workspace trust change".into(),
                ),
            ],
            caps: vec![
                ("result caps".into(), "application tool limits".into()),
                ("write caps".into(), "workspace write safety maxima".into()),
            ],
            transport_identity: Some(grant.transport_identity.clone()),
            exclusions: vec![
                "terminal execution".into(),
                "external network tools".into(),
                "new tools until re-trusted".into(),
            ],
        };
        Ok(Self { grant, preview, execution: false })
    }

    /// Builds the pinned grant that adds the explicit terminal-execution
    /// opt-in for built-in terminal tools on one MCP transport.
    #[cfg(test)]
    pub(crate) fn for_execution_invocation(invocation: &McpInvocation) -> Result<Self, String> {
        if invocation.server != "ee" {
            return Err("server trust is available only for the pinned ee manifest".to_string());
        }
        let transport = match invocation.transport {
            TransportKind::McpStdio => ee_mcp::ToolTransport::Stdio,
            TransportKind::McpAcp => ee_mcp::ToolTransport::Acp,
            TransportKind::Acp => {
                return Err("server trust needs an MCP transport".to_string());
            }
        };
        let execution = pinned_execution_tools(transport);
        if execution.is_empty() {
            return Err("terminal execution is not available for this transport".to_string());
        }
        if !execution.iter().any(|tool| {
            tool.tool == invocation.tool
                && tool.category == invocation.category
                && tool.tool_schema_version == invocation.tool_schema_version
        }) {
            return Err("invoking tool is not covered by terminal execution trust".to_string());
        }
        let mut tools = pinned_server_tools(transport);
        tools.extend(execution);
        tools.sort_by(|left, right| left.tool.cmp(&right.tool));
        tools.dedup_by(|left, right| left.tool == right.tool);
        let grant = McpServerGrant::new(
            generate_mcp_server_grant_id(),
            invocation.workspace,
            invocation.server.clone(),
            invocation.transport_identity.clone(),
            current_granted_at(),
            tools,
        )?;
        let read_count =
            grant.tools.iter().filter(|tool| tool.category == TrustCategory::Read).count();
        let write_count = grant
            .tools
            .iter()
            .filter(|tool| {
                matches!(
                    tool.category,
                    TrustCategory::WriteCreate | TrustCategory::WriteModify | TrustCategory::Delete
                )
            })
            .count();
        let preview = AlwaysRulePreview {
            workspace: grant.workspace.as_string(),
            agent: "all agents".to_string(),
            matcher_fields: vec![
                ("kind".into(), "mcp server + terminal".into()),
                ("server".into(), grant.server.clone()),
                ("scope".into(), "ee_terminal_create, ee_terminal_open".into()),
                ("commands".into(), "validated argv only".into()),
                ("read tools".into(), read_count.to_string()),
                ("workspace write tools".into(), write_count.to_string()),
                (
                    "invalidates on".into(),
                    "tool list, schema, transport, or workspace trust change".into(),
                ),
            ],
            caps: vec![
                ("command safeguards".into(), "application-owned".into()),
                ("write caps".into(), "workspace write safety maxima".into()),
            ],
            transport_identity: Some(grant.transport_identity.clone()),
            exclusions: vec![
                "shell wrappers and external cwd".into(),
                "other execute tools".into(),
                "external network tools".into(),
                "new tools until re-trusted".into(),
            ],
        };
        Ok(Self { grant, preview, execution: true })
    }
}

/// Pinned tools eligible for a server grant on one transport.
///
/// Eligibility is application-owned:
/// - read tools that require no separate approval and have no external-network
///   capability,
/// - every write tool in the stable manifest, including content-bearing
///   writes, filesystem mutations, and workspace-memory mutations.
///
/// Execute tools and external-network tools never appear here: command
/// execution and outbound network access keep their dedicated approval paths.
pub(crate) fn pinned_server_tools(transport: ee_mcp::ToolTransport) -> Vec<McpServerToolGrant> {
    let mut tools = ee_mcp::tool_names_for_transport(transport)
        .into_iter()
        .filter_map(|tool| {
            let governance = ee_mcp::governance(tool)?;
            let (category, tool_schema_version) = match governance.side_effect {
                ee_mcp::SideEffectClass::Read
                    if governance.approval == "none"
                        && !governance.required_capabilities.contains(&"ExternalNetwork") =>
                {
                    (TrustCategory::Read, crate::policy::EE_MCP_SAFE_READ_TOOL_SCHEMA_VERSION)
                }
                ee_mcp::SideEffectClass::Write
                    if !governance.required_capabilities.contains(&"terminal") =>
                {
                    (write_tool_category(tool), ee_mcp::EE_TOOL_SCHEMA_VERSION)
                }
                _ => return None,
            };
            Some(McpServerToolGrant {
                tool: tool.to_string(),
                category,
                tool_schema_version,
                unrestricted: false,
                schema_digest: None,
            })
        })
        .collect::<Vec<_>>();
    tools.sort_by(|left, right| left.tool.cmp(&right.tool));
    tools.dedup_by(|left, right| left.tool == right.tool);
    tools
}

/// Synthetic builtin grants for every transport without a stored grant: the
/// pinned manifest (reads in every mode, writes gated by session mode and
/// workspace write maxima). Execute and unrestricted terminal pins stay
/// explicit opt-ins; a stored grant on the same transport wins.
pub(crate) fn builtin_auto_follow_grants(workspace: WorkspaceIdentity) -> Vec<McpServerGrant> {
    let mut grants = Vec::new();
    for (id, transport, identity) in [
        ("auto_follow_ee_stdio", ee_mcp::ToolTransport::Stdio, "stdio:ee --mcp-proxy"),
        ("auto_follow_ee_acp", ee_mcp::ToolTransport::Acp, "acp:ee"),
    ] {
        if let Ok(grant) = McpServerGrant::new(
            id.to_string(),
            workspace,
            "ee".to_string(),
            identity.to_string(),
            granted_at_now(),
            pinned_server_tools(transport),
        ) {
            grants.push(grant);
        }
    }
    grants
}

/// Merges synthetic builtin grants into a loaded trust set for transports
/// that carry no stored grant.
pub(crate) fn merge_builtin_auto_follow(
    trust: &McpServerTrust,
    workspace: WorkspaceIdentity,
) -> McpServerTrust {
    let mut grants = trust.grants().to_vec();
    for grant in builtin_auto_follow_grants(workspace) {
        let stored = grants.iter().any(|existing| {
            existing.server == "ee" && existing.transport_identity == grant.transport_identity
        });
        if !stored {
            grants.push(grant);
        }
    }
    McpServerTrust::new(grants)
}

/// Operation category produced by the approval path for one write tool.
/// Most write tools normalize to `WriteModify`; filesystem mutations keep
/// their distinct create/delete categories.
fn write_tool_category(tool: &str) -> TrustCategory {
    match tool {
        "ee_create_directory" | "ee_copy_path" => TrustCategory::WriteCreate,
        "ee_delete_path" => TrustCategory::Delete,
        _ => TrustCategory::WriteModify,
    }
}

/// Pinned terminal-execution tools for the explicit execute opt-in.
///
/// Only built-in terminal execute tools qualify (`ee_terminal_create` and
/// `ee_terminal_open`). Shell wrappers and external cwd stay outside because
/// the app still validates the command shape before either offering or
/// applying execution trust.
#[cfg(test)]
pub(crate) fn pinned_execution_tools(transport: ee_mcp::ToolTransport) -> Vec<McpServerToolGrant> {
    ["ee_terminal_create", "ee_terminal_open"]
        .into_iter()
        .filter_map(|tool| {
            let governance = ee_mcp::governance(tool)?;
            (governance.side_effect == ee_mcp::SideEffectClass::Execute
                && governance.transports.contains(&transport))
            .then(|| McpServerToolGrant {
                tool: tool.to_string(),
                category: TrustCategory::Execute,
                tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
                unrestricted: false,
                schema_digest: None,
            })
        })
        .collect()
}

/// Pinned terminal-execution tools that accept arbitrary shell command text.
/// Only built-in terminal execute tools qualify; the host still requires an
/// explicit workspace-local grant, a non-read-only mode, and the terminal
/// sandbox.
#[cfg(test)]
pub(crate) fn pinned_unrestricted_execution_tools(
    transport: ee_mcp::ToolTransport,
) -> Vec<McpServerToolGrant> {
    pinned_execution_tools(transport)
        .into_iter()
        .map(|mut tool| {
            tool.unrestricted = true;
            tool
        })
        .collect()
}

/// Stable rule id for a newly created server grant (`mcp_server_…`).
pub(crate) fn generate_mcp_server_grant_id() -> String {
    format!("mcp_server_{:016x}", rand::random::<u64>())
}

fn current_granted_at() -> String {
    let now: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
    now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// RFC3339 UTC grant timestamp used by the CLI and approval candidate.
pub(crate) fn granted_at_now() -> String {
    current_granted_at()
}

pub(crate) fn validate_server(server: &str) -> Result<(), String> {
    if server.is_empty() || server.len() > 160 {
        return Err("mcp server name must be 1 to 160 bytes".to_string());
    }
    if server.chars().any(|character| character.is_control()) {
        return Err("mcp server name contains control characters".to_string());
    }
    Ok(())
}

pub(crate) fn validate_transport_identity(transport_identity: &str) -> Result<(), String> {
    if transport_identity.is_empty() || transport_identity.len() > 256 {
        return Err("mcp transport identity must be 1 to 256 bytes".to_string());
    }
    if transport_identity.chars().any(|character| character.is_control()) {
        return Err("mcp transport identity contains control characters".to_string());
    }
    Ok(())
}

pub(crate) fn validate_granted_at(granted_at: &str) -> Result<(), String> {
    if granted_at.is_empty() || granted_at.len() > 64 {
        return Err("mcp grant timestamp must be 1 to 64 bytes".to_string());
    }
    if granted_at.chars().any(|character| character.is_control()) {
        return Err("mcp grant timestamp contains control characters".to_string());
    }
    Ok(())
}

#[cfg(test)]
#[path = "mcp_server_trust_tests.rs"]
mod tests;
