//! Evidence-gated stop control for changed turns.
//!
//! [`crate::completion::derive_completion`] already derives a terminal state
//! from tool-observed evidence, and [`crate::final_response::FinalResponse`]
//! exposes it as `can_finish`. The loop, however, used to return `EndTurn`
//! whenever the model signalled completion. [`StopGate`] installs that check at
//! the completion call site.
//!
//! Gate scope is deliberately narrow:
//!
//! - answer-only turns (no successful write-class execution) bypass the gate;
//! - verified evidence allows the stop;
//! - missing or failing evidence may run a bounded repair turn, then blocks;
//! - model prose is never evidence.
//!
//! The gate is deterministic and replay-safe: it reads only the execution log
//! and its own repair counter.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::completion::{
    CompletionEvidence, CompletionEvidenceItem, CompletionReport, CompletionRequirements,
    CompletionState, derive_completion,
};
use crate::evidence_classification::{
    TerminalWaitObservation, command_is_validation, is_diagnostics_log_entry,
    is_diff_review_log_entry, is_interactive_pty_tool_name, is_terminal_create_tool,
    is_terminal_wait_tool, is_validation_tool_name, terminal_command, terminal_created_id,
    terminal_wait_id, terminal_wait_observation, validation_command_for_entry,
};
use crate::final_response::{
    ChangedFile, ValidationEvidence, ValidationOutcome, ValidationRecord, changed_files_from_log,
};
use crate::tasks::TaskId;
use crate::tools::ToolExecutionLogEntry;

/// Default bounded repair turns allowed after a blocked completion signal.
pub const DEFAULT_MAX_STOP_GATE_REPAIRS: usize = 1;
/// Cap for configured stop-gate repair turns.
pub const MAX_STOP_GATE_REPAIRS: usize = 4;
/// Maximum characters of blocker text embedded in a repair instruction.
pub const MAX_REPAIR_INSTRUCTION_CHARS: usize = 512;
/// Revision label assigned to loop-observed evidence.
pub const LOOP_EVIDENCE_REVISION: &str = "execution-log";

/// Stop-gate configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StopGateConfig {
    /// Whether changed turns must present verified evidence before stopping.
    pub enabled: bool,
    /// Bounded repair turns attempted before the gate blocks.
    pub max_repairs: usize,
}

impl Default for StopGateConfig {
    fn default() -> Self {
        Self { enabled: true, max_repairs: DEFAULT_MAX_STOP_GATE_REPAIRS }
    }
}

impl StopGateConfig {
    /// Clamps the repair cap to the hard limit.
    #[must_use]
    pub fn bounded(self) -> Self {
        Self { max_repairs: self.max_repairs.min(MAX_STOP_GATE_REPAIRS), ..self }
    }
}

/// Evidence classes the current tool set can actually produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EvidenceCapabilities {
    /// A dedicated diagnostics tool is advertised.
    pub diagnostics: bool,
    /// A dedicated diff-review tool is advertised.
    pub diff_review: bool,
}

impl Default for EvidenceCapabilities {
    fn default() -> Self {
        Self { diagnostics: true, diff_review: true }
    }
}

impl EvidenceCapabilities {
    /// Requirements implied by the advertised tool set.
    #[must_use]
    pub const fn requirements(self) -> CompletionRequirements {
        CompletionRequirements {
            post_write_diagnostics: self.diagnostics,
            final_diff_review: self.diff_review,
        }
    }
}

/// Builds evidence capabilities from advertised tool definitions.
#[must_use]
pub fn evidence_capabilities_for(
    definitions: &[crate::tools::ToolDefinition],
) -> EvidenceCapabilities {
    EvidenceCapabilities {
        diagnostics: definitions.iter().any(|definition| {
            crate::evidence_classification::is_diagnostics_tool_name(&definition.name)
        }),
        diff_review: definitions.iter().any(|definition| {
            crate::evidence_classification::is_diff_review_tool_name(&definition.name)
        }),
    }
}

/// Deterministic stop decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopGateOutcome {
    /// The loop may stop normally.
    Allow,
    /// The loop should run one more bounded iteration with repair guidance.
    Repair,
    /// The loop must stop without claiming success.
    Blocked,
}

impl StopGateOutcome {
    /// Stable lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Repair => "repair",
            Self::Blocked => "blocked",
        }
    }
}

/// Gate decision plus the evidence report that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StopGateDecision {
    /// Selected outcome.
    pub outcome: StopGateOutcome,
    /// Evidence-derived completion report.
    pub report: CompletionReport,
    /// Successful write-class executions observed this turn.
    pub changed_file_count: usize,
    /// Bounded repair instruction for [`StopGateOutcome::Repair`].
    pub repair_instruction: Option<String>,
    /// Why the gate blocked an otherwise allowed stop (plugin veto).
    pub veto_reason: Option<String>,
}

/// Optional plugin/host veto. Returning `true` from the callback blocks a stop
/// the evidence gate would otherwise allow; it never upgrades a blocked stop.
#[derive(Clone)]
pub struct StopVeto(Arc<dyn Fn(&StopGateDecision) -> bool + Send + Sync>);

impl StopVeto {
    /// Wraps a veto callback.
    #[must_use]
    pub fn new(veto: impl Fn(&StopGateDecision) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(veto))
    }

    /// Whether this veto denies `decision`.
    #[must_use]
    pub fn vetoed(&self, decision: &StopGateDecision) -> bool {
        (self.0)(decision)
    }
}

impl std::fmt::Debug for StopVeto {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("StopVeto").finish_non_exhaustive()
    }
}

/// Evidence gate evaluated before the loop returns `EndTurn`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StopGate;

impl StopGate {
    /// Evaluates one completion signal.
    ///
    /// `repairs_used` is the number of bounded repair turns already run for
    /// this turn, and `veto` may only deny an allowed stop.
    #[must_use]
    pub fn evaluate(
        &self,
        config: StopGateConfig,
        task_id: &TaskId,
        log: &[ToolExecutionLogEntry],
        repairs_used: usize,
        veto: Option<&StopVeto>,
    ) -> StopGateDecision {
        self.evaluate_with_capabilities(
            config,
            task_id,
            log,
            repairs_used,
            veto,
            EvidenceCapabilities::default(),
        )
    }

    /// Evaluates completion with the evidence classes the turn can produce.
    #[must_use]
    pub fn evaluate_with_capabilities(
        &self,
        config: StopGateConfig,
        task_id: &TaskId,
        log: &[ToolExecutionLogEntry],
        repairs_used: usize,
        veto: Option<&StopVeto>,
        capabilities: EvidenceCapabilities,
    ) -> StopGateDecision {
        let changed_files = gate_changed_files_from_log(log, task_id);
        if changed_files.is_empty() {
            return StopGateDecision {
                outcome: StopGateOutcome::Allow,
                report: bypassed_report(),
                changed_file_count: 0,
                repair_instruction: None,
                veto_reason: None,
            };
        }
        let mut evidence = completion_evidence_from_log(log, &changed_files);
        evidence.requirements = capabilities.requirements();
        let validation = validation_records_from_log(log);
        let report = derive_completion(&changed_files, &evidence, &validation);
        let changed_file_count = changed_files.len();
        if report.is_verified() {
            let decision = StopGateDecision {
                outcome: StopGateOutcome::Allow,
                report,
                changed_file_count,
                repair_instruction: None,
                veto_reason: None,
            };
            if veto.is_some_and(|veto| veto.vetoed(&decision)) {
                return StopGateDecision {
                    outcome: StopGateOutcome::Blocked,
                    report: CompletionReport {
                        state: CompletionState::Blocked,
                        blocker: Some("plugin stop veto".into()),
                        safe_follow_up: Some(
                            "resolve the vetoing plugin condition before completing".into(),
                        ),
                        evidence_ids: decision.report.evidence_ids.clone(),
                    },
                    changed_file_count,
                    repair_instruction: None,
                    veto_reason: Some("plugin stop veto".into()),
                };
            }
            return decision;
        }
        if config.max_repairs > repairs_used {
            return StopGateDecision {
                outcome: StopGateOutcome::Repair,
                repair_instruction: Some(repair_instruction(&report)),
                report,
                changed_file_count,
                veto_reason: None,
            };
        }
        StopGateDecision {
            outcome: StopGateOutcome::Blocked,
            report,
            changed_file_count,
            repair_instruction: None,
            veto_reason: None,
        }
    }
}

/// Builds loop-observed evidence from successful write-class entries.
#[must_use]
pub fn completion_evidence_from_log(
    log: &[ToolExecutionLogEntry],
    changed_files: &[ChangedFile],
) -> CompletionEvidence {
    let mut evidence = CompletionEvidence::new(LOOP_EVIDENCE_REVISION);
    completion_evidence_into(&mut evidence, log, changed_files);
    evidence
}

/// Builds loop evidence with explicit completion requirements.
#[must_use]
pub fn completion_evidence_from_log_with_requirements(
    log: &[ToolExecutionLogEntry],
    changed_files: &[ChangedFile],
    requirements: CompletionRequirements,
) -> CompletionEvidence {
    let mut evidence = completion_evidence_from_log(log, changed_files);
    evidence.requirements = requirements;
    evidence
}

fn completion_evidence_into(
    evidence: &mut CompletionEvidence,
    log: &[ToolExecutionLogEntry],
    changed_files: &[ChangedFile],
) {
    evidence.record_changed_file_inventory(
        CompletionEvidenceItem::passed(
            "inventory-log",
            "tool execution log",
            LOOP_EVIDENCE_REVISION,
        ),
        changed_files.iter().map(|file| file.path.clone()),
    );
    if let Some(entry) = log.iter().find(|entry| entry.success && is_diagnostics_log_entry(entry)) {
        evidence.record_post_write_diagnostics(CompletionEvidenceItem::passed(
            "diagnostics-log",
            entry.tool_name.clone(),
            LOOP_EVIDENCE_REVISION,
        ));
    }
    if let Some(entry) = log.iter().find(|entry| entry.success && is_diff_review_log_entry(entry)) {
        evidence.record_final_diff_review(CompletionEvidenceItem::passed(
            "diff-log",
            entry.tool_name.clone(),
            LOOP_EVIDENCE_REVISION,
        ));
    }
}

/// Builds selected validation records from loop-observed validation tools.
///
/// A terminal validation command records its outcome when its terminal exits,
/// not when the spawn succeeds: asynchronous `ee_terminal_create` returning an
/// id is not evidence that `cargo test` passed.
#[must_use]
pub fn validation_records_from_log(log: &[ToolExecutionLogEntry]) -> Vec<ValidationRecord> {
    let mut records = Vec::new();
    let mut terminal_commands: HashMap<String, String> = HashMap::new();
    for (index, entry) in log.iter().enumerate() {
        // Interactive PTY sessions produce observation-only output and screen
        // snapshots, never validation evidence, regardless of command text,
        // structured exit state, or tool success.
        if is_interactive_pty_tool_name(&entry.tool_name) {
            continue;
        }
        if is_terminal_create_tool(&entry.tool_name) {
            if entry.success
                && let Some(command) = terminal_command(entry)
                && command_is_validation(&command)
                && let Some(terminal_id) = terminal_created_id(entry)
            {
                terminal_commands.insert(terminal_id, command);
            }
            continue;
        }
        if is_terminal_wait_tool(&entry.tool_name) {
            let Some(terminal_id) = terminal_wait_id(entry) else {
                continue;
            };
            let Some(command) = terminal_commands.get(&terminal_id).cloned() else {
                continue;
            };
            let (outcome, exit_status) = match terminal_wait_observation(entry) {
                TerminalWaitObservation::Running => continue,
                TerminalWaitObservation::Exited(Some(0)) => (ValidationOutcome::Passed, Some(0)),
                TerminalWaitObservation::Exited(code) => (ValidationOutcome::Failed, code),
                TerminalWaitObservation::Failed => (ValidationOutcome::Failed, None),
            };
            terminal_commands.remove(&terminal_id);
            records.push(validation_record_from_log(index, entry, command, outcome, exit_status));
            continue;
        }
        if is_validation_tool_name(&entry.tool_name) {
            let outcome =
                if entry.success { ValidationOutcome::Passed } else { ValidationOutcome::Failed };
            records.push(validation_record_from_log(
                index,
                entry,
                validation_command_for_entry(entry),
                outcome,
                None,
            ));
        }
    }
    records
}

fn validation_record_from_log(
    index: usize,
    entry: &ToolExecutionLogEntry,
    command: String,
    outcome: ValidationOutcome,
    exit_status: Option<i32>,
) -> ValidationRecord {
    let passed = outcome == ValidationOutcome::Passed;
    ValidationRecord::evidence(ValidationEvidence {
        evidence_id: format!("validation-log-{index}"),
        command,
        outcome,
        tool: Some(entry.tool_name.clone()),
        exit_status,
        elapsed_ms: None,
        affected_tests: Vec::new(),
        diagnostics_delta: 0,
        output_truncated: entry.summary.len() > MAX_REPAIR_INSTRUCTION_CHARS,
        skip_reason: None,
        revision: Some(LOOP_EVIDENCE_REVISION.into()),
        selected: true,
        denied: false,
        detail: passed.then(|| entry.summary.clone()),
    })
}

/// Whether the tool name identifies a diagnostics-producing tool.
#[must_use]
pub fn is_diagnostics_tool_name(name: &str) -> bool {
    crate::evidence_classification::is_diagnostics_tool_name(name)
}

/// Whether the tool name identifies a diff-review tool.
#[must_use]
pub fn is_diff_review_tool_name(name: &str) -> bool {
    crate::evidence_classification::is_diff_review_tool_name(name)
}

/// Derives the write inventory used by [`StopGate`]. Concrete file paths come
/// from [`changed_files_from_log`]; successful write-class executions whose
/// arguments carry no `"path"` string (for example patch tools or checkpoint-
/// restored calls whose arguments were redacted for durable persistence) still
/// register an opaque entry so unverified writes cannot silently bypass the gate.
fn gate_changed_files_from_log(
    log: &[ToolExecutionLogEntry],
    task_id: &TaskId,
) -> Vec<ChangedFile> {
    let mut files = changed_files_from_log(log, task_id);
    for entry in log {
        if !entry.success || entry.side_effect_class != Some(crate::tools::SideEffectClass::Write) {
            continue;
        }
        if entry.arguments.get("path").and_then(serde_json::Value::as_str).is_some() {
            continue;
        }
        let placeholder = format!("<write:{}:{}>", entry.tool_name, entry.tool_call_id);
        if files.iter().any(|existing| existing.path == placeholder) {
            continue;
        }
        files.push(ChangedFile { path: placeholder, source_task: Some(task_id.clone()) });
    }
    files
}

fn bypassed_report() -> CompletionReport {
    CompletionReport {
        state: CompletionState::Unverified,
        blocker: None,
        safe_follow_up: None,
        evidence_ids: Vec::new(),
    }
}

fn repair_instruction(report: &CompletionReport) -> String {
    let blocker = report.blocker.as_deref().unwrap_or("completion evidence is missing");
    let follow_up = report
        .safe_follow_up
        .as_deref()
        .unwrap_or("collect the missing tool evidence and report completion again");
    let mut instruction = format!(
        "Completion is blocked: {blocker}. Required next step: {follow_up}. Run the missing diagnostics or validation tools, then report completion again."
    );
    if instruction.chars().count() > MAX_REPAIR_INSTRUCTION_CHARS {
        instruction = instruction.chars().take(MAX_REPAIR_INSTRUCTION_CHARS).collect();
    }
    instruction
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::SideEffectClass;

    fn entry(name: &str, class: SideEffectClass, success: bool) -> ToolExecutionLogEntry {
        ToolExecutionLogEntry {
            tool_call_id: format!("tc-{name}"),
            tool_name: name.into(),
            side_effect_class: Some(class),
            arguments: serde_json::json!({"path": "/work/src/lib.rs"}),
            success,
            summary: "done".into(),
            structured_output: None,
        }
    }

    fn task() -> TaskId {
        TaskId::new("task-1")
    }

    #[test]
    fn answer_only_turn_bypasses_the_gate() {
        let log = vec![entry("read_file", SideEffectClass::Read, true)];
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, None);
        assert_eq!(decision.outcome, StopGateOutcome::Allow);
        assert_eq!(decision.changed_file_count, 0);
    }

    #[test]
    fn changed_turn_without_evidence_requests_bounded_repair() {
        let log = vec![entry("write_file", SideEffectClass::Write, true)];
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, None);
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
        assert!(decision.repair_instruction.expect("instruction").contains("blocked"));
    }

    #[test]
    fn changed_turn_blocks_after_repair_budget() {
        let log = vec![entry("write_file", SideEffectClass::Write, true)];
        let config = StopGateConfig { max_repairs: 1, ..StopGateConfig::default() };
        let decision = StopGate.evaluate(config, &task(), &log, 1, None);
        assert_eq!(decision.outcome, StopGateOutcome::Blocked);
        assert!(decision.report.blocker.is_some());
    }

    #[test]
    fn verified_evidence_allows_the_stop() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            entry("ee_diagnostics", SideEffectClass::Read, true),
            entry("ee_diff", SideEffectClass::Read, true),
            entry("cargo_test", SideEffectClass::Execute, true),
        ];
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, None);
        assert_eq!(decision.outcome, StopGateOutcome::Allow);
        assert!(decision.report.is_verified());
        assert_eq!(decision.changed_file_count, 1);
    }

    #[test]
    fn failed_validation_blocks_and_repairs() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            entry("ee_diagnostics", SideEffectClass::Read, true),
            entry("ee_diff", SideEffectClass::Read, true),
            entry("cargo_test", SideEffectClass::Execute, false),
        ];
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, None);
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
        assert!(decision.report.blocker.expect("blocker").contains("validation failed"));
    }

    #[test]
    fn plugin_veto_blocks_an_allowed_stop() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            entry("ee_diagnostics", SideEffectClass::Read, true),
            entry("ee_diff", SideEffectClass::Read, true),
            entry("cargo_test", SideEffectClass::Execute, true),
        ];
        let veto = StopVeto::new(|_| true);
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, Some(&veto));
        assert_eq!(decision.outcome, StopGateOutcome::Blocked);
        assert_eq!(decision.veto_reason.as_deref(), Some("plugin stop veto"));
    }

    #[test]
    fn veto_never_upgrades_a_mandatory_denial() {
        let log = vec![entry("write_file", SideEffectClass::Write, true)];
        let veto = StopVeto::new(|_| false);
        let config = StopGateConfig { max_repairs: 0, ..StopGateConfig::default() };
        let decision = StopGate.evaluate(config, &task(), &log, 0, Some(&veto));
        assert_eq!(decision.outcome, StopGateOutcome::Blocked);
    }

    #[test]
    fn failed_write_is_not_a_changed_file() {
        let log = vec![entry("write_file", SideEffectClass::Write, false)];
        let decision = StopGate.evaluate(StopGateConfig::default(), &task(), &log, 0, None);
        assert_eq!(decision.outcome, StopGateOutcome::Allow);
    }

    #[test]
    fn standalone_validation_without_editor_evidence_is_allowed() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            entry("cargo_check", SideEffectClass::Execute, true),
        ];
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Allow);
        assert!(decision.report.is_verified());
    }

    fn terminal_create_with_shell_argv() -> ToolExecutionLogEntry {
        let mut create = entry("ee_terminal_create", SideEffectClass::Execute, true);
        create.arguments = serde_json::json!({
            "command": "bash",
            "args": ["-lc", "cd /work && cargo fmt --all -- --check && cargo test --quiet"],
        });
        create.summary = "term-1".into();
        create
    }

    fn terminal_wait_with_exit_code(code: i64) -> ToolExecutionLogEntry {
        let mut wait = entry("ee_terminal_wait_long", SideEffectClass::Read, true);
        wait.arguments = serde_json::json!({ "terminal_id": "term-1", "timeout_ms": 120000 });
        wait.structured_output = Some(serde_json::json!({
            "completed": true,
            "exitStatus": { "exitCode": code },
        }));
        wait
    }

    #[test]
    fn terminal_validation_counts_when_editor_evidence_is_unavailable() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            terminal_create_with_shell_argv(),
            terminal_wait_with_exit_code(0),
        ];
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Allow);
        assert!(decision.report.is_verified());
        let records = validation_records_from_log(&log);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, ValidationOutcome::Passed);
        assert_eq!(records[0].exit_status, Some(0));
        assert!(records[0].command.contains("cargo test --quiet"));
    }

    #[test]
    fn interactive_pty_output_never_counts_as_validation_evidence() {
        let mut open = entry("ee_terminal_open", SideEffectClass::Execute, true);
        open.arguments = serde_json::json!({ "command": "cargo", "args": ["test", "--quiet"] });
        open.summary = "term-pty".into();
        let mut screen = entry("ee_terminal_screen", SideEffectClass::Read, true);
        screen.arguments = serde_json::json!({ "terminal_id": "term-pty" });
        screen.structured_output = Some(serde_json::json!({
            "text": "test result: ok. 1 passed",
            "running": false,
            "exitStatus": { "exitCode": 0 },
        }));
        let mut wait = entry("ee_terminal_wait_activity", SideEffectClass::Read, true);
        wait.arguments = serde_json::json!({ "terminal_id": "term-pty", "timeout_ms": 1000 });
        wait.structured_output = Some(serde_json::json!({
            "activity": "exit",
            "running": false,
            "exitStatus": { "exitCode": 0 },
        }));
        let input = entry("ee_terminal_input", SideEffectClass::Execute, true);
        let log =
            vec![entry("write_file", SideEffectClass::Write, true), open, input, screen, wait];
        assert!(validation_records_from_log(&log).is_empty());
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
        assert!(!decision.report.is_verified());
    }

    #[test]
    fn terminal_spawn_without_wait_is_not_validation_evidence() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            terminal_create_with_shell_argv(),
        ];
        assert!(validation_records_from_log(&log).is_empty());
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
    }

    #[test]
    fn terminal_wait_nonzero_exit_fails_validation() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            terminal_create_with_shell_argv(),
            terminal_wait_with_exit_code(101),
        ];
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
        assert!(decision.report.blocker.expect("blocker").contains("validation failed"));
        let records = validation_records_from_log(&log);
        assert_eq!(records[0].outcome, ValidationOutcome::Failed);
        assert_eq!(records[0].exit_status, Some(101));
    }

    #[test]
    fn builtin_terminal_validation_uses_wait_result() {
        let mut create = entry("create_terminal", SideEffectClass::Execute, true);
        create.arguments = serde_json::json!({ "command": "cargo test --quiet" });
        create.structured_output = Some(serde_json::json!({ "terminal_id": "term-9" }));
        let mut wait = entry("wait_for_terminal_exit", SideEffectClass::Read, true);
        wait.arguments = serde_json::json!({ "terminal_id": "term-9" });
        wait.structured_output = Some(serde_json::json!({ "exitCode": 0 }));
        let log = vec![entry("write_file", SideEffectClass::Write, true), create, wait];
        let records = validation_records_from_log(&log);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, ValidationOutcome::Passed);
    }

    #[test]
    fn advertised_editor_evidence_is_still_required() {
        let log = vec![
            entry("write_file", SideEffectClass::Write, true),
            entry("cargo_check", SideEffectClass::Execute, true),
        ];
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: true, diff_review: true },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
    }

    #[test]
    fn redacted_or_pathless_write_still_triggers_stop_gate() {
        let mut redacted = entry("write_file", SideEffectClass::Write, true);
        redacted.arguments = serde_json::Value::Null;
        let log = vec![redacted.clone()];
        let decision = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &log,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(decision.outcome, StopGateOutcome::Repair);
        assert_eq!(decision.changed_file_count, 1);

        let verified = vec![redacted, entry("cargo_check", SideEffectClass::Execute, true)];
        let allowed = StopGate.evaluate_with_capabilities(
            StopGateConfig::default(),
            &task(),
            &verified,
            0,
            None,
            EvidenceCapabilities { diagnostics: false, diff_review: false },
        );
        assert_eq!(allowed.outcome, StopGateOutcome::Allow);
        assert!(allowed.report.is_verified());
    }
}
