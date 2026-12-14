//! `/rubber-duck` shorthands, route switching, `/status`, and full findings.

use std::time::Duration;

use ee_agent_orchestrator::{
    CRITIQUE_REPORT_SCHEMA_VERSION, CritiqueFinding, CritiqueReport, CritiqueSeverity,
    CritiqueTarget, FindingConfidence, FindingEvidence, format_critique_findings,
    format_critique_status,
};
use ee_agent_protocol::{RubberDuckCommand, RubberDuckReviewTarget, parse_rubber_duck_command};

use std::sync::mpsc as std_mpsc;
use std::time::Instant;

use tokio::sync::watch;

use ee_agent_host::{CriticProgressEvent, ExternalCritiqueOutcome};

use crate::app::agent_pane::PendingExternalCritic;

use super::*;
use crate::app::agent_pane::RubberDuckRoute;

fn start_alpha(app: &mut App) {
    run_ex(app, "agents_new alpha");
    wait_until(app, "alpha thread ready", |app| {
        app.agents.threads.len() == 1 && app.agents.threads[0].state == ThreadUiState::Ready
    });
}

fn alpha_with_models() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({
            "sessionId": "alpha-session",
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "claude-sonnet-4",
                "options": [
                    { "value": "claude-sonnet-4", "name": "Sonnet" },
                    { "value": "openai/gpt-5", "name": "GPT-5" }
                ]
            }]
        }))
        .wait_for("session/set_mode")
        .respond(json!({}))
}

fn beta_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "beta-session" }))
        .wait_for("session/set_mode")
        .respond(json!({}))
}

fn submit(app: &mut App, text: &str) {
    type_text(app, text);
    press(app, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn shorthands_parse_to_auto_diff_plan_and_user_question_targets() {
    assert_eq!(
        parse_rubber_duck_command(None),
        Ok(RubberDuckCommand::Review { target: None, question: None })
    );
    assert_eq!(
        parse_rubber_duck_command(Some("diff")),
        Ok(RubberDuckCommand::Review {
            target: Some(RubberDuckReviewTarget::Diff),
            question: None,
        })
    );
    assert_eq!(
        parse_rubber_duck_command(Some("plan check ordering")),
        Ok(RubberDuckCommand::Review {
            target: Some(RubberDuckReviewTarget::Plan),
            question: Some(String::from("check ordering")),
        })
    );
    assert_eq!(
        parse_rubber_duck_command(Some("why is auth failing?")),
        Ok(RubberDuckCommand::Review {
            target: None,
            question: Some(String::from("why is auth failing?")),
        })
    );
}

#[test]
fn use_switches_the_session_local_route_without_toml_edits() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);

    submit(&mut app, "/rubber-duck use off");
    assert!(!app.config.agents.rubber_duck.enabled);
    assert_eq!(app.resolve_rubber_duck_route(), RubberDuckRoute::Disabled);
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("rubber-duck target set: off")),
        "{:?}",
        app.backend.status_message
    );

    submit(&mut app, "/rubber-duck use agent:beta");
    assert_eq!(
        app.config.agents.rubber_duck.target,
        crate::config::RubberDuckTarget::Agent(String::from("beta"))
    );
    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::CrossProvider(String::from("beta"))
    );

    submit(&mut app, "/rubber-duck use auto");
    assert_eq!(app.config.agents.rubber_duck.target, crate::config::RubberDuckTarget::Auto);
    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::CrossProvider(String::from("beta"))
    );
}

#[test]
fn invalid_use_targets_are_rejected_and_keep_the_previous_route() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    submit(&mut app, "/rubber-duck use agent:beta");

    submit(&mut app, "/rubber-duck use nope");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("usage: /rubber-duck use")),
        "{:?}",
        app.backend.status_message
    );
    assert_eq!(
        app.config.agents.rubber_duck.target,
        crate::config::RubberDuckTarget::Agent(String::from("beta"))
    );

    submit(&mut app, "/rubber-duck use agent:alpha");
    assert!(
        app.backend.status_message.as_deref().is_some_and(|line| line.contains("must differ")),
        "{:?}",
        app.backend.status_message
    );
    assert_eq!(
        app.config.agents.rubber_duck.target,
        crate::config::RubberDuckTarget::Agent(String::from("beta"))
    );
}

#[test]
fn model_target_requires_an_advertised_model_option_and_applies_immediately() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);

    submit(&mut app, "/rubber-duck use model:openai/gpt-5");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("does not advertise a model config option")),
        "{:?}",
        app.backend.status_message
    );

    let (mut app, _temp, _alpha, _beta) =
        two_fake_agents_app_with_scripts(alpha_with_models(), beta_script());
    start_alpha(&mut app);
    submit(&mut app, "/rubber-duck use model:openai/gpt-5");
    assert_eq!(
        app.config.agents.rubber_duck.target,
        crate::config::RubberDuckTarget::Model(String::from("openai/gpt-5"))
    );
    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::SameProvider { model_id: String::from("openai/gpt-5") }
    );
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("applies on the next critique")),
        "{:?}",
        app.backend.status_message
    );
    assert!(
        !app.backend.status_message.as_deref().is_some_and(|line| line.contains("/reload")),
        "{:?}",
        app.backend.status_message
    );
}

#[test]
fn status_shows_route_target_and_timeout_without_noisy_banners() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.config.agents.rubber_duck.timeout_ms = Some(5_000);

    submit(&mut app, "/rubber-duck status");
    let line = app.backend.status_message.as_deref().expect("status line");
    assert!(line.contains("auto -> beta"), "{line}");
    assert!(line.contains("target auto"), "{line}");
    assert!(line.contains("timeout 5000ms"), "{line}");
    assert!(line.contains("read-only"), "{line}");
    assert!(!line.contains("estimated cost"), "{line}");
}

#[test]
fn status_command_appends_the_resolved_critic_route_token() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);

    submit(&mut app, "/status");
    let status = app.agents.threads[0].system_notices().last().cloned().unwrap_or_default();
    assert!(status.contains("critic") && status.contains("beta"), "{status}");
}

#[test]
fn same_provider_route_is_client_owned_without_a_provider_command() {
    let (mut app, temp, _alpha, _beta) =
        two_fake_agents_app_with_scripts(alpha_with_models(), beta_script());
    fs::write(temp.path().join("lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    commit_git_baseline(temp.path());
    start_alpha(&mut app);
    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Model(String::from("openai/gpt-5"));

    submit(&mut app, "/rubber-duck plan check ordering");
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("rubber-duck [alpha/openai/gpt-5] · running")),
        "{:?}",
        app.backend.status_message
    );
}
#[test]
fn explicit_diff_targets_implementation_even_on_a_clean_tree() {
    let (mut app, temp, _alpha, _beta) = two_fake_agents_app();
    fs::write(temp.path().join("lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    commit_git_baseline(temp.path());

    let alpha = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "alpha-root" }))
            .wait_for("session/set_mode")
            .respond(json!({}))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "alpha-root",
                wire::agent_message_chunk("root-synthesis", "Diff reviewed; no findings."),
            ))
            .respond(json!({ "stopReason": "end_turn" })),
    );
    let report = r#"{"schema_version":1,"target":{"kind":"implementation"},"findings":[]}"#;
    let beta = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "beta-critic" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "beta-critic",
                wire::agent_message_chunk("critic-report", report),
            ))
            .respond(json!({ "stopReason": "end_turn" })),
    );
    app.agents.test_fake_transports.insert(String::from("alpha"), Arc::new(alpha));
    app.agents.test_fake_transports.insert(String::from("beta"), Arc::new(beta.clone()));
    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Agent(String::from("beta"));

    start_alpha(&mut app);
    submit(&mut app, "/rubber-duck diff");
    wait_until(&mut app, "root synthesis completed", |app| {
        app.agents.threads[0]
            .message_pairs()
            .iter()
            .any(|(_, text)| text.contains("Diff reviewed; no findings."))
    });
    let critic_prompt = beta.agent().requests_by_method("session/prompt");
    assert_eq!(critic_prompt.len(), 1);
    let prompt_text =
        critic_prompt[0]["params"]["prompt"][0]["text"].as_str().expect("critic prompt text");
    assert!(
        prompt_text.contains("\"kind\":\"implementation\""),
        "explicit diff must target implementation on a clean tree: {prompt_text}"
    );
}

#[test]
fn live_progress_is_visible_and_cleared_on_cancellation() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.agents.threads[0]
        .push_system("rubber-duck [alpha/openai/gpt-5] · running · timeout none · read-only");
    let (progress_tx, progress_rx) = std_mpsc::channel();
    let (cancel, _cancel_rx) = watch::channel(false);
    let (reply_tx, reply_rx) = std_mpsc::channel();
    app.agents.pending_external_critic = Some(PendingExternalCritic {
        root_session_id: app.agents.threads[0].session_id.clone(),
        requested_revision: String::from("rev-1"),
        started_at: Instant::now(),
        cancel,
        reply: reply_rx,
        progress: progress_rx,
        tools_seen: 0,
        last_activity: String::from("connecting"),
        route_label: String::from("alpha/openai/gpt-5"),
    });

    progress_tx
        .send(CriticProgressEvent::ToolActivity {
            title: String::from("reading src/lib.rs"),
            kind: String::from("read"),
            status: String::from("in_progress"),
        })
        .unwrap();
    app.pump_external_critic_progress();
    let line = app.backend.status_message.as_deref().expect("live progress line");
    assert!(line.contains("rubber-duck [alpha/openai/gpt-5]"), "{line}");
    assert!(line.contains("reading src/lib.rs (1 tools)"), "{line}");
    assert!(line.contains("read-only"), "{line}");
    let notices = app.agents.threads[0].system_notices();
    assert!(
        notices.iter().any(|notice| notice.contains("reading src/lib.rs")),
        "progress must reach the transcript notice: {notices:?}"
    );
    assert_eq!(
        notices.iter().filter(|notice| notice.starts_with("rubber-duck [")).count(),
        1,
        "progress must update the running notice, not append: {notices:?}"
    );

    reply_tx.send(ExternalCritiqueOutcome::Cancelled).unwrap();
    app.pump_external_critic_reply();
    assert_eq!(app.backend.status_message.as_deref(), Some("external rubber duck cancelled"));
    assert!(app.agents.pending_external_critic.is_none());
    let notices = app.agents.threads[0].system_notices();
    assert!(notices.iter().any(|notice| notice == "external rubber duck cancelled"), "{notices:?}");
    assert!(!notices.iter().any(|notice| notice.contains("reading src/lib.rs")), "{notices:?}");
}

#[test]
fn findings_render_in_a_titled_collapsible_group() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    let group = app.agents.threads[0].push_rubber_duck_findings(
        "## rubber-duck findings\n\n### [blocking] plan-order\n\n- **issue:** stale plan",
    );
    let expanded = crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(expanded.contains("rubber-duck review"), "{expanded}");
    assert!(expanded.contains("stale plan"), "{expanded}");

    assert!(app.agents.threads[0].selectable_response_group_ids().contains(&group));
    app.agents.threads[0].selected_response_group = Some(group);
    app.agents_toggle_selected_response_group();
    assert!(app.agents.threads[0].collapsed_response_groups.contains(&group));
    let collapsed =
        crate::ui::agents_pane::agent_transcript_lines(&app, &app.agents.threads[0], 80)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
    assert!(collapsed.contains("rubber-duck review"), "{collapsed}");
    assert!(!collapsed.contains("stale plan"), "{collapsed}");
}

#[test]
fn full_findings_render_every_field_and_citation_without_truncation() {
    let issue = "x".repeat(2_048);
    let report = CritiqueReport {
        schema_version: CRITIQUE_REPORT_SCHEMA_VERSION,
        target: CritiqueTarget::Plan,
        findings: vec![CritiqueFinding {
            key: String::from("plan-order"),
            severity: CritiqueSeverity::Blocking,
            issue: issue.clone(),
            impact: String::from("user evidence can be lost"),
            recommended_change: String::from("persist evidence before synthesis"),
            confidence: FindingConfidence::High,
            evidence: vec![
                FindingEvidence::File(String::from("src/app.rs")),
                FindingEvidence::Tool(String::from("read_file")),
                FindingEvidence::Context(String::from("plan")),
            ],
        }],
    };

    let findings = format_critique_findings(&report);
    assert!(findings.contains("### [blocking] plan-order"), "{findings}");
    assert!(findings.contains(&issue), "long issue must not be truncated");
    assert!(findings.contains("- **impact:** user evidence can be lost"), "{findings}");
    assert!(findings.contains("- **recommended change:** persist evidence"), "{findings}");
    assert!(findings.contains("- **confidence:** high"), "{findings}");
    assert!(findings.contains("`file:src/app.rs`, `tool:read_file`, `context:plan`"), "{findings}");

    let status = format_critique_status(
        "beta",
        &report,
        Duration::from_millis(2_500),
        false,
        Some("read-only"),
    );
    assert!(status.contains("1 blocking, 0 non-blocking, 0 suggestions"), "{status}");
    assert!(status.contains("2.5s"), "{status}");
}
