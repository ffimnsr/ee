//! ACP v2 adaptation for the built-in `cargo_check` validation tool.
//!
//! ACP v2 removed `terminal/create` and the rest of the native terminal
//! client surface. `cargo_check` stays available to automatic post-write
//! validation on v2, but it is re-bound for the prompt turn to the ee MCP
//! terminal tools (`ee_terminal_*`) and hidden from the model-facing tool
//! list by [`crate::tools::canonical_tool_definitions_for_protocol`].

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ee_agent_acp_server::ClientBridge;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::mcp::McpSessionManager;
use crate::runtime::OrchestratorRuntime;
use crate::tools::{
    ServerTool, SideEffectClass, ToolCallContext, ToolDefinition, ToolErrorKind, ToolFuture,
    ToolResult,
};

/// MCP tools the v2 `cargo_check` adapter needs from the ee proxy.
const REQUIRED_MCP_TOOLS: &[&str] = &[
    "ee_terminal_create",
    "ee_terminal_wait_long",
    "ee_terminal_output",
    "ee_terminal_kill",
    "ee_terminal_release",
];

/// Calls one discovered MCP tool. Kept as a small object-safe seam so the
/// adapter can be tested deterministically without a live MCP connection.
trait McpToolCaller: Send + Sync {
    fn call(&self, name: &'static str, arguments: Value) -> ToolFuture<ToolResult>;
}

struct ManagerMcpToolCaller {
    manager: Arc<McpSessionManager>,
}

impl McpToolCaller for ManagerMcpToolCaller {
    fn call(&self, name: &'static str, arguments: Value) -> ToolFuture<ToolResult> {
        let manager = self.manager.clone();
        Box::pin(async move { manager.call_tool(name, arguments).await })
    }
}

struct McpCargoCheckTool {
    definition: ToolDefinition,
    caller: Arc<dyn McpToolCaller>,
}

impl McpCargoCheckTool {
    fn new(caller: Arc<dyn McpToolCaller>) -> Self {
        Self {
            definition: ToolDefinition::new(
                "cargo_check",
                "Runs focused cargo check through the ee MCP terminal tools",
            )
            .side_effect_class(SideEffectClass::Execute)
            .classifier_eligible()
            .input_schema(json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": [],
            })),
            caller,
        }
    }
}

impl ServerTool for McpCargoCheckTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn execute(
        &self,
        arguments: Value,
        _client: ClientBridge,
        cancel: watch::Receiver<bool>,
        context: ToolCallContext,
    ) -> ToolFuture<ToolResult> {
        let caller = self.caller.clone();
        let wait_timeout = context.terminal_wait.default;
        Box::pin(async move { run_cargo_check(caller, arguments, wait_timeout, cancel).await })
    }
}

/// Per-prompt registry guard: restores the native v1 `cargo_check` tool when
/// the turn ends, including panic/unwind paths.
pub(super) struct V2CargoCheckGuard {
    runtime: Arc<OrchestratorRuntime>,
    native: Option<Arc<dyn ServerTool>>,
    installed: bool,
}

impl Drop for V2CargoCheckGuard {
    fn drop(&mut self) {
        if self.installed {
            self.runtime.remove_tool("cargo_check");
        }
        if let Some(native) = self.native.take()
            && let Err(error) = self.runtime.register_tool(native)
        {
            tracing::warn!(%error, "failed to restore native cargo_check tool");
        }
    }
}

/// Replaces the native bridge `cargo_check` with an MCP-backed composite for
/// one v2 prompt turn. When any required ee terminal tool is unavailable the
/// native tool is removed without a replacement so validation plans skip it
/// rather than calling removed ACP v1 methods.
pub(super) fn install_v2_cargo_check(
    runtime: &Arc<OrchestratorRuntime>,
    definitions: &[ToolDefinition],
    manager: &Arc<McpSessionManager>,
) -> V2CargoCheckGuard {
    let native = runtime.take_tool("cargo_check");
    let mut installed = false;
    if REQUIRED_MCP_TOOLS
        .iter()
        .all(|required| definitions.iter().any(|definition| definition.name == *required))
    {
        let caller = Arc::new(ManagerMcpToolCaller { manager: manager.clone() });
        let tool: Arc<dyn ServerTool> = Arc::new(McpCargoCheckTool::new(caller));
        match runtime.register_tool(tool) {
            Ok(()) => installed = true,
            Err(error) => {
                tracing::warn!(%error, "failed to install v2 cargo_check adapter");
            }
        }
    }
    V2CargoCheckGuard { runtime: runtime.clone(), native, installed }
}

async fn run_cargo_check(
    caller: Arc<dyn McpToolCaller>,
    arguments: Value,
    wait_timeout: Duration,
    cancel: watch::Receiver<bool>,
) -> ToolResult {
    if *cancel.borrow() {
        return ToolResult::failure(ToolErrorKind::Cancelled, "validation cancelled");
    }
    let mut create = json!({
        "command": "cargo",
        "args": ["check", "--quiet"],
    });
    if let Some(path) = arguments.get("path").and_then(Value::as_str)
        && let Some(parent) = Path::new(path).parent().filter(|parent| parent.is_absolute())
    {
        create["cwd"] = Value::String(parent.display().to_string());
    }
    let created = caller.call("ee_terminal_create", create).await;
    if !created.success {
        return created;
    }
    let Some(terminal_id) = terminal_id_from_result(&created) else {
        return ToolResult::failure(
            ToolErrorKind::Backend,
            "ee_terminal_create returned no terminal id",
        );
    };
    let timeout_ms = u32::try_from(wait_timeout.as_millis().max(1)).unwrap_or(u32::MAX);
    let waited = caller
        .call(
            "ee_terminal_wait_long",
            json!({ "terminal_id": terminal_id, "timeout_ms": timeout_ms }),
        )
        .await;
    if !waited.success {
        cleanup_terminal(&caller, &terminal_id, true).await;
        return waited;
    }
    let completed = waited
        .structured_output
        .as_ref()
        .and_then(|value| value.get("completed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !completed {
        cleanup_terminal(&caller, &terminal_id, true).await;
        return ToolResult::failure(
            ToolErrorKind::Timeout,
            format!("cargo check timed out after {timeout_ms}ms"),
        );
    }
    let exit_code = waited.structured_output.as_ref().and_then(exit_code_from_structured);
    let output = caller.call("ee_terminal_output", json!({ "terminal_id": terminal_id })).await;
    let _ = caller.call("ee_terminal_release", json!({ "terminal_id": terminal_id })).await;
    if !output.success {
        return output;
    }
    let output_text = output
        .structured_output
        .as_ref()
        .and_then(|value| value.get("output"))
        .and_then(Value::as_str)
        .unwrap_or(&output.text_output)
        .to_string();
    let truncated = output
        .structured_output
        .as_ref()
        .and_then(|value| value.get("truncated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if exit_code == Some(0) {
        ToolResult::success_structured(
            "cargo check passed",
            json!({
                "exit_status": exit_code,
                "output": output_text,
                "truncated": truncated,
            }),
        )
    } else {
        ToolResult::failure(
            ToolErrorKind::CommandFailed,
            format!(
                "cargo check failed (exit: {}): {}",
                exit_code.map_or_else(|| "unknown".into(), |code| code.to_string()),
                output_text
            ),
        )
    }
}

async fn cleanup_terminal(caller: &Arc<dyn McpToolCaller>, terminal_id: &str, kill: bool) {
    if kill {
        let _ = caller.call("ee_terminal_kill", json!({ "terminal_id": terminal_id })).await;
    }
    let _ = caller.call("ee_terminal_release", json!({ "terminal_id": terminal_id })).await;
}

fn terminal_id_from_result(result: &ToolResult) -> Option<String> {
    if let Some(id) = result
        .structured_output
        .as_ref()
        .and_then(|value| value.get("terminal_id").or_else(|| value.get("terminalId")))
        .and_then(Value::as_str)
    {
        return Some(id.to_string());
    }
    let text = result.text_output.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn exit_code_from_structured(value: &Value) -> Option<i32> {
    let status = value.get("exitStatus").or_else(|| value.get("exit_status"))?;
    let code = status.get("exitCode").or_else(|| status.get("exit_code"))?;
    code.as_u64().and_then(|code| i32::try_from(code).ok())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use super::*;

    struct FakeCaller {
        calls: Mutex<Vec<(String, Value)>>,
        wait_result: ToolResult,
    }

    impl FakeCaller {
        fn new(wait_result: ToolResult) -> Self {
            Self { calls: Mutex::new(Vec::new()), wait_result }
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().expect("calls poisoned").clone()
        }
    }

    impl McpToolCaller for FakeCaller {
        fn call(&self, name: &'static str, arguments: Value) -> ToolFuture<ToolResult> {
            self.calls.lock().expect("calls poisoned").push((name.to_string(), arguments.clone()));
            let result = match name {
                "ee_terminal_create" => ToolResult::success("term-1"),
                "ee_terminal_wait_long" => self.wait_result.clone(),
                "ee_terminal_output" => ToolResult::success_structured(
                    "ok",
                    json!({ "output": "finished", "truncated": false }),
                ),
                "ee_terminal_kill" | "ee_terminal_release" => ToolResult::success("done"),
                _ => ToolResult::failure(ToolErrorKind::Backend, "unexpected tool"),
            };
            Box::pin(async move { result })
        }
    }

    async fn call_tool(caller: Arc<dyn McpToolCaller>, arguments: Value) -> ToolResult {
        let (tx, _rx) = mpsc::unbounded_channel();
        let client = ClientBridge::new_for_test(Duration::from_secs(5), tx);
        let (_cancel_tx, cancel) = watch::channel(false);
        let context = ToolCallContext {
            task: crate::tasks::TaskNode::new(crate::tasks::TaskId::new("task-1"), "t", "d"),
            transcript: Vec::new(),
            events: crate::events::EventRecorder::new(),
            scope: None,
            model_id: None,
            terminal_wait: crate::tools::TerminalWaitLimits::default(),
            auto_approved: false,
            tool_cache: None,
        };
        McpCargoCheckTool::new(caller).execute(arguments, client, cancel, context).await
    }

    #[tokio::test]
    async fn v2_cargo_check_success_uses_mcp_terminal_lifecycle() {
        let caller = Arc::new(FakeCaller::new(ToolResult::success_structured(
            "wait",
            json!({ "completed": true, "exitStatus": { "exitCode": 0 } }),
        )));
        let result = call_tool(caller.clone(), json!({ "path": "/work/src/lib.rs" })).await;
        assert!(result.success, "{result:?}");
        assert_eq!(result.text_output, "cargo check passed");
        assert_eq!(
            caller.calls().iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            vec![
                "ee_terminal_create",
                "ee_terminal_wait_long",
                "ee_terminal_output",
                "ee_terminal_release",
            ]
        );
        let create = &caller.calls()[0].1;
        assert_eq!(create["command"], "cargo");
        assert_eq!(create["args"], json!(["check", "--quiet"]));
        assert_eq!(create["cwd"], "/work/src");
    }

    #[tokio::test]
    async fn v2_cargo_check_failure_reports_exit_and_output() {
        let caller = Arc::new(FakeCaller::new(ToolResult::success_structured(
            "wait",
            json!({ "completed": true, "exitStatus": { "exitCode": 101 } }),
        )));
        let result = call_tool(caller.clone(), json!({})).await;
        assert!(!result.success);
        assert_eq!(result.error_kind, Some(ToolErrorKind::CommandFailed));
        assert!(result.text_output.contains("exit: 101"), "{}", result.text_output);
        assert!(result.text_output.contains("finished"), "{}", result.text_output);
    }

    #[tokio::test]
    async fn v2_cargo_check_timeout_kills_and_releases() {
        let caller = Arc::new(FakeCaller::new(ToolResult::success_structured(
            "wait",
            json!({ "completed": false, "exitStatus": null }),
        )));
        let result = call_tool(caller.clone(), json!({})).await;
        assert!(!result.success);
        assert_eq!(result.error_kind, Some(ToolErrorKind::Timeout));
        let names: Vec<_> = caller.calls().into_iter().map(|(name, _)| name).collect();
        assert!(names.contains(&"ee_terminal_kill".to_string()), "{names:?}");
        assert!(names.contains(&"ee_terminal_release".to_string()), "{names:?}");
    }

    fn runtime_with_builtins() -> Arc<OrchestratorRuntime> {
        let runtime = OrchestratorRuntime::new(
            crate::config::OrchestratorConfig::default(),
            Arc::new(crate::test_support::FakeModel::new(Vec::new())),
        )
        .into_shared();
        runtime
            .register_builtins(&ee_agent_protocol::SessionId::new("s-v2"))
            .expect("builtins register");
        runtime
    }

    fn empty_manager() -> Arc<McpSessionManager> {
        let (tx, _rx) = mpsc::unbounded_channel();
        let bridge = ClientBridge::new_for_test(Duration::from_secs(5), tx);
        let (_cancel_tx, cancel) = watch::channel(false);
        Arc::new(McpSessionManager::new(
            Vec::new(),
            bridge,
            cancel,
            crate::McpToolPolicy::default(),
        ))
    }

    #[test]
    fn install_swaps_cargo_check_and_restores_native_tool() {
        let runtime = runtime_with_builtins();
        let manager = empty_manager();
        let definitions: Vec<ToolDefinition> =
            REQUIRED_MCP_TOOLS.iter().map(|name| ToolDefinition::new(*name, "test")).collect();
        let native = runtime
            .advertised_definitions(false)
            .into_iter()
            .find(|definition| definition.name == "cargo_check")
            .expect("native cargo_check");
        assert!(native.description.contains("editor terminal"));

        let guard = install_v2_cargo_check(&runtime, &definitions, &manager);
        let installed = runtime
            .advertised_definitions(false)
            .into_iter()
            .find(|definition| definition.name == "cargo_check")
            .expect("v2 cargo_check");
        assert!(installed.description.contains("ee MCP terminal tools"));

        drop(guard);
        let restored = runtime
            .advertised_definitions(false)
            .into_iter()
            .find(|definition| definition.name == "cargo_check")
            .expect("restored cargo_check");
        assert_eq!(restored.description, native.description);
    }

    #[test]
    fn install_without_required_mcp_tools_removes_native_cargo_check() {
        let runtime = runtime_with_builtins();
        let manager = empty_manager();
        let guard = install_v2_cargo_check(&runtime, &[], &manager);
        assert!(!runtime.tool_names().contains(&"cargo_check".to_string()));
        drop(guard);
        assert!(runtime.tool_names().contains(&"cargo_check".to_string()));
    }
}
