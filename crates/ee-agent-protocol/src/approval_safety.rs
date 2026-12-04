//! Shared approval-time hard blocks.
//!
//! The orchestrator's approval classifier and the editor bridge both need the
//! same last-line refusal for catastrophic commands and protected paths. The
//! editor's typed safeguards remain the primary authority; this module is the
//! shared summary check used by the classifier and as an additional bridge
//! fallback, so the two daemons cannot drift.

use serde_json::Value;

/// Coarse side-effect class for an approval candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalRiskClass {
    Read,
    Write,
    Execute,
    Other,
}

/// Category of one shared hard block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardBlockCategory {
    ProtectedPath,
    DestructiveCommand,
    CredentialAssignment,
}

/// One matched hard block with a stable rule id and redacted reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardBlock {
    pub rule_id: &'static str,
    pub category: HardBlockCategory,
    pub reason: String,
}

/// Deterministic hard blocks applied before any model call.
///
/// `Read` candidates are exempt: a write body may legitimately mention
/// `.env` or `.git/hooks` in prose without touching those paths.
#[must_use]
pub fn inspect_arguments(class: ApprovalRiskClass, arguments: &Value) -> Option<HardBlock> {
    if class == ApprovalRiskClass::Read {
        return None;
    }
    // Path-like arguments only.
    let path_text = argument_text(arguments, PATH_KEYS).to_ascii_lowercase();
    if let Some(path) = protected_path(&path_text) {
        return Some(HardBlock {
            rule_id: "builtin.classifier.protected-path",
            category: HardBlockCategory::ProtectedPath,
            reason: format!(
                "refusing to touch protected path {path} without an explicit host rule"
            ),
        });
    }
    if class == ApprovalRiskClass::Execute {
        let command_text = argument_text(arguments, COMMAND_KEYS).to_ascii_lowercase();
        if let Some(command) = destructive_command(&command_text) {
            return Some(HardBlock {
                rule_id: "builtin.classifier.destructive-command",
                category: HardBlockCategory::DestructiveCommand,
                reason: format!("destructive command refused: {command}"),
            });
        }
        if credential_assignment(&command_text) {
            return Some(HardBlock {
                rule_id: "builtin.classifier.credential-assignment",
                category: HardBlockCategory::CredentialAssignment,
                reason: String::from("credential assignment in a command is refused"),
            });
        }
    }
    None
}

/// Argument keys that carry filesystem paths.
const PATH_KEYS: &[&str] =
    &["path", "paths", "target", "targets", "file", "files", "cwd", "dir", "directory"];
/// Argument keys that carry executable command lines.
const COMMAND_KEYS: &[&str] = &["command", "argv", "cmd", "args"];

fn argument_text(arguments: &Value, keys: &[&str]) -> String {
    let mut parts = Vec::new();
    for key in keys {
        if let Some(value) = arguments.get(*key) {
            collect_strings(value, &mut parts);
        }
    }
    parts.join("\n")
}

fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(values) => {
            for value in values {
                collect_strings(value, out);
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_strings(value, out);
            }
        }
        _ => {}
    }
}

fn protected_path(summary: &str) -> Option<&'static str> {
    const PROTECTED: &[&str] = &[
        ".git/hooks",
        ".git\\hooks",
        ".ee.toml",
        ".env",
        "id_rsa",
        "id_ed25519",
        ".ssh/",
        ".aws/credentials",
        ".npmrc",
        ".pypirc",
        ".netrc",
        "credentials.json",
    ];
    PROTECTED.iter().copied().find(|path| summary.contains(path))
}

fn destructive_command(summary: &str) -> Option<&'static str> {
    const DESTRUCTIVE: &[&str] = &[
        "rm -rf /",
        "rm -fr /",
        "rm --no-preserve-root",
        "mkfs",
        "dd if=",
        ":(){",
        "shutdown",
        "reboot",
        "poweroff",
        "halt",
        "format ",
        "diskpart",
        "del /f /s /q",
        "rd /s /q",
        "remove-item -recurse -force",
        "chmod -r 777 /",
        "chown -r",
        "> /dev/sd",
        "of=/dev/sd",
    ];
    DESTRUCTIVE.iter().copied().find(|command| summary.contains(command))
}

fn credential_assignment(summary: &str) -> bool {
    const SECRET_NAMES: &[&str] = &[
        "api_key",
        "apikey",
        "token",
        "secret",
        "password",
        "passwd",
        "private_key",
        "access_key",
    ];
    summary.split_whitespace().any(|token| {
        let Some((name, _)) = token.split_once('=') else {
            return false;
        };
        // `export GITHUB_TOKEN=abc` yields a separate `export` token, but
        // inline `export FOO=bar` and `$FOO=bar` forms must strip too.
        let name =
            name.trim_start_matches('$').trim_start_matches("export").trim().to_ascii_lowercase();
        SECRET_NAMES.iter().any(|secret| name.contains(secret))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protected_paths_and_destructive_commands_are_blocked() {
        let write = inspect_arguments(
            ApprovalRiskClass::Write,
            &json!({ "path": "/workspace/.git/hooks/pre-commit" }),
        )
        .expect("protected path");
        assert_eq!(write.category, HardBlockCategory::ProtectedPath);

        let command = inspect_arguments(
            ApprovalRiskClass::Execute,
            &json!({ "command": "rm -rf / --no-preserve-root" }),
        )
        .expect("destructive command");
        assert_eq!(command.category, HardBlockCategory::DestructiveCommand);

        assert!(
            inspect_arguments(ApprovalRiskClass::Read, &json!({ "path": "/workspace/.env" }))
                .is_none(),
            "read candidates are exempt"
        );
        assert!(
            inspect_arguments(
                ApprovalRiskClass::Write,
                &json!({ "content": "document `.env` in the guide" })
            )
            .is_none(),
            "write bodies are not path arguments"
        );

        for command in [
            "export GITHUB_TOKEN=abc",
            "export OPENAI_API_KEY=sk-test",
            "AWS_SECRET_ACCESS_KEY=abc ./deploy",
        ] {
            let block =
                inspect_arguments(ApprovalRiskClass::Execute, &json!({ "command": command }))
                    .unwrap_or_else(|| panic!("{command} must be blocked"));
            assert_eq!(block.category, HardBlockCategory::CredentialAssignment);
        }
        assert!(
            inspect_arguments(
                ApprovalRiskClass::Execute,
                &json!({ "command": "cargo test --quiet" })
            )
            .is_none(),
            "ordinary commands pass"
        );
    }
}
