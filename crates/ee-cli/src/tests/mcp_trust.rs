//! MCP trust tests (ISSUES.md "Unified Host-Local Workspace Trust
//! Policy"): exact generic MCP invocation trust.
//!
//! Covers the exact-invocation matcher, canonical argument handling, the
//! ee-pinned manifest classification boundary, and the stdio proxy and
//! ACP-native approval integration.  End-to-end tests run under the `agents`
//! feature and drive `ee_apply_code_action` invocations through both routes.

#[cfg(feature = "agents")]
use std::fs;
#[cfg(feature = "agents")]
use std::path::Path;
#[cfg(feature = "agents")]
use std::time::Duration;
use std::time::SystemTime;

use crate::policy::rules::TrustRule;
use crate::policy::session::SessionPolicy;
#[cfg(feature = "agents")]
use crate::policy::store::TrustStore;
use crate::policy::{
    McpInvocation, McpServerGrant, McpServerTrust, OperationIdentity, TrustCategory,
    TrustOperation, TrustOutcome, TrustRuleScope, UsageSnapshot, WorkspaceIdentity,
    pinned_server_tools,
};

// ── Helpers ──────────────────────────────────────────────────────────────────

fn identity(bytes: &[u8]) -> WorkspaceIdentity {
    WorkspaceIdentity::from_canonical_root_bytes(bytes)
}

fn at(text: &str) -> SystemTime {
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("valid RFC3339")
        .with_timezone(&chrono::Utc)
        .into()
}

fn mcp_op(
    workspace: WorkspaceIdentity,
    agent: Option<&str>,
    transport_identity: &str,
    tool: &str,
    arguments_json: &str,
) -> TrustOperation {
    mcp_op_with_schema(workspace, agent, transport_identity, tool, 1, arguments_json)
}

fn mcp_op_with_schema(
    workspace: WorkspaceIdentity,
    agent: Option<&str>,
    transport_identity: &str,
    tool: &str,
    tool_schema_version: u64,
    arguments_json: &str,
) -> TrustOperation {
    TrustOperation {
        workspace,
        agent: agent.map(String::from),
        transport: crate::policy::TransportKind::McpStdio,
        category: TrustCategory::WriteModify,
        identity: OperationIdentity::Mcp {
            server: "ee".to_string(),
            transport_identity: transport_identity.to_string(),
            tool: tool.to_string(),
            tool_schema_version,
            arguments_json: arguments_json.to_string(),
        },
    }
}

fn mcp_rule(
    id: &str,
    workspace: WorkspaceIdentity,
    transport_identity: &str,
    tool: &str,
    arguments_json: &str,
) -> TrustRule {
    TrustRule::Mcp(crate::policy::McpRule {
        id: id.to_string(),
        effect: crate::policy::TrustEffect::Allow,
        scope: TrustRuleScope {
            workspace,
            agent: None,
            expires_at: Some(at("2026-08-08T12:00:00Z")),
            max_uses: Some(20),
        },
        server: "ee".to_string(),
        transport_identity: transport_identity.to_string(),
        tool: tool.to_string(),
        tool_schema_version: 1,
        arguments_json: arguments_json.to_string(),
    })
}

fn decide(op: &TrustOperation, rules: &[TrustRule]) -> crate::policy::TrustDecision {
    decide_with(op, rules, None)
}

fn decide_with(
    op: &TrustOperation,
    rules: &[TrustRule],
    mcp_server_trust: Option<&McpServerTrust>,
) -> crate::policy::TrustDecision {
    crate::policy::evaluate(&crate::policy::PolicyInput {
        session_id: "s1",
        fingerprint: "fp",
        operation: op,
        session: &SessionPolicy::default(),
        rules,
        now: at("2026-08-07T12:00:00Z"),
        usage: &UsageSnapshot::default(),
        workspace_enabled: true,
        safe_read_enabled: false,
        trusted_write_enabled: false,
        workspace_execute_enabled: false,
        workspace_execute_unrestricted: false,
        mcp_server_trust,
        built_in_deny: None,
        tool_default: None,
        category_default: None,
        global_default: None,
    })
}

fn server_trust(workspace: WorkspaceIdentity, transport_identity: &str) -> McpServerTrust {
    McpServerTrust::new(vec![
        McpServerGrant::new(
            "mcp_server_test".to_string(),
            workspace,
            "ee".to_string(),
            transport_identity.to_string(),
            "2026-08-07T00:00:00Z".to_string(),
            pinned_server_tools(ee_mcp::ToolTransport::Stdio),
        )
        .expect("server grant"),
    ])
}

// ── Exact-invocation matcher ─────────────────────────────────────────────────

#[test]
fn mcp_server_grant_allows_pinned_tools_and_persistent_deny_wins() {
    let ws = identity(b"/work/root");
    let args = r#"{"action_id":"act_1","path":"/work/root/src/main.rs"}"#;
    let operation = mcp_op_with_schema(
        ws,
        None,
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
        args,
    );
    let trust = server_trust(ws, "stdio:ee --mcp-proxy");

    let allowed = decide_with(&operation, &[], Some(&trust));
    assert_eq!(allowed.outcome, TrustOutcome::Allow);
    assert_eq!(allowed.reason, crate::policy::DecisionReason::McpServerAllow);
    assert_eq!(allowed.rule_id.as_deref(), Some("mcp_server_test"));

    // Untrusted callers inject no server trust, so the operation prompts.
    assert_eq!(decide(&operation, &[]).outcome, TrustOutcome::Confirm);

    // A different transport never inherits the grant.
    let other_transport = mcp_op_with_schema(
        ws,
        None,
        "acp:ee",
        "ee_apply_code_action",
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
        args,
    );
    assert_eq!(decide_with(&other_transport, &[], Some(&trust)).outcome, TrustOutcome::Confirm);

    // Content-bearing writes are part of the workspace-write ceiling.
    let unpacked = mcp_op_with_schema(
        ws,
        None,
        "stdio:ee --mcp-proxy",
        "ee_write_text_file",
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
        r#"{"path":"/work/root/src/main.rs","content":"x"}"#,
    );
    assert_eq!(
        decide_with(&unpacked, &[], Some(&trust)).reason,
        crate::policy::DecisionReason::McpServerAllow
    );

    // Execute tools stay outside the server grant.
    let terminal = mcp_op_with_schema(
        ws,
        None,
        "stdio:ee --mcp-proxy",
        "ee_terminal_create",
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
        r#"{"command":"git","args":["status"]}"#,
    );
    assert_eq!(decide_with(&terminal, &[], Some(&trust)).outcome, TrustOutcome::Confirm);

    // Persistent deny outranks the server grant.
    let deny = TrustRule::McpDeny(crate::policy::McpDenyRule {
        id: "deny_apply".to_string(),
        effect: crate::policy::TrustEffect::Deny,
        scope: TrustRuleScope { workspace: ws, agent: None, expires_at: None, max_uses: None },
        server: "ee".to_string(),
        transport_identity: "stdio:ee --mcp-proxy".to_string(),
        tool: "ee_apply_code_action".to_string(),
        tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
        category: None,
    });
    assert_eq!(
        decide_with(&operation, std::slice::from_ref(&deny), Some(&trust)).outcome,
        TrustOutcome::Deny
    );
}

#[test]
fn mcp_rule_matches_every_identity_field_exactly() {
    let ws = identity(b"/work/root");
    let args = r#"{"action_id":"act_1","path":"/work/root/src/main.rs"}"#;
    let rule = mcp_rule("mcp_1", ws, "stdio:ee --mcp-proxy", "ee_apply_code_action", args);

    let base = mcp_op(ws, None, "stdio:ee --mcp-proxy", "ee_apply_code_action", args);
    assert_eq!(decide(&base, std::slice::from_ref(&rule)).outcome, TrustOutcome::Allow);

    // Changed nested value.
    let changed_value = mcp_op(
        ws,
        None,
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        r#"{"action_id":"act_2","path":"/work/root/src/main.rs"}"#,
    );
    assert_eq!(
        decide(&changed_value, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "changed argument value"
    );

    // Changed array order (arrays keep order in the canonical identity).
    let array_rule =
        mcp_rule("mcp_2", ws, "stdio:ee --mcp-proxy", "ee_apply_code_action", r#"{"items":[1,2]}"#);
    let array_a =
        mcp_op(ws, None, "stdio:ee --mcp-proxy", "ee_apply_code_action", r#"{"items":[1,2]}"#);
    let array_b =
        mcp_op(ws, None, "stdio:ee --mcp-proxy", "ee_apply_code_action", r#"{"items":[2,1]}"#);
    assert_eq!(decide(&array_a, std::slice::from_ref(&array_rule)).outcome, TrustOutcome::Allow);
    assert_eq!(
        decide(&array_b, std::slice::from_ref(&array_rule)).outcome,
        TrustOutcome::Confirm,
        "changed array order"
    );

    // Changed transport identity.
    let other_transport = mcp_op(ws, None, "acp:ee", "ee_apply_code_action", args);
    assert_eq!(
        decide(&other_transport, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "cross-transport"
    );

    // Changed server, tool, or schema version.
    let other_server = TrustOperation {
        identity: OperationIdentity::Mcp {
            server: "other".to_string(),
            transport_identity: "stdio:ee --mcp-proxy".to_string(),
            tool: "ee_apply_code_action".to_string(),
            tool_schema_version: 1,
            arguments_json: args.to_string(),
        },
        ..base.clone()
    };
    assert_eq!(
        decide(&other_server, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "changed server"
    );
    let other_tool = mcp_op(
        ws,
        None,
        "stdio:ee --mcp-proxy",
        "ee_format_file",
        r#"{"path":"/work/root/src/main.rs"}"#,
    );
    assert_eq!(
        decide(&other_tool, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "changed tool"
    );
    let other_schema = TrustOperation {
        identity: OperationIdentity::Mcp {
            server: "ee".to_string(),
            transport_identity: "stdio:ee --mcp-proxy".to_string(),
            tool: "ee_apply_code_action".to_string(),
            tool_schema_version: 2,
            arguments_json: args.to_string(),
        },
        ..base.clone()
    };
    assert_eq!(
        decide(&other_schema, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "changed schema version"
    );

    // Changed workspace or agent scope.
    let other_workspace = mcp_op(
        identity(b"/work/other"),
        None,
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        args,
    );
    assert_eq!(
        decide(&other_workspace, std::slice::from_ref(&rule)).outcome,
        TrustOutcome::Confirm,
        "cross-workspace"
    );
    let scoped = mcp_rule("mcp_3", ws, "stdio:ee --mcp-proxy", "ee_apply_code_action", args);
    let scoped = match scoped {
        TrustRule::Mcp(mut inner) => {
            inner.scope.agent = Some("openrouter".to_string());
            TrustRule::Mcp(inner)
        }
        _ => unreachable!(),
    };
    assert_eq!(
        decide(&base, std::slice::from_ref(&scoped)).outcome,
        TrustOutcome::Confirm,
        "agent-scoped rule never matches an unscoped operation"
    );
}

#[test]
fn mcp_invocation_normalizes_to_the_shared_operation() {
    let invocation = McpInvocation {
        workspace: identity(b"/work/root"),
        agent: Some("openrouter".to_string()),
        transport: crate::policy::TransportKind::McpStdio,
        transport_identity: "stdio:ee --mcp-proxy".to_string(),
        server: "ee".to_string(),
        tool: "ee_apply_code_action".to_string(),
        tool_schema_version: 1,
        category: TrustCategory::WriteModify,
        arguments_json: r#"{"action_id":"act_1","path":"/work/root/a.rs"}"#.to_string(),
    };
    let operation = invocation.to_operation();
    assert_eq!(operation.workspace, identity(b"/work/root"));
    assert_eq!(operation.agent.as_deref(), Some("openrouter"));
    assert_eq!(operation.category, TrustCategory::WriteModify);
    let OperationIdentity::Mcp {
        server,
        transport_identity,
        tool,
        tool_schema_version,
        arguments_json,
    } = operation.identity
    else {
        panic!("expected Mcp identity");
    };
    assert_eq!(server, "ee");
    assert_eq!(transport_identity, "stdio:ee --mcp-proxy");
    assert_eq!(tool, "ee_apply_code_action");
    assert_eq!(tool_schema_version, 1);
    assert_eq!(arguments_json, r#"{"action_id":"act_1","path":"/work/root/a.rs"}"#);
}

#[test]
fn canonical_arguments_sort_keys_and_keep_array_order() {
    let canonical = crate::policy::rules::canonicalize_arguments_json(
        r#"{ "b": [2, 1], "a": { "z": 1, "y": 2 } }"#,
    )
    .expect("canonical form");
    assert_eq!(canonical, r#"{"a":{"y":2,"z":1},"b":[2,1]}"#);
}

// ── End-to-end: stdio proxy and ACP-native routes (agents feature) ───────────

#[cfg(feature = "agents")]
mod e2e {
    use super::*;
    use crate::app::App;
    use crate::app::ApprovalChoice;
    use crate::app::agents_mcp::CachedProxyCodeAction;
    use crate::mcp_trust::McpTrustStore;
    use crate::policy::TrustRule;
    use crate::tests::agent_mcp::{
        acp_connect_script, base_agent_script, connect_proxy, fake_response, mcp_app, mcp_app_in,
        open_pane_and_wait_ready, press, proxy_recv, proxy_send, wait_until,
    };
    use crate::tests::helpers::{CurrentDirGuard, run_ex};
    use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};
    use crossterm::event::{KeyCode, KeyModifiers};
    use serde_json::{Value, json};

    /// Seeds one exact MCP rule into the host-local store for the app
    /// workspace and returns its stable id.
    fn seed_mcp_rule(
        app: &App,
        state_dir: &Path,
        workspace: &Path,
        transport_identity: &str,
        tool: &str,
        arguments_json: &str,
        max_uses: u64,
    ) -> String {
        let store = TrustStore::at(state_dir, workspace).unwrap();
        let ws = *store.workspace();
        let transport_id = transport_identity
            .chars()
            .map(|character| if character.is_ascii_alphanumeric() { character } else { '_' })
            .collect::<String>();
        let id = format!("mcp_seed_{tool}_{transport_id}");
        let rule = TrustRule::Mcp(crate::policy::McpRule {
            id: id.clone(),
            effect: crate::policy::TrustEffect::Allow,
            scope: TrustRuleScope {
                workspace: ws,
                agent: None,
                expires_at: Some(crate::policy::clock::fixture_now() + Duration::from_secs(3600)),
                max_uses: Some(max_uses),
            },
            server: "ee".to_string(),
            transport_identity: transport_identity.to_string(),
            tool: tool.to_string(),
            tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
            arguments_json: arguments_json.to_string(),
        });
        store.add_rule(rule).expect("seed rule");
        app.reload_workspace_trust_store().expect("reload seeded MCP rule");
        id
    }

    /// Seeds a cached code action so `ee_apply_code_action` can be prepared
    /// without an LSP round trip.
    fn seed_code_action(app: &mut App, action_id: &str, path: &str, new_text: &str, line: u32) {
        app.agents.mcp.proxy_code_actions.insert(
            action_id.to_string(),
            CachedProxyCodeAction {
                path: path.to_string(),
                has_command: false,
                edits: vec![ee_mcp::PlannedTextEdit {
                    range: ee_mcp::TextRange {
                        start_line: line,
                        start_character: 1,
                        end_line: line,
                        end_character: 20,
                    },
                    new_text: new_text.to_string(),
                }],
            },
        );
    }

    fn action_frame(path: &str, action_id: &str) -> Value {
        json!({
            "method": "apply_code_action",
            "path": path,
            "action_id": action_id,
        })
    }

    fn open_pane_and_select(app: &mut App, index: usize) {
        run_ex(app, "agents");
        for _ in 0..index {
            press(app, KeyCode::Right, KeyModifiers::NONE);
        }
        press(app, KeyCode::Enter, KeyModifiers::NONE);
        if app
            .agents
            .approvals
            .front()
            .is_some_and(|prompt| prompt.allow_confirmation_preview().is_some())
        {
            press(app, KeyCode::Enter, KeyModifiers::NONE);
        }
    }

    fn ledger_workspace(state_dir: &Path, workspace: &Path) -> WorkspaceIdentity {
        *TrustStore::at(state_dir, workspace).unwrap().workspace()
    }

    #[test]
    fn stdio_grant_persists_exact_invocation_and_auto_allows_identical_call() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        // Always-allow eligibility and persistence resolve the workspace from
        // the process cwd; pin it and record a trusted host-local decision.
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _cwd_restore = CurrentDirGuard::capture();
        std::env::set_current_dir(temp.path()).unwrap();
        let target = temp.path().join("code-action.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "approval queued", |app| !app.agents.approvals.is_empty());
        {
            let prompt = app.agents.approvals.front().unwrap();
            assert_eq!(prompt.title, "ee_apply_code_action");
            assert!(prompt.detail.contains("server: ee"), "detail: {}", prompt.detail);
            assert!(
                prompt.detail.contains("tool: ee_apply_code_action"),
                "detail: {}",
                prompt.detail
            );
            assert!(prompt.detail.contains("class: write"), "detail: {}", prompt.detail);
            assert!(prompt.detail.contains("args:"), "detail: {}", prompt.detail);
            assert_eq!(
                prompt.options.len(),
                7,
                "base choices, exact always-allow, server trust, and workspace deny offered"
            );
            assert_eq!(prompt.options[4].1, ApprovalChoice::AllowAlways);
            assert_eq!(prompt.options[5].1, ApprovalChoice::AllowServer);
        }
        open_pane_and_select(&mut app, 4); // Allow always (preview then confirm)

        wait_until(&mut app, "rule persisted and write applied", |_app| {
            fs::read_to_string(&target).map(|t| t.contains("alpha-edited")).unwrap_or(false)
        });
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["value"].is_object(), "structured success: {reply}");

        let store = TrustStore::at(&state_dir, temp.path()).unwrap();
        let document = store.load().unwrap();
        assert_eq!(document.rules.len(), 1);
        let TrustRule::Mcp(rule) = &document.rules[0] else {
            panic!("expected mcp rule");
        };
        assert!(rule.id.starts_with("mcp_"));
        assert_eq!(rule.server, "ee");
        assert_eq!(rule.transport_identity, "stdio:ee --mcp-proxy");
        assert_eq!(rule.tool, "ee_apply_code_action");
        assert_eq!(rule.tool_schema_version, ee_mcp::EE_TOOL_SCHEMA_VERSION);
        assert_eq!(
            rule.arguments_json,
            format!(r#"{{"action_id":"act_1","path":"{target_text}"}}"#)
        );
        // Always-allow rules are workspace-wide and carry no expiry or budget.
        assert_eq!(rule.scope.agent, None);
        assert_eq!(rule.scope.expires_at, None);
        assert_eq!(rule.scope.max_uses, None);

        // Identical invocation (same path + action id) auto-allows; the
        // cached action is re-seeded so the planned edit still applies.
        seed_code_action(&mut app, "act_1", &target_text, "beta-edited", 2);
        proxy_send(&mut stream, 2, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "second write applied without prompt", |_app| {
            fs::read_to_string(&target).map(|t| t.contains("beta-edited")).unwrap_or(false)
        });
        assert!(app.agents.approvals.is_empty(), "no approval for the identical invocation");
        let _ = proxy_recv(&mut stream);

        // A different argument set never matches the exact rule.
        seed_code_action(&mut app, "act_2", &target_text, "gamma-edited", 1);
        proxy_send(&mut stream, 3, action_frame(&target_text, "act_2"));
        wait_until(&mut app, "changed arguments prompt again", |app| {
            !app.agents.approvals.is_empty()
        });
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE); // Deny
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["error"].is_object(), "denied: {reply}");
    }

    #[test]
    fn server_trust_persists_pinned_tools_and_covers_varied_arguments() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _cwd_restore = CurrentDirGuard::capture();
        std::env::set_current_dir(temp.path()).unwrap();
        let target = temp.path().join("server-trust.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "approval queued", |app| !app.agents.approvals.is_empty());
        {
            let prompt = app.agents.approvals.front().unwrap();
            assert_eq!(prompt.options[5].1, ApprovalChoice::AllowServer);
        }
        // Select server trust (preview then confirm).
        open_pane_and_select(&mut app, 5);
        wait_until(&mut app, "server trust write applied", |_app| {
            fs::read_to_string(&target).map(|text| text.contains("alpha-edited")).unwrap_or(false)
        });
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["value"].is_object(), "structured success: {reply}");

        let trust = McpTrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap();
        assert_eq!(trust.grants().len(), 1);
        let grant = &trust.grants()[0];
        assert_eq!(grant.server, "ee");
        assert_eq!(grant.transport_identity, "stdio:ee --mcp-proxy");
        assert!(grant.tools.iter().any(|tool| {
            tool.tool == "ee_apply_code_action"
                && tool.tool_schema_version == ee_mcp::EE_TOOL_SCHEMA_VERSION
        }));
        assert!(grant.tools.len() > 3, "pinned reads must be included too");

        // From here the session runs write-mode: a pinned server grant covers
        // writes only outside the read-only modes (default ask/plan).
        app.config.agents.read_only_modes.clear();
        // A different action id and argument set still matches the server grant.
        seed_code_action(&mut app, "act_2", &target_text, "beta-edited", 2);
        proxy_send(&mut stream, 2, action_frame(&target_text, "act_2"));
        wait_until(&mut app, "second server-trusted write applied", |_app| {
            fs::read_to_string(&target).map(|text| text.contains("beta-edited")).unwrap_or(false)
        });
        assert!(app.agents.approvals.is_empty(), "server grant covers varied arguments");
        let _ = proxy_recv(&mut stream);

        // Workspace untrust makes the stored grant inert again. Use a fresh
        // file so the prepared write is guaranteed to change content.
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Untrusted)
            .unwrap();
        let target3 = temp.path().join("server-trust-3.txt");
        fs::write(&target3, "one\ntwo\n").unwrap();
        let target3_text = target3.display().to_string();
        seed_code_action(&mut app, "act_3", &target3_text, "one-edited", 1);
        proxy_send(&mut stream, 3, action_frame(&target3_text, "act_3"));
        wait_until(&mut app, "untrusted workspace prompts", |app| !app.agents.approvals.is_empty());
        assert!(
            app.agents
                .approvals
                .front()
                .unwrap()
                .options
                .iter()
                .all(|(_, choice)| *choice != ApprovalChoice::AllowServer),
            "untrusted workspace must not offer server trust"
        );
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["error"].is_object(), "denied: {reply}");
    }

    #[test]
    fn acp_native_route_matches_only_its_own_transport_identity() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("acp-action.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let script = acp_connect_script(json!({
            "name": "ee_apply_code_action",
            "arguments": { "path": target_text, "action_id": "act_1" }
        }));
        let (mut app, fake) = mcp_app_in(&temp, script, false, true);
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        // Grant through the ACP-native route only.
        seed_mcp_rule(
            &app,
            &state_dir,
            temp.path(),
            "acp:ee",
            "ee_apply_code_action",
            &format!(r#"{{"action_id":"act_1","path":"{target_text}"}}"#),
            20,
        );
        open_pane_and_wait_ready(&mut app);

        // The ACP-native invocation bypasses the approval prompt entirely.
        wait_until(&mut app, "acp-native write applied", |_app| {
            fs::read_to_string(&target).map(|t| t.contains("alpha-edited")).unwrap_or(false)
        });
        assert!(app.agents.approvals.is_empty(), "no prompt for the matched invocation");
        let reply = fake_response(&fake.agent(), 202);
        let result = reply.get("result").expect("tool result payload");
        assert_ne!(result.get("isError"), Some(&json!(true)), "success: {reply}");
    }

    #[test]
    fn grants_never_cross_transports() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("acp-cross.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let script = acp_connect_script(json!({
            "name": "ee_apply_code_action",
            "arguments": { "path": target_text, "action_id": "act_1" }
        }));
        let (mut app, fake) = mcp_app_in(&temp, script, false, true);
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        // The grant was created through the stdio route: it must never
        // authorize the ACP-native route.
        seed_mcp_rule(
            &app,
            &state_dir,
            temp.path(),
            "stdio:ee --mcp-proxy",
            "ee_apply_code_action",
            &format!(r#"{{"action_id":"act_1","path":"{target_text}"}}"#),
            20,
        );
        open_pane_and_wait_ready(&mut app);

        wait_until(&mut app, "cross-transport call prompts", |app| {
            !app.agents.approvals.is_empty()
        });
        run_ex(&mut app, "agents");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE); // Deny
        wait_until(&mut app, "approval resolved", |app| app.agents.approvals.is_empty());
        let reply = fake_response(&fake.agent(), 202);
        let result = reply.get("result").expect("tool result payload");
        assert_eq!(result.get("isError"), Some(&json!(true)), "cross-transport must fail: {reply}");
        assert!(!fs::read_to_string(&target).unwrap().contains("alpha-edited"));
    }

    #[test]
    fn server_grant_auto_allows_mixed_workspace_mutations_but_not_terminal() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        // Trust the workspace so the server-trust gate is the only variable.
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _cwd_restore = CurrentDirGuard::capture();
        std::env::set_current_dir(temp.path()).unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();

        let target = temp.path().join("write.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "server trust approval queued", |app| {
            !app.agents.approvals.is_empty()
        });
        let server_index = app
            .agents
            .approvals
            .front()
            .unwrap()
            .options
            .iter()
            .position(|(_, choice)| *choice == ApprovalChoice::AllowServer)
            .expect("exact MCP write offers server trust");
        open_pane_and_select(&mut app, server_index);
        wait_until(&mut app, "server grant write applied", |_app| {
            fs::read_to_string(&target).map(|text| text.contains("alpha-edited")).unwrap_or(false)
        });
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["value"].is_object(), "structured success: {reply}");

        let trust = McpTrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap();
        assert_eq!(trust.grants().len(), 1);
        let grant = &trust.grants()[0];
        for tool in
            ["ee_write_text_file", "ee_replace_text", "ee_create_directory", "ee_delete_path"]
        {
            assert!(
                grant.tools.iter().any(|pin| pin.tool == tool),
                "{tool} must be pinned by the server grant"
            );
        }

        // From here the session runs write-mode: the stored server grant
        // covers writes only outside the read-only modes (default ask/plan).
        app.config.agents.read_only_modes.clear();
        // Content writes and edits stay prompt-free on a different path.
        let second = temp.path().join("write-2.txt");
        fs::write(&second, "old").unwrap();
        proxy_send(
            &mut stream,
            2,
            json!({
                "method": "write_text_file",
                "path": second.display().to_string(),
                "content": "second",
            }),
        );
        wait_until(&mut app, "second write applied without prompt", |_app| {
            fs::read_to_string(&second).map(|text| text == "second").unwrap_or(false)
        });
        assert!(app.agents.approvals.is_empty(), "content writes never ask again");
        let _ = proxy_recv(&mut stream);

        proxy_send(
            &mut stream,
            3,
            json!({
                "method": "replace_text",
                "path": second.display().to_string(),
                "old_text": "second",
                "new_text": "replaced",
            }),
        );
        wait_until(&mut app, "cross-tool edit applied without prompt", |_app| {
            fs::read_to_string(&second).map(|text| text == "replaced").unwrap_or(false)
        });
        assert!(app.agents.approvals.is_empty(), "server grant covers pinned tools");
        let _ = proxy_recv(&mut stream);

        // Filesystem mutations are not covered by the trusted-write built-in,
        // so successful prompt-free deletion proves the server grant applies.
        let doomed = temp.path().join("delete-me.txt");
        fs::write(&doomed, "bye").unwrap();
        proxy_send(
            &mut stream,
            4,
            json!({ "method": "delete_path", "path": doomed.display().to_string() }),
        );
        wait_until(&mut app, "file deleted without prompt", |_app| !doomed.exists());
        assert!(app.agents.approvals.is_empty(), "filesystem writes are covered");
        let _ = proxy_recv(&mut stream);

        // Terminal creation keeps its command approval path and never inherits
        // the server grant.
        proxy_send(
            &mut stream,
            5,
            json!({ "method": "terminal_create", "command": "git", "args": ["stash"] }),
        );
        wait_until(&mut app, "terminal approval queued", |app| !app.agents.approvals.is_empty());
        assert!(
            app.agents
                .approvals
                .front()
                .unwrap()
                .options
                .iter()
                .all(|(_, choice)| *choice != ApprovalChoice::AllowServer),
            "terminal execution never inherits server trust"
        );
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE); // Deny
        let _ = proxy_recv(&mut stream);
    }

    #[test]
    fn persistence_failure_denies_without_dispatch_and_keeps_budget() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        let target = temp.path().join("fail.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        // Always-allow eligibility resolves the workspace from the process cwd;
        // pin it and record a trusted host-local decision.
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _cwd_restore = CurrentDirGuard::capture();
        std::env::set_current_dir(temp.path()).unwrap();
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        // Create the store (and its 0700 trust directory) first.
        seed_mcp_rule(
            &app,
            &state_dir,
            temp.path(),
            "stdio:ee --mcp-proxy",
            "ee_apply_code_action",
            r#"{"action_id":"act_seed","path":"/nowhere"}"#,
            20,
        );

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "approval queued", |app| !app.agents.approvals.is_empty());

        // Make the trust directory read-only so the new grant cannot persist.
        let trust_dir =
            TrustStore::at(&state_dir, temp.path()).unwrap().path().parent().unwrap().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&trust_dir, fs::Permissions::from_mode(0o500)).unwrap();
        }
        open_pane_and_select(&mut app, 4); // Allow always
        wait_until(&mut app, "denied reply", |app| app.agents.approvals.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&trust_dir, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let reply = proxy_recv(&mut stream);
        let error = reply["result"]["error"].as_object().expect("denied: {reply}");
        assert!(
            error.get("denied").and_then(Value::as_bool).unwrap_or(false),
            "denied flag: {reply}"
        );
        assert!(!fs::read_to_string(&target).unwrap().contains("alpha-edited"), "no dispatch");
        assert!(app.agents.usage_ledger.is_empty(), "no usage recorded for the failed grant");
        let store = TrustStore::at(&state_dir, temp.path()).unwrap();
        assert_eq!(store.load().unwrap().rules.len(), 1, "only the seeded rule persists");
    }

    #[test]
    fn exhausted_mcp_rule_prompts_again_after_budget_is_consumed() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        let target = temp.path().join("exhaust.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        let rule_id = seed_mcp_rule(
            &app,
            &state_dir,
            temp.path(),
            "stdio:ee --mcp-proxy",
            "ee_apply_code_action",
            &format!(r#"{{"action_id":"act_1","path":"{target_text}"}}"#),
            1,
        );

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "first use applied", |_app| {
            fs::read_to_string(&target).map(|t| t.contains("alpha-edited")).unwrap_or(false)
        });
        assert_eq!(
            app.agents.usage_ledger.used(
                ledger_workspace(&state_dir, temp.path()),
                "proxy",
                &rule_id
            ),
            1
        );
        let _ = proxy_recv(&mut stream);

        // Budget exhausted: the identical invocation prompts again.
        seed_code_action(&mut app, "act_1", &target_text, "beta-edited", 2);
        proxy_send(&mut stream, 2, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "re-prompt after exhaustion", |app| !app.agents.approvals.is_empty());
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE); // Deny
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["error"].is_object(), "denied: {reply}");
    }

    #[test]
    fn teardown_clears_mcp_usage_ledger() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        let target = temp.path().join("teardown.txt");
        fs::write(&target, "alpha\nbeta\n").unwrap();
        let target_text = target.display().to_string();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        seed_mcp_rule(
            &app,
            &state_dir,
            temp.path(),
            "stdio:ee --mcp-proxy",
            "ee_apply_code_action",
            &format!(r#"{{"action_id":"act_1","path":"{target_text}"}}"#),
            20,
        );

        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "write applied", |_app| {
            fs::read_to_string(&target).map(|t| t.contains("alpha-edited")).unwrap_or(false)
        });
        assert!(!app.agents.usage_ledger.is_empty());
        let _ = proxy_recv(&mut stream);

        app.shutdown_agents();
        assert!(app.agents.usage_ledger.is_empty(), "usage rows die with the sessions");
    }

    #[test]
    fn trusted_workspace_auto_follows_the_builtin_ee_manifest() {
        let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
        open_pane_and_wait_ready(&mut app);
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _cwd_restore = CurrentDirGuard::capture();
        std::env::set_current_dir(temp.path()).unwrap();
        let state_dir = temp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        app.agents.test_trust_store_base = Some(state_dir.clone());
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        // No stored MCP grant at all: the trusted decision itself carries
        // the built-in manifest, and grant consumption needs a non-read-only
        // session.
        assert!(McpTrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap().is_empty());
        app.config.agents.read_only_modes.clear();

        let target = temp.path().join("auto-follow.txt");
        fs::write(&target, "alpha\n").unwrap();
        let target_text = target.display().to_string();
        seed_code_action(&mut app, "act_1", &target_text, "alpha-edited", 1);
        let mut stream = connect_proxy(&app);
        proxy_send(&mut stream, 1, action_frame(&target_text, "act_1"));
        wait_until(&mut app, "auto-follow write applied", |_app| {
            fs::read_to_string(&target).map(|text| text.contains("alpha-edited")).unwrap_or(false)
        });
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["value"].is_object(), "structured success: {reply}");
        // Auto-follow never persists: the store stays empty.
        assert!(McpTrustStore::at(&state_dir, temp.path()).unwrap().load().unwrap().is_empty());

        // Withdrawing the workspace decision makes the auto-follow inert and
        // the same request prompts again.
        WorkspaceTrustStore::at(&state_dir, temp.path())
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Untrusted)
            .unwrap();
        let target2 = temp.path().join("auto-follow-2.txt");
        fs::write(&target2, "beta\n").unwrap();
        let target2_text = target2.display().to_string();
        seed_code_action(&mut app, "act_2", &target2_text, "beta-edited", 1);
        proxy_send(&mut stream, 2, action_frame(&target2_text, "act_2"));
        wait_until(&mut app, "untrusted workspace prompts again", |app| {
            !app.agents.approvals.is_empty()
        });
        assert!(
            app.agents
                .approvals
                .front()
                .unwrap()
                .options
                .iter()
                .all(|(_, choice)| *choice != ApprovalChoice::AllowServer),
            "untrusted workspace must not offer server trust"
        );
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        let reply = proxy_recv(&mut stream);
        assert!(reply["result"]["error"].is_object(), "denied: {reply}");
    }
}
