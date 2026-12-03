//! `impl App`: effective trust-document lifecycle — load the host-local
//! rule store, gate it on the workspace trust decision (including the
//! auto-follow profile rules), cache, and reload it after mutations.

use crate::policy::{TrustStoreDocument, TrustStoreError, WorkspaceIdentity};

use super::super::*;

impl App {
    /// Drops always-allow rules (no expiry, no use budget) when the workspace
    /// trust decision is not `trusted`, so revocation fails closed for
    /// existing rules as well as new candidates.
    fn gated_trust_document(&self, mut document: TrustStoreDocument) -> TrustStoreDocument {
        if self.workspace_trusted() {
            // A trusted decision auto-follows the application-owned safe-read
            // profiles: effective-only, never persisted, and dropped by the
            // retain below the moment the decision is not `trusted`.
            document.workspace_enabled = true;
            super::app_auto_follow::append_auto_follow_rules(
                &mut document,
                self.primary_workspace_identity(),
            );
            return document;
        }
        document.rules.retain(|rule| {
            !(rule.effect() == crate::policy::TrustEffect::Allow
                && rule.scope().expires_at.is_none()
                && rule.scope().max_uses.is_none())
        });
        document
    }

    fn empty_trust_document(&self, workspace: WorkspaceIdentity) -> TrustStoreDocument {
        TrustStoreDocument {
            workspace,
            workspace_enabled: false,
            rules: Vec::new(),
            tool_defaults: Vec::new(),
            category_defaults: Vec::new(),
            global_default: crate::policy::FallbackEffect::Confirm,
        }
    }

    pub(super) fn effective_trust_document(
        &self,
        workspace: WorkspaceIdentity,
    ) -> TrustStoreDocument {
        if self.agents.trust_policy.borrow().is_none() {
            let document = self
                .rules_trust_store()
                .map(|store| self.gated_trust_document(store.effective_at(self.trust_clock.now())))
                .unwrap_or_else(|| self.empty_trust_document(workspace));
            self.agents.trust_policy.replace(Some(document));
        }
        self.agents
            .trust_policy
            .borrow()
            .clone()
            .unwrap_or_else(|| self.empty_trust_document(workspace))
    }

    pub(crate) fn reload_workspace_trust_store(&self) -> Result<(), TrustStoreError> {
        let store = self.rules_trust_store().ok_or(TrustStoreError::StateDirUnavailable)?;
        let document = self.gated_trust_document(store.load_at(self.trust_clock.now())?);
        self.agents.trust_policy.replace(Some(document));
        self.reload_mcp_server_trust();
        self.reload_host_permission_rules();
        Ok(())
    }
}
