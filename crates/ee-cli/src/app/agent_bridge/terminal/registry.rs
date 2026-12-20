//! Owner-scoped terminal tracking and protocol operations.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

use ee_agent_host::{AgentError, EvidenceRevision};
use ee_agent_protocol::{
    CreateTerminalRequest, CreateTerminalResponse, KillTerminalRequest, KillTerminalResponse,
    ReleaseTerminalRequest, ReleaseTerminalResponse, SessionId, TerminalExitStatus, TerminalId,
    TerminalOutputRequest, TerminalOutputResponse, WaitForTerminalExitRequest,
    WaitForTerminalExitResponse,
};

#[cfg(unix)]
use super::super::persistent_shell::{PersistentCommandHandle, PersistentShellPool};
use super::super::terminal_spawn::{spawn_sandboxed_terminal_process, spawn_terminal_process};
use super::command::{exit_status_of, terminal_command_line_for_parts};
use super::output::{BoundedOutput, TerminalOutputSnapshot};
use super::pty::PtySession;
use super::{BRIDGE_TERMINAL_OUTPUT_CAP, MAX_TERMINALS_PER_OWNER, TerminalError, TerminalKind};
use ee_sandbox::SandboxSpec;

mod pty_ops;

static NEXT_TERMINAL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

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
    pub(crate) kind: TerminalKind,
    pub(crate) name: Option<String>,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) running: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    pub(crate) elapsed_ms: u64,
    pub(crate) last_activity_ms: u64,
    pub(crate) output_revision: u64,
    pub(crate) screen_revision: u64,
    pub(crate) output_tail: String,
    pub(crate) output_total_bytes: u64,
    pub(crate) output_truncated: bool,
}

/// Snapshot seed and update watches for one human PTY attach.
#[derive(Debug)]
pub(crate) struct OwnedTerminalAttach {
    pub(crate) summary: OwnedTerminalSummary,
    pub(crate) screen: crate::app::agent_bridge::terminal::TerminalScreenResult,
    pub(crate) screen_rx: watch::Receiver<u64>,
    pub(crate) exit_rx: watch::Receiver<bool>,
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
    pub(crate) validation: Option<TerminalValidationRun>,
}

/// Host-owned association between an approved terminal and one current
/// verification revision. It never contains terminal output or model claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalValidationRun {
    /// Host ACP session whose turn evidence receives this validation result.
    pub(crate) evidence_session_id: String,
    pub(crate) revision: EvidenceRevision,
    pub(crate) selector: String,
    pub(crate) diagnostics_before: Option<u32>,
}

/// Shared metadata for one tracked terminal. Activity timestamp and output
/// revision live in the shared `BoundedOutput` used by both backends.
#[derive(Debug, Clone)]
struct TerminalMetadata {
    kind: TerminalKind,
    name: Option<String>,
    cols: u16,
    rows: u16,
    started_at: Instant,
}

#[derive(Debug)]
struct CommandBackend {
    output_readers: Vec<thread::JoinHandle<()>>,
    child: Option<Child>,
    /// Reusable shell command handle; `None` for a per-command process.
    #[cfg(unix)]
    persistent: Option<PersistentCommandHandle>,
}

impl Drop for CommandBackend {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            super::kill_process_session(child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
        self.output_readers.clear();
    }
}

#[derive(Debug)]
enum TerminalBackend {
    Command(CommandBackend),
    Pty(PtySession),
}

/// One tracked agent terminal: backend process/session, bounded output, exit status.
#[derive(Debug)]
pub(crate) struct AgentTerminalTrack {
    pub(crate) terminal_id: String,
    pub(crate) owner: TerminalOwner,
    metadata: TerminalMetadata,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) output: Arc<Mutex<BoundedOutput>>,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    exit_watch: watch::Receiver<bool>,
    backend: TerminalBackend,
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

impl Drop for AgentTerminals {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.kill_all();
        }
    }
}

impl AgentTerminals {
    fn owner_for(session_id: &SessionId, owner_agent_id: Option<&str>) -> TerminalOwner {
        TerminalOwner {
            agent_id: owner_agent_id.unwrap_or("proxy").to_string(),
            session_id: session_id.0.to_string(),
        }
    }

    /// Spawns and registers a terminal from an approved request.
    ///
    /// # Errors
    ///
    /// Fails when the command is empty, the cwd is relative, spawning fails,
    /// the owner is at its terminal cap, or the generated id already exists.
    #[cfg(test)]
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
        super::validate_terminal_env(request)?;
        if let Some(cwd) = &request.cwd
            && !cwd.is_absolute()
        {
            return Err(AgentError::invalid_params(format!(
                "terminal cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        let owner = Self::owner_for(&request.session_id, owner_agent_id);
        self.ensure_capacity(&owner)?;
        let cap = request
            .output_byte_limit
            .map(|limit| (limit as usize).min(BRIDGE_TERMINAL_OUTPUT_CAP))
            .unwrap_or(BRIDGE_TERMINAL_OUTPUT_CAP);
        let terminal_id = self.allocate_terminal_id();

        let command_line = super::terminal_command_line(request);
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

        let track = AgentTerminalTrack {
            terminal_id,
            owner,
            metadata: TerminalMetadata {
                kind: TerminalKind::Command,
                name: None,
                cols: 0,
                rows: 0,
                started_at: Instant::now(),
            },
            command: request.command.clone(),
            args: request.args.clone(),
            cwd: request.cwd.clone(),
            output,
            exit_status: None,
            exit_watch,
            backend: TerminalBackend::Command(CommandBackend {
                output_readers,
                child,
                #[cfg(unix)]
                persistent,
            }),
            released: false,
            validation: None,
        };
        let id = self.register_track(track)?;
        Ok(CreateTerminalResponse::new(TerminalId::new(id)))
    }

    fn ensure_capacity(&self, owner: &TerminalOwner) -> Result<(), AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let mut count = registry.active.values().filter(|track| &track.owner == owner).count();
        if count >= MAX_TERMINALS_PER_OWNER {
            self.reap_exited_command_tracks(&mut registry, owner);
            count = registry.active.values().filter(|track| &track.owner == owner).count();
        }
        if count >= MAX_TERMINALS_PER_OWNER {
            return Err(TerminalError::LimitReached { limit: MAX_TERMINALS_PER_OWNER }.into());
        }
        Ok(())
    }

    /// Drops exited command terminals owned by `owner` so completed commands
    /// never hold slots until explicit release. PTYs and running commands stay.
    fn reap_exited_command_tracks(
        &self,
        registry: &mut AgentTerminalRegistry,
        owner: &TerminalOwner,
    ) {
        let mut candidates = Vec::new();
        for track in registry
            .active
            .values_mut()
            .filter(|track| &track.owner == owner && track.metadata.kind == TerminalKind::Command)
        {
            self.refresh_exit(track);
            if track.exit_status.is_some() {
                candidates.push((track.metadata.started_at, track.terminal_id.clone()));
            }
        }
        candidates.sort_by_key(|(started_at, _)| *started_at);
        for (_, terminal_id) in candidates {
            if let Some(mut track) = registry.active.remove(&terminal_id) {
                let _ = Self::kill_track(&mut track);
            }
        }
    }

    fn register_track(&self, mut track: AgentTerminalTrack) -> Result<String, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let terminal_id = track.terminal_id.clone();
        if registry.active.contains_key(&terminal_id)
            || registry.released.contains_key(&terminal_id)
        {
            drop(registry);
            let _ = Self::kill_track(&mut track);
            return Err(AgentError::HandlerError("terminal id collision".into()));
        }
        let mut count =
            registry.active.values().filter(|existing| existing.owner == track.owner).count();
        if count >= MAX_TERMINALS_PER_OWNER {
            self.reap_exited_command_tracks(&mut registry, &track.owner);
            count =
                registry.active.values().filter(|existing| existing.owner == track.owner).count();
        }
        if count >= MAX_TERMINALS_PER_OWNER {
            drop(registry);
            let _ = Self::kill_track(&mut track);
            return Err(TerminalError::LimitReached { limit: MAX_TERMINALS_PER_OWNER }.into());
        }
        registry.active.insert(terminal_id.clone(), track);
        Ok(terminal_id)
    }

    /// Snapshot of the retained output and current exit status.
    ///
    /// # Errors
    ///
    /// Fails when the terminal id is unknown or belongs to another session.
    pub(crate) fn output(
        &self,
        request: &TerminalOutputRequest,
    ) -> Result<TerminalOutputResponse, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(TerminalError::NotFound.into());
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
    /// Released command terminals intentionally remain unavailable through this
    /// ownership-checked API; their display snapshot stays test/UI-private.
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
            return Err(TerminalError::NotFound.into());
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
                    return Err(TerminalError::NotFound.into());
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
    pub(crate) fn completion(
        &self,
        request: &WaitForTerminalExitRequest,
    ) -> Result<TerminalCompletion, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.0.as_ref()) else {
            return Err(TerminalError::NotFound.into());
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
            command: terminal_command_line_for_parts(&track.command, &track.args),
            exit_code,
            elapsed_ms: snapshot.elapsed_ms,
            output_truncated: snapshot.truncated,
            validation: track.validation.clone(),
        })
    }

    /// Associates an approved terminal with current write verification.
    pub(crate) fn register_validation_run(
        &self,
        terminal_id: &TerminalId,
        session_id: &SessionId,
        validation: TerminalValidationRun,
    ) -> Result<(), AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id.0.as_ref()) else {
            return Err(TerminalError::NotFound.into());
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
            return Err(TerminalError::NotFound.into());
        };
        self.validate_owner(track, &request.session_id)?;
        Self::kill_track(track)?;
        Ok(KillTerminalResponse::new())
    }

    /// Releases host tracking; kills the process when still running.
    ///
    /// Command terminals retain their display-only snapshot for existing UI
    /// behavior. PTY terminals drop their backend and retained output/resources.
    ///
    /// # Errors
    ///
    /// Fails for unknown terminals.
    pub(crate) fn release(
        &self,
        request: &ReleaseTerminalRequest,
    ) -> Result<ReleaseTerminalResponse, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(existing) = registry.active.get(request.terminal_id.0.as_ref()) else {
            return Err(TerminalError::NotFound.into());
        };
        self.validate_owner(existing, &request.session_id)?;
        let mut track = registry
            .active
            .remove(request.terminal_id.0.as_ref())
            .expect("validated active terminal");
        Self::kill_track(&mut track)?;
        if track.metadata.kind == TerminalKind::Command {
            track.released = true;
            registry.released.insert(track.terminal_id.clone(), track);
        }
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
            Err(TerminalError::NotOwned.into())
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

    /// Verifies that one active terminal exists and belongs to this exact
    /// agent/session owner. Proxy-scoped operations use this before forwarding
    /// to protocol request types that carry only a session id.
    pub(crate) fn ensure_owner(
        &self,
        terminal_id: &str,
        owner: &TerminalOwner,
    ) -> Result<(), AgentError> {
        let registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get(terminal_id) else {
            return Err(TerminalError::NotFound.into());
        };
        if &track.owner == owner { Ok(()) } else { Err(TerminalError::NotOwned.into()) }
    }

    /// Lists only active terminals owned by exact agent/session identity.
    /// Output remains byte-bounded and terminal environment is never exposed.
    pub(crate) fn list_owned(
        &self,
        owner: &TerminalOwner,
        tail_bytes: usize,
    ) -> Vec<OwnedTerminalSummary> {
        let tail_bytes = tail_bytes.min(BRIDGE_TERMINAL_OUTPUT_CAP);
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let mut terminals = registry
            .active
            .values_mut()
            .filter(|track| &track.owner == owner)
            .map(|track| {
                self.refresh_exit(track);
                Self::summary_for_track(track, tail_bytes)
            })
            .collect::<Vec<_>>();
        terminals.sort_by(|left, right| left.terminal_id.cmp(&right.terminal_id));
        terminals
    }

    /// Builds one bounded display summary for an already-refreshed track.
    pub(super) fn summary_for_track(
        track: &AgentTerminalTrack,
        tail_bytes: usize,
    ) -> OwnedTerminalSummary {
        let output = track.output.lock().expect("output poisoned");
        let screen_revision = match &track.backend {
            TerminalBackend::Pty(session) => session.screen_revision(),
            TerminalBackend::Command(_) => 0,
        };
        let now = Instant::now();
        OwnedTerminalSummary {
            terminal_id: track.terminal_id.clone(),
            kind: track.metadata.kind,
            name: track.metadata.name.clone(),
            command: track.command.clone(),
            args: track.args.clone(),
            cwd: track.cwd.clone(),
            cols: track.metadata.cols,
            rows: track.metadata.rows,
            running: track.exit_status.is_none(),
            exit_status: track.exit_status.clone(),
            elapsed_ms: u64::try_from(track.metadata.started_at.elapsed().as_millis())
                .unwrap_or(u64::MAX),
            last_activity_ms: u64::try_from(
                now.saturating_duration_since(output.last_activity_at()).as_millis(),
            )
            .unwrap_or(u64::MAX),
            output_revision: output.revision(),
            screen_revision,
            output_tail: output.tail_string(tail_bytes),
            output_total_bytes: output.total(),
            output_truncated: output.truncated(),
        }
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
            return Err(TerminalError::NotFound.into());
        };
        if &track.owner != owner {
            return Err(TerminalError::NotOwned.into());
        }
        self.refresh_exit(track);
        match &mut track.backend {
            TerminalBackend::Command(command) => {
                #[cfg(unix)]
                if let Some(handle) = command.persistent.as_ref() {
                    if handle.is_running() {
                        handle.kill();
                        return Ok(OwnedTerminalStop::StopRequested);
                    }
                    return Ok(OwnedTerminalStop::AlreadyExited);
                }
                let Some(child) = command.child.as_mut() else {
                    return Ok(OwnedTerminalStop::AlreadyExited);
                };
                child
                    .kill()
                    .map_err(|error| AgentError::Io(format!("terminal stop failed: {error}")))?;
                Ok(OwnedTerminalStop::StopRequested)
            }
            TerminalBackend::Pty(session) => {
                // An exited shell can still leave job-control descendants
                // holding the PTY session; always kill the session.
                session.signal_stop();
                if track.exit_status.is_none() {
                    Ok(OwnedTerminalStop::StopRequested)
                } else {
                    Ok(OwnedTerminalStop::AlreadyExited)
                }
            }
        }
    }

    fn kill_track(track: &mut AgentTerminalTrack) -> Result<(), AgentError> {
        match &mut track.backend {
            TerminalBackend::Command(command) => {
                #[cfg(unix)]
                if let Some(handle) = command.persistent.as_ref() {
                    // Only a still-running command needs the shared shell killed; a
                    // finished command leaves the shell alive for the next call.
                    if handle.is_running() {
                        handle.kill();
                        track.exit_status = handle.exit_status();
                    }
                    let ready = *track.exit_watch.borrow();
                    reap_command_output_readers(command, ready);
                    return Ok(());
                }
                if let Some(child) = command.child.as_mut() {
                    #[cfg(unix)]
                    super::kill_process_session(child.id());
                    child.kill().map_err(|error| {
                        AgentError::Io(format!("terminal kill failed: {error}"))
                    })?;
                    let status = child.wait().map_err(|error| {
                        AgentError::Io(format!("terminal wait failed: {error}"))
                    })?;
                    track.exit_status = Some(exit_status_of(&status));
                    command.child = None;
                }
                let ready = *track.exit_watch.borrow();
                reap_command_output_readers(command, ready);
                Ok(())
            }
            TerminalBackend::Pty(session) => session.kill_and_reap(&mut track.exit_status),
        }
    }

    #[cfg(test)]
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
            output_revision: output.revision(),
            exit_status: track.exit_status.clone(),
            running: track.exit_status.is_none(),
            elapsed_ms: track
                .metadata
                .started_at
                .elapsed()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
        }
    }

    /// Reaps the child when it exited and caches the exit status without
    /// blocking on readers whose pipe may still be held open.
    pub(super) fn refresh_exit(&self, track: &mut AgentTerminalTrack) {
        if track.exit_status.is_some() {
            return;
        }
        match &mut track.backend {
            TerminalBackend::Command(command) => {
                #[cfg(unix)]
                if let Some(handle) = command.persistent.as_ref() {
                    track.exit_status = handle.exit_status();
                    return;
                }
                let exited = if let Some(child) = command.child.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            track.exit_status = Some(exit_status_of(&status));
                            command.child = None;
                            true
                        }
                        Ok(None) | Err(_) => false,
                    }
                } else {
                    false
                };
                if exited {
                    let ready = *track.exit_watch.borrow();
                    reap_command_output_readers(command, ready);
                }
            }
            TerminalBackend::Pty(session) => {
                track.exit_status = session.exit_status();
            }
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

    /// Kills and drops one tracked terminal regardless of owner (connection cleanup).
    pub(crate) fn force_release(&self, terminal_id: &str) {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        if let Some(mut track) = registry.active.remove(terminal_id) {
            let _ = Self::kill_track(&mut track);
        }
        registry.released.remove(terminal_id);
    }

    /// Kills and drops every active terminal owned by one ACP session id.
    pub(crate) fn force_release_owned_session(&self, session_id: &str) {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let ids = registry
            .active
            .iter()
            .filter(|(_, track)| track.owner.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            if let Some(mut track) = registry.active.remove(&id) {
                let _ = Self::kill_track(&mut track);
            }
        }
        registry.released.retain(|_, track| track.owner.session_id != session_id);
    }

    /// Kills every tracked terminal and clears the registry (app shutdown).
    pub(crate) fn kill_all(&self) {
        let registry = std::mem::take(&mut *self.inner.lock().expect("terminals poisoned"));
        for (_, mut track) in registry.active.into_iter().chain(registry.released) {
            let _ = Self::kill_track(&mut track);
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

fn reap_command_output_readers(command: &mut CommandBackend, ready: bool) {
    if ready {
        for reader in command.output_readers.drain(..) {
            let _ = reader.join();
        }
    } else {
        command.output_readers.clear();
    }
}
