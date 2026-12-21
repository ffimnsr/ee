use super::*;

fn attribution() -> TelemetryAttribution {
    TelemetryAttribution::new(
        TelemetryVersionLabels {
            provider_version: "provider-v1".into(),
            model_version: "model-v1".into(),
            prompt_version: "prompt-v1".into(),
            manifest_version: "manifest-v1".into(),
            schema_version: "telemetry-v1".into(),
            policy_version: "policy-v1".into(),
            routing_version: "route-v1".into(),
        },
        TelemetryTransport::Acp,
    )
    .expect("valid attribution")
}

fn recorder() -> TelemetryRecorder {
    TelemetryRecorder::new(TelemetryConfig {
        enabled: true,
        max_turns: 2,
        max_events_per_turn: 16,
        max_bytes_per_turn: 4_096,
    })
    .expect("valid config")
}

#[test]
fn disabled_recorder_retains_nothing() {
    let mut recorder = TelemetryRecorder::default();
    assert!(!recorder.start_turn("turn_1", attribution()).expect("disabled"));
    recorder
        .record_started("turn_1", 0, WaterfallStage::ModelCall, 1, None)
        .expect("disabled recording is no-op");
    assert_eq!(
        recorder
            .finish_turn(
                "turn_1",
                TelemetryTurnOutcome::Succeeded,
                TelemetrySummary::default(),
                None,
                Vec::new(),
            )
            .expect("disabled completion"),
        None
    );
    assert!(recorder.completed().is_empty());
    assert!(recorder.export_jsonl().expect("exports").is_empty());
}

#[test]
fn waterfall_records_every_stage_without_content() {
    let mut recorder = recorder();
    recorder.start_turn("turn_1", attribution()).expect("starts");
    let stages = [
        WaterfallStage::ModelRouting,
        WaterfallStage::ModelCall,
        WaterfallStage::ToolExecution,
        WaterfallStage::Approval,
        WaterfallStage::Retry,
        WaterfallStage::Recovery,
        WaterfallStage::Validation,
    ];
    for (index, stage) in stages.into_iter().enumerate() {
        recorder
            .record_started("turn_1", index as u64, stage, index as u64, Some("read_file"))
            .expect("starts phase");
        recorder
            .record_finished(
                "turn_1",
                WaterfallFinish {
                    elapsed_ms: index as u64 + 1,
                    stage,
                    operation_id: index as u64,
                    outcome: WaterfallOutcome::Succeeded,
                    tool_failure: None,
                    tool_name: Some("read_file".into()),
                },
            )
            .expect("finishes phase");
    }
    let record = recorder
        .finish_turn(
            "turn_1",
            TelemetryTurnOutcome::Succeeded,
            TelemetrySummary {
                quality_score: Some(100),
                latency_ms: 12,
                approval_count: 1,
                retry_count: 1,
                repair_count: 1,
                recovery_count: 1,
                validation_count: 1,
                tool_calls: 1,
                model_calls: 1,
                cached_input_tokens: 0,
                cache_creation_input_tokens: 0,
                estimated_cost_microusd: 4,
                tool_failures: BTreeMap::new(),
            },
            None,
            Vec::new(),
        )
        .expect("finishes")
        .expect("enabled record");
    assert_eq!(record.waterfall.len(), 14);
    assert_eq!(record.waterfall[0].sequence, 1);
    assert_eq!(record.waterfall[13].sequence, 14);
    assert_eq!(record.waterfall[0].stage, WaterfallStage::ModelRouting);
    assert_eq!(record.waterfall[12].stage, WaterfallStage::Validation);
}

#[test]
fn typed_failures_aggregate_without_error_messages() {
    let mut recorder = recorder();
    recorder.start_turn("turn_1", attribution()).expect("starts");
    recorder
        .record_finished(
            "turn_1",
            WaterfallFinish {
                elapsed_ms: 4,
                stage: WaterfallStage::ToolExecution,
                operation_id: 2,
                outcome: WaterfallOutcome::Failed,
                tool_failure: Some(ToolFailureReason::StaleState),
                tool_name: Some("write_file".into()),
            },
        )
        .expect("records failure");
    let mut summary = TelemetrySummary::default();
    // Explicit host counters merge with typed failures observed directly
    // from waterfall events.
    summary.record_tool_failure(ToolFailureReason::TransportFailure);
    let record = recorder
        .finish_turn(
            "turn_1",
            TelemetryTurnOutcome::Failed,
            summary,
            ReplayFixtureCandidate::new(1, "stale_revision").ok(),
            vec![RedactedEvidenceRef::new("evidence_1").expect("opaque id")],
        )
        .expect("finishes")
        .expect("record");
    assert_eq!(record.summary.tool_failures[&ToolFailureReason::StaleState], 1);
    assert_eq!(record.summary.tool_failures[&ToolFailureReason::TransportFailure], 1);
    let json = serde_json::to_string(&record).expect("serializes");
    assert!(!json.contains("arguments"));
    assert!(!json.contains("error message"));
    assert!(json.contains("stale_state"));
}

#[test]
fn legacy_tool_error_mapping_is_explicit_and_cancellation_is_not_failure() {
    assert_eq!(
        ToolFailureReason::from_tool_error_kind(ToolErrorKind::InvalidArguments),
        Some(ToolFailureReason::InvalidInput)
    );
    assert_eq!(
        ToolFailureReason::from_tool_error_kind(ToolErrorKind::PermissionDenied),
        Some(ToolFailureReason::PolicyDenial)
    );
    assert_eq!(
        ToolFailureReason::from_tool_error_kind(ToolErrorKind::CommandFailed),
        Some(ToolFailureReason::CommandFailed)
    );
    assert_eq!(ToolFailureReason::from_tool_error_kind(ToolErrorKind::Cancelled), None);
}

#[test]
fn secret_like_labels_are_rejected_before_retention() {
    let error = TelemetryAttribution::new(
        TelemetryVersionLabels {
            provider_version: "provider-v1".into(),
            model_version: "sk-live-1234567890".into(),
            prompt_version: "prompt-v1".into(),
            manifest_version: "manifest-v1".into(),
            schema_version: "schema-v1".into(),
            policy_version: "policy-v1".into(),
            routing_version: "route-v1".into(),
        },
        TelemetryTransport::Acp,
    )
    .expect_err("secret must fail closed");
    assert_eq!(error, TelemetryError::InvalidLabel { field: "model_version" });

    let mut recorder = recorder();
    recorder.start_turn("turn_1", attribution()).expect("starts");
    recorder
        .record_started(
            "turn_1",
            0,
            WaterfallStage::ToolExecution,
            1,
            Some("OPENROUTER_API_KEY=sk-live-123456"),
        )
        .expect("tool name is sanitized");
    let record = recorder
        .finish_turn(
            "turn_1",
            TelemetryTurnOutcome::Succeeded,
            TelemetrySummary::default(),
            None,
            Vec::new(),
        )
        .expect("finishes")
        .expect("record");
    let json = serde_json::to_string(&record).expect("serializes");
    assert!(json.contains("[redacted]"));
    assert!(!json.contains("sk-live-123456"));
}

#[test]
fn fixture_and_evidence_links_are_failure_only() {
    let mut recorder = recorder();
    recorder.start_turn("turn_1", attribution()).expect("starts");
    let candidate = ReplayFixtureCandidate::new(1, "unsafe_terminal").expect("candidate");
    assert_eq!(
        recorder
            .finish_turn(
                "turn_1",
                TelemetryTurnOutcome::Succeeded,
                TelemetrySummary::default(),
                Some(candidate),
                Vec::new(),
            )
            .expect_err("success cannot link a failure fixture"),
        TelemetryError::FixtureCandidateRequiresFailure
    );
    assert!(recorder.active.contains_key("turn_1"), "failed completion preserves active turn");
}

#[test]
fn retention_and_byte_caps_are_deterministic_and_clearable() {
    let mut recorder = TelemetryRecorder::new(TelemetryConfig {
        enabled: true,
        max_turns: 1,
        max_events_per_turn: 16,
        max_bytes_per_turn: 2_048,
    })
    .expect("valid cap");
    for turn in ["turn_1", "turn_2"] {
        recorder.start_turn(turn, attribution()).expect("starts");
        for operation in 0..16 {
            recorder
                .record_started(
                    turn,
                    operation,
                    WaterfallStage::ToolExecution,
                    operation,
                    Some("a_tool_with_a_deliberately_long_but_bounded_identifier"),
                )
                .expect("records");
        }
        recorder
            .finish_turn(
                turn,
                TelemetryTurnOutcome::Succeeded,
                TelemetrySummary::default(),
                None,
                Vec::new(),
            )
            .expect("finishes");
    }
    let completed = recorder.completed();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].turn_id, "turn_2");
    assert!(completed[0].truncated);
    assert!(completed[0].dropped_events > 0);
    let jsonl = recorder.export_jsonl().expect("exports");
    assert_eq!(jsonl.lines().count(), 1);
    assert!(jsonl.len() <= 2_048, "retained record must honor byte cap");
    recorder.clear();
    assert!(recorder.completed().is_empty());
    assert!(recorder.export_jsonl().expect("exports").is_empty());
}

#[test]
fn invalid_retention_configs_fail_closed() {
    assert!(matches!(
        TelemetryRecorder::new(TelemetryConfig {
            enabled: true,
            max_turns: 1,
            max_events_per_turn: 0,
            max_bytes_per_turn: 2_048,
        }),
        Err(TelemetryError::InvalidConfig(_))
    ));
    assert!(matches!(
        TelemetryRecorder::new(TelemetryConfig {
            enabled: true,
            max_turns: 1,
            max_events_per_turn: 1,
            max_bytes_per_turn: 2_047,
        }),
        Err(TelemetryError::InvalidConfig(_))
    ));
}
