//! Auto-follow authority for a `trusted` workspace decision: the
//! application-owned safe-read bundles and the built-in `ee` manifest that
//! need no explicit grant. Everything here is effective-only — never
//! persisted — and withdraws with the decision through the trust document
//! gate.

use crate::policy::{
    McpServerGrant, McpServerTrust, TrustRule, TrustStoreDocument, WorkspaceIdentity,
};

/// Appends the auto-follow profile rules that no explicit stored rule
/// already covers, so pre-existing grants win over the synthetic ones.
/// Rules are non-expiring and unbudgeted: the untrusted gate drops them
/// automatically.
pub(super) fn append_auto_follow_rules(
    document: &mut TrustStoreDocument,
    workspace: WorkspaceIdentity,
) {
    for rule in crate::policy::auto_follow_rules(workspace) {
        let covered = document.rules.iter().any(|existing| match (&rule, existing) {
            (TrustRule::Profile(rule), TrustRule::Profile(existing)) => {
                existing.profile == rule.profile
            }
            (TrustRule::McpReadProfile(rule), TrustRule::McpReadProfile(existing)) => {
                existing.transport_identity == rule.transport_identity
            }
            _ => false,
        });
        if !covered {
            document.rules.push(rule);
        }
    }
}

/// Synthetic builtin grants for every transport without a stored grant. The
/// policy module owns the definition so CLI status, the pane, and the
/// evaluator all merge the same set.
pub(super) fn builtin_auto_follow_grants(workspace: WorkspaceIdentity) -> Vec<McpServerGrant> {
    crate::policy::builtin_auto_follow_grants(workspace)
}

/// Merges synthetic builtin grants into a loaded trust set for transports
/// that carry no stored grant.
pub(super) fn merge_builtin_auto_follow(
    trust: &McpServerTrust,
    workspace: WorkspaceIdentity,
) -> McpServerTrust {
    crate::policy::merge_builtin_auto_follow(trust, workspace)
}
