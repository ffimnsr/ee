//! `impl App`: effective trust-document lifecycle — load the host-local
//! rule store, gate it on the workspace trust decision (including the
//! auto-follow profile rules), cache, and reload it after mutations or when
//! another process changes the unified document.

use crate::policy::store_layout;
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
        // Untrusted workspaces strip every persistent `Allow` rule, including
        // time/use-bounded ones: an untrusted repository must never inherit
        // prompt-free authority from a stale or bounded document.
        document.rules.retain(|rule| rule.effect() != crate::policy::TrustEffect::Allow);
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

    pub(crate) fn effective_trust_document(
        &self,
        workspace: WorkspaceIdentity,
    ) -> std::sync::Arc<TrustStoreDocument> {
        self.refresh_trust_if_changed();
        if self.agents.trust_policy.borrow().is_none() {
            let document = std::sync::Arc::new(
                self.rules_trust_store()
                    .map(|store| {
                        self.gated_trust_document(store.effective_at(self.trust_clock.now()))
                    })
                    .unwrap_or_else(|| self.empty_trust_document(workspace)),
            );
            self.agents.trust_policy.replace(Some(document));
        }
        self.agents
            .trust_policy
            .borrow()
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(self.empty_trust_document(workspace)))
    }

    /// The single trust-state refresh path. Reloads the gated rules document,
    /// drops the MCP grant snapshot, and rebuilds the host permission broker
    /// so a grant or revoke applies to live connections immediately.
    pub(crate) fn reload_all_trust_state(&self) -> Result<(), TrustStoreError> {
        let store = self.rules_trust_store().ok_or(TrustStoreError::StateDirUnavailable)?;
        let document = self.gated_trust_document(store.load_at(self.trust_clock.now())?);
        let generation = store_layout::document_generation(store.path())?;
        self.agents.trust_policy.replace(Some(std::sync::Arc::new(document)));
        self.agents.trust_generation.replace(generation);
        self.reload_mcp_server_trust();
        self.reload_host_permission_rules();
        Ok(())
    }

    /// Reloads only when the unified document changed on disk since the last
    /// load. Cheap `stat` check; keeps an editor session aligned with grants
    /// made by a concurrent `ee trust ...` command.
    pub(crate) fn refresh_trust_if_changed(&self) {
        let Some(store) = self.rules_trust_store() else {
            return;
        };
        let Ok(generation) = store_layout::document_generation(store.path()) else {
            return;
        };
        if *self.agents.trust_generation.borrow() == generation {
            return;
        }
        if let Err(error) = self.reload_all_trust_state() {
            eprintln!("ee: warning: trust store reload failed; failing closed: {error}");
            self.agents
                .trust_policy
                .replace(Some(std::sync::Arc::new(self.empty_trust_document(*store.workspace()))));
            self.agents.mcp_server_trust.replace(None);
            self.agents.trust_generation.replace(generation);
        }
    }

    pub(crate) fn reload_workspace_trust_store(&self) -> Result<(), TrustStoreError> {
        self.reload_all_trust_state()
    }

    /// Re-evaluates every trust-backed cache when the active workspace (repo)
    /// changed. Mid-session switches never block; an undecided workspace gets
    /// a visible banner and `/trust grant` remains available.
    pub(crate) fn refresh_workspace_trust_context_if_changed(&mut self) {
        let root = self.current_workspace_root();
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        if self.agents.trust_workspace_root.borrow().as_ref() == Some(&root) {
            return;
        }
        // The first evaluation establishes the session workspace; it is not a
        // mid-session switch, so it must not replace the startup trust notice.
        let initial = self.agents.trust_workspace_root.borrow().is_none();
        self.agents.trust_workspace_root.replace(Some(root.clone()));
        // A `[s]ession` grant is scoped to the workspace it was given for.
        // Switching repositories (or restoring a different one) must never
        // carry it across. The first evaluation only establishes the session
        // workspace, so it must not discard a grant already recorded for it.
        if !initial {
            self.agents.session_workspace_trust = None;
        }
        self.agents.trust_policy.replace(None);
        self.agents.trust_generation.replace(None);
        self.agents.mcp_server_trust.replace(None);
        self.agents.launch_failures.clear();
        let trusted = self.workspace_trusted();
        if let Err(error) =
            self.backend.set_workspace_trust(trusted, Some(self.current_workspace_root()))
        {
            eprintln!("ee: warning: workspace trust update failed: {error}");
        }
        if let Err(error) = crate::config::configure_runtime_loader_for_file(
            self.backend.active().path.as_deref(),
            trusted,
        ) {
            eprintln!("ee: warning: runtime grammar trust update failed: {error}");
        }
        if let Err(error) = self.reload_all_trust_state() {
            eprintln!("ee: warning: trust state reload failed after workspace switch: {error}");
        }
        if initial {
            return;
        }
        let notice = if trusted {
            format!("workspace changed: trust loaded for {}", root.display())
        } else {
            format!(
                "workspace changed: no trusted decision for {}; grants, secrets, plugins, and \
                 repo-defined servers stay blocked. Run /trust grant",
                root.display()
            )
        };
        self.backend.status_message = Some(notice.clone());
        self.agents.startup_trust_notice = Some(notice);
    }
}
