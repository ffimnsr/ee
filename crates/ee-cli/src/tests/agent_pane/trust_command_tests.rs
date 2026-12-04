//! `/trust` slash-command lifecycle regressions (Phase U0.5).
//!
//! These cover the in-TUI grant/revoke path end to end: live decision and
//! terminal authority updates, symmetric revocation of decision, persistent
//! rules, MCP grants, and session state, and the mid-session repo-switch
//! banner.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers};

use crate::app::ToolApprovalMode;
use crate::mcp_trust::McpTrustStore;
use crate::policy::{
    CommandRule, MatchMode, PathPrefix, ReadPathRule, TrustEffect, TrustRule, TrustRuleScope,
    TrustStore,
};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

use super::*;

fn pin_repo(app: &mut App, temp: &tempfile::TempDir) -> PathBuf {
    fs::create_dir_all(temp.path().join(".git")).unwrap();
    let file = temp.path().join("workspace.txt");
    fs::write(&file, "workspace\n").unwrap();
    let id = app.backend.open_buffer(Some(file)).unwrap();
    app.backend.switch_to_id(id).unwrap();
    std::fs::canonicalize(temp.path()).unwrap()
}

fn run_slash(app: &mut App, command: &str) {
    type_text(app, command);
    press(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn notices(app: &App) -> String {
    app.agents.threads[0].system_notices().join("\n")
}

fn add_rule(state: &Path, root: &Path) {
    let store = TrustStore::at(state, root).expect("rules store");
    store
        .add_rule(TrustRule::Command(CommandRule {
            id: String::from("cmd_u0_revoke"),
            effect: TrustEffect::Allow,
            scope: TrustRuleScope {
                workspace: *store.workspace(),
                agent: None,
                expires_at: Some(crate::policy::clock::fixture_now() + Duration::from_secs(3600)),
                max_uses: Some(20),
            },
            executable: String::from("git"),
            match_mode: MatchMode::ArgvExact,
            argv: vec![String::from("status")],
        }))
        .expect("persistent rule");
}

fn add_read_rule(state: &Path, root: &Path) {
    let store = TrustStore::at(state, root).expect("rules store");
    store
        .add_rule(TrustRule::ReadPath(ReadPathRule {
            id: String::from("read_u0_tester"),
            effect: TrustEffect::Allow,
            scope: TrustRuleScope {
                workspace: *store.workspace(),
                agent: None,
                expires_at: Some(crate::policy::clock::fixture_now() + Duration::from_secs(3600)),
                max_uses: Some(20),
            },
            path_prefix: PathPrefix::parse("src").expect("prefix"),
            max_bytes: 262_144,
        }))
        .expect("read rule");
}

fn add_mcp_grant(state: &Path, root: &Path) {
    let store = McpTrustStore::at(state, root).expect("mcp trust store");
    let grant = crate::policy::McpServerGrant::new(
        String::from("mcp_server_u0_revoke"),
        *store.workspace(),
        String::from("ee"),
        String::from("stdio:ee --mcp-proxy"),
        crate::policy::mcp_server_trust::granted_at_now(),
        crate::policy::pinned_server_tools(ee_mcp::ToolTransport::Stdio),
    )
    .expect("mcp grant");
    store.add_grant(grant).expect("mcp grant stored");
}

#[test]
fn trust_slash_commands_apply_live_and_revoke_clears_every_store() {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    let root = pin_repo(&mut app, &temp);
    app.agents.test_config_home = Some(temp.path().join(".ee-test-config"));
    let state = temp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());
    open_pane_and_wait_ready(&mut app);

    run_slash(&mut app, "/trust grant");
    let decision_store = WorkspaceTrustStore::at(&state, &root).expect("decision store");
    assert_eq!(decision_store.decision().expect("decision"), Some(WorkspaceTrustDecision::Trusted));
    assert!(app.workspace_trusted(), "grant applies without restart");
    assert!(notices(&app).contains("workspace trusted"), "{}", notices(&app));

    run_slash(&mut app, "/trust terminal grant");
    assert!(decision_store.terminal_execution().expect("terminal authority"));
    assert!(app.workspace_terminal_execution_granted());
    assert!(notices(&app).contains("terminal execution granted"), "{}", notices(&app));

    run_slash(&mut app, "/trust terminal grant --unrestricted");
    assert!(decision_store.terminal_execution_unrestricted().expect("unrestricted authority"));
    assert!(app.workspace_terminal_unrestricted_granted());

    run_slash(&mut app, "/trust terminal revoke");
    assert!(!decision_store.terminal_execution().expect("terminal authority"));
    assert!(!app.workspace_terminal_execution_granted());
    assert_eq!(
        decision_store.decision().expect("decision"),
        Some(WorkspaceTrustDecision::Trusted),
        "terminal revoke keeps the workspace decision"
    );

    // Seed every durable and session store the workspace revoke must clear.
    add_rule(&state, &root);
    add_mcp_grant(&state, &root);
    app.reload_workspace_trust_store().expect("reload seeded stores");
    app.agents.approval_modes.insert(String::from("s1"), ToolApprovalMode::Bypass);
    app.agents.additional_workspace_roots.insert(root.clone());
    app.agents.external_read_roots.insert(root.clone());

    run_slash(&mut app, "/trust revoke");
    assert_eq!(
        decision_store.decision().expect("decision"),
        Some(WorkspaceTrustDecision::Untrusted)
    );
    assert!(!decision_store.terminal_execution().expect("terminal authority"));
    assert!(!app.workspace_trusted(), "revoke withdraws the live decision");
    assert!(
        TrustStore::at(&state, &root).expect("rules store").load().expect("rules").rules.is_empty(),
        "workspace revoke clears persistent rules"
    );
    assert!(
        McpTrustStore::at(&state, &root).expect("mcp store").load().expect("mcp").is_empty(),
        "workspace revoke clears MCP grants"
    );
    assert!(app.agents.approval_modes.is_empty(), "session approval modes cleared");
    assert!(app.agents.additional_workspace_roots.is_empty(), "add-dir roots cleared");
    assert!(app.agents.external_read_roots.is_empty(), "external read roots cleared");
    assert!(notices(&app).contains("workspace revoked"), "{}", notices(&app));
}

#[test]
fn permissions_test_evaluates_the_real_gated_decision() {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    let root = pin_repo(&mut app, &temp);
    app.agents.test_config_home = Some(temp.path().join(".ee-test-config"));
    let state = temp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());
    add_read_rule(&state, &root);
    app.reload_workspace_trust_store().expect("reload rules");
    open_pane_and_wait_ready(&mut app);

    run_slash(&mut app, "/permissions test path path=src bytes=100");
    assert!(
        notices(&app).contains("verdict:Confirm reason:workspace_disabled"),
        "untrusted tester must gate persisted rules: {}",
        notices(&app)
    );

    run_slash(&mut app, "/trust grant");
    run_slash(&mut app, "/permissions test path path=src bytes=100");
    assert!(
        notices(&app).contains("verdict:Allow reason:persistent_allow"),
        "trusted tester must evaluate the stored rule: {}",
        notices(&app)
    );

    run_slash(&mut app, "/trust revoke");
    run_slash(&mut app, "/permissions test path path=src bytes=100");
    assert!(
        notices(&app).contains("verdict:Confirm reason:workspace_disabled"),
        "revoke must withdraw the tester grant too: {}",
        notices(&app)
    );
}

#[test]
fn repo_switch_posts_a_trust_banner_only_after_the_first_context() {
    let (mut app, temp, _fake) = fake_agents_app(base_script());
    let first_root = pin_repo(&mut app, &temp);
    app.agents.test_config_home = Some(temp.path().join(".ee-test-config"));
    app.agents.test_trust_store_base = Some(temp.path().join("state"));
    open_pane_and_wait_ready(&mut app);
    assert!(
        app.agents.startup_trust_notice.is_none(),
        "establishing the initial workspace is not a repo switch"
    );

    let other = tempfile::tempdir().unwrap();
    fs::create_dir_all(other.path().join(".git")).unwrap();
    let file = other.path().join("other.txt");
    fs::write(&file, "other\n").unwrap();
    let id = app.backend.open_buffer(Some(file)).unwrap();
    app.backend.switch_to_id(id).unwrap();
    app.pump_agents();

    let notice = app.agents.startup_trust_notice.take().expect("repo-switch banner");
    assert!(notice.contains("workspace changed: no trusted decision"), "{notice}");
    assert!(!notice.contains(&first_root.display().to_string()));
    assert_eq!(
        app.agents.trust_workspace_root.borrow().as_deref(),
        Some(std::fs::canonicalize(other.path()).unwrap().as_path())
    );

    app.pump_agents();
    assert!(app.agents.startup_trust_notice.is_none(), "banner is one-shot per switch");
}
