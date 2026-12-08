//! Workspace-scoped saved ACP permission ("Always") permits.
//!
//! The legacy global `agent-permissions.json` is imported once as disabled
//! workspace rows, then removed. Active permits live in the unified trust
//! document and are gated by the workspace trust decision.

use std::path::Path;
use std::time::SystemTime;

use ee_agent_host::{
    PermissionEffect, PermissionRule, PermissionRuleError, PermissionRuleset, SavedPermissionStore,
};
use serde::Serialize;

use crate::policy::{
    ACP_PERMISSION_IDENTITY_VERSION, AcpPermissionRule, TrustEffect, TrustRule, TrustRuleScope,
    TrustStore,
};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

/// Host-local saved-ACP store bound to one workspace identity.
#[derive(Debug)]
pub(crate) struct WorkspaceAcpPermissionStore {
    trust: TrustStore,
    decision: WorkspaceTrustStore,
}

impl WorkspaceAcpPermissionStore {
    /// Builds the store under the platform state directory.
    pub(crate) fn default_for(
        workspace_root: &Path,
    ) -> Result<Self, crate::policy::TrustStoreError> {
        Ok(Self {
            trust: TrustStore::default_for(workspace_root)?,
            decision: WorkspaceTrustStore::default_for(workspace_root)?,
        })
    }

    /// Builds the store under an explicit state directory (tests).
    pub(crate) fn at(
        state_dir: &Path,
        workspace_root: &Path,
    ) -> Result<Self, crate::policy::TrustStoreError> {
        Ok(Self {
            trust: TrustStore::at(state_dir, workspace_root)?,
            decision: WorkspaceTrustStore::at(state_dir, workspace_root)?,
        })
    }

    /// The unified trust document path (status surfaces).
    pub(crate) fn trust_store(&self) -> &TrustStore {
        &self.trust
    }

    fn workspace_trusted(&self) -> bool {
        matches!(self.decision.decision().ok().flatten(), Some(WorkspaceTrustDecision::Trusted))
    }

    /// Active saved rules for this workspace. Inert unless the workspace is
    /// trusted; stale identity versions are ignored.
    pub(crate) fn load_rules(&self) -> Result<Vec<PermissionRule>, crate::policy::TrustStoreError> {
        if !self.workspace_trusted() {
            return Ok(Vec::new());
        }
        let document = self.trust.effective_at(SystemTime::now());
        Ok(document
            .rules
            .iter()
            .filter_map(|rule| match rule {
                TrustRule::AcpPermission(rule)
                    if rule.identity_version == ACP_PERMISSION_IDENTITY_VERSION =>
                {
                    Some(PermissionRule {
                        action: rule.action.clone(),
                        resource: rule.resource.clone(),
                        effect: match rule.effect {
                            TrustEffect::Allow => PermissionEffect::Allow,
                            TrustEffect::Deny => PermissionEffect::Deny,
                            TrustEffect::Confirm => PermissionEffect::Ask,
                        },
                        agent: rule.scope.agent.clone(),
                    })
                }
                _ => None,
            })
            .collect())
    }

    /// Persists one saved ACP decision. Requires a trusted workspace;
    /// re-enables a disabled matching row instead of duplicating it.
    pub(crate) fn remember_rule(&self, rule: &PermissionRule) -> Result<(), String> {
        if !matches!(rule.effect, PermissionEffect::Allow | PermissionEffect::Deny) {
            return Err("saved ACP permissions are allow or deny only".to_string());
        }
        if !self.workspace_trusted() {
            return Err(
                "workspace trust is not recorded; run `ee trust workspace grant` first".to_string()
            );
        }
        validate_target("action", &rule.action, 160)?;
        validate_target("resource", &rule.resource, 4096)?;
        let now = SystemTime::now();
        let saved_effect = match rule.effect {
            PermissionEffect::Allow => TrustEffect::Allow,
            PermissionEffect::Deny => TrustEffect::Deny,
            PermissionEffect::Ask => return Ok(()),
        };
        let saved = TrustRule::AcpPermission(AcpPermissionRule {
            id: generate_rule_id(),
            effect: saved_effect,
            scope: TrustRuleScope {
                workspace: *self.trust.workspace(),
                agent: rule.agent.clone(),
                expires_at: None,
                max_uses: None,
            },
            action: rule.action.clone(),
            resource: rule.resource.clone(),
            identity_version: ACP_PERMISSION_IDENTITY_VERSION,
            legacy: false,
            pattern: false,
        });
        self.trust
            .update_managed_checked_at(
                now,
                |value| {
                    if crate::workspace_trust::document_decision_is_trusted(
                        value,
                        *self.trust.workspace(),
                    )? {
                        Ok(())
                    } else {
                        Err(crate::policy::TrustStoreError::ValidationFailure(String::from(
                            "workspace trust is not recorded; run `ee trust workspace grant` first",
                        )))
                    }
                },
                |managed| {
                    let existing = managed.document.rules.iter().find(|existing| {
                        let TrustRule::AcpPermission(existing) = existing.untemplated() else {
                            return false;
                        };
                        existing.effect == saved_effect
                            && existing.action == rule.action
                            && existing.resource == rule.resource
                            && existing.scope.agent == rule.agent
                            && existing.identity_version == ACP_PERMISSION_IDENTITY_VERSION
                    });
                    if let Some(existing) = existing {
                        let id = existing.id().to_string();
                        if managed.state(&id).is_none_or(|state| !state.enabled) {
                            if let Some(state) =
                                managed.rule_states.iter_mut().find(|state| state.rule_id == id)
                            {
                                state.enabled = true;
                            } else {
                                managed.rule_states.push(crate::policy::RuleState {
                                    rule_id: id,
                                    enabled: true,
                                    created_at: "unknown".into(),
                                    source: "legacy".into(),
                                });
                            }
                        }
                        return Ok(());
                    }
                    managed.document.rules.push(saved.clone());
                    managed.rule_states.push(crate::policy::RuleState {
                        rule_id: saved.id().to_string(),
                        enabled: true,
                        created_at: "acp".into(),
                        source: "acp".into(),
                    });
                    Ok(())
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

impl SavedPermissionStore for WorkspaceAcpPermissionStore {
    fn load(&self) -> Result<PermissionRuleset, PermissionRuleError> {
        self.load_rules()
            .map(PermissionRuleset::new)
            .map_err(|error| PermissionRuleError::new(error.to_string()))
    }

    fn remember(&self, rule: &PermissionRule) -> Result<(), PermissionRuleError> {
        self.remember_rule(rule).map_err(PermissionRuleError::new)
    }
}

/// Visible outcome of the one-time legacy import.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LegacyImportOutcome {
    pub(crate) imported: usize,
    pub(crate) notice: Option<String>,
}

/// Imports the legacy global `agent-permissions.json` once as disabled,
/// visible rows, then removes the file. A malformed file is left in place and
/// reports an error instead of granting authority.
pub(crate) fn import_legacy_agent_permissions(
    trust: &TrustStore,
    config_dir: Option<&Path>,
    now: SystemTime,
) -> Result<LegacyImportOutcome, String> {
    let Some(config_dir) = config_dir else {
        return Ok(LegacyImportOutcome { imported: 0, notice: None });
    };
    let path = ee_agent_host::saved_permissions_path(config_dir);
    if !path.exists() {
        return Ok(LegacyImportOutcome { imported: 0, notice: None });
    }
    let saved = ee_agent_host::load_saved_permissions(&path)
        .map_err(|error| format!("legacy agent-permissions.json: {error}"))?;
    let mut imported = 0;
    for rule in saved.rules() {
        if rule.effect != PermissionEffect::Allow {
            continue;
        }
        let candidate = TrustRule::AcpPermission(AcpPermissionRule {
            id: generate_rule_id(),
            effect: TrustEffect::Allow,
            scope: TrustRuleScope {
                workspace: *trust.workspace(),
                agent: rule.agent.clone(),
                expires_at: None,
                max_uses: None,
            },
            action: rule.action.clone(),
            resource: rule.resource.clone(),
            identity_version: ACP_PERMISSION_IDENTITY_VERSION,
            legacy: true,
            pattern: false,
        });
        let managed = trust.load_for_management_at(now).map_err(|error| error.to_string())?;
        if managed.document.rules.iter().any(|existing| existing.same_matcher(&candidate)) {
            continue;
        }
        trust
            .add_rule_disabled(candidate, "legacy-import", now)
            .map_err(|error| error.to_string())?;
        imported += 1;
    }
    std::fs::remove_file(&path)
        .map_err(|error| format!("cannot remove legacy agent-permissions.json: {error}"))?;
    let notice = (imported > 0).then(|| {
        format!(
            "imported {imported} legacy agent-permissions.json rule(s) as disabled; \
             re-approve each in this workspace"
        )
    });
    Ok(LegacyImportOutcome { imported, notice })
}

fn generate_rule_id() -> String {
    format!("acp_permission_{:016x}", rand::random::<u64>())
}

fn validate_target(field: &str, value: &str, max_chars: usize) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{field} contains control characters"));
    }
    if value.chars().count() > max_chars {
        return Err(format!("{field} must be at most {max_chars} characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::RuleMutation;
    use ee_agent_host::{PermissionRuleset, PermissionSideEffect, PermissionTarget};
    use std::fs;

    fn target(action: &str, resource: &str) -> PermissionTarget {
        PermissionTarget {
            action: action.to_string(),
            resource: resource.to_string(),
            side_effect: PermissionSideEffect::Execute,
        }
    }

    fn trusted_store(temp: &tempfile::TempDir, root: &Path) -> WorkspaceAcpPermissionStore {
        let base = temp.path().join("state");
        WorkspaceTrustStore::at(&base, root)
            .expect("decision store")
            .set_decision(WorkspaceTrustDecision::Trusted)
            .expect("trusted");
        WorkspaceAcpPermissionStore::at(&base, root).expect("acp store")
    }

    #[test]
    fn save_requires_trust_and_round_trips_through_revoke_and_reset() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let store = WorkspaceAcpPermissionStore::at(&temp.path().join("state"), &root).unwrap();
        let rule = PermissionRule::new("bash", "cargo test", PermissionEffect::Allow)
            .with_agent("opencode");

        assert!(store.remember_rule(&rule).is_err());
        assert!(store.load_rules().unwrap().is_empty());

        WorkspaceTrustStore::at(&temp.path().join("state"), &root)
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        store.remember_rule(&rule).expect("save on trusted workspace");
        let loaded = store.load_rules().expect("load saved");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].agent.as_deref(), Some("opencode"));

        let managed = store.trust_store().load_for_management_at(SystemTime::now()).unwrap();
        let id = managed.document.rules[0].id().to_string();
        store.trust_store().mutate_rule_at(&id, RuleMutation::Revoke, SystemTime::now()).unwrap();
        assert!(store.load_rules().unwrap().is_empty());

        store.remember_rule(&rule).unwrap();
        store.trust_store().reset_at(SystemTime::now()).unwrap();
        assert!(store.load_rules().unwrap().is_empty());
    }

    #[test]
    fn saved_reject_always_round_trips_as_a_deny_rule() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let store = trusted_store(&temp, &root);
        let rule = PermissionRule::new("bash", "rm -rf build", PermissionEffect::Deny)
            .with_agent("opencode");

        store.remember_rule(&rule).expect("persist reject-always");
        let loaded = store.load_rules().expect("load saved deny");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].effect, PermissionEffect::Deny);
        let rules = PermissionRuleset::new(loaded);
        assert_eq!(
            rules.evaluate_for(Some("opencode"), &target("bash", "rm -rf build")),
            PermissionEffect::Deny
        );
    }

    #[test]
    fn saved_rules_are_workspace_and_agent_scoped() {
        let temp = tempfile::tempdir().unwrap();
        let root_a = temp.path().join("repo-a");
        let root_b = temp.path().join("repo-b");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();
        let state = temp.path().join("state");
        WorkspaceTrustStore::at(&state, &root_a)
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        WorkspaceTrustStore::at(&state, &root_b)
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        let store_a = WorkspaceAcpPermissionStore::at(&state, &root_a).unwrap();
        let store_b = WorkspaceAcpPermissionStore::at(&state, &root_b).unwrap();
        let rule = PermissionRule::new("bash", "cargo test", PermissionEffect::Allow)
            .with_agent("opencode");

        store_a.remember_rule(&rule).unwrap();
        assert_eq!(store_a.load_rules().unwrap().len(), 1);
        assert!(store_b.load_rules().unwrap().is_empty());

        let rules = PermissionRuleset::new(store_a.load_rules().unwrap());
        assert_eq!(
            rules.evaluate_for(Some("opencode"), &target("bash", "cargo test")),
            PermissionEffect::Allow
        );
        assert_eq!(
            rules.evaluate_for(Some("other"), &target("bash", "cargo test")),
            PermissionEffect::Ask
        );
    }

    #[test]
    fn legacy_import_is_disabled_visible_and_reapproval_enables_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let state = temp.path().join("state");
        let config = temp.path().join("config").join("ee");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("agent-permissions.json"),
            r#"{"rules":[{"action":"bash","resource":"cargo test","effect":"allow"}]}"#,
        )
        .unwrap();
        let trust = TrustStore::at(&state, &root).unwrap();

        let outcome =
            import_legacy_agent_permissions(&trust, Some(&config), SystemTime::now()).unwrap();
        assert_eq!(outcome.imported, 1);
        assert!(outcome.notice.is_some());
        assert!(!config.join("agent-permissions.json").exists());

        let managed = trust.load_for_management_at(SystemTime::now()).unwrap();
        let legacy = managed
            .document
            .rules
            .iter()
            .find_map(|rule| match rule {
                TrustRule::AcpPermission(rule) if rule.legacy => Some(rule),
                _ => None,
            })
            .expect("legacy row");
        assert!(managed.state(legacy.id.as_str()).is_some_and(|state| !state.enabled));
        let store = WorkspaceAcpPermissionStore::at(&state, &root).unwrap();
        assert!(store.load_rules().unwrap().is_empty(), "disabled legacy row is inert");

        WorkspaceTrustStore::at(&state, &root)
            .unwrap()
            .set_decision(WorkspaceTrustDecision::Trusted)
            .unwrap();
        store
            .remember_rule(&PermissionRule::new("bash", "cargo test", PermissionEffect::Allow))
            .expect("re-approval enables the legacy row");
        assert_eq!(store.load_rules().unwrap().len(), 1);

        let second =
            import_legacy_agent_permissions(&trust, Some(&config), SystemTime::now()).unwrap();
        assert_eq!(second.imported, 0, "legacy file is imported once");
    }

    #[test]
    fn malformed_legacy_file_stays_in_place_and_grants_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let state = temp.path().join("state");
        let config = temp.path().join("config").join("ee");
        fs::create_dir_all(&config).unwrap();
        let path = config.join("agent-permissions.json");
        fs::write(&path, "not json").unwrap();
        let trust = TrustStore::at(&state, &root).unwrap();

        assert!(import_legacy_agent_permissions(&trust, Some(&config), SystemTime::now()).is_err());
        assert!(path.exists(), "malformed legacy file is preserved for review");
        let store = WorkspaceAcpPermissionStore::at(&state, &root).unwrap();
        assert!(store.load_rules().unwrap().is_empty());
    }

    #[test]
    fn trusted_store_helper_is_used() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let store = trusted_store(&temp, &root);
        assert!(store.load_rules().unwrap().is_empty());
    }
}
