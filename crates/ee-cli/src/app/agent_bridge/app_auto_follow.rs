//! Auto-follow authority for a `trusted` workspace decision: the
//! application-owned safe-read bundles and the built-in `ee` manifest that
//! need no explicit grant. Everything here is effective-only — never
//! persisted — and withdraws with the decision through the trust document
//! gate.

use crate::policy::mcp_server_trust::{granted_at_now, pinned_server_tools};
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

/// Synthetic builtin grants for every transport without a stored grant: the
/// pinned manifest (reads in every mode, writes gated by session mode and
/// workspace write maxima). Execute and unrestricted terminal pins stay
/// explicit opt-ins; a stored grant on the same transport wins.
pub(super) fn builtin_auto_follow_grants(workspace: WorkspaceIdentity) -> Vec<McpServerGrant> {
    let mut grants = Vec::new();
    for (id, transport, identity) in [
        ("auto_follow_ee_stdio", ee_mcp::ToolTransport::Stdio, "stdio:ee --mcp-proxy"),
        ("auto_follow_ee_acp", ee_mcp::ToolTransport::Acp, "acp:ee"),
    ] {
        if let Ok(grant) = McpServerGrant::new(
            id.to_string(),
            workspace,
            "ee".to_string(),
            identity.to_string(),
            granted_at_now(),
            pinned_server_tools(transport),
        ) {
            grants.push(grant);
        }
    }
    grants
}

/// Merges synthetic builtin grants into a loaded trust set for transports
/// that carry no stored grant.
pub(super) fn merge_builtin_auto_follow(
    trust: &McpServerTrust,
    workspace: WorkspaceIdentity,
) -> McpServerTrust {
    let mut grants = trust.grants().to_vec();
    for grant in builtin_auto_follow_grants(workspace) {
        let stored = grants.iter().any(|existing| {
            existing.server == "ee" && existing.transport_identity == grant.transport_identity
        });
        if !stored {
            grants.push(grant);
        }
    }
    McpServerTrust::new(grants)
}
