//! Runtime delegation admission: preflight checks plus live write-scope locks.
//!
//! `delegate_task` and command subtasks run through this gate before a child
//! task node or budget reservation exists. Every active child is represented
//! as a [`DelegationProposal`]; new work is assessed together with the active
//! set through [`DelegationPreflight`], so duplicate work keys, overlapping
//! write scopes, depth/count excess, and aggregate token/cost excess fail
//! closed. Accepted write scopes are also locked in a
//! [`WriteScopeConflictDetector`] and released by an RAII lease when the child
//! finishes, fails, is cancelled, or panics.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::OrchestratorConfig;
use crate::delegation_quality::{
    DelegationBudget, DelegationEstimate, DelegationPreflight, DelegationProposal,
    WriteConflictRisk,
};
use crate::error::OrchestratorError;
use crate::subagents::{SubagentId, SubagentRole};
use crate::tools::SideEffectClass;
use crate::workspace_scope::WorkspaceScope;
use crate::write_conflicts::WriteScopeConflictDetector;

const MAX_WORK_KEY_CHARS: usize = 128;
const MAX_WRITE_SCOPE_ITEMS: usize = 64;
const MAX_WRITE_SCOPE_PATH_CHARS: usize = 4_096;

/// Root-provided admission metadata for one `delegate_task` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelegationAdmissionInput {
    pub(crate) work_key: Option<String>,
    pub(crate) write_scope: Vec<PathBuf>,
    pub(crate) expected_information_gain: u32,
    pub(crate) input_tokens: u64,
    pub(crate) output_tokens: u64,
    pub(crate) estimated_cost_microusd: u64,
    pub(crate) write_conflict_risk: WriteConflictRisk,
}

impl Default for DelegationAdmissionInput {
    fn default() -> Self {
        Self {
            work_key: None,
            write_scope: Vec::new(),
            expected_information_gain: 1,
            input_tokens: 0,
            output_tokens: 0,
            estimated_cost_microusd: 0,
            write_conflict_risk: WriteConflictRisk::None,
        }
    }
}

impl DelegationAdmissionInput {
    /// Parses optional preflight metadata from raw `delegate_task` arguments.
    pub(crate) fn parse(arguments: &Map<String, Value>) -> Result<Self, String> {
        let work_key = match arguments.get("work_key") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Err("work_key must not be empty".into());
                }
                if trimmed.chars().count() > MAX_WORK_KEY_CHARS {
                    return Err(format!(
                        "work_key must be at most {MAX_WORK_KEY_CHARS} characters"
                    ));
                }
                Some(trimmed.to_string())
            }
            Some(_) => return Err("work_key must be a string".into()),
        };
        let write_scope = match arguments.get("write_scope") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                if items.len() > MAX_WRITE_SCOPE_ITEMS {
                    return Err(format!(
                        "write_scope may contain at most {MAX_WRITE_SCOPE_ITEMS} paths"
                    ));
                }
                items
                    .iter()
                    .map(|item| {
                        let path =
                            item.as_str().ok_or("write_scope entries must be strings")?.trim();
                        if path.is_empty() {
                            return Err("write_scope paths must not be empty".into());
                        }
                        if path.chars().count() > MAX_WRITE_SCOPE_PATH_CHARS {
                            return Err(format!(
                                "write_scope path exceeds {MAX_WRITE_SCOPE_PATH_CHARS} characters"
                            ));
                        }
                        Ok(PathBuf::from(path))
                    })
                    .collect::<Result<Vec<_>, String>>()?
            }
            Some(_) => return Err("write_scope must be an array of strings".into()),
        };
        let expected_information_gain = match arguments.get("expected_information_gain") {
            None => 1,
            Some(gain) => {
                let raw = gain
                    .as_u64()
                    .ok_or("expected_information_gain must be a non-negative integer")?;
                u32::try_from(raw)
                    .map_err(|_| "expected_information_gain exceeds u32 range".to_string())?
            }
        };
        let input_tokens = optional_u64(arguments, "input_tokens")?;
        let output_tokens = optional_u64(arguments, "output_tokens")?;
        let estimated_cost_microusd = optional_u64(arguments, "estimated_cost_microusd")?;
        let write_conflict_risk = match arguments.get("write_conflict_risk") {
            None => WriteConflictRisk::None,
            Some(risk) => match risk.as_str().ok_or("write_conflict_risk must be a string")? {
                "none" => WriteConflictRisk::None,
                "potential" => WriteConflictRisk::Potential,
                "definite" => WriteConflictRisk::Definite,
                _ => {
                    return Err(
                        "write_conflict_risk must be one of `none`, `potential`, or `definite`"
                            .into(),
                    );
                }
            },
        };
        Ok(Self {
            work_key,
            write_scope,
            expected_information_gain,
            input_tokens,
            output_tokens,
            estimated_cost_microusd,
            write_conflict_risk,
        })
    }
}

fn optional_u64(arguments: &Map<String, Value>, key: &str) -> Result<u64, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => {
            value.as_u64().ok_or_else(|| format!("{key} must be a non-negative integer"))
        }
    }
}

/// JSON schema properties appended to the `delegate_task` tool definition.
pub(crate) fn schema_properties() -> Map<String, Value> {
    json!({
        "work_key": {
            "type": "string",
            "description": "Stable work identity. Concurrent delegations with the same key are rejected as duplicate work."
        },
        "write_scope": {
            "type": "array",
            "items": { "type": "string" },
            "description": "Absolute paths or module directories this child may write. Write-capable roles default to the parent's workspace roots when omitted; overlapping active scopes are rejected."
        },
        "expected_information_gain": {
            "type": "integer",
            "minimum": 0,
            "description": "Expected useful findings; 0 is rejected by preflight."
        },
        "input_tokens": {
            "type": "integer",
            "minimum": 0,
            "description": "Expected child input tokens for aggregate active-fanout budget checks."
        },
        "output_tokens": {
            "type": "integer",
            "minimum": 0,
            "description": "Expected child output tokens for aggregate active-fanout budget checks."
        },
        "estimated_cost_microusd": {
            "type": "integer",
            "minimum": 0,
            "description": "Expected integer micro-USD cost for aggregate active-fanout budget checks."
        },
        "write_conflict_risk": {
            "type": "string",
            "enum": ["none", "potential", "definite"],
            "description": "Root-estimated write conflict risk; `definite` is rejected."
        }
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

/// Active delegation state shared by the manager and RAII leases.
#[derive(Debug)]
pub(crate) struct DelegationAdmission {
    preflight: DelegationPreflight,
    active: Vec<DelegationProposal>,
    write_conflicts: WriteScopeConflictDetector,
    next_id: u64,
}

impl DelegationAdmission {
    /// Builds admission limits from the runtime configuration.
    #[must_use]
    pub(crate) fn new(config: &OrchestratorConfig) -> Self {
        let budget = DelegationBudget {
            max_subagents: config.max_subagents.max(1),
            max_depth: config.max_subagent_depth,
            max_input_tokens: config
                .max_input_tokens
                .map_or(u64::MAX, |value| u64::try_from(value).unwrap_or(u64::MAX)),
            max_output_tokens: config
                .max_output_tokens
                .map_or(u64::MAX, |value| u64::try_from(value).unwrap_or(u64::MAX)),
            max_cost_microusd: u64::MAX,
            min_information_gain: 1,
        };
        Self {
            preflight: DelegationPreflight::new(budget),
            active: Vec::new(),
            write_conflicts: WriteScopeConflictDetector::new(),
            next_id: 0,
        }
    }

    fn release(&mut self, proposal_id: &str) {
        self.active.retain(|proposal| proposal.id != proposal_id);
        self.write_conflicts.release(&SubagentId::new(proposal_id));
    }
}

/// RAII admission lease released when the child run or spawn attempt ends.
#[derive(Debug)]
pub(crate) struct AdmissionLease {
    state: Arc<Mutex<DelegationAdmission>>,
    proposal_id: String,
    write_scope: Vec<PathBuf>,
}

impl AdmissionLease {
    /// Accepted absolute write scope locked for this delegation.
    pub(crate) fn write_scope(&self) -> &[PathBuf] {
        &self.write_scope
    }
}

impl Drop for AdmissionLease {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.release(&self.proposal_id);
    }
}

/// Admits one delegation proposal against the active set and locks its write
/// scope. The returned lease releases both when dropped.
pub(crate) fn admit_proposal(
    state: &Arc<Mutex<DelegationAdmission>>,
    role: &str,
    work_key: String,
    depth: usize,
    write_scope: Vec<PathBuf>,
    estimate: DelegationEstimate,
) -> Result<AdmissionLease, OrchestratorError> {
    let mut admission = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    admission.next_id = admission.next_id.saturating_add(1);
    let proposal_id = format!("delegation-{}", admission.next_id);
    let proposal = DelegationProposal {
        id: proposal_id.clone(),
        role: role.to_string(),
        work_key,
        depth,
        write_scope,
        estimate,
    };
    let mut proposals = admission.active.clone();
    proposals.push(proposal.clone());
    let outcome = admission.preflight.assess(proposals);
    if let Some(rejected) = outcome.rejected.iter().find(|item| item.id == proposal_id) {
        return Err(OrchestratorError::PolicyDenied(format!(
            "delegation preflight rejected: {}",
            rejected.reason
        )));
    }
    if !outcome.accepted.iter().any(|item| item.id == proposal_id) {
        return Err(OrchestratorError::PolicyDenied(
            "delegation preflight rejected new proposal".into(),
        ));
    }
    admission
        .write_conflicts
        .acquire(&SubagentId::new(proposal_id.clone()), proposal.write_scope.clone())?;
    let write_scope = proposal.write_scope.clone();
    admission.active.push(proposal);
    drop(admission);
    Ok(AdmissionLease { state: state.clone(), proposal_id, write_scope })
}

impl super::SubagentManager {
    /// Builds and admits one delegation proposal before child task creation.
    pub(super) fn acquire_delegation_admission(
        &self,
        role: &SubagentRole,
        prompt: &str,
        parent_task_id: &str,
        parent_scope: Option<&WorkspaceScope>,
        depth: usize,
        input: DelegationAdmissionInput,
    ) -> Result<AdmissionLease, OrchestratorError> {
        let work_key =
            input.work_key.unwrap_or_else(|| derived_work_key(&role.name, prompt, parent_task_id));
        let mut write_scope = input.write_scope;
        let allows_write = role.allowed_tool_classes.contains(&SideEffectClass::Write);
        if allows_write
            && write_scope.is_empty()
            && let Some(scope) = parent_scope
        {
            write_scope = scope.allowed_roots.clone();
        }
        let estimate = DelegationEstimate {
            expected_information_gain: input.expected_information_gain,
            input_tokens: input.input_tokens,
            output_tokens: input.output_tokens,
            estimated_cost_microusd: input.estimated_cost_microusd,
            write_conflict_risk: input.write_conflict_risk,
        };
        admit_proposal(&self.admission, &role.name, work_key, depth, write_scope, estimate)
    }
}

fn derived_work_key(role: &str, prompt: &str, parent_task_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(parent_task_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(role.as_bytes());
    hasher.update(b"\0");
    hasher.update(prompt.as_bytes());
    let digest = hasher.finalize();
    let hex = digest.iter().take(12).map(|byte| format!("{byte:02x}")).collect::<String>();
    format!("auto-{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn estimate(input_tokens: u64) -> DelegationEstimate {
        DelegationEstimate {
            expected_information_gain: 1,
            input_tokens,
            output_tokens: 0,
            estimated_cost_microusd: 0,
            write_conflict_risk: WriteConflictRisk::None,
        }
    }

    fn state(config: &OrchestratorConfig) -> Arc<Mutex<DelegationAdmission>> {
        Arc::new(Mutex::new(DelegationAdmission::new(config)))
    }

    #[test]
    fn duplicate_active_work_keys_are_rejected_until_lease_drops() {
        let state = state(&OrchestratorConfig::default());
        let lease =
            admit_proposal(&state, "researcher", "inspect-auth".into(), 1, Vec::new(), estimate(0))
                .expect("first accepted");
        let error =
            admit_proposal(&state, "researcher", "inspect-auth".into(), 1, Vec::new(), estimate(0))
                .expect_err("duplicate rejected");
        assert!(
            matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("duplicate work key"))
        );
        drop(lease);
        admit_proposal(&state, "researcher", "inspect-auth".into(), 1, Vec::new(), estimate(0))
            .expect("reusable after completion");
    }

    #[test]
    fn overlapping_active_write_scopes_are_rejected_until_release() {
        let state = state(&OrchestratorConfig::default());
        let lease = admit_proposal(
            &state,
            "implementer",
            "edit-a".into(),
            1,
            vec![PathBuf::from("/work/src")],
            estimate(0),
        )
        .expect("first scope accepted");
        let error = admit_proposal(
            &state,
            "implementer",
            "edit-b".into(),
            1,
            vec![PathBuf::from("/work/src/lib.rs")],
            estimate(0),
        )
        .expect_err("overlap rejected");
        assert!(
            matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("overlap") || reason.contains("write scope"))
        );
        drop(lease);
        admit_proposal(
            &state,
            "implementer",
            "edit-b".into(),
            1,
            vec![PathBuf::from("/work/src/lib.rs")],
            estimate(0),
        )
        .expect("accepted after release");
    }

    #[test]
    fn relative_write_scope_and_zero_gain_fail_closed() {
        let state = state(&OrchestratorConfig::default());
        let error = admit_proposal(
            &state,
            "implementer",
            "edit-a".into(),
            1,
            vec![PathBuf::from("relative/a.rs")],
            estimate(0),
        )
        .expect_err("relative scope rejected");
        assert!(
            matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("absolute"))
        );

        let mut low_gain = estimate(0);
        low_gain.expected_information_gain = 0;
        let error =
            admit_proposal(&state, "researcher", "low-value".into(), 1, Vec::new(), low_gain)
                .expect_err("zero gain rejected");
        assert!(
            matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("information gain"))
        );
    }

    #[test]
    fn aggregate_active_token_budget_is_enforced() {
        let config =
            OrchestratorConfig { max_input_tokens: Some(100), ..OrchestratorConfig::default() };
        let state = state(&config);
        let _lease =
            admit_proposal(&state, "researcher", "work-a".into(), 1, Vec::new(), estimate(60))
                .expect("first fits");
        let error =
            admit_proposal(&state, "researcher", "work-b".into(), 1, Vec::new(), estimate(50))
                .expect_err("aggregate input budget exceeded");
        assert!(
            matches!(error, OrchestratorError::PolicyDenied(ref reason) if reason.contains("input token budget"))
        );
    }

    #[test]
    fn lease_exposes_accepted_write_scope() {
        let state = state(&OrchestratorConfig::default());
        let lease = admit_proposal(
            &state,
            "implementer",
            "edit-a".into(),
            1,
            vec![PathBuf::from("/work/src")],
            estimate(0),
        )
        .expect("accepted");
        assert_eq!(lease.write_scope(), &[PathBuf::from("/work/src")]);
    }

    #[test]
    fn admission_input_parses_bounded_metadata() {
        let arguments = json!({
            "work_key": "inspect-auth",
            "write_scope": ["/work/a.rs"],
            "expected_information_gain": 2,
            "input_tokens": 10,
            "output_tokens": 20,
            "estimated_cost_microusd": 30,
            "write_conflict_risk": "potential"
        });
        let parsed = DelegationAdmissionInput::parse(arguments.as_object().expect("object"))
            .expect("parses");
        assert_eq!(parsed.work_key.as_deref(), Some("inspect-auth"));
        assert_eq!(parsed.write_scope, vec![PathBuf::from("/work/a.rs")]);
        assert_eq!(parsed.expected_information_gain, 2);
        assert_eq!(parsed.input_tokens, 10);
        assert_eq!(parsed.write_conflict_risk, WriteConflictRisk::Potential);
    }
}
