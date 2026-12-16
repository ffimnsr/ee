//! Canonical trust command dispatch for `ee trust` and `ee trust`.

use std::io;

use crate::args::{TrustCommands, WorkspaceTrustCommands};

pub(crate) fn run(command: Option<TrustCommands>, json: bool) -> io::Result<()> {
    match command {
        None | Some(TrustCommands::Status) => crate::trust_status_cmd::cmd_trust_overview(json),
        Some(TrustCommands::Workspace { command }) => run_workspace(command, json),
        Some(TrustCommands::Terminal { command }) => {
            crate::workspace_trust::cli::run_terminal_trust(command, json)
        }
    }
}

fn run_workspace(command: WorkspaceTrustCommands, json: bool) -> io::Result<()> {
    match command {
        WorkspaceTrustCommands::Grant => crate::workspace_trust::cmd_trust_grant(),
        WorkspaceTrustCommands::Revoke => crate::workspace_trust::cmd_trust_revoke(),
        WorkspaceTrustCommands::Status => crate::workspace_trust::cmd_trust_status(json),
    }
}
