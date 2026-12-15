//! Read-only enforcement policy for client-owned ACP critic sessions.
//!
//! Isolates inbound ACP request gating (`CriticReadOnlyHandler`), workspace
//! root validation, and non-blocking permission preflight
//! (`CriticReadOnlyPermissionDecider`) so a critic session can never mutate
//! workspace files, execute commands, or hang waiting on an unanswered
//! `session/request_permission` prompt.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ee_agent_protocol::{ToolCallUpdate, ToolKind};

use crate::error::AgentError;
use crate::inbound::{
    ClientRequest, ClientRequestHandler, ClientRequestResult, HandlerCapabilities,
};
use crate::permission::{AcpPermissionContext, AcpPermissionDecider, AcpPermissionDecision};

/// Native read-only tool names recognized case-insensitively across ACP agents.
const NATIVE_READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "read_text_file",
    "view",
    "view_file",
    "cat",
    "grep",
    "grep_search",
    "ripgrep",
    "rg",
    "glob",
    "search",
    "file_search",
    "codebase_search",
    "find",
    "find_by_name",
    "list_directory",
    "list_dir",
    "ls",
    "git_status",
    "git_diff",
    "get_diagnostics",
];

/// Raw-input JSON keys that commonly carry file or directory paths on ACP tools.
const PATH_INPUT_KEYS: &[&str] = &["path", "file_path", "file", "target_file", "directory"];

/// Restricts direct ACP requests and MCP backend dispatch independently of discovery.
struct CriticReadOnlyHandler {
    inner: Arc<dyn ClientRequestHandler>,
}

/// Wraps any inbound handler with the critic read-only gate. Every isolated
/// critic manager must use this, including warm pooled connections.
pub(crate) fn critic_read_only_handler(
    inner: Arc<dyn ClientRequestHandler>,
) -> Arc<dyn ClientRequestHandler> {
    Arc::new(CriticReadOnlyHandler { inner })
}

impl ClientRequestHandler for CriticReadOnlyHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        let inner = self.inner.capabilities();
        HandlerCapabilities {
            fs_read: inner.fs_read,
            fs_write: false,
            terminal: false,
            elicitation_form: false,
            elicitation_url: false,
            session_config_boolean: inner.session_config_boolean,
            proxy_discovery: inner.proxy_discovery,
            web_context: inner.web_context,
            workspace_memory_mutation_approval: false,
        }
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            if !critic_request_is_read_only(&request) {
                return Err(AgentError::NonOverridableDenied {
                    rule_id: "external_critic.read_only.v1".into(),
                    category: "critic_mutation".into(),
                });
            }
            self.inner.handle(request).await
        })
    }
}

fn critic_request_is_read_only(request: &ClientRequest) -> bool {
    match request {
        ClientRequest::ReadTextFile(_) => true,
        request if request.method().starts_with("_ee/") => {
            let tool = request.method().replacen("_ee/", "ee_", 1);
            ee_mcp::critic_read_only_tool_names(ee_mcp::ToolTransport::Acp).contains(&tool.as_str())
        }
        _ => false,
    }
}

/// Non-blocking ACP permission decider for isolated critic sessions.
///
/// Never returns [`AcpPermissionDecision::Ask`]: critic sessions run on a
/// private event channel with no user approval modal, so `Ask` would deadlock
/// the turn. Verified workspace-scoped read-only tools are auto-allowed (unless
/// the root decider explicitly denies them); every mutation, execution,
/// network fetch, traversal, or unknown tool is denied immediately.
#[derive(Debug)]
pub(crate) struct CriticReadOnlyPermissionDecider {
    inner: Option<Arc<dyn AcpPermissionDecider>>,
    worktree_roots: Vec<PathBuf>,
}

impl CriticReadOnlyPermissionDecider {
    pub(crate) fn new(
        inner: Option<Arc<dyn AcpPermissionDecider>>,
        worktree_roots: Vec<PathBuf>,
    ) -> Self {
        Self { inner, worktree_roots }
    }
}

impl AcpPermissionDecider for CriticReadOnlyPermissionDecider {
    fn decide(&self, context: &AcpPermissionContext<'_>) -> AcpPermissionDecision {
        if !tool_call_is_read_only(context.tool_call) {
            return AcpPermissionDecision::Deny;
        }
        if !tool_call_paths_allowed(context.tool_call, &self.worktree_roots) {
            return AcpPermissionDecision::Deny;
        }
        if let Some(inner) = &self.inner
            && inner.decide(context) == AcpPermissionDecision::Deny
        {
            return AcpPermissionDecision::Deny;
        }
        AcpPermissionDecision::Allow
    }
}

/// Whether `name` is an allowlisted EE critic read-only tool or a recognized
/// native read-only tool (case-insensitive).
pub(crate) fn is_read_only_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    if ee_mcp::critic_read_only_tool_names(ee_mcp::ToolTransport::Acp).contains(&trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    NATIVE_READ_ONLY_TOOLS.contains(&lower.as_str())
}

/// Extracts candidate file/directory paths from a tool call's `raw_input`.
pub(crate) fn extract_raw_input_paths(raw_input: Option<&serde_json::Value>) -> Vec<String> {
    let Some(object) = raw_input.and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for key in PATH_INPUT_KEYS {
        if let Some(value) = object.get(*key).and_then(serde_json::Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                paths.push(trimmed.to_string());
            }
        }
    }
    if let Some(entries) = object.get("paths").and_then(serde_json::Value::as_array) {
        for entry in entries {
            if let Some(value) = entry.as_str() {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    paths.push(trimmed.to_string());
                }
            }
        }
    }
    paths
}

fn tool_call_is_read_only(tool_call: &ToolCallUpdate) -> bool {
    let fields = &tool_call.fields;
    // Reject any shell-like payload even if an agent mislabels its kind.
    if fields
        .raw_input
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .is_some_and(|object| object.contains_key("command") || object.contains_key("cmd"))
    {
        return false;
    }
    match fields.kind {
        Some(ToolKind::Read | ToolKind::Search | ToolKind::Think) => true,
        Some(
            ToolKind::Edit
            | ToolKind::Delete
            | ToolKind::Move
            | ToolKind::Execute
            | ToolKind::Fetch
            | ToolKind::SwitchMode,
        ) => false,
        Some(_) | None => fields.name.as_deref().is_some_and(is_read_only_tool_name),
    }
}

fn tool_call_paths_allowed(tool_call: &ToolCallUpdate, worktree_roots: &[PathBuf]) -> bool {
    let mut paths = Vec::new();
    for location in tool_call.fields.locations.iter().flatten() {
        paths.push(location.path.display().to_string());
    }
    paths.extend(extract_raw_input_paths(tool_call.fields.raw_input.as_ref()));
    paths.iter().all(|raw| path_allowed_for_critic(Path::new(raw), worktree_roots))
}

fn path_allowed_for_critic(path: &Path, worktree_roots: &[PathBuf]) -> bool {
    if path.components().any(|component| matches!(component, Component::ParentDir)) {
        return false;
    }
    if is_sensitive_env_file(path) {
        return false;
    }
    if !path.is_absolute() {
        return true;
    }
    if worktree_roots.is_empty() {
        return false;
    }
    let candidate = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    worktree_roots.iter().any(|root| {
        let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        candidate.starts_with(&canonical_root)
    })
}

fn is_sensitive_env_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower == ".env" {
        return true;
    }
    lower.starts_with(".env.")
        && !matches!(lower.as_str(), ".env.example" | ".env.sample" | ".env.template")
}

/// Validates that a workspace root is canonical, absolute, and free of symlink
/// or parent-directory traversal components.
pub(crate) fn safe_workspace_root(root: &Path) -> bool {
    if !root.is_absolute()
        || root.components().any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    let mut ancestor = root;
    let mut suffix = Vec::new();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() => return false,
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = ancestor.file_name() else {
                    return false;
                };
                suffix.push(name.to_os_string());
                let Some(parent) = ancestor.parent() else {
                    return false;
                };
                ancestor = parent;
            }
            Err(_) => return false,
        }
    }
    let Ok(mut canonical) = ancestor.canonicalize() else {
        return false;
    };
    for component in suffix.iter().rev() {
        canonical.push(component);
    }
    canonical == root
}

#[cfg(test)]
mod tests {
    use super::*;
    use ee_agent_protocol::{ToolCallLocation, ToolCallUpdateFields};

    #[derive(Debug)]
    struct FixedDecider(AcpPermissionDecision);

    impl AcpPermissionDecider for FixedDecider {
        fn decide(&self, _context: &AcpPermissionContext<'_>) -> AcpPermissionDecision {
            self.0
        }
    }

    fn context(tool_call: &ToolCallUpdate) -> AcpPermissionContext<'_> {
        AcpPermissionContext {
            session_id: None,
            agent: Some("critic"),
            tool_call,
            side_effects_allowed: true,
        }
    }

    #[test]
    fn critic_decider_allows_workspace_reads_even_when_root_would_ask() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let decider = CriticReadOnlyPermissionDecider::new(
            Some(Arc::new(FixedDecider(AcpPermissionDecision::Ask))),
            vec![root.clone()],
        );
        let read_call = ToolCallUpdate::new(
            "call-1",
            ToolCallUpdateFields::default()
                .name("Read")
                .kind(ToolKind::Read)
                .locations(vec![ToolCallLocation::new(root.join("src/lib.rs"))]),
        );
        assert_eq!(decider.decide(&context(&read_call)), AcpPermissionDecision::Allow);
    }

    #[test]
    fn critic_decider_denies_writes_executes_and_root_denies_even_when_root_allows() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let allow_root = CriticReadOnlyPermissionDecider::new(
            Some(Arc::new(FixedDecider(AcpPermissionDecision::Allow))),
            vec![root.clone()],
        );
        let write_call = ToolCallUpdate::new(
            "call-2",
            ToolCallUpdateFields::default().name("write_file").kind(ToolKind::Edit),
        );
        assert_eq!(allow_root.decide(&context(&write_call)), AcpPermissionDecision::Deny);

        let exec_call = ToolCallUpdate::new(
            "call-3",
            ToolCallUpdateFields::default()
                .name("Read")
                .kind(ToolKind::Read)
                .raw_input(serde_json::json!({ "command": "rm -rf /" })),
        );
        assert_eq!(allow_root.decide(&context(&exec_call)), AcpPermissionDecision::Deny);

        let outside_call = ToolCallUpdate::new(
            "call-4",
            ToolCallUpdateFields::default()
                .name("Read")
                .kind(ToolKind::Read)
                .locations(vec![ToolCallLocation::new("/etc/passwd")]),
        );
        assert_eq!(allow_root.decide(&context(&outside_call)), AcpPermissionDecision::Deny);

        let env_call = ToolCallUpdate::new(
            "call-5",
            ToolCallUpdateFields::default()
                .name("Read")
                .kind(ToolKind::Read)
                .raw_input(serde_json::json!({ "file_path": ".env.local" })),
        );
        assert_eq!(allow_root.decide(&context(&env_call)), AcpPermissionDecision::Deny);

        let deny_root = CriticReadOnlyPermissionDecider::new(
            Some(Arc::new(FixedDecider(AcpPermissionDecision::Deny))),
            vec![root.clone()],
        );
        let read_call = ToolCallUpdate::new(
            "call-6",
            ToolCallUpdateFields::default()
                .name("Read")
                .kind(ToolKind::Read)
                .locations(vec![ToolCallLocation::new(root.join("src/lib.rs"))]),
        );
        assert_eq!(deny_root.decide(&context(&read_call)), AcpPermissionDecision::Deny);
    }
}
