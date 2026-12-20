//! Command-mode terminal environment, argv, and exit-status rules.

use ee_agent_host::AgentError;
use ee_agent_protocol::{CreateTerminalRequest, EnvVariable, TerminalExitStatus};

use crate::policy::match_profile_entry;

/// Git variable that prevents read commands from taking optional index locks.
pub(crate) const GIT_OPTIONAL_LOCKS_ENV: &str = "GIT_OPTIONAL_LOCKS";

/// Environment names owned by the launching host. Agent-supplied terminal env
/// must never override them: they would forge the workspace-trust signal or
/// approval-classifier setting for nested `ee`/agent processes.
const RESERVED_TERMINAL_ENV: &[&str] = &[
    "EE_WORKSPACE_TRUSTED",
    "EE_APPROVAL_CLASSIFIER",
    "EE_APPROVAL_CLASSIFIER_MODEL",
    "EE_AGENT_SERVER_ID",
];

/// Whether an environment variable name looks secret-like.
///
/// Delegates to the shared host policy (single source of truth).
#[must_use]
pub(crate) fn is_secret_env_key(name: &str) -> bool {
    ee_agent_host::redact::is_secret_key(name)
}

/// Environment display values with secret values redacted (approval UI).
#[must_use]
pub(crate) fn redact_env_display(env: &[EnvVariable]) -> Vec<(String, String)> {
    env.iter()
        .map(|variable| {
            (
                variable.name.clone(),
                ee_agent_host::redact::redact_pair(&variable.name, &variable.value),
            )
        })
        .collect()
}

/// Strict shell identifiers only. `export {name}=` is built from this name, so
/// anything a shell could split, quote, or expand is rejected before approval.
#[must_use]
pub(crate) fn validate_env_name(name: &str) -> bool {
    let mut characters = name.chars();
    match characters.next() {
        Some(character) if character.is_ascii_alphabetic() || character == '_' => {}
        _ => return false,
    }
    characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

#[must_use]
pub(crate) fn is_reserved_env_name(name: &str) -> bool {
    RESERVED_TERMINAL_ENV.iter().any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Rejects terminal environment entries that are not safe to interpolate into
/// the persistent shell script or that claim host-owned authority.
pub(crate) fn validate_terminal_env(request: &CreateTerminalRequest) -> Result<(), AgentError> {
    validate_terminal_env_pairs(
        &request
            .env
            .iter()
            .map(|variable| (variable.name.clone(), variable.value.clone()))
            .collect::<Vec<_>>(),
    )
}

/// Rejects unsafe environment variable names for direct PTY requests.
pub(crate) fn validate_terminal_env_pairs(env: &[(String, String)]) -> Result<(), AgentError> {
    for (name, _) in env {
        if !validate_env_name(name) {
            return Err(AgentError::invalid_params(format!(
                "terminal env name {name:?} is not a valid shell identifier"
            )));
        }
        if is_reserved_env_name(name) {
            return Err(AgentError::invalid_params(format!(
                "terminal env name {name:?} is reserved by the host"
            )));
        }
    }
    Ok(())
}

/// Whether a command/args pair is one of the fixed, application-owned Git read
/// commands.
fn is_git_readonly_profile(command: &str, args: &[String]) -> bool {
    matches!(match_profile_entry(command, args), Some(("git_readonly", _)))
}

/// Child environment: the parent environment minus secret-like keys, overlaid
/// with explicitly configured values. Curated Git reads cannot take an
/// optional index lock, even when a caller supplied a conflicting environment.
#[must_use]
pub(crate) fn terminal_child_env(request: &CreateTerminalRequest) -> Vec<(String, String)> {
    let extra = request
        .env
        .iter()
        .map(|variable| (variable.name.clone(), variable.value.clone()))
        .collect::<Vec<_>>();
    terminal_child_env_for_parts(&request.command, &request.args, &extra)
}

/// Builds the child environment for direct command/argv execution (PTY mode).
#[must_use]
pub(crate) fn terminal_child_env_for_parts(
    command: &str,
    args: &[String],
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> =
        std::env::vars().filter(|(name, _)| !is_secret_env_key(name)).collect();
    env.extend(extra.iter().cloned());
    if is_git_readonly_profile(command, args) {
        env.retain(|(name, _)| name != GIT_OPTIONAL_LOCKS_ENV);
        env.push((String::from(GIT_OPTIONAL_LOCKS_ENV), String::from("0")));
    }
    env
}

/// Shell command text for an approved terminal request.
///
/// The ACP `command` field is agent-authored shell text. Explicit `args` are
/// appended as shell-quoted literals so an argument cannot alter that command.
#[must_use]
pub(crate) fn terminal_command_line(request: &CreateTerminalRequest) -> String {
    terminal_command_line_for_parts(&request.command, &request.args)
}

/// Shell command text for captured command/args metadata.
#[must_use]
pub(crate) fn terminal_command_line_for_parts(command: &str, args: &[String]) -> String {
    let mut command = command.to_owned();
    for arg in args {
        command.push(' ');
        command.push_str(&crate::terminal::shell_quote(arg));
    }
    command
}

#[cfg(unix)]
pub(super) fn signal_of(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| signal.to_string())
}

#[cfg(not(unix))]
pub(super) fn signal_of(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

#[must_use]
pub(super) fn exit_status_of(status: &std::process::ExitStatus) -> TerminalExitStatus {
    TerminalExitStatus::new()
        .exit_code(status.code().map(|code| code as u32))
        .signal(signal_of(status))
}
