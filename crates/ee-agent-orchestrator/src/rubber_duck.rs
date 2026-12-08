//! Internal contrasting-model rubber-duck execution and root-owned reconciliation.
//!
//! Critic output is untrusted until schema and citation verification succeeds.
//! Only root-owned APIs may resolve findings or create follow-up task nodes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ee_agent_acp_server::{ClientBridge, UpdateSink};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::budget::{BudgetConfig, BudgetTracker};
use crate::completion::CompletionReport;
use crate::config::OrchestratorConfig;
use crate::context_planner::ContextInvalidation;
use crate::critic_observability::{
    CriticBackendIdentity, CriticEvent, CriticEventRecorder, CriticSafeReason, CriticUsage,
    RUBBER_DUCK_PROMPT_VERSION, RUBBER_DUCK_ROUTING_VERSION, finding_counts,
};
use crate::critique::{
    CRITIQUE_REPORT_SCHEMA_VERSION, CritiqueFinding, CritiqueReportVerifier, CritiqueTarget,
    VerifiedCritiqueReport, build_critique_messages,
};
use crate::delegation_quality::{FindingEvidence, ReportEvidence};
use crate::error::OrchestratorError;
use crate::events::{EventRecorder, OrchestratorEvent};
use crate::model::{
    ModelError, ModelFuture, ModelMessage, ModelRequest, ModelResponse, ModelRole, Transcript,
};
use crate::model_registry::{
    ContrastUnavailable, ModelCapability, ModelInfo, ModelRegistry, RUBBER_DUCK_ROLE,
};
use crate::policy::{PolicyEngine, ToolPolicy};
use crate::review_context::{MAX_REVIEW_CONTEXT_BYTES, ReviewContext};
use crate::rubber_duck_config::{RubberDuckBackend, RubberDuckConfig, RubberDuckMode};
pub use crate::rubber_duck_ledger::RubberDuckFindingLedger;
use crate::rubber_duck_ledger::{CachedCritique, RubberDuckCache, RubberDuckCacheKey};
use crate::subagent_roles::{RUBBER_DUCK_MAX_RECURSION_DEPTH, rubber_duck_allows_tool};
use crate::tasks::{TaskGraph, TaskId, TaskStatus, truncate};
use crate::tools::{SideEffectClass, ToolDefinition, ToolExecutor, ToolIntent, ToolRegistry};
use crate::trust::TrustLevel;
use crate::workspace_scope::WorkspaceScope;

/// Critic cache/policy contract version. Increment when request or policy semantics change.
pub const RUBBER_DUCK_POLICY_VERSION: u32 = 1;
/// Maximum cached verified reports per runtime.
pub const MAX_RUBBER_DUCK_CACHE_ENTRIES: usize = 32;
/// Maximum root-owned finding resolution records.
pub const MAX_RUBBER_DUCK_FINDINGS: usize = 256;
/// Maximum per-session call counters retained by one runtime.
pub const MAX_RUBBER_DUCK_SESSION_COUNTERS: usize = 256;
/// Operator-facing error text bound; review output itself is uncapped.
const MAX_CRITIC_ERROR_CHARS: usize = 512;
/// Critic task titles reuse the bounded task-graph title budget.
const MAX_CRITIC_TASK_TITLE_CHARS: usize = 512;
/// Root-owned finding resolution text bound.
const MAX_RESOLUTION_TEXT_CHARS: usize = 512;

/// Complete input for one internal critique.
#[derive(Debug, Clone)]
pub struct RubberDuckRequest {
    pub session_id: String,
    pub parent_task_id: TaskId,
    pub target: CritiqueTarget,
    pub user_goal: String,
    pub active_task_or_plan: String,
    pub active_model_id: String,
    pub user_question: Option<String>,
    pub revision: String,
    pub observed_context: ReviewContext,
    pub observed_evidence: ReportEvidence,
    /// Distinguishes deterministic automatic triggers from explicit manual requests.
    pub automatic: bool,
}

/// Successful verified critique plus root-transcript evidence.
#[derive(Debug, Clone, PartialEq)]
pub struct RubberDuckCompleted {
    pub active_model: ModelInfo,
    pub critic_model: ModelInfo,
    pub report: VerifiedCritiqueReport,
    pub transcript_evidence: ModelMessage,
    pub cached: bool,
}

/// Non-failing reason critique could not run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum RubberDuckUnavailable {
    Disabled,
    AutomaticDisabled,
    ExternalBackendConfigured { agent_id: String },
    CallLimitReached { max_calls: usize },
    CallAccountingCapacityReached { max_sessions: usize },
    Contrast(ContrastUnavailable),
    BudgetDenied { reason: String },
    InvalidRequest { reason: String },
}

/// Typed terminal result of one critic attempt.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RubberDuckOutcome {
    Completed(Box<RubberDuckCompleted>),
    Unavailable(RubberDuckUnavailable),
    Quarantined { reason: String },
    Cancelled,
    Failed { reason: String },
}

/// Root-owned disposition for one verified finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum FindingResolution {
    Accepted { task_id: Option<TaskId> },
    Rejected { reason: String, evidence: Vec<FindingEvidence> },
    Deferred { reason: String },
}

/// One root reconciliation decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingDecision {
    pub key: String,
    pub resolution: FindingResolution,
}

/// Inputs for one root-owned reconciliation transaction.
pub struct RootFindingReconciliation<'a> {
    pub parent: &'a TaskId,
    pub session_id: &'a str,
    pub revision: &'a str,
    pub target: &'a CritiqueTarget,
    pub decisions: &'a [FindingDecision],
    pub root_evidence: &'a ReportEvidence,
}

/// Persistable root-owned finding state; contains no raw model transport output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedCritiqueFinding {
    pub session_id: String,
    pub revision: String,
    pub target: CritiqueTarget,
    pub finding: CritiqueFinding,
    pub resolution: Option<FindingResolution>,
}

/// Tool-execution configuration shared by every internal critic run.
pub(crate) struct RubberDuckExecutionConfig {
    pub(crate) runtime_config: OrchestratorConfig,
    pub(crate) policy: Arc<RwLock<PolicyEngine>>,
}

/// Internal critic service sharing runtime adapters, tools, tasks, budget, and events.
pub struct RubberDuckRunner {
    pub(crate) models: Arc<ModelRegistry>,
    pub(crate) tools: Arc<Mutex<ToolRegistry>>,
    pub(crate) tasks: Arc<Mutex<TaskGraph>>,
    pub(crate) budget: Arc<Mutex<BudgetTracker>>,
    pub(crate) events: EventRecorder,
    pub(crate) cache: Mutex<RubberDuckCache>,
    pub(crate) findings: Mutex<RubberDuckFindingLedger>,
    pub(crate) config: RubberDuckConfig,
    pub(crate) runtime_config: OrchestratorConfig,
    pub(crate) parent_policy: Arc<RwLock<PolicyEngine>>,
    pub(crate) calls_by_session: Mutex<BTreeMap<String, usize>>,
    pub(crate) critic_events: CriticEventRecorder,
}

impl RubberDuckRunner {
    #[cfg(test)]
    pub(crate) fn new(
        models: Arc<ModelRegistry>,
        tools: Arc<Mutex<ToolRegistry>>,
        tasks: Arc<Mutex<TaskGraph>>,
        budget: Arc<Mutex<BudgetTracker>>,
        events: EventRecorder,
    ) -> Self {
        Self::with_config(
            models,
            tools,
            tasks,
            budget,
            events,
            RubberDuckExecutionConfig {
                runtime_config: OrchestratorConfig::default(),
                policy: Arc::new(RwLock::new(PolicyEngine::default())),
            },
            RubberDuckConfig::default(),
        )
        .expect("default rubber-duck config is valid")
    }

    pub(crate) fn with_config(
        models: Arc<ModelRegistry>,
        tools: Arc<Mutex<ToolRegistry>>,
        tasks: Arc<Mutex<TaskGraph>>,
        budget: Arc<Mutex<BudgetTracker>>,
        events: EventRecorder,
        execution: RubberDuckExecutionConfig,
        config: RubberDuckConfig,
    ) -> Result<Self, crate::rubber_duck_config::RubberDuckConfigError> {
        config.validate()?;
        Ok(Self {
            models,
            tools,
            tasks,
            budget,
            events,
            cache: Mutex::new(RubberDuckCache::default()),
            findings: Mutex::new(RubberDuckFindingLedger::default()),
            config,
            runtime_config: execution.runtime_config,
            parent_policy: execution.policy,
            calls_by_session: Mutex::new(BTreeMap::new()),
            critic_events: CriticEventRecorder::default(),
        })
    }

    /// Runs one contrasting-model critique and appends only canonical verified
    /// JSON to root transcript. The critic may execute any number of advertised
    /// read-only tools; raw output and reasoning never cross this API.
    pub async fn run(
        &self,
        request: RubberDuckRequest,
        root_transcript: &mut Transcript,
        sink: &UpdateSink,
        client: &ClientBridge,
        cancel: watch::Receiver<bool>,
    ) -> RubberDuckOutcome {
        if self.config.mode == RubberDuckMode::Off {
            self.emit_critic(CriticEvent::Skipped {
                target: request.target.clone(),
                backend: None,
                reason: CriticSafeReason::Disabled,
                policy_version: RUBBER_DUCK_POLICY_VERSION,
            });
            return RubberDuckOutcome::Unavailable(RubberDuckUnavailable::Disabled);
        }
        if request.automatic && self.config.mode != RubberDuckMode::Automatic {
            self.emit_critic(CriticEvent::Skipped {
                target: request.target.clone(),
                backend: None,
                reason: CriticSafeReason::Disabled,
                policy_version: RUBBER_DUCK_POLICY_VERSION,
            });
            return RubberDuckOutcome::Unavailable(RubberDuckUnavailable::AutomaticDisabled);
        }
        if let Some(RubberDuckBackend::ExternalAgent { agent_id }) = &self.config.backend {
            return RubberDuckOutcome::Unavailable(
                RubberDuckUnavailable::ExternalBackendConfigured { agent_id: agent_id.clone() },
            );
        }
        if let Err(reason) = validate_request(&request, self.config.max_context_bytes) {
            self.emit_critic(CriticEvent::Skipped {
                target: request.target.clone(),
                backend: None,
                reason: CriticSafeReason::InvalidRequest,
                policy_version: RUBBER_DUCK_POLICY_VERSION,
            });
            return RubberDuckOutcome::Unavailable(RubberDuckUnavailable::InvalidRequest {
                reason,
            });
        }
        let required = BTreeSet::from([ModelCapability::ChatCompletion, ModelCapability::Tools]);
        let selected = match &self.config.backend {
            // Both the auto route and the provider-owned internal critic select
            // the model registered with the `rubber_duck` role first.
            Some(RubberDuckBackend::Internal) | None => {
                self.models.select_contrasting(&request.active_model_id, &required)
            }
            Some(RubberDuckBackend::ExternalAgent { .. }) => unreachable!("handled above"),
        };
        let contrast = match selected {
            Ok(contrast) => contrast,
            Err(reason) => {
                self.emit_critic(CriticEvent::Skipped {
                    target: request.target.clone(),
                    backend: None,
                    reason: CriticSafeReason::Unavailable {
                        code: contrast_reason_code(&reason).into(),
                    },
                    policy_version: RUBBER_DUCK_POLICY_VERSION,
                });
                return RubberDuckOutcome::Unavailable(RubberDuckUnavailable::Contrast(reason));
            }
        };
        let cache_key = RubberDuckCacheKey {
            session_id: request.session_id.clone(),
            target: request.target.clone(),
            active_model_id: contrast.active.id.clone(),
            critic_model_id: contrast.selected.id.clone(),
            revision: request.revision.clone(),
            plan_task_fingerprint: request_fingerprint(&request),
            policy_version: RUBBER_DUCK_POLICY_VERSION,
        };
        if let Some(cached) =
            self.cache.lock().expect("rubber-duck cache poisoned").entries.get(&cache_key).cloned()
        {
            self.findings.lock().expect("rubber-duck findings poisoned").record_report(
                &request.session_id,
                &request.revision,
                &cached.report,
            );
            root_transcript.push_unlogged(cached.transcript_evidence.clone());
            return RubberDuckOutcome::Completed(Box::new(RubberDuckCompleted {
                active_model: cached.active_model,
                critic_model: cached.critic_model,
                report: cached.report,
                transcript_evidence: cached.transcript_evidence,
                cached: true,
            }));
        }

        {
            let mut calls = self.calls_by_session.lock().expect("rubber-duck calls poisoned");
            if let Err(reason) =
                reserve_session_call(&mut calls, &request.session_id, self.config.max_calls)
            {
                return RubberDuckOutcome::Unavailable(reason);
            }
        }

        {
            let mut budget = self.budget.lock().expect("budget tracker poisoned");
            if let Err(error) = budget.try_reserve_subagent() {
                return RubberDuckOutcome::Unavailable(RubberDuckUnavailable::BudgetDenied {
                    reason: bounded(&error.to_string(), MAX_CRITIC_ERROR_CHARS),
                });
            }
            budget.emit(&self.events);
        }

        let child = {
            let mut tasks = self.tasks.lock().expect("task graph poisoned");
            let child = match tasks.create_child(
                &request.parent_task_id,
                RUBBER_DUCK_ROLE,
                &truncate(&request.active_task_or_plan, MAX_CRITIC_TASK_TITLE_CHARS),
            ) {
                Ok(child) => child,
                Err(error) => return RubberDuckOutcome::Failed { reason: error.to_string() },
            };
            tasks
                .set_model_id(&child.id, Some(contrast.selected.id.clone()))
                .expect("new critic task exists");
            tasks.transition(&child.id, TaskStatus::Running).expect("pending critic starts");
            child
        };
        self.events.record(OrchestratorEvent::SubagentStarted {
            subagent_id: child.id.to_string(),
            role: RUBBER_DUCK_ROLE.to_string(),
            model_id: Some(contrast.selected.id.clone()),
        });
        let backend = internal_identity(&contrast.selected);
        let started = Instant::now();
        self.emit_critic(CriticEvent::Started {
            target: request.target.clone(),
            backend: backend.clone(),
            policy_version: RUBBER_DUCK_POLICY_VERSION,
        });

        let definitions = self.tools.lock().expect("tool registry poisoned").definitions();
        let visible_tools = critic_tools(&definitions);
        let visible_names =
            visible_tools.iter().map(|tool| tool.name.clone()).collect::<BTreeSet<_>>();
        let critic_budget =
            Arc::new(Mutex::new(BudgetTracker::with_config(critic_budget_config())));
        let executor = ToolExecutor::new(
            self.runtime_config.clone(),
            self.tools.clone(),
            critic_budget.clone(),
            critic_tool_policy(
                visible_names.clone(),
                self.parent_policy.read().expect("policy poisoned").policy().scope.clone(),
            ),
            RUBBER_DUCK_MAX_RECURSION_DEPTH,
            self.events.clone(),
        );
        let mut observed_evidence = request.observed_evidence.clone();
        let mut critic_transcript = Transcript::new();
        for message in build_critique_messages(&request.target, &request.observed_context) {
            critic_transcript.push_unlogged(message);
        }
        for message in guarded_request_messages(&request) {
            critic_transcript.push_unlogged(message);
        }

        let response = loop {
            if *cancel.borrow() {
                return self.cancelled_outcome(&child.id, &request.target, &backend, started);
            }
            if let Err(error) =
                critic_budget.lock().expect("critic budget poisoned").try_reserve_model_call()
            {
                let reason = bounded(&error.to_string(), MAX_CRITIC_ERROR_CHARS);
                self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                return RubberDuckOutcome::Failed { reason };
            }
            let budget_snapshot = critic_budget.lock().expect("critic budget poisoned").snapshot();
            let model_request = ModelRequest::new(
                critic_transcript.request_messages(),
                visible_tools.clone(),
                budget_snapshot,
                child.clone(),
            )
            .with_model_id(Some(contrast.selected.id.clone()));
            let completion = contrast.adapter.complete(model_request, cancel.clone());
            let response = match await_critic_completion(
                completion,
                self.config.timeout,
                cancel.clone(),
            )
            .await
            {
                CriticAwait::Cancelled => {
                    return self.cancelled_outcome(&child.id, &request.target, &backend, started);
                }
                CriticAwait::TimedOut => {
                    let reason = "rubber-duck timeout".to_string();
                    self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                    self.emit_critic(CriticEvent::Failed {
                        target: request.target.clone(),
                        backend: backend.clone(),
                        reason: CriticSafeReason::Timeout,
                        latency_ms: elapsed_ms(started),
                        policy_version: RUBBER_DUCK_POLICY_VERSION,
                    });
                    return RubberDuckOutcome::Failed { reason };
                }
                CriticAwait::Response(result) => match *result {
                    Err(ModelError::Cancelled) => {
                        return self.cancelled_outcome(
                            &child.id,
                            &request.target,
                            &backend,
                            started,
                        );
                    }
                    Err(error) => {
                        let reason = bounded(&error.to_string(), MAX_CRITIC_ERROR_CHARS);
                        self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                        self.emit_critic(CriticEvent::Failed {
                            target: request.target.clone(),
                            backend: backend.clone(),
                            reason: CriticSafeReason::ProviderFailure,
                            latency_ms: elapsed_ms(started),
                            policy_version: RUBBER_DUCK_POLICY_VERSION,
                        });
                        return RubberDuckOutcome::Failed { reason };
                    }
                    Ok(response) => response,
                },
            };
            // Critic execution is deliberately decoupled from root tool/model/
            // output caps; the unbounded critic budget only records usage.
            let output_bytes = response.text.len()
                + response.reasoning.as_ref().map_or(0, |reasoning| reasoning.len());
            let _ = critic_budget.lock().expect("critic budget poisoned").record_model_usage(
                output_bytes,
                response.usage.input_tokens,
                response.usage.output_tokens,
            );
            critic_transcript.push_assistant(&response);
            if response.tool_intents.is_empty() {
                break response;
            }
            if let Some(reason) =
                denied_critic_tool_intent(&response.tool_intents, &definitions, &visible_names)
            {
                self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                self.emit_critic(CriticEvent::Quarantined {
                    target: request.target.clone(),
                    backend: backend.clone(),
                    reason: CriticSafeReason::VerificationFailed,
                    latency_ms: elapsed_ms(started),
                    policy_version: RUBBER_DUCK_POLICY_VERSION,
                });
                return RubberDuckOutcome::Quarantined { reason };
            }
            for intent in &response.tool_intents {
                let result = match executor
                    .execute(
                        intent,
                        sink,
                        client,
                        cancel.clone(),
                        &child,
                        critic_transcript.messages(),
                    )
                    .await
                {
                    Ok(result) => result,
                    Err(OrchestratorError::Cancellation) => {
                        return self.cancelled_outcome(
                            &child.id,
                            &request.target,
                            &backend,
                            started,
                        );
                    }
                    Err(error) => {
                        let reason = bounded(&error.to_string(), MAX_CRITIC_ERROR_CHARS);
                        self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                        return RubberDuckOutcome::Failed { reason };
                    }
                };
                let path = crate::tool_cache::path_argument(&intent.arguments);
                observed_evidence.tools.insert(intent.name.clone());
                if let Some(path) = path.as_deref() {
                    observed_evidence.files.insert(path.to_string());
                }
                critic_transcript.push_tool_result_classified(
                    intent.tool_call_id.clone(),
                    result,
                    &intent.name,
                    SideEffectClass::Read.as_str(),
                    path.as_deref(),
                );
            }
        };

        let verified = match CritiqueReportVerifier.parse_and_accept_for_target(
            &response.text,
            &request.target,
            &observed_evidence,
        ) {
            Ok(verified) => verified,
            Err(error) => {
                let reason = bounded(
                    &format!("rubber-duck critique rejected: {error}"),
                    MAX_CRITIC_ERROR_CHARS,
                );
                self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                self.emit_critic(CriticEvent::Quarantined {
                    target: request.target.clone(),
                    backend: backend.clone(),
                    reason: CriticSafeReason::VerificationFailed,
                    latency_ms: elapsed_ms(started),
                    policy_version: RUBBER_DUCK_POLICY_VERSION,
                });
                return RubberDuckOutcome::Quarantined { reason };
            }
        };
        let canonical = match verified.to_json() {
            Ok(canonical) => canonical,
            Err(error) => {
                let reason = bounded(
                    &format!("verified critique serialization failed: {error}"),
                    MAX_CRITIC_ERROR_CHARS,
                );
                self.finish_task(&child.id, TaskStatus::Failed, Some(&reason), false);
                return RubberDuckOutcome::Failed { reason };
            }
        };
        let transcript_evidence = ModelMessage::text(ModelRole::Subagent, canonical.clone())
            .with_trust(TrustLevel::SubagentSummaryUntrusted)
            .with_metadata([
                ("evidence_kind".into(), "rubber_duck_critique".into()),
                ("schema_version".into(), CRITIQUE_REPORT_SCHEMA_VERSION.to_string()),
                ("revision".into(), request.revision.clone()),
                ("active_model_id".into(), contrast.active.id.clone()),
                ("critic_model_id".into(), contrast.selected.id.clone()),
            ]);
        self.findings.lock().expect("rubber-duck findings poisoned").record_report(
            &request.session_id,
            &request.revision,
            &verified,
        );
        self.finish_task(&child.id, TaskStatus::Completed, Some(&canonical), true);
        self.emit_critic(CriticEvent::Completed {
            target: request.target.clone(),
            backend,
            findings: finding_counts(&verified),
            latency_ms: elapsed_ms(started),
            usage: CriticUsage {
                input_tokens: response.usage.input_tokens,
                output_tokens: response.usage.output_tokens,
                estimated_cost_micros: None,
            },
            policy_version: RUBBER_DUCK_POLICY_VERSION,
        });
        root_transcript.push_unlogged(transcript_evidence.clone());
        self.cache.lock().expect("rubber-duck cache poisoned").insert(
            cache_key,
            CachedCritique {
                active_model: contrast.active.clone(),
                critic_model: contrast.selected.clone(),
                report: verified.clone(),
                transcript_evidence: transcript_evidence.clone(),
            },
        );
        RubberDuckOutcome::Completed(Box::new(RubberDuckCompleted {
            active_model: contrast.active,
            critic_model: contrast.selected,
            report: verified,
            transcript_evidence,
            cached: false,
        }))
    }

    fn cancelled_outcome(
        &self,
        child: &TaskId,
        target: &CritiqueTarget,
        backend: &CriticBackendIdentity,
        started: Instant,
    ) -> RubberDuckOutcome {
        self.finish_task(child, TaskStatus::Cancelled, None, false);
        self.emit_critic(CriticEvent::Cancelled {
            target: target.clone(),
            backend: backend.clone(),
            latency_ms: elapsed_ms(started),
            policy_version: RUBBER_DUCK_POLICY_VERSION,
        });
        RubberDuckOutcome::Cancelled
    }

    /// Root-owned finding snapshot.
    #[must_use]
    pub fn findings(&self) -> RubberDuckFindingLedger {
        self.findings.lock().expect("rubber-duck findings poisoned").clone()
    }

    /// Root-owned reconciliation entrypoint.
    pub fn reconcile(
        &self,
        parent: &TaskId,
        session_id: &str,
        revision: &str,
        target: &CritiqueTarget,
        decisions: &[FindingDecision],
        root_evidence: &ReportEvidence,
    ) -> Result<Vec<TaskId>, OrchestratorError> {
        let mut tasks = self.tasks.lock().expect("task graph poisoned");
        let created = self.findings.lock().expect("rubber-duck findings poisoned").reconcile(
            &mut tasks,
            RootFindingReconciliation {
                parent,
                session_id,
                revision,
                target,
                decisions,
                root_evidence,
            },
        )?;
        drop(tasks);
        for decision in decisions {
            self.emit_critic(CriticEvent::FindingResolution {
                target: target.clone(),
                resolution: (&decision.resolution).into(),
                policy_version: RUBBER_DUCK_POLICY_VERSION,
            });
        }
        Ok(created)
    }

    /// Applies current ledger blocker to completion report.
    pub fn constrain_completion(&self, revision: &str, completion: &mut CompletionReport) {
        let tasks = self.tasks.lock().expect("task graph poisoned");
        self.findings
            .lock()
            .expect("rubber-duck findings poisoned")
            .constrain_completion(&tasks, revision, completion);
    }

    /// Privacy-safe critic events for telemetry and timeline rendering.
    #[must_use]
    pub fn critic_events(&self) -> Vec<CriticEvent> {
        self.critic_events.events()
    }

    /// Invalidates all cached reports for affected session/revision source.
    pub fn invalidate(&self, invalidation: &ContextInvalidation) {
        self.cache.lock().expect("rubber-duck cache poisoned").invalidate(invalidation);
    }

    fn emit_critic(&self, event: CriticEvent) {
        self.critic_events.record(event.clone());
        self.events.record(OrchestratorEvent::Critic(event));
    }

    fn finish_task(
        &self,
        task_id: &TaskId,
        status: TaskStatus,
        summary: Option<&str>,
        success: bool,
    ) {
        let mut tasks = self.tasks.lock().expect("task graph poisoned");
        if let Some(summary) = summary {
            let _ = tasks.set_result_summary(task_id, summary);
        }
        let _ = tasks.transition(task_id, status);
        drop(tasks);
        self.events.record(OrchestratorEvent::SubagentFinished {
            subagent_id: task_id.to_string(),
            success,
        });
    }
}

fn internal_identity(model: &ModelInfo) -> CriticBackendIdentity {
    CriticBackendIdentity::InternalModel {
        provider_id: model.identity.provider_id.clone(),
        model_id: model.identity.model_id.clone(),
        prompt_version: RUBBER_DUCK_PROMPT_VERSION,
        routing_version: RUBBER_DUCK_ROUTING_VERSION,
    }
}

fn contrast_reason_code(reason: &ContrastUnavailable) -> &'static str {
    match reason {
        ContrastUnavailable::UnknownActiveIdentity { .. } => "unknown_active_identity",
        ContrastUnavailable::NoAlternative => "no_alternative",
        ContrastUnavailable::SameFamilyOnly { .. } => "same_family_only",
        ContrastUnavailable::MissingCapability { .. } => "missing_capability",
        ContrastUnavailable::DisabledRoute => "disabled_route",
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn critic_tools(definitions: &[ToolDefinition]) -> Vec<ToolDefinition> {
    definitions.iter().filter(|definition| rubber_duck_allows_tool(definition)).cloned().collect()
}

fn critic_tool_policy(names: BTreeSet<String>, scope: Option<WorkspaceScope>) -> PolicyEngine {
    PolicyEngine::new(ToolPolicy {
        allow_read: true,
        allow_write: false,
        allow_execute: false,
        allow_delegate: false,
        allow_host_approved_side_effects: false,
        max_delegate_depth: 0,
        max_parallel_delegates: 0,
        allowed_side_effect_subclasses: Default::default(),
        owned_terminal_ids: Default::default(),
        scope,
        permission_rules: None,
    })
    .with_allowed_tool_names(names)
}

fn critic_budget_config() -> BudgetConfig {
    BudgetConfig {
        max_iterations: None,
        max_model_calls: None,
        max_tool_calls: None,
        max_subagents: 0,
        max_output_bytes: None,
        max_input_tokens: None,
        max_output_tokens: None,
        deadline: None,
    }
}

fn denied_critic_tool_intent(
    intents: &[ToolIntent],
    definitions: &[ToolDefinition],
    allowed: &BTreeSet<String>,
) -> Option<String> {
    for intent in intents {
        if intent.provider_executed {
            return Some(format!(
                "critic requested provider-executed tool {} outside the read-only contract",
                intent.name
            ));
        }
        let Some(definition) = definitions.iter().find(|entry| entry.name == intent.name) else {
            return Some(format!("critic requested unknown tool {}", intent.name));
        };
        if !allowed.contains(&intent.name) || !rubber_duck_allows_tool(definition) {
            return Some(format!(
                "critic requested unadvertised or non-read-only tool {}",
                intent.name
            ));
        }
    }
    None
}

fn guarded_request_messages(request: &RubberDuckRequest) -> Vec<ModelMessage> {
    let user_goal =
        ModelMessage::text(ModelRole::User, format!("User goal:\n{}", request.user_goal));
    let active = ModelMessage::text(
        ModelRole::User,
        format!("Active root task or plan (untrusted evidence):\n{}", request.active_task_or_plan),
    )
    .with_trust(TrustLevel::ToolOutputUntrusted);
    crate::prompt_injection::prepare_request(&[user_goal, active]).messages
}

fn reserve_session_call(
    calls: &mut BTreeMap<String, usize>,
    session_id: &str,
    max_calls: usize,
) -> Result<(), RubberDuckUnavailable> {
    if !calls.contains_key(session_id) && calls.len() == MAX_RUBBER_DUCK_SESSION_COUNTERS {
        return Err(RubberDuckUnavailable::CallAccountingCapacityReached {
            max_sessions: MAX_RUBBER_DUCK_SESSION_COUNTERS,
        });
    }
    let used = calls.entry(session_id.to_string()).or_default();
    if *used >= max_calls {
        return Err(RubberDuckUnavailable::CallLimitReached { max_calls });
    }
    *used += 1;
    Ok(())
}

fn validate_request(request: &RubberDuckRequest, max_context_bytes: usize) -> Result<(), String> {
    for (label, value) in [
        ("session id", request.session_id.as_str()),
        ("user goal", request.user_goal.as_str()),
        ("active task or plan", request.active_task_or_plan.as_str()),
        ("active model id", request.active_model_id.as_str()),
        ("revision", request.revision.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(format!("{label} must not be empty"));
        }
    }
    match (&request.target, &request.user_question) {
        (CritiqueTarget::UserQuestion { question }, Some(request_question))
            if question == request_question => {}
        (CritiqueTarget::UserQuestion { .. }, _) => {
            return Err("user-question target must match optional user question".into());
        }
        (_, Some(_)) => return Err("user question requires user-question critique target".into()),
        (_, None) => {}
    }
    if request.observed_context.revision.as_deref() != Some(request.revision.as_str()) {
        return Err("observed context revision is missing or stale".into());
    }
    if serde_json::to_vec(&request.observed_context)
        .map_or(true, |value| value.len() > max_context_bytes.min(MAX_REVIEW_CONTEXT_BYTES))
    {
        return Err(format!("observed context exceeds {MAX_REVIEW_CONTEXT_BYTES} bytes"));
    }
    if request
        .observed_evidence
        .files
        .iter()
        .chain(request.observed_evidence.tools.iter())
        .chain(request.observed_evidence.contexts.iter())
        .any(|value| value.trim().is_empty())
    {
        return Err("observed evidence contains an empty identity".into());
    }
    Ok(())
}

pub(crate) fn validate_resolution_text(label: &str, value: &str) -> Result<(), OrchestratorError> {
    if value.trim().is_empty() || value.chars().count() > MAX_RESOLUTION_TEXT_CHARS {
        return Err(OrchestratorError::InvalidState(format!(
            "{label} must contain 1 through {MAX_RESOLUTION_TEXT_CHARS} characters"
        )));
    }
    Ok(())
}

enum CriticAwait {
    Response(Box<Result<ModelResponse, ModelError>>),
    Cancelled,
    TimedOut,
}

async fn await_critic_completion(
    completion: ModelFuture<Result<ModelResponse, ModelError>>,
    timeout: Option<Duration>,
    cancel: watch::Receiver<bool>,
) -> CriticAwait {
    match timeout {
        Some(limit) => tokio::select! {
            _ = cancelled(cancel) => CriticAwait::Cancelled,
            result = completion => CriticAwait::Response(Box::new(result)),
            _ = tokio::time::sleep(limit) => CriticAwait::TimedOut,
        },
        None => tokio::select! {
            _ = cancelled(cancel) => CriticAwait::Cancelled,
            result = completion => CriticAwait::Response(Box::new(result)),
        },
    }
}

fn request_fingerprint(request: &RubberDuckRequest) -> String {
    let payload = serde_json::to_vec(&(
        &request.user_goal,
        &request.active_task_or_plan,
        &request.user_question,
        &request.observed_context.task_state,
    ))
    .expect("rubber-duck fingerprint input serializes");
    format!("{:x}", Sha256::digest(payload))
}

fn bounded(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

async fn cancelled(mut cancel: watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    let _ = cancel.changed().await;
}

#[cfg(test)]
#[path = "rubber_duck_tests.rs"]
mod tests;
