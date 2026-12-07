//! `ee agent list|add|rm|test` implementations.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use crate::args::{AgentAddArgs, AgentListArgs, AgentRemoveArgs, AgentTestArgs};
use crate::config::{self, ConfigScope};

pub(crate) fn list(args: &AgentListArgs) -> io::Result<()> {
    let settings = config::load_config(None);
    let default = settings.agents.default_agent.as_deref();
    if args.json {
        let agents = settings
            .agents
            .servers
            .iter()
            .map(|(id, server)| {
                serde_json::json!({
                    "id": id,
                    "label": server.label,
                    "command": server.command,
                    "args": server.args,
                    "protocol": server.protocol.label(),
                    "scope": if settings.agents.workspace_servers.contains(id) { "workspace" } else { "user" },
                    "default": default == Some(id.as_str()),
                })
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "default": default,
                "agents": agents,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    if settings.agents.servers.is_empty() {
        println!(
            "no agent configured; run `ee agent setup` or `ee agent add <id> --command <bin>`"
        );
        return Ok(());
    }
    println!("default: {}", default.unwrap_or("none"));
    for (id, server) in &settings.agents.servers {
        let marker = if default == Some(id.as_str()) { " *" } else { "" };
        let scope =
            if settings.agents.workspace_servers.contains(id) { "workspace" } else { "user" };
        println!(
            "{id}{marker}  {}  acp={}  scope={scope}",
            server.command,
            server.protocol.label()
        );
    }
    Ok(())
}

pub(crate) fn add(args: &AgentAddArgs) -> io::Result<()> {
    let id = args.id.trim();
    if !crate::setup_prompt::validate_server_name(id) {
        return Err(invalid(format!(
            "agent id must be 1-64 characters of letters, digits, '-' or '_', got {id:?}"
        )));
    }
    if args.command.trim().is_empty() {
        return Err(invalid(String::from("--command must not be empty")));
    }
    let env = parse_env(&args.env)?;
    let existing_default = config::load_config(None).agents.default_agent;
    let make_default = args.default || existing_default.is_none();
    let scope = if args.local { ConfigScope::Local } else { ConfigScope::Global };
    let path = match scope {
        ConfigScope::Global => config::configure_global_agent_server(
            id,
            std::path::Path::new(args.command.trim()),
            &args.args,
            &env,
            make_default,
        ),
        ConfigScope::Local => config::configure_local_agent_server(
            id,
            std::path::Path::new(args.command.trim()),
            &args.args,
            &env,
            make_default,
        ),
    }
    .map_err(io::Error::other)?;
    let scope = if args.local { "workspace" } else { "user" };
    println!("agent {id} written to {} ({scope})", path.display());
    if make_default {
        println!("default agent: {id}");
    }
    Ok(())
}

pub(crate) fn remove(args: &AgentRemoveArgs) -> io::Result<()> {
    let id = args.id.trim();
    if !config::load_config(None).agents.servers.contains_key(id) {
        println!("no configured agent {id}");
        return Ok(());
    }
    let scope = if args.local { ConfigScope::Local } else { ConfigScope::Global };
    let path = config::remove_agent_server(scope, id).map_err(io::Error::other)?;
    let scope = if args.local { "workspace" } else { "user" };
    println!("removed agent {id} from {} ({scope})", path.display());
    if let Some(remaining) = config::load_config(None).agents.servers.keys().next() {
        println!("remaining configured agents: {remaining}");
    } else {
        println!("no agent servers remain configured");
    }
    Ok(())
}

pub(crate) fn test(args: &AgentTestArgs) -> io::Result<()> {
    let result =
        crate::agent_headless::test(&args.id, Duration::from_secs(args.timeout_secs.max(1)))
            .map_err(io::Error::other)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "agent": result.agent_id,
                "session_id": result.session_id,
                "protocol": result.protocol,
                "capabilities": result.capabilities,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    println!(
        "agent `{}` ok: acp {} session {}",
        result.agent_id,
        result.protocol.map_or_else(|| String::from("unknown"), |v| format!("v{v}")),
        result.session_id
    );
    Ok(())
}

fn parse_env(values: &[String]) -> io::Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for raw in values {
        let Some((name, value)) = raw.split_once('=') else {
            return Err(invalid(format!("environment value {raw:?} must be KEY=VALUE")));
        };
        let name = name.trim();
        if !crate::setup_prompt::validate_env_name(name) {
            return Err(invalid(format!("invalid environment variable name {name:?}")));
        }
        env.insert(name.to_owned(), value.to_owned());
    }
    Ok(env)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
