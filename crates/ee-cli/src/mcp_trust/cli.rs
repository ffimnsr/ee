//! `ee do trust mcp grant|tools|revoke|status` command bodies.
//!
//! Built-in `ee` grants keep their application-owned manifest behavior.
//! External servers are discovered first, then pinned by exact advertised tool
//! name, input-schema digest, and category. `--all-tools` is the only
//! whole-server option and still pins the exact advertised list.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use crate::args::McpTrustTransport;
use crate::policy::{
    McpGrantOrigin, McpServerGrant, McpServerToolGrant, TrustCategory,
    generate_mcp_server_grant_id, pinned_server_tools,
};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

use super::McpTrustStore;
use super::discovery::{self, DiscoveredTool};

/// Store schema version for external per-tool pins. The canonical schema
/// digest is the authority; the numeric version keeps the shared stored shape.
const EXTERNAL_TOOL_SCHEMA_VERSION: u64 = 1;

/// One external server's trust state compared against its live tool list.
pub(crate) struct ExternalTrustReport {
    pub server: String,
    pub transport: String,
    pub fingerprint: String,
    pub trusted: bool,
    pub transport_matches: bool,
    pub pinned_manifest: Option<String>,
    pub pinned_tools: usize,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl ExternalTrustReport {
    /// Secret-free display lines for the TUI and CLI.
    pub(crate) fn lines(&self) -> Vec<String> {
        let manifest = self
            .pinned_manifest
            .as_ref()
            .map(|digest| format!(" manifest={digest}"))
            .unwrap_or_default();
        let mut lines = vec![format!(
            "mcp {}: transport={} fingerprint={} trusted={} transport-matches={} pins={}{}",
            self.server,
            self.transport,
            self.fingerprint,
            self.trusted,
            self.transport_matches,
            self.pinned_tools,
            manifest,
        )];
        if !self.added.is_empty() {
            lines
                .push(format!("  new tools (untrusted until re-grant): {}", self.added.join(", ")));
        }
        if !self.removed.is_empty() {
            lines.push(format!("  removed tools (pins become inert): {}", self.removed.join(", ")));
        }
        if !self.changed.is_empty() {
            lines.push(format!("  schema drift (pins become inert): {}", self.changed.join(", ")));
        }
        if !self.removed.is_empty() || !self.changed.is_empty() || !self.transport_matches {
            lines.push(String::from(
                "  re-trust to replace the pins: `ee do trust mcp grant --server <SERVER> --all-tools` or `:agents_mcp trust <SERVER>`",
            ));
        }
        lines
    }
}

/// Compares the pinned tool digests with the live advertised list.
fn external_tool_diff(
    pinned: &BTreeMap<&str, &str>,
    live: &BTreeMap<&str, &str>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let added = live
        .keys()
        .filter(|name| !pinned.contains_key(**name))
        .map(|name| (*name).to_string())
        .collect();
    let removed = pinned
        .keys()
        .filter(|name| !live.contains_key(**name))
        .map(|name| (*name).to_string())
        .collect();
    let changed = live
        .iter()
        .filter(|(name, digest)| pinned.get(**name).is_some_and(|pinned| pinned != *digest))
        .map(|(name, _)| (*name).to_string())
        .collect();
    (added, removed, changed)
}

/// Inspects one configured external server against its stored grant.
pub(crate) fn inspect_external_server(
    workspace: &Path,
    server: &str,
) -> Result<ExternalTrustReport, String> {
    let discovered = discovery::discover_server(workspace, server)?;
    let store = McpTrustStore::default_for(workspace).map_err(|error| error.to_string())?;
    let trust = store.load().map_err(|error| error.to_string())?;
    let grant = trust.grants().iter().find(|grant| grant.server == server);
    let pinned: BTreeMap<&str, &str> = grant
        .map(|grant| {
            grant
                .tools
                .iter()
                .map(|pin| (pin.tool.as_str(), pin.schema_digest.as_deref().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    let live: BTreeMap<&str, &str> = discovered
        .tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool.schema_digest.as_str()))
        .collect();
    let (added, removed, changed) = external_tool_diff(&pinned, &live);
    Ok(ExternalTrustReport {
        server: discovered.id,
        transport: discovered.transport.as_str().to_string(),
        fingerprint: discovered.transport_identity.clone(),
        trusted: grant.is_some(),
        transport_matches: grant
            .is_some_and(|grant| grant.transport_identity == discovered.transport_identity),
        pinned_manifest: grant.and_then(|grant| grant.manifest_digest.clone()),
        pinned_tools: grant.map_or(0, McpServerGrant::tool_count),
        added,
        removed,
        changed,
    })
}

/// Re-pins every currently advertised tool of one trusted external server.
pub(crate) fn trust_external_server(
    workspace: &Path,
    server: &str,
) -> Result<ExternalTrustReport, String> {
    require_trusted_workspace(workspace).map_err(|error| error.to_string())?;
    let discovered = discovery::discover_server(workspace, server)?;
    let tiers = TierSelections { read: &[], create: &[], write: &[], delete: &[], execute: &[] };
    let mut pins = build_external_pins(&discovered.tools, true, &tiers)?;
    let manifest = manifest_digest(&pins)?;
    let store = McpTrustStore::default_for(workspace).map_err(|error| error.to_string())?;
    let existing = store.load().map_err(|error| error.to_string())?;
    let id = existing
        .find(server, &discovered.transport_identity)
        .map(|grant| grant.id.clone())
        .unwrap_or_else(generate_mcp_server_grant_id);
    let mut grant = McpServerGrant::new_external(
        id,
        *store.workspace(),
        server.to_string(),
        discovered.transport_identity.clone(),
        crate::policy::mcp_server_trust::granted_at_now(),
        std::mem::take(&mut pins),
        manifest,
    )?;
    if let Some(existing) = existing.find(server, &discovered.transport_identity) {
        grant.preserve_execute_pins(existing);
    }
    grant.refresh_manifest_digest()?;
    store.add_grant(grant).map_err(|error| error.to_string())?;
    inspect_external_server(workspace, server)
}

#[derive(Clone, Copy)]
pub(crate) struct GrantOptions<'a> {
    pub server: &'a str,
    pub transport: McpTrustTransport,
    pub all_tools: bool,
    pub read: &'a [String],
    pub create: &'a [String],
    pub write: &'a [String],
    pub delete: &'a [String],
    pub execute_tool: &'a [String],
}

pub(crate) fn cmd_mcp_trust_grant(options: &GrantOptions<'_>) -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    require_trusted_workspace(&workspace)?;
    if options.server == "ee" {
        return grant_builtin(options, &workspace);
    }
    grant_external(options, &workspace)
}

fn grant_builtin(options: &GrantOptions<'_>, workspace: &Path) -> io::Result<()> {
    if options.transport == McpTrustTransport::StreamableHttp {
        return Err(io::Error::other(
            "the built-in ee MCP server is not streamable HTTP; use --transport stdio, acp, or all",
        ));
    }
    if !options.read.is_empty()
        || !options.create.is_empty()
        || !options.write.is_empty()
        || !options.delete.is_empty()
        || !options.execute_tool.is_empty()
    {
        return Err(io::Error::other(
            "--read/--create/--write/--delete/--execute-tool are external-server flags; the built-in ee grant uses its application-owned manifest",
        ));
    }
    if options.all_tools {
        return Err(io::Error::other(
            "--all-tools is an external-server flag; the built-in ee grant uses its application-owned manifest",
        ));
    }
    let server = options.server;
    let store = McpTrustStore::default_for(workspace).map_err(io::Error::other)?;
    let existing = store.load().map_err(io::Error::other)?;
    for tool_transport in options.transport.selected() {
        let identity = transport_identity(tool_transport);
        let id = existing
            .find(server, identity)
            .map(|grant| grant.id.clone())
            .unwrap_or_else(generate_mcp_server_grant_id);
        let tools = builtin_grant_tools(tool_transport);
        let grant = McpServerGrant::new(
            id,
            *store.workspace(),
            server.to_string(),
            identity.to_string(),
            crate::policy::mcp_server_trust::granted_at_now(),
            tools,
        )
        .map_err(io::Error::other)?;
        store.add_grant(grant).map_err(io::Error::other)?;
        println!(
            "mcp server trust granted: server={server} transport={identity} tools={}",
            pinned_server_tools(tool_transport).len()
        );
    }
    println!("host-local store: {}", store.path().display());
    println!(
        "terminal execution is a separate authority: use `ee do trust terminal grant` or `--unrestricted`"
    );
    Ok(())
}

fn grant_external(options: &GrantOptions<'_>, workspace: &Path) -> io::Result<()> {
    let server = options.server;
    let discovered = discovery::discover_server(workspace, server).map_err(io::Error::other)?;
    check_external_flags(options, discovered.transport).map_err(io::Error::other)?;
    let tiers = TierSelections {
        read: options.read,
        create: options.create,
        write: options.write,
        delete: options.delete,
        execute: options.execute_tool,
    };
    let mut pins = build_external_pins(&discovered.tools, options.all_tools, &tiers)
        .map_err(io::Error::other)?;
    let manifest = manifest_digest(&pins)
        .map_err(|error| io::Error::other(format!("invalid pins: {error}")))?;

    let store = McpTrustStore::default_for(workspace).map_err(io::Error::other)?;
    let existing = store.load().map_err(io::Error::other)?;
    let id = existing
        .find(server, &discovered.transport_identity)
        .map(|grant| grant.id.clone())
        .unwrap_or_else(generate_mcp_server_grant_id);
    let mut grant = McpServerGrant::new_external(
        id,
        *store.workspace(),
        server.to_string(),
        discovered.transport_identity.clone(),
        crate::policy::mcp_server_trust::granted_at_now(),
        std::mem::take(&mut pins),
        manifest.clone(),
    )
    .map_err(io::Error::other)?;
    if let Some(existing) = existing.find(server, &discovered.transport_identity) {
        grant.preserve_execute_pins(existing);
    }
    grant.refresh_manifest_digest().map_err(io::Error::other)?;
    let manifest = grant.manifest_digest.clone().unwrap_or_default();

    println!("external mcp server: {server}");
    println!("transport: {}", discovered.transport.as_str());
    println!("fingerprint: {}", discovered.transport_identity);
    for pin in &grant.tools {
        println!(
            "pin: {} category={} schema={}",
            pin.tool,
            pin.category.as_str(),
            pin.schema_digest.as_deref().unwrap_or("none")
        );
    }
    store.add_grant(grant.clone()).map_err(io::Error::other)?;
    println!("manifest: {manifest}");
    println!(
        "mcp server trust granted: server={server} origin=external transport={} tools={}",
        discovered.transport_identity,
        grant.tool_count()
    );
    println!("host-local store: {}", store.path().display());
    if options.all_tools {
        println!(
            "warning: whole-server trust (--all-tools) pins the {} advertised tool(s) only; new tools, schema changes, or transport changes never inherit trust, and trust is not a sandbox",
            grant.tool_count()
        );
    }
    Ok(())
}

pub(crate) fn cmd_mcp_trust_tools(server: &str, json: bool) -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    if server == "ee" {
        let message = "the built-in ee MCP server is application-owned; its pinned tools are documented in `docs/MCP_TOOLS.md` and listed per session by the `ee_tools_manifest` tool";
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "server": "ee",
                    "origin": "builtin",
                    "message": message,
                })
            );
        } else {
            println!("server: ee");
            println!("origin: builtin");
            println!("{message}");
        }
        return Ok(());
    }
    require_trusted_workspace(&workspace)?;
    let discovered = discovery::discover_server(&workspace, server).map_err(io::Error::other)?;
    if json {
        let view = serde_json::json!({
            "server": discovered.id,
            "origin": "external",
            "transport": discovered.transport.as_str(),
            "transport_identity": discovered.transport_identity,
            "tools": discovered.tools,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&view)
                .map_err(|error| io::Error::other(format!("cannot render tools json: {error}")))?
        );
    } else {
        println!("server: {}", discovered.id);
        println!("origin: external");
        println!("transport: {}", discovered.transport.as_str());
        println!("fingerprint: {}", discovered.transport_identity);
        for tool in &discovered.tools {
            println!(
                "tool: {} digest={} readOnlyHint={} destructiveHint={} idempotentHint={} openWorldHint={}",
                tool.name,
                tool.schema_digest,
                optional_hint(tool.annotations.read_only_hint),
                optional_hint(tool.annotations.destructive_hint),
                optional_hint(tool.annotations.idempotent_hint),
                optional_hint(tool.annotations.open_world_hint),
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_mcp_trust_revoke(server: &str, transport: McpTrustTransport) -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    let store = McpTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    if server != "ee" {
        let removed = if transport == McpTrustTransport::All {
            store.revoke(server, None).map_err(io::Error::other)?
        } else {
            let prefix = match transport {
                McpTrustTransport::Stdio => "external-stdio:",
                McpTrustTransport::StreamableHttp => "external-http:",
                McpTrustTransport::Acp | McpTrustTransport::All => {
                    println!("mcp server trust revoked: server={server} grants=0");
                    return Ok(());
                }
            };
            let identities = store
                .load()
                .map_err(io::Error::other)?
                .grants()
                .iter()
                .filter(|grant| {
                    grant.server == server && grant.transport_identity.starts_with(prefix)
                })
                .map(|grant| grant.transport_identity.clone())
                .collect::<Vec<_>>();
            let mut removed = 0;
            for identity in identities {
                removed += store.revoke(server, Some(&identity)).map_err(io::Error::other)?;
            }
            removed
        };
        println!("mcp server trust revoked: server={server} grants={removed}");
        return Ok(());
    }
    let mut removed = 0usize;
    for tool_transport in transport.selected() {
        removed += store
            .revoke(server, Some(transport_identity(tool_transport)))
            .map_err(io::Error::other)?;
    }
    println!("mcp server trust revoked: server={server} grants={removed}");
    Ok(())
}

pub(crate) fn cmd_mcp_trust_status(server: Option<&str>) -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    let decision = WorkspaceTrustStore::default_for(&workspace)
        .map_err(io::Error::other)?
        .decision()
        .map_err(io::Error::other)?;
    let store = McpTrustStore::default_for(&workspace).map_err(io::Error::other)?;
    let trust = store.load().map_err(io::Error::other)?;
    let label = match decision {
        Some(WorkspaceTrustDecision::Trusted) => "trusted",
        Some(WorkspaceTrustDecision::Untrusted) => "untrusted",
        None => "undecided",
    };
    println!("workspace: {}", workspace.display());
    println!("workspace trust: {label}");
    println!("mcp trust: {} grant(s)", trust.grants().len());
    for grant in trust.grants() {
        if server.is_some_and(|filter| filter != grant.server) {
            continue;
        }
        println!(
            "  {} server={} origin={} transport={} tools={} execute={} unrestricted={} granted_at={}",
            grant.id,
            grant.server,
            grant.origin.as_str(),
            grant.transport_identity,
            grant.tool_count(),
            grant.includes_execution(),
            grant.includes_unrestricted_execution(),
            grant.granted_at
        );
        for line in grant_detail_lines(grant) {
            println!("{line}");
        }
    }
    println!("host-local store: {}", store.path().display());
    if decision != Some(WorkspaceTrustDecision::Trusted) {
        println!(
            "server grants are inert until the workspace is trusted (`ee do trust workspace grant`)"
        );
    }
    Ok(())
}

struct TierSelections<'a> {
    read: &'a [String],
    create: &'a [String],
    write: &'a [String],
    delete: &'a [String],
    execute: &'a [String],
}

fn check_external_flags(
    options: &GrantOptions<'_>,
    discovered: discovery::ExternalTransportKind,
) -> Result<(), String> {
    let requested = match options.transport {
        McpTrustTransport::All => return Ok(()),
        McpTrustTransport::Stdio => discovery::ExternalTransportKind::Stdio,
        McpTrustTransport::StreamableHttp => discovery::ExternalTransportKind::StreamableHttp,
        McpTrustTransport::Acp => {
            return Err(String::from(
                "external MCP servers are stdio or streamable HTTP; ACP trust applies to the built-in ee server",
            ));
        }
    };
    if requested != discovered {
        return Err(format!(
            "configured transport is {}; use --transport {} or --transport all",
            discovered.as_str(),
            discovered.as_str()
        ));
    }
    Ok(())
}

fn builtin_grant_tools(transport: ee_mcp::ToolTransport) -> Vec<McpServerToolGrant> {
    let mut tools = pinned_server_tools(transport);
    tools.sort_by(|left, right| left.tool.cmp(&right.tool));
    tools.dedup_by(|left, right| left.tool == right.tool);
    tools
}

fn build_external_pins(
    tools: &[DiscoveredTool],
    all_tools: bool,
    tiers: &TierSelections<'_>,
) -> Result<Vec<McpServerToolGrant>, String> {
    if tools.is_empty() {
        return Err("mcp server advertises no tools; nothing can be pinned".to_string());
    }
    let by_name: BTreeMap<&str, &DiscoveredTool> =
        tools.iter().map(|tool| (tool.name.as_str(), tool)).collect();

    let mut assignments: BTreeMap<&str, TrustCategory> = BTreeMap::new();
    for (names, category, label) in [
        (tiers.read, TrustCategory::Read, "read"),
        (tiers.create, TrustCategory::WriteCreate, "create"),
        (tiers.write, TrustCategory::WriteModify, "write"),
        (tiers.delete, TrustCategory::Delete, "delete"),
        (tiers.execute, TrustCategory::Execute, "execute"),
    ] {
        let mut seen = BTreeSet::new();
        for name in names {
            if !seen.insert(name.as_str()) {
                return Err(format!("duplicate --{label} tool {name:?}"));
            }
            if assignments.insert(name.as_str(), category).is_some() {
                return Err(format!("tool {name:?} is assigned to more than one category"));
            }
            if !by_name.contains_key(name.as_str()) {
                return Err(unknown_tool_error(name, tools));
            }
        }
    }

    if all_tools {
        if !tiers.create.is_empty()
            || !tiers.write.is_empty()
            || !tiers.delete.is_empty()
            || !tiers.execute.is_empty()
        {
            return Err(
                "--all-tools cannot be combined with --create/--write/--delete/--execute-tool"
                    .to_string(),
            );
        }
        return Ok(tools
            .iter()
            .map(|tool| {
                let category = if assignments.get(tool.name.as_str()) == Some(&TrustCategory::Read)
                {
                    TrustCategory::Read
                } else {
                    TrustCategory::Any
                };
                external_pin(tool, category)
            })
            .collect());
    }

    if assignments.is_empty() {
        let available =
            tools.iter().take(16).map(|tool| tool.name.as_str()).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "no tools selected; run `ee do trust mcp tools --server <SERVER>` and pass --read/--create/--write/--delete/--execute-tool, or --all-tools. Advertised tools: {available}"
        ));
    }

    Ok(assignments
        .into_iter()
        .map(|(name, category)| external_pin(by_name[name], category))
        .collect())
}

fn external_pin(tool: &DiscoveredTool, category: TrustCategory) -> McpServerToolGrant {
    McpServerToolGrant {
        tool: tool.name.clone(),
        category,
        tool_schema_version: EXTERNAL_TOOL_SCHEMA_VERSION,
        unrestricted: false,
        schema_digest: Some(tool.schema_digest.clone()),
    }
}

fn manifest_digest(pins: &[McpServerToolGrant]) -> Result<String, String> {
    let entries = pins
        .iter()
        .map(|pin| ee_mcp::trust::ManifestEntry {
            name: pin.tool.as_str(),
            schema_digest: pin.schema_digest.as_deref().unwrap_or_default(),
            category: pin.category.as_str(),
        })
        .collect::<Vec<_>>();
    ee_mcp::trust::manifest_digest(&entries)
}

fn unknown_tool_error(name: &str, tools: &[DiscoveredTool]) -> String {
    let mut ranked = tools
        .iter()
        .map(|tool| (edit_distance(name, &tool.name), tool.name.as_str()))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(right.1)));
    let closest = ranked.into_iter().take(5).map(|(_, name)| name).collect::<Vec<_>>().join(", ");
    format!("unknown mcp tool {name:?}; closest advertised tools: {closest}")
}

fn edit_distance(left: &str, right: &str) -> usize {
    let left = left.chars().take(160).collect::<Vec<_>>();
    let right = right.chars().take(160).collect::<Vec<_>>();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (row, left_char) in left.iter().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != right_char);
            current[column + 1] =
                substitution.min(previous[column + 1] + 1).min(current[column] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn optional_hint(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unset",
    }
}

/// Status detail lines. Builtin grants keep the pre-existing single tool-list
/// line; external grants add transport kind, manifest digest, and exact pins.
fn grant_detail_lines(grant: &McpServerGrant) -> Vec<String> {
    if grant.origin != McpGrantOrigin::External {
        return vec![format!(
            "    tools: {}",
            grant.tools.iter().map(|tool| tool.tool.as_str()).collect::<Vec<_>>().join(", ")
        )];
    }
    let mut lines = vec![
        format!("    transport_kind: {}", transport_kind_label(&grant.transport_identity)),
        format!("    manifest: {}", grant.manifest_digest.as_deref().unwrap_or("none")),
    ];
    for tool in &grant.tools {
        lines.push(format!(
            "      tool: {} category={} schema={}",
            tool.tool,
            tool.category.as_str(),
            tool.schema_digest.as_deref().unwrap_or("none")
        ));
    }
    lines
}

fn transport_kind_label(transport_identity: &str) -> &'static str {
    if transport_identity.starts_with("external-stdio:") {
        "stdio"
    } else if transport_identity.starts_with("external-http:") {
        "streamable_http"
    } else {
        "builtin"
    }
}

fn require_trusted_workspace(workspace: &Path) -> io::Result<()> {
    let decision = WorkspaceTrustStore::default_for(workspace)
        .map_err(io::Error::other)?
        .decision()
        .map_err(io::Error::other)?;
    check_trusted_decision(decision).map_err(io::Error::other)
}

fn check_trusted_decision(decision: Option<WorkspaceTrustDecision>) -> Result<(), String> {
    match decision {
        Some(WorkspaceTrustDecision::Trusted) => Ok(()),
        Some(WorkspaceTrustDecision::Untrusted) => Err(
            "workspace is untrusted; run `ee do trust workspace grant` before granting MCP server trust"
                .to_string(),
        ),
        None => Err(
            "workspace trust is undecided; run `ee do trust workspace grant` before granting MCP server trust"
                .to_string(),
        ),
    }
}

fn transport_identity(transport: ee_mcp::ToolTransport) -> &'static str {
    match transport {
        ee_mcp::ToolTransport::Stdio => "stdio:ee --mcp-proxy",
        ee_mcp::ToolTransport::Acp => "acp:ee",
    }
}

impl McpTrustTransport {
    pub(crate) fn selected(self) -> Vec<ee_mcp::ToolTransport> {
        match self {
            Self::Stdio => vec![ee_mcp::ToolTransport::Stdio],
            Self::Acp => vec![ee_mcp::ToolTransport::Acp],
            Self::All => vec![ee_mcp::ToolTransport::Stdio, ee_mcp::ToolTransport::Acp],
            Self::StreamableHttp => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<DiscoveredTool> {
        ["query_graph", "save_note", "run_command"]
            .into_iter()
            .map(|name| DiscoveredTool {
                name: name.to_string(),
                description: None,
                schema_digest: ee_mcp::trust::tool_schema_digest(&serde_json::json!({
                    "type": "object",
                })),
                annotations: discovery::ToolAnnotationsInfo::default(),
            })
            .collect()
    }

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn external_tool_diff_reports_additions_removals_and_schema_changes() {
        let pinned: BTreeMap<&str, &str> =
            [("keep", "sha256:a"), ("gone", "sha256:b"), ("drift", "sha256:c")]
                .into_iter()
                .collect();
        let live: BTreeMap<&str, &str> =
            [("keep", "sha256:a"), ("drift", "sha256:d"), ("new", "sha256:e")]
                .into_iter()
                .collect();
        let (added, removed, changed) = external_tool_diff(&pinned, &live);
        assert_eq!(added, vec!["new"]);
        assert_eq!(removed, vec!["gone"]);
        assert_eq!(changed, vec!["drift"]);
    }

    #[test]
    fn external_trust_report_lines_name_drift_and_retrust_command() {
        let report = ExternalTrustReport {
            server: "atlas".to_string(),
            transport: "stdio".to_string(),
            fingerprint: "external-stdio:sha256:aa".to_string(),
            trusted: true,
            transport_matches: false,
            pinned_manifest: Some("sha256:manifest".to_string()),
            pinned_tools: 2,
            added: vec!["new".to_string()],
            removed: vec!["gone".to_string()],
            changed: vec!["drift".to_string()],
        };
        let lines = report.lines();
        assert!(lines[0].contains("mcp atlas:"), "{lines:?}");
        assert!(lines[0].contains("pins=2"), "{lines:?}");
        assert!(lines[0].contains("manifest=sha256:manifest"), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("new tools") && line.contains("new")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("removed tools") && line.contains("gone")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("schema drift") && line.contains("drift")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line.contains("re-trust")), "{lines:?}");
    }

    #[test]
    fn all_tools_pins_every_tool_as_any_and_read_overrides_exact_names() {
        let read = names(&["query_graph"]);
        let empty = Vec::new();
        let tiers = TierSelections {
            read: &read,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute: &empty,
        };
        let pins = build_external_pins(&tools(), true, &tiers).unwrap();
        let by_name =
            pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
        assert_eq!(by_name["query_graph"], TrustCategory::Read);
        assert_eq!(by_name["save_note"], TrustCategory::Any);
        assert_eq!(by_name["run_command"], TrustCategory::Any);
        assert!(pins.iter().all(|pin| pin.schema_digest.is_some()));
    }

    #[test]
    fn tier_lists_pin_exact_categories_and_reject_duplicates() {
        let read = names(&["query_graph"]);
        let create = names(&["save_note"]);
        let write = names(&["save_note"]);
        let delete = Vec::new();
        let execute = names(&["run_command"]);
        let tiers = TierSelections {
            read: &read,
            create: &create,
            write: &write,
            delete: &delete,
            execute: &execute,
        };
        let error = build_external_pins(&tools(), false, &tiers).unwrap_err();
        assert!(error.contains("more than one category"), "{error}");

        let write = Vec::new();
        let duplicate = names(&["query_graph", "query_graph"]);
        let tiers = TierSelections {
            read: &duplicate,
            create: &empty(),
            write: &write,
            delete: &empty(),
            execute: &empty(),
        };
        assert!(build_external_pins(&tools(), false, &tiers).is_err());

        let tiers = TierSelections {
            read: &read,
            create: &create,
            write: &empty(),
            delete: &empty(),
            execute: &execute,
        };
        let pins = build_external_pins(&tools(), false, &tiers).unwrap();
        let by_name =
            pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
        assert_eq!(by_name["query_graph"], TrustCategory::Read);
        assert_eq!(by_name["save_note"], TrustCategory::WriteCreate);
        assert_eq!(by_name["run_command"], TrustCategory::Execute);
    }

    #[test]
    fn empty_and_all_tools_conflicting_selections_fail_closed() {
        let empty = empty();
        let tiers = TierSelections {
            read: &empty,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute: &empty,
        };
        let error = build_external_pins(&tools(), false, &tiers).unwrap_err();
        assert!(error.contains("no tools selected"), "{error}");
        assert!(error.contains("Advertised tools: query_graph"), "{error}");

        let write = names(&["save_note"]);
        let tiers = TierSelections {
            read: &empty,
            create: &empty,
            write: &write,
            delete: &empty,
            execute: &empty,
        };
        assert!(build_external_pins(&tools(), true, &tiers).is_err());
    }

    #[test]
    fn unknown_tools_report_closest_advertised_names() {
        let empty = empty();
        let read = names(&["qurey_graph"]);
        let tiers = TierSelections {
            read: &read,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute: &empty,
        };
        let error = build_external_pins(&tools(), false, &tiers).unwrap_err();
        assert!(error.contains("closest advertised tools: query_graph"), "{error}");
    }

    #[test]
    fn display_annotations_never_drive_categories() {
        let mut tool = tools().into_iter().find(|tool| tool.name == "save_note").unwrap();
        tool.annotations.read_only_hint = Some(true);
        tool.annotations.destructive_hint = Some(false);
        let create = names(&["save_note"]);
        let empty = empty();
        let tiers = TierSelections {
            read: &empty,
            create: &create,
            write: &empty,
            delete: &empty,
            execute: &empty,
        };
        let pins = build_external_pins(std::slice::from_ref(&tool), false, &tiers).unwrap();
        assert_eq!(pins[0].category, TrustCategory::WriteCreate);
        let pins = build_external_pins(
            std::slice::from_ref(&tool),
            true,
            &TierSelections {
                read: &empty,
                create: &empty,
                write: &empty,
                delete: &empty,
                execute: &empty,
            },
        )
        .unwrap();
        assert_eq!(pins[0].category, TrustCategory::Any, "readOnlyHint never upgrades trust");
    }

    #[test]
    fn external_grants_reject_transport_flag() {
        let empty = empty();
        let options = GrantOptions {
            server: "atlas",
            transport: McpTrustTransport::Acp,
            all_tools: false,
            read: &empty,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute_tool: &empty,
        };
        assert!(
            check_external_flags(&options, discovery::ExternalTransportKind::Stdio)
                .unwrap_err()
                .contains("ACP")
        );

        let options = GrantOptions { transport: McpTrustTransport::All, ..options };
        assert!(check_external_flags(&options, discovery::ExternalTransportKind::Stdio).is_ok());
        let stdio = GrantOptions { transport: McpTrustTransport::Stdio, ..options };
        assert!(check_external_flags(&stdio, discovery::ExternalTransportKind::Stdio).is_ok());
        let http = GrantOptions { transport: McpTrustTransport::StreamableHttp, ..options };
        assert!(
            check_external_flags(&http, discovery::ExternalTransportKind::StreamableHttp).is_ok()
        );
        assert!(check_external_flags(&http, discovery::ExternalTransportKind::Stdio).is_err());
    }

    #[test]
    fn builtin_grant_tools_match_the_application_manifest() {
        for transport in [ee_mcp::ToolTransport::Stdio, ee_mcp::ToolTransport::Acp] {
            let tools = builtin_grant_tools(transport);
            assert_eq!(tools, pinned_server_tools(transport));
            assert!(
                tools.iter().all(|tool| tool.category != TrustCategory::Execute),
                "terminal execution is granted only through `ee do trust terminal`"
            );
        }
    }

    #[test]
    fn status_detail_reports_external_transport_manifest_and_pins() {
        let read = names(&["query_graph"]);
        let create = names(&["save_note"]);
        let empty = empty();
        let pins = build_external_pins(
            &tools(),
            false,
            &TierSelections {
                read: &read,
                create: &create,
                write: &empty,
                delete: &empty,
                execute: &empty,
            },
        )
        .unwrap();
        let entries = pins
            .iter()
            .map(|pin| ee_mcp::trust::ManifestEntry {
                name: pin.tool.as_str(),
                schema_digest: pin.schema_digest.as_deref().unwrap_or_default(),
                category: pin.category.as_str(),
            })
            .collect::<Vec<_>>();
        let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        let grant = McpServerGrant::new_external(
            "mcp_server_atlas".to_string(),
            crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
            "atlas".to_string(),
            "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_string(),
            "2026-11-26T00:00:00Z".to_string(),
            pins,
            manifest.clone(),
        )
        .unwrap();
        let lines = grant_detail_lines(&grant);
        assert!(lines.iter().any(|line| line == "    transport_kind: stdio"), "{lines:?}");
        assert!(lines.iter().any(|line| line == &format!("    manifest: {manifest}")), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|line| { line.contains("tool: query_graph category=read schema=sha256:") }),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| {
                line.contains("tool: save_note category=write_create schema=sha256:")
            }),
            "{lines:?}"
        );
    }

    #[test]
    fn status_detail_keeps_builtin_tool_list_shape() {
        let grant = McpServerGrant::new(
            "mcp_server_builtin".to_string(),
            crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
            "ee".to_string(),
            "stdio:ee --mcp-proxy".to_string(),
            "2026-11-26T00:00:00Z".to_string(),
            pinned_server_tools(ee_mcp::ToolTransport::Stdio),
        )
        .unwrap();
        let lines = grant_detail_lines(&grant);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("    tools: "), "{lines:?}");
    }

    #[test]
    fn untrusted_or_undecided_workspace_blocks_grants() {
        assert!(check_trusted_decision(Some(WorkspaceTrustDecision::Trusted)).is_ok());
        assert!(check_trusted_decision(Some(WorkspaceTrustDecision::Untrusted)).is_err());
        assert!(check_trusted_decision(None).is_err());
    }

    fn empty() -> Vec<String> {
        Vec::new()
    }
}
