//! Host-local per-workspace rules store: the `[rules]` section view of the
//! unified trust document (see `store_layout`). Persistent grants live only
//! there: an owner-only TOML file under the platform state directory
//! (`$XDG_STATE_HOME/ee/trust/` on Linux), keyed by the canonical workspace
//! identity digest.  The raw workspace path never
//! appears in the filename or the document.  Repository configuration
//! (`ee.toml`, project/XDG/system config) and agent-provided files can never
//! create effective grants: a copied document or file for a different
//! workspace fails identity validation and loads no rules.
//!
//! On Unix the trust directory is created with mode `0700` and the document
//! and temporary files with mode `0600`; broader modes, symlinks,
//! directories, and non-regular files fail closed.  Non-Unix platforms fail
//! closed until owner-only ACL verification is implemented.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use super::manager::RuleMutation;
use super::rules::validate_rule_id;
use super::{FallbackEffect, TrustCategory, TrustRule, WorkspaceIdentity};
use super::{store_format, store_layout};

#[cfg(test)]
pub(crate) use store_format::TRUST_SCHEMA_VERSION;

fn default_load_time() -> SystemTime {
    #[cfg(test)]
    {
        crate::policy::clock::fixture_now()
    }
    #[cfg(not(test))]
    {
        SystemTime::now()
    }
}

/// Host-local store for one canonical workspace.
#[derive(Debug)]
pub(crate) struct TrustStore {
    path: PathBuf,
    workspace: WorkspaceIdentity,
}

/// One parsed/loadable trust-store document: schema version, hashed
/// workspace identity, the workspace gate, and typed rule arrays.  Runtime
/// usage counters are session-local and never part of the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrustStoreDocument {
    pub(crate) workspace: WorkspaceIdentity,
    pub(crate) workspace_enabled: bool,
    pub(crate) rules: Vec<TrustRule>,
    pub(crate) tool_defaults: Vec<ToolDefaultRule>,
    pub(crate) category_defaults: Vec<CategoryDefaultRule>,
    pub(crate) global_default: FallbackEffect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ToolDefaultRule {
    pub(crate) tool: String,
    pub(crate) effect: FallbackEffect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CategoryDefaultRule {
    pub(crate) category: TrustCategory,
    pub(crate) effect: FallbackEffect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleState {
    pub(crate) rule_id: String,
    pub(crate) enabled: bool,
    pub(crate) created_at: String,
    pub(crate) source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedTrustDocument {
    pub(crate) document: TrustStoreDocument,
    pub(crate) rule_states: Vec<RuleState>,
}

impl ManagedTrustDocument {
    pub(crate) fn state(&self, rule_id: &str) -> Option<&RuleState> {
        self.rule_states.iter().find(|state| state.rule_id == rule_id)
    }
}

/// Typed store failure.  Callers fail closed: any error means no effective
/// rules and a prompt.
#[derive(Debug)]
pub(crate) enum TrustStoreError {
    Io(io::Error),
    StateDirUnavailable,
    /// Document identity does not match the workspace the store is keyed by.
    IdentityMismatch,
    UnsupportedSchemaVersion(u64),
    ParseFailure(String),
    ValidationFailure(String),
    /// Unsafe mode, symlink, directory, or non-regular store path.
    PermissionFailure(PathBuf),
    WriteFailure(io::Error),
    RenameFailure(io::Error),
    /// Another process held the per-document lock past the bounded wait.
    LockFailure(PathBuf),
    /// Owner-only ACL verification unavailable on this platform.
    PlatformAclUnsupported,
}

impl std::fmt::Display for TrustStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustStoreError::Io(error) => write!(formatter, "cannot read trust store ({error})"),
            TrustStoreError::StateDirUnavailable => {
                formatter.write_str("trust state directory unavailable")
            }
            TrustStoreError::IdentityMismatch => formatter.write_str(
                "trust store workspace identity does not match the current workspace",
            ),
            TrustStoreError::UnsupportedSchemaVersion(version) => {
                write!(formatter, "unsupported trust store schema version {version}")
            }
            TrustStoreError::ParseFailure(message) => {
                write!(formatter, "trust store contains invalid TOML ({message})")
            }
            TrustStoreError::ValidationFailure(message) => {
                write!(formatter, "trust store is invalid ({message})")
            }
            TrustStoreError::PermissionFailure(path) => {
                write!(formatter, "unsafe trust store path: {}", path.display())
            }
            TrustStoreError::WriteFailure(error) => {
                write!(formatter, "cannot write trust store ({error})")
            }
            TrustStoreError::RenameFailure(error) => {
                write!(formatter, "cannot replace trust store ({error})")
            }
            TrustStoreError::LockFailure(path) => {
                write!(formatter, "trust store is busy ({})", path.display())
            }
            TrustStoreError::PlatformAclUnsupported => formatter.write_str(
                "persistent trust requires verified owner-only access control, unavailable on this platform",
            ),
        }
    }
}

impl std::error::Error for TrustStoreError {}

impl TrustStore {
    /// Builds the store for `workspace_root` under `base_state_dir` (the
    /// `ee` state directory; the store lives in `<base>/trust/`).
    ///
    /// The workspace root is canonicalized first; the store filename and
    /// document identity derive from the digest of the canonical root bytes.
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

    /// Exact host-local file protected from agent mutation.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn workspace(&self) -> &WorkspaceIdentity {
        &self.workspace
    }

    /// Strict load against the system clock.  A missing store is an empty
    /// document for this workspace; every document-level problem (identity
    /// mismatch, unsupported schema version, malformed structure, unsafe
    /// path) is a typed error.  Invalid rule entries are rejected
    /// individually — unique valid entries continue loading.
    pub(crate) fn load(&self) -> Result<TrustStoreDocument, TrustStoreError> {
        self.load_at(default_load_time())
    }

    /// [`Self::load`] with injected time. Expired rules remain on disk but do
    /// not enter effective policy. Thirty-day/use ceilings apply only to
    /// authority-granting rules; deny may expire arbitrarily far in future.
    pub(crate) fn load_at(&self, now: SystemTime) -> Result<TrustStoreDocument, TrustStoreError> {
        let mut managed = self.load_for_management_at(now)?;
        let disabled = managed
            .rule_states
            .iter()
            .filter(|state| !state.enabled)
            .map(|state| state.rule_id.clone())
            .collect::<BTreeSet<_>>();
        managed
            .document
            .rules
            .retain(|rule| !disabled.contains(rule.id()) && scope_valid(rule, now));
        Ok(managed.document)
    }

    /// Strict unfiltered load for manager UI. Expired, exhausted, and disabled
    /// rules remain visible but never enter effective evaluation.
    pub(crate) fn load_for_management_at(
        &self,
        now: SystemTime,
    ) -> Result<ManagedTrustDocument, TrustStoreError> {
        let section =
            store_layout::load_section(&self.path, &self.workspace, store_layout::Section::Rules)?;
        let Some(section) = section else {
            return Ok(empty_managed(self.workspace));
        };
        let _ = now;
        store_format::parse_managed_section(&section, self.workspace)
    }

    /// Fail-closed effective policy: any load problem yields an empty rule
    /// set with the workspace gate disabled, so every operation prompts.
    pub(crate) fn effective(&self) -> TrustStoreDocument {
        self.effective_at(default_load_time())
    }

    /// [`Self::effective`] with injected time (Phase 6).
    pub(crate) fn effective_at(&self, now: SystemTime) -> TrustStoreDocument {
        self.load_at(now).unwrap_or_else(|_| TrustStoreDocument {
            workspace: self.workspace,
            workspace_enabled: false,
            rules: Vec::new(),
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: FallbackEffect::Confirm,
        })
    }

    /// Atomically persists `document`, refusing documents bound to another
    /// workspace, rules scoped to another workspace, and documents with
    /// duplicate or empty rule ids.
    pub(crate) fn write(&self, document: &TrustStoreDocument) -> Result<(), TrustStoreError> {
        if document.workspace != self.workspace {
            return Err(TrustStoreError::IdentityMismatch);
        }
        let mut seen = BTreeSet::new();
        for rule in &document.rules {
            if rule.scope().workspace != self.workspace {
                return Err(TrustStoreError::IdentityMismatch);
            }
            validate_rule_id(rule.id()).map_err(TrustStoreError::ValidationFailure)?;
            if !seen.insert(rule.id().to_string()) {
                return Err(TrustStoreError::ValidationFailure("duplicate rule id".into()));
            }
        }
        let section = store_format::serialize_rules_section_for(document)?;
        store_format::parse_managed_section(&section, self.workspace)?;
        // A whole-document write is the explicit repair path: corrupt or
        // unmigratable content is replaced by this section, while the other
        // sections are preserved.
        store_layout::save_section(
            &self.path,
            &self.workspace,
            store_layout::Section::Rules,
            section,
        )
    }

    /// Append-or-reuse: a rule whose stable id already exists is not
    /// duplicated; a new id is appended and persisted atomically.
    pub(crate) fn add_rule(&self, rule: TrustRule) -> Result<TrustStoreDocument, TrustStoreError> {
        let rule_id = rule.id().to_string();
        let source = rule
            .template_id()
            .map(|template| format!("template:{template}"))
            .unwrap_or_else(|| "user".into());
        self.update_managed(|managed| {
            if managed.document.rules.iter().any(|existing| existing.id() == rule.id()) {
                return Ok(managed.document.clone());
            }
            managed.document.rules.push(rule.clone());
            managed.rule_states.push(RuleState {
                rule_id: rule_id.clone(),
                enabled: true,
                created_at: store_format::format_system_time(default_load_time()),
                source: source.clone(),
            });
            Ok(managed.document.clone())
        })
    }

    /// Appends a rule that is visible in management surfaces but disabled, so
    /// it grants no authority. Used by the legacy ACP permission import.
    pub(crate) fn add_rule_disabled(
        &self,
        rule: TrustRule,
        source: &str,
        now: SystemTime,
    ) -> Result<TrustStoreDocument, TrustStoreError> {
        let rule_id = rule.id().to_string();
        let source = source.to_string();
        self.update_managed_at(now, move |managed| {
            if managed.document.rules.iter().any(|existing| existing.same_matcher(&rule)) {
                return Ok(managed.document.clone());
            }
            managed.document.rules.push(rule.clone());
            managed.rule_states.push(RuleState {
                rule_id: rule_id.clone(),
                enabled: false,
                created_at: store_format::format_system_time(now),
                source: source.clone(),
            });
            Ok(managed.document.clone())
        })
    }

    pub(crate) fn mutate_rule_at(
        &self,
        rule_id: &str,
        mutation: RuleMutation,
        now: SystemTime,
    ) -> Result<ManagedTrustDocument, TrustStoreError> {
        validate_rule_id(rule_id).map_err(TrustStoreError::ValidationFailure)?;
        let rule_id = rule_id.to_string();
        self.update_managed_at(now, move |managed| {
            let position = managed
                .document
                .rules
                .iter()
                .position(|rule| rule.id() == rule_id)
                .ok_or_else(|| TrustStoreError::ValidationFailure("stale rule id".into()))?;
            match mutation {
                RuleMutation::Revoke => {
                    managed.document.rules.remove(position);
                    managed.rule_states.retain(|state| state.rule_id != rule_id);
                }
                RuleMutation::Disable | RuleMutation::Enable => {
                    let enabled = mutation == RuleMutation::Enable;
                    if let Some(state) =
                        managed.rule_states.iter_mut().find(|state| state.rule_id == rule_id)
                    {
                        state.enabled = enabled;
                    } else {
                        managed.rule_states.push(RuleState {
                            rule_id: rule_id.clone(),
                            enabled,
                            created_at: "unknown".into(),
                            source: "legacy".into(),
                        });
                    }
                }
            }
            Ok(managed.clone())
        })
    }

    pub(crate) fn reset_at(
        &self,
        now: SystemTime,
    ) -> Result<ManagedTrustDocument, TrustStoreError> {
        self.update_managed_at(now, |managed| {
            managed.document.rules.clear();
            managed.document.tool_defaults.clear();
            managed.document.category_defaults.clear();
            managed.document.global_default = FallbackEffect::Confirm;
            managed.rule_states.clear();
            Ok(managed.clone())
        })
    }

    /// One locked read-modify-write of the rules section. `operation` receives
    /// the current managed document and returns the caller's value; the
    /// mutated section is validated and persisted before the lock is released.
    fn update_managed<T>(
        &self,
        operation: impl FnOnce(&mut ManagedTrustDocument) -> Result<T, TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        self.update_managed_at(default_load_time(), operation)
    }

    pub(crate) fn update_managed_at<T>(
        &self,
        now: SystemTime,
        operation: impl FnOnce(&mut ManagedTrustDocument) -> Result<T, TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        let _ = now;
        store_layout::update_section(
            &self.path,
            &self.workspace,
            store_layout::Section::Rules,
            |current| {
                let mut managed = match current {
                    Some(section) => store_format::parse_managed_section(&section, self.workspace)?,
                    None => empty_managed(self.workspace),
                };
                let output = operation(&mut managed)?;
                validate_managed(&managed, self.workspace)?;
                let section = store_format::serialize_rules_section(&managed)?;
                store_format::parse_managed_section(&section, self.workspace)?;
                Ok((section, output))
            },
        )
    }

    /// [`Self::update_managed_at`] with a predicate checked under the same
    /// document lock. Saved-permission writes use this to verify the workspace
    /// is still trusted while holding the lock, closing the check/write race
    /// against a concurrent revoke.
    pub(crate) fn update_managed_checked_at<T>(
        &self,
        now: SystemTime,
        check: impl FnOnce(&toml::Value) -> Result<(), TrustStoreError>,
        operation: impl FnOnce(&mut ManagedTrustDocument) -> Result<T, TrustStoreError>,
    ) -> Result<T, TrustStoreError> {
        let _ = now;
        store_layout::update_section_checked(
            &self.path,
            &self.workspace,
            store_layout::Section::Rules,
            check,
            |current| {
                let mut managed = match current {
                    Some(section) => store_format::parse_managed_section(&section, self.workspace)?,
                    None => empty_managed(self.workspace),
                };
                let output = operation(&mut managed)?;
                validate_managed(&managed, self.workspace)?;
                let section = store_format::serialize_rules_section(&managed)?;
                store_format::parse_managed_section(&section, self.workspace)?;
                Ok((section, output))
            },
        )
    }
}

fn empty_managed(workspace: WorkspaceIdentity) -> ManagedTrustDocument {
    ManagedTrustDocument {
        document: TrustStoreDocument {
            workspace,
            workspace_enabled: false,
            rules: Vec::new(),
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: FallbackEffect::Confirm,
        },
        rule_states: Vec::new(),
    }
}

fn validate_managed(
    managed: &ManagedTrustDocument,
    workspace: WorkspaceIdentity,
) -> Result<(), TrustStoreError> {
    if managed.document.workspace != workspace {
        return Err(TrustStoreError::IdentityMismatch);
    }
    let mut rule_ids = BTreeSet::new();
    for rule in &managed.document.rules {
        if rule.scope().workspace != workspace {
            return Err(TrustStoreError::IdentityMismatch);
        }
        validate_rule_id(rule.id()).map_err(TrustStoreError::ValidationFailure)?;
        if !rule_ids.insert(rule.id()) {
            return Err(TrustStoreError::ValidationFailure("duplicate rule id".into()));
        }
    }
    let mut state_ids = BTreeSet::new();
    for state in &managed.rule_states {
        validate_rule_id(&state.rule_id).map_err(TrustStoreError::ValidationFailure)?;
        if !rule_ids.contains(state.rule_id.as_str()) || !state_ids.insert(state.rule_id.as_str()) {
            return Err(TrustStoreError::ValidationFailure(
                "rule state must reference one unique existing rule".into(),
            ));
        }
    }
    Ok(())
}

fn format_system_time(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Whether one persisted scope is active and safe at `now`.
fn scope_valid(rule: &TrustRule, now: SystemTime) -> bool {
    let scope = rule.scope();
    match scope.expires_at {
        Some(expires) if expires <= now => return false, // past expiry
        Some(expires) if rule.effect() == super::TrustEffect::Allow => {
            let remaining = expires.duration_since(now);
            if remaining.map(|duration| duration > super::rules::MAX_RULE_DURATION).unwrap_or(true)
            {
                return false; // beyond maximum authority-grant duration
            }
        }
        Some(_) => {}
        None => {}
    }
    // An allow rule above the maximum use count must not be honored.
    !(rule.effect() == super::TrustEffect::Allow
        && scope.max_uses.is_some_and(|uses| uses > super::rules::MAX_RULE_MAX_USES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::rules::{CommandRule, MatchMode, RawCommandRule};
    use crate::policy::{TrustEffect, TrustRule};
    use std::time::Duration;

    #[test]
    fn validation_errors_render_flat_friendly_text() {
        let text = TrustStoreError::ValidationFailure(
            "[policy] must contain exactly global_default".into(),
        )
        .to_string();

        assert_eq!(text, "trust store is invalid ([policy] must contain exactly global_default)");
    }

    #[test]
    fn persistent_deny_scope_allows_arbitrary_future_expiry_but_allow_does_not() {
        let now = default_load_time();
        let future = now + Duration::from_secs(365 * 24 * 60 * 60);
        let expiry: chrono::DateTime<chrono::Utc> = future.into();
        let raw = RawCommandRule {
            id: "deny-future".into(),
            effect: TrustEffect::Deny,
            agent: None,
            executable: "git".into(),
            match_mode: MatchMode::ArgvExact,
            argv: vec!["status".into()],
            expires_at: Some(expiry.to_rfc3339()),
            max_uses: None,
        };
        let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/phase9-scope");
        let deny = TrustRule::Command(CommandRule::from_raw(raw.clone(), workspace).unwrap());
        assert!(scope_valid(&deny, now));

        let allow = TrustRule::Command(
            CommandRule::from_raw(
                RawCommandRule {
                    id: "allow-future".into(),
                    effect: TrustEffect::Allow,
                    max_uses: Some(1),
                    ..raw
                },
                workspace,
            )
            .unwrap(),
        );
        assert!(!scope_valid(&allow, now));
    }
}
