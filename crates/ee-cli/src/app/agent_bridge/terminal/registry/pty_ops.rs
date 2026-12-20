//! PTY terminal registry operations.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use ee_agent_host::AgentError;
use ee_sandbox::SandboxSpec;

use super::super::command::{
    is_reserved_env_name, is_secret_env_key, terminal_child_env_for_parts,
    validate_terminal_env_pairs,
};
use super::super::output::{BoundedOutput, TerminalOutputSnapshot};
use super::super::pty::{PtySession, PtySpawnConfig, ensure_pty_term, resolve_pty_shell};
use super::super::{
    BRIDGE_TERMINAL_OUTPUT_CAP, MAX_PTY_INPUT_BYTES, MAX_WAIT_ACTIVITY_TIMEOUT_MS,
    TerminalActivityKind, TerminalError, TerminalInputRequest, TerminalInputResult, TerminalKind,
    TerminalOpenRequest, TerminalResizeRequest, TerminalResizeResult, TerminalScreenRequest,
    TerminalScreenResult, TerminalWaitActivityRequest, TerminalWaitActivityResult, clamp_pty_size,
};
use super::{
    AgentTerminalTrack, AgentTerminals, OwnedTerminalAttach, TerminalBackend, TerminalMetadata,
    TerminalOwner,
};

const PTY_INPUT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

impl AgentTerminals {
    /// Opens one owned interactive PTY session with direct argv execution.
    pub(crate) fn open_pty(
        &self,
        request: &TerminalOpenRequest,
        owner_agent_id: Option<&str>,
        sandbox: Option<&SandboxSpec>,
    ) -> Result<String, AgentError> {
        validate_terminal_env_pairs(&request.env)?;
        if request.env.iter().any(|(name, _)| is_secret_env_key(name)) {
            return Err(AgentError::invalid_params(
                "secret-like environment keys are not allowed in the ee proxy",
            ));
        }
        if let Some(cwd) = &request.cwd
            && !cwd.is_absolute()
        {
            return Err(AgentError::invalid_params(format!(
                "terminal cwd must be absolute, got {}",
                cwd.display()
            )));
        }
        let (program, args) = match &request.command {
            Some(command) => {
                if command.trim().is_empty() {
                    return Err(AgentError::invalid_params("terminal command must not be empty"));
                }
                (command.clone(), request.args.clone())
            }
            None => {
                (resolve_pty_shell(std::env::var("SHELL").ok().as_deref()), request.args.clone())
            }
        };
        let (cols, rows) = clamp_pty_size(request.cols, request.rows);
        let owner = Self::owner_for(&request.session_id, owner_agent_id);
        self.ensure_capacity(&owner)?;
        let cap = request
            .output_byte_limit
            .map(|limit| (limit as usize).min(BRIDGE_TERMINAL_OUTPUT_CAP))
            .unwrap_or(BRIDGE_TERMINAL_OUTPUT_CAP);
        let mut env = terminal_child_env_for_parts(&program, &args, &request.env)
            .into_iter()
            .filter(|(name, _)| !is_reserved_env_name(name))
            .collect::<Vec<_>>();
        ensure_pty_term(&mut env);
        if let Some(spec) = sandbox {
            env = super::super::super::terminal_spawn::sandbox_toolchain_env(env, spec.read);
        }

        let output = Arc::new(Mutex::new(BoundedOutput::new(cap)));
        let (exit_tx, exit_watch) = watch::channel(false);
        let cwd_path = request.cwd.as_deref().unwrap_or_else(|| Path::new("."));
        let spawn_config = PtySpawnConfig {
            program: &program,
            args: &args,
            env: &env,
            cwd: cwd_path,
            cols,
            rows,
            sandbox,
        };
        let session = PtySession::spawn(&spawn_config, Arc::clone(&output), exit_tx)?;
        let terminal_id = self.allocate_terminal_id();
        let track = AgentTerminalTrack {
            terminal_id,
            owner,
            metadata: TerminalMetadata {
                kind: TerminalKind::Pty,
                name: request.name.clone(),
                cols,
                rows,
                started_at: Instant::now(),
            },
            command: program,
            args,
            cwd: request.cwd.clone(),
            output,
            exit_status: None,
            exit_watch,
            backend: TerminalBackend::Pty(session),
            released: false,
            validation: None,
        };
        self.register_track(track)
    }

    /// Snapshot retained output chunks strictly after `since_seq`.
    pub(crate) fn output_since(
        &self,
        request: &ee_agent_protocol::TerminalOutputRequest,
        since_seq: u64,
    ) -> Result<TerminalOutputSnapshot, AgentError> {
        let mut snapshot = self.output_snapshot(request)?;
        snapshot.chunks.retain(|chunk| chunk.sequence > since_seq);
        snapshot.combined_output =
            snapshot.chunks.iter().map(|chunk| chunk.text.as_str()).collect();
        Ok(snapshot)
    }

    /// Writes bounded raw input bytes to one owned running PTY.
    pub(crate) fn input(
        &self,
        request: &TerminalInputRequest,
    ) -> Result<TerminalInputResult, AgentError> {
        validate_input_bytes(&request.bytes)?;
        let (input, output) = {
            let mut registry = self.inner.lock().expect("terminals poisoned");
            let Some(track) = registry.active.get_mut(request.terminal_id.as_str()) else {
                return Err(TerminalError::NotFound.into());
            };
            self.validate_owner(track, &request.session_id)?;
            self.refresh_exit(track);
            pty_input_handle(track)?
        };
        write_input(&input, &output, &request.bytes)
    }

    /// Writes bounded raw input bytes to one PTY after exact local owner checks.
    pub(crate) fn input_owned(
        &self,
        owner: &TerminalOwner,
        terminal_id: &str,
        bytes: &[u8],
    ) -> Result<TerminalInputResult, AgentError> {
        validate_input_bytes(bytes)?;
        let (input, output) = {
            let mut registry = self.inner.lock().expect("terminals poisoned");
            let Some(track) = registry.active.get_mut(terminal_id) else {
                return Err(TerminalError::NotFound.into());
            };
            if &track.owner != owner {
                return Err(TerminalError::NotOwned.into());
            }
            self.refresh_exit(track);
            pty_input_handle(track)?
        };
        write_input(&input, &output, bytes)
    }

    /// Resizes one owned PTY, clamping geometry and updating screen state.
    pub(crate) fn resize(
        &self,
        request: &TerminalResizeRequest,
    ) -> Result<TerminalResizeResult, AgentError> {
        let (cols, rows) = clamp_pty_size(Some(request.cols), Some(request.rows));
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.as_str()) else {
            return Err(TerminalError::NotFound.into());
        };
        self.validate_owner(track, &request.session_id)?;
        self.refresh_exit(track);
        resize_pty_track(track, cols, rows)
    }

    /// Resizes one PTY after exact local owner checks, clamping geometry.
    pub(crate) fn resize_owned(
        &self,
        owner: &TerminalOwner,
        terminal_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeResult, AgentError> {
        let (cols, rows) = clamp_pty_size(Some(cols), Some(rows));
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id) else {
            return Err(TerminalError::NotFound.into());
        };
        if &track.owner != owner {
            return Err(TerminalError::NotOwned.into());
        }
        self.refresh_exit(track);
        resize_pty_track(track, cols, rows)
    }

    /// Returns one bounded rendered screen snapshot for an owned PTY.
    pub(crate) fn screen(
        &self,
        request: &TerminalScreenRequest,
    ) -> Result<TerminalScreenResult, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(request.terminal_id.as_str()) else {
            return Err(TerminalError::NotFound.into());
        };
        self.validate_owner(track, &request.session_id)?;
        self.refresh_exit(track);
        Self::screen_snapshot_for_track(track)
    }

    /// Returns one bounded screen snapshot for an exact-owned PTY, for local UI attach.
    pub(crate) fn screen_owned(
        &self,
        owner: &super::TerminalOwner,
        terminal_id: &str,
    ) -> Result<TerminalScreenResult, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id) else {
            return Err(TerminalError::NotFound.into());
        };
        if &track.owner != owner {
            return Err(TerminalError::NotOwned.into());
        }
        self.refresh_exit(track);
        Self::screen_snapshot_for_track(track)
    }

    /// Seeds one human live screen attach after exact ownership checks.
    pub(crate) fn attach_owned(
        &self,
        owner: &super::TerminalOwner,
        terminal_id: &str,
    ) -> Result<OwnedTerminalAttach, AgentError> {
        let mut registry = self.inner.lock().expect("terminals poisoned");
        let Some(track) = registry.active.get_mut(terminal_id) else {
            return Err(TerminalError::NotFound.into());
        };
        if &track.owner != owner {
            return Err(TerminalError::NotOwned.into());
        }
        self.refresh_exit(track);
        let TerminalBackend::Pty(session) = &track.backend else {
            return Err(TerminalError::KindMismatch.into());
        };
        let summary = Self::summary_for_track(track, 0);
        let screen_rx = session.subscribe_screen();
        let exit_rx = track.exit_watch.clone();
        let screen = Self::screen_snapshot_for_track(track)?;
        Ok(OwnedTerminalAttach { summary, screen, screen_rx, exit_rx })
    }

    fn screen_snapshot_for_track(
        track: &AgentTerminalTrack,
    ) -> Result<TerminalScreenResult, AgentError> {
        let TerminalBackend::Pty(session) = &track.backend else {
            return Err(TerminalError::KindMismatch.into());
        };
        let output_revision = track.output.lock().expect("output poisoned").revision();
        let running = track.exit_status.is_none();
        let exit_status = track.exit_status.clone();
        Ok(session.screen_snapshot(running, exit_status, output_revision))
    }

    /// Waits for bounded output/screen/exit activity on one owned terminal.
    pub(crate) async fn wait_activity(
        &self,
        request: &TerminalWaitActivityRequest,
    ) -> Result<TerminalWaitActivityResult, AgentError> {
        let started = Instant::now();
        let timeout_ms = request.timeout_ms.min(MAX_WAIT_ACTIVITY_TIMEOUT_MS);
        let deadline = started + Duration::from_millis(timeout_ms);
        let mut output_target = request.after_output_sequence;
        let mut screen_target = request.after_screen_revision;

        loop {
            let (
                output_revision,
                screen_revision,
                running,
                exit_status,
                mut activity_rx,
                mut exit_rx,
                exit_signal,
                is_pty,
            ) = {
                let mut registry = self.inner.lock().expect("terminals poisoned");
                let Some(track) = registry.active.get_mut(request.terminal_id.as_str()) else {
                    return Err(TerminalError::NotFound.into());
                };
                self.validate_owner(track, &request.session_id)?;
                self.refresh_exit(track);
                let (output_revision, activity_rx) = {
                    let output = track.output.lock().expect("output poisoned");
                    (output.revision(), output.subscribe_activity())
                };
                let (screen_revision, is_pty) = match &track.backend {
                    TerminalBackend::Pty(session) => (session.screen_revision(), true),
                    TerminalBackend::Command(_) => (0, false),
                };
                let exit_signal = *track.exit_watch.borrow();
                (
                    output_revision,
                    screen_revision,
                    track.exit_status.is_none(),
                    track.exit_status.clone(),
                    activity_rx,
                    track.exit_watch.clone(),
                    exit_signal,
                    is_pty,
                )
            };

            if output_target.is_none() {
                output_target = Some(output_revision);
            }
            if screen_target.is_none() {
                screen_target = Some(screen_revision);
            }
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let activity = if !running {
                Some(TerminalActivityKind::Exit)
            } else if output_revision > output_target.unwrap_or(0) {
                Some(TerminalActivityKind::Output)
            } else if screen_revision > screen_target.unwrap_or(0) {
                Some(TerminalActivityKind::Screen)
            } else {
                None
            };
            if let Some(activity) = activity {
                return Ok(TerminalWaitActivityResult {
                    activity,
                    output_sequence: output_revision,
                    screen_revision,
                    running,
                    exit_status,
                    elapsed_ms,
                });
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(TerminalWaitActivityResult {
                    activity: TerminalActivityKind::Timeout,
                    output_sequence: output_revision,
                    screen_revision,
                    running,
                    exit_status,
                    elapsed_ms,
                });
            }

            let wait = async {
                if !is_pty {
                    // Command-mode readers signal EOF, not child reaping; poll
                    // the tracked exit status so a silent child exit observed
                    // while a descendant still holds a pipe wakes promptly.
                    tokio::select! {
                        changed = activity_rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                        changed = exit_rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                } else if exit_signal {
                    tokio::select! {
                        changed = activity_rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                    }
                } else {
                    tokio::select! {
                        changed = activity_rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                        changed = exit_rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                    }
                }
            };
            let _ = tokio::time::timeout(remaining, wait).await;
        }
    }

    /// Test-only: OS pid of one tracked PTY session.
    #[cfg(test)]
    pub(crate) fn pty_pid_for_test(&self, terminal_id: &str) -> Option<u32> {
        let registry = self.inner.lock().expect("terminals poisoned");
        let track = registry.active.get(terminal_id)?;
        match &track.backend {
            TerminalBackend::Pty(session) => session.pid_for_test(),
            TerminalBackend::Command(_) => None,
        }
    }
}

fn validate_input_bytes(bytes: &[u8]) -> Result<(), AgentError> {
    if bytes.len() > MAX_PTY_INPUT_BYTES {
        return Err(AgentError::invalid_params(format!(
            "terminal input exceeds {MAX_PTY_INPUT_BYTES} byte cap"
        )));
    }
    std::str::from_utf8(bytes)
        .map_err(|error| AgentError::invalid_params(format!("invalid UTF-8 input: {error}")))?;
    Ok(())
}

fn pty_input_handle(
    track: &AgentTerminalTrack,
) -> Result<(super::super::pty::PtyInput, Arc<Mutex<BoundedOutput>>), AgentError> {
    let TerminalBackend::Pty(session) = &track.backend else {
        return Err(TerminalError::KindMismatch.into());
    };
    if track.exit_status.is_some() || session.exit_status().is_some() {
        return Err(AgentError::invalid_params("terminal is not running"));
    }
    Ok((session.input_handle(), Arc::clone(&track.output)))
}

/// Shared writer mutex serializes human edit keys/pastes with agent
/// `ee_terminal_input` calls at call boundaries; neither side locks the other
/// out of the session.
fn write_input(
    input: &super::super::pty::PtyInput,
    output: &Arc<Mutex<BoundedOutput>>,
    bytes: &[u8],
) -> Result<TerminalInputResult, AgentError> {
    input.write_all(bytes, PTY_INPUT_WRITE_TIMEOUT)?;
    output.lock().expect("output poisoned").touch();
    Ok(TerminalInputResult { bytes_written: bytes.len() })
}

fn resize_pty_track(
    track: &mut AgentTerminalTrack,
    cols: u16,
    rows: u16,
) -> Result<TerminalResizeResult, AgentError> {
    let TerminalBackend::Pty(session) = &track.backend else {
        return Err(TerminalError::KindMismatch.into());
    };
    if track.exit_status.is_some() {
        return Err(AgentError::invalid_params("terminal is not running"));
    }
    let revision = session.resize(cols, rows)?;
    track.metadata.cols = cols;
    track.metadata.rows = rows;
    Ok(TerminalResizeResult { cols, rows, revision })
}
