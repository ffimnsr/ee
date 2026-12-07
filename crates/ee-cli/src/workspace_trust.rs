//! Host-local workspace trust: workspace-layer `secret://` references and
//! always-allow persistent approvals.
//!
//! `secret://` references written in a workspace `.ee.toml` resolve only when
//! the user explicitly trusts that workspace (VS Code-style first-open
//! confirmation). The same decision gates always-allow approval candidates
//! and stored always-allow rules. The decision is a separate owner-only file
//! per canonical workspace: the `[decision]` section of the unified trust
//! document (`policy::store_layout`), sharing its path, permission, identity,
//! and atomic-write invariants.
//!
//! Fail-closed rules:
//! - A missing decision is undecided and denies workspace references.
//! - Unreadable, malformed, wrong-identity, or unsafe decision files deny.
//! - Non-interactive startup never prompts and leaves the decision unrecorded.
//! - User-layer references are unaffected; they are user-owned config.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::policy::store_format;
use crate::policy::store_layout;
use crate::policy::{TrustStoreError, WorkspaceIdentity};
use crate::secrets::resolve::WorkspaceRefPolicy;

pub(crate) mod cli;

#[cfg(test)]
use cli::trust_prompt_text;
#[allow(unused_imports)]
pub(crate) use cli::{
    StartupTrust, cmd_trust_grant, cmd_trust_revoke, cmd_trust_status, startup_trust_notice,
    workspace_root_for_cli,
};

/// Schema version of the workspace trust decision file.
pub(crate) const WORKSPACE_TRUST_SCHEMA_VERSION: u64 = 3;

/// Recorded workspace trust decision. `None` on disk means undecided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceTrustDecision {
    /// Workspace config may resolve its `secret://` references, and
    /// always-allow approvals may be offered, persisted, and matched.
    Trusted,
    /// Workspace config must never resolve `secret://` references, and
    /// always-allow approvals stay hidden while stored rules remain inert.
    Untrusted,
}

/// Terminal execution grant strength stored on the trust document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalExecutionGrant {
    /// No prompt-free native terminal execution.
    None,
    /// Only validated simple commands with in-workspace cwd and operands.
    Simple,
    /// Any native terminal command text, including shell syntax. Still gated
    /// by workspace trust, non-read-only modes, explicit denies, mandatory
    /// confirms, safeguards, and the terminal sandbox policy.
    Unrestricted,
}

impl TerminalExecutionGrant {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Simple => "simple",
            Self::Unrestricted => "unrestricted",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "none" => Some(Self::None),
            "simple" => Some(Self::Simple),
            "unrestricted" => Some(Self::Unrestricted),
            _ => None,
        }
    }

    fn is_granted(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Parsed trust document: the workspace decision plus the separate terminal
/// execution opt-in. The opt-in is inert unless `decision` is `Trusted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkspaceTrustRecord {
    decision: WorkspaceTrustDecision,
    terminal_execution: TerminalExecutionGrant,
}

impl WorkspaceTrustDecision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "trusted" => Some(Self::Trusted),
            "untrusted" => Some(Self::Untrusted),
            _ => None,
        }
    }
}

/// Owner-only decision store for one canonical workspace.
#[derive(Debug)]
pub(crate) struct WorkspaceTrustStore {
    path: PathBuf,
    workspace: WorkspaceIdentity,
}

impl WorkspaceTrustStore {
    /// Builds the store for `workspace_root` under `base_state_dir` (the `ee`
    /// state directory; the store lives in `<base>/workspace-trust/`).
    pub(crate) fn at(
        base_state_dir: &Path,
        workspace_root: &Path,
    ) -> Result<Self, TrustStoreError> {
        let workspace = store_layout::canonical_workspace_identity(workspace_root)?;
        Ok(Self {
            path: store_layout::unified_document_path(base_state_dir, &workspace),
            workspace,
        })
    }

    /// The store under the platform state directory for `workspace_root`.
    pub(crate) fn default_for(workspace_root: &Path) -> Result<Self, TrustStoreError> {
        let state_dir = crate::logs::state_dir().ok_or(TrustStoreError::StateDirUnavailable)?;
        Self::at(&state_dir, workspace_root)
    }

    /// Exact host-local decision file; never inside the repository.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn workspace(&self) -> &WorkspaceIdentity {
        &self.workspace
    }

    /// Recorded decision; a missing file is `Ok(None)` (undecided). Every
    /// document-level problem stays a typed error so callers fail closed.
    pub(crate) fn decision(&self) -> Result<Option<WorkspaceTrustDecision>, TrustStoreError> {
        Ok(self.record()?.map(|record| record.decision))
    }

    /// Recorded terminal execution opt-in. Missing documents and untrusted
    /// workspaces report `false`; malformed documents stay an error so callers
    /// fail closed instead of inheriting stale authority.
    pub(crate) fn terminal_execution(&self) -> Result<bool, TrustStoreError> {
        Ok(self.record()?.is_some_and(|record| {
            record.decision == WorkspaceTrustDecision::Trusted
                && record.terminal_execution.is_granted()
        }))
    }

    /// Whether the grant also covers unrestricted shell command text.
    pub(crate) fn terminal_execution_unrestricted(&self) -> Result<bool, TrustStoreError> {
        Ok(self.record()?.is_some_and(|record| {
            record.decision == WorkspaceTrustDecision::Trusted
                && record.terminal_execution == TerminalExecutionGrant::Unrestricted
        }))
    }

    fn record(&self) -> Result<Option<WorkspaceTrustRecord>, TrustStoreError> {
        let section = store_layout::load_section(
            &self.path,
            &self.workspace,
            store_layout::Section::Decision,
        )?;
        let Some(section) = section else {
            return Ok(None);
        };
        parse_decision_section(&section, self.workspace).map(Some)
    }

    /// Atomically records a decision, creating the owner-only directory on
    /// first use. Re-granting trust preserves an existing terminal execution
    /// opt-in; recording `Untrusted` always clears it.
    pub(crate) fn set_decision(
        &self,
        decision: WorkspaceTrustDecision,
    ) -> Result<(), TrustStoreError> {
        self.update_record_replacing_malformed(|record| {
            let existing_terminal = record
                .filter(|record| record.decision == WorkspaceTrustDecision::Trusted)
                .map_or(TerminalExecutionGrant::None, |record| record.terminal_execution);
            let terminal_execution = if decision == WorkspaceTrustDecision::Trusted {
                existing_terminal
            } else {
                TerminalExecutionGrant::None
            };
            Ok((WorkspaceTrustRecord { decision, terminal_execution }, ()))
        })
    }

    /// Records or clears the separate terminal execution opt-in. Granting
    /// requires an already-trusted workspace and preserves an existing
    /// unrestricted grant; clearing removes either grant strength. Clearing a
    /// missing or untrusted document is a no-op so revocation never creates
    /// authority.
    pub(crate) fn set_terminal_execution(&self, granted: bool) -> Result<(), TrustStoreError> {
        store_layout::update_section_optional(
            &self.path,
            &self.workspace,
            store_layout::Section::Decision,
            |current| {
                let record = match current {
                    Some(section) => Some(parse_decision_section(&section, self.workspace)?),
                    None => None,
                };
                let Some(record) = record else {
                    if granted {
                        return Err(TrustStoreError::ValidationFailure(
                            "workspace trust decision is not recorded; run `ee do trust workspace grant` first"
                                .into(),
                        ));
                    }
                    return Ok((None, ()));
                };
                if granted && record.decision != WorkspaceTrustDecision::Trusted {
                    return Err(TrustStoreError::ValidationFailure(
                        "terminal execution requires a trusted workspace".into(),
                    ));
                }
                let terminal_execution = if !granted {
                    TerminalExecutionGrant::None
                } else if record.terminal_execution == TerminalExecutionGrant::Unrestricted {
                    TerminalExecutionGrant::Unrestricted
                } else {
                    TerminalExecutionGrant::Simple
                };
                let section =
                    decision_section_value(record.decision, terminal_execution, SystemTime::now());
                parse_decision_section(&section, self.workspace)?;
                Ok((Some(section), ()))
            },
        )
    }

    /// Records the unrestricted grant (`ee do trust terminal grant --unrestricted`).
    /// It still
    /// requires a trusted workspace and never widens scope beyond native ACP
    /// v1 terminal requests.
    pub(crate) fn grant_terminal_execution_unrestricted(&self) -> Result<(), TrustStoreError> {
        self.update_record(|record| {
            let Some(record) = record else {
                return Err(TrustStoreError::ValidationFailure(
                    "workspace trust decision is not recorded; run `ee do trust workspace grant` first"
                        .into(),
                ));
            };
            if record.decision != WorkspaceTrustDecision::Trusted {
                return Err(TrustStoreError::ValidationFailure(
                    "terminal execution requires a trusted workspace".into(),
                ));
            }
            Ok((
                WorkspaceTrustRecord {
                    decision: record.decision,
                    terminal_execution: TerminalExecutionGrant::Unrestricted,
                },
                (),
            ))
        })
    }

    /// One locked read-modify-write of the `[decision]` section.
    fn update_record<T>(
        &self,
        operation: impl FnOnce(
            Option<WorkspaceTrustRecord>,
        ) -> Result<(WorkspaceTrustRecord, T), TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        self.update_record_with(false, operation)
    }

    /// Same as [`Self::update_record`], but a malformed existing section is
    /// treated as absent. Recording an explicit decision replaces corrupt
    /// state instead of wedging repair; read paths still fail closed.
    fn update_record_replacing_malformed<T>(
        &self,
        operation: impl FnOnce(
            Option<WorkspaceTrustRecord>,
        ) -> Result<(WorkspaceTrustRecord, T), TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        self.update_record_with(true, operation)
    }

    fn update_record_with<T>(
        &self,
        replace_malformed: bool,
        operation: impl FnOnce(
            Option<WorkspaceTrustRecord>,
        ) -> Result<(WorkspaceTrustRecord, T), TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        store_layout::update_section(
            &self.path,
            &self.workspace,
            store_layout::Section::Decision,
            |current| {
                let record = match current {
                    Some(section) => match parse_decision_section(&section, self.workspace) {
                        Ok(record) => Some(record),
                        Err(_) if replace_malformed => None,
                        Err(error) => return Err(error),
                    },
                    None => None,
                };
                let (record, output) = operation(record)?;
                let section = decision_section_value(
                    record.decision,
                    record.terminal_execution,
                    SystemTime::now(),
                );
                parse_decision_section(&section, self.workspace)?;
                Ok((section, output))
            },
        )
    }
}

/// Builds the current-shape `[decision]` section value.
fn decision_section_value(
    decision: WorkspaceTrustDecision,
    terminal_execution: TerminalExecutionGrant,
    decided_at: SystemTime,
) -> toml::Value {
    let datetime: chrono::DateTime<chrono::Utc> = decided_at.into();
    toml::Value::Table(
        [
            ("decision".to_string(), toml::Value::String(decision.as_str().to_string())),
            (
                "decided_at".to_string(),
                toml::Value::String(datetime.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            ),
            (
                "terminal_execution".to_string(),
                toml::Value::String(terminal_execution.as_str().to_string()),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// Parses the current-shape `[decision]` section directly, with no synthetic
/// schema version, workspace identity, or `[trust]` wrapper.
fn parse_decision_section(
    section: &toml::Value,
    expected: WorkspaceIdentity,
) -> Result<WorkspaceTrustRecord, TrustStoreError> {
    let _ = expected;
    let table = section
        .as_table()
        .ok_or_else(|| TrustStoreError::ParseFailure("decision section must be a table".into()))?;
    let expected_fields: &[&str] = &["decision", "decided_at", "terminal_execution"];
    if table.len() != expected_fields.len()
        || !expected_fields.iter().all(|field| table.contains_key(*field))
    {
        return Err(TrustStoreError::ValidationFailure(format!(
            "[decision] must contain exactly {}",
            expected_fields.join(", ")
        )));
    }
    let decision_text = table.get("decision").and_then(toml::Value::as_str).ok_or_else(|| {
        TrustStoreError::ValidationFailure("decision.decision must be a string".into())
    })?;
    let decision = WorkspaceTrustDecision::parse(decision_text).ok_or_else(|| {
        TrustStoreError::ValidationFailure("decision.decision must be trusted or untrusted".into())
    })?;
    let decided_at = table.get("decided_at").and_then(toml::Value::as_str).ok_or_else(|| {
        TrustStoreError::ValidationFailure("decision.decided_at must be a string".into())
    })?;
    if decided_at.is_empty() || decided_at.len() > 64 || decided_at.chars().any(char::is_control) {
        return Err(TrustStoreError::ValidationFailure(
            "decision.decided_at must be bounded and control-free".into(),
        ));
    }
    let raw = table.get("terminal_execution").and_then(toml::Value::as_str).ok_or_else(|| {
        TrustStoreError::ValidationFailure("decision.terminal_execution must be a string".into())
    })?;
    let terminal_execution = TerminalExecutionGrant::parse(raw).ok_or_else(|| {
        TrustStoreError::ValidationFailure(
            "decision.terminal_execution must be none, simple, or unrestricted".into(),
        )
    })?;
    let terminal_execution = if decision == WorkspaceTrustDecision::Trusted {
        terminal_execution
    } else {
        TerminalExecutionGrant::None
    };
    Ok(WorkspaceTrustRecord { decision, terminal_execution })
}

/// Migration helper: parses one legacy decision document and returns the
/// current-shape `[decision]` section value for the unified document.
pub(crate) fn legacy_decision_section(
    bytes: &[u8],
    expected: WorkspaceIdentity,
) -> Result<toml::Value, TrustStoreError> {
    let record = parse_legacy_decision_document(bytes, expected)?;
    Ok(decision_section_value(record.decision, record.terminal_execution, SystemTime::now()))
}

/// Atomically resets the decision (untrusted), rules, and MCP grants for one
/// workspace in a single locked write. Returns `(rules_cleared, mcp_cleared)`.
/// Resets the unified trust document using the application state directory.
pub(crate) fn reset_workspace_trust_document(
    workspace_root: &Path,
) -> Result<(usize, usize), TrustStoreError> {
    let state_dir = crate::logs::state_dir().ok_or(TrustStoreError::StateDirUnavailable)?;
    reset_workspace_trust_document_at(&state_dir, workspace_root)
}

/// Resets the unified trust document under an explicit state base. Callers
/// that inject a store base (the TUI app in tests, embedded hosts) must use
/// this so the revoke hits the same document every other store view reads.
pub(crate) fn reset_workspace_trust_document_at(
    state_dir: &Path,
    workspace_root: &Path,
) -> Result<(usize, usize), TrustStoreError> {
    let workspace = store_layout::canonical_workspace_identity(workspace_root)?;
    let path = store_layout::unified_document_path(state_dir, &workspace);
    let now = SystemTime::now();
    store_layout::update_document(&path, &workspace, |value| {
        let table = value.as_table_mut().ok_or_else(|| {
            TrustStoreError::ParseFailure("trust document must be a table".into())
        })?;
        let rule_count = match table.get("rules") {
            Some(section) => {
                store_format::parse_managed_section(section, workspace)?.document.rules.len()
            }
            None => 0,
        };
        let mcp_count = match table.get("mcp") {
            Some(section) => crate::mcp_trust::section_grant_count(section, workspace)?,
            None => 0,
        };
        let empty_rules = crate::policy::ManagedTrustDocument {
            document: crate::policy::TrustStoreDocument {
                workspace,
                workspace_enabled: false,
                rules: Vec::new(),
                tool_defaults: Vec::new(),
                category_defaults: Vec::new(),
                global_default: crate::policy::FallbackEffect::Confirm,
            },
            rule_states: Vec::new(),
        };
        table.insert(String::from("rules"), store_format::serialize_rules_section(&empty_rules)?);
        table.insert(
            String::from("decision"),
            decision_section_value(
                WorkspaceTrustDecision::Untrusted,
                TerminalExecutionGrant::None,
                now,
            ),
        );
        table.insert(String::from("mcp"), crate::mcp_trust::empty_section_value()?);
        Ok((true, (rule_count, mcp_count)))
    })
}

/// Workspace reference policy for one launch, fail closed: only an explicit
/// `Trusted` decision allows workspace-layer references to resolve.
pub(crate) fn workspace_secret_policy(workspace_root: &Path) -> WorkspaceRefPolicy {
    let Ok(store) = WorkspaceTrustStore::default_for(workspace_root) else {
        return WorkspaceRefPolicy::Deny;
    };
    store_policy(&store)
}

/// Decision-store variant of [`workspace_secret_policy`] used by callers that
/// already hold a store (including App test injection).
pub(crate) fn store_policy(store: &WorkspaceTrustStore) -> WorkspaceRefPolicy {
    match store.decision() {
        Ok(Some(WorkspaceTrustDecision::Trusted)) => WorkspaceRefPolicy::Resolve,
        _ => WorkspaceRefPolicy::Deny,
    }
}

/// Whether the canonical workspace containing `path` carries an explicit
/// `trusted` decision. Missing, malformed, or unsafe decisions fail closed.
pub(crate) fn workspace_path_is_trusted(path: &Path) -> bool {
    let Ok(root) = crate::workspace_root::resolve_workspace_root(path) else {
        return false;
    };
    workspace_root_is_trusted(&root)
}

/// [`workspace_path_is_trusted`] for an already-resolved canonical root.
pub(crate) fn workspace_root_is_trusted(root: &Path) -> bool {
    WorkspaceTrustStore::default_for(root).ok().and_then(|store| store.decision().ok().flatten())
        == Some(WorkspaceTrustDecision::Trusted)
}

/// [`workspace_path_is_trusted`] anchored on an optional file path, falling
/// back to the process working directory. Used by runtime/plugin overrides
/// that have no explicit workspace handle.
pub(crate) fn runtime_workspace_trusted(path: Option<&Path>) -> bool {
    let anchor = path
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    workspace_path_is_trusted(&anchor)
}

// ── Paths and document I/O ───────────────────────────────────────────────────

fn parse_legacy_decision_document(
    bytes: &[u8],
    expected: WorkspaceIdentity,
) -> Result<WorkspaceTrustRecord, TrustStoreError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| TrustStoreError::ParseFailure("workspace trust file is not UTF-8".into()))?;
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid workspace trust TOML: {error}"))
    })?;
    let table = value.as_table().ok_or_else(|| {
        TrustStoreError::ParseFailure("workspace trust document must be a table".into())
    })?;
    for key in table.keys() {
        if !["schema_version", "workspace", "trust"].contains(&key.as_str()) {
            return Err(TrustStoreError::ValidationFailure(format!(
                "unknown workspace trust field: {key}"
            )));
        }
    }
    let version = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing schema_version".into()))?;
    if !(1..=WORKSPACE_TRUST_SCHEMA_VERSION as i64).contains(&version) {
        return Err(TrustStoreError::UnsupportedSchemaVersion(version.max(0) as u64));
    }
    let workspace_table = table
        .get("workspace")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [workspace] table".into()))?;
    if workspace_table.len() != 1 || !workspace_table.contains_key("identity") {
        return Err(TrustStoreError::ValidationFailure(
            "[workspace] must contain exactly identity".into(),
        ));
    }
    let identity_text =
        workspace_table.get("identity").and_then(toml::Value::as_str).ok_or_else(|| {
            TrustStoreError::ValidationFailure("workspace.identity must be a string".into())
        })?;
    let identity = WorkspaceIdentity::parse(identity_text).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("invalid workspace identity: {error}"))
    })?;
    if identity != expected {
        return Err(TrustStoreError::IdentityMismatch);
    }
    let trust_table = table
        .get("trust")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [trust] table".into()))?;
    let expected_fields: &[&str] = if version == 1 {
        &["decision", "decided_at"]
    } else {
        &["decision", "decided_at", "terminal_execution"]
    };
    if trust_table.len() != expected_fields.len()
        || !expected_fields.iter().all(|field| trust_table.contains_key(*field))
    {
        return Err(TrustStoreError::ValidationFailure(format!(
            "[trust] must contain exactly {}",
            expected_fields.join(", ")
        )));
    }
    let decision_text =
        trust_table.get("decision").and_then(toml::Value::as_str).ok_or_else(|| {
            TrustStoreError::ValidationFailure("trust.decision must be a string".into())
        })?;
    let decision = WorkspaceTrustDecision::parse(decision_text).ok_or_else(|| {
        TrustStoreError::ValidationFailure("trust.decision must be trusted or untrusted".into())
    })?;
    let decided_at =
        trust_table.get("decided_at").and_then(toml::Value::as_str).ok_or_else(|| {
            TrustStoreError::ValidationFailure("trust.decided_at must be a string".into())
        })?;
    if decided_at.is_empty() || decided_at.len() > 64 || decided_at.chars().any(char::is_control) {
        return Err(TrustStoreError::ValidationFailure(
            "trust.decided_at must be bounded and control-free".into(),
        ));
    }
    let terminal_execution = match version {
        1 => TerminalExecutionGrant::None,
        2 => {
            if trust_table.get("terminal_execution").and_then(toml::Value::as_bool) == Some(true) {
                TerminalExecutionGrant::Simple
            } else {
                TerminalExecutionGrant::None
            }
        }
        _ => {
            let raw = trust_table
                .get("terminal_execution")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    TrustStoreError::ValidationFailure(
                        "trust.terminal_execution must be a string".into(),
                    )
                })?;
            TerminalExecutionGrant::parse(raw).ok_or_else(|| {
                TrustStoreError::ValidationFailure(
                    "trust.terminal_execution must be none, simple, or unrestricted".into(),
                )
            })?
        }
    };
    let terminal_execution = if decision == WorkspaceTrustDecision::Trusted {
        terminal_execution
    } else {
        TerminalExecutionGrant::None
    };
    Ok(WorkspaceTrustRecord { decision, terminal_execution })
}

#[cfg(test)]
mod tests {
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
            fs::read_to_string(store.path())
                .unwrap()
                .contains("terminal_execution = \"unrestricted\"")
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
        assert!(error.contains("ee do trust workspace grant"), "{error}");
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
        assert!(
            text.contains("mcp.servers.beta.headers.Authorization -> Bearer secret://beta-token")
        );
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
}
