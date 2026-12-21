//! Subagent tests: delegation admission and parent handoff surfaces.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;

use super::*;

struct GateModel {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    gate: Arc<Notify>,
}

impl ModelAdapter for GateModel {
    fn complete(
        &self,
        _request: ModelRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ModelFuture<Result<ModelResponse, ModelError>> {
        let calls = self.calls.clone();
        let started = self.started.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            let index = calls.fetch_add(1, Ordering::SeqCst);
            if index == 0 {
                started.notify_one();
                gate.notified().await;
            }
            Ok(ModelResponse::new().text(handoff_output("admitted child")).completed())
        })
    }
}

fn delegate_context(parent: &crate::tasks::TaskNode) -> ToolCallContext {
    ToolCallContext {
        task: parent.clone(),
        transcript: Vec::new(),
        events: EventRecorder::new(),
        scope: None,
        model_id: None,
        terminal_wait: Default::default(),
        auto_approved: false,
        tool_cache: None,
    }
}

#[tokio::test]
async fn active_delegations_reject_duplicate_work_and_overlapping_scope_until_release() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let model =
        Arc::new(GateModel { calls: calls.clone(), started: started.clone(), gate: gate.clone() });
    let harness = manager_harness(OrchestratorConfig::default(), model);
    let parent = harness.tasks.lock().expect("tasks").create_root("parent", "parent");
    let tool = Arc::new(DelegateTool::new(
        harness.manager.clone(),
        Arc::new(RwLock::new(PolicyEngine::default())),
    ));

    let first_tool = tool.clone();
    let first_context = delegate_context(&parent);
    let first = tokio::spawn(async move {
        first_tool
            .execute(
                json!({
                    "prompt": "first",
                    "role_name": "summarizer",
                    "work_key": "shared-work",
                    "write_scope": ["/work/a.rs"],
                }),
                bridge(),
                watch::channel(false).1,
                first_context,
            )
            .await
    });
    started.notified().await;

    let duplicate = tool
        .execute(
            json!({
                "prompt": "duplicate",
                "role_name": "summarizer",
                "work_key": "shared-work",
            }),
            bridge(),
            watch::channel(false).1,
            delegate_context(&parent),
        )
        .await;
    assert!(!duplicate.success, "duplicate active work key rejected");
    assert!(duplicate.text_output.contains("duplicate work key"), "{}", duplicate.text_output);

    let overlap = tool
        .execute(
            json!({
                "prompt": "overlap",
                "role_name": "summarizer",
                "work_key": "other-work",
                "write_scope": ["/work/a.rs/sub"],
            }),
            bridge(),
            watch::channel(false).1,
            delegate_context(&parent),
        )
        .await;
    assert!(!overlap.success, "overlapping active write scope rejected");
    assert!(
        overlap.text_output.contains("overlap") || overlap.text_output.contains("write scope"),
        "{}",
        overlap.text_output
    );

    gate.notify_one();
    let first_result = first.await.expect("first join");
    assert!(first_result.success, "first delegation completes: {}", first_result.text_output);

    let retry = tool
        .execute(
            json!({
                "prompt": "retry",
                "role_name": "summarizer",
                "work_key": "shared-work",
                "write_scope": ["/work/a.rs"],
            }),
            bridge(),
            watch::channel(false).1,
            delegate_context(&parent),
        )
        .await;
    assert!(retry.success, "released lease allows reuse: {}", retry.text_output);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "only the admitted children called the model");
}

#[tokio::test]
async fn delegate_task_rejects_preflight_failures_before_child_spawn() {
    let model = FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-1",
            "delegate_task",
            json!({
                "prompt": "low value",
                "role_name": "researcher",
                "expected_information_gain": 0,
            }),
        )]),
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-2",
            "delegate_task",
            json!({
                "prompt": "relative scope",
                "role_name": "researcher",
                "write_scope": ["relative/a.rs"],
            }),
        )]),
        ModelResponse::new().text("parent done").completed(),
    ]);
    let (sink, client, _rx) = plumbing();
    let runtime = delegating_runtime(OrchestratorConfig::default(), Arc::new(model.clone()));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result =
        runtime.run_turn(prompt("hello"), sink, client, cancel_rx).await.expect("turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(model.call_count(), 3, "no child model call was made");
    assert_eq!(runtime.tasks().list().len(), 1, "no child task node was created");

    let calls = model.requests();
    let results = calls[2]
        .transcript
        .iter()
        .filter_map(|message| match message.content.first() {
            Some(ModelContent::ToolResult { tool_call_id, result }) => {
                Some((tool_call_id.clone(), result.clone()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let low_gain = results
        .iter()
        .find(|(id, _)| id == "tc-1")
        .map(|(_, result)| result)
        .expect("low-gain tool result");
    assert!(!low_gain.success);
    assert!(low_gain.text_output.contains("information gain"), "{}", low_gain.text_output);
    let relative = results
        .iter()
        .find(|(id, _)| id == "tc-2")
        .map(|(_, result)| result)
        .expect("relative-scope tool result");
    assert!(!relative.success);
    assert!(relative.text_output.contains("absolute"), "{}", relative.text_output);
}
