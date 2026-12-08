//! `AgentManager` workspace-memory command surface.

use super::*;

impl AgentManager {
    /// Lists bounded active facts from configured primary workspace.
    pub fn workspace_memory_list(
        &self,
        limit: usize,
    ) -> Result<WorkspaceFactsResult, WorkspaceMemoryHostError> {
        self.workspace_memory.list_primary(limit)
    }

    /// Recalls bounded matching facts from configured primary workspace.
    pub fn workspace_memory_recall(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<WorkspaceFactsResult, WorkspaceMemoryHostError> {
        self.workspace_memory.recall_primary(query.into(), limit)
    }

    /// Builds a context pack after bounded workspace-memory recall.
    ///
    /// Every deterministic query is bounded by the context-pack fact cap. Any
    /// recall or DTO validation failure discards the complete recall set.
    #[must_use]
    pub fn build_context_pack_with_workspace_recall(
        &self,
        builder: ContextPackBuilder,
        context: &WorkspaceRecallContext,
    ) -> ContextPack {
        let include_stale = context.freshness_policy
            == ee_agent_orchestrator::WorkspaceRecallFreshnessPolicy::IncludePotentiallyStaleWithWarning;
        build_context_pack_with_workspace_recaller(builder, context, |query, limit| {
            self.workspace_memory.recall_primary_with_stale(query.to_string(), limit, include_stale)
        })
    }

    /// Reads one exact `default` namespace fact from configured primary workspace.
    pub fn workspace_memory_read(
        &self,
        key: impl Into<String>,
    ) -> Result<WorkspaceFact, WorkspaceMemoryHostError> {
        self.workspace_memory.read_primary(key.into())
    }

    /// Stores one explicitly confirmed user assertion in configured primary workspace.
    pub fn workspace_memory_remember_approved(
        &self,
        key: impl Into<String>,
        value: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.remember_primary_approved(key.into(), value.into(), approval)
    }

    /// Stores one explicitly confirmed replacement for an existing exact key.
    pub fn workspace_memory_replace_approved(
        &self,
        key: impl Into<String>,
        value: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.replace_primary_approved(key.into(), value.into(), approval)
    }

    /// Derives narrow host-verified candidates from one immutable turn snapshot.
    pub fn workspace_memory_derive_verified_candidates(
        &self,
        evidence: &TurnEvidence,
    ) -> Result<Vec<WorkspaceVerifiedFactCandidate>, WorkspaceVerifiedFactCandidateError> {
        derive_workspace_verified_fact_candidates(evidence)
    }

    /// Revalidates evidence proof, then stores one explicitly approved candidate.
    pub fn workspace_memory_promote_verified_approved(
        &self,
        candidate: WorkspaceVerifiedFactCandidate,
        evidence: &TurnEvidence,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.promote_verified_primary_approved(candidate, evidence, approval)
    }

    /// Marks revision-bound facts stale after host observes changed source identity.
    pub fn workspace_memory_invalidate_verified_source(
        &self,
        observed: WorkspaceVerifiedSourceIdentity,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.invalidate_verified_source(observed)
    }

    /// Forgets all versions of one explicitly confirmed exact key.
    pub fn workspace_memory_forget_approved(
        &self,
        key: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.forget_primary_approved(key.into(), approval)
    }

    /// Retracts one explicitly confirmed active exact key.
    pub fn workspace_memory_retract_approved(
        &self,
        key: impl Into<String>,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceFactMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.retract_primary_approved(key.into(), approval)
    }

    /// Clears configured primary workspace after explicit frontend confirmation.
    pub fn workspace_memory_clear_approved(
        &self,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.clear_primary_approved(approval)
    }

    /// Applies configured retention to expired and historical records.
    pub fn workspace_memory_prune_approved(
        &self,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.prune_primary_approved(approval)
    }

    /// Exports configured primary workspace after explicit frontend confirmation.
    pub fn workspace_memory_export_approved(
        &self,
        include_values: bool,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryExportDto, WorkspaceMemoryHostError> {
        self.workspace_memory.export_primary_approved(include_values, approval)
    }

    /// Imports a versioned export after explicit frontend confirmation.
    pub fn workspace_memory_import_approved(
        &self,
        export: WorkspaceMemoryExportDto,
        approval: WorkspaceMemoryMutationApproval,
    ) -> Result<WorkspaceMemoryBulkMutationResult, WorkspaceMemoryHostError> {
        self.workspace_memory.import_primary_approved(export, approval)
    }
}
