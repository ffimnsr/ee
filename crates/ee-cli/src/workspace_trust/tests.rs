use super::*;
use crate::config::EditorSettings;
use crate::secrets::resolve::WorkspaceSecretReference;
use std::fs;

fn workspace_root(base: &Path, name: &str) -> PathBuf {
    let root = base.join(name);
    fs::create_dir_all(&root).expect("workspace dir");
    root
}

fn store_for(base: &Path, root: &Path) -> WorkspaceTrustStore {
    WorkspaceTrustStore::at(base, root).expect("store")
}

#[test]
fn decision_round_trips_and_missing_is_undecided() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);

    assert_eq!(store.decision().unwrap(), None, "missing file is undecided");
    assert!(!store.terminal_execution().unwrap(), "missing file grants no execution");

    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    assert_eq!(store.decision().unwrap(), Some(WorkspaceTrustDecision::Trusted));
    assert!(!store.terminal_execution().unwrap(), "plain trust grants no execution");

    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert_eq!(store.decision().unwrap(), Some(WorkspaceTrustDecision::Untrusted));
}

#[test]
fn terminal_execution_round_trips_and_untrusted_clears_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);

    assert!(
        store.set_terminal_execution(true).is_err(),
        "execution cannot be granted before the workspace is trusted"
    );
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    store.set_terminal_execution(true).unwrap();
    assert!(store.terminal_execution().unwrap(), "grant round-trips");
    assert!(!store.terminal_execution_unrestricted().unwrap());

    // Re-granting plain trust preserves the explicit opt-in.
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    assert!(store.terminal_execution().unwrap(), "re-grant preserves execution");

    store.set_terminal_execution(false).unwrap();
    assert!(!store.terminal_execution().unwrap(), "revoke clears execution");

    store.set_terminal_execution(true).unwrap();
    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert!(!store.terminal_execution().unwrap(), "untrusted always clears execution");
}

#[test]
fn unrestricted_terminal_execution_round_trips_and_downgrades_on_revoke() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);

    assert!(
        store.grant_terminal_execution_unrestricted().is_err(),
        "yolo cannot be granted before the workspace is trusted"
    );
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    store.grant_terminal_execution_unrestricted().unwrap();
    assert!(store.terminal_execution().unwrap());
    assert!(store.terminal_execution_unrestricted().unwrap());
    assert!(
        fs::read_to_string(store.path()).unwrap().contains("terminal_execution = \"unrestricted\"")
    );

    // A plain execute re-grant and a plain trust re-grant must not
    // silently downgrade an existing yolo grant.
    store.set_terminal_execution(true).unwrap();
    assert!(store.terminal_execution_unrestricted().unwrap());
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    assert!(store.terminal_execution_unrestricted().unwrap());

    store.set_terminal_execution(false).unwrap();
    assert!(!store.terminal_execution().unwrap());
    assert!(!store.terminal_execution_unrestricted().unwrap());

    store.grant_terminal_execution_unrestricted().unwrap();
    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert!(!store.terminal_execution().unwrap());
    assert!(!store.terminal_execution_unrestricted().unwrap());
}

/// Writes one legacy decision document at the pre-unification
/// `<base>/workspace-trust/` path with owner-only modes.
fn write_legacy_decision(base: &Path, store: &WorkspaceTrustStore, legacy: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let legacy_dir = base.join("workspace-trust");
    fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_path = legacy_dir.join(format!("{}.toml", store.workspace().hex()));
    fs::write(&legacy_path, legacy).unwrap();
    fs::set_permissions(&legacy_path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&legacy_dir, fs::Permissions::from_mode(0o700)).unwrap();
    legacy_path
}

#[test]
fn legacy_version_two_decision_migrates_with_simple_execution() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    let legacy = format!(
        "schema_version = 2\n\n[workspace]\nidentity = \"{}\"\n\n[trust]\ndecision = \"trusted\"\ndecided_at = \"2026-01-01T00:00:00Z\"\nterminal_execution = true\n",
        store.workspace().as_string()
    );
    let legacy_path = write_legacy_decision(&base, &store, &legacy);

    assert!(store.terminal_execution().unwrap());
    assert!(!store.terminal_execution_unrestricted().unwrap());
    assert!(!legacy_path.exists(), "legacy decision file removed after migration");
    assert!(store.path().exists(), "unified document written");
    assert!(store.terminal_execution().unwrap(), "decision survives in the unified document");
}

#[test]
fn legacy_version_one_decision_migrates_without_execution() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    let legacy = format!(
        "schema_version = 1\n\n[workspace]\nidentity = \"{}\"\n\n[trust]\ndecision = \"trusted\"\ndecided_at = \"2026-01-01T00:00:00Z\"\n",
        store.workspace().as_string()
    );
    let legacy_path = write_legacy_decision(&base, &store, &legacy);

    assert_eq!(store.decision().unwrap(), Some(WorkspaceTrustDecision::Trusted));
    assert!(!store.terminal_execution().unwrap(), "v1 never carries execution authority");
    assert!(!legacy_path.exists(), "legacy decision file removed after migration");
}

#[test]
fn decision_file_and_directory_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();

    let file_mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);
    let dir_mode =
        fs::metadata(store.path().parent().unwrap()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
}

#[test]
fn identity_mismatch_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let other = workspace_root(temp.path(), "other");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();

    let foreign = WorkspaceTrustStore {
        path: store.path().to_path_buf(),
        workspace: *store_for(&base, &other).workspace(),
    };
    assert!(matches!(foreign.decision(), Err(TrustStoreError::IdentityMismatch)));
}

#[test]
fn malformed_and_unknown_documents_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    let path = store.path().to_path_buf();

    let identity = store.workspace().as_string();
    let cases = [
        format!("schema_version = 9\n[workspace]\nidentity = \"{identity}\"\n"),
        format!(
            "schema_version = 1\n[workspace]\nidentity = \"{identity}\"\n[decision]\ndecision = \"maybe\"\ndecided_at = \"2026-01-01T00:00:00Z\"\nterminal_execution = \"none\"\n"
        ),
        format!(
            "schema_version = 1\n[workspace]\nidentity = \"{identity}\"\n[decision]\ndecision = \"trusted\"\n"
        ),
        format!(
            "schema_version = 1\n[workspace]\nidentity = \"{identity}\"\n[decision]\ndecision = \"trusted\"\ndecided_at = \"2026-01-01T00:00:00Z\"\nterminal_execution = \"none\"\nextra = true\n"
        ),
    ];
    for text in cases {
        fs::write(&path, text).unwrap();
        let error = store.decision().expect_err("invalid document must fail closed");
        assert!(
            matches!(
                error,
                TrustStoreError::ValidationFailure(_)
                    | TrustStoreError::UnsupportedSchemaVersion(_)
            ),
            "unexpected error: {error}"
        );
    }

    // The parse failures above must not have replaced the file.
    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert_eq!(store.decision().unwrap(), Some(WorkspaceTrustDecision::Untrusted));
}

#[test]
fn policy_is_fail_closed_and_only_trust_opens_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);

    // No decision file: deny.
    assert_eq!(store_policy(&store), WorkspaceRefPolicy::Deny);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    assert_eq!(store_policy(&store), WorkspaceRefPolicy::Resolve);
    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert_eq!(store_policy(&store), WorkspaceRefPolicy::Deny);

    // A malformed decision file denies even when it was previously trusted.
    fs::write(store.path(), b"not a trust document").unwrap();
    assert_eq!(store_policy(&store), WorkspaceRefPolicy::Deny);
}

#[test]
fn reset_clears_a_corrupt_document_instead_of_aborting() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    fs::write(store.path(), b"not = [valid toml").unwrap();

    let (rules_cleared, mcp_cleared) =
        reset_workspace_trust_document_at(&base, &root).expect("reset repairs corruption");
    assert_eq!((rules_cleared, mcp_cleared), (0, 0));
    assert_eq!(
        store_for(&base, &root).decision().unwrap(),
        Some(WorkspaceTrustDecision::Untrusted),
        "a corrupt document is replaced by an explicit untrusted decision"
    );
}

#[test]
fn reset_defaults_corrupt_inner_sections_to_zero_counts() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = store_for(&base, &root);
    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    let identity = store.workspace().as_string();
    fs::write(
        store.path(),
        format!(
            "schema_version = 1\n\n[workspace]\nidentity = \"{identity}\"\n\nrules = \"corrupt\"\nmcp = \"corrupt\"\n\n[decision]\ndecision = \"trusted\"\ndecided_at = \"2026-01-01T00:00:00Z\"\nterminal_execution = \"none\"\n"
        ),
    )
    .unwrap();

    let (rules_cleared, mcp_cleared) = reset_workspace_trust_document_at(&base, &root)
        .expect("inner section corruption must not abort the reset");
    assert_eq!((rules_cleared, mcp_cleared), (0, 0));
    assert_eq!(
        store_for(&base, &root).decision().unwrap(),
        Some(WorkspaceTrustDecision::Untrusted)
    );
}

fn workspace_reference_config() -> EditorSettings {
    use crate::config::{AgentEnvValue, AgentServerSettings};
    use std::collections::BTreeMap;

    let mut config = EditorSettings::default();
    let mut env = BTreeMap::new();
    env.insert(
        String::from("OPENROUTER_API_KEY"),
        AgentEnvValue {
            layer: crate::config::ConfigLayerKind::Ancestor,
            raw: String::from("secret://alpha-key"),
        },
    );
    config.agents.servers.insert(
        String::from("alpha"),
        AgentServerSettings {
            label: None,
            command: String::from("unused"),
            args: Vec::new(),
            env,
            cwd: None,
            protocol: crate::config::AgentProtocol::V1,
            mcp_servers: None,
            runtime: Default::default(),
        },
    );
    config
}

#[test]
fn startup_gate_is_silent_when_agents_are_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let store = store_for(&temp.path().join("state"), &root);
    let mut config = EditorSettings::default();
    config.agents.enabled = false;
    let mut prompts = 0;

    let outcome = cli::ensure_workspace_trust_with(&config, &root, &store, true, &mut |_| {
        prompts += 1;
        Ok(false)
    })
    .unwrap();

    assert_eq!(outcome, StartupTrust::NoAction);
    assert_eq!(prompts, 0);
    assert_eq!(store.decision().unwrap(), None);
    assert!(!store.path().exists(), "no store access when agents are disabled");
}

fn workspace_agent_config() -> EditorSettings {
    use crate::config::{AgentProtocol, AgentServerSettings};
    let mut config = EditorSettings::default();
    config.agents.servers.insert(
        String::from("alpha"),
        AgentServerSettings {
            label: None,
            command: String::from("unused"),
            args: Vec::new(),
            env: Default::default(),
            cwd: None,
            protocol: AgentProtocol::V1,
            mcp_servers: None,
            runtime: Default::default(),
        },
    );
    config.agents.workspace_servers.insert(String::from("alpha"));
    config
}

#[test]
fn startup_gate_asks_once_without_secret_references_and_remembers_decline() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let store = store_for(&temp.path().join("state"), &root);
    let config = workspace_agent_config();
    let mut prompts = 0;

    let outcome = cli::ensure_workspace_trust_with(&config, &root, &store, true, &mut |_| {
        prompts += 1;
        assert!(!store.path().exists(), "decision is written only after the answer");
        Ok(false)
    })
    .unwrap();

    assert_eq!(outcome, StartupTrust::NoAction);
    assert_eq!(prompts, 1);
    assert_eq!(store.decision().unwrap(), Some(WorkspaceTrustDecision::Untrusted));

    let second = cli::ensure_workspace_trust_with(&config, &root, &store, true, &mut |_| {
        panic!("untrusted decision must not ask again")
    })
    .unwrap();
    assert_eq!(second, StartupTrust::NoAction);
}

#[test]
fn startup_gate_skips_recorded_decisions_in_both_directions() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let store = store_for(&temp.path().join("state"), &root);
    let config = workspace_agent_config();

    store.set_decision(WorkspaceTrustDecision::Trusted).unwrap();
    assert_eq!(
        cli::ensure_workspace_trust_with(&config, &root, &store, true, &mut |_| panic!(
            "trusted decision must not ask"
        ),)
        .unwrap(),
        StartupTrust::NoAction
    );

    store.set_decision(WorkspaceTrustDecision::Untrusted).unwrap();
    assert_eq!(
        cli::ensure_workspace_trust_with(&config, &root, &store, true, &mut |_| panic!(
            "untrusted decision must not ask"
        ),)
        .unwrap(),
        StartupTrust::NoAction
    );
}

#[test]
fn startup_gate_is_silent_for_a_workspace_with_no_trusted_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let store = store_for(&temp.path().join("state"), &root);
    let outcome = cli::ensure_workspace_trust_with(
        &EditorSettings::default(),
        &root,
        &store,
        true,
        &mut |_| panic!("no prompt without agents, references, or plugins"),
    )
    .unwrap();
    assert_eq!(outcome, StartupTrust::NoAction);
    assert_eq!(store.decision().unwrap(), None);
    assert!(!store.path().exists());
}

#[test]
fn startup_gate_is_fail_closed_and_notice_only_non_interactively() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let store = store_for(&temp.path().join("state"), &root);

    let notice = cli::ensure_workspace_trust_with(
        &workspace_agent_config(),
        &root,
        &store,
        false,
        &mut |_| panic!("non-interactive runs never prompt"),
    )
    .unwrap();
    assert!(matches!(notice, StartupTrust::Notice(_)));
    assert_eq!(store.decision().unwrap(), None);
    assert!(!store.path().exists());

    let error = cli::ensure_workspace_trust_with(
        &workspace_reference_config(),
        &root,
        &store,
        false,
        &mut |_| panic!("non-interactive runs never prompt"),
    )
    .expect_err("workspace references stay fail-closed without a decision");
    assert!(error.contains("ee trust workspace grant"), "{error}");
    assert_eq!(store.decision().unwrap(), None);
}

#[test]
fn prompt_text_explains_trust_without_references() {
    let text = trust_prompt_text(Path::new("/repo"), &[]);
    assert!(text.contains("no recorded trust decision"), "{text}");
    assert!(text.contains("safe-read profiles"), "{text}");
    assert!(text.contains("secret references"), "{text}");
}

#[test]
fn prompt_text_lists_references_without_values() {
    let references = vec![
        WorkspaceSecretReference {
            location: String::from("agents.servers.alpha.env.OPENROUTER_API_KEY"),
            reference: String::from("secret://alpha-key"),
        },
        WorkspaceSecretReference {
            location: String::from("mcp.servers.beta.headers.Authorization"),
            reference: String::from("Bearer secret://beta-token"),
        },
    ];
    let text = trust_prompt_text(Path::new("/repo"), &references);
    assert!(text.contains("/repo"));
    assert!(text.contains("agents.servers.alpha.env.OPENROUTER_API_KEY -> secret://alpha-key"));
    assert!(text.contains("mcp.servers.beta.headers.Authorization -> Bearer secret://beta-token"));
    assert!(!text.contains("sk-"));
}

#[test]
fn prompt_text_bounds_large_reference_sets() {
    let references = (0..12)
        .map(|index| WorkspaceSecretReference {
            location: format!("agents.servers.server{index}.env.KEY"),
            reference: format!("secret://key-{index}"),
        })
        .collect::<Vec<_>>();
    let text = trust_prompt_text(Path::new("/repo"), &references);
    assert!(text.contains("server7"));
    assert!(!text.contains("server8"));
    assert!(text.contains("... and 4 more"));
}
