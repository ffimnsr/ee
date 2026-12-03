use super::*;

fn private_write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("trust directory");
    fs::write(path, bytes).expect("trust fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path.parent().expect("parent"), fs::Permissions::from_mode(0o700))
            .expect("private directory");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("private file");
    }
}

#[test]
fn permission_policy_matrix_lifecycle_migration_restart_and_mutation_are_safe() {
    let state = tempfile::tempdir().expect("state");
    let workspace_dir = tempfile::tempdir().expect("workspace");
    let store = TrustStore::at(state.path(), workspace_dir.path()).expect("store");
    let workspace = *store.workspace();
    let fixture = Fixture {
        label: "restart-command",
        kind: FixtureKind::CommandExact,
        operation: TrustOperation {
            workspace,
            agent: Some(AGENT.into()),
            transport: TransportKind::Acp,
            category: TrustCategory::Execute,
            identity: OperationIdentity::Command {
                executable: "cargo".into(),
                argv: vec!["check".into(), "--package".into(), "ee-cli".into()],
            },
        },
    };
    let deny = rule_for(&fixture, TrustEffect::Deny, "restart_deny");
    let confirm = rule_for(&fixture, TrustEffect::Confirm, "restart_confirm");
    store
        .write(&TrustStoreDocument {
            workspace,
            workspace_enabled: true,
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: FallbackEffect::Confirm,
            rules: vec![confirm, deny],
        })
        .expect("seed durable rules");
    let durable = fs::read(store.path()).expect("durable bytes");

    let restarted = TrustStore::at(state.path(), workspace_dir.path()).expect("restart handle");
    let effective = restarted.effective_at(now());
    assert_eq!(effective.rules.len(), 2, "deny and confirm survive restart");
    let session = SessionPolicy::default();
    let usage = UsageSnapshot::default();
    let tested = test_policy(&policy_input(&fixture.operation, &effective.rules, &session, &usage));
    assert_eq!(tested.decision.reason, DecisionReason::PersistentDeny);
    assert_eq!(fs::read(store.path()).expect("unchanged bytes"), durable);

    mutate_rule(&store, "restart_deny", RuleMutation::Disable, now()).expect("disable");
    let effective = store.effective_at(now());
    assert_eq!(
        evaluate_with_trace(&policy_input(&fixture.operation, &effective.rules, &session, &usage))
            .decision
            .reason,
        DecisionReason::MandatoryConfirm
    );
    mutate_rule(&store, "restart_confirm", RuleMutation::Revoke, now()).expect("revoke");
    let effective = store.effective_at(now());
    assert_eq!(
        evaluate_with_trace(&policy_input(&fixture.operation, &effective.rules, &session, &usage))
            .decision
            .reason,
        DecisionReason::GlobalDefaultConfirm
    );

    let expires: chrono::DateTime<chrono::Utc> = (now() + Duration::from_secs(3600)).into();
    let legacy = format!(
        "schema_version = 1\n\n[workspace]\nidentity = \"{}\"\n\n[policy]\nworkspace_enabled = true\n\n[[command_allow]]\nid = \"migrated_allow\"\nagent = \"{AGENT}\"\nexecutable = \"cargo\"\nmatch = \"argv_exact\"\nargv = [\"check\", \"--package\", \"ee-cli\"]\nexpires_at = \"{}\"\nmax_uses = 5\n",
        workspace.as_string(),
        expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
    private_write(store.path(), legacy.as_bytes());
    let migrated = store.load_at(now()).expect("startup migration");
    assert_eq!(migrated.rules[0].id(), "migrated_allow");
    assert_eq!(migrated.rules[0].effect(), TrustEffect::Allow);
    assert!(
        fs::read_to_string(store.path()).expect("migrated text").contains("schema_version = 1"),
        "the v1 document is migrated into the unified layout"
    );

    let corrupt = b"schema_version = 1\n[[command_allow]]\nmatch = \"raw-regex\"\n".to_vec();
    private_write(store.path(), &corrupt);
    assert!(store.load_at(now()).is_err());
    assert_eq!(fs::read(store.path()).expect("corrupt unchanged"), corrupt);
    assert!(store.effective_at(now()).rules.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        private_write(store.path(), legacy.as_bytes());
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644))
            .expect("insecure mode");
        let before = fs::read(store.path()).expect("insecure bytes");
        assert!(store.load_at(now()).is_err());
        assert_eq!(fs::read(store.path()).expect("unchanged insecure bytes"), before);
        assert!(store.effective_at(now()).rules.is_empty());
    }

    let mut session_state = SessionPolicy::default();
    session_state.record(SESSION, FINGERPRINT, SessionChoice::Allow);
    let mut ledger = UsageLedger::default();
    ledger.record_use(workspace, SESSION, "migrated_allow");
    session_state.invalidate_session(SESSION);
    ledger.invalidate_session(SESSION);
    assert!(session_state.lookup(SESSION, FINGERPRINT).is_none());
    assert_eq!(ledger.used(workspace, SESSION, "migrated_allow"), 0);
}
