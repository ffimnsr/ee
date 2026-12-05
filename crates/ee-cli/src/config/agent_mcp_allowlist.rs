//! Per-agent MCP server allowlist validation and merge/serialization helpers.
//!
//! The allowlist lives on `[agents.servers.<id>]` as `mcp_servers`. Omitted
//! forwards every configured MCP server, an explicit empty list forwards none,
//! and the built-in `ee` proxy is always attached independently.

use std::collections::BTreeSet;

use super::agent_servers::AgentServerSettings;
use super::raw::AgentServerToml;

pub(super) fn validate(agent_id: &str, allowlist: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for server_id in allowlist {
        if !super::mcp::validate_server_id(server_id) {
            return Err(format!(
                "agents.servers.{agent_id}.mcp_servers contains invalid server id {server_id:?}"
            ));
        }
        if !seen.insert(server_id) {
            return Err(format!(
                "agents.servers.{agent_id}.mcp_servers contains duplicate id {server_id:?}"
            ));
        }
    }
    Ok(())
}

/// A layer that sets `mcp_servers` replaces the allowlist; a layer that omits
/// it inherits the lower-priority selection.
pub(super) fn merge(
    server: &AgentServerToml,
    existing: Option<&AgentServerSettings>,
) -> Option<BTreeSet<String>> {
    server
        .mcp_servers
        .as_ref()
        .map(|servers| servers.iter().cloned().collect())
        .or_else(|| existing.and_then(|server| server.mcp_servers.clone()))
}

pub(super) fn to_toml(settings: &AgentServerSettings) -> Option<Vec<String>> {
    settings.mcp_servers.as_ref().map(|servers| servers.iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlists_reject_invalid_and_duplicate_ids() {
        assert!(validate("gh", &[String::from("atlas"), String::from("remote")]).is_ok());
        assert!(validate("gh", &[String::from("atlas"), String::from("atlas")]).is_err());
        assert!(validate("gh", &[String::from("bad id")]).is_err());
    }

    #[test]
    fn higher_layer_replaces_and_omission_inherits() {
        let set = |ids: &[&str]| ids.iter().map(|id| String::from(*id)).collect::<BTreeSet<_>>();
        let existing = AgentServerSettings {
            label: None,
            command: String::from("agent"),
            args: Vec::new(),
            env: Default::default(),
            cwd: None,
            protocol: Default::default(),
            mcp_servers: Some(set(&["atlas"])),
            runtime: Default::default(),
        };
        let omitted =
            AgentServerToml { command: Some(String::from("agent-2")), ..Default::default() };
        assert_eq!(merge(&omitted, Some(&existing)), Some(set(&["atlas"])));

        let explicit = AgentServerToml {
            command: Some(String::from("agent-2")),
            mcp_servers: Some(vec![String::from("remote")]),
            ..Default::default()
        };
        assert_eq!(merge(&explicit, Some(&existing)), Some(set(&["remote"])));
        let none = AgentServerToml {
            command: Some(String::from("agent-2")),
            mcp_servers: Some(Vec::new()),
            ..Default::default()
        };
        assert_eq!(merge(&none, Some(&existing)), Some(BTreeSet::new()));
    }
}
