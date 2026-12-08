//! Root-owned rubber-duck finding ledger and verified-report cache.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::completion::{CompletionReport, CompletionState};
use crate::context_planner::ContextInvalidation;
use crate::critique::{CritiqueSeverity, CritiqueTarget, VerifiedCritiqueReport};
use crate::error::OrchestratorError;
use crate::model::ModelMessage;
use crate::model_registry::ModelInfo;
use crate::rubber_duck::{
    FindingResolution, MAX_RUBBER_DUCK_CACHE_ENTRIES, MAX_RUBBER_DUCK_FINDINGS,
    RecordedCritiqueFinding, RootFindingReconciliation, validate_resolution_text,
};
use crate::tasks::{TaskGraph, TaskId, TaskStatus};

/// Bounded finding ledger used for root reconciliation and completion constraints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RubberDuckFindingLedger {
    findings: Vec<RecordedCritiqueFinding>,
}

impl RubberDuckFindingLedger {
    /// Stable snapshot in report/finding insertion order.
    #[must_use]
    pub fn findings(&self) -> &[RecordedCritiqueFinding] {
        &self.findings
    }

    pub(crate) fn record_report(
        &mut self,
        session_id: &str,
        revision: &str,
        report: &VerifiedCritiqueReport,
    ) {
        for finding in &report.report().findings {
            let exists = self.findings.iter().any(|record| {
                record.session_id == session_id
                    && record.revision == revision
                    && record.target == report.report().target
                    && record.finding.key == finding.key
            });
            if !exists && self.findings.len() < MAX_RUBBER_DUCK_FINDINGS {
                self.findings.push(RecordedCritiqueFinding {
                    session_id: session_id.to_string(),
                    revision: revision.to_string(),
                    target: report.report().target.clone(),
                    finding: finding.clone(),
                    resolution: None,
                });
            }
        }
    }

    /// Applies root decisions. Accepted blocking/non-blocking findings become
    /// child tasks exactly once; critic code never calls this method.
    pub fn reconcile(
        &mut self,
        tasks: &mut TaskGraph,
        request: RootFindingReconciliation<'_>,
    ) -> Result<Vec<TaskId>, OrchestratorError> {
        let mut created = Vec::new();
        for decision in request.decisions {
            let record = self
                .findings
                .iter_mut()
                .find(|record| {
                    record.session_id == request.session_id
                        && record.revision == request.revision
                        && &record.target == request.target
                        && record.finding.key == decision.key
                })
                .ok_or_else(|| {
                    OrchestratorError::InvalidState(format!(
                        "unknown current-revision rubber-duck finding: {}",
                        decision.key
                    ))
                })?;
            match &decision.resolution {
                FindingResolution::Accepted { .. } => {
                    if matches!(
                        record.resolution,
                        Some(FindingResolution::Accepted { task_id: Some(_) })
                    ) {
                        continue;
                    }
                    let task_id = if matches!(
                        record.finding.severity,
                        CritiqueSeverity::Blocking | CritiqueSeverity::NonBlocking
                    ) {
                        let child = tasks.create_child(
                            request.parent,
                            &format!("resolve critic finding {}", record.finding.key),
                            &record.finding.recommended_change,
                        )?;
                        created.push(child.id.clone());
                        Some(child.id)
                    } else {
                        None
                    };
                    record.resolution = Some(FindingResolution::Accepted { task_id });
                }
                FindingResolution::Rejected { reason, evidence } => {
                    validate_resolution_text("rejection reason", reason)?;
                    if evidence.is_empty()
                        || evidence.iter().any(|item| !request.root_evidence.contains(item))
                    {
                        return Err(OrchestratorError::InvalidState(format!(
                            "rejected finding {} requires observed cited evidence",
                            record.finding.key
                        )));
                    }
                    record.resolution = Some(decision.resolution.clone());
                }
                FindingResolution::Deferred { reason } => {
                    validate_resolution_text("deferral reason", reason)?;
                    record.resolution = Some(decision.resolution.clone());
                }
            }
        }
        Ok(created)
    }

    /// Downgrades verified completion while current-revision blocking findings
    /// remain unresolved. Critique never upgrades host validation evidence.
    pub fn constrain_completion(
        &self,
        tasks: &TaskGraph,
        revision: &str,
        completion: &mut CompletionReport,
    ) {
        if completion.state != CompletionState::Verified {
            return;
        }
        let unresolved = self.findings.iter().find(|record| {
            record.revision == revision
                && record.finding.severity == CritiqueSeverity::Blocking
                && !finding_is_resolved(record, tasks)
        });
        if let Some(record) = unresolved {
            completion.state = CompletionState::Blocked;
            completion.blocker = Some(format!(
                "unresolved current-revision rubber-duck finding: {}",
                record.finding.key
            ));
            completion.safe_follow_up = Some(
                "root must reject with observed evidence or accept and complete finding task"
                    .into(),
            );
        }
    }
}

fn finding_is_resolved(record: &RecordedCritiqueFinding, tasks: &TaskGraph) -> bool {
    match &record.resolution {
        Some(FindingResolution::Rejected { .. }) => true,
        Some(FindingResolution::Accepted { task_id: Some(task_id) }) => {
            tasks.get(task_id).is_some_and(|task| task.status == TaskStatus::Completed)
        }
        Some(FindingResolution::Accepted { task_id: None }) => true,
        Some(FindingResolution::Deferred { .. }) | None => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RubberDuckCacheKey {
    pub(crate) session_id: String,
    pub(crate) target: CritiqueTarget,
    pub(crate) active_model_id: String,
    pub(crate) critic_model_id: String,
    pub(crate) revision: String,
    pub(crate) plan_task_fingerprint: String,
    pub(crate) policy_version: u32,
}

#[derive(Clone)]
pub(crate) struct CachedCritique {
    pub(crate) active_model: ModelInfo,
    pub(crate) critic_model: ModelInfo,
    pub(crate) report: VerifiedCritiqueReport,
    pub(crate) transcript_evidence: ModelMessage,
}

#[derive(Default)]
pub(crate) struct RubberDuckCache {
    pub(crate) entries: BTreeMap<RubberDuckCacheKey, CachedCritique>,
}

impl RubberDuckCache {
    pub(crate) fn insert(&mut self, key: RubberDuckCacheKey, value: CachedCritique) {
        self.entries.insert(key, value);
        if self.entries.len() > MAX_RUBBER_DUCK_CACHE_ENTRIES {
            let remove = self.entries.keys().min_by_key(|key| {
                (
                    &key.session_id,
                    &key.revision,
                    &key.active_model_id,
                    &key.critic_model_id,
                    &key.plan_task_fingerprint,
                )
            });
            if let Some(remove) = remove.cloned() {
                self.entries.remove(&remove);
            }
        }
    }

    pub(crate) fn invalidate(&mut self, invalidation: &ContextInvalidation) {
        self.entries.retain(|key, _| key.session_id != invalidation.session_id());
    }
}
