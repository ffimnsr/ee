//! Sandbox configuration merging.

use super::*;

pub(crate) fn merge_sandbox(
    settings: &mut SandboxSettings,
    patch: &AgentSandboxToml,
    kind: ConfigLayerKind,
) {
    if !kind.is_host_global() {
        eprintln!(
            "ee: warning: {kind} agents.sandbox is host-global only; ignoring layer",
            kind = kind.label()
        );
        return;
    }
    merge_sandbox_fields(
        "agents.sandbox",
        patch.common.read.as_deref(),
        patch.common.network.as_deref(),
        patch.common.on_unavailable.as_deref(),
        patch.common.write_paths.as_ref(),
        patch.common.limits.as_ref(),
        SandboxFields {
            read: &mut settings.terminal.read,
            network: &mut settings.terminal.network,
            on_unavailable: &mut settings.terminal.on_unavailable,
            write_paths: &mut settings.terminal.write_paths,
            limits: &mut settings.terminal.limits,
        },
    );
    // Agent processes share only `read` from the root table. Their network and
    // unavailable-backend defaults stay `allow`/`deny`; inheriting the
    // terminal defaults would either cut model access or silently weaken the
    // agent-process fail-closed policy.
    merge_sandbox_fields(
        "agents.sandbox",
        patch.common.read.as_deref(),
        None,
        None,
        patch.common.write_paths.as_ref(),
        patch.common.limits.as_ref(),
        SandboxFields {
            read: &mut settings.agent_process.read,
            network: &mut settings.agent_process.network,
            on_unavailable: &mut settings.agent_process.on_unavailable,
            write_paths: &mut settings.agent_process.write_paths,
            limits: &mut settings.agent_process.limits,
        },
    );
    if let Some(terminal) = &patch.terminal {
        merge_terminal_sandbox(&mut settings.terminal, terminal);
    }
    if let Some(agent_process) = &patch.agent_process {
        merge_agent_process_sandbox(&mut settings.agent_process, agent_process);
    }
}

fn merge_terminal_sandbox(
    settings: &mut TerminalSandboxSettings,
    patch: &AgentTerminalSandboxToml,
) {
    if let Some(mode) = patch.mode.as_deref() {
        match TerminalSandboxMode::parse(mode) {
            Ok(mode) => settings.mode = mode,
            Err(error) => eprintln!("ee: warning: invalid agents.sandbox.terminal.mode: {error}"),
        }
    }
    merge_sandbox_fields(
        "agents.sandbox.terminal",
        patch.common.read.as_deref(),
        patch.common.network.as_deref(),
        patch.common.on_unavailable.as_deref(),
        patch.common.write_paths.as_ref(),
        patch.common.limits.as_ref(),
        SandboxFields {
            read: &mut settings.read,
            network: &mut settings.network,
            on_unavailable: &mut settings.on_unavailable,
            write_paths: &mut settings.write_paths,
            limits: &mut settings.limits,
        },
    );
}

fn merge_agent_process_sandbox(
    settings: &mut AgentProcessSandboxSettings,
    patch: &AgentProcessSandboxToml,
) {
    if let Some(mode) = patch.mode.as_deref() {
        match AgentProcessSandboxMode::parse(mode) {
            Ok(mode) => settings.mode = mode,
            Err(error) => {
                eprintln!("ee: warning: invalid agents.sandbox.agent_process.mode: {error}")
            }
        }
    }
    merge_sandbox_fields(
        "agents.sandbox.agent_process",
        patch.common.read.as_deref(),
        patch.common.network.as_deref(),
        patch.common.on_unavailable.as_deref(),
        patch.common.write_paths.as_ref(),
        patch.common.limits.as_ref(),
        SandboxFields {
            read: &mut settings.read,
            network: &mut settings.network,
            on_unavailable: &mut settings.on_unavailable,
            write_paths: &mut settings.write_paths,
            limits: &mut settings.limits,
        },
    );
}

fn merge_sandbox_fields(
    label: &str,
    read: Option<&str>,
    network: Option<&str>,
    on_unavailable: Option<&str>,
    write_paths: Option<&Vec<String>>,
    limits: Option<&SandboxLimitsToml>,
    fields: SandboxFields<'_>,
) {
    if let Some(read) = read {
        match ee_sandbox::ReadAccess::parse(read) {
            Ok(value) => *fields.read = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.read: {error}"),
        }
    }
    if let Some(network) = network {
        match ee_sandbox::NetworkAccess::parse(network) {
            Ok(value) => *fields.network = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.network: {error}"),
        }
    }
    if let Some(value) = on_unavailable {
        match SandboxUnavailable::parse(value) {
            Ok(value) => *fields.on_unavailable = value,
            Err(error) => eprintln!("ee: warning: invalid {label}.on_unavailable: {error}"),
        }
    }
    if let Some(paths) = write_paths {
        *fields.write_paths =
            paths.iter().filter(|path| !path.trim().is_empty()).map(PathBuf::from).collect();
    }
    if let Some(limits) = limits {
        *fields.limits = parse_terminal_limits(limits);
    }
}

fn parse_terminal_limits(limits: &SandboxLimitsToml) -> ee_sandbox::ProcessLimits {
    let positive = |value: Option<u64>| value.filter(|value| *value > 0);
    ee_sandbox::ProcessLimits {
        wall_seconds: positive(limits.wall_seconds),
        max_rss_bytes: positive(limits.max_rss_bytes),
        max_cpu_seconds: positive(limits.max_cpu_seconds),
        max_open_files: positive(limits.max_open_files),
        max_file_bytes: positive(limits.max_file_bytes),
        max_processes: positive(limits.max_processes),
    }
}

/// Approval-classifier mode selector (`off` or `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ClassifierMode {
    #[default]
    Off,
    Auto,
}
