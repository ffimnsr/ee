//! `ee do config` commands.
use super::*;

pub(crate) fn cmd_config_init(scope: config::ConfigScope) {
    match config::init_config(scope) {
        Ok(path) => println!("created config template: {}", path.display()),
        Err(err) => {
            exit_cli_error(&err);
        }
    }
}

pub(crate) fn cmd_config_show(json: bool) {
    match config::merged_config_document(None) {
        Ok(text) => {
            if !json {
                print!("{text}");
                return;
            }
            let value: toml::Value = match toml::from_str(&text) {
                Ok(value) => value,
                Err(error) => {
                    exit_cli_error(&format!("cannot parse merged config: {error}"));
                }
            };
            match serde_json::to_string_pretty(&value) {
                Ok(encoded) => println!("{encoded}"),
                Err(error) => exit_cli_error(&format!("cannot render config JSON: {error}")),
            }
        }
        Err(err) => {
            exit_cli_error(&err);
        }
    }
}

pub(crate) fn cmd_config_get(scope: config::ConfigScope, key: &str) {
    match config::get_config_value(scope, key) {
        Ok(Some(value)) => println!("{value}"),
        Ok(None) => {
            exit_cli_message(&format!("config key `{key}` not found"));
        }
        Err(err) => {
            exit_cli_error(&err);
        }
    }
}

pub(crate) fn cmd_config_set(scope: config::ConfigScope, key: &str, value: &str) {
    match config::set_config_value(scope, key, value) {
        Ok(path) => println!("set {key} in {}", path.display()),
        Err(err) => {
            exit_cli_error(&err);
        }
    }
}

#[cfg(feature = "agents")]
pub(crate) fn cmd_config_setup_agent(user: bool, advanced: bool) {
    if let Err(error) = agent_setup::run(user, advanced) {
        exit_cli_error_context("agent setup failed", &error);
    }
}

#[cfg(not(feature = "agents"))]
pub(crate) fn cmd_config_setup_agent(_user: bool, _advanced: bool) {
    exit_cli_message("agent setup unavailable (rebuild ee with `--features agents`)");
}

#[cfg(feature = "agents")]
pub(crate) fn cmd_config_setup_mcp(user: bool) {
    if let Err(error) = mcp_setup::run(user) {
        exit_cli_error_context("MCP setup failed", &error);
    }
}

#[cfg(not(feature = "agents"))]
pub(crate) fn cmd_config_setup_mcp(_user: bool) {
    exit_cli_message("MCP setup unavailable (rebuild ee with `--features agents`)");
}
