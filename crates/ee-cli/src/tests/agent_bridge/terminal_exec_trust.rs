//! Workspace terminal execution trust: explicit, host-local opt-in for
//! prompt-free native ACP v1 `terminal/create` requests.
//!
//! The grant is separate from MCP `--execute` and from plain workspace trust.
//! Native requests are driven through the approval seam with the workspace
//! pinned by an active buffer; the MCP boundary test uses the real proxy.

use std::fs;

use serde_json::json;

use super::*;
use crate::policy::{CommandRule, MatchMode, TrustEffect, TrustRule, TrustRuleScope, TrustStore};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

fn pin_workspace_root(app: &mut App, temp: &tempfile::TempDir) {
    fs::create_dir_all(temp.path().join(".git")).unwrap();
    let file = temp.path().join("workspace.txt");
    fs::write(&file, "workspace\n").unwrap();
    let id = app.backend.open_buffer(Some(file)).unwrap();
    app.backend.switch_to_id(id).unwrap();
}

fn trust_workspace(app: &mut App, temp: &tempfile::TempDir, execute: bool) {
    let state = temp.path().join("terminal-trust-state");
    fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());
    let store = WorkspaceTrustStore::at(&state, temp.path()).unwrap();
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    if execute {
        store.set_terminal_execution(true).unwrap();
    }
}

fn trust_workspace_yolo(app: &mut App, temp: &tempfile::TempDir) {
    let state = temp.path().join("terminal-trust-state");
    fs::create_dir_all(&state).unwrap();
    app.agents.test_trust_store_base = Some(state.clone());
    let store = WorkspaceTrustStore::at(&state, temp.path()).unwrap();
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    store.grant_terminal_execution_unrestricted().unwrap();
}

fn native_app(temp: &tempfile::TempDir) -> App {
    let (mut app, _fake) = agents_app_in(temp, base_script());
    open_pane_and_wait_ready(&mut app);
    pin_workspace_root(&mut app, temp);
    app
}

#[test]
fn subdir_working_directory_keys_terminal_rules_to_the_git_root() {
    let temp = tempfile::tempdir().unwrap();
    let subdir = temp.path().join("sub");
    fs::create_dir_all(&subdir).unwrap();
    let (mut app, _fake) = agents_app_in(&temp, base_script());
    open_pane_and_wait_ready(&mut app);
    pin_workspace_root(&mut app, &temp);

    // Simulate launching `ee` from the repository subdirectory: the process
    // cwd differs from the active buffer's git root.
    app.working_dir = subdir.clone();
    let request = ee_agent_protocol::CreateTerminalRequest::new(
        ee_agent_protocol::SessionId::new("s1"),
        "git",
    )
    .args(vec![String::from("status")]);
    let invocation = app.terminal_trust_invocation(&request).expect("invocation");
    assert_eq!(
        invocation.workspace,
        app.primary_workspace_identity(),
        "persisted command rules must key by the canonical git root"
    );
    assert_eq!(invocation.canonical_cwd, std::fs::canonicalize(&subdir).unwrap());
}

fn custom_mode_app(temp: &tempfile::TempDir) -> App {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({
            "sessionId": "s1",
            "modes": {
                "currentModeId": "review",
                "availableModes": [{ "id": "review", "name": "Review" }],
            },
        }))
        .wait_for("session/set_mode")
        .respond(json!({}));
    let (mut app, _fake) = agents_app_in(temp, script);
    open_pane_and_wait_ready(&mut app);
    pin_workspace_root(&mut app, temp);
    app
}

fn queue_terminal(
    app: &mut App,
    command: &str,
    args: &[&str],
    cwd: Option<std::path::PathBuf>,
) -> tokio::sync::oneshot::Receiver<ee_agent_host::ClientRequestResult> {
    app.queue_terminal_approval_for_test("s1", None, command, args, &[], cwd)
}

#[test]
fn auto_modes_fall_back_to_prompt_when_sandbox_backend_is_unavailable() {
    for mode in [crate::app::ToolApprovalMode::Autopilot, crate::app::ToolApprovalMode::Bypass] {
        let temp = tempfile::tempdir().unwrap();
        let mut app = native_app(&temp);
        trust_workspace(&mut app, &temp, false);
        app.config.agents.read_only_modes.clear();
        app.agents.test_sandbox_available = Some(false);
        app.agents.approval_modes.insert(String::from("s1"), mode);

        let _reply = queue_terminal(&mut app, "git", &["status"], None);
        wait_until(&mut app, "explicit fallback prompt", |app| !app.agents.approvals.is_empty());
        assert_eq!(
            app.agents.terminals.tracked_count(),
            0,
            "{mode:?} must not spawn unsandboxed when the sandbox is unavailable"
        );
    }
}

#[test]
fn on_unavailable_deny_blocks_auto_dispatch_even_with_spec_failure() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, false);
    app.config.agents.read_only_modes.clear();
    app.agents.test_sandbox_available = Some(false);
    app.config.agents.sandbox.terminal.on_unavailable = crate::config::SandboxUnavailable::Deny;
    app.agents.approval_modes.insert(String::from("s1"), crate::app::ToolApprovalMode::Bypass);

    let mut reply = queue_terminal(&mut app, "git", &["status"], None);
    let result = reply.try_recv().expect("deny must resolve without a prompt");
    assert!(result.is_err(), "deny fails closed");
    assert!(app.agents.approvals.is_empty());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
}

#[test]
fn session_allow_falls_back_to_prompt_when_sandbox_is_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, false);
    app.config.agents.read_only_modes.clear();
    app.agents.test_sandbox_available = Some(false);

    let _first_reply = queue_terminal(&mut app, "git", &["status"], None);
    wait_until(&mut app, "explicit terminal prompt", |app| !app.agents.approvals.is_empty());
    app.confirm_bridge_approval_for_test(crate::app::ApprovalChoice::AllowSession);
    let tracked_before = app.agents.terminals.tracked_count();

    let _second_reply = queue_terminal(&mut app, "git", &["status"], None);
    wait_until(&mut app, "session allow must fall back to a fresh prompt", |app| {
        !app.agents.approvals.is_empty()
    });
    assert_eq!(
        app.agents.terminals.tracked_count(),
        tracked_before,
        "session allow must not auto-spawn unsandboxed"
    );
}

#[test]
fn persistent_allow_also_falls_back_when_sandbox_is_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, false);
    app.config.agents.read_only_modes.clear();
    app.agents.test_sandbox_available = Some(false);
    let state = temp.path().join("terminal-trust-state");
    let store = TrustStore::at(&state, temp.path()).unwrap();
    store
        .add_rule(TrustRule::Command(CommandRule {
            id: String::from("persistent_terminal_fallback"),
            effect: TrustEffect::Allow,
            scope: TrustRuleScope {
                workspace: *store.workspace(),
                agent: None,
                expires_at: None,
                max_uses: None,
            },
            executable: String::from("git"),
            match_mode: MatchMode::ArgvExact,
            argv: vec![String::from("status")],
        }))
        .unwrap();
    app.reload_workspace_trust_store().unwrap();

    let _reply = queue_terminal(&mut app, "git", &["status"], None);
    wait_until(&mut app, "persistent allow fallback prompt", |app| {
        !app.agents.approvals.is_empty()
    });
    assert_eq!(app.agents.terminals.tracked_count(), 0);
}

#[test]
fn unclassified_custom_mode_keeps_terminal_grant_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = custom_mode_app(&temp);
    trust_workspace(&mut app, &temp, true);

    let _reply = queue_terminal(&mut app, "touch", &["custom-mode"], None);
    wait_until(&mut app, "custom mode terminal prompt", |app| !app.agents.approvals.is_empty());
    assert_eq!(
        app.agents.terminals.tracked_count(),
        0,
        "an unclassified advertised mode never auto-runs terminal commands"
    );
}

#[test]
fn granted_workspace_auto_spawns_simple_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "touch", &["marker"], None);
    wait_until(&mut app, "trusted terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && temp.path().join("marker").exists()
    });
    assert!(app.agents.approvals.is_empty(), "grant skips the approval prompt");
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn granted_workspace_accepts_primary_workspace_subdirectory() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("src");
    fs::create_dir_all(&child).unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "touch", &["sub-marker"], Some(child.clone()));
    wait_until(&mut app, "subdirectory terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && child.join("sub-marker").exists()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn granted_workspace_accepts_cd_prefixed_simple_command() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("src");
    fs::create_dir_all(&child).unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let command = format!("cd {} && touch cd-marker", child.display());
    let request = ee_agent_protocol::CreateTerminalRequest::new(
        ee_agent_protocol::SessionId::new("s1"),
        command.as_str(),
    );
    assert!(
        app.terminal_trust_invocation(&request).is_some(),
        "cd prefix must normalize; primary={:?} command={command:?}",
        app.primary_workspace_root()
    );
    let mut reply = queue_terminal(&mut app, &command, &[], None);
    wait_until(&mut app, "cd-prefixed terminal spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && child.join("cd-marker").exists()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn simple_grant_keeps_shell_redirect_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "echo hi > redirect-marker", &[], None);
    wait_until(&mut app, "redirect prompts without yolo", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("redirect-marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn yolo_grant_auto_spawns_shell_syntax() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("src");
    fs::create_dir_all(&child).unwrap();
    let mut app = native_app(&temp);
    trust_workspace_yolo(&mut app, &temp);
    app.config.agents.read_only_modes.clear();

    let command = format!("cd {} && printf yolo | tee yolo-marker > yolo-copy", child.display());
    let mut reply = queue_terminal(&mut app, &command, &[], None);
    wait_until(&mut app, "yolo shell command spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && child.join("yolo-marker").exists()
            && child.join("yolo-copy").exists()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn yolo_grant_still_prompts_in_read_only_mode() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace_yolo(&mut app, &temp);

    let mut reply = queue_terminal(&mut app, "echo hi > read-only-marker", &[], None);
    wait_until(&mut app, "yolo respects read-only mode", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("read-only-marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn cd_prefix_outside_the_workspace_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let command = format!("cd {} && touch outside-cd-marker", outside.path().display());
    let mut reply = queue_terminal(&mut app, &command, &[], None);
    wait_until(&mut app, "escape cd prefix prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!outside.path().join("outside-cd-marker").exists());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    app.agents.approvals.clear();
}

#[test]
fn classifier_meta_auto_approves_only_for_builtin_orchestrator_agents() {
    use ee_agent_protocol::approval_meta::mark_classifier_auto_approved;

    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();
    app.config.agents.servers.insert(
        String::from("builtin"),
        crate::config::AgentServerSettings {
            label: None,
            command: String::from("/opt/ee/ee-agent-opencode"),
            args: Vec::new(),
            env: [(
                String::from("EE_APPROVAL_CLASSIFIER"),
                crate::config::ConfigSecretValue {
                    layer: crate::config::ConfigLayerKind::UserXdg,
                    raw: String::from("auto"),
                },
            )]
            .into_iter()
            .collect(),
            cwd: None,
            protocol: crate::config::AgentProtocol::V1,
            mcp_servers: None,
            runtime: Default::default(),
        },
    );

    // Shell syntax keeps classifier opt-in distinct from workspace trust.
    let mut request = ee_agent_protocol::CreateTerminalRequest::new(
        ee_agent_protocol::SessionId::new("s1"),
        "echo classifier > classifier-marker",
    );
    request.meta = Some(mark_classifier_auto_approved(None));
    let mut reply = app.queue_terminal_request_for_test(Some("builtin"), request);
    wait_until(&mut app, "classifier auto-approval spawns", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && temp.path().join("classifier-marker").exists()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());

    // A generic ACP agent cannot self-approve through `_meta`.
    let mut request = ee_agent_protocol::CreateTerminalRequest::new(
        ee_agent_protocol::SessionId::new("s1"),
        "echo hi > ignored-marker",
    );
    request.meta = Some(mark_classifier_auto_approved(None));
    let mut reply = app.queue_terminal_request_for_test(Some("fake"), request);
    wait_until(&mut app, "non-builtin meta prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("ignored-marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn plain_workspace_trust_does_not_grant_terminal_execution() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, false);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "touch", &["marker"], None);
    wait_until(&mut app, "approval without execution grant", |app| {
        !app.agents.approvals.is_empty()
    });
    assert!(reply.try_recv().is_err(), "prompt stays unresolved");
    assert!(!temp.path().join("marker").exists());
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    app.agents.approvals.clear();
}

#[test]
fn undecided_workspace_does_not_grant_terminal_execution() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    app.agents.test_trust_store_base = Some(temp.path().join("undecided-state"));

    let mut reply = queue_terminal(&mut app, "touch", &["marker"], None);
    wait_until(&mut app, "approval on undecided workspace", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn shell_wrappers_stay_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "sh", &["-c", "touch marker"], None);
    wait_until(&mut app, "shell wrapper prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn external_operand_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let marker = outside.path().join("outside-operand-marker");
    let mut reply = queue_terminal(&mut app, "touch", &[marker.to_str().unwrap()], None);
    wait_until(&mut app, "external operand prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!marker.exists());
    app.agents.approvals.clear();
}

#[test]
fn traversal_operand_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "touch", &[".."], None);
    wait_until(&mut app, "traversal operand prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    app.agents.approvals.clear();
}

#[test]
fn absolute_executable_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let tool = outside.path().join("outside-tool");
    fs::write(&tool, b"#!/bin/sh\n").unwrap();
    let mut reply = queue_terminal(&mut app, tool.to_str().unwrap(), &[], None);
    wait_until(&mut app, "absolute executable prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    app.agents.approvals.clear();
}

#[test]
fn option_embedded_path_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "touch", &["--out=/tmp/ee-outside-marker"], None);
    wait_until(&mut app, "option path prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    app.agents.approvals.clear();
}

#[test]
fn shell_wrapper_operand_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = queue_terminal(&mut app, "env", &["bash", "-c", "touch marker"], None);
    wait_until(&mut app, "wrapper operand prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn in_workspace_absolute_operand_auto_spawns() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let marker = std::fs::canonicalize(temp.path()).unwrap().join("absolute-marker");
    let mut reply = queue_terminal(&mut app, "touch", &[marker.to_str().unwrap()], None);
    wait_until(&mut app, "in-workspace absolute operand spawned", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && marker.exists()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn external_cwd_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply =
        queue_terminal(&mut app, "touch", &["outside-marker"], Some(outside.path().to_path_buf()));
    wait_until(&mut app, "external cwd prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!outside.path().join("outside-marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn execution_affecting_env_overrides_stay_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();

    let mut reply = app.queue_terminal_approval_for_test(
        "s1",
        None,
        "touch",
        &["marker"],
        &[("PATH", "/tmp")],
        None,
    );
    wait_until(&mut app, "env override prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn read_only_agent_mode_stays_on_the_approval_path() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    let mode = app
        .agents
        .threads
        .first()
        .and_then(|thread| thread.host.snapshot().current_mode)
        .map(|mode| mode.0.to_string())
        .expect("fake agent advertises a current mode");
    app.config.agents.read_only_modes.insert(mode);

    let mut reply = queue_terminal(&mut app, "touch", &["marker"], None);
    wait_until(&mut app, "read-only mode prompts", |app| !app.agents.approvals.is_empty());
    assert!(reply.try_recv().is_err());
    assert!(!temp.path().join("marker").exists());
    app.agents.approvals.clear();
}

#[test]
fn persistent_deny_wins_over_the_execution_grant() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, true);
    app.config.agents.read_only_modes.clear();
    let state = temp.path().join("terminal-trust-state");
    let store = TrustStore::at(&state, temp.path()).unwrap();
    store
        .add_rule(TrustRule::Command(CommandRule {
            id: String::from("deny_touch_marker"),
            effect: TrustEffect::Deny,
            scope: TrustRuleScope {
                workspace: *store.workspace(),
                agent: None,
                expires_at: None,
                max_uses: None,
            },
            executable: String::from("touch"),
            match_mode: MatchMode::ArgvExact,
            argv: vec![String::from("marker")],
        }))
        .unwrap();
    app.reload_workspace_trust_store().unwrap();

    let mut reply = queue_terminal(&mut app, "touch", &["marker"], None);
    let result = reply.try_recv().expect("deny resolved immediately");
    assert!(result.is_err(), "deny wins over the execution grant");
    assert!(app.agents.approvals.is_empty());
    assert!(!temp.path().join("marker").exists());
}

#[test]
fn simple_shell_text_still_matches_safe_read() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = native_app(&temp);
    trust_workspace(&mut app, &temp, false);

    let mut reply = queue_terminal(&mut app, "git status", &[], None);
    wait_until(&mut app, "safe-read shell text spawned", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    assert!(reply.try_recv().expect("auto reply").is_ok());
}

#[test]
fn workspace_execution_grant_covers_builtin_mcp_terminal() {
    use crate::tests::agent_mcp::{
        connect_proxy, mcp_app, open_pane_and_wait_ready as open_mcp_pane, proxy_recv, proxy_send,
        wait_until as wait_mcp,
    };

    let (mut app, temp, _fake) = mcp_app(crate::tests::agent_mcp::base_agent_script(), false, true);
    open_mcp_pane(&mut app);
    pin_workspace_root(&mut app, &temp);
    trust_workspace_yolo(&mut app, &temp);
    app.config.agents.read_only_modes.clear();

    // One workspace terminal grant covers native ACP v1, the built-in
    // `ee_terminal_create`/`ee_terminal_open` tools, and ACP v2 command subjects.
    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "terminal_create", "command": "touch", "args": ["mcp-marker"] }),
    );
    wait_mcp(&mut app, "MCP terminal auto-runs under the workspace grant", |app| {
        app.agents.terminals.tracked_count() == 1
            && app.agents.approvals.is_empty()
            && temp.path().join("mcp-marker").exists()
    });
    let _ = proxy_recv(&mut stream);
}

#[test]
fn workspace_execution_grant_covers_builtin_mcp_pty_open() {
    use crate::tests::agent_mcp::{
        base_agent_script, connect_proxy, mcp_app, open_pane_and_wait_ready as open_mcp_pane,
        proxy_recv, proxy_send, wait_until as wait_mcp,
    };

    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_mcp_pane(&mut app);
    pin_workspace_root(&mut app, &temp);
    trust_workspace(&mut app, &temp, true);
    app.reload_workspace_trust_store().expect("reload terminal grant");
    app.config.agents.read_only_modes.clear();
    app.agents.test_sandbox_available = Some(true);
    let mut stream = connect_proxy(&app);

    proxy_send(&mut stream, 1, json!({ "method": "terminal_open", "command": "true", "args": [] }));
    wait_mcp(&mut app, "workspace grant covers simple PTY command", |app| {
        app.agents.terminals.tracked_count() == 1 && app.agents.approvals.is_empty()
    });
    let simple = proxy_recv(&mut stream);
    assert!(simple["result"].get("error").is_none(), "simple PTY open: {simple}");

    proxy_send(&mut stream, 2, json!({ "method": "terminal_open" }));
    wait_mcp(&mut app, "workspace grant covers default PTY shell", |app| {
        app.agents.terminals.tracked_count() == 2 && app.agents.approvals.is_empty()
    });
    let default_shell = proxy_recv(&mut stream);
    assert!(
        default_shell["result"].get("error").is_none(),
        "default-shell PTY open: {default_shell}"
    );
    app.shutdown_agents();
}

#[test]
fn proxy_terminal_rejects_invalid_env_before_any_approval() {
    use crate::tests::agent_mcp::{
        connect_proxy, mcp_app, open_pane_and_wait_ready as open_mcp_pane, proxy_recv, proxy_send,
    };

    let (mut app, temp, _fake) = mcp_app(crate::tests::agent_mcp::base_agent_script(), false, true);
    open_mcp_pane(&mut app);
    pin_workspace_root(&mut app, &temp);
    trust_workspace(&mut app, &temp, false);

    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        json!({
            "method": "terminal_create",
            "command": "touch",
            "args": ["env-marker"],
            "env": [["BAD;trap", "1"]],
        }),
    );
    // The proxy dispatches through the app's bridge message queue; wait for the
    // observable rejection before the bounded reply read.
    wait_until(&mut app, "invalid env rejected", |app| {
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|status| status.contains("not a valid shell identifier"))
    });
    let reply = proxy_recv(&mut stream);
    let reply = reply.get("result").expect("proxy reply");
    let error = reply
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(error.contains("not a valid shell identifier"), "{reply}");
    assert!(app.agents.approvals.is_empty(), "invalid env must never prompt");
    assert_eq!(app.agents.terminals.tracked_count(), 0);
    assert!(!temp.path().join("env-marker").exists());
}
