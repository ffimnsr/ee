//! Interactive `[mcp.servers]` setup: add or remove servers across the
//! workspace/user config layers.
//!
//! Values flagged as secrets are stored in the host-bound encrypted secrets
//! store; config carries only their `secret://` references. Workspace-layer
//! references resolve only for a trusted workspace (EOF-safe: user-layer
//! values always resolve).

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::args::McpTrustTransport;
use crate::cli_error::{print_cli_error, print_cli_error_context};
use crate::config::{
    self, ConfigScope, McpConfigEntry, McpConfigFormat, McpServerToml, McpTransportToml,
};
use crate::mcp_trust::{GrantOptions, cmd_mcp_trust_grant};
use crate::secrets::{SecretName, SecretReference, SecretStore};
use crate::setup_prompt::{
    confirm, prompt_line, prompt_value, read_hidden_value, validate_env_name, validate_header_name,
    validate_server_name,
};
use zeroize::Zeroizing;

/// One prompted key/value pair with its secret flag and optional prefix.
struct PromptedValue {
    value: String,
    secret: bool,
    /// Text prepended to the emitted reference (for example `Bearer `).
    prefix: Option<String>,
}

pub(crate) fn run(user: bool) -> Result<(), String> {
    let scope = if user { ConfigScope::Global } else { ConfigScope::Local };
    let path = config::mcp_config_path(scope)?;
    loop {
        let configured = config::list_mcp_servers(scope)?;
        println!("MCP servers in {} ({}):", path.display(), scope_label(scope));
        if configured.is_empty() {
            println!("  (none)");
        } else {
            for (index, entry) in configured.iter().enumerate() {
                println!(
                    "  {}) {} ({}) [{}] {}",
                    index + 1,
                    entry.id,
                    entry.transport,
                    entry.format.label(),
                    entry.source.display()
                );
            }
        }
        println!("Options:");
        println!("  1) Add MCP server");
        println!("  2) Remove MCP server");
        println!("  3) Done");
        match loop {
            let selected = prompt_line("Choose [1-3]: ")?;
            match selected.trim() {
                "1" | "2" | "3" => break selected.trim().to_owned(),
                _ => eprintln!("Enter 1, 2, or 3."),
            }
        }
        .as_str()
        {
            "1" => add_server(scope)?,
            "2" => remove_server(scope, &configured)?,
            _ => return Ok(()),
        }
    }
}

fn scope_label(scope: ConfigScope) -> &'static str {
    match scope {
        ConfigScope::Global => "user config",
        ConfigScope::Local => "workspace config",
    }
}

fn add_server(scope: ConfigScope) -> Result<(), String> {
    let id = loop {
        let value =
            prompt_value("Server name", None, true)?.ok_or_else(|| String::from("missing name"))?;
        if validate_server_name(&value) {
            break value;
        }
        eprintln!("Server name must use only letters, digits, `-`, or `_` (max 64).");
    };
    println!("Transport:");
    println!("  1) stdio");
    println!("  2) streamable_http");
    let transport = loop {
        match prompt_line("Select transport [1-2]: ")?.trim() {
            "1" => break McpTransportToml::Stdio,
            "2" => break McpTransportToml::StreamableHttp,
            _ => eprintln!("Enter 1 or 2."),
        }
    };
    let (server, stored_secrets) = match transport {
        McpTransportToml::Stdio => {
            let command = prompt_value("Command", None, true)?
                .ok_or_else(|| String::from("missing command"))?;
            let args = loop {
                let raw = prompt_value(
                    "Args (quoted arguments allowed, empty to skip)",
                    Some(""),
                    false,
                )?
                .unwrap_or_default();
                match split_args(&raw) {
                    Ok(args) => break args,
                    Err(error) => print_cli_error(&error),
                }
            };
            let cwd = prompt_cwd()?;
            let env =
                prompt_pairs("Env var name", validate_env_name, "environment variable", false)?;
            let (env, stored) = store_secret_values(&id, "env", env)?;
            (
                McpServerToml {
                    transport: McpTransportToml::Stdio,
                    enabled: None,
                    command: Some(command),
                    args: Some(args),
                    env,
                    cwd,
                    url: None,
                    headers: BTreeMap::new(),
                    timeout_ms: None,
                },
                stored,
            )
        }
        McpTransportToml::StreamableHttp => {
            let url =
                prompt_value("URL", None, true)?.ok_or_else(|| String::from("missing URL"))?;
            let timeout_ms = prompt_value("Timeout (ms)", Some("30000"), false)?
                .unwrap_or_else(|| String::from("30000"))
                .parse::<u64>()
                .map_err(|_| String::from("timeout must be a number of milliseconds"))?;
            let headers = prompt_pairs("Header name", validate_header_name, "header", true)?;
            let (headers, stored) = store_secret_values(&id, "headers", headers)?;
            (
                McpServerToml {
                    transport: McpTransportToml::StreamableHttp,
                    enabled: None,
                    command: None,
                    args: None,
                    env: BTreeMap::new(),
                    cwd: None,
                    url: Some(url),
                    headers,
                    timeout_ms: Some(timeout_ms),
                },
                stored,
            )
        }
    };

    config::validate_mcp_server_shape(&id, &server)?;
    let written = config::write_mcp_server(scope, &id, &server)?;
    println!("Added mcp server `{id}` to {}.", written.display());
    if stored_secrets != 0 && scope == ConfigScope::Local {
        println!(
            "Stored {stored_secrets} secret value(s) in the encrypted store; workspace config \
             carries only `secret://` references, which resolve after the workspace is trusted."
        );
    }
    if id != "ee" {
        // Fail closed: EOF (Ctrl-D), read errors, and unrecognized answers all
        // leave the server untrusted.
        match trust_choice(prompt_line(
            "Grant trust for this server now? [Y]es (classify tool annotations) / [u]nrestricted / [n]o: ",
        )) {
            Some(mode) => offer_trust(&id, mode),
            None => println!("mcp server `{id}` left untrusted"),
        }
    }
    Ok(())
}

/// Maps one prompt result to a trust mode; `None` fails closed.
fn trust_choice(choice: Result<String, String>) -> Option<ee_mcp::trust::ExternalTrustMode> {
    let line = choice.ok()?;
    match line.trim().to_ascii_lowercase().as_str() {
        "" | "y" | "yes" => Some(ee_mcp::trust::ExternalTrustMode::Pinned),
        "u" | "unrestricted" => Some(ee_mcp::trust::ExternalTrustMode::Unrestricted),
        _ => None,
    }
}

/// Grants whole-server external trust after a successful add. Failure keeps the
/// config written and prints the manual command instead of rolling back.
fn offer_trust(server: &str, mode: ee_mcp::trust::ExternalTrustMode) {
    let options = GrantOptions {
        server,
        transport: McpTrustTransport::All,
        all_tools: mode == ee_mcp::trust::ExternalTrustMode::Pinned,
        unrestricted: mode == ee_mcp::trust::ExternalTrustMode::Unrestricted,
        read: &[],
        create: &[],
        write: &[],
        delete: &[],
        execute_tool: &[],
    };
    if let Err(error) = cmd_mcp_trust_grant(&options) {
        print_cli_error_context("MCP trust not granted", &error);
        eprintln!(
            "run `ee agent mcp trust {server}` (or `--unrestricted`) from a trusted workspace"
        );
    }
}

/// Prompts for an optional stdio working directory. Relative input resolves
/// against the process cwd so config never carries an ambiguous path.
fn prompt_cwd() -> Result<Option<PathBuf>, String> {
    let raw =
        prompt_value("Working directory (empty to inherit)", Some(""), false)?.unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        return Ok(Some(path));
    }
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot resolve current directory: {error}"))?;
    Ok(Some(cwd.join(path)))
}

/// Splits an argument line like a shell would for quoting purposes: whitespace
/// separates, single and double quotes group, and backslash escapes the next
/// character. No expansion or globbing is performed.
fn split_args(raw: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote = None;
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        match quote {
            Some(quote_character) => match character {
                '\\' if quote_character == '"' => {
                    current.push(escape_argument_character(&mut characters)?);
                    started = true;
                }
                character if character == quote_character => quote = None,
                character => {
                    current.push(character);
                    started = true;
                }
            },
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    started = true;
                }
                '\\' => {
                    current.push(escape_argument_character(&mut characters)?);
                    started = true;
                }
                character if character.is_whitespace() => {
                    if started {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                character => {
                    current.push(character);
                    started = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err(String::from("unterminated quote in arguments"));
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

fn escape_argument_character(characters: &mut std::str::Chars<'_>) -> Result<char, String> {
    characters.next().ok_or_else(|| String::from("dangling backslash in arguments"))
}

/// Stores secret-flagged values in the encrypted secrets store and returns
/// the config values (references for secrets, literals otherwise) plus the
/// number of stored secrets. Fails before any config write on store errors.
fn store_secret_values(
    server_id: &str,
    table: &str,
    prompted: BTreeMap<String, PromptedValue>,
) -> Result<(BTreeMap<String, String>, usize), String> {
    let store = if prompted.values().any(|value| value.secret) {
        Some(
            SecretStore::default()
                .map_err(|error| format!("cannot open encrypted secrets store: {error}"))?,
        )
    } else {
        None
    };
    let mut values = BTreeMap::new();
    let mut stored = 0;
    for (name, value) in prompted {
        if !value.secret {
            values.insert(name, value.value);
            continue;
        }
        let secret_name = SecretName::new(&format!("mcp.{server_id}.{table}.{name}"))
            .map_err(|error| format!("cannot store `{name}` as a secret: {error}"))?;
        let store = store.as_ref().ok_or_else(|| String::from("secrets store unavailable"))?;
        store
            .set(&secret_name, &Zeroizing::new(value.value))
            .map_err(|error| format!("cannot store secret `{name}`: {error}"))?;
        let reference = SecretReference::from_name(secret_name).to_string();
        let reference = match value.prefix {
            Some(prefix) => format!("{prefix}{reference}"),
            None => reference,
        };
        values.insert(name, reference);
        stored += 1;
    }
    Ok((values, stored))
}

/// Prompts for repeated `name → value` pairs; an empty name finishes.
fn prompt_pairs(
    name_label: &str,
    validate_name: fn(&str) -> bool,
    kind: &str,
    header: bool,
) -> Result<BTreeMap<String, PromptedValue>, String> {
    let mut pairs = BTreeMap::new();
    loop {
        let name = prompt_value(name_label, Some(""), false)?.unwrap_or_default();
        if name.is_empty() {
            return Ok(pairs);
        }
        if !validate_name(&name) {
            eprintln!("Invalid {kind} name `{name}`.");
            continue;
        }
        let secret = confirm("Secret? [y/N]: ")?;
        let value = if secret {
            read_hidden_value(true)?.ok_or_else(|| format!("missing {kind} value"))?.to_string()
        } else {
            prompt_value("Value", None, true)?.ok_or_else(|| format!("missing {kind} value"))?
        };
        let prefix = if secret
            && header
            && name.eq_ignore_ascii_case("authorization")
            && confirm("Prefix the stored reference with `Bearer `? [y/N]: ")?
        {
            Some(String::from("Bearer "))
        } else {
            None
        };
        pairs.insert(name, PromptedValue { value, secret, prefix });
    }
}

fn remove_server(scope: ConfigScope, configured: &[McpConfigEntry]) -> Result<(), String> {
    if configured.is_empty() {
        eprintln!("No MCP servers configured in this scope.");
        return Ok(());
    }
    for (index, entry) in configured.iter().enumerate() {
        println!(
            "  {}) {} ({}) [{}] {}",
            index + 1,
            entry.id,
            entry.transport,
            entry.format.label(),
            entry.source.display()
        );
    }
    let selected = loop {
        let value = prompt_line(&format!("Select server [1-{}]: ", configured.len()))?;
        let index = value
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            .filter(|index| *index < configured.len());
        if let Some(index) = index {
            break index;
        }
        eprintln!("Enter a number from 1 through {}.", configured.len());
    };
    let entry = &configured[selected];
    let id = &entry.id;
    if entry.format == McpConfigFormat::StandardJson {
        println!(
            "mcp server `{id}` is defined in {} (standard MCP JSON import).",
            entry.source.display()
        );
        println!(
            "ee never rewrites standard MCP JSON; edit that file, or add a higher-priority \
             `[mcp.servers.{id}]` entry with `enabled = false`."
        );
        return Ok(());
    }
    if !confirm(&format!("Remove mcp server `{id}` from {}? [y/N]: ", entry.source.display()))? {
        return Ok(());
    }
    let removed = config::remove_mcp_server(scope, id)?;
    println!("Removed mcp server `{id}` from {}.", removed.display());
    if let Some(remaining) = config::list_mcp_servers(scope)?.iter().find(|entry| entry.id == *id) {
        println!(
            "Note: mcp server `{id}` is still defined in {} ({}); it becomes effective.",
            remaining.source.display(),
            remaining.format.label()
        );
    }
    if scope == ConfigScope::Local
        && let Some(global) =
            config::list_mcp_servers(ConfigScope::Global)?.into_iter().find(|entry| entry.id == *id)
    {
        if global.format == McpConfigFormat::Toml {
            let user_path = config::remove_mcp_server(ConfigScope::Global, id)?;
            println!("Removed user-layer mcp entries for `{id}` from {}.", user_path.display());
        } else {
            println!(
                "Note: a user-layer entry for `{id}` remains in {} ({}) and cannot be removed by \
                 this wizard.",
                global.source.display(),
                global.format.label()
            );
        }
    }
    report_orphaned_secrets(id);
    Ok(())
}

/// Prints the vault entries this wizard created for `server_id` when no config
/// layer defines the server anymore. Never deletes: removing stored values
/// stays an explicit `ee do secrets delete <name>`. Best-effort: store or
/// config errors stay silent because the config removal already succeeded.
fn report_orphaned_secrets(server_id: &str) {
    let still_configured = [ConfigScope::Local, ConfigScope::Global].iter().any(|scope| {
        config::list_mcp_servers(*scope)
            .map(|servers| servers.iter().any(|entry| entry.id == server_id))
            // On a config read error stay quiet instead of claiming orphaned.
            .unwrap_or(true)
    });
    if still_configured {
        return;
    }
    let Ok(store) = SecretStore::default() else {
        return;
    };
    let names = orphaned_secret_names(&store, server_id);
    if names.is_empty() {
        return;
    }
    println!("Stored secret(s) for `{server_id}` are no longer referenced by any config layer:");
    for name in names {
        println!("  ee do secrets delete {name}");
    }
}

/// Names in `mcp.<server_id>.` namespace, sorted. Server ids cannot contain
/// `.`, so the trailing dot makes the namespace exact.
fn orphaned_secret_names(store: &SecretStore, server_id: &str) -> Vec<String> {
    let prefix = format!("mcp.{server_id}.");
    let Ok(names) = store.list() else {
        return Vec::new();
    };
    let mut orphaned = names
        .into_iter()
        .map(|name| name.to_string())
        .filter(|name| name.starts_with(&prefix))
        .collect::<Vec<_>>();
    orphaned.sort();
    orphaned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::test_support::{StoredKeychain, test_binding};

    #[test]
    fn argument_splitting_honors_quotes_and_escapes() {
        assert_eq!(
            split_args(r#"npx -y "@scope/pkg with space" 'single quoted' plain"#).unwrap(),
            ["npx", "-y", "@scope/pkg with space", "single quoted", "plain"]
        );
        assert_eq!(split_args(r#"one\ two three"#).unwrap(), ["one two", "three"]);
        assert_eq!(split_args("\"\"").unwrap(), [String::new()]);
        assert_eq!(split_args("   ").unwrap(), Vec::<String>::new());
        assert!(split_args("\"unterminated").is_err());
        assert!(split_args("dangling\\").is_err());
    }

    #[test]
    fn prompted_env_names_use_env_rule_and_headers_use_token_rule() {
        assert!(validate_env_name("API_KEY"));
        assert!(!validate_header_name("Bearer: abc"), "colon is not a header token");
        assert!(validate_header_name("X-API-Key"));
    }

    #[test]
    fn trust_prompt_fails_closed_on_eof_and_errors() {
        use ee_mcp::trust::ExternalTrustMode;
        assert_eq!(trust_choice(Ok(String::new())), Some(ExternalTrustMode::Pinned));
        assert_eq!(trust_choice(Ok(String::from(" y "))), Some(ExternalTrustMode::Pinned));
        assert_eq!(
            trust_choice(Ok(String::from("unrestricted"))),
            Some(ExternalTrustMode::Unrestricted)
        );
        assert_eq!(trust_choice(Ok(String::from("n"))), None);
        assert_eq!(trust_choice(Ok(String::from("no"))), None);
        assert_eq!(
            trust_choice(Err(String::from("setup input closed"))),
            None,
            "EOF must leave the server untrusted"
        );
        assert_eq!(trust_choice(Err(String::from("cannot read setup input"))), None);
    }

    #[test]
    fn orphaned_secret_names_match_only_the_removed_server_namespace() {
        let temp = tempfile::tempdir().unwrap();
        let store = SecretStore::new(
            Box::new(StoredKeychain::new()),
            test_binding(),
            temp.path().join("vault.json"),
        );
        for name in [
            "mcp.github.env.GITHUB_TOKEN",
            "mcp.github.headers.Authorization",
            "mcp.github-tools.env.TOKEN",
            "mcp.other.env.TOKEN",
            "agent.github.KEY",
        ] {
            store.set(&SecretName::new(name).unwrap(), &Zeroizing::new(String::from("v"))).unwrap();
        }

        assert_eq!(
            orphaned_secret_names(&store, "github"),
            ["mcp.github.env.GITHUB_TOKEN", "mcp.github.headers.Authorization"]
        );
        assert!(orphaned_secret_names(&store, "absent").is_empty());
    }
}
