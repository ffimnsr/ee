//! File-type validation rule inference.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default file-type → validation-tool inference rules.  Deterministic and
/// documented; rules only produce plan entries when the named tool is
/// registered with the runtime. Workspace-scoped defaults run once per
/// tool/command across changed files.
pub fn default_file_type_rules() -> BTreeMap<String, FileTypeRule> {
    let mut rules = BTreeMap::new();
    rules.insert(
        ".rs".into(),
        FileTypeRule::workspace("cargo_check", "cargo check", "compiles the Rust crate"),
    );
    rules.insert(
        ".toml".into(),
        FileTypeRule::workspace("cargo_check", "cargo check", "compiles the Rust crate"),
    );
    rules
        .insert(".py".into(), FileTypeRule::workspace("pytest", "pytest", "runs the Python tests"));
    rules.insert(
        ".js".into(),
        FileTypeRule::workspace("npm_test", "npm test", "runs the JavaScript tests"),
    );
    rules.insert(
        ".ts".into(),
        FileTypeRule::workspace("npm_test", "npm test", "runs the TypeScript tests"),
    );
    rules.insert(".go".into(), FileTypeRule::workspace("go_test", "go test", "runs the Go tests"));
    rules
}

/// One file-type → validation-tool inference rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileTypeRule {
    /// The registered tool the command maps to.
    pub tool_name: String,
    /// Human-readable command line, used for the plan entry and records.
    pub command: String,
    /// Human-readable description of the check.
    pub description: String,
    /// Argument template; the literal `"<path>"` string is replaced with the
    /// changed file path.
    pub argument_template: serde_json::Value,
}

impl FileTypeRule {
    /// Creates a rule whose arguments are `{"path": "<path>"}`.
    #[must_use]
    pub fn new(
        tool_name: impl Into<String>,
        command: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            tool_name: tool_name.into(),
            command: command.into(),
            description: description.into(),
            argument_template: serde_json::json!({ "path": "<path>" }),
        }
    }

    /// Creates a workspace-scoped rule with empty arguments.
    ///
    /// Matching changed files share the same command identity and arguments,
    /// so the planner emits one check per tool for the workspace.
    #[must_use]
    pub fn workspace(
        tool_name: impl Into<String>,
        command: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self::new(tool_name, command, description).with_argument_template(serde_json::json!({}))
    }

    /// Sets a custom argument template; `"<path>"` placeholders are replaced
    /// per changed file.
    #[must_use]
    pub fn with_argument_template(mut self, template: serde_json::Value) -> Self {
        self.argument_template = template;
        self
    }

    /// Renders the arguments for one changed file path.
    #[must_use]
    pub fn render_arguments(&self, path: &str) -> serde_json::Value {
        substitute_path(&self.argument_template, path)
    }
}

/// Replaces every literal `"<path>"` string in the value tree with `path`.
fn substitute_path(value: &serde_json::Value, path: &str) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) if text == "<path>" => {
            serde_json::Value::String(path.to_string())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(|item| substitute_path(item, path)).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter().map(|(key, value)| (key.clone(), substitute_path(value, path))).collect(),
        ),
        other => other.clone(),
    }
}
