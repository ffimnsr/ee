//! Shared CLI notices for terminal-execution grants.

use crate::config::{TerminalSandboxMode, load_config};

/// Prints the sandbox policy line for one unrestricted grant. `scope` names
/// the affected route (native ACP v1 terminal or MCP terminal).
pub(crate) fn print_unrestricted_sandbox_notice(scope: &str) {
    let settings = load_config(None);
    let sandbox = &settings.agents.sandbox.terminal;
    if sandbox.mode == TerminalSandboxMode::Off {
        println!(
            "warning: --unrestricted is active while terminal sandbox mode is off; accepted {scope} commands run unsandboxed"
        );
    } else {
        println!(
            "--unrestricted {scope} commands run inside the terminal sandbox (mode={}, network={})",
            sandbox.mode.label(),
            sandbox.network.label()
        );
    }
}
