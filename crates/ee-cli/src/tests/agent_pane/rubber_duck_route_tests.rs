//! `/rubber-duck` route resolution and single `/help` advertisement.

use super::*;
use crate::app::agent_pane::RubberDuckRoute;

fn start_alpha(app: &mut App) {
    run_ex(app, "agents_new alpha");
    wait_until(app, "alpha thread ready", |app| {
        app.agents.threads.len() == 1 && app.agents.threads[0].state == ThreadUiState::Ready
    });
}

fn advertise_rubber_duck(app: &mut App) {
    app.agents.threads[0].available_commands.push(ee_agent_protocol::AvailableCommand::new(
        "rubber-duck",
        "provider-owned second opinion",
    ));
}

#[test]
fn auto_routes_to_the_active_provider_when_it_advertises_the_critic() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    advertise_rubber_duck(&mut app);

    assert_eq!(app.resolve_rubber_duck_route(), RubberDuckRoute::SameProvider);
}

#[test]
fn auto_falls_back_to_another_configured_agent() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);

    assert_eq!(
        app.resolve_rubber_duck_route(),
        RubberDuckRoute::CrossProvider(String::from("beta"))
    );
}

#[test]
fn auto_reports_a_hint_when_no_cross_provider_fallback_exists() {
    let (mut app, _temp, _fake) = fake_agents_app(base_script());
    open_pane_and_wait_ready(&mut app);

    let RubberDuckRoute::Unavailable { reason } = app.resolve_rubber_duck_route() else {
        panic!("a single non-critic agent cannot route auto");
    };
    assert!(reason.contains("add another provider/agent"), "{reason}");
}

#[test]
fn explicit_agent_always_routes_cross_provider_and_rejects_the_active_agent() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    advertise_rubber_duck(&mut app);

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
fn explicit_model_requires_a_same_provider_critic_route() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    app.config.agents.rubber_duck.target =
        crate::config::RubberDuckTarget::Model(String::from("openai/gpt-5"));

    let RubberDuckRoute::Unavailable { reason } = app.resolve_rubber_duck_route() else {
        panic!("an external provider without a critic advertises no same-provider route");
    };
    assert!(reason.contains("does not support same-provider critic models"), "{reason}");
    assert!(reason.contains("agent:<id>"), "{reason}");

    advertise_rubber_duck(&mut app);
    assert_eq!(app.resolve_rubber_duck_route(), RubberDuckRoute::SameProvider);
}

#[test]
fn disabled_rubber_duck_routes_nowhere() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    advertise_rubber_duck(&mut app);
    app.config.agents.rubber_duck.enabled = false;

    assert_eq!(app.resolve_rubber_duck_route(), RubberDuckRoute::Disabled);
}

#[test]
fn help_shows_rubber_duck_at_most_once() {
    let (mut app, _temp, _alpha, _beta) = two_fake_agents_app();
    start_alpha(&mut app);
    advertise_rubber_duck(&mut app);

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
