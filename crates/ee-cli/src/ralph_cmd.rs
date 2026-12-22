//! `ee agent ralph`: headless CLI client over the orchestrator `/ralph` loop.
//!
//! All outer-loop orchestration, fresh-context handoff, stall detection, and
//! deterministic verification live in `ee-agent-orchestrator::ralph`. This
//! module is a thin headless `RemoteHost` client that validates inputs, starts
//! one writable session in the target workspace, dispatches `/ralph ...`,
//! streams progress updates, handles `Ctrl-C` cancellation, and exits non-zero
//! unless the loop stops with `end_turn` (verified).

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_host::AgentEvent;
use ee_agent_orchestrator::parse_ralph_args;
use ee_agent_protocol::{ContentBlock, RALPH_COMMAND_NAME, SessionUpdate, StopReason};
use ee_agent_remote::protocol::{Method, SessionNewResult};
use ee_agent_remote::{RemoteHost, RemotePermissionMode};
use tokio::sync::Notify;

use crate::args::AgentRalphArgs;
use crate::harness_cmd::{config_option_params, select_writable_config_mode, select_writable_mode};

/// Runs `ee agent ralph`.
pub(crate) fn run(args: AgentRalphArgs) -> io::Result<()> {
    let goal = resolve_goal(&args)?;
    let command = build_ralph_command(&args, &goal)?;
    let workspace = resolve_workspace(&args.workspace)?;
    let permission_mode =
        args.permission_mode.clone().unwrap_or_else(|| RemotePermissionMode::Rules.as_str().into());

    if args.dry_run {
        print_dry_run(&args, &workspace, &permission_mode, &command)?;
        return Ok(());
    }

    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    runtime.block_on(execute(args, workspace, permission_mode, command))
}

fn resolve_workspace(path: &Path) -> io::Result<PathBuf> {
    let workspace = std::fs::canonicalize(path).map_err(|error| {
        io::Error::new(error.kind(), format!("invalid --workspace {}: {error}", path.display()))
    })?;
    if !workspace.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "--workspace is not a directory"));
    }
    Ok(workspace)
}

fn resolve_goal(args: &AgentRalphArgs) -> io::Result<String> {
    let positional = args.goal.join(" ").trim().to_string();
    let sources = usize::from(args.prompt.is_some())
        + usize::from(args.prompt_file.is_some())
        + usize::from(!positional.is_empty());
    if sources > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide only one of --prompt, --prompt-file, or positional GOAL",
        ));
    }
    if let Some(prompt) = &args.prompt {
        return Ok(prompt.trim().to_string());
    }
    if let Some(path) = &args.prompt_file {
        return std::fs::read_to_string(path).map(|text| text.trim().to_string()).map_err(
            |error| {
                io::Error::new(error.kind(), format!("cannot read {}: {error}", path.display()))
            },
        );
    }
    if !positional.is_empty() {
        return Ok(positional);
    }
    if args.dry_run {
        return Ok(String::from("dry-run goal"));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "provide a goal via positional GOAL, --prompt, or --prompt-file",
    ))
}

/// Formats and round-trip validates the `/ralph ...` command string through
/// `ee_agent_orchestrator::parse_ralph_args` so CLI flags cannot drift from the
/// orchestrator parser.
pub(crate) fn build_ralph_command(args: &AgentRalphArgs, goal: &str) -> io::Result<String> {
    let mut tokens =
        vec![format!("max={}", args.max_iterations), format!("stalled={}", args.stalled)];
    if let Some(verify) = &args.verify {
        tokens.push(format!("verify={}", quote_double(verify)));
    }
    if let Some(promise) = &args.promise {
        tokens.push(format!("promise={}", quote_double(promise)));
    }
    let instructions = format!("{} -- {}", tokens.join(" "), goal.trim());
    parse_ralph_args(Some(&instructions))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    Ok(format!("/{RALPH_COMMAND_NAME} {instructions}"))
}

fn quote_double(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn print_dry_run(
    args: &AgentRalphArgs,
    workspace: &Path,
    permission_mode: &str,
    command: &str,
) -> io::Result<()> {
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "dry_run": true,
                "workspace": workspace.display().to_string(),
                "agent": args.agent,
                "model": args.model,
                "effort": args.effort,
                "permission_mode": permission_mode,
                "max_iterations": args.max_iterations,
                "stalled": args.stalled,
                "verify": args.verify,
                "promise": args.promise,
                "timeout_secs": args.timeout_secs,
                "command": command,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
    } else {
        println!("ee: ralph dry-run");
        println!("workspace: {}", workspace.display());
        println!("agent: {}", args.agent.as_deref().unwrap_or("<default>"));
        println!("permission_mode: {permission_mode}");
        println!("command: {command}");
    }
    Ok(())
}

#[derive(Default)]
struct StreamState {
    text: Mutex<String>,
    done: Mutex<Option<String>>,
    failed: Mutex<Option<String>>,
    usage_tokens: Mutex<Option<u64>>,
    notify: Notify,
}

async fn execute(
    args: AgentRalphArgs,
    workspace: PathBuf,
    permission_mode: String,
    command: String,
) -> io::Result<()> {
    let (host, handler, agent_id) =
        start_host(&workspace, &permission_mode, args.agent.as_deref())?;
    let events = host
        .start_with_events()
        .map_err(|error| io::Error::other(format!("agent host: {error}")))?
        .ok_or_else(|| io::Error::other("agent host did not expose its event stream"))?;

    let state = Arc::new(StreamState::default());
    let stream_stdout = !args.json;
    let collector_state = state.clone();
    let collector_task = tokio::spawn(async move {
        collect_events(events, collector_state, stream_stdout).await;
    });

    let session_result =
        run_ralph_session(&host, &agent_id, &workspace, &args, &command, &state).await;

    host.shutdown().await;
    drop(handler);
    let _ = collector_task.await;

    let outcome = session_result?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "agent": agent_id,
                "session_id": outcome.session_id,
                "stop_reason": outcome.stop_reason,
                "verified": outcome.stop_reason == "end_turn",
                "usage_tokens": outcome.usage_tokens,
                "text": outcome.text,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
    }
    if outcome.stop_reason != "end_turn" {
        return Err(io::Error::other(format!(
            "ralph loop did not reach verified completion (stop_reason={})",
            outcome.stop_reason
        )));
    }
    Ok(())
}

struct SessionRunOutcome {
    session_id: String,
    stop_reason: String,
    usage_tokens: Option<u64>,
    text: String,
}

async fn run_ralph_session(
    host: &RemoteHost,
    agent_id: &str,
    workspace: &Path,
    args: &AgentRalphArgs,
    command: &str,
    state: &Arc<StreamState>,
) -> io::Result<SessionRunOutcome> {
    let session: SessionNewResult = serde_json::from_value(
        host.dispatch(
            Method::SessionNew,
            Some(serde_json::json!({
                "agentId": agent_id,
                "cwd": workspace.display().to_string(),
            })),
        )
        .await
        .map_err(|error| io::Error::other(format!("session/new failed: {error}")))?,
    )
    .map_err(|error| io::Error::other(format!("session/new reply: {error}")))?;

    let read_only_modes = &host.config().read_only_modes;
    if let Err(error) = apply_writable_mode(host, agent_id, &session, read_only_modes).await {
        close_session(host, &session.session_id).await;
        return Err(error);
    }
    if let Some(model_id) = args.model.as_deref()
        && let Err(error) = host
            .dispatch(
                Method::SessionSetModel,
                Some(serde_json::json!({
                    "sessionId": session.session_id,
                    "modelId": model_id,
                })),
            )
            .await
    {
        close_session(host, &session.session_id).await;
        return Err(io::Error::other(format!("cannot apply --model {model_id:?}: {error}")));
    }
    if let Some(effort) = args.effort.as_deref() {
        let params = config_option_params(&session.session_id, "effort", effort)
            .map_err(|error| io::Error::other(format!("cannot encode --effort: {error}")))?;
        if let Err(error) = host.dispatch(Method::SessionSetConfigOption, Some(params)).await {
            close_session(host, &session.session_id).await;
            return Err(io::Error::other(format!("cannot apply --effort {effort:?}: {error}")));
        }
    }

    if let Err(error) = host
        .dispatch(
            Method::TurnStart,
            Some(serde_json::json!({
                "sessionId": session.session_id,
                "text": command,
            })),
        )
        .await
    {
        close_session(host, &session.session_id).await;
        return Err(io::Error::other(format!("turn/start failed: {error}")));
    }

    let timeout = Duration::from_secs(args.timeout_secs.max(1));
    let wait_result = wait_for_terminal(host, &session.session_id, state, timeout).await;
    close_session(host, &session.session_id).await;
    let stop_reason = wait_result?;
    let usage_tokens = *state.usage_tokens.lock().expect("ralph usage poisoned");
    let text = state.text.lock().expect("ralph text poisoned").clone();
    Ok(SessionRunOutcome { session_id: session.session_id, stop_reason, usage_tokens, text })
}

async fn apply_writable_mode(
    host: &RemoteHost,
    agent_id: &str,
    session: &SessionNewResult,
    read_only_modes: &std::collections::BTreeSet<String>,
) -> io::Result<()> {
    let Some(modes) = session.modes.as_ref() else {
        if let Some((config_id, value)) =
            select_writable_config_mode(&session.config_options, read_only_modes)
        {
            let params = config_option_params(&session.session_id, &config_id, &value)
                .map_err(|error| io::Error::other(format!("mode config option: {error}")))?;
            host.dispatch(Method::SessionSetConfigOption, Some(params))
                .await
                .map_err(|error| io::Error::other(format!("session/set_config_option: {error}")))?;
        }
        return Ok(());
    };
    let Some(mode) = select_writable_mode(modes, read_only_modes) else {
        return Err(io::Error::other(format!(
            "agent `{agent_id}` advertises no writable session mode"
        )));
    };
    host.dispatch(
        Method::SessionSetMode,
        Some(serde_json::json!({
            "sessionId": session.session_id,
            "modeId": mode,
        })),
    )
    .await
    .map_err(|error| io::Error::other(format!("session/set_mode {mode:?}: {error}")))?;
    Ok(())
}

async fn close_session(host: &RemoteHost, session_id: &str) {
    let _ = host
        .dispatch(Method::SessionClose, Some(serde_json::json!({ "sessionId": session_id })))
        .await;
}

struct SignalGuard {
    ids: Vec<signal_hook::SigId>,
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

fn register_interrupt_flag() -> (Arc<AtomicBool>, SignalGuard) {
    let flag = Arc::new(AtomicBool::new(false));
    let mut ids = Vec::new();
    if let Ok(id) = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&flag)) {
        ids.push(id);
    }
    #[cfg(unix)]
    if let Ok(id) = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&flag)) {
        ids.push(id);
    }
    (flag, SignalGuard { ids })
}

async fn wait_for_terminal(
    host: &RemoteHost,
    session_id: &str,
    state: &Arc<StreamState>,
    timeout: Duration,
) -> io::Result<String> {
    const INTERRUPT_POLL: Duration = Duration::from_millis(200);
    let (interrupted, _guard) = register_interrupt_flag();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if interrupted.load(Ordering::Relaxed) {
            let _ = host
                .dispatch(
                    Method::TurnInterrupt,
                    Some(serde_json::json!({ "sessionId": session_id })),
                )
                .await;
            return Ok(String::from("cancelled"));
        }
        let notified = state.notify.notified();
        if let Some(error) = state.failed.lock().expect("ralph failed poisoned").clone() {
            return Err(io::Error::other(error));
        }
        if let Some(reason) = state.done.lock().expect("ralph done poisoned").clone() {
            return Ok(reason);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let _ = host
                .dispatch(
                    Method::TurnInterrupt,
                    Some(serde_json::json!({ "sessionId": session_id })),
                )
                .await;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("ralph loop exceeded {}s timeout", timeout.as_secs()),
            ));
        }
        let step_deadline = deadline.min(now + INTERRUPT_POLL);
        let _ = tokio::time::timeout_at(step_deadline, notified).await;
    }
}

async fn collect_events(
    mut events: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    state: Arc<StreamState>,
    stream_stdout: bool,
) {
    while let Some(event) = events.recv().await {
        match event {
            AgentEvent::SessionUpdate { update, .. } => {
                if let SessionUpdate::AgentMessageChunk(chunk) = *update
                    && let ContentBlock::Text(text) = chunk.content
                    && !text.text.is_empty()
                {
                    if stream_stdout {
                        let _ = io::stdout().write_all(text.text.as_bytes());
                        let _ = io::stdout().flush();
                    }
                    state.text.lock().expect("ralph text poisoned").push_str(&text.text);
                }
            }
            AgentEvent::TurnCompleted { stop_reason, metrics, .. } => {
                if let Some(tokens) = metrics.tokens.as_ref() {
                    *state.usage_tokens.lock().expect("ralph usage poisoned") =
                        Some(tokens.total_tokens);
                }
                *state.done.lock().expect("ralph done poisoned") =
                    Some(stop_reason_label(stop_reason));
                state.notify.notify_waiters();
            }
            AgentEvent::TurnCancelled { .. } => {
                *state.done.lock().expect("ralph done poisoned") = Some(String::from("cancelled"));
                state.notify.notify_waiters();
            }
            AgentEvent::TurnFailed { error, .. } => {
                *state.failed.lock().expect("ralph failed poisoned") = Some(error.to_string());
                state.notify.notify_waiters();
            }
            _ => {}
        }
    }
}

fn stop_reason_label(reason: StopReason) -> String {
    match reason {
        StopReason::EndTurn => String::from("end_turn"),
        StopReason::Refusal => String::from("refusal"),
        StopReason::Cancelled => String::from("cancelled"),
        StopReason::MaxTokens => String::from("max_tokens"),
        StopReason::MaxTurnRequests => String::from("max_turn_requests"),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn start_host(
    workspace: &Path,
    permission_mode: &str,
    requested_agent: Option<&str>,
) -> io::Result<(RemoteHost, Arc<ee_agent_remote::HeadlessHandler>, String)> {
    let (mut config, options) = crate::serve_cmd::build_host_inputs(
        vec![workspace.to_path_buf()],
        Some(permission_mode.to_string()),
        None,
        None,
        None,
        Some(workspace),
    )
    .map_err(|error| io::Error::new(error.kind(), format!("agent host: {error}")))?;
    if let Some(agent) = requested_agent {
        if !config.agents.contains_key(agent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown --agent {agent:?}; configured: {:?}", config.agents.keys()),
            ));
        }
        config.agents.retain(|id, _| id == agent);
        config.protocols.retain(|id, _| id == agent);
        config.mcp_server_allowlists.retain(|id, _| id == agent);
        config.prompt_delivery_agents.retain(|id| id == agent);
        config.default_agent = Some(agent.to_string());
    }
    let agent_id = requested_agent
        .map(str::to_string)
        .or(config.default_agent.clone())
        .or_else(|| config.agents.keys().next().cloned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no configured agents"))?;
    let (host, handler) = RemoteHost::headless_with_options(config, options)
        .map_err(|error| io::Error::other(format!("agent host: {error}")))?;
    Ok((host, handler, agent_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_args() -> AgentRalphArgs {
        AgentRalphArgs {
            prompt: None,
            prompt_file: None,
            max_iterations: 5,
            stalled: 2,
            verify: None,
            promise: None,
            workspace: PathBuf::from("."),
            agent: None,
            model: None,
            effort: None,
            permission_mode: None,
            timeout_secs: 3_600,
            dry_run: false,
            json: false,
            goal: Vec::new(),
        }
    }

    #[test]
    fn build_ralph_command_round_trips_through_orchestrator_parser() {
        let mut args = sample_args();
        args.max_iterations = 8;
        args.stalled = 3;
        args.verify = Some(String::from("cargo test --quiet -p ee-cli \"foo\\bar\""));
        args.promise = Some(String::from("DONE"));

        let command = build_ralph_command(&args, "max=1 fix edge case").expect("builds");
        assert!(command.starts_with("/ralph "));
        let parsed = parse_ralph_args(command.strip_prefix("/ralph ")).expect("round-trips");
        assert_eq!(parsed.max_iterations, 8);
        assert_eq!(parsed.max_stalled, 3);
        assert_eq!(
            parsed.verify_command.as_deref(),
            Some("cargo test --quiet -p ee-cli \"foo\\bar\"")
        );
        assert_eq!(parsed.promise.as_deref(), Some("DONE"));
        assert_eq!(parsed.goal, "max=1 fix edge case");
    }

    #[test]
    fn build_ralph_command_rejects_invalid_bounds() {
        let mut args = sample_args();
        args.max_iterations = 0;
        assert_eq!(
            build_ralph_command(&args, "fix").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        let mut args = sample_args();
        args.promise = Some(String::from("BAD TOKEN"));
        assert_eq!(
            build_ralph_command(&args, "fix").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn resolve_goal_handles_sources_and_rejects_conflicts() {
        let mut args = sample_args();
        args.goal = vec![String::from("fix"), String::from("tests")];
        assert_eq!(resolve_goal(&args).expect("positional"), "fix tests");

        let mut args = sample_args();
        args.prompt = Some(String::from("fix bug"));
        args.goal = vec![String::from("extra")];
        assert_eq!(resolve_goal(&args).unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("goal.txt");
        std::fs::write(&file, "  from file  \n").expect("writes");
        let mut args = sample_args();
        args.prompt_file = Some(file);
        assert_eq!(resolve_goal(&args).expect("from file"), "from file");

        let mut args = sample_args();
        args.dry_run = true;
        assert_eq!(resolve_goal(&args).expect("dry-run default"), "dry-run goal");

        let args = sample_args();
        assert_eq!(resolve_goal(&args).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn dry_run_succeeds_without_launching_host() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut args = sample_args();
        args.workspace = temp.path().to_path_buf();
        args.verify = Some(String::from("cargo test --quiet"));
        args.promise = Some(String::from("SHIP"));
        args.goal = vec![String::from("finish"), String::from("feature")];
        args.dry_run = true;
        run(args).expect("dry-run succeeds");
    }

    #[test]
    fn stop_reason_label_maps_acp_stop_reasons() {
        assert_eq!(stop_reason_label(StopReason::EndTurn), "end_turn");
        assert_eq!(stop_reason_label(StopReason::Refusal), "refusal");
        assert_eq!(stop_reason_label(StopReason::Cancelled), "cancelled");
    }
}
