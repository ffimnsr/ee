//! Canonical trust command dispatch for `ee trust` and `ee trust`.

use std::io;

use crate::args::{McpTrustCommands, TrustCommands, WorkspaceTrustCommands};

pub(crate) fn run(command: Option<TrustCommands>, json: bool) -> io::Result<()> {
    match command {
        None | Some(TrustCommands::Status) => crate::trust_status_cmd::cmd_trust_overview(json),
        Some(TrustCommands::Workspace { command }) => run_workspace(command, json),
        Some(TrustCommands::Terminal { command }) => {
            crate::workspace_trust::cli::run_terminal_trust(command, json)
        }
        Some(TrustCommands::Mcp { command }) => run_mcp(command, json),
    }
}

fn run_workspace(command: WorkspaceTrustCommands, json: bool) -> io::Result<()> {
    match command {
        WorkspaceTrustCommands::Grant => crate::workspace_trust::cmd_trust_grant(),
        WorkspaceTrustCommands::Revoke => crate::workspace_trust::cmd_trust_revoke(),
        WorkspaceTrustCommands::Status => crate::workspace_trust::cmd_trust_status(json),
    }
}

fn run_mcp(command: McpTrustCommands, json: bool) -> io::Result<()> {
    match command {
        McpTrustCommands::Tools { server, json } => {
            crate::mcp_trust::cmd_mcp_trust_tools(&server, json)
        }
        McpTrustCommands::Grant {
            server,
            transport,
            all_tools,
            unrestricted,
            read,
            create,
            write,
            delete,
            execute_tool,
        } => crate::mcp_trust::cmd_mcp_trust_grant(&crate::mcp_trust::GrantOptions {
            server: &server,
            transport,
            all_tools,
            unrestricted,
            read: &read,
            create: &create,
            write: &write,
            delete: &delete,
            execute_tool: &execute_tool,
        }),
        McpTrustCommands::Revoke { server, transport } => {
            crate::mcp_trust::cmd_mcp_trust_revoke(&server, transport)
        }
        McpTrustCommands::Status { server } => {
            crate::mcp_trust::cmd_mcp_trust_status(server.as_deref(), json)
        }
    }
}
