//! Bounded terminal registry, output capture, environment and command rules.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

use ee_agent_host::{AgentError, EvidenceRevision};
use ee_agent_protocol::{
    CreateTerminalRequest, CreateTerminalResponse, EnvVariable, KillTerminalRequest,
    KillTerminalResponse, ReleaseTerminalRequest, ReleaseTerminalResponse, SessionId,
    TerminalExitStatus, TerminalId, TerminalOutputRequest, TerminalOutputResponse,
    WaitForTerminalExitRequest, WaitForTerminalExitResponse,
};

#[cfg(unix)]
use super::persistent_shell::{PersistentCommandHandle, PersistentShellPool};
use super::terminal_spawn::{spawn_sandboxed_terminal_process, spawn_terminal_process};
use crate::policy::match_profile_entry;
use ee_sandbox::SandboxSpec;

/// Editor-side hard cap on retained terminal output bytes.
pub(crate) const BRIDGE_TERMINAL_OUTPUT_CAP: usize = 1024 * 1024;
/// How many bytes each terminal output reader flushes per read.
pub(super) const TERMINAL_READER_CHUNK: usize = 4096;

static NEXT_TERMINAL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

// ── Secret handling ──────────────────────────────────────────────────────────

/// Whether an environment variable name looks secret-like.
///
/// Delegates to the shared host policy (single source of truth).
pub(crate) fn is_secret_env_key(name: &str) -> bool {
    ee_agent_host::redact::is_secret_key(name)
}

/// Environment display values with secret values redacted (approval UI).
pub(crate) fn redact_env_display(env: &[EnvVariable]) -> Vec<(String, String)> {
    env.iter()
        .map(|variable| {
            (
                variable.name.clone(),
                ee_agent_host::redact::redact_pair(&variable.name, &variable.value),
            )
        })
        .collect()
}

/// Git variable that prevents read commands from taking optional index locks.
const GIT_OPTIONAL_LOCKS_ENV: &str = "GIT_OPTIONAL_LOCKS";

/// Environment names owned by the launching host. Agent-supplied terminal env
/// must never override them: they would forge the workspace-trust signal or
/// approval-classifier setting for nested `ee`/agent processes.
const RESERVED_TERMINAL_ENV: &[&str] = &[
    "EE_WORKSPACE_TRUSTED",
    "EE_APPROVAL_CLASSIFIER",
    "EE_APPROVAL_CLASSIFIER_MODEL",
    "EE_AGENT_SERVER_ID",
];

/// Strict shell identifiers only. `export {name}=` is built from this name, so
/// anything a shell could split, quote, or expand is rejected before approval.
pub(super) fn validate_env_name(name: &str) -> bool {
    let mut characters = name.chars();
    match characters.next() {
        Some(character) if character.is_ascii_alphabetic() || character == '_' => {}
        _ => return false,
    }
    characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

pub(super) fn is_reserved_env_name(name: &str) -> bool {
    RESERVED_TERMINAL_ENV.iter().any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Rejects terminal environment entries that are not safe to interpolate into
/// the persistent shell script or that claim host-owned authority.
pub(super) fn validate_terminal_env(request: &CreateTerminalRequest) -> Result<(), AgentError> {
    for variable in &request.env {
        if !validate_env_name(&variable.name) {
            return Err(AgentError::invalid_params(format!(
                "terminal env name {:?} is not a valid shell identifier",
                variable.name
            )));
        }
        if is_reserved_env_name(&variable.name) {
            return Err(AgentError::invalid_params(format!(
                "terminal env name {:?} is reserved by the host",
                variable.name
            )));
        }
    }
    Ok(())
}

/// Whether a request is one of the fixed, application-owned Git read commands.
fn is_git_readonly_profile_request(request: &CreateTerminalRequest) -> bool {
    matches!(match_profile_entry(&request.command, &request.args), Some(("git_readonly", _)))
}

/// Child environment: the parent environment minus secret-like keys, overlaid
/// with explicitly configured request values. Curated Git reads cannot take an
/// optional index lock, even when a caller supplied a conflicting environment.
pub(super) fn terminal_child_env(request: &CreateTerminalRequest) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> =
        std::env::vars().filter(|(name, _)| !is_secret_env_key(name)).collect();
    for variable in &request.env {
        env.push((variable.name.clone(), variable.value.clone()));
    }
    if is_git_readonly_profile_request(request) {
        env.retain(|(name, _)| name != GIT_OPTIONAL_LOCKS_ENV);
        env.push((String::from(GIT_OPTIONAL_LOCKS_ENV), String::from("0")));
    }
    env
}

/// Shell command text for an approved terminal request.
///
/// The ACP `command` field is agent-authored shell text. Explicit `args` are
/// appended as shell-quoted literals so an argument cannot alter that command.
pub(super) fn terminal_command_line(request: &CreateTerminalRequest) -> String {
    let mut command = request.command.clone();
    for arg in &request.args {
        command.push(' ');
        command.push_str(&crate::terminal::shell_quote(arg));
    }
    command
}

fn terminal_command_line_for_track(track: &AgentTerminalTrack) -> String {
    let mut command = track.command.clone();
    for arg in &track.args {
        command.push(' ');
        command.push_str(&crate::terminal::shell_quote(arg));
    }
    command
}

// ── Bounded output ring buffer ───────────────────────────────────────────────

/// Origin of one retained terminal-output chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalOutputStream {
    Stdout,
    Stderr,
}

/// One retained terminal-output chunk. Sequence numbers are per terminal and
/// strictly increase in observed reader-write order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOutputChunk {
    pub(crate) sequence: u64,
    pub(crate) stream: TerminalOutputStream,
    pub(crate) text: String,
}

/// Structured terminal-output view for MCP callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOutputSnapshot {
    /// ACP-compatible combined output; structured callers should use `chunks`.
    pub(crate) combined_output: String,
    pub(crate) chunks: Vec<TerminalOutputChunk>,
    pub(crate) total_bytes: u64,
    pub(crate) truncated: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    pub(crate) running: bool,
    pub(crate) elapsed_ms: u64,
}

#[derive(Debug)]
struct RetainedOutputChunk {
    sequence: u64,
    stream: TerminalOutputStream,
    bytes: Vec<u8>,
}

/// Byte-bounded terminal output: preserves stdout/stderr chunk boundaries and
/// truncates oldest output from the front at UTF-8 character boundaries.
#[derive(Debug, Default)]
pub(crate) struct BoundedOutput {
    chunks: VecDeque<RetainedOutputChunk>,
    retained_bytes: usize,
    total: u64,
    truncated: bool,
    cap: usize,
    next_sequence: u64,
}

impl BoundedOutput {
    /// Creates an empty buffer with `cap` max retained bytes.
    #[must_use]
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            retained_bytes: 0,
            total: 0,
            truncated: false,
            cap,
            next_sequence: 1,
        }
    }

    /// Appends one stream-tagged chunk, enforcing the shared byte cap.
    pub(crate) fn push(&mut self, stream: TerminalOutputStream, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }

        self.total += chunk.len() as u64;
        self.chunks.push_back(RetainedOutputChunk {
            sequence: self.next_sequence,
            stream,
            bytes: chunk.to_vec(),
        });
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.retained_bytes += chunk.len();
        self.truncate_to_cap();
    }

    fn truncate_to_cap(&mut self) {
        while self.retained_bytes > self.cap {
            let required = self.retained_bytes - self.cap;
            let front = self.chunks.front_mut().expect("retained output must have a chunk");
            let mut cut = required.min(front.bytes.len());
            // Advance to a UTF-8 char boundary so retained combined output
            // remains valid when the source stream is UTF-8.
            while cut < front.bytes.len() && front.bytes[cut] & 0xC0 == 0x80 {
                cut += 1;
            }
            front.bytes.drain(..cut);
            self.retained_bytes -= cut;
            self.truncated = true;
            if front.bytes.is_empty() {
                self.chunks.pop_front();
            }
        }
    }

    /// Retained output tail without materializing the full combined text.
    #[must_use]
    pub(crate) fn tail_string(&self, max_bytes: usize) -> String {
        if max_bytes == 0 {
            return tail_at_char_boundary("", 0);
        }
        let wanted = max_bytes.saturating_add(4);
        let mut pieces: Vec<&[u8]> = Vec::new();
        let mut collected = 0usize;
        for chunk in self.chunks.iter().rev() {
            if collected >= wanted {
                break;
            }
            let take = chunk.bytes.len().min(wanted - collected);
            let start = chunk.bytes.len() - take;
            let slice = &chunk.bytes[start..];
            pieces.push(slice);
            collected += slice.len();
        }
        let mut bytes = Vec::with_capacity(collected);
        for piece in pieces.into_iter().rev() {
            bytes.extend_from_slice(piece);
        }
        let mut start = 0usize;
        while start < bytes.len() && bytes[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..]);
        tail_at_char_boundary(&text, max_bytes)
    }

    /// Retained output as ACP-compatible combined lossy text.
    #[must_use]
    pub(crate) fn as_string(&self) -> String {
        let mut bytes = Vec::with_capacity(self.retained_bytes);
        for chunk in &self.chunks {
            bytes.extend_from_slice(&chunk.bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[must_use]
    fn chunks(&self) -> Vec<TerminalOutputChunk> {
        self.chunks
            .iter()
            .map(|chunk| TerminalOutputChunk {
                sequence: chunk.sequence,
                stream: chunk.stream,
                text: String::from_utf8_lossy(&chunk.bytes).into_owned(),
            })
            .collect()
    }

    /// Whether any bytes were dropped by the cap.
    #[must_use]
    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    /// Total bytes ever pushed.
    #[must_use]
    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}

// ── Tracked terminals ────────────────────────────────────────────────────────

#[cfg(unix)]
fn signal_of(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| signal.to_string())
}

#[cfg(not(unix))]
fn signal_of(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

fn exit_status_of(status: &std::process::ExitStatus) -> TerminalExitStatus {
    TerminalExitStatus::new()
        .exit_code(status.code().map(|code| code as u32))
        .signal(signal_of(status))
}

/// Agent/session identity used for local terminal ownership checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOwner {
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
}

/// Bounded local display record for one currently tracked agent terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedTerminalSummary {
    pub(crate) terminal_id: String,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) running: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    pub(crate) elapsed_ms: u64,
    pub(crate) output_tail: String,
    pub(crate) output_total_bytes: u64,
    pub(crate) output_truncated: bool,
}

/// Result of nonblocking local stop request for one owned terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnedTerminalStop {
    StopRequested,
    AlreadyExited,
}

/// Bounded terminal completion sent from worker bridge back to pane. Never
/// contains command output; evidence records retain only structured outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalCompletion {
    pub(crate) session_id: String,
    pub(crate) terminal_id: String,
    pub(crate) command: String,
    pub(crate) exit_code: Option<i32>,
    pub(crate) elapsed_ms: u64,
    pub(crate) output_truncated: bool,
    pub(super) validation: Option<TerminalValidationRun>,
}

/// Host-owned association between an approved terminal and one current
/// verification revision. It never contains terminal output or model claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalValidationRun {
    /// Host ACP session whose turn evidence receives this validation result.
    pub(super) evidence_session_id: String,
    pub(super) revision: EvidenceRevision,
    pub(super) selector: String,
    pub(super) diagnostics_before: Option<u32>,
}

/// One tracked agent terminal: child process, bounded output, exit status.
#[derive(Debug)]
pub(crate) struct AgentTerminalTrack {
    #[allow(dead_code)]
    pub(crate) terminal_id: String,
    #[allow(dead_code)]
    pub(crate) owner: TerminalOwner,
    #[allow(dead_code)]
    pub(crate) command: String,
    #[allow(dead_code)]
    pub(crate) args: Vec<String>,
    #[allow(dead_code)]
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) output: Arc<Mutex<BoundedOutput>>,
    output_readers: Vec<thread::JoinHandle<()>>,
    child: Option<Child>,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    exit_watch: watch::Receiver<bool>,
    /// Reusable shell command handle; `None` for a per-command process.
    #[cfg(unix)]
    persistent: Option<PersistentCommandHandle>,
    started_at: Instant,
    pub(crate) released: bool,
    validation: Option<TerminalValidationRun>,
}

#[derive(Debug, Default)]
struct AgentTerminalRegistry {
    active: HashMap<String, AgentTerminalTrack>,
    released: HashMap<String, AgentTerminalTrack>,
}

/// Shared registry of agent terminals (UI spawns, worker queries/kills).
#[derive(Debug, Clone, Default)]
pub(crate) struct AgentTerminals {
    inner: Arc<Mutex<AgentTerminalRegistry>>,
    /// Reusable shells, one per `(session, cwd)`; killed only at session end.
    #[cfg(unix)]
    shells: Arc<PersistentShellPool>,
}

impl AgentTerminals {
    /// Spawns and registers a terminal from an approved request.
    ///
    /// # Errors
    ///
    /// Fails when the command is empty, the cwd is relative, spawning fails,
    /// or the generated id already exists.
    pub(crate) fn spawn(
        &self,
        request: &CreateTerminalRequest,
        owner_agent_id: Option<&str>,
    ) -> Result<CreateTerminalResponse, AgentError> {
        self.spawn_with_sandbox(request, owner_agent_id, None)
    }

    /// Spawns and registers a terminal, optionally inside an OS sandbox.
    pub(crate) fn spawn_with_sandbox(
        &self,
        request: &CreateTerminalRequest,
        owner_agent_id: Option<&str>,
        sandbox: Option<&SandboxSpec>,
    ) -> Result<CreateTerminalResponse, AgentError> {
        if request.command.trim().is_empty() {
            return Err(AgentError::invalid_params("terminal command must not be empty"));
        }
        // Reject unsafe env names before any child is spawned or approval is
        // rendered; the persistent shell interpolates them into `export`.
        validate_terminal_env(request)?;
        if let Some(cwd) = &request.cwd
            && !cwd.is_absolute()
        {
            return Err(AgentError::invalid_params(format!(
                "terminal cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        let cap = request
            .output_byte_limit
            .map(|limit| (limit as usize).min(BRIDGE_TERMINAL_OUTPUT_CAP))
            .unwrap_or(BRIDGE_TERMINAL_OUTPUT_CAP);
        let terminal_id = self.allocate_terminal_id();

        let command_line = terminal_command_line(request);
        // One terminal pipeline: with a configured sandbox both auto-approved
        // and manually approved commands run inside the same contained
        // persistent shell, so `cd`/env continuity never depends on how the
        // command was approved. Non-Unix hosts keep the per-command process.
        #[cfg(unix)]
        let (output, output_readers, child, persistent, exit_watch) =
            match self.shells.submit(request, &command_line, cap, sandbox)? {
                Some((handle, output)) => {
                    let exit_watch = handle.exit_signal();
                    (output, Vec::new(), None, Some(handle), exit_watch)
                }
                None => {
                    let (output, readers, child, exit_watch) = match sandbox {
                        Some(spec) => {
                            spawn_sandboxed_terminal_process(request, &command_line, cap, spec)?
                        }
                        None => spawn_terminal_process(request, &command_line, cap)?,
                    };
                    (output, readers, Some(child), None, exit_watch)
                }
            };
        #[cfg(not(unix))]
        let (output, output_readers, child, exit_watch) = match sandbox {
            Some(spec) => spawn_sandboxed_terminal_process(request, &command_line, cap, spec)?,
            None => spawn_terminal_process(request, &command_line, cap)?,
        };

        self.register_terminal(
            request,
            owner_agent_id,
            terminal_id,
            output,
            output_readers,
            child,
            exit_watch,
            {
                #[cfg(unix)]
                {
                    persistent
                }
                #[cfg(not(unix))]
                {
                    None
                }
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_terminal(
        &self,
        request: &CreateTerminalRequest,
        owner_agent_id: Option<&str>,
        terminal_id: String,
        output: Arc<Mutex<BoundedOutput>>,
        output_readers: Vec<thread::JoinHandle<()>>,
        child: Option<Child>,
        exit_watch: watch::Receiver<bool>,
        persistent: Option<PersistentCommandHandle>,
    ) -> Result<CreateTerminalResponse, AgentError> {
        let track = AgentTerminalTrack {
            terminal_id: terminal_id.clone(),
            owner: TerminalOwner {
                agent_id: owner_agent_id.unwrap_or("proxy").to_string(),
                session_id: request.session_id.0.to_string(),
            },
            command: request.command.clone(),
            args: request.args.clone(),
            cwd: request.cwd.clone(),
            output,
            output_readers,
            child,
            exit_status: None,
            exit_watch,
            #[cfg(unix)]
            persistent,
            started_at: Instant::now(),
            released: false,
            validation: None,
        };
        let mut registry = self.inner.lock().expect("terminals poisoned");
        if registry.active.contains_key(&terminal_id)
            || registry.released.contains_key(&terminal_id)
        {
            return Err(AgentError::HandlerError("terminal id collision".into()));
        }
        registry.active.insert(terminal_id.clone(), track);
        Ok(CreateTerminalResponse::new(TerminalId::new(terminal_id)))
    }

    /// Snapshot of the retained output and current exit status.
    ///
    /// # Errors
    ///
    /// Fails when the terminal id is unknown.
    pub(crate) fn output(
        &self,
        request: &TerminalOutputRequest,
    ) -> Result<TerminalOutputResponse, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(track, &request.session_id)?;
        self.refresh_exit(track);
        let output = track.output.lock().expect("output poisoned");
        let mut response = TerminalOutputResponse::new(output.as_string(), output.truncated());
        response.exit_status = track.exit_status.clone();
        Ok(response)
    }

    /// Snapshot retained output chunks for a terminal owned by this session.
    ///
    /// This is the structured counterpart to ACP's combined-text terminal
    /// output response. Released terminals intentionally remain unavailable
    /// through this ownership-checked API.
    ///
    /// # Errors
    ///
    /// Fails when the terminal id is unknown or belongs to another session.
    pub(crate) fn output_snapshot(
        &self,
        request: &TerminalOutputRequest,
    ) -> Result<TerminalOutputSnapshot, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(track, &request.session_id)?;
        self.refresh_exit(track);
        Ok(Self::output_snapshot_for_track(track))
    }

    /// Waits for the terminal to exit (async polling; cancellable by dropping
    /// the awaiting handler future).
    ///
    /// # Errors
    ///
    /// Fails with `InvalidParams` for unknown terminals.
    pub(crate) async fn wait_for_exit(
        &self,
        request: &WaitForTerminalExitRequest,
    ) -> Result<WaitForTerminalExitResponse, AgentError> {
        loop {
            let (exit_status, mut exit_watch) = {
                let mut registry = self.inner.lock().expect("terminals poisoned");
                let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
                    return Err(AgentError::invalid_params("unknown terminal"));
                };
                self.validate_owner(track, &request.session_id)?;
                self.refresh_exit(track);
                (track.exit_status.clone(), track.exit_watch.clone())
            };
            if let Some(exit_status) = exit_status {
                // Preserve output-before-status visibility without blocking the
                // UI thread on readers held open by background descendants.
                if !*exit_watch.borrow() {
                    let _ = tokio::time::timeout(Duration::from_millis(100), exit_watch.changed())
                        .await;
                }
                return Ok(WaitForTerminalExitResponse::new(exit_status));
            }
            if *exit_watch.borrow() {
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            }
            if exit_watch.changed().await.is_err() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    /// Returns bounded post-exit metadata for pane-owned evidence collection.
    pub(super) fn completion(
        &self,
        request: &WaitForTerminalExitRequest,
    ) -> Result<TerminalCompletion, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(track, &request.session_id)?;
        self.refresh_exit(track);
        let snapshot = Self::output_snapshot_for_track(track);
        let exit_code = snapshot.exit_status.and_then(|status| {
            serde_json::to_value(status)
                .ok()
                .and_then(|value| {
                    value
                        .get("exitCode")
                        .or_else(|| value.get("exit_code"))
                        .and_then(serde_json::Value::as_u64)
                })
                .and_then(|code| i32::try_from(code).ok())
        });
        Ok(TerminalCompletion {
            session_id: track.owner.session_id.clone(),
            terminal_id: track.terminal_id.clone(),
            command: terminal_command_line_for_track(track),
            exit_code,
            elapsed_ms: snapshot.elapsed_ms,
            output_truncated: snapshot.truncated,
            validation: track.validation.clone(),
        })
    }

    /// Associates an approved terminal with current write verification.
    pub(super) fn register_validation_run(
        &self,
        terminal_id: &TerminalId,
        session_id: &SessionId,
        validation: TerminalValidationRun,
    ) -> Result<(), AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(track, session_id)?;
        track.validation = Some(validation);
        Ok(())
    }

    /// Kills the terminal process and reaps it.
    ///
    /// # Errors
    ///
    /// Fails for unknown terminals or when the kill fails.
    pub(crate) fn kill(
        &self,
        request: &KillTerminalRequest,
    ) -> Result<KillTerminalResponse, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(track, &request.session_id)?;
        self.kill_track(track)?;
        Ok(KillTerminalResponse::new())
    }

    /// Releases host tracking; kills the process when still running.
    ///
    /// # Errors
    ///
    /// Fails for unknown terminals.
    pub(crate) fn release(
        &self,
        request: &ReleaseTerminalRequest,
    ) -> Result<ReleaseTerminalResponse, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(mut track) = registry.active.remove(request.terminal_id.0.as_ref()) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        self.validate_owner(&track, &request.session_id)?;
        self.kill_track(&mut track)?;
        track.released = true;
        registry.released.insert(track.terminal_id.clone(), track);
        Ok(ReleaseTerminalResponse::new())
    }

    fn allocate_terminal_id(&self) -> String {
        loop {
            let tick = NEXT_TERMINAL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u128;
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let pid = u128::from(std::process::id());
            let candidate = format!("term-{:032x}", now ^ (pid << 32) ^ tick);
            let registry = self.inner.lock().expect("terminals poisoned");
            let taken = registry.active.contains_key(&candidate)
                || registry.released.contains_key(&candidate);
            drop(registry);
            if !taken {
                return candidate;
            }
        }
    }

    fn validate_owner(
        &self,
        track: &AgentTerminalTrack,
        session_id: &SessionId,
    ) -> Result<(), AgentError> {
        if track.owner.session_id == session_id.0.as_ref() {
            Ok(())
        } else {
            Err(AgentError::invalid_params("terminal does not belong to this session"))
        }
    }

    /// Test-only: exact session id that owns one tracked terminal.
    #[cfg(test)]
    pub(crate) fn owner_session_for_test(&self, terminal_id: &str) -> Option<String> {
        let registry = self.inner.lock().expect("terminals poisoned");
        registry
            .active
            .get(terminal_id)
            .or_else(|| registry.released.get(terminal_id))
            .map(|track| track.owner.session_id.clone())
    }

    /// Test-only: owner session of the single tracked terminal.
    #[cfg(test)]
    pub(crate) fn single_owner_session_for_test(&self) -> Option<String> {
        let registry = self.inner.lock().expect("terminals poisoned");
        registry.active.values().next().map(|track| track.owner.session_id.clone())
    }

    /// Lists only active terminals owned by exact agent/session identity.
    /// Output remains byte-bounded and terminal environment is never exposed.
    pub(crate) fn list_owned(
        &self,
        owner: &TerminalOwner,
        tail_bytes: usize,
    ) -> Vec<OwnedTerminalSummary> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let mut terminals = registry
            .active
            .values_mut()
            .filter(|track| &track.owner == owner)
            .map(|track| {
                self.refresh_exit(track);
                let output = track.output.lock().expect("output poisoned");
                OwnedTerminalSummary {
                    terminal_id: track.terminal_id.clone(),
                    command: track.command.clone(),
                    args: track.args.clone(),
                    cwd: track.cwd.clone(),
                    running: track.exit_status.is_none(),
                    exit_status: track.exit_status.clone(),
                    elapsed_ms: u64::try_from(track.started_at.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                    output_tail: output.tail_string(tail_bytes),
                    output_total_bytes: output.total(),
                    output_truncated: output.truncated(),
                }
            })
            .collect::<Vec<_>>();
        terminals.sort_by(|left, right| left.terminal_id.cmp(&right.terminal_id));
        terminals
    }

    /// Requests stop for one exact-owned direct child without waiting or joining readers.
    /// Descendant process trees are outside this bounded local operation.
    pub(crate) fn stop_owned(
        &self,
        owner: &TerminalOwner,
        terminal_id: &str,
    ) -> Result<OwnedTerminalStop, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id) else {
            return Err(AgentError::invalid_params("unknown terminal"));
        };
        if &track.owner != owner {
            return Err(AgentError::invalid_params(
                "terminal does not belong to active agent session",
            ));
        }
        self.refresh_exit(track);
        #[cfg(unix)]
        if let Some(handle) = track.persistent.as_ref() {
            if handle.is_running() {
                handle.kill();
                return Ok(OwnedTerminalStop::StopRequested);
            }
            return Ok(OwnedTerminalStop::AlreadyExited);
        }
        let Some(child) = track.child.as_mut() else {
            return Ok(OwnedTerminalStop::AlreadyExited);
        };
        child.kill().map_err(|error| AgentError::Io(format!("terminal stop failed: {error}")))?;
        Ok(OwnedTerminalStop::StopRequested)
    }

    fn kill_track(&self, track: &mut AgentTerminalTrack) -> Result<(), AgentError> {
        #[cfg(unix)]
        if let Some(handle) = track.persistent.as_ref() {
            // Only a still-running command needs the shared shell killed; a
            // finished command leaves the shell alive for the next call.
            if handle.is_running() {
                handle.kill();
                track.exit_status = handle.exit_status();
            }
            Self::reap_output_readers(track);
            return Ok(());
        }
        if let Some(child) = track.child.as_mut() {
            child
                .kill()
                .map_err(|error| AgentError::Io(format!("terminal kill failed: {error}")))?;
            let status = child
                .wait()
                .map_err(|error| AgentError::Io(format!("terminal wait failed: {error}")))?;
            track.exit_status = Some(exit_status_of(&status));
            track.child = None;
        }
        Self::reap_output_readers(track);
        Ok(())
    }

    fn output_response(snapshot: TerminalOutputSnapshot) -> TerminalOutputResponse {
        let mut response =
            TerminalOutputResponse::new(snapshot.combined_output, snapshot.truncated);
        response.exit_status = snapshot.exit_status;
        response
    }

    fn output_snapshot_for_track(track: &AgentTerminalTrack) -> TerminalOutputSnapshot {
        let output = track.output.lock().expect("output poisoned");
        TerminalOutputSnapshot {
            combined_output: output.as_string(),
            chunks: output.chunks(),
            total_bytes: output.total(),
            truncated: output.truncated(),
            exit_status: track.exit_status.clone(),
            running: track.exit_status.is_none(),
            elapsed_ms: track.started_at.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        }
    }

    fn join_output_readers(track: &mut AgentTerminalTrack) {
        for reader in track.output_readers.drain(..) {
            let _ = reader.join();
        }
    }

    /// Joins output readers only when they already signaled completion;
    /// otherwise detaches them so a grandchild holding a pipe cannot block
    /// the UI/worker thread that refreshed the terminal state.
    fn reap_output_readers(track: &mut AgentTerminalTrack) {
        if *track.exit_watch.borrow() {
            Self::join_output_readers(track);
        } else {
            track.output_readers.clear();
        }
    }

    /// Reaps the child when it exited and caches the exit status without
    /// blocking on readers whose pipe may still be held open.
    fn refresh_exit(&self, track: &mut AgentTerminalTrack) {
        if track.exit_status.is_some() {
            return;
        }
        #[cfg(unix)]
        if let Some(handle) = track.persistent.as_ref() {
            track.exit_status = handle.exit_status();
            return;
        }
        if let Some(child) = track.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            track.exit_status = Some(exit_status_of(&status));
            track.child = None;
            Self::reap_output_readers(track);
        }
    }

    #[cfg(test)]
    pub(crate) fn display_output(&self, terminal_id: &str) -> Option<TerminalOutputResponse> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        if let Some(track) = registry.active.get_mut(terminal_id) {
            self.refresh_exit(track);
            return Some(Self::output_response(Self::output_snapshot_for_track(track)));
        }
        registry
            .released
            .get(terminal_id)
            .map(Self::output_snapshot_for_track)
            .map(Self::output_response)
    }

    /// Kills every tracked terminal and clears the registry (app shutdown).
    pub(crate) fn kill_all(&self) {
        let registry = std::mem::take(&mut *self.inner.lock().expect("terminals poisoned"));
        for (_, mut track) in registry.active.into_iter().chain(registry.released) {
            #[cfg(unix)]
            if let Some(handle) = track.persistent.as_ref() {
                handle.kill();
            }
            if let Some(mut child) = track.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::reap_output_readers(&mut track);
        }
        #[cfg(unix)]
        self.shells.kill_all();
    }

    /// Number of tracked terminals (tests and status lines).
    #[cfg(test)]
    pub(crate) fn tracked_count(&self) -> usize {
        self.inner.lock().expect("terminals poisoned").active.len()
    }

    /// Working directory of the first tracked terminal (tests only).
    #[cfg(test)]
    pub(crate) fn tracked_cwd(&self) -> Option<PathBuf> {
        self.inner
            .lock()
            .expect("terminals poisoned")
            .active
            .values()
            .next()
            .and_then(|track| track.cwd.clone())
    }
}

fn tail_at_char_boundary(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("[tail]\n{}", &text[start..])
}
#[cfg(test)]
mod tests;
