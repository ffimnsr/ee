//! Shared resolution of provider runtime environment settings.
//!
//! Both built-in provider binaries read the same opt-in knobs. Keeping the
//! parsing here prevents a policy drift where one binary accepts a spelling the
//! other silently ignores. The ee host writes the values from typed
//! `[agents]` / `[agents.approval]` configuration before launch.

use std::path::Path;

use crate::approval_classifier::{ApprovalClassifierConfig, ApprovalClassifierMode};
use crate::workspace_isolation::{WORKTREE_DIR, WorkspaceIsolationConfig};

/// Opt-in git-worktree isolation for write subagents.
pub use ee_agent_protocol::provider_runtime::{
    APPROVAL_CLASSIFIER_ENV, APPROVAL_CLASSIFIER_MODEL_ENV, KEEP_WORKTREES_ENV,
    WORKTREE_ISOLATION_ENV,
};

/// Resolves the session worktree policy from a lookup over the agent's merged
/// environment (process environment plus any trust-gated `.env` values).
#[must_use]
pub fn workspace_isolation_from<F>(
    mut lookup: F,
    session_state_dir: &Path,
) -> WorkspaceIsolationConfig
where
    F: FnMut(&str) -> Option<String>,
{
    WorkspaceIsolationConfig {
        enabled: truthy(lookup(WORKTREE_ISOLATION_ENV)),
        worktree_root: Some(session_state_dir.join(WORKTREE_DIR)),
        keep_worktrees: truthy(lookup(KEEP_WORKTREES_ENV)),
    }
}

/// Resolves the approval-classifier policy from the same lookup.
///
/// Unset or `off` keeps interactive host approval unchanged; an unknown value
/// also stays off (fail closed).
#[must_use]
pub fn approval_classifier_from<F>(mut lookup: F) -> ApprovalClassifierConfig
where
    F: FnMut(&str) -> Option<String>,
{
    let mode = lookup(APPROVAL_CLASSIFIER_ENV)
        .and_then(|value| ApprovalClassifierMode::parse(&value))
        .unwrap_or_default();
    let model_id = lookup(APPROVAL_CLASSIFIER_MODEL_ENV)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    ApprovalClassifierConfig { mode, model_id, ..Default::default() }
}

fn truthy(value: Option<String>) -> bool {
    value.is_some_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;

    fn lookup(entries: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
        let entries = entries
            .iter()
            .map(|(name, value)| (String::from(*name), String::from(*value)))
            .collect::<BTreeMap<_, _>>();
        move |name: &str| entries.get(name).cloned()
    }

    #[test]
    fn worktree_flags_accept_the_documented_spellings() {
        let config = workspace_isolation_from(
            lookup(&[(WORKTREE_ISOLATION_ENV, "YES"), (KEEP_WORKTREES_ENV, "on")]),
            Path::new("/tmp/state"),
        );
        assert!(config.enabled);
        assert!(config.keep_worktrees);
        assert_eq!(config.worktree_root, Some(PathBuf::from("/tmp/state/worktrees")));
    }

    #[test]
    fn unset_and_invalid_values_fail_closed() {
        let config = workspace_isolation_from(lookup(&[]), Path::new("/tmp/state"));
        assert!(!config.enabled);
        assert!(!config.keep_worktrees);

        let classifier = approval_classifier_from(lookup(&[(APPROVAL_CLASSIFIER_ENV, "bogus")]));
        assert_eq!(classifier.mode, ApprovalClassifierMode::Off);
    }

    #[test]
    fn approval_classifier_reads_mode_and_model() {
        let classifier = approval_classifier_from(lookup(&[
            (APPROVAL_CLASSIFIER_ENV, "auto"),
            (APPROVAL_CLASSIFIER_MODEL_ENV, " rubber_duck "),
        ]));
        assert_eq!(classifier.mode, ApprovalClassifierMode::Auto);
        assert_eq!(classifier.model_id.as_deref(), Some("rubber_duck"));
    }
}
