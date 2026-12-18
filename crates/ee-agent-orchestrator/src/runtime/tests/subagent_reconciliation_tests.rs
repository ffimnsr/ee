//! Runtime tests: verified child reconciliation gate.
use super::*;

use crate::subagents::SubagentStatus;

fn finding_handoff(claim: &str) -> String {
    json!({
        "schema_version": 1,
        "summary": format!("finding {claim}"),
        "findings": [{
            "key": "config",
            "claim": claim,
            "kind": "observed",
            "evidence": [{"file": "/work/a.rs"}],
            "confidence": "high",
            "rejected_alternatives": [],
            "recommended_next_action": "inspect caller"
        }],
        "citations": {"files": ["/work/a.rs"], "tools": ["read_file"]},
        "unresolved": [],
        "recommended_actions": []
    })
    .to_string()
}

fn conflicting_delegation_script(resolve: bool) -> Vec<ModelResponse> {
    let mut script = vec![
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-del-1",
            "delegate_task",
            json!({"prompt": "inspect A", "role_name": "researcher"}),
        )]),
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-read-a",
            "read_file",
            json!({"path": "/work/a.rs"}),
        )]),
        ModelResponse::new().text(finding_handoff("uses mutex")).completed(),
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-del-2",
            "delegate_task",
            json!({"prompt": "inspect B", "role_name": "researcher"}),
        )]),
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-read-b",
            "read_file",
            json!({"path": "/work/a.rs"}),
        )]),
        ModelResponse::new().text(finding_handoff("uses atomic")).completed(),
    ];
    if resolve {
        script.push(ModelResponse::new().text("final").completed());
        script.push(ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-resolve",
            "resolve_subagent_conflict",
            json!({
                "key": "config",
                "selected_claim": "uses mutex",
                "reason": "caller holds the lock",
            }),
        )]));
        script.push(ModelResponse::new().text("final resolved").completed());
    } else {
        script.push(ModelResponse::new().text("final").completed());
        script.push(ModelResponse::new().text("still final").completed());
        script.push(ModelResponse::new().text("last final").completed());
    }
    script
}

async fn run_conflicting_delegations(resolve: bool) -> (Arc<FakeModel>, EventRecorder, StopReason) {
    let model = Arc::new(FakeModel::new(conflicting_delegation_script(resolve)));
    let policy = PolicyEngine::new(ToolPolicy {
        allow_read: true,
        allow_delegate: true,
        ..ToolPolicy::default()
    });
    let runtime =
        OrchestratorRuntime::with_policy(OrchestratorConfig::default(), model.clone(), policy);
    runtime.register_tool(read_file_tool()).expect("registers read_file");
    let (sink, client, _rx) = plumbing();
    let events = EventRecorder::new();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = runtime
        .run_turn_recording(
            prompt("delegate conflicting work"),
            sink,
            client,
            cancel_rx,
            events.clone(),
        )
        .await
        .expect("turn completes");
    (model, events, result.stop_reason)
}

#[tokio::test]
async fn root_resolution_unblocks_conflicting_child_findings() {
    let (model, events, stop_reason) = run_conflicting_delegations(true).await;
    assert_eq!(stop_reason, StopReason::EndTurn);
    let recorded = events.events();
    let handoffs = recorded
        .iter()
        .filter_map(|event| match event {
            OrchestratorEvent::SubagentHandoff { handoff } => Some(handoff.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(handoffs.len(), 2, "both child handoffs are host/trace visible");
    assert!(handoffs.iter().all(|handoff| handoff.status == SubagentStatus::Completed));
    assert!(
        !recorded
            .iter()
            .any(|event| matches!(event, OrchestratorEvent::SubagentReconciliationBlocked { .. })),
        "explicit resolution must unblock synthesis"
    );
    let calls = model.requests();
    let last = calls.last().expect("final root request");
    let resolved = last
        .transcript
        .iter()
        .find_map(|message| match message.content.first() {
            Some(crate::model::ModelContent::ToolResult { tool_call_id, result })
                if tool_call_id == "tc-resolve" =>
            {
                Some(result.clone())
            }
            _ => None,
        })
        .expect("resolve tool result in root transcript");
    assert!(resolved.success, "resolve tool succeeds: {}", resolved.text_output);
    let parsed: serde_json::Value =
        serde_json::from_str(&resolved.text_output).expect("resolution JSON");
    assert_eq!(parsed["ready_for_plan"], true);
}

#[tokio::test]
async fn unresolved_child_conflicts_stop_with_refusal() {
    let (_model, events, stop_reason) = run_conflicting_delegations(false).await;
    assert_eq!(stop_reason, StopReason::Refusal);
    let recorded = events.events();
    let blocked = recorded
        .iter()
        .find_map(|event| match event {
            OrchestratorEvent::SubagentReconciliationBlocked { keys } => Some(keys.clone()),
            _ => None,
        })
        .expect("reconciliation blocked event");
    assert_eq!(blocked, vec!["config".to_string()]);
    assert_eq!(
        recorded
            .iter()
            .filter(|event| matches!(event, OrchestratorEvent::SubagentHandoff { .. }))
            .count(),
        2
    );
}
