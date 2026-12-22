//! Runtime tests: compact.
use super::*;

#[tokio::test]
async fn compact_turn_preserves_protected_memory_and_invokes_no_tools() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text("SUMMARY TEXT").completed()]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone());
    let (sink, client, mut rx) = plumbing();
    let events = EventRecorder::new();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = runtime
        .run_turn_recording(prompt("/compact"), sink, client, cancel_rx, events.clone())
        .await
        .expect("compaction turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    // Exactly one model call, no tools, compaction prompt in system.
    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].tools.is_empty(), "no tools may be exposed during compaction");
    let crate::model::ModelContent::Text(system) = &calls[0].transcript[0].content[0] else {
        panic!("expected system text");
    };
    assert!(system.contains("You are acting as a compaction engine"), "{system}");

    // The summary is stored as model-derived session memory; protected
    // keys survive; the deterministic pass merged the duplicates.
    let memory = runtime.memory();
    assert_eq!(memory.query("summary:session").expect("stored").value, "SUMMARY TEXT");
    assert_eq!(memory.query("decision:api").expect("kept").value, "use v2");
    assert_eq!(memory.query("constraint:offline").expect("kept").value, "no network");
    assert_eq!(memory.query("validation:tests").expect("kept").value, "all pass");
    assert_eq!(memory.query("obs:file").expect("kept").value, "new read", "merged");
    assert_eq!(memory.query_prefix("obs:").len(), 1, "duplicates merged");

    // No tools ran, no plan was emitted, and the report message carries
    // the deterministic counts.
    let recorded = events.events();
    assert!(
        !recorded.iter().any(|event| matches!(event, OrchestratorEvent::ToolStarted { .. })),
        "no tool lifecycle events: {recorded:?}"
    );
    let report = next_update(&mut rx).await;
    let SessionUpdate::AgentMessageChunk(chunk) = report else {
        panic!("expected the compaction report message");
    };
    let ContentBlock::Text(text) = chunk.content else {
        panic!("expected text content");
    };
    assert!(text.text.contains("Session compacted:"), "{}", text.text);
    assert!(text.text.contains("merged 1 duplicate facts"), "{}", text.text);
    assert!(text.text.contains("preserved 3 protected items"), "{}", text.text);
    assert!(text.text.contains("stored 27 summary bytes"), "{}", text.text);
}

#[tokio::test]
async fn compact_tool_compacts_mid_turn_and_returns_to_the_loop() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-compact",
            "compact",
            serde_json::json!({ "instructions": "keep API v2" }),
        )]),
        ModelResponse::new().text("NEW SUMMARY").completed(),
        ModelResponse::new().text("continued").completed(),
    ]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone()).into_shared();
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let events = EventRecorder::new();

    let result = runtime
        .run_turn_recording(prompt("please compact"), sink, client, cancel_rx, events.clone())
        .await
        .expect("compact tool turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 3, "step, compaction call, follow-up step");
    assert!(
        calls[0].tools.iter().any(|tool| tool.name == "compact"),
        "compact tool advertised to the root turn"
    );
    assert!(calls[1].tools.is_empty(), "compaction model call exposes no tools");
    let crate::model::ModelContent::Text(instructions) = &calls[1].transcript[1].content[0] else {
        panic!("expected compaction instructions");
    };
    assert_eq!(instructions, "keep API v2");

    assert_eq!(
        runtime.memory().query("summary:session").expect("summary stored").value,
        "NEW SUMMARY"
    );
    assert!(
        events.events().iter().any(|event| match event {
            OrchestratorEvent::ToolFinished { tool_name, success, .. } => {
                *success && tool_name == "compact"
            }
            _ => false,
        }),
        "compact tool lifecycle recorded: {:?}",
        events.events()
    );
}

#[tokio::test]
async fn compact_tool_trims_active_transcript_and_refreshes_memory_mid_turn() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-read",
            "echo_read",
            serde_json::json!({}),
        )]),
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-compact",
            "compact",
            serde_json::json!({ "instructions": "keep only essentials" }),
        )]),
        ModelResponse::new().text("COMPACTED MID-TURN SUMMARY").completed(),
        ModelResponse::new().text("finished after compact").completed(),
    ]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone()).into_shared();
    runtime
        .register_tool(Arc::new(crate::test_support::FakeTool::new(
            crate::tools::ToolDefinition::new("echo_read", "read fixture")
                .side_effect_class(crate::tools::SideEffectClass::Read),
            crate::tools::ToolResult::success("PRE_COMPACT_BULKY_TOOL_OUTPUT_SENTINEL"),
        )))
        .expect("registers read tool");
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = runtime
        .run_turn(prompt("initial prompt before compact"), sink, client, cancel_rx)
        .await
        .expect("turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 4, "step1, step2(compact), compaction call, follow-up step");
    // Step 2 still saw the bulky read result before compaction.
    let before_json = serde_json::to_string(&calls[1].transcript).expect("serializes");
    assert!(before_json.contains("PRE_COMPACT_BULKY_TOOL_OUTPUT_SENTINEL"), "{before_json}");

    // Follow-up step after `compact` dropped pre-compaction turns, refreshed
    // `Memory facts:` with the new summary, and kept the balanced compact pair.
    let follow_up = &calls[3].transcript;
    let follow_up_json = serde_json::to_string(follow_up).expect("serializes");
    assert!(
        !follow_up_json.contains("PRE_COMPACT_BULKY_TOOL_OUTPUT_SENTINEL"),
        "pre-compaction tool output must be trimmed mid-turn: {follow_up_json}"
    );
    assert!(
        follow_up_json.contains("COMPACTED MID-TURN SUMMARY"),
        "follow-up step must see refreshed summary in Memory facts: {follow_up_json}"
    );
    assert!(
        follow_up.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, crate::model::ModelContent::ToolCall { tool_call_id, .. } if tool_call_id == "tc-compact")
            })
        }),
        "active compact tool call stays paired with its result"
    );
    assert!(
        follow_up.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, crate::model::ModelContent::ToolResult { tool_call_id, .. } if tool_call_id == "tc-compact")
            })
        }),
        "active compact tool result remains present"
    );
}

#[tokio::test]
async fn staged_pressure_band_one_relieves_read_bloat_without_llm_compaction() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-1",
            "echo_big",
            serde_json::json!({ "seq": 1 }),
        )]),
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-2",
            "echo_big",
            serde_json::json!({ "seq": 2 }),
        )]),
        ModelResponse::new().text("answered without LLM compaction").completed(),
    ]));
    let config = OrchestratorConfig {
        // llm_threshold(12_000, 50) = 3_000 tokens; micro_threshold = 2_250.
        // After step 2 raw size (~3_530 tokens) crosses both, but Band 1
        // shrinks tc-1 (~3_500B -> ~450B) bringing projected tokens down to
        // ~2_730 (< 3_000) so Band 2 LLM compaction does NOT fire.
        context_window_tokens: 12_000,
        compaction: crate::compaction::CompactionConfig {
            auto_threshold_percent: 50,
            auto_retained_messages: 2,
            ..crate::compaction::CompactionConfig::default()
        },
        ..OrchestratorConfig::default()
    };
    let runtime = compact_runtime(config, model.clone()).into_shared();
    runtime
        .register_tool(Arc::new(crate::test_support::FakeTool::new(
            crate::tools::ToolDefinition::new("echo_big", "returns large read output")
                .side_effect_class(crate::tools::SideEffectClass::Read),
            crate::tools::ToolResult::success(format!("BIG_READ_PAYLOAD_{}", "x".repeat(3_500))),
        )))
        .expect("registers read tool");
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = runtime
        .run_turn(prompt("run two reads"), sink, client, cancel_rx)
        .await
        .expect("turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 3, "Band 1 relief avoids LLM compaction call");
    let step3_json = serde_json::to_string(&calls[2].transcript).expect("serializes");
    assert!(
        step3_json.contains("compacted read output: echo_big"),
        "older read result tc-1 must be deterministically shrunk in step 3: {step3_json}"
    );
    assert!(
        step3_json.contains(&"x".repeat(3_000)),
        "most recent read tc-2 must stay intact in retained tail"
    );
    assert!(
        runtime.memory().query("summary:session").is_none(),
        "no LLM compaction summary written when Band 1 relieved pressure"
    );
}

#[tokio::test]
async fn mid_turn_auto_compact_summarizes_before_overflow_and_keeps_recent_pair() {
    let assistant_notes = "N".repeat(2_000);
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text(assistant_notes.clone()).tool_intents(vec![
            crate::tools::ToolIntent::new("tc-1", "echo_big", serde_json::json!({ "seq": 1 })),
        ]),
        ModelResponse::new().text(assistant_notes).tool_intents(vec![
            crate::tools::ToolIntent::new("tc-2", "echo_big", serde_json::json!({ "seq": 2 })),
        ]),
        // Proactive mid-turn auto-compaction fires before step 3 because
        // post-Band-1 projected tokens still exceed llm_threshold.
        ModelResponse::new().text("MID_TURN_AUTO_COMPACT_SUMMARY").completed(),
        ModelResponse::new().text("final answer after auto compact").completed(),
    ]));
    let config = OrchestratorConfig {
        // llm_threshold(10_000, 50) = 2_500 tokens.
        // Step 1 adds ~1_000 tokens (~2_330 < 2_500). Step 2 adds ~1_000 more;
        // even after Band 1 shrinks tc-1, non-shrinkable assistant reasoning +
        // recent tail (~2_950 tokens) stays >= 2_500 so Band 2 fires before step 3.
        context_window_tokens: 10_000,
        compaction: crate::compaction::CompactionConfig {
            auto_threshold_percent: 50,
            auto_retained_messages: 2,
            ..crate::compaction::CompactionConfig::default()
        },
        ..OrchestratorConfig::default()
    };
    let runtime = compact_runtime(config, model.clone()).into_shared();
    runtime
        .register_tool(Arc::new(crate::test_support::FakeTool::new(
            crate::tools::ToolDefinition::new("echo_big", "returns large read output")
                .side_effect_class(crate::tools::SideEffectClass::Read),
            crate::tools::ToolResult::success(format!("BIG_READ_PAYLOAD_{}", "x".repeat(2_000))),
        )))
        .expect("registers read tool");
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = runtime
        .run_turn(prompt("run multi-step read"), sink, client, cancel_rx)
        .await
        .expect("turn succeeds");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 4, "step1, step2, proactive auto-compact call, step3");
    assert!(calls[2].tools.is_empty(), "call 3 must be the tool-free compaction call");

    let step3 = &calls[3].transcript;
    let step3_json = serde_json::to_string(step3).expect("serializes");
    assert!(
        step3_json.contains("MID_TURN_AUTO_COMPACT_SUMMARY"),
        "step 3 must see refreshed summary in Memory facts: {step3_json}"
    );
    assert!(
        !step3_json.contains("tc-1"),
        "pre-tail tool call tc-1 must be folded out of step 3: {step3_json}"
    );
    assert!(
        step3_json.contains("tc-2"),
        "most recent tool call/result pair tc-2 must stay intact in retained tail: {step3_json}"
    );
    assert_eq!(
        runtime.memory().query("summary:session").expect("summary stored").value,
        "MID_TURN_AUTO_COMPACT_SUMMARY"
    );
}

#[tokio::test]
async fn subagent_without_compact_hook_gets_band_one_micro_compaction() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-1",
            "echo_big",
            serde_json::json!({ "seq": 1 }),
        )]),
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-2",
            "echo_big",
            serde_json::json!({ "seq": 2 }),
        )]),
        ModelResponse::new().text("subagent finished").completed(),
    ]));
    let config = OrchestratorConfig {
        context_window_tokens: 8_000,
        compaction: crate::compaction::CompactionConfig {
            auto_threshold_percent: 50,
            auto_retained_messages: 2,
            ..crate::compaction::CompactionConfig::default()
        },
        ..OrchestratorConfig::default()
    };
    let tools = Arc::new(Mutex::new(crate::tools::ToolRegistry::new()));
    tools
        .lock()
        .expect("registry poisoned")
        .register(Arc::new(crate::test_support::FakeTool::new(
            crate::tools::ToolDefinition::new("echo_big", "returns large read output")
                .side_effect_class(crate::tools::SideEffectClass::Read),
            crate::tools::ToolResult::success(format!("SUBAGENT_PAYLOAD_{}", "y".repeat(3_500))),
        )))
        .expect("registers tool");
    let budget = Arc::new(Mutex::new(crate::budget::BudgetTracker::new(&config)));
    let engine = crate::loop_engine::LoopEngine::new(
        config,
        model.clone(),
        tools,
        budget,
        crate::policy::PolicyEngine::default(),
        EventRecorder::new(),
        crate::loop_engine::LoopOptions {
            depth: 1,
            compact_tool: None,
            ..crate::loop_engine::LoopOptions::default()
        },
    );
    let task = crate::tasks::TaskNode::new(
        crate::tasks::TaskId::new("child-1"),
        "research",
        "inspect files",
    );
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = engine
        .run_with_system_context(
            prompt("inspect codebase"),
            sink,
            client,
            cancel_rx,
            task,
            crate::prompt::context::TurnSystemContext::default(),
        )
        .await
        .expect("subagent completes");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 3, "no compact hook means zero LLM compaction calls");
    let step3_json = serde_json::to_string(&calls[2].transcript).expect("serializes");
    assert!(
        step3_json.contains("compacted read output: echo_big"),
        "child subagent must shrink old bulky read tc-1 under Band 1 pressure: {step3_json}"
    );
    assert!(
        step3_json.contains(&"y".repeat(3_000)),
        "child subagent must keep newest read tc-2 intact"
    );
}

#[tokio::test]
async fn compact_tool_is_not_advertised_without_a_shared_runtime() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("answer").completed()]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    runtime
        .run_turn(prompt("answer only"), sink, client, cancel_rx)
        .await
        .expect("ordinary turn succeeds");

    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    assert!(
        !calls[0].tools.iter().any(|tool| tool.name == "compact"),
        "no hook means no compact advertisement"
    );
}

#[tokio::test]
async fn compact_turn_context_is_byte_bounded() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("SUMMARY").completed()]));
    let mut memory = MemoryStore::new(4_096);
    for index in 0..50 {
        memory.insert(MemoryItem::new(format!("obs:{index}"), "v".repeat(20))).expect("inserts");
    }
    let config = OrchestratorConfig {
        compaction: crate::compaction::CompactionConfig {
            max_input_bytes: 300,
            ..crate::compaction::CompactionConfig::default()
        },
        ..OrchestratorConfig::default()
    };
    let runtime = OrchestratorRuntime::with_state(
        config,
        model.clone(),
        crate::policy::PolicyEngine::default(),
        TaskGraph::new(),
        memory,
    );
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    runtime
        .run_turn(prompt("/compact"), sink, client, cancel_rx)
        .await
        .expect("compaction turn succeeds");

    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    let crate::model::ModelContent::Text(system) = &calls[0].transcript[0].content[0] else {
        panic!("expected system text");
    };
    // The compaction context itself is bounded to 300 bytes; the fixed
    // checkpoint instruction is separate and must stay near 2 KiB.
    assert!(system.len() < 2_048, "system message bounded: {} bytes", system.len());
    assert!(system.contains("obs:49"), "newest memory retained: {system}");
    assert!(!system.contains("obs:0"), "oldest memory dropped for the bound: {system}");
}

#[tokio::test]
async fn compact_turn_rejects_empty_summary_without_memory_changes() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().completed()]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone());
    let memory_before = runtime.memory();
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let error = runtime
        .run_turn(prompt("/compact"), sink, client, cancel_rx)
        .await
        .expect_err("empty summaries reject");
    assert!(
        matches!(&error, OrchestratorError::InvalidState(reason)
            if reason.contains("compaction summary was empty")),
        "{error}"
    );
    assert_eq!(
        runtime.memory(),
        memory_before,
        "failed compaction must not commit duplicate merging or decay"
    );
    assert_eq!(model.call_count(), 1);
}

#[tokio::test]
async fn compact_turn_respects_cancellation_before_model_call() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("SUMMARY").completed()]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(true);

    let error = runtime
        .run_turn(prompt("/compact"), sink, client, cancel_rx)
        .await
        .expect_err("pre-cancelled compaction stops");
    assert_eq!(error, OrchestratorError::Cancellation);
    assert_eq!(model.call_count(), 0, "no model call after cancellation");
    assert!(runtime.memory().query("summary:session").is_none());
}

#[tokio::test]
async fn compact_prefix_collision_runs_the_normal_loop() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text("normal answer").completed()]));
    let runtime = compact_runtime(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = runtime
        .run_turn(prompt("/compactness"), sink, client, cancel_rx)
        .await
        .expect("prefix collisions are ordinary prompts");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let calls = model.requests();
    assert_eq!(calls.len(), 1);
    // The loop prepends a system message with memory facts; the user
    // message carries the original prompt verbatim.
    assert_eq!(calls[0].transcript[0].role, ModelRole::System);
    assert_eq!(calls[0].transcript[1].role, ModelRole::User);
    assert_eq!(
        calls[0].transcript[1].content,
        vec![crate::model::ModelContent::Text("/compactness".into())]
    );
    assert!(!calls[0].tools.is_empty(), "normal loop advertises tools");
    assert_eq!(runtime.tasks().len(), 1, "root task created by the normal loop");
    assert!(runtime.memory().query("summary:session").is_none());
}
