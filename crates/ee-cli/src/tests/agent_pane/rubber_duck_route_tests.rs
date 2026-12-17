//! `/rubber-duck` route resolution and single `/help` advertisement.

use super::*;
use crate::app::agent_pane::RubberDuckRoute;

fn start_alpha(app: &mut App) {
    app.agents_new_session_or_setup("alpha");
    wait_until(app, "alpha thread ready", |app| {
        app.agents.threads.len() == 1 && app.agents.threads[0].state == ThreadUiState::Ready
    });
}

fn alpha_with_models(models: serde_json::Value) -> FakeAgentScript {
    alpha_with_model_option("claude-sonnet-4", models)
}

fn alpha_with_model_option(current: &'static str, models: serde_json::Value) -> FakeAgentScript {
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
                "currentValue": current,
                "options": models,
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

#[test]
fn auto_selects_a_contrasting_model_on_the_active_acp_server() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app_with_scripts(
        alpha_with_models(json!([
            { "value": "claude-sonnet-4", "name": "Sonnet" },
            { "value": "gemini-3-pro", "name": "Gemini" }
        ])),
        beta_script(),
    );
    start_alpha(&mut app);

    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::SameProvider { model_id: String::from("gemini-3-pro") }
    );
}

#[test]
fn auto_uses_provider_order_and_opaque_root_display_name() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app_with_scripts(
        alpha_with_model_option(
            "default",
            json!([
                { "value": "default", "name": "deepseek-v4.1-flash" },
                { "value": "kimi-k3", "name": "kimi-k3" },
                { "value": "claude-haiku-5-5", "name": "claude-haiku-5-5" }
            ]),
        ),
        beta_script(),
    );
    start_alpha(&mut app);

    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::SameProvider { model_id: String::from("kimi-k3") }
    );
}

#[test]
fn auto_falls_back_to_another_configured_agent_when_only_one_family_exists() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app_with_scripts(
        alpha_with_models(json!([
            { "value": "claude-sonnet-4", "name": "Sonnet" },
            { "value": "claude-opus-4", "name": "Opus" }
        ])),
        beta_script(),
    );
    start_alpha(&mut app);

    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::CrossProvider(String::from("beta"))
    );
}

#[test]
fn auto_reports_a_hint_when_no_model_or_cross_provider_fallback_exists() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);

    let RubberDuckRoute::Unavailable { reason } = app.resolve_rubber_duck_route() else {
        panic!("a single model-less agent cannot route auto");
    };
    assert!(reason.contains("add another ACP server"), "{reason}");
}

#[test]
fn explicit_agent_always_routes_cross_provider_and_rejects_the_active_agent() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);

    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Agent(String::from("beta"));
    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::CrossProvider(String::from("beta"))
    );

    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Agent(String::from("alpha"));
    let RubberDuckRoute::Unavailable { reason } = app.resolve_rubber_duck_route() else {
        panic!("the active agent cannot critique itself");
    };
    assert!(reason.contains("must differ"), "{reason}");
}

#[test]
fn explicit_model_requires_an_advertised_model_option() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Model(String::from("openai/gpt-5"));

    let RubberDuckRoute::Unavailable { reason } = app.resolve_rubber_duck_route() else {
        panic!("a server without a model config option cannot route an explicit model");
    };
    assert!(reason.contains("does not advertise a model config option"), "{reason}");
    assert!(reason.contains("agent:<id>"), "{reason}");
}

#[test]
fn explicit_model_routes_to_an_advertised_option_value() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app_with_scripts(
        alpha_with_models(json!([
            { "value": "claude-sonnet-4", "name": "Sonnet" },
            { "value": "openai/gpt-5", "name": "GPT-5" }
        ])),
        beta_script(),
    );
    start_alpha(&mut app);
    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Model(String::from("openai/gpt-5"));

    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::SameProvider { model_id: String::from("openai/gpt-5") }
    );
}

#[test]
fn disabled_rubber_duck_routes_nowhere() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.config.agents.rubber_duck.enabled = false;

    assert_eq!(app.resolve_rubber_duck_route(), RubberDuckRoute::Disabled);
}

#[test]
fn help_shows_rubber_duck_at_most_once() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.agents.threads[0].available_commands.push(ee_agent_protocol::AvailableCommand::new(
        "rubber-duck",
        "stale provider advertisement",
    ));

    type_text(&mut app, "/help");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let picker = app.picker.as_ref().expect("/help opens the command picker");
    let rows = picker.visible_items_range(0, picker.visible_count());
    let duck_rows = rows.iter().filter(|row| row.starts_with("/rubber-duck")).count();
    assert_eq!(duck_rows, 1, "exactly one /rubber-duck row expected: {rows:?}");
    assert_eq!(
        rows.iter().filter(|row| row.contains("/rubber-duck")).count(),
        1,
        "provider advertisement must not duplicate the host row: {rows:?}"
    );
}
