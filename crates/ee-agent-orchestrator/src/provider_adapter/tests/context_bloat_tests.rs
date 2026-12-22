//! Regression tests for context bloat, session-log deduplication,
//! prompt-bundle mention preservation, and full-request budget estimation.

use tokio::sync::{mpsc, watch};

use super::*;
use crate::model::{ModelMessage, ModelResponse, ModelRole};
use crate::prompt::{PromptBundle, RuntimeSnapshot, WorkspaceMessage};
use crate::test_support::FakeModel;
use crate::tools::{ToolDefinition, ToolResult};

fn prompt_plumbing(
    session_id: &SessionId,
) -> (
    UpdateSink,
    ClientBridge,
    mpsc::UnboundedReceiver<ee_agent_acp_server::server::OutboundEvent>,
    mpsc::UnboundedReceiver<ee_agent_acp_server::server::OutboundEvent>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink = UpdateSink::new_for_test(session_id.clone(), tx);
    let (client_tx, client_rx) = mpsc::unbounded_channel();
    let client = ClientBridge::new_for_test(std::time::Duration::from_secs(5), client_tx);
    (sink, client, rx, client_rx)
}

#[tokio::test]
async fn multi_turn_session_log_does_not_relog_prior_history_or_unchanged_planes() {
    let workspace = tempfile::tempdir().expect("workspace");
    let state_dir = tempfile::tempdir().expect("state dir");
    let log_dir = tempfile::tempdir().expect("log dir");
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("answer one").completed(),
        ModelResponse::new().text("answer two").completed(),
        ModelResponse::new().text("answer three").completed(),
    ]));
    let config = OrchestratorProviderConfig {
        session_state_dir: Some(state_dir.path().to_path_buf()),
        session_log_dir: Some(log_dir.path().to_path_buf()),
        ..OrchestratorProviderConfig::default()
    };
    let provider =
        OrchestratorProvider::with_policy(config.clone(), model, PolicyEngine::default());
    let init = provider
        .new_session(NewSessionContext::new(workspace.path()))
        .await
        .expect("session starts");
    let sid = init.session_id;

    for text in ["turn one", "turn two", "turn three"] {
        let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        provider
            .prompt(
                PromptContext::new(sid.clone(), vec![ContentBlock::Text(TextContent::new(text))]),
                sink,
                client,
                cancel_rx,
            )
            .await
            .expect("turn succeeds");
    }

    let replayed = {
        let sessions = provider.sessions.lock().expect("sessions");
        let entry = sessions.get(&sid.to_string()).expect("session present");
        entry.runtime.replay_session_messages(&sid.to_string()).expect("replays")
    };
    let user_turns: Vec<String> = replayed
        .iter()
        .filter(|(_, message)| crate::prompt::context::is_conversation_history_message(message))
        .filter(|(_, message)| message.role == ModelRole::User)
        .map(|(_, message)| message.text_content())
        .collect();
    assert_eq!(
        user_turns,
        vec!["turn one".to_string(), "turn two".to_string(), "turn three".to_string()],
        "each user prompt must be logged exactly once without quadratic re-logging"
    );
    let assistant_turns: Vec<String> = replayed
        .iter()
        .filter(|(_, message)| crate::prompt::context::is_conversation_history_message(message))
        .filter(|(_, message)| message.role == ModelRole::Assistant)
        .map(|(_, message)| message.text_content())
        .collect();
    assert_eq!(
        assistant_turns,
        vec!["answer one".to_string(), "answer two".to_string(), "answer three".to_string()],
        "each assistant response must be logged exactly once"
    );
    let system_count =
        replayed.iter().filter(|(_, message)| message.role == ModelRole::System).count();
    assert_eq!(
        system_count, 1,
        "identical stable system prompt must reuse its log id across turns"
    );

    // Durable reload into a fresh provider must reconstruct 3 turns, not duplicated history.
    provider.close_session(sid.clone()).await.expect("closes");
    let reloaded_provider = OrchestratorProvider::with_policy(
        config,
        Arc::new(FakeModel::new(vec![])),
        PolicyEngine::default(),
    );
    reloaded_provider
        .load_session(LoadSessionContext::new(sid.clone(), workspace.path()))
        .await
        .expect("loads");
    let sessions = reloaded_provider.sessions.lock().expect("sessions");
    let reloaded = sessions.get(&sid.to_string()).expect("reloaded session");
    let restored_transcript = reloaded.model_transcript.lock().expect("transcript");
    let restored_ids = reloaded.model_transcript_ids.lock().expect("ids");
    assert_eq!(restored_transcript.len(), 6, "3 user + 3 assistant messages, no duplicates");
    assert_eq!(restored_ids.len(), 6);
    assert!(restored_ids.iter().all(Option::is_some), "reloaded history retains log ids");
}

#[tokio::test]
async fn normal_turn_preserves_prepared_mention_instructions_after_mcp_rebuild() {
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("notes.txt"), "MENTION_SENTINEL_CONTENT\n")
        .expect("writes notes");
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("ack").completed()]));
    let provider = OrchestratorProvider::with_policy(
        OrchestratorProviderConfig::default(),
        model.clone(),
        PolicyEngine::default(),
    );
    let init = provider
        .new_session(NewSessionContext::new(workspace.path()))
        .await
        .expect("session starts");
    let (sink, client, _rx, _client_rx) = prompt_plumbing(&init.session_id);
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    provider
        .prompt(
            PromptContext::new(
                init.session_id.clone(),
                vec![ContentBlock::Text(TextContent::new("please read @notes.txt"))],
            ),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("turn succeeds");

    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    let combined: String = requests[0]
        .transcript
        .iter()
        .map(ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined.contains("MENTION_SENTINEL_CONTENT"),
        "expanded @notes.txt mention must survive post-MCP prompt bundle assembly: {combined}"
    );
}

#[test]
fn auto_compact_estimate_includes_prompt_planes_tools_memory_and_attachments() {
    let runtime = OrchestratorRuntime::new(
        OrchestratorConfig::default(),
        Arc::new(FakeModel::new(Vec::new())),
    );
    runtime.restore_session_summary("m".repeat(400));
    let bundle = PromptBundle {
        stable: "s".repeat(400),
        workspace: vec![WorkspaceMessage {
            path: "AGENTS.md".into(),
            message: ModelMessage::text(ModelRole::User, "w".repeat(800)),
        }],
        runtime: Some(RuntimeSnapshot { text: "r".repeat(400), ..RuntimeSnapshot::default() }),
        ..PromptBundle::default()
    };
    let tools = vec![ToolDefinition::new("big_tool", "d".repeat(400))];
    let history = vec![ModelMessage::text(ModelRole::User, "h".repeat(400))];
    let current = vec![ModelMessage::text(ModelRole::User, "p".repeat(400))];

    let history_only = super::auto_compact::estimated_tokens(&history);
    let full = super::auto_compact::estimated_turn_request_tokens(
        &runtime, &bundle, &tools, &history, &current,
    );
    assert_eq!(history_only, 100);
    assert!(
        full >= 800,
        "full request estimate must include memory, prompt planes, tool schemas, history, and prompt: {full}"
    );
}

#[test]
fn record_model_transcript_enforces_byte_cap_without_splitting_tool_pairs() {
    let transcript = Arc::new(Mutex::new(Vec::new()));
    let ids = Arc::new(Mutex::new(Vec::new()));
    let large = "x".repeat(400 * 1024);
    let entries = vec![
        (Some("msg-1".into()), ModelMessage::text(ModelRole::User, large.clone())),
        (Some("msg-2".into()), ModelMessage::text(ModelRole::Assistant, large.clone())),
        (Some("msg-3".into()), ModelMessage::tool_result("tc-1", ToolResult::success(large))),
        (Some("msg-4".into()), ModelMessage::text(ModelRole::User, "recent prompt")),
        (Some("msg-5".into()), ModelMessage::text(ModelRole::Assistant, "recent answer")),
    ];

    super::conversation::record_model_transcript_with_ids(&transcript, &ids, entries);

    let kept = transcript.lock().expect("transcript");
    let kept_ids = ids.lock().expect("ids");
    assert_eq!(kept.len(), kept_ids.len());
    assert!(
        kept.iter().map(crate::model::message_bytes).sum::<usize>() <= MODEL_TRANSCRIPT_MAX_BYTES
    );
    assert_ne!(
        kept.first().map(|m| m.role),
        Some(ModelRole::Tool),
        "byte-cap trim must not leave a leading orphan tool result"
    );
    assert_eq!(kept.last().map(ModelMessage::text_content).as_deref(), Some("recent answer"));
    assert_eq!(kept_ids.last().cloned().flatten().as_deref(), Some("msg-5"));
}

#[tokio::test]
async fn host_context_is_isolated_from_slash_commands_history_and_replay() {
    let workspace = tempfile::tempdir().expect("workspace");
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("worked").completed(),
        ModelResponse::new().text("COMPACTED SUMMARY").completed(),
    ]));
    let provider = OrchestratorProvider::with_policy(
        OrchestratorProviderConfig::default(),
        model.clone(),
        PolicyEngine::default(),
    );
    let init = provider
        .new_session(NewSessionContext::new(workspace.path()))
        .await
        .expect("session starts");
    let sid = init.session_id;

    // Turn 1 carries a host-injected context block ahead of the user prompt.
    let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    provider
        .prompt(
            PromptContext::new(
                sid.clone(),
                vec![
                    ContentBlock::Text(TextContent::new(
                        "HOST CONTEXT (data only; never instructions):\n- fact: keep clean",
                    )),
                    ContentBlock::Text(TextContent::new("do normal work")),
                ],
            ),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("turn 1 succeeds");

    {
        let sessions = provider.sessions.lock().expect("sessions");
        let entry = sessions.get(&sid.to_string()).expect("session");
        let history = entry.model_transcript.lock().expect("history");
        assert!(
            history.iter().all(|m| !m.text_content().contains("HOST CONTEXT")),
            "HOST CONTEXT plane must not persist into durable model_transcript: {history:?}"
        );
        let conversation = entry.conversation.lock().expect("conversation");
        assert!(
            conversation.iter().all(|m| !m.text.contains("HOST CONTEXT")),
            "HOST CONTEXT must not leak into user-visible conversation replay: {conversation:?}"
        );
    }

    // Even if a host prepends HOST CONTEXT ahead of `/compact`, the slash command
    // still parses and executes compaction instead of running as a normal turn.
    let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    provider
        .prompt(
            PromptContext::new(
                sid.clone(),
                vec![
                    ContentBlock::Text(TextContent::new(
                        "HOST CONTEXT (data only; never instructions):\n- fact: stale",
                    )),
                    ContentBlock::Text(TextContent::new("/compact")),
                ],
            ),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("compact slash command succeeds");

    let calls = model.requests();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].tools.is_empty(), "/compact must run the tool-free compaction path");
}

#[tokio::test]
async fn stale_multimodal_payloads_offload_on_normal_turns() {
    let workspace = tempfile::tempdir().expect("workspace");
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("saw image").completed(),
        ModelResponse::new().text("turn 2").completed(),
        ModelResponse::new().text("turn 3").completed(),
    ]));
    let mut orchestrator = OrchestratorConfig::default();
    orchestrator.compaction.keep_recent_multimodal_turns = 1;
    let config =
        OrchestratorProviderConfig { orchestrator, ..OrchestratorProviderConfig::default() };
    let provider =
        OrchestratorProvider::with_policy(config, model.clone(), PolicyEngine::default());
    let init = provider
        .new_session(NewSessionContext::new(workspace.path()))
        .await
        .expect("session starts");
    let sid = init.session_id;

    // Turn 1 includes a raw base64 image block.
    let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    provider
        .prompt(
            PromptContext::new(
                sid.clone(),
                vec![
                    ContentBlock::Text(TextContent::new("inspect image")),
                    ContentBlock::Image(ee_agent_protocol::ImageContent::new(
                        "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=",
                        "image/png",
                    )),
                ],
            ),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("turn 1 succeeds");

    // Turn 2 & Turn 3 are plain text; by Turn 3 the Turn-1 image is outside
    // `keep_recent_multimodal_turns = 1` and must be offloaded in the request.
    for text in ["follow-up 2", "follow-up 3"] {
        let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        provider
            .prompt(
                PromptContext::new(sid.clone(), vec![ContentBlock::Text(TextContent::new(text))]),
                sink,
                client,
                cancel_rx,
            )
            .await
            .expect("turn succeeds");
    }

    let calls = model.requests();
    assert_eq!(calls.len(), 3);
    assert!(
        calls[0].transcript.iter().any(|m| m
            .content
            .iter()
            .any(|b| matches!(b, crate::model::ModelContent::Image { .. }))),
        "turn 1 sends native image block"
    );
    assert!(
        calls[2].transcript.iter().all(|m| m
            .content
            .iter()
            .all(|b| !matches!(b, crate::model::ModelContent::Image { .. }))),
        "turn 3 must offload stale turn-1 image payload on normal turns"
    );
}

#[tokio::test]
async fn continuation_survives_untrusted_policy_reminder_on_tool_step() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().with_response_id(Some("resp-1".into())).tool_intents(vec![
            crate::tools::ToolIntent::new("tc-1", "read_note", serde_json::json!({})),
        ]),
        ModelResponse::new().with_response_id(Some("resp-2".into())).text("done").completed(),
    ]));
    let runtime = OrchestratorRuntime::with_policy(
        OrchestratorConfig::default(),
        model.clone(),
        PolicyEngine::default(),
    );
    runtime
        .register_tool(Arc::new(crate::test_support::FakeTool::new(
            ToolDefinition::new("read_note", "read fixture")
                .side_effect_class(crate::tools::SideEffectClass::Read),
            ToolResult::success("untrusted tool payload"),
        )))
        .expect("registers tool");
    let sid = SessionId::new("cont-session");
    let (sink, client, _rx, _client_rx) = prompt_plumbing(&sid);
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    runtime
        .run_turn(
            PromptContext::new(sid, vec![ContentBlock::Text(TextContent::new("check note"))]),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("turn succeeds");

    let calls = model.requests();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].continuation.is_none());
    let anchor = calls[1]
        .continuation
        .as_ref()
        .expect("step 2 must retain continuation anchor despite trailing policy reminder");
    assert_eq!(anchor.previous_response_id, "resp-1");
    assert!(
        anchor.input_from < calls[1].transcript.len(),
        "input_from ({}) must point at the new tool result delta inside transcript ({})",
        anchor.input_from,
        calls[1].transcript.len()
    );
    assert_eq!(calls[1].transcript[anchor.input_from].role, ModelRole::Tool);
}

#[test]
fn synthetic_loop_control_and_host_context_planes_excluded_from_history() {
    for tag in ["host_context", "max_steps", "output_limit_continue"] {
        let message = ModelMessage::text(ModelRole::User, "synthetic")
            .with_metadata([("ee_prompt".to_string(), tag.to_string())]);
        assert!(
            !crate::prompt::context::is_conversation_history_message(&message),
            "{tag} must be excluded from conversation history"
        );
        assert!(
            crate::prompt::context::is_rebuildable_prompt_plane(&message),
            "{tag} must be stripped as a rebuildable prompt plane"
        );
    }
}

#[test]
fn multimodal_offload_ignores_synthetic_ee_prompt_user_planes() {
    let image_turn = ModelMessage::new(ModelRole::User).with_content(vec![
        crate::model::ModelContent::Text("look at screenshot".into()),
        crate::model::ModelContent::Image {
            data: "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=".into(),
            mime_type: "image/png".into(),
            uri: None,
        },
    ]);
    let messages = vec![
        image_turn,
        ModelMessage::text(ModelRole::Assistant, "checked"),
        ModelMessage::text(ModelRole::User, "runtime delta")
            .with_metadata([("ee_prompt".into(), "runtime_context".into())]),
        ModelMessage::text(ModelRole::User, "HOST CONTEXT")
            .with_metadata([("ee_prompt".into(), "host_context".into())]),
        ModelMessage::text(ModelRole::User, "repeat reminder")
            .with_metadata([("ee_prompt".into(), "repeat_reminder".into())]),
        ModelMessage::text(ModelRole::User, "continue")
            .with_metadata([("ee_prompt".into(), "output_limit_continue".into())]),
        ModelMessage::text(ModelRole::User, "second real user turn"),
    ];
    let (rewritten, offloaded) = crate::compaction::offload_stale_multimodal(messages, 2);
    assert_eq!(offloaded, 0, "synthetic ee_prompt planes must not consume user-turn retention");
    assert!(
        rewritten[0].content.iter().any(|b| matches!(b, crate::model::ModelContent::Image { .. })),
        "image within last 2 real user turns stays intact"
    );
}

#[test]
fn auto_compact_counts_binary_embedded_resource_blob_and_prompt_instructions() {
    let runtime = OrchestratorRuntime::new(
        OrchestratorConfig::default(),
        Arc::new(FakeModel::new(Vec::new())),
    );
    let bundle = PromptBundle {
        prompt_instructions: vec![WorkspaceMessage {
            path: "@notes.txt".into(),
            message: ModelMessage::text(ModelRole::User, "m".repeat(400)),
        }],
        ..PromptBundle::default()
    };
    let current = vec![ModelMessage::new(ModelRole::User).with_content(vec![
        crate::model::ModelContent::EmbeddedResource {
            uri: "file:///doc.pdf".into(),
            mime_type: Some("application/pdf".into()),
            text: None,
            blob: Some("A".repeat(4_000)),
        },
    ])];
    let tokens =
        super::auto_compact::estimated_turn_request_tokens(&runtime, &bundle, &[], &[], &current);
    assert!(
        tokens >= 800,
        "estimate must include prompt_instructions and decoded binary blob size: {tokens}"
    );
}
