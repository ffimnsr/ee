//! `ee agent mcp add|list|rm`: non-interactive `[mcp.servers]`
//! management.
//!
//! Entries are written to one config scope at a time. Secret-looking values
//! must be `secret://` references; the command never stores raw credentials.

use std::collections::BTreeMap;
use std::io;

use crate::args::{AgentMcpAddArgs, AgentMcpCommands, AgentMcpListArgs, AgentMcpRemoveArgs};
use crate::config::{
    self, ConfigScope, McpConfigFormat, McpServerSettings, McpServerToml, McpTransportToml,
};
use crate::policy::{McpGrantOrigin, McpServerTrust};
use crate::secrets::{SecretName, SecretReference, SecretStore};
use crate::setup_prompt::{
    read_hidden_value, validate_env_name, validate_header_name, validate_server_name,
};
use crate::workspace_trust::WorkspaceTrustDecision;

pub(crate) fn run(command: AgentMcpCommands) -> io::Result<()> {
    match command {
        AgentMcpCommands::Add(args) => add(&args),
        AgentMcpCommands::List(args) => list(&args),
        AgentMcpCommands::Rm(args) => remove(&args),
        AgentMcpCommands::Setup(args) => {
            crate::mcp_setup::run(args.user_scope()).map_err(io::Error::other)
        }
        AgentMcpCommands::Trust(args) => {
            crate::mcp_trust::cmd_mcp_trust_grant(&crate::mcp_trust::GrantOptions {
                server: &args.id,
                transport: args.transport,
                all_tools: args.all_tools,
                unrestricted: args.unrestricted,
                read: &args.read,
                create: &args.create,
                write: &args.write,
                delete: &args.delete,
                execute_tool: &args.execute_tool,
            })
        }
        AgentMcpCommands::Revoke(args) => {
            crate::mcp_trust::cmd_mcp_trust_revoke(&args.id, args.transport)
        }
        AgentMcpCommands::Inspect(args) => {
            crate::mcp_trust::cmd_mcp_trust_tools(&args.id, args.json)
        }
    }
}

fn scope_from_local(local: bool) -> ConfigScope {
    if local { ConfigScope::Local } else { ConfigScope::Global }
}

fn explicit_list_scope(args: &AgentMcpListArgs) -> Option<ConfigScope> {
    if args.local {
        Some(ConfigScope::Local)
    } else if args.user {
        Some(ConfigScope::Global)
    } else {
        None
    }
}

fn scope_label(scope: ConfigScope) -> &'static str {
    match scope {
        ConfigScope::Global => "user",
        ConfigScope::Local => "workspace",
    }
}

/// Trust state shown for one configured MCP server by `ee agent mcp list`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct McpListTrust {
    trusted: bool,
    state: &'static str,
    mode: Option<&'static str>,
    note: Option<String>,
}

impl McpListTrust {
    fn label(&self) -> String {
        let mut label = format!("trust={}", self.state);
        if let Some(mode) = self.mode {
            label.push_str(&format!(" mode={mode}"));
        }
        if let Some(note) = &self.note {
            label.push_str(&format!(" ({note})"));
        }
        label
    }

    fn attach_json(&self, mut row: serde_json::Value) -> serde_json::Value {
        if let Some(object) = row.as_object_mut() {
            object.insert(String::from("trusted"), serde_json::Value::Bool(self.trusted));
            object.insert(String::from("trust"), serde_json::Value::String(self.state.to_string()));
            object.insert(
                String::from("trust_mode"),
                self.mode
                    .map_or(serde_json::Value::Null, |mode| serde_json::Value::String(mode.into())),
            );
            object.insert(
                String::from("trust_note"),
                self.note.as_ref().map_or(serde_json::Value::Null, |note| {
                    serde_json::Value::String(note.clone())
                }),
            );
        }
        row
    }
}

/// Host-local workspace and MCP grant state for one listing pass.
struct McpTrustSnapshot {
    workspace_trusted: bool,
    grants: McpServerTrust,
    error: Option<String>,
}

impl McpTrustSnapshot {
    fn load() -> Self {
        let workspace = match crate::workspace_trust::workspace_root_for_cli() {
            Ok(workspace) => workspace,
            Err(error) => {
                return Self {
                    workspace_trusted: false,
                    grants: McpServerTrust::empty(),
                    error: Some(format!("cannot resolve workspace root: {error}")),
                };
            }
        };
        let workspace_trusted =
            match crate::workspace_trust::WorkspaceTrustStore::default_for(&workspace)
                .and_then(|store| store.decision())
            {
                Ok(Some(WorkspaceTrustDecision::Trusted)) => true,
                Ok(_) => false,
                Err(error) => {
                    return Self {
                        workspace_trusted: false,
                        grants: McpServerTrust::empty(),
                        error: Some(format!("workspace trust unavailable: {error}")),
                    };
                }
            };
        let grants = match crate::mcp_trust::McpTrustStore::default_for(&workspace)
            .and_then(|store| store.load())
        {
            Ok(grants) => grants,
            Err(error) => {
                return Self {
                    workspace_trusted,
                    grants: McpServerTrust::empty(),
                    error: Some(format!("mcp trust unavailable: {error}")),
                };
            }
        };
        Self { workspace_trusted, grants, error: None }
    }

    fn trust_for_server(
        &self,
        id: &str,
        settings: Option<&McpServerSettings>,
        transport: Option<&str>,
    ) -> McpListTrust {
        if let Some(error) = &self.error {
            return McpListTrust {
                trusted: false,
                state: "unavailable",
                mode: None,
                note: Some(error.clone()),
            };
        }
        if id == "ee" {
            let stored = self.grants.grants().iter().find(|grant| grant.server == "ee");
            let mode = stored.map_or("builtin", |grant| grant.trust_mode.as_str());
            if self.workspace_trusted {
                return McpListTrust {
                    trusted: true,
                    state: "trusted",
                    mode: Some(mode),
                    note: None,
                };
            }
            return McpListTrust {
                trusted: false,
                state: "inert",
                mode: Some(mode),
                note: Some(String::from("workspace not trusted")),
            };
        }
        let external_grants = || {
            self.grants
                .grants()
                .iter()
                .filter(|grant| grant.server == id && grant.origin == McpGrantOrigin::External)
        };
        let matched = match settings {
            Some(settings) => {
                let expected =
                    crate::mcp_resolver::external_transport_identity_for_settings(settings);
                external_grants().find(|grant| grant.transport_identity == expected)
            }
            None => external_grants().find(|grant| {
                transport.is_none_or(|kind| transport_hint_matches(&grant.transport_identity, kind))
            }),
        };
        if let Some(grant) = matched {
            let mode = Some(grant.trust_mode.as_str());
            if self.workspace_trusted {
                return McpListTrust { trusted: true, state: "trusted", mode, note: None };
            }
            return McpListTrust {
                trusted: false,
                state: "inert",
                mode,
                note: Some(String::from("workspace not trusted")),
            };
        }
        if let Some(grant) = external_grants().next() {
            return McpListTrust {
                trusted: false,
                state: "stale",
                mode: Some(grant.trust_mode.as_str()),
                note: Some(format!(
                    "grant transport mismatch; re-trust with `ee agent mcp trust {id}`"
                )),
            };
        }
        McpListTrust { trusted: false, state: "untrusted", mode: None, note: None }
    }
}

fn transport_hint_matches(transport_identity: &str, transport: &str) -> bool {
    match transport {
        "stdio" => transport_identity.starts_with("external-stdio:"),
        "streamable_http" => transport_identity.starts_with("external-http:"),
        _ => false,
    }
}

fn add(args: &AgentMcpAddArgs) -> io::Result<()> {
    let id = args.id.trim();
    if !validate_server_name(id) {
        return Err(invalid(format!(
            "mcp server id must be 1-64 characters of letters, digits, '-' or '_', got {id:?}"
        )));
    }
    let command = args.command.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let url = args.url.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let mut server = match (command, url) {
        (Some(command), None) => {
            if !args.headers.is_empty() || args.timeout_ms.is_some() {
                return Err(invalid(String::from(
                    "--header and --timeout-ms require --url, not --command",
                )));
            }
            McpServerToml {
                transport: McpTransportToml::Stdio,
                enabled: None,
                command: Some(command.to_owned()),
                args: Some(args.args.clone()),
                env: parse_pairs(&args.env, "environment variable", validate_env_name)?,
                cwd: args.cwd.clone(),
                url: None,
                headers: BTreeMap::new(),
                timeout_ms: None,
            }
        }
        (None, Some(url)) => {
            if !args.args.is_empty() || !args.env.is_empty() || args.cwd.is_some() {
                return Err(invalid(String::from(
                    "--arg, --env, and --cwd require --command, not --url",
                )));
            }
            McpServerToml {
                transport: McpTransportToml::StreamableHttp,
                enabled: None,
                command: None,
                args: None,
                env: BTreeMap::new(),
                cwd: None,
                url: Some(url.to_owned()),
                headers: parse_pairs(&args.headers, "header", validate_header_name)?,
                timeout_ms: args.timeout_ms,
            }
        }
        (None, None) => {
            return Err(invalid(String::from(
                "either --command (stdio) or --url (streamable_http) is required",
            )));
        }
        (Some(_), Some(_)) => {
            return Err(invalid(String::from("--command and --url are mutually exclusive")));
        }
    };
    match server.transport {
        McpTransportToml::Stdio => prompt_secret_values(
            id,
            &args.prompt_secret,
            "env",
            validate_env_name,
            &mut server.env,
        )?,
        McpTransportToml::StreamableHttp => prompt_secret_values(
            id,
            &args.prompt_secret,
            "headers",
            validate_header_name,
            &mut server.headers,
        )?,
    }
    config::validate_mcp_server_shape(id, &server).map_err(invalid)?;

    let scope = scope_from_local(args.local);
    let path = config::write_mcp_server(scope, id, &server).map_err(io::Error::other)?;
    println!("mcp server {id} written to {} ({})", path.display(), scope_label(scope));
    if id == "ee" {
        println!("trust grants for the built-in server: ee agent mcp trust ee");
    } else {
        println!(
            "external MCP servers are forwarded to agents; pin their tools per workspace with \
             `ee agent mcp trust {id}`"
        );
    }
    Ok(())
}

fn list(args: &AgentMcpListArgs) -> io::Result<()> {
    let trust_snapshot = McpTrustSnapshot::load();
    if let Some(scope) = explicit_list_scope(args) {
        let servers = config::list_mcp_servers(scope).map_err(io::Error::other)?;
        let effective = config::load_config(None);
        if args.json {
            let rows = servers
                .iter()
                .map(|entry| {
                    let settings = (effective.mcp.origins.get(&entry.id) == Some(&entry.source))
                        .then(|| effective.mcp.servers.get(&entry.id))
                        .flatten();
                    let trust = trust_snapshot.trust_for_server(
                        &entry.id,
                        settings,
                        Some(&entry.transport),
                    );
                    let row = serde_json::json!({
                        "id": entry.id,
                        "transport": entry.transport.to_string(),
                        "enabled": entry.enabled,
                        "source": entry.source.display().to_string(),
                        "format": entry.format.label(),
                    });
                    trust.attach_json(row)
                })
                .collect::<Vec<_>>();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "scope": scope_label(scope),
                    "workspace_trusted": trust_snapshot.workspace_trusted,
                    "servers": rows,
                }))
                .map_err(|error| io::Error::other(error.to_string()))?
            );
            return Ok(());
        }
        println!("MCP servers in {} config layers:", scope_label(scope));
        if servers.is_empty() {
            println!("  (none)");
            return Ok(());
        }
        for entry in servers {
            let settings = (effective.mcp.origins.get(&entry.id) == Some(&entry.source))
                .then(|| effective.mcp.servers.get(&entry.id))
                .flatten();
            let trust =
                trust_snapshot.trust_for_server(&entry.id, settings, Some(&entry.transport));
            println!(
                "  {}  {}{}  {}  source={} ({})",
                entry.id,
                entry.transport,
                if entry.enabled { "" } else { "  disabled" },
                trust.label(),
                entry.source.display(),
                entry.format.label()
            );
        }
        return Ok(());
    }

    let settings = config::load_config(None);
    if args.json {
        let rows = settings
            .mcp
            .servers
            .iter()
            .map(|(id, server)| {
                let trust = trust_snapshot.trust_for_server(id, Some(server), None);
                let source = settings.mcp.origins.get(id).map(|path| path.display().to_string());
                let row = match server {
                    McpServerSettings::Stdio { command, args, .. } => serde_json::json!({
                        "id": id,
                        "transport": "stdio",
                        "command": command,
                        "args": args.len(),
                        "source": source,
                    }),
                    McpServerSettings::StreamableHttp { url, .. } => serde_json::json!({
                        "id": id,
                        "transport": "streamable_http",
                        "url": sanitized_url(url),
                        "source": source,
                    }),
                };
                trust.attach_json(row)
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "scope": "effective",
                "workspace_trusted": trust_snapshot.workspace_trusted,
                "servers": rows,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    if settings.mcp.servers.is_empty() {
        println!("no MCP servers configured");
        return Ok(());
    }
    println!("MCP servers (effective):");
    for (id, server) in &settings.mcp.servers {
        let trust = trust_snapshot.trust_for_server(id, Some(server), None);
        let source = settings
            .mcp
            .origins
            .get(id)
            .map(|path| format!("  source={}", path.display()))
            .unwrap_or_default();
        match server {
            McpServerSettings::Stdio { command, args, .. } => {
                println!(
                    "  {id}  stdio  {command}  ({} args)  {}{source}",
                    args.len(),
                    trust.label()
                );
            }
            McpServerSettings::StreamableHttp { url, .. } => {
                println!(
                    "  {id}  streamable_http  {}  {}{source}",
                    sanitized_url(url),
                    trust.label()
                );
            }
        }
    }
    Ok(())
}

fn remove(args: &AgentMcpRemoveArgs) -> io::Result<()> {
    let id = args.id.trim();
    if !validate_server_name(id) {
        return Err(invalid(format!("invalid mcp server id {id:?}")));
    }
    let scope = scope_from_local(args.local);
    let entries = config::list_mcp_servers(scope).map_err(io::Error::other)?;
    let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
        println!("no mcp server {id} in {} config", scope_label(scope));
        return Ok(());
    };
    if entry.format == McpConfigFormat::StandardJson {
        println!(
            "mcp server {id} is defined in {} (standard MCP JSON import)",
            entry.source.display()
        );
        println!(
            "ee never rewrites standard MCP JSON; edit that file, or add a higher-priority \
             `[mcp.servers.{id}]` entry with `enabled = false`"
        );
        return Ok(());
    }
    let source = entry.source.clone();
    config::remove_mcp_server(scope, id).map_err(io::Error::other)?;
    println!("removed mcp server {id} from {} ({})", source.display(), scope_label(scope));
    if let Some(remaining) = config::list_mcp_servers(scope)
        .map_err(io::Error::other)?
        .iter()
        .find(|entry| entry.id == id)
    {
        println!(
            "note: mcp server {id} is still provided by {} ({}); it becomes effective",
            remaining.source.display(),
            remaining.format.label()
        );
    }
    if id == "ee" {
        println!("pinned trust grants are separate; remove them with `ee agent mcp revoke ee`");
    } else if let Ok(workspace) = crate::workspace_trust::workspace_root_for_cli()
        && let Ok(store) = crate::mcp_trust::McpTrustStore::default_for(&workspace)
        && store.load().is_ok_and(|trust| trust.grants().iter().any(|grant| grant.server == id))
    {
        println!(
            "note: trust grants for `{id}` remain; revoke them with `ee agent mcp revoke {id}`"
        );
    }
    Ok(())
}

/// Prompts hidden for each requested secret name, stores it in the encrypted
/// secrets store, and writes only the `secret://` reference into config.
fn prompt_secret_values(
    server_id: &str,
    names: &[String],
    table: &str,
    validate_name: fn(&str) -> bool,
    values: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let store = SecretStore::default().map_err(io::Error::other)?;
    for name in names {
        if !validate_name(name) {
            return Err(invalid(format!("invalid secret {table} name {name:?}")));
        }
        let value = read_hidden_value(true)
            .map_err(io::Error::other)?
            .ok_or_else(|| invalid(format!("missing secret value for {name:?}")))?;
        let secret_name = SecretName::new(&format!("mcp.{server_id}.{table}.{name}"))
            .map_err(io::Error::other)?;
        store.set(&secret_name, &value).map_err(io::Error::other)?;
        values.insert(name.clone(), SecretReference::from_name(secret_name).to_string());
    }
    println!(
        "stored {} secret value(s) in the encrypted store; config carries only `secret://` references",
        names.len()
    );
    Ok(())
}

fn parse_pairs(
    raw: &[String],
    kind: &str,
    validate_name: fn(&str) -> bool,
) -> io::Result<BTreeMap<String, String>> {
    let mut pairs = BTreeMap::new();
    for pair in raw {
        let Some((name, value)) = pair.split_once('=') else {
            return Err(invalid(format!("{kind} must be KEY=VALUE, got {pair:?}")));
        };
        if !validate_name(name) {
            return Err(invalid(format!("invalid {kind} name {name:?}")));
        }
        if ee_agent_host::redact::is_secret_key(name) && !value.contains("secret://") {
            return Err(invalid(format!(
                "{kind} {name:?} looks secret; store it with `ee secrets set <name>` and pass secret://<name>"
            )));
        }
        pairs.insert(name.to_owned(), value.to_owned());
    }
    Ok(pairs)
}

/// Removes query/fragment data, which may carry tokens, before printing.
fn sanitized_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut url) => {
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        Err(_) => String::from("<invalid url>"),
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{ExternalGrantOptions, McpServerGrant, WorkspaceIdentity};

    fn demo_settings() -> McpServerSettings {
        McpServerSettings::Stdio {
            command: String::from("demo-mcp"),
            args: vec![String::from("--serve")],
            env: BTreeMap::new(),
            cwd: None,
        }
    }

    fn external_grant(
        workspace: WorkspaceIdentity,
        server: &str,
        transport_identity: String,
    ) -> McpServerGrant {
        McpServerGrant::new_external_with_mode(
            format!("mcp_server_{server}"),
            workspace,
            server.to_string(),
            transport_identity,
            String::from("2026-12-01T00:00:00Z"),
            Vec::new(),
            ExternalGrantOptions {
                manifest_digest: ee_mcp::trust::manifest_digest(&[]).expect("empty manifest"),
                trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
            },
        )
        .expect("external grant")
    }

    #[test]
    fn secret_like_env_values_require_references() {
        assert!(
            parse_pairs(
                &[String::from("API_KEY=plain")],
                "environment variable",
                validate_env_name
            )
            .is_err()
        );
        let pairs = parse_pairs(
            &[String::from("API_KEY=secret://mcp.demo.API_KEY")],
            "environment variable",
            validate_env_name,
        )
        .unwrap();
        assert_eq!(pairs.get("API_KEY").map(String::as_str), Some("secret://mcp.demo.API_KEY"));
    }

    #[test]
    fn headers_accept_embedded_reference_templates() {
        let pairs = parse_pairs(
            &[String::from("Authorization=Bearer secret://mcp-token")],
            "header",
            validate_header_name,
        )
        .unwrap();
        assert_eq!(
            pairs.get("Authorization").map(String::as_str),
            Some("Bearer secret://mcp-token")
        );
        assert!(
            parse_pairs(
                &[String::from("Authorization=Bearer plain")],
                "header",
                validate_header_name
            )
            .is_err()
        );
    }

    #[test]
    fn explicit_scope_honors_local_user_and_merged_listing() {
        let local = AgentMcpListArgs { user: false, local: true, json: false };
        assert_eq!(explicit_list_scope(&local), Some(ConfigScope::Local));
        let user = AgentMcpListArgs { user: true, local: false, json: false };
        assert_eq!(explicit_list_scope(&user), Some(ConfigScope::Global));
        let merged = AgentMcpListArgs::default();
        assert_eq!(explicit_list_scope(&merged), None);
    }

    #[test]
    fn writes_default_to_user_scope_with_a_local_override() {
        assert_eq!(scope_from_local(false), ConfigScope::Global);
        assert_eq!(scope_from_local(true), ConfigScope::Local);
    }

    #[test]
    fn list_marks_external_server_trusted_only_for_matching_fingerprint_and_trusted_workspace() {
        let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/work/list-root");
        let settings = demo_settings();
        let identity = crate::mcp_resolver::external_transport_identity_for_settings(&settings);
        let grant = external_grant(workspace, "demo", identity);

        let trusted = McpTrustSnapshot {
            workspace_trusted: true,
            grants: McpServerTrust::new(vec![grant.clone()]),
            error: None,
        }
        .trust_for_server("demo", Some(&settings), None);
        assert!(trusted.trusted);
        assert_eq!(trusted.state, "trusted");
        assert_eq!(trusted.mode, Some("unrestricted"));
        assert!(trusted.label().contains("trust=trusted mode=unrestricted"));

        let inert = McpTrustSnapshot {
            workspace_trusted: false,
            grants: McpServerTrust::new(vec![grant.clone()]),
            error: None,
        }
        .trust_for_server("demo", Some(&settings), None);
        assert!(!inert.trusted);
        assert_eq!(inert.state, "inert");
        assert_eq!(inert.note.as_deref(), Some("workspace not trusted"));

        let changed = McpServerSettings::Stdio {
            command: String::from("demo-mcp-v2"),
            args: vec![String::from("--serve")],
            env: BTreeMap::new(),
            cwd: None,
        };
        let stale = McpTrustSnapshot {
            workspace_trusted: true,
            grants: McpServerTrust::new(vec![grant]),
            error: None,
        }
        .trust_for_server("demo", Some(&changed), None);
        assert!(!stale.trusted);
        assert_eq!(stale.state, "stale");
        assert!(
            stale.note.as_deref().is_some_and(|note| note.contains("ee agent mcp trust demo")),
            "{stale:?}"
        );

        let untrusted = McpTrustSnapshot {
            workspace_trusted: true,
            grants: McpServerTrust::empty(),
            error: None,
        }
        .trust_for_server("demo", Some(&settings), None);
        assert!(!untrusted.trusted);
        assert_eq!(untrusted.state, "untrusted");
    }

    #[test]
    fn list_marks_builtin_ee_and_reports_unavailable_trust_store() {
        let trusted = McpTrustSnapshot {
            workspace_trusted: true,
            grants: McpServerTrust::empty(),
            error: None,
        }
        .trust_for_server("ee", None, None);
        assert!(trusted.trusted);
        assert_eq!(trusted.state, "trusted");
        assert_eq!(trusted.mode, Some("builtin"));

        let inert = McpTrustSnapshot {
            workspace_trusted: false,
            grants: McpServerTrust::empty(),
            error: None,
        }
        .trust_for_server("ee", None, None);
        assert!(!inert.trusted);
        assert_eq!(inert.state, "inert");
        assert_eq!(inert.mode, Some("builtin"));

        let unavailable = McpTrustSnapshot {
            workspace_trusted: false,
            grants: McpServerTrust::empty(),
            error: Some(String::from("mcp trust unavailable: malformed document")),
        }
        .trust_for_server("demo", None, None);
        assert!(!unavailable.trusted);
        assert_eq!(unavailable.state, "unavailable");
        assert!(unavailable.note.as_deref().is_some_and(|note| note.contains("malformed")));
    }

    #[test]
    fn list_json_exposes_trust_fields_and_transport_hint_fallback() {
        let trusted = McpListTrust {
            trusted: true,
            state: "trusted",
            mode: Some("unrestricted"),
            note: None,
        };
        let row = trusted.attach_json(serde_json::json!({ "id": "demo" }));
        assert_eq!(row["id"], "demo");
        assert_eq!(row["trusted"], true);
        assert_eq!(row["trust"], "trusted");
        assert_eq!(row["trust_mode"], "unrestricted");
        assert!(row["trust_note"].is_null());

        assert!(transport_hint_matches("external-stdio:sha256:abc", "stdio"));
        assert!(transport_hint_matches("external-http:sha256:abc", "streamable_http"));
        assert!(!transport_hint_matches("external-http:sha256:abc", "stdio"));
        assert!(!transport_hint_matches("external-stdio:sha256:abc", "unknown"));
    }

    #[test]
    fn list_urls_drop_query_and_fragment() {
        assert_eq!(
            sanitized_url("https://example.test/mcp?token=leak#frag"),
            "https://example.test/mcp"
        );
        assert_eq!(sanitized_url("not a url"), "<invalid url>");
    }
}
