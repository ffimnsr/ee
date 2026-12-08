//! `ee agent mcp trust|revoke|inspect` command bodies backed by `ee trust` status.
//!
//! Built-in `ee` grants keep their application-owned manifest behavior.
//! External servers are discovered first, then pinned by exact advertised tool
//! name, input-schema digest, and category. Bare `trust` / `--all-tools` pins
//! the exact advertised list with annotation-derived classes; explicit tier
//! flags override named tools, and `--unrestricted` skips schema pins.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use crate::args::McpTrustTransport;
use crate::policy::{
    McpGrantOrigin, McpServerGrant, McpServerToolGrant, TrustCategory,
    generate_mcp_server_grant_id, pinned_server_tools,
};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};
use ee_mcp::trust::ExternalTrustMode;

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
    pub mode: ExternalTrustMode,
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
            "mcp {}: transport={} fingerprint={} trusted={} transport-matches={} mode={} pins={}{}",
            self.server,
            self.transport,
            self.fingerprint,
            self.trusted,
            self.transport_matches,
            self.mode.as_str(),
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
        if self.mode == ExternalTrustMode::Pinned
            && (!self.removed.is_empty() || !self.changed.is_empty() || !self.transport_matches)
        {
            lines.push(String::from(
                "  re-trust to replace the pins: `ee agent mcp trust <SERVER> --all-tools` or `/mcp trust <SERVER>`",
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
    let mode = grant.map_or(ExternalTrustMode::Pinned, |grant| grant.trust_mode);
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
    let (added, removed, changed) = if mode == ExternalTrustMode::Unrestricted {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        external_tool_diff(&pinned, &live)
    };
    Ok(ExternalTrustReport {
        server: discovered.id,
        transport: discovered.transport.as_str().to_string(),
        fingerprint: discovered.transport_identity.clone(),
        trusted: grant.is_some(),
        transport_matches: grant
            .is_some_and(|grant| grant.transport_identity == discovered.transport_identity),
        mode,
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
    let tiers = TierSelections { read: &[], create: &[], write: &[], delete: &[], execute: &[] };
    write_external_grant(workspace, server, ExternalTrustMode::Pinned, true, &tiers)
}

/// Grants annotation-driven unrestricted trust for one external server.
pub(crate) fn trust_external_server_unrestricted(
    workspace: &Path,
    server: &str,
) -> Result<ExternalTrustReport, String> {
    let tiers = TierSelections { read: &[], create: &[], write: &[], delete: &[], execute: &[] };
    write_external_grant(workspace, server, ExternalTrustMode::Unrestricted, false, &tiers)
}

fn write_external_grant(
    workspace: &Path,
    server: &str,
    mode: ExternalTrustMode,
    all_tools: bool,
    tiers: &TierSelections<'_>,
) -> Result<ExternalTrustReport, String> {
    require_trusted_workspace(workspace).map_err(|error| error.to_string())?;
    let discovered = discovery::discover_server(workspace, server)?;
    let mut pins = if mode == ExternalTrustMode::Unrestricted && tiers.is_empty() {
        Vec::new()
    } else {
        build_external_pins(&discovered.tools, all_tools, tiers)?
    };
    let manifest = manifest_digest(&pins)?;
    let store = McpTrustStore::default_for(workspace).map_err(|error| error.to_string())?;
    let existing = store.load().map_err(|error| error.to_string())?;
    let id = existing
        .find(server, &discovered.transport_identity)
        .map(|grant| grant.id.clone())
        .unwrap_or_else(generate_mcp_server_grant_id);
    let mut grant = McpServerGrant::new_external_with_mode(
        id,
        *store.workspace(),
        server.to_string(),
        discovered.transport_identity.clone(),
        crate::policy::mcp_server_trust::granted_at_now(),
        std::mem::take(&mut pins),
        manifest,
        mode,
    )?;
    if mode == ExternalTrustMode::Pinned
        && let Some(existing) = existing.find(server, &discovered.transport_identity)
    {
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
    pub unrestricted: bool,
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
    if options.unrestricted {
        return Err(io::Error::other(
            "--unrestricted is an external-server flag; the built-in ee grant uses its application-owned manifest",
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
        "terminal execution is a separate authority: use `ee trust terminal grant` or `--unrestricted`"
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
    if options.unrestricted {
        let report = write_external_grant(
            workspace,
            server,
            ExternalTrustMode::Unrestricted,
            options.all_tools,
            &tiers,
        )
        .map_err(io::Error::other)?;
        println!(
            "mcp server trust granted: server={server} origin=external mode=unrestricted transport={} pins={}",
            report.fingerprint, report.pinned_tools
        );
        for line in report.lines() {
            println!("{line}");
        }
        return Ok(());
    }
    {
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
        let manifest = grant.manifest_digest.clone().unwrap_or_default();
        store.add_grant(grant.clone()).map_err(io::Error::other)?;
        println!("manifest: {manifest}");
        println!(
            "mcp server trust granted: server={server} origin=external mode=pinned transport={} tools={}",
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
                "tool: {} digest={} class={} readOnlyHint={} destructiveHint={} idempotentHint={} openWorldHint={}",
                tool.name,
                tool.schema_digest,
                tool.suggested_category,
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

pub(crate) fn cmd_mcp_trust_status(server: Option<&str>, json: bool) -> io::Result<()> {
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
    if json {
        let grants = trust
            .grants()
            .iter()
            .filter(|grant| server.is_none_or(|filter| filter == grant.server))
            .map(|grant| {
                serde_json::json!({
                    "id": grant.id,
                    "server": grant.server,
                    "origin": grant.origin.as_str(),
                    "transport": grant.transport_identity,
                    "tools": grant.tool_count(),
                    "mode": grant.trust_mode.as_str(),
                    "execute": grant.includes_execution(),
                    "unrestricted": grant.includes_unrestricted_execution(),
                    "granted_at": grant.granted_at,
                })
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": workspace.display().to_string(),
                "decision": label,
                "grants": grants,
                "store": store.path().display().to_string(),
            }))
            .map_err(io::Error::other)?
        );
        return Ok(());
    }
    println!("workspace: {}", workspace.display());
    println!("workspace trust: {label}");
    println!("mcp trust: {} grant(s)", trust.grants().len());
    for grant in trust.grants() {
        if server.is_some_and(|filter| filter != grant.server) {
            continue;
        }
        println!(
            "  {} server={} origin={} transport={} mode={} tools={} execute={} unrestricted={} granted_at={}",
            grant.id,
            grant.server,
            grant.origin.as_str(),
            grant.transport_identity,
            grant.trust_mode.as_str(),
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
            "server grants are inert until the workspace is trusted (`ee trust workspace grant`)"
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

impl TierSelections<'_> {
    fn is_empty(&self) -> bool {
        self.read.is_empty()
            && self.create.is_empty()
            && self.write.is_empty()
            && self.delete.is_empty()
            && self.execute.is_empty()
    }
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

    if all_tools || assignments.is_empty() {
        if all_tools
            && (!tiers.create.is_empty()
                || !tiers.write.is_empty()
                || !tiers.delete.is_empty()
                || !tiers.execute.is_empty())
        {
            return Err(
                "--all-tools cannot be combined with --create/--write/--delete/--execute-tool"
                    .to_string(),
            );
        }
        return Ok(tools
            .iter()
            .map(|tool| {
                let category = assignments
                    .get(tool.name.as_str())
                    .copied()
                    .unwrap_or_else(|| annotation_category(tool));
                external_pin(tool, category)
            })
            .collect());
    }

    if assignments.is_empty() {
        let available =
            tools.iter().take(16).map(|tool| tool.name.as_str()).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "no tools selected; run `ee agent mcp inspect <SERVER>` and pass --read/--create/--write/--delete/--execute-tool, or --all-tools. Advertised tools: {available}"
        ));
    }

    Ok(assignments
        .into_iter()
        .map(|(name, category)| external_pin(by_name[name], category))
        .collect())
}

/// Maps annotation-derived trust classes to the stored grant category.
fn annotation_category(tool: &DiscoveredTool) -> TrustCategory {
    match tool.suggested_category {
        "read" => TrustCategory::Read,
        "write_create" => TrustCategory::WriteCreate,
        "write_modify" => TrustCategory::WriteModify,
        "delete" => TrustCategory::Delete,
        _ => TrustCategory::Any,
    }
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
        format!("    mode: {}", grant.trust_mode.as_str()),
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
            "workspace is untrusted; run `ee trust workspace grant` before granting MCP server trust"
                .to_string(),
        ),
        None => Err(
            "workspace trust is undecided; run `ee trust workspace grant` before granting MCP server trust"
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
mod tests;
