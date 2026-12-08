//! `ee do agent mcp add|list|rm`: non-interactive `[mcp.servers]`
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
use crate::secrets::{SecretName, SecretReference, SecretStore};
use crate::setup_prompt::{
    read_hidden_value, validate_env_name, validate_header_name, validate_server_name,
};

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
    if let Some(scope) = explicit_list_scope(args) {
        let servers = config::list_mcp_servers(scope).map_err(io::Error::other)?;
        if args.json {
            let rows = servers
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "id": entry.id,
                        "transport": entry.transport.to_string(),
                        "enabled": entry.enabled,
                        "source": entry.source.display().to_string(),
                        "format": entry.format.label(),
                    })
                })
                .collect::<Vec<_>>();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "scope": scope_label(scope),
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
            println!(
                "  {}  {}{}  source={} ({})",
                entry.id,
                entry.transport,
                if entry.enabled { "" } else { "  disabled" },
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
                let source = settings.mcp.origins.get(id).map(|path| path.display().to_string());
                match server {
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
                }
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "scope": "effective",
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
        let source = settings
            .mcp
            .origins
            .get(id)
            .map(|path| format!("  source={}", path.display()))
            .unwrap_or_default();
        match server {
            McpServerSettings::Stdio { command, args, .. } => {
                println!("  {id}  stdio  {command}  ({} args){source}", args.len());
            }
            McpServerSettings::StreamableHttp { url, .. } => {
                println!("  {id}  streamable_http  {}{source}", sanitized_url(url));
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
                "{kind} {name:?} looks secret; store it with `ee do secrets set <name>` and pass secret://<name>"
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
    fn list_urls_drop_query_and_fragment() {
        assert_eq!(
            sanitized_url("https://example.test/mcp?token=leak#frag"),
            "https://example.test/mcp"
        );
        assert_eq!(sanitized_url("not a url"), "<invalid url>");
    }
}
