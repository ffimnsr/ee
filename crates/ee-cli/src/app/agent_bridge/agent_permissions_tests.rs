use super::*;

fn base_now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn write_key(path: &str, content: &str) -> AgentOperationKey {
    AgentOperationKey::Write { path: PathBuf::from(path), content: content.to_string() }
}

fn terminal_key(executable: &str, args: &[&str]) -> AgentOperationKey {
    AgentOperationKey::Terminal {
        executable: executable.to_string(),
        argv: args.iter().map(|arg| (*arg).to_string()).collect(),
    }
}

#[test]
fn allow_once_is_single_use_and_session_scoped() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::AllowOnce,
        now,
    );

    assert!(ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "a"),
        AgentGrantDecision::Allow,
        now
    ));
    assert!(!ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "a"),
        AgentGrantDecision::Allow,
        now
    ));
    // A grant recorded for one session never leaks into another.
    ledger.record_agent_option(
        "s1",
        terminal_key("echo", &["hi"]),
        PermissionOptionKind::AllowOnce,
        now,
    );
    assert!(!ledger.take_matching(
        "s2",
        &terminal_key("echo", &["hi"]),
        AgentGrantDecision::Allow,
        now
    ));
}

#[test]
fn allow_always_lasts_for_the_session_and_clears_on_invalidate() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        terminal_key("cargo", &["test"]),
        PermissionOptionKind::AllowAlways,
        now,
    );

    for _ in 0..3 {
        assert!(ledger.take_matching(
            "s1",
            &terminal_key("cargo", &["test"]),
            AgentGrantDecision::Allow,
            now
        ));
    }
    ledger.invalidate_session("s1");
    assert_eq!(ledger.len(), 0);
    assert!(!ledger.take_matching(
        "s1",
        &terminal_key("cargo", &["test"]),
        AgentGrantDecision::Allow,
        now
    ));
}

#[test]
fn once_grants_expire_after_the_ttl() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::AllowOnce,
        now,
    );

    let later = now + ONCE_GRANT_TTL + Duration::from_secs(1);
    assert!(!ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "a"),
        AgentGrantDecision::Allow,
        later
    ));
    assert_eq!(ledger.len(), 0);
}

#[test]
fn writes_require_exact_content_and_terminals_exact_argv() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "approved"),
        PermissionOptionKind::AllowOnce,
        now,
    );
    assert!(!ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "different"),
        AgentGrantDecision::Allow,
        now
    ));
    assert!(ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "approved"),
        AgentGrantDecision::Allow,
        now
    ));

    ledger.record_agent_option(
        "s1",
        terminal_key("echo", &["hi"]),
        PermissionOptionKind::AllowOnce,
        now,
    );
    assert!(!ledger.take_matching(
        "s1",
        &terminal_key("echo", &["hi", "there"]),
        AgentGrantDecision::Allow,
        now
    ));
}

#[test]
fn deny_wins_over_allow_for_the_same_key() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::AllowOnce,
        now,
    );
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::RejectOnce,
        now,
    );

    // Callers evaluate deny first; the allow grant survives untouched.
    assert!(ledger.take_matching("s1", &write_key("/w/a.txt", "a"), AgentGrantDecision::Deny, now));
    assert!(ledger.take_matching(
        "s1",
        &write_key("/w/a.txt", "a"),
        AgentGrantDecision::Allow,
        now
    ));
}

#[test]
fn identical_grants_replace_instead_of_stacking() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::AllowOnce,
        now,
    );
    ledger.record_agent_option(
        "s1",
        write_key("/w/a.txt", "a"),
        PermissionOptionKind::AllowOnce,
        now,
    );
    assert_eq!(ledger.len(), 1);
}

#[test]
fn terminal_payload_shapes_normalize_to_a_request() {
    assert!(
        terminal_request_from_raw_input(&serde_json::json!({ "command": "echo hi" })).is_some()
    );
    assert!(
        terminal_request_from_raw_input(&serde_json::json!({ "command": ["echo", "hi"] }))
            .is_some()
    );
    assert!(terminal_request_from_raw_input(&serde_json::json!({ "command": [] })).is_none());
    assert!(terminal_request_from_raw_input(&serde_json::json!({ "command": 7 })).is_none());
}

#[test]
fn patch_and_batch_payload_shapes_are_recognized() {
    assert_eq!(
        patch_edits_from_raw_input(&serde_json::json!({
            "path": "/w/a.rs",
            "edits": [
                { "old_text": "a", "new_text": "b" },
                { "old_string": "c", "new_string": "d" }
            ]
        })),
        Some((
            PathBuf::from("/w/a.rs"),
            vec![(String::from("a"), String::from("b")), (String::from("c"), String::from("d")),]
        ))
    );
    assert_eq!(
        batch_writes_from_raw_input(&serde_json::json!({
            "files": [
                { "path": "/w/a.rs", "content": "a" },
                { "file_path": "/w/b.rs", "content": "b" }
            ]
        })),
        Some(vec![
            (PathBuf::from("/w/a.rs"), String::from("a")),
            (PathBuf::from("/w/b.rs"), String::from("b")),
        ])
    );
    assert!(
        filesystem_parts_from_raw_input(&serde_json::json!({
            "operation": "ee_move_path",
            "source_path": "/w/a",
            "destination_path": "/w/b"
        }))
        .is_some()
    );
}

#[test]
fn applied_patch_permissions_cover_both_write_and_patch_routes() {
    let path = PathBuf::from("/w/a.rs");
    let edits = vec![(String::from("old"), String::from("new"))];
    assert_eq!(
        patch_permission_keys(path.clone(), Some(String::from("final")), edits.clone()),
        vec![
            AgentOperationKey::Write { path: path.clone(), content: String::from("final") },
            AgentOperationKey::Patch { path: path.clone(), edits: edits.clone() },
        ]
    );
    // Stale edits only produce the raw patch identity; the bridge then
    // prompts because no derived final content exists.
    assert_eq!(
        patch_permission_keys(path.clone(), None, edits.clone()),
        vec![AgentOperationKey::Patch { path: path.clone(), edits }]
    );
}

#[test]
fn write_payload_requires_path_and_content() {
    assert!(
        write_payload_from_raw_input(&serde_json::json!({ "file_path": "/w/a", "content": "x" }))
            .is_some()
    );
    assert!(write_payload_from_raw_input(&serde_json::json!({ "file_path": "/w/a" })).is_none());
    assert!(write_payload_from_raw_input(&serde_json::json!({ "content": "x" })).is_none());
    assert!(
        write_payload_from_raw_input(&serde_json::json!({ "path": "/w/a", "content": "x" }))
            .is_some()
    );
}

#[test]
fn heuristic_grants_are_scoped_to_a_resolved_class() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_heuristic_decision(
        "s1",
        Some(AgentGrantClass::Terminal),
        AgentGrantDecision::Allow,
        true,
        false,
        now,
    );
    // Wrong class never matches; the right class consumes the grant.
    assert_eq!(
        ledger.take_matching_heuristic(
            "s1",
            AgentGrantClass::Write,
            AgentGrantDecision::Allow,
            now
        ),
        HeuristicMatch::None
    );
    assert_eq!(
        ledger.take_matching_heuristic(
            "s1",
            AgentGrantClass::Terminal,
            AgentGrantDecision::Allow,
            now
        ),
        HeuristicMatch::Grant
    );
    // A class-less decision never becomes a session-wide wildcard.
    ledger.record_heuristic_decision("s1", None, AgentGrantDecision::Allow, true, false, now);
    assert_eq!(
        ledger.take_matching_heuristic(
            "s1",
            AgentGrantClass::Write,
            AgentGrantDecision::Allow,
            now
        ),
        HeuristicMatch::None
    );
}

#[test]
fn heuristic_session_grant_survives_reuse_and_dies_with_the_session() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_heuristic_decision(
        "s1",
        Some(AgentGrantClass::Write),
        AgentGrantDecision::Allow,
        false,
        false,
        now,
    );
    for _ in 0..3 {
        assert_eq!(
            ledger.take_matching_heuristic(
                "s1",
                AgentGrantClass::Write,
                AgentGrantDecision::Allow,
                now
            ),
            HeuristicMatch::Grant
        );
    }
    ledger.invalidate_session("s1");
    assert_eq!(ledger.len(), 0);
}

#[test]
fn candidates_are_counted_but_never_resolve_or_consume_grants() {
    let mut ledger = AgentPermissionLedger::default();
    let now = base_now();
    ledger.record_heuristic_decision("s1", None, AgentGrantDecision::Allow, true, true, now);
    assert!(ledger.observe_candidate("s1", AgentGrantClass::Write, AgentGrantDecision::Allow, now));
    // Consumed on first observation; a second probe finds nothing.
    assert!(!ledger.observe_candidate(
        "s1",
        AgentGrantClass::Write,
        AgentGrantDecision::Allow,
        now
    ));
    // Real class-less decisions are rejected outright and never resolve.
    ledger.record_heuristic_decision("s1", None, AgentGrantDecision::Allow, true, false, now);
    assert!(!ledger.observe_candidate(
        "s1",
        AgentGrantClass::Write,
        AgentGrantDecision::Allow,
        now
    ));
    assert_eq!(
        ledger.take_matching_heuristic(
            "s1",
            AgentGrantClass::Write,
            AgentGrantDecision::Allow,
            now
        ),
        HeuristicMatch::None
    );
}

#[test]
fn class_from_tool_kind_maps_only_structured_kinds() {
    assert_eq!(class_from_tool_kind(Some(ToolKind::Execute)), Some(AgentGrantClass::Terminal));
    assert_eq!(class_from_tool_kind(Some(ToolKind::Edit)), Some(AgentGrantClass::Write));
    assert_eq!(class_from_tool_kind(Some(ToolKind::Delete)), Some(AgentGrantClass::Write));
    assert_eq!(class_from_tool_kind(Some(ToolKind::Read)), None);
    assert_eq!(class_from_tool_kind(None), None);
}
