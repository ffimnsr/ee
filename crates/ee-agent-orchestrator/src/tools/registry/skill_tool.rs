//! Built-in `load_skill` tool.

use ee_agent_acp_server::ClientBridge;
use tokio::sync::watch;

use crate::tool_dependencies::{ToolDataClass, ToolDependency};
use crate::tools::definition::{
    ToolCallContext, ToolDefinition, ToolErrorKind, ToolFuture, ToolResult,
};

use super::{ServerTool, invalid_args, optional_string_arg};

/// Read-only skill manifest loader.
///
/// The prompt advertises a bounded skill catalog; the model reads a body only
/// when it needs one. Paths are resolved against the active workspace scope
/// and canonicalized so symlink escapes are rejected.
#[derive(Clone)]
pub(super) struct LoadSkillTool;

impl ServerTool for LoadSkillTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "load_skill",
            "Loads the full SKILL.md for a skill listed in the prompt catalog",
        )
        .input_schema(serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "path": { "type": "string" },
            },
            "required": [],
        }))
        .dependency(ToolDependency::new().produces(vec![ToolDataClass::FileText]))
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        _client: ClientBridge,
        _cancel: watch::Receiver<bool>,
        context: ToolCallContext,
    ) -> ToolFuture<ToolResult> {
        Box::pin(async move {
            let name = optional_string_arg(&arguments, "name");
            let path = optional_string_arg(&arguments, "path");
            if name.as_deref().is_none_or(str::is_empty)
                && path.as_deref().is_none_or(str::is_empty)
            {
                return invalid_args(String::from(
                    "load_skill requires a skill name or path argument",
                ));
            }
            let roots = context
                .scope
                .as_ref()
                .map(|scope| scope.allowed_roots.clone())
                .filter(|roots| !roots.is_empty())
                .or_else(|| std::env::current_dir().ok().map(|cwd| vec![cwd]))
                .unwrap_or_default();
            let cwd = roots.first().cloned().unwrap_or_default();
            let config_root = crate::prompt::skills::user_config_root_from_env();
            match crate::prompt::skills::load_skill(
                name.as_deref(),
                path.as_deref(),
                &cwd,
                &roots,
                config_root.as_deref(),
            ) {
                Ok(skill) => {
                    let bytes = skill.content.len();
                    ToolResult::success_structured(
                        skill.content,
                        serde_json::json!({
                            "name": skill.name,
                            "path": skill.path.display().to_string(),
                            "scope": skill.scope.label(),
                            "bytes": bytes,
                        }),
                    )
                }
                Err(reason) => ToolResult::failure(ToolErrorKind::InvalidArguments, reason),
            }
        })
    }
}
