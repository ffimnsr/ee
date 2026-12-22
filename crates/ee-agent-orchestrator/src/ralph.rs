//! Fresh-context outer Ralph loop over persistent workspace state.
//!
//! Each outer iteration runs a bounded inner turn with an empty conversation
//! transcript (avoiding long-horizon context rot and anchor bias) while keeping
//! protected session memory, tool policy, approval routing, and cumulative
//! budget controls intact. Completion is gated by deterministic verification
//! (either a policy-checked verify command or `StopGate`-verified evidence),
//! never by model prose alone, and bounded by `max_iterations`, cumulative
//! budget caps, cancellation, and a no-progress stall breaker.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_acp_server::{ClientBridge, PromptContext, PromptResult, UpdateSink};
use ee_agent_protocol::{ContentBlock, SessionId, SessionUpdate, StopReason, TextContent};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::completion::CompletionState;
use crate::config::DEFAULT_TERMINAL_TIMEOUT;
use crate::error::OrchestratorError;
use crate::events::OrchestratorEvent;
use crate::final_response::FinalResponse;
use crate::model::{ModelUsage, prompt_result_with_usage};
use crate::policy::{PolicyContext, PolicyEngine};
use crate::runtime::{
    OrchestratorRuntime, StrategicRecoveryContext, StrategicTurnOutcome, TurnHistory,
};
use crate::sensitive_data::SensitiveDataGuard;
use crate::tools::{SideEffectClass, ToolDefinition};

/// Default outer iteration cap when `/ralph` omits `max=N`.
pub const DEFAULT_RALPH_MAX_ITERATIONS: usize = 5;
/// Hard ceiling for configured outer Ralph iterations.
pub const MAX_RALPH_ITERATIONS: usize = 50;
/// Default consecutive stalled iterations tolerated after an initial failure.
pub const DEFAULT_RALPH_MAX_STALLED: usize = 2;
/// Hard ceiling for consecutive stalled iterations.
pub const MAX_RALPH_STALLED: usize = 10;
/// Maximum redacted bytes retained from one verifier command run.
pub const MAX_RALPH_VERIFY_OUTPUT_BYTES: usize = 4_096;
/// Maximum characters permitted in a completion promise token.
const MAX_PROMISE_TOKEN_CHARS: usize = 64;

/// Configuration for one outer Ralph loop run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RalphConfig {
    /// Original user goal carried into every fresh outer iteration.
    pub goal: String,
    /// Maximum outer iterations (`1..=MAX_RALPH_ITERATIONS`).
    pub max_iterations: usize,
    /// Consecutive stalled/identical non-passing iterations before aborting
    /// (`1..=MAX_RALPH_STALLED`).
    pub max_stalled: usize,
    /// Optional deterministic verification command evaluated after each
    /// iteration (for example `"cargo test --quiet"`).
    pub verify_command: Option<String>,
    /// Optional completion token (`<promise>TOKEN</promise>`) the model must
    /// emit alongside passing verification to finish early.
    pub promise: Option<String>,
    /// Per-run wall-clock timeout for the verifier command.
    pub verify_timeout: Duration,
}

impl RalphConfig {
    /// Creates a Ralph configuration with defaults for `goal`.
    #[must_use]
    pub fn new(goal: impl Into<String>) -> Self {
        Self {
            goal: goal.into(),
            max_iterations: DEFAULT_RALPH_MAX_ITERATIONS,
            max_stalled: DEFAULT_RALPH_MAX_STALLED,
            verify_command: None,
            promise: None,
            verify_timeout: DEFAULT_TERMINAL_TIMEOUT,
        }
    }

    /// Validates bounds and required fields.
    pub fn validate(&self) -> Result<(), String> {
        if self.goal.trim().is_empty() {
            return Err("`/ralph` requires a non-empty goal".to_string());
        }
        if self.max_iterations == 0 || self.max_iterations > MAX_RALPH_ITERATIONS {
            return Err(format!("`max` must be between 1 and {MAX_RALPH_ITERATIONS}"));
        }
        if self.max_stalled == 0 || self.max_stalled > MAX_RALPH_STALLED {
            return Err(format!("`stalled` must be between 1 and {MAX_RALPH_STALLED}"));
        }
        if let Some(command) = &self.verify_command
            && command.trim().is_empty()
        {
            return Err("`verify` command cannot be empty".to_string());
        }
        if let Some(token) = &self.promise {
            validate_promise_token(token)?;
        }
        Ok(())
    }
}

/// Parses `/ralph [max=N] [stalled=N] [verify="<cmd>"] [promise=<TOKEN>] [--] <goal>`.
///
/// Leading recognized `key=value` options are parsed until `--` or the first
/// non-option token, after which the remainder is preserved verbatim as the goal.
pub fn parse_ralph_args(instructions: Option<&str>) -> Result<RalphConfig, String> {
    let raw = instructions.map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        return Err(
            "usage: `/ralph [max=N] [stalled=N] [verify=\"<cmd>\"] [promise=<TOKEN>] <goal>`"
                .to_string(),
        );
    }

    let mut config = RalphConfig::new(String::new());
    let mut rest = raw;

    while !rest.is_empty() {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("--")
            && (after.is_empty() || after.starts_with(char::is_whitespace))
        {
            rest = after.trim_start();
            break;
        }
        let Some((key, value, remaining)) = parse_leading_flag(rest)? else {
            break;
        };
        match key {
            "max" | "max-iterations" => {
                config.max_iterations = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `{key}` value {value:?}; expected integer"))?;
            }
            "stalled" | "max-stalled" => {
                config.max_stalled = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `{key}` value {value:?}; expected integer"))?;
            }
            "verify" => {
                config.verify_command = Some(value);
            }
            "promise" => {
                config.promise = Some(value);
            }
            _ => unreachable!("parse_leading_flag only yields recognized keys"),
        }
        rest = remaining;
    }

    config.goal = rest.trim().to_string();
    config.validate()?;
    Ok(config)
}

fn validate_promise_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.chars().count() > MAX_PROMISE_TOKEN_CHARS {
        return Err(format!("`promise` token must be 1..={MAX_PROMISE_TOKEN_CHARS} characters"));
    }
    if !token.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.')) {
        return Err(
            "`promise` token may contain only ASCII letters, digits, `_`, `-`, `:`, and `.`"
                .to_string(),
        );
    }
    Ok(())
}

/// Parses one recognized leading `key=value` flag (supporting single/double
/// quotes) and returns `(key, unquoted_value, remaining_slice)`.
fn parse_leading_flag(input: &str) -> Result<Option<(&'static str, String, &str)>, String> {
    const KEYS: &[&str] = &["max-iterations", "max-stalled", "max", "stalled", "verify", "promise"];
    let Some(key) = KEYS.iter().copied().find(|candidate| {
        input.strip_prefix(candidate).is_some_and(|after| after.starts_with('='))
    }) else {
        return Ok(None);
    };
    let after_eq = &input[key.len() + 1..];
    if after_eq.is_empty() || after_eq.starts_with(char::is_whitespace) {
        return Err(format!("`{key}` requires a non-empty value"));
    }
    let first = after_eq.as_bytes()[0];
    if first == b'"' || first == b'\'' {
        let quote = first as char;
        let mut value = String::new();
        let mut escaped = false;
        for (idx, ch) in after_eq[1..].char_indices() {
            if escaped {
                value.push(ch);
                escaped = false;
                continue;
            }
            if quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                let consumed = 1 + idx + ch.len_utf8();
                let remaining = &after_eq[consumed..];
                if !remaining.is_empty() && !remaining.starts_with(char::is_whitespace) {
                    return Err(format!("expected whitespace after quoted `{key}` value"));
                }
                return Ok(Some((key, value, remaining)));
            }
            value.push(ch);
        }
        return Err(format!("unterminated quote in `{key}` value"));
    }
    let end = after_eq.find(char::is_whitespace).unwrap_or(after_eq.len());
    let value = after_eq[..end].to_string();
    Ok(Some((key, value, &after_eq[end..])))
}

/// Result of running the outer deterministic verification command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    /// Whether verification passed (exit status 0).
    pub passed: bool,
    /// Process exit code, when available.
    pub exit_code: Option<i32>,
    /// Redacted, byte-bounded output summary (stdout/stderr tail or error).
    pub summary: String,
}

/// Future returned by [`RalphVerifier::verify`].
pub type VerifyFuture<'a> =
    Pin<Box<dyn Future<Output = Result<VerifyOutcome, OrchestratorError>> + Send + 'a>>;

/// Pluggable deterministic verifier for outer Ralph loop iterations.
pub trait RalphVerifier: Send + Sync {
    /// Evaluates `command` after an iteration finishes.
    fn verify<'a>(&'a self, command: &'a str, cancel: watch::Receiver<bool>) -> VerifyFuture<'a>;
}

/// Policy-gated workspace command verifier used by `/ralph verify="..."`.
///
/// Fails closed if the active session [`PolicyEngine`] denies execute tools
/// (for example in `ask` or `plan` read-only modes).
#[derive(Debug, Clone)]
pub struct WorkspaceCommandVerifier {
    workspace: PathBuf,
    timeout: Duration,
    policy: PolicyEngine,
}

impl WorkspaceCommandVerifier {
    /// Creates a policy-gated command verifier rooted at `workspace`.
    #[must_use]
    pub fn new(workspace: PathBuf, timeout: Duration, policy: PolicyEngine) -> Self {
        Self { workspace, timeout, policy }
    }
}

impl RalphVerifier for WorkspaceCommandVerifier {
    fn verify<'a>(&'a self, command: &'a str, cancel: watch::Receiver<bool>) -> VerifyFuture<'a> {
        let workspace = self.workspace.clone();
        let timeout = self.timeout;
        let policy = self.policy.clone();
        let command = command.to_string();
        Box::pin(async move {
            let tool = ToolDefinition::new(
                "ralph_verify",
                "Runs the user-supplied Ralph loop verification command",
            )
            .side_effect_class(SideEffectClass::Execute);
            let decision = policy.check_with_arguments(
                &tool,
                PolicyContext::default(),
                &serde_json::json!({ "command": command }),
            );
            if !decision.allow {
                return Err(OrchestratorError::PolicyDenied(format!(
                    "`/ralph` verify command denied by session policy: {}",
                    decision.reason.as_deref().unwrap_or("execute tools are not allowed")
                )));
            }
            if *cancel.borrow() {
                return Err(OrchestratorError::Cancellation);
            }
            let mut process = build_verify_command(&command);
            process
                .current_dir(&workspace)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let child = process.spawn().map_err(|error| {
                OrchestratorError::InvalidState(format!(
                    "failed to spawn `/ralph` verify command: {error}"
                ))
            })?;
            let mut cancel_rx = cancel.clone();
            let output = tokio::select! {
                biased;
                _ = async {
                    while !*cancel_rx.borrow() {
                        if cancel_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => return Err(OrchestratorError::Cancellation),
                result = tokio::time::timeout(timeout, child.wait_with_output()) => {
                    match result {
                        Ok(Ok(output)) => output,
                        Ok(Err(error)) => {
                            return Ok(VerifyOutcome {
                                passed: false,
                                exit_code: None,
                                summary: format!("verify command I/O error: {error}"),
                            });
                        }
                        Err(_) => {
                            return Ok(VerifyOutcome {
                                passed: false,
                                exit_code: None,
                                summary: format!(
                                    "verify command timed out after {}s",
                                    timeout.as_secs()
                                ),
                            });
                        }
                    }
                }
            };
            let passed = output.status.success();
            let exit_code = output.status.code();
            let combined = combine_bounded_output(&output.stdout, &output.stderr);
            Ok(VerifyOutcome { passed, exit_code, summary: combined })
        })
    }
}

#[cfg(unix)]
fn build_verify_command(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.args(["-c", command]);
    cmd
}

#[cfg(windows)]
fn build_verify_command(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("cmd");
    cmd.args(["/C", command]);
    cmd
}

fn combine_bounded_output(stdout: &[u8], stderr: &[u8]) -> String {
    let guard = SensitiveDataGuard;
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let merged = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.trim().to_string(),
        (true, false) => stderr.trim().to_string(),
        (false, false) => format!("{}\n{}", stdout.trim(), stderr.trim()),
    };
    let redacted = guard.redact(&merged);
    tail_bounded(&redacted, MAX_RALPH_VERIFY_OUTPUT_BYTES)
}

fn tail_bounded(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("...[truncated]\n{}", &text[start..])
}

/// Terminal stop classification for an outer Ralph loop run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RalphStopReason {
    /// Deterministic verification (and any promise gate) passed.
    Verified,
    /// Outer iteration cap reached without passing verification.
    MaxIterations,
    /// Consecutive iterations stalled with no observable progress.
    Stalled,
    /// Cumulative orchestrator budget exhausted.
    BudgetExhausted,
    /// Caller cancelled the session or prompt.
    Cancelled,
}

impl RalphStopReason {
    /// Stable lowercase label for events and summaries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::MaxIterations => "max_iterations",
            Self::Stalled => "stalled",
            Self::BudgetExhausted => "budget_exhausted",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Summary of one completed outer Ralph iteration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RalphIterationSummary {
    /// 1-based outer iteration number.
    pub iteration: usize,
    /// Inner turn stop reason.
    pub stop_reason: StopReason,
    /// Completion state derived from tool evidence.
    pub completion_state: CompletionState,
    /// Files changed during this outer iteration.
    pub changed_files: Vec<String>,
    /// Whether the configured promise token appeared (always `true` if no
    /// promise token was configured).
    pub promise_matched: bool,
    /// Outer verifier result when `verify_command` was configured.
    pub verification: Option<VerifyOutcome>,
    /// Whether this iteration satisfied the outer exit gate.
    pub verified: bool,
    /// Optional concise failure or interruption blocker passed to the next iteration.
    pub blocker: Option<String>,
}

/// Aggregate outcome of an outer Ralph loop run.
#[derive(Debug, Clone)]
pub struct RalphOutcome {
    /// Why the outer loop stopped.
    pub stop_reason: RalphStopReason,
    /// Ordered summaries of executed outer iterations.
    pub iterations: Vec<RalphIterationSummary>,
    /// Last inner turn's structured final response, when at least one inner
    /// turn completed.
    pub final_response: Option<FinalResponse>,
    /// Cumulative token usage across all outer iterations.
    pub usage: ModelUsage,
}

impl RalphOutcome {
    /// Maps this outer loop outcome to an ACP [`PromptResult`].
    #[must_use]
    pub fn into_prompt_result(&self) -> PromptResult {
        let stop = match self.stop_reason {
            RalphStopReason::Verified => StopReason::EndTurn,
            RalphStopReason::Cancelled => StopReason::Cancelled,
            RalphStopReason::MaxIterations
            | RalphStopReason::Stalled
            | RalphStopReason::BudgetExhausted => StopReason::Refusal,
        };
        prompt_result_with_usage(stop, self.usage)
    }

    /// Renders a concise, redacted user-facing report for the loop run.
    #[must_use]
    pub fn render_summary(&self, config: &RalphConfig) -> String {
        let mut lines = vec![format!(
            "`/ralph` stopped: {} after {}/{} iteration(s)",
            self.stop_reason.as_str(),
            self.iterations.len(),
            config.max_iterations
        )];
        if let Some(verify) = &config.verify_command {
            lines.push(format!("verify: `{verify}`"));
        }
        let all_files: BTreeSet<&str> = self
            .iterations
            .iter()
            .flat_map(|iter| iter.changed_files.iter().map(String::as_str))
            .collect();
        if !all_files.is_empty() {
            let list = all_files.into_iter().collect::<Vec<_>>().join(", ");
            lines.push(format!("changed files: {list}"));
        }
        if let Some(last) = self.iterations.last() {
            if let Some(verify) = &last.verification {
                let status = if verify.passed { "passed" } else { "failed" };
                let code =
                    verify.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
                lines.push(format!("last verify: {status} (exit {code})"));
            }
            if let Some(blocker) = &last.blocker
                && !blocker.trim().is_empty()
            {
                lines.push(format!("blocker: {}", blocker.trim()));
            }
        }
        lines.join("\n")
    }
}

/// Inputs for [`run_ralph_loop`].
pub struct RalphRunRequest {
    /// ACP session id.
    pub session_id: SessionId,
    /// Parsed outer-loop configuration.
    pub config: RalphConfig,
    /// Client update sink for streaming per-iteration progress and replies.
    pub sink: UpdateSink,
    /// ACP client bridge shared across iterations.
    pub client: ClientBridge,
    /// Cancellation watch signal observed before and between iterations.
    pub cancel: watch::Receiver<bool>,
    /// Strategic recovery context (prompt bundle, validation workspace, provider).
    pub recovery_context: StrategicRecoveryContext,
    /// Verifier used when `config.verify_command` is set.
    pub verifier: Option<Arc<dyn RalphVerifier>>,
}

/// Executes a bounded fresh-context Ralph outer loop against `runtime`.
pub async fn run_ralph_loop(
    runtime: &Arc<OrchestratorRuntime>,
    request: RalphRunRequest,
) -> Result<RalphOutcome, OrchestratorError> {
    let RalphRunRequest { session_id, config, sink, client, cancel, recovery_context, verifier } =
        request;
    config.validate().map_err(OrchestratorError::InvalidState)?;
    if config.verify_command.is_some() && verifier.is_none() {
        return Err(OrchestratorError::InvalidState(
            "`/ralph` verify command requires a configured verifier".to_string(),
        ));
    }

    let session_str = session_id.to_string();
    let mut iterations: Vec<RalphIterationSummary> = Vec::new();
    let mut cumulative_changed: BTreeSet<String> = BTreeSet::new();
    let mut total_usage = ModelUsage::default();
    let mut last_final_response: Option<FinalResponse> = None;
    let mut last_fingerprint: Option<String> = None;
    let mut last_had_no_changes = false;
    let mut stalled_streak: usize = 0;

    for iteration in 1..=config.max_iterations {
        if *cancel.borrow() {
            return Ok(finish_ralph(
                runtime,
                &session_str,
                RalphStopReason::Cancelled,
                iterations,
                last_final_response,
                total_usage,
            ));
        }

        runtime.record_event(OrchestratorEvent::RalphIterationStarted {
            session_id: session_str.clone(),
            iteration,
            max_iterations: config.max_iterations,
        });
        let _ = sink.agent_message_chunk(
            format!("ralph-iter-{iteration}"),
            format!(
                "[/ralph {iteration}/{}] starting fresh-context iteration\n",
                config.max_iterations
            ),
        );

        let prompt_text =
            build_iteration_prompt(&config, iteration, iterations.last(), &cumulative_changed);
        let iter_ctx = PromptContext::new(
            session_id.clone(),
            vec![ContentBlock::Text(TextContent::new(prompt_text))],
        );

        let assistant_output = Arc::new(Mutex::new(String::new()));
        let captured_output = assistant_output.clone();
        let iter_sink = sink.clone().with_observer(Arc::new(move |update| {
            if let SessionUpdate::AgentMessageChunk(chunk) = update
                && let ContentBlock::Text(text) = &chunk.content
            {
                let is_final = chunk
                    .message_id
                    .as_ref()
                    .is_some_and(|id| id.0.starts_with("ee-final-response-"));
                if !is_final {
                    captured_output
                        .lock()
                        .expect("ralph output capture poisoned")
                        .push_str(&text.text);
                }
            }
        }));

        // Fresh context: always pass empty `TurnHistory` so stale transcript
        // turns cannot accumulate across iterations. Protected `MemoryStore`
        // facts still flow through `OrchestratorRuntime::memory`.
        let turn_outcome = runtime
            .run_turn_strategic_recoverable_with_history(
                iter_ctx,
                iter_sink,
                client.clone(),
                cancel.clone(),
                recovery_context.clone(),
                TurnHistory::default(),
            )
            .await;

        let summary = match turn_outcome {
            Ok(StrategicTurnOutcome::Completed(turn)) => {
                total_usage = accumulate_acp_usage(total_usage, turn.prompt_result.usage.as_ref());
                let changed_files: Vec<String> = turn
                    .final_response
                    .changed_files
                    .iter()
                    .map(|file| file.path.clone())
                    .collect();
                for path in &changed_files {
                    cumulative_changed.insert(path.clone());
                }
                let assistant_text =
                    assistant_output.lock().expect("ralph output capture poisoned").clone();
                let promise_matched = config
                    .promise
                    .as_deref()
                    .is_none_or(|token| contains_promise(&assistant_text, token));
                let verification = if let (Some(command), Some(verifier)) =
                    (config.verify_command.as_deref(), verifier.as_ref())
                {
                    match verifier.verify(command, cancel.clone()).await {
                        Ok(outcome) => Some(outcome),
                        Err(OrchestratorError::Cancellation) => {
                            return Ok(finish_ralph(
                                runtime,
                                &session_str,
                                RalphStopReason::Cancelled,
                                iterations,
                                Some(turn.final_response),
                                total_usage,
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                };

                let verified = evaluate_iteration_verified(
                    turn.prompt_result.stop_reason,
                    &turn.final_response,
                    promise_matched,
                    verification.as_ref(),
                );
                let blocker = build_iteration_blocker(
                    turn.prompt_result.stop_reason,
                    &turn.final_response,
                    config.promise.as_deref(),
                    promise_matched,
                    verification.as_ref(),
                );
                let completion_state = turn.final_response.completion.state;
                let stop_reason = turn.prompt_result.stop_reason;
                last_final_response = Some(turn.final_response);

                RalphIterationSummary {
                    iteration,
                    stop_reason,
                    completion_state,
                    changed_files,
                    promise_matched,
                    verification,
                    verified,
                    blocker,
                }
            }
            Ok(StrategicTurnOutcome::Interrupted(interruption)) => {
                // Drop the paused turn's checkpoint so the next outer iteration
                // starts cleanly from fresh context over disk state.
                runtime.checkpoint_store().delete_session(&session_str);
                RalphIterationSummary {
                    iteration,
                    stop_reason: StopReason::Refusal,
                    completion_state: CompletionState::Blocked,
                    changed_files: Vec::new(),
                    promise_matched: false,
                    verification: None,
                    verified: false,
                    blocker: Some(format!(
                        "iteration interrupted ({}): {}",
                        interruption.fault.as_str(),
                        interruption.detail
                    )),
                }
            }
            Err(OrchestratorError::Cancellation) => {
                return Ok(finish_ralph(
                    runtime,
                    &session_str,
                    RalphStopReason::Cancelled,
                    iterations,
                    last_final_response,
                    total_usage,
                ));
            }
            Err(OrchestratorError::BudgetExceeded(_) | OrchestratorError::DeadlineExceeded(_)) => {
                return Ok(finish_ralph(
                    runtime,
                    &session_str,
                    RalphStopReason::BudgetExhausted,
                    iterations,
                    last_final_response,
                    total_usage,
                ));
            }
            Err(error) => return Err(error),
        };

        runtime.record_event(OrchestratorEvent::RalphIterationFinished {
            session_id: session_str.clone(),
            iteration,
            verified: summary.verified,
            changed_file_count: summary.changed_files.len(),
            stop_reason: format!("{:?}", summary.stop_reason),
        });

        let verified = summary.verified;
        let fingerprint = iteration_stall_fingerprint(&summary);
        let had_no_changes = summary.changed_files.is_empty();
        iterations.push(summary);

        if verified {
            return Ok(finish_ralph(
                runtime,
                &session_str,
                RalphStopReason::Verified,
                iterations,
                last_final_response,
                total_usage,
            ));
        }

        let repeated_failure = last_fingerprint.as_deref() == Some(fingerprint.as_str());
        let repeated_no_op = had_no_changes && last_had_no_changes;
        if repeated_failure || repeated_no_op {
            stalled_streak += 1;
        } else {
            stalled_streak = 0;
        }
        last_fingerprint = Some(fingerprint);
        last_had_no_changes = had_no_changes;

        if stalled_streak >= config.max_stalled {
            return Ok(finish_ralph(
                runtime,
                &session_str,
                RalphStopReason::Stalled,
                iterations,
                last_final_response,
                total_usage,
            ));
        }
    }

    Ok(finish_ralph(
        runtime,
        &session_str,
        RalphStopReason::MaxIterations,
        iterations,
        last_final_response,
        total_usage,
    ))
}

fn finish_ralph(
    runtime: &OrchestratorRuntime,
    session_id: &str,
    stop_reason: RalphStopReason,
    iterations: Vec<RalphIterationSummary>,
    final_response: Option<FinalResponse>,
    usage: ModelUsage,
) -> RalphOutcome {
    runtime.record_event(OrchestratorEvent::RalphStopped {
        session_id: session_id.to_string(),
        iterations: iterations.len(),
        reason: stop_reason.as_str().to_string(),
    });
    RalphOutcome { stop_reason, iterations, final_response, usage }
}

fn evaluate_iteration_verified(
    stop_reason: StopReason,
    final_response: &FinalResponse,
    promise_matched: bool,
    verification: Option<&VerifyOutcome>,
) -> bool {
    if !promise_matched {
        return false;
    }
    if let Some(verify) = verification {
        return verify.passed;
    }
    stop_reason == StopReason::EndTurn
        && (final_response.changed_files.is_empty() || final_response.completion.is_verified())
}

fn build_iteration_blocker(
    stop_reason: StopReason,
    final_response: &FinalResponse,
    promise: Option<&str>,
    promise_matched: bool,
    verification: Option<&VerifyOutcome>,
) -> Option<String> {
    if let Some(verify) = verification
        && !verify.passed
    {
        let code = verify.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
        return if verify.summary.is_empty() {
            Some(format!("verification failed (exit {code})"))
        } else {
            Some(format!("verification failed (exit {code}):\n{}", verify.summary))
        };
    }
    if !promise_matched && let Some(token) = promise {
        return Some(format!("missing completion promise `<promise>{token}</promise>`"));
    }
    if stop_reason != StopReason::EndTurn {
        return Some(format!(
            "inner turn stopped with {:?}{}",
            stop_reason,
            final_response
                .completion
                .blocker
                .as_deref()
                .map_or_else(String::new, |blocker| format!(": {blocker}"))
        ));
    }
    if !final_response.changed_files.is_empty() && !final_response.completion.is_verified() {
        return Some(
            final_response
                .completion
                .blocker
                .clone()
                .unwrap_or_else(|| "changes are not yet verified".to_string()),
        );
    }
    None
}

/// Checks whether assistant text contains `<promise>TOKEN</promise>`.
#[must_use]
pub fn contains_promise(text: &str, token: &str) -> bool {
    let needle = format!("<promise>{token}</promise>");
    text.contains(&needle)
}

/// Builds the fresh-context prompt for outer iteration `iteration`.
#[must_use]
pub fn build_iteration_prompt(
    config: &RalphConfig,
    iteration: usize,
    previous: Option<&RalphIterationSummary>,
    cumulative_changed: &BTreeSet<String>,
) -> String {
    let mut parts = vec![
        format!("Ralph loop iteration {iteration}/{}.", config.max_iterations),
        format!("Goal:\n{}", config.goal),
        "You are starting with a fresh conversation context. Inspect current workspace files directly instead of assuming prior state.".to_string(),
    ];
    if let Some(verify) = &config.verify_command {
        parts.push(format!(
            "Completion gate: deterministic verification command `{verify}` must exit 0."
        ));
    }
    if let Some(token) = &config.promise {
        parts.push(format!(
            "When the goal is complete and verified, include `<promise>{token}</promise>` in your final response."
        ));
    }
    if !cumulative_changed.is_empty() {
        let list = cumulative_changed.iter().cloned().collect::<Vec<_>>().join(", ");
        parts.push(format!("Files modified in earlier iterations: {list}"));
    }
    if let Some(prev) = previous {
        let mut handoff = vec![format!(
            "Previous iteration ({}) did not satisfy the exit gate (stop={:?}, completion={}).",
            prev.iteration,
            prev.stop_reason,
            prev.completion_state.as_str()
        )];
        if let Some(blocker) = &prev.blocker {
            handoff.push(format!("Blocker from previous iteration:\n{blocker}"));
        }
        handoff.push(
            "Fix the remaining blocker directly; do not repeat the failed approach unchanged."
                .to_string(),
        );
        parts.push(handoff.join("\n"));
    }
    parts.join("\n\n")
}

fn iteration_stall_fingerprint(summary: &RalphIterationSummary) -> String {
    let mut hasher = Sha256::new();
    let mut files = summary.changed_files.clone();
    files.sort();
    for file in files {
        hasher.update(file.as_bytes());
        hasher.update([0]);
    }
    hasher.update(format!("{:?}", summary.stop_reason).as_bytes());
    hasher.update([1]);
    hasher.update(summary.completion_state.as_str().as_bytes());
    hasher.update([2]);
    if let Some(verify) = &summary.verification {
        hasher.update(if verify.passed { b"pass" } else { b"fail" });
        if let Some(code) = verify.exit_code {
            hasher.update(code.to_le_bytes());
        }
        hasher.update(verify.summary.as_bytes());
    }
    hasher.update([3]);
    if let Some(blocker) = &summary.blocker {
        hasher.update(blocker.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn accumulate_acp_usage(total: ModelUsage, next: Option<&ee_agent_protocol::Usage>) -> ModelUsage {
    let Some(usage) = next else {
        return total;
    };
    let mut delta = ModelUsage::new()
        .with_input_tokens(usize::try_from(usage.input_tokens).unwrap_or(usize::MAX))
        .with_output_tokens(usize::try_from(usage.output_tokens).unwrap_or(usize::MAX));
    if let Some(tokens) = usage.cached_read_tokens {
        delta = delta.with_cached_input_tokens(usize::try_from(tokens).unwrap_or(usize::MAX));
    }
    if let Some(tokens) = usage.cached_write_tokens {
        delta =
            delta.with_cache_creation_input_tokens(usize::try_from(tokens).unwrap_or(usize::MAX));
    }
    if let Some(tokens) = usage.thought_tokens {
        delta = delta.with_reasoning_tokens(usize::try_from(tokens).unwrap_or(usize::MAX));
    }
    total.accumulate(&delta)
}
