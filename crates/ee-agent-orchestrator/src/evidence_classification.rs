//! Classifies tool executions into completion-evidence roles.
//!
//! The stop gate previously treated every tool name containing `valid`,
//! `test`, or `check` as validation evidence. That both missed real validation
//! run through a terminal and accepted unrelated names. This module owns the
//! classification policy:
//!
//! - explicit tool-name tokens (`cargo_check`, `ee_get_diagnostics`, ...),
//! - terminal command intent for `create_terminal` / `ee_terminal_create`,
//! - diagnostics and diff-review observation.
//!
//! Classification never upgrades a failed execution. It only decides which
//! evidence bucket an execution log entry belongs to.

use std::path::Path;

use crate::tools::ToolExecutionLogEntry;

/// Returns whether a tool name is a validation tool by token, not substring.
#[must_use]
pub fn is_validation_tool_name(name: &str) -> bool {
    name_tokens(name).any(is_validation_token)
}

/// Returns whether a tool name observes diagnostics.
#[must_use]
pub fn is_diagnostics_tool_name(name: &str) -> bool {
    name_tokens(name).any(is_diagnostics_token)
}

/// Returns whether a tool name observes a diff review.
#[must_use]
pub fn is_diff_review_tool_name(name: &str) -> bool {
    name_tokens(name).any(is_diff_token)
}

/// Returns whether the tool belongs to the interactive PTY session family.
///
/// Interactive session output and screen snapshots are observation only; they
/// can never become validation, diagnostics, or diff-review evidence.
#[must_use]
pub(crate) fn is_interactive_pty_tool_name(name: &str) -> bool {
    matches!(
        name,
        "ee_terminal_open"
            | "ee_terminal_list"
            | "ee_terminal_input"
            | "ee_terminal_resize"
            | "ee_terminal_screen"
            | "ee_terminal_wait_activity"
    )
}

/// Returns whether an execution log entry is validation evidence.
#[must_use]
pub fn is_validation_log_entry(entry: &ToolExecutionLogEntry) -> bool {
    !is_interactive_pty_tool_name(&entry.tool_name)
        && (is_validation_tool_name(&entry.tool_name)
            || terminal_command(entry).is_some_and(|command| command_is_validation(&command)))
}

/// Returns whether an execution log entry observes diagnostics.
#[must_use]
pub fn is_diagnostics_log_entry(entry: &ToolExecutionLogEntry) -> bool {
    !is_interactive_pty_tool_name(&entry.tool_name) && is_diagnostics_tool_name(&entry.tool_name)
}

/// Returns whether an execution log entry observes a diff review.
#[must_use]
pub fn is_diff_review_log_entry(entry: &ToolExecutionLogEntry) -> bool {
    !is_interactive_pty_tool_name(&entry.tool_name)
        && (is_diff_review_tool_name(&entry.tool_name)
            || terminal_command(entry).is_some_and(|command| command_is_diff_review(&command)))
}

/// Returns whether the tool starts an agent terminal.
#[must_use]
pub(crate) fn is_terminal_create_tool(name: &str) -> bool {
    matches!(name, "create_terminal" | "ee_terminal_create")
}

/// Returns whether the tool waits for an agent terminal to exit.
#[must_use]
pub(crate) fn is_terminal_wait_tool(name: &str) -> bool {
    matches!(name, "wait_for_terminal_exit" | "ee_terminal_wait" | "ee_terminal_wait_long")
}

/// Returns the terminal id a wait request targets.
#[must_use]
pub(crate) fn terminal_wait_id(entry: &ToolExecutionLogEntry) -> Option<String> {
    entry.arguments.get("terminal_id").and_then(serde_json::Value::as_str).map(str::to_owned)
}

/// Returns the terminal id created by a successful create call. The ee MCP
/// tool returns the id as its result text; the native bridge tool returns it
/// inside structured output.
#[must_use]
pub(crate) fn terminal_created_id(entry: &ToolExecutionLogEntry) -> Option<String> {
    if let Some(id) = entry
        .structured_output
        .as_ref()
        .and_then(|value| value.get("terminal_id").or_else(|| value.get("terminalId")))
        .and_then(serde_json::Value::as_str)
    {
        return Some(id.to_owned());
    }
    let trimmed = entry.summary.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace)).then(|| trimmed.to_owned())
}

/// Terminal wait lifecycle observed in the execution log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalWaitObservation {
    /// The wait returned without terminal exit (for example a bounded timeout).
    Running,
    /// The terminal exited, with its code when reported.
    Exited(Option<i32>),
    /// The wait tool itself failed or reported a timed-out cleanup.
    Failed,
}

/// Parses one terminal wait entry's structured result or JSON summary.
#[must_use]
pub(crate) fn terminal_wait_observation(entry: &ToolExecutionLogEntry) -> TerminalWaitObservation {
    if !entry.success {
        return TerminalWaitObservation::Failed;
    }
    let value = entry
        .structured_output
        .clone()
        .or_else(|| serde_json::from_str::<serde_json::Value>(&entry.summary).ok());
    let Some(value) = value else {
        return TerminalWaitObservation::Running;
    };
    if value.get("timed_out").or_else(|| value.get("timedOut")).and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return TerminalWaitObservation::Failed;
    }
    if value.get("completed").and_then(serde_json::Value::as_bool) == Some(false) {
        return TerminalWaitObservation::Running;
    }
    let status = value.get("exitStatus").or_else(|| value.get("exit_status")).unwrap_or(&value);
    let exit_code = status
        .get("exitCode")
        .or_else(|| status.get("exit_code"))
        .and_then(serde_json::Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    TerminalWaitObservation::Exited(exit_code)
}

/// Returns the command that produced validation evidence.
///
/// Terminal entries join the executable and explicit argv; server-side
/// validation tools fall back to their stable tool name.
#[must_use]
pub fn validation_command_for_entry(entry: &ToolExecutionLogEntry) -> String {
    terminal_command(entry).unwrap_or_else(|| entry.tool_name.clone())
}

/// Returns whether a terminal command is a validation command.
#[must_use]
pub fn command_is_validation(command: &str) -> bool {
    let words = command_words(command);
    if words.is_empty() {
        return false;
    }
    let first = basename(&words[0]);
    if matches!(
        first,
        "pytest" | "jest" | "vitest" | "mocha" | "ctest" | "tox" | "nox" | "cargo-nextest"
    ) {
        return true;
    }
    for pair in words.windows(2) {
        let program = basename(&pair[0]);
        let subcommand = pair[1].as_str();
        if program == "cargo"
            && matches!(subcommand, "test" | "check" | "clippy" | "nextest" | "build")
        {
            return true;
        }
        if program == "go" && matches!(subcommand, "test" | "vet") {
            return true;
        }
        if matches!(program, "npm" | "pnpm" | "yarn" | "bun") && subcommand == "test" {
            return true;
        }
        if matches!(program, "make" | "just" | "task" | "mage")
            && matches!(subcommand, "test" | "check" | "lint" | "validate")
        {
            return true;
        }
        if matches!(program, "dotnet" | "mvn" | "gradle" | "gradlew" | "mix" | "deno")
            && matches!(subcommand, "test" | "check" | "verify" | "build")
        {
            return true;
        }
        if matches!(program, "npx" | "pnpx" | "bunx")
            && matches!(subcommand, "pytest" | "jest" | "vitest" | "mocha" | "tsc")
        {
            return true;
        }
    }
    for triple in words.windows(3) {
        let program = basename(&triple[0]);
        let verb = triple[1].as_str();
        let task = triple[2].as_str();
        if matches!(program, "npm" | "pnpm" | "yarn" | "bun")
            && verb == "run"
            && matches!(task, "test" | "lint" | "check" | "validate")
        {
            return true;
        }
        if matches!(program, "python" | "python3")
            && verb == "-m"
            && matches!(task, "pytest" | "unittest")
        {
            return true;
        }
        if program == "cargo" && verb == "fmt" && task == "--check" {
            return true;
        }
        if program == "pnpm"
            && verb == "exec"
            && matches!(task, "jest" | "vitest" | "pytest" | "tsc")
        {
            return true;
        }
    }
    false
}

/// Returns whether a terminal command reviews a diff.
#[must_use]
pub fn command_is_diff_review(command: &str) -> bool {
    let words = command_words(command);
    words.first().is_some_and(|word| basename(word) == "diff")
        || words
            .windows(2)
            .any(|pair| basename(&pair[0]) == "git" && matches!(pair[1].as_str(), "diff" | "show"))
}

pub(crate) fn terminal_command(entry: &ToolExecutionLogEntry) -> Option<String> {
    if !is_terminal_create_tool(&entry.tool_name) {
        return None;
    }
    let command = entry.arguments.get("command").and_then(serde_json::Value::as_str)?;
    let args = entry
        .arguments
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|values| values.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if args.is_empty() {
        return Some(command.to_owned());
    }
    Some(format!("{command} {}", args.join(" ")))
}

fn name_tokens(name: &str) -> impl Iterator<Item = &str> {
    name.split(['_', '-', '.']).filter(|token| !token.is_empty())
}

fn is_validation_token(token: &str) -> bool {
    matches!(
        token,
        "test"
            | "tests"
            | "testing"
            | "check"
            | "checks"
            | "checking"
            | "lint"
            | "lints"
            | "linting"
            | "valid"
            | "validate"
            | "validation"
            | "verify"
            | "verification"
    )
}

fn is_diagnostics_token(token: &str) -> bool {
    matches!(token, "diagnostic" | "diagnostics")
}

fn is_diff_token(token: &str) -> bool {
    matches!(token, "diff" | "diffs")
}

fn command_words(command: &str) -> Vec<String> {
    command
        .to_ascii_lowercase()
        .split(|character: char| {
            character.is_whitespace()
                || matches!(character, ';' | '&' | '|' | '(' | ')' | '{' | '}' | '\n' | '\r')
        })
        .map(|word| word.trim_matches(|character| matches!(character, '"' | '\'' | '`')))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

fn basename(word: &str) -> &str {
    Path::new(word).file_name().and_then(|name| name.to_str()).unwrap_or(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::SideEffectClass;
    use serde_json::json;

    fn entry(name: &str, arguments: serde_json::Value) -> ToolExecutionLogEntry {
        ToolExecutionLogEntry {
            tool_call_id: "tc-1".into(),
            tool_name: name.into(),
            side_effect_class: Some(SideEffectClass::Execute),
            arguments,
            success: true,
            summary: "done".into(),
            structured_output: None,
        }
    }

    #[test]
    fn terminal_cargo_test_is_validation_evidence() {
        assert!(is_validation_log_entry(&entry(
            "create_terminal",
            json!({ "command": "cargo test --quiet" }),
        )));
        assert!(is_validation_log_entry(&entry(
            "ee_terminal_create",
            json!({ "command": "cd crates/ee && cargo test --quiet some_test" }),
        )));
        assert!(is_validation_log_entry(&entry(
            "ee_terminal_create",
            json!({
                "command": "bash",
                "args": ["-lc", "cd /work && cargo fmt --all -- --check && cargo test --quiet"],
            }),
        )));
    }

    #[test]
    fn terminal_shell_argv_is_reconstructed_for_commands() {
        let validation = entry(
            "ee_terminal_create",
            json!({
                "command": "bash",
                "args": ["-lc", "cargo fmt --all && cargo clippy --all-targets && cargo test --quiet"],
            }),
        );
        assert_eq!(
            validation_command_for_entry(&validation),
            "bash -lc cargo fmt --all && cargo clippy --all-targets && cargo test --quiet"
        );
        let non_validation =
            entry("ee_terminal_create", json!({ "command": "bash", "args": ["-lc", "ls"] }));
        assert!(!is_validation_log_entry(&non_validation));
        let diff = entry(
            "ee_terminal_create",
            json!({ "command": "bash", "args": ["-c", "git diff -- src/lib.rs"] }),
        );
        assert!(is_diff_review_log_entry(&diff));
    }

    #[test]
    fn terminal_wait_observation_reads_structured_exit_state() {
        let mut wait = entry(
            "ee_terminal_wait_long",
            json!({ "terminal_id": "term-1", "timeout_ms": 30_000 }),
        );
        wait.structured_output =
            Some(json!({ "completed": true, "exitStatus": { "exitCode": 0 } }));
        assert_eq!(terminal_wait_observation(&wait), TerminalWaitObservation::Exited(Some(0)));
        wait.structured_output =
            Some(json!({ "completed": true, "exitStatus": { "exitCode": 101 } }));
        assert_eq!(terminal_wait_observation(&wait), TerminalWaitObservation::Exited(Some(101)));
        wait.structured_output = Some(json!({ "completed": false, "exitStatus": null }));
        assert_eq!(terminal_wait_observation(&wait), TerminalWaitObservation::Running);
        wait.structured_output = Some(json!({ "timed_out": true }));
        assert_eq!(terminal_wait_observation(&wait), TerminalWaitObservation::Failed);
        wait.success = false;
        wait.structured_output = None;
        assert_eq!(terminal_wait_observation(&wait), TerminalWaitObservation::Failed);
    }

    #[test]
    fn common_validation_commands_are_recognized() {
        for command in [
            "cargo check",
            "cargo clippy -- -D warnings",
            "npm test",
            "npm run test",
            "pnpm exec vitest run",
            "python -m pytest tests/",
            "go test ./...",
            "make check",
            "dotnet test",
            "deno check src/mod.ts",
        ] {
            assert!(command_is_validation(command), "{command}");
        }
    }

    #[test]
    fn non_validation_commands_are_not_validation() {
        for command in ["cargo fmt", "ls", "cat Cargo.toml", "git status"] {
            assert!(!command_is_validation(command), "{command}");
        }
    }

    #[test]
    fn terminal_git_diff_is_diff_review_evidence() {
        let diff = entry("ee_terminal_create", json!({ "command": "git diff -- src/lib.rs" }));
        assert!(is_diff_review_log_entry(&diff));
        assert!(!is_validation_log_entry(&diff));
    }

    #[test]
    fn interactive_pty_tools_never_become_validation_or_observation_evidence() {
        for name in [
            "ee_terminal_open",
            "ee_terminal_list",
            "ee_terminal_input",
            "ee_terminal_resize",
            "ee_terminal_screen",
            "ee_terminal_wait_activity",
        ] {
            let mut pty = entry(
                name,
                json!({
                    "command": "cargo test --quiet",
                    "terminal_id": "term-pty",
                    "input": "pytest\n",
                }),
            );
            pty.structured_output = Some(json!({
                "activity": "exit",
                "exitStatus": { "exitCode": 0 },
                "running": false,
                "output": "test result: ok",
            }));
            assert!(!is_validation_tool_name(name), "{name}");
            assert!(!is_validation_log_entry(&pty), "{name}");
            assert!(!is_diagnostics_log_entry(&pty), "{name}");
            assert!(!is_diff_review_log_entry(&pty), "{name}");
        }
    }

    #[test]
    fn token_matching_does_not_accept_substrings() {
        assert!(!is_validation_tool_name("contest"));
        assert!(!is_validation_tool_name("checkout"));
        assert!(is_validation_tool_name("cargo_check"));
        assert!(is_diagnostics_tool_name("ee_diagnostics"));
        assert!(is_diff_review_tool_name("ee_git_diff"));
    }

    #[test]
    fn validation_command_uses_terminal_command_string() {
        let validation = entry("ee_terminal_create", json!({ "command": "cargo test --quiet" }));
        assert_eq!(validation_command_for_entry(&validation), "cargo test --quiet");
        let tool = entry("cargo_check", json!({}));
        assert_eq!(validation_command_for_entry(&tool), "cargo_check");
    }
}
