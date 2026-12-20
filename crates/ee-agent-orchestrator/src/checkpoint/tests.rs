use std::sync::Arc;

use crate::memory::MemoryItem;
use crate::model::{ModelMessage, ModelRole};
use crate::policy::{PolicyEngine, ToolPolicy};
use crate::subagent_handoff::SubagentHandoff;
use crate::subagent_verifier::SubagentEvidence;
use crate::subagents::SubagentResult;
use crate::tasks::{TaskStatus, TaskWorker};
use crate::test_support::FakeModel;

use super::*;

/// A valid checkpoint whose task graph holds a completed child task and
/// whose subagent tree records that child's outcome.
fn sample_checkpoint() -> OrchestratorCheckpoint {
    sample_checkpoint_with(OrchestratorConfig::default())
}

fn sample_checkpoint_with(config: OrchestratorConfig) -> OrchestratorCheckpoint {
    let mut tasks = TaskGraph::new();
    let root = tasks.create_root("plan", "plan");
    let mut child = tasks.create_child(&root.id, "worker", "do the work").expect("child");
    child.set_worker(TaskWorker::Subagent(child.id.clone()));
    tasks.transition(&child.id, TaskStatus::Running).expect("pending -> running");
    tasks.transition(&child.id, TaskStatus::Completed).expect("running -> completed");

    let mut memory = MemoryStore::new(config.memory_limit_bytes);
    memory.insert(MemoryItem::from_task("cwd", "/work", root.id.clone())).expect("inserts");

    let mut subagents = SubagentTreeState::new();
    subagents.insert(SubagentResult {
        subagent_id: SubagentId::new(child.id.as_str()),
        handoff: SubagentHandoff::from_completed_output(
            "summarizer",
            child.id.as_str(),
            &serde_json::json!({
                "schema_version": 1,
                "summary": "done",
                "findings": [],
                "citations": {"files": [], "tools": []},
                "unresolved": [],
                "recommended_actions": []
            })
            .to_string(),
            SubagentEvidence::default(),
        ),
        produced_memory_items: Vec::new(),
        tool_call_count: 0,
        error_summary: None,
    });

    let transcript = vec![
        ModelMessage::text(ModelRole::User, "hello world"),
        ModelMessage::text(ModelRole::Assistant, "hi"),
    ];
    let budget = BudgetSnapshot {
        iterations_used: 1,
        iterations_max: config.max_loop_iterations,
        model_calls_used: 1,
        model_calls_max: config.max_model_calls,
        tool_calls_used: 0,
        tool_calls_max: config.max_tool_calls_per_turn,
        subagents_used: 1,
        subagents_max: config.max_subagents,
        output_bytes_used: 2,
        output_bytes_max: config.max_output_bytes,
        input_tokens_used: None,
        input_tokens_max: config.max_input_tokens,
        output_tokens_used: None,
        output_tokens_max: config.max_output_tokens,
    };
    OrchestratorCheckpoint::new(CheckpointParts {
        provenance: "test-snapshot".into(),
        config,
        session_id: "s-1".into(),
        tasks,
        memory,
        transcript_summary: TranscriptSummary::from_transcript(&transcript),
        budget,
        subagents,
        id_generator: IdGeneratorState::new(),
    })
    .expect("sample checkpoint is valid")
}

fn model() -> Arc<dyn ModelAdapter> {
    Arc::new(FakeModel::new(Vec::new()))
}

fn policy() -> PolicyEngine {
    PolicyEngine::new(ToolPolicy::default())
}

fn patched(
    checkpoint: &OrchestratorCheckpoint,
    patch: impl FnOnce(&mut serde_json::Value),
) -> OrchestratorCheckpoint {
    let mut value = serde_json::to_value(checkpoint).expect("checkpoint serializes");
    patch(&mut value);
    serde_json::from_value(value).expect("patched checkpoint deserializes")
}

#[test]
fn schema_version_is_current() {
    assert_eq!(CHECKPOINT_SCHEMA_VERSION, 6);
    assert_eq!(sample_checkpoint().schema_version(), CHECKPOINT_SCHEMA_VERSION);
}

#[test]
fn checkpoint_roundtrips_through_json() {
    let checkpoint = sample_checkpoint();
    let json = serde_json::to_string(&checkpoint).expect("serializes");
    let restored: OrchestratorCheckpoint = serde_json::from_str(&json).expect("parses");
    assert_eq!(restored, checkpoint);
    assert!(restored.validate().is_ok());
}

#[test]
fn recovery_checkpoint_roundtrips_resume_state() {
    let base = sample_checkpoint();
    let checkpoint = OrchestratorCheckpoint::with_recovery(
        CheckpointParts {
            provenance: "recovery".into(),
            config: base.config.clone(),
            session_id: "s-1".into(),
            tasks: base.tasks.clone(),
            memory: base.memory.clone(),
            transcript_summary: base.transcript_summary.clone(),
            budget: base.budget,
            subagents: base.subagents.clone(),
            id_generator: base.id_generator,
        },
        CheckpointRecovery {
            provider: "ee-agent-openrouter".into(),
            created_at_millis: 1_700_000_000_000,
            resume: Some(ResumeState {
                transcript: vec![ModelMessage::text(ModelRole::User, "hello")],
                active_task_id: base.tasks.list()[0].id.as_str().to_string(),
                completed_tools: vec![CompletedToolCall {
                    tool_call_id: "tc-1".into(),
                    tool_name: "read_file".into(),
                    arguments: serde_json::json!({ "path": "/work/a.txt" }),
                    arguments_fingerprint: tool_call_fingerprint(
                        "read_file",
                        &serde_json::json!({ "path": "/work/a.txt" }),
                    )
                    .expect("fingerprint"),
                    success: true,
                    summary: "a.txt: hello".into(),
                    side_effect_class: crate::tools::SideEffectClass::Read,
                }],
                in_flight: None,
                resumed_count: 1,
                first_started_at_millis: 1_699_000_000_000,
            }),
        },
    )
    .expect("recovery checkpoint is valid");
    assert_eq!(checkpoint.provider, "ee-agent-openrouter");
    let json = serde_json::to_string(&checkpoint).expect("serializes");
    let restored: OrchestratorCheckpoint = serde_json::from_str(&json).expect("parses");
    assert_eq!(restored, checkpoint);
    assert!(restored.validate().is_ok());
    let resume = restored.resume.expect("resume state survives");
    assert_eq!(resume.completed_tools[0].tool_name, "read_file");
    assert_eq!(resume.resumed_count, 1);
}

#[test]
fn recovery_capture_preserves_only_bounded_opaque_provenance() {
    let base = sample_checkpoint();
    let metadata = CheckpointCaptureMetadata {
        origin: CheckpointCaptureOrigin::Interruption,
        context: CheckpointContextProvenance {
            workspace_revision: Some("workspace-7".into()),
            buffer_revision: Some("buffer-2".into()),
            diagnostics_revision: Some("diagnostics-4".into()),
            checkout_revision: Some("checkout-1".into()),
            source_labels: vec!["diagnostics".into(), "git_diff".into()],
        },
        evidence_refs: vec![RedactedEvidenceRef::new("evidence-9").expect("opaque ref")],
    };
    let checkpoint = OrchestratorCheckpoint::with_recovery_metadata(
        CheckpointParts {
            provenance: "recovery".into(),
            config: base.config.clone(),
            session_id: "s-1".into(),
            tasks: base.tasks.clone(),
            memory: base.memory.clone(),
            transcript_summary: base.transcript_summary.clone(),
            budget: base.budget,
            subagents: base.subagents.clone(),
            id_generator: base.id_generator,
        },
        CheckpointRecovery { provider: "provider".into(), created_at_millis: 1, resume: None },
        metadata.clone(),
    )
    .expect("metadata checkpoint is valid");
    let (_, report) = checkpoint.restore_runtime(model(), policy()).expect("restores");
    assert_eq!(report.capture, metadata);
    assert_eq!(report.capture.origin, CheckpointCaptureOrigin::Interruption);
    assert_eq!(report.capture.evidence_refs[0].artifact_id, "evidence-9");

    let mut invalid = checkpoint.clone();
    invalid.capture.context.workspace_revision = Some("/workspace/path".into());
    assert!(matches!(invalid.validate(), Err(OrchestratorError::PolicyDenied(_))));
}

#[test]
fn resume_state_rejects_unknown_active_task() {
    let base = sample_checkpoint();
    let checkpoint = OrchestratorCheckpoint::with_recovery(
        CheckpointParts {
            provenance: "recovery".into(),
            config: base.config.clone(),
            session_id: "s-1".into(),
            tasks: base.tasks.clone(),
            memory: base.memory.clone(),
            transcript_summary: base.transcript_summary.clone(),
            budget: base.budget,
            subagents: base.subagents.clone(),
            id_generator: base.id_generator,
        },
        CheckpointRecovery {
            provider: "provider".into(),
            created_at_millis: 1,
            resume: Some(ResumeState {
                transcript: Vec::new(),
                active_task_id: "task-404".into(),
                completed_tools: Vec::new(),
                in_flight: None,
                resumed_count: 0,
                first_started_at_millis: 0,
            }),
        },
    )
    .expect_err("dangling active task rejected");
    assert!(
        matches!(checkpoint, OrchestratorError::InvalidState(ref reason) if reason.contains("unknown active task")),
        "{checkpoint}"
    );
}

#[test]
fn resume_state_rejects_empty_tool_ids() {
    let base = sample_checkpoint();
    let error = OrchestratorCheckpoint::with_recovery(
        CheckpointParts {
            provenance: "recovery".into(),
            config: base.config.clone(),
            session_id: "s-1".into(),
            tasks: base.tasks.clone(),
            memory: base.memory.clone(),
            transcript_summary: base.transcript_summary.clone(),
            budget: base.budget,
            subagents: base.subagents.clone(),
            id_generator: base.id_generator,
        },
        CheckpointRecovery {
            provider: "provider".into(),
            created_at_millis: 1,
            resume: Some(ResumeState {
                transcript: Vec::new(),
                active_task_id: base.tasks.list()[0].id.as_str().to_string(),
                completed_tools: vec![CompletedToolCall {
                    tool_call_id: String::new(),
                    tool_name: "read_file".into(),
                    arguments: serde_json::json!({}),
                    arguments_fingerprint: tool_call_fingerprint(
                        "read_file",
                        &serde_json::json!({}),
                    )
                    .expect("fingerprint"),
                    success: true,
                    summary: "x".into(),
                    side_effect_class: crate::tools::SideEffectClass::Read,
                }],
                in_flight: None,
                resumed_count: 0,
                first_started_at_millis: 0,
            }),
        },
    )
    .expect_err("empty tool id rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("empty id")),
        "{error}"
    );
}

#[test]
fn id_generator_state_is_deterministic_across_restores() {
    let mut generator = IdGeneratorState::new();
    assert_eq!(generator.next("session"), "session-1");
    assert_eq!(generator.next("session"), "session-2");
    assert_eq!(generator.next("task"), "task-3");

    // A restored generator replays from the captured counter.
    let json = serde_json::to_string(&generator).expect("serializes");
    let mut restored: IdGeneratorState = serde_json::from_str(&json).expect("parses");
    assert_eq!(restored.next("task"), "task-4");
    assert_eq!(restored.next_value(), 5);
}

#[test]
fn transcript_summary_is_bounded_and_tracks_truncation() {
    let messages: Vec<ModelMessage> =
        (0..20).map(|index| ModelMessage::text(ModelRole::User, format!("m{index}"))).collect();
    let summary = TranscriptSummary::from_transcript(&messages);
    assert_eq!(summary.message_count(), 20);
    assert!(summary.truncated());
    assert!(summary.tail().is_empty(), "durable summaries retain no transcript content");

    let small = TranscriptSummary::from_transcript(&messages[..3]);
    assert!(small.truncated());
    assert!(small.tail().is_empty());
    assert!(small.total_bytes() > 0);
}

#[test]
fn restore_rebuilds_runtime_state() {
    let checkpoint = sample_checkpoint();
    let (runtime, report) = checkpoint.restore_runtime(model(), policy()).expect("restores");
    assert_eq!(runtime.config(), &checkpoint.config);
    assert_eq!(runtime.tasks(), checkpoint.tasks);
    assert_eq!(runtime.memory(), checkpoint.memory);
    assert_eq!(runtime.budget_snapshot(), checkpoint.budget);
    assert_eq!(report.provenance, "test-snapshot");
    assert_eq!(
        report.restored_tasks,
        checkpoint.tasks.list().into_iter().map(|task| task.id).collect::<Vec<_>>()
    );
    assert_eq!(report.restored_memory_items.len(), 1);
    assert_eq!(report.restored_memory_items[0].key, "cwd");
}

#[test]
fn restore_rejects_unsupported_schema_versions() {
    for version in [0, 1, 99] {
        let checkpoint = patched(&sample_checkpoint(), |value| {
            value["schema_version"] = serde_json::json!(version);
        });
        let error = checkpoint.validate().expect_err("schema mismatch rejected");
        assert!(
            matches!(error, OrchestratorError::Serialization(ref reason) if reason.contains("schema version")),
            "{error}"
        );
    }
}

#[test]
fn restore_rejects_dangling_task_references() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["tasks"]["tasks"]["task-1"]["parent"] = serde_json::json!("task-999");
    });
    let error = checkpoint.validate().expect_err("dangling parent rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("unknown parent")),
        "{error}"
    );

    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["tasks"]["tasks"]["task-1"]["dependencies"] = serde_json::json!(["task-404"]);
    });
    let error = checkpoint.validate().expect_err("dangling dependency rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("unknown dependency")),
        "{error}"
    );
}

#[test]
fn restore_rejects_over_limit_memory() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["memory"]["total_bytes"] = serde_json::json!(1_000_000_000);
    });
    let error = checkpoint.validate().expect_err("over-limit memory rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("over the")),
        "{error}"
    );
}

#[test]
fn restore_rejects_memory_limit_mismatch() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["memory"]["limit_bytes"] = serde_json::json!(123);
    });
    let error = checkpoint.validate().expect_err("limit mismatch rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("differs from config")),
        "{error}"
    );
}

#[test]
fn restore_rejects_sensitive_memory_items() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["memory"]["items"][0]["sensitive"] = serde_json::json!(true);
    });
    let error = checkpoint.validate().expect_err("sensitive memory rejected");
    assert!(
        matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("sensitive")),
        "{error}"
    );
}

#[test]
fn restore_rejects_subagent_reference_without_child_task() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["tasks"]["tasks"].as_object_mut().expect("task map").remove("task-2");
    });
    let error = checkpoint.validate().expect_err("unknown subagent task rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("unknown child task")),
        "{error}"
    );
}

#[test]
fn subagent_tree_rejects_duplicate_ids_and_root_references() {
    let mut tree = SubagentTreeState::new();
    let result = SubagentResult {
        subagent_id: SubagentId::new("task-2"),
        handoff: SubagentHandoff::from_completed_output(
            "summarizer",
            "task-2",
            &serde_json::json!({
                "schema_version": 1,
                "summary": "done",
                "findings": [],
                "citations": {"files": [], "tools": []},
                "unresolved": [],
                "recommended_actions": []
            })
            .to_string(),
            SubagentEvidence::default(),
        ),
        produced_memory_items: Vec::new(),
        tool_call_count: 0,
        error_summary: None,
    };
    assert!(tree.insert(result.clone()));
    assert!(!tree.insert(result), "duplicate subagent id rejected");
    assert_eq!(tree.list().len(), 1);
}

#[test]
fn restore_rejects_invalid_subagent_handoff_identity_status_schema_and_bounds() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["subagents"]["subagents"]["task-2"]["handoff"]["subagent_id"] =
            serde_json::json!("task-999");
    });
    let error = checkpoint.validate().expect_err("handoff id mismatch rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("handoff id")),
        "{error}"
    );

    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["subagents"]["subagents"]["task-2"]["handoff"]["status"] =
            serde_json::json!("failed");
    });
    let error = checkpoint.validate().expect_err("handoff status mismatch rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("does not match task status")),
        "{error}"
    );

    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["subagents"]["subagents"]["task-2"]["handoff"]["schema_version"] =
            serde_json::json!(999);
    });
    let error = checkpoint.validate().expect_err("handoff schema mismatch rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("unsupported subagent handoff schema")),
        "{error}"
    );

    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["subagents"]["subagents"]["task-2"]["handoff"]["output_format"] =
            serde_json::json!("backend_terminal");
    });
    let error = checkpoint.validate().expect_err("completed backend terminal rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("backend-terminal")),
        "{error}"
    );

    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["subagents"]["subagents"]["task-2"]["handoff"]["summary"] =
            serde_json::json!("x".repeat(crate::MAX_SUBAGENT_HANDOFF_BYTES * 2));
    });
    let error = checkpoint.validate().expect_err("oversized handoff rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("not canonically bounded")),
        "{error}"
    );
}

#[test]
fn old_numeric_cap_checkpoint_fails_closed() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["schema_version"] = serde_json::json!(5);
    });
    let error = checkpoint.validate().expect_err("old schema rejected");
    assert!(
        matches!(error, OrchestratorError::Serialization(ref reason) if reason.contains("unsupported checkpoint schema version")),
        "{error}"
    );
}

#[test]
fn budget_snapshot_caps_are_validated_on_restore() {
    let checkpoint = patched(&sample_checkpoint(), |value| {
        value["budget"]["iterations_max"] = serde_json::json!(999);
    });
    let error = checkpoint.validate().expect_err("cap drift rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("differ from checkpoint config")),
        "{error}"
    );
}

#[test]
fn budget_snapshot_used_over_cap_is_rejected() {
    let config =
        OrchestratorConfig { max_loop_iterations: Some(16), ..OrchestratorConfig::default() };
    let checkpoint = patched(&sample_checkpoint_with(config), |value| {
        value["budget"]["iterations_used"] = serde_json::json!(10_000);
    });
    let error = checkpoint.validate().expect_err("over-cap usage rejected");
    assert!(
        matches!(error, OrchestratorError::InvalidState(ref reason) if reason.contains("exceeds its caps")),
        "{error}"
    );
}
