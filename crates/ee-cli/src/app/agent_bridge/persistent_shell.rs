//! Persistent shell sessions for agent terminals (Unix).
//!
//! One shell is reused per `(session, cwd)` across `terminal/create` calls so
//! `cd`, `export`, and shell functions survive between commands. Each command
//! gets a unique end marker that carries its exit code; the reader routes all
//! output until the marker to that terminal's bounded buffer. Shells live until
//! the agent session ends; `terminal/release` only detaches a finished
//! terminal, and a still-running terminal is killed because a persistent shell
//! can only run one foreground command at a time.
//!
//! This module is Unix-only. Windows keeps the per-command process path in
//! `terminal.rs`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use ee_agent_host::AgentError;
use ee_agent_protocol::{CreateTerminalRequest, TerminalExitStatus};

use super::terminal::{BoundedOutput, TerminalOutputStream, terminal_child_env};

/// Maximum number of reusable shells for one `(session, cwd)` key.
const MAX_SHELLS_PER_KEY: usize = 4;
/// Bytes each shell reader pulls per read.
const SHELL_READ_CHUNK: usize = 4096;
/// Marker prefix; the full marker includes a unique command id and nonce.
const MARKER_PREFIX: &str = "__EE_PTY_";
/// Upper bound on waiting for shell stdout/stderr reader threads to see EOF
/// during teardown. Normal kills wake in <1 ms; this prevents a detached
/// grandchild holding inherited pipe fds from hanging editor shutdown forever.
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Shared bounded output buffer for one command.
type ShellOutput = Arc<Mutex<BoundedOutput>>;
/// One submitted command and its output buffer.
type SubmittedCommand = (PersistentCommandHandle, ShellOutput);

static NEXT_COMMAND_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

/// `(session, requested cwd, sandbox)` identity for one persistent shell.
///
/// A request without an explicit cwd keeps its own bucket so shell `cd` state
/// survives between tool calls; an explicit cwd selects a separate shell. The
/// sandbox fingerprint keeps a contained shell from ever being reused by an
/// unsandboxed request (and vice versa).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ShellKey {
    session_id: String,
    cwd: Option<PathBuf>,
    sandbox: Option<String>,
}

struct ActiveCommand {
    id: u64,
    marker: Vec<u8>,
    output: Arc<Mutex<BoundedOutput>>,
    exit_tx: watch::Sender<bool>,
}

struct ShellCore {
    active: Option<ActiveCommand>,
    completed: HashMap<u64, TerminalExitStatus>,
    alive: bool,
    /// Bytes held back because they may be the start of the active marker.
    pending: Vec<u8>,
}

impl ShellCore {
    fn new() -> Self {
        Self { active: None, completed: HashMap::new(), alive: true, pending: Vec::new() }
    }
}

/// Signals the shared reader-completion counter even if a reader thread unwinds.
struct ReaderDoneGuard {
    done: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for ReaderDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        let mut remaining = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *remaining = remaining.saturating_sub(1);
        if *remaining == 0 {
            cvar.notify_all();
        }
    }
}

/// One reusable shell process.
pub(crate) struct PersistentShell {
    pid: u32,
    killed: AtomicBool,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    core: Arc<Mutex<ShellCore>>,
    readers: Mutex<Vec<thread::JoinHandle<()>>>,
    reader_done: Arc<(Mutex<usize>, Condvar)>,
}

impl std::fmt::Debug for PersistentShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentShell").field("pid", &self.pid).finish_non_exhaustive()
    }
}

impl PersistentShell {
    #[cfg(unix)]
    fn spawn(
        cwd: &Path,
        env: &[(String, String)],
        sandbox: Option<&ee_sandbox::SandboxSpec>,
    ) -> Result<Arc<Self>, AgentError> {
        use std::os::unix::process::CommandExt;

        let shell = std::env::var("SHELL").ok().filter(|shell| {
            let path = Path::new(shell);
            !shell.is_empty() && (!path.is_absolute() || path.is_file())
        });
        let shell = shell.unwrap_or_else(|| String::from("sh"));
        let mut command = if let Some(spec) = sandbox {
            // Keep `cd`/env continuity by running the long-lived shell itself
            // inside the OS sandbox instead of splitting auto commands
            // (sandboxed, stateless) from manual commands (persistent,
            // unsandboxed).
            let probe = ee_sandbox::cached_probe();
            if !probe.available {
                return Err(AgentError::Io(format!(
                    "terminal sandbox unavailable: {}",
                    probe.summary()
                )));
            }
            let program = probe.program.clone().ok_or_else(|| {
                AgentError::Io(String::from("terminal sandbox backend path is missing"))
            })?;
            #[cfg(target_os = "linux")]
            let wrapped = ee_sandbox::bwrap_direct_command(&program, spec, &shell, &[], env)
                .map_err(|error| {
                    AgentError::Io(format!("terminal sandbox setup failed: {error}"))
                })?;
            #[cfg(target_os = "macos")]
            let wrapped = {
                let temp = std::env::temp_dir().join(format!(
                    "ee-shell-sandbox-{}-{}",
                    std::process::id(),
                    NEXT_NONCE.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&temp).map_err(|error| {
                    AgentError::Io(format!("terminal sandbox temp failed: {error}"))
                })?;
                ee_sandbox::seatbelt_direct_command(&program, spec, &shell, &[], env, &temp)
                    .map_err(|error| {
                        AgentError::Io(format!("terminal sandbox setup failed: {error}"))
                    })?
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let wrapped = return Err(AgentError::Io(String::from(
                "terminal sandbox is supported only on Linux and macOS",
            )));
            let mut command = Command::new(&wrapped.program);
            command.args(&wrapped.args);
            command.env_clear();
            if !wrapped.env.is_empty() {
                command.envs(wrapped.env.iter().map(|(name, value)| (name, value)));
            }
            command
        } else {
            let mut command = Command::new(&shell);
            command.envs(env.iter().map(|(name, value)| (name, value)));
            command
        };
        command
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Own process group so kill stops the whole command tree.
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| AgentError::Io(format!("terminal spawn failed: {error}")))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AgentError::Io(String::from("persistent terminal stdin unavailable")))?;
        let core = Arc::new(Mutex::new(ShellCore::new()));
        let expected_readers = usize::from(stdout.is_some()) + usize::from(stderr.is_some());
        let reader_done = Arc::new((Mutex::new(expected_readers), Condvar::new()));
        let mut readers = Vec::new();
        if let Some(stdout) = stdout {
            let core = core.clone();
            let guard = ReaderDoneGuard { done: reader_done.clone() };
            readers.push(
                thread::Builder::new()
                    .name(String::from("ee-agent-shell-stdout"))
                    .spawn(move || {
                        let _guard = guard;
                        read_stdout(stdout, core);
                    })
                    .map_err(|error| {
                        AgentError::Io(format!("terminal reader spawn failed: {error}"))
                    })?,
            );
        }
        if let Some(stderr) = stderr {
            let core = core.clone();
            let guard = ReaderDoneGuard { done: reader_done.clone() };
            readers.push(
                thread::Builder::new()
                    .name(String::from("ee-agent-shell-stderr"))
                    .spawn(move || {
                        let _guard = guard;
                        read_stderr(stderr, core);
                    })
                    .map_err(|error| {
                        AgentError::Io(format!("terminal reader spawn failed: {error}"))
                    })?,
            );
        }
        Ok(Arc::new(Self {
            pid,
            killed: AtomicBool::new(false),
            child: Mutex::new(child),
            stdin: Mutex::new(Some(stdin)),
            core,
            readers: Mutex::new(readers),
            reader_done,
        }))
    }

    fn is_idle(&self) -> bool {
        let core = self.core.lock().expect("persistent shell poisoned");
        core.alive && core.active.is_none()
    }

    fn is_alive(&self) -> bool {
        self.core.lock().expect("persistent shell poisoned").alive
    }

    /// Submits one command line and returns its id, output buffer, and exit
    /// polling handle.
    fn submit(
        self: &Arc<Self>,
        command_line: &str,
        cwd: Option<&Path>,
        env: &[(String, String)],
        cap: usize,
    ) -> Result<PersistentCommandHandle, AgentError> {
        let id = NEXT_COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let nonce = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
        // Defense in depth: the request path validates names before approval,
        // but the shell script below interpolates them into `export {name}=`.
        for (name, _) in env {
            if !super::terminal::validate_env_name(name) {
                return Err(AgentError::invalid_params(format!(
                    "terminal env name {name:?} is not a valid shell identifier"
                )));
            }
        }
        // The leading newline belongs to the marker so it is stripped instead
        // of becoming a spurious trailing newline in the command output.
        let marker = format!("\n{MARKER_PREFIX}{id}_{nonce}__");
        let output = Arc::new(Mutex::new(BoundedOutput::new(cap)));
        let (exit_tx, exit_rx) = watch::channel(false);
        {
            let mut core = self.core.lock().expect("persistent shell poisoned");
            if !core.alive {
                return Err(AgentError::Io(String::from("persistent terminal is closed")));
            }
            if core.active.is_some() {
                return Err(AgentError::invalid_params("persistent terminal is busy"));
            }
            core.pending.clear();
            core.active = Some(ActiveCommand {
                id,
                marker: marker.clone().into_bytes(),
                output: output.clone(),
                exit_tx,
            });
        }

        let mut script = String::new();
        for (name, value) in env {
            script.push_str("export ");
            script.push_str(name);
            script.push('=');
            script.push_str(&crate::terminal::shell_quote(value));
            script.push('\n');
        }
        if let Some(cwd) = cwd {
            script.push_str("cd ");
            script.push_str(&crate::terminal::shell_quote(cwd.to_string_lossy().as_ref()));
            script.push('\n');
        }
        script.push_str(command_line);
        script.push('\n');
        script.push_str("__ee_status=$?\n");
        script.push_str("printf '");
        script.push_str(&marker);
        script.push_str("%s\\n' \"$__ee_status\"\n");

        let write = {
            let mut stdin = self.stdin.lock().expect("persistent shell stdin poisoned");
            match stdin.as_mut() {
                Some(stdin) => stdin.write_all(script.as_bytes()),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "persistent terminal stdin closed",
                )),
            }
        };
        if let Err(error) = write {
            let mut core = self.core.lock().expect("persistent shell poisoned");
            core.active = None;
            core.alive = false;
            return Err(AgentError::Io(format!("terminal write failed: {error}")));
        }
        Ok(PersistentCommandHandle { shell: self.clone(), command_id: id, output, exit_rx })
    }

    fn exit_status(&self, command_id: u64) -> Option<TerminalExitStatus> {
        let core = self.core.lock().expect("persistent shell poisoned");
        if core.active.as_ref().is_some_and(|active| active.id == command_id) {
            return None;
        }
        core.completed.get(&command_id).cloned()
    }

    /// Kills the shell's whole process group/session, reaps the direct child,
    /// and reports any active command as signalled. Idempotent so `Drop` and
    /// explicit cleanup paths can both call it safely.
    fn kill(&self) {
        if self.killed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Close stdin before teardown so any shell process sees EOF instead of
        // waiting on stdin while still holding stdout/stderr open.
        let _ = self.stdin.lock().expect("persistent shell stdin poisoned").take();
        super::terminal::kill_process_session(self.pid);
        let mut child = self.child.lock().expect("persistent shell child poisoned");
        let _ = child.kill();
        let _ = child.wait();
        drop(child);
        let mut core = self.core.lock().expect("persistent shell poisoned");
        core.alive = false;
        if let Some(active) = core.active.take() {
            let _ = active.exit_tx.send(true);
            core.completed
                .insert(active.id, TerminalExitStatus::new().signal(Some(String::from("9"))));
        }
    }

    fn join_readers(&self) {
        let handles: Vec<_> =
            self.readers.lock().expect("shell readers poisoned").drain(..).collect();
        if handles.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.reader_done;
        let deadline = Instant::now() + READER_JOIN_TIMEOUT;
        let mut remaining = lock.lock().expect("shell reader state poisoned");
        while *remaining > 0 {
            let Some(wait) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) =
                cvar.wait_timeout(remaining, wait).expect("shell reader state poisoned");
            remaining = guard;
            if timeout.timed_out() {
                break;
            }
        }
        let all_done = *remaining == 0;
        drop(remaining);
        if all_done {
            for reader in handles {
                let _ = reader.join();
            }
        } else {
            // An escaped descendant still holds stdout/stderr open; join any
            // finished reader and detach blocked ones rather than hanging exit.
            for reader in handles {
                if reader.is_finished() {
                    let _ = reader.join();
                }
            }
        }
    }
}

impl Drop for PersistentShell {
    fn drop(&mut self) {
        self.kill();
        self.join_readers();
    }
}

/// One submitted command bound to its shell.
#[derive(Debug, Clone)]
pub(crate) struct PersistentCommandHandle {
    shell: Arc<PersistentShell>,
    command_id: u64,
    output: Arc<Mutex<BoundedOutput>>,
    exit_rx: watch::Receiver<bool>,
}

impl PersistentCommandHandle {
    /// Exit status once the shell printed the end marker.
    #[must_use]
    pub(crate) fn exit_status(&self) -> Option<TerminalExitStatus> {
        self.shell.exit_status(self.command_id)
    }

    /// Whether the command is still running.
    #[must_use]
    pub(crate) fn is_running(&self) -> bool {
        self.exit_status().is_none()
    }

    /// The bounded output buffer for this command.
    #[must_use]
    pub(crate) fn output(&self) -> Arc<Mutex<BoundedOutput>> {
        self.output.clone()
    }

    /// Completion notification for async `wait_for_exit` without polling.
    #[must_use]
    pub(crate) fn exit_signal(&self) -> watch::Receiver<bool> {
        self.exit_rx.clone()
    }

    /// Kills the shared shell (and therefore this command).
    pub(crate) fn kill(&self) {
        self.shell.kill();
    }
}

/// Pool of reusable shells keyed by `(session, cwd)`.
#[derive(Debug, Default)]
pub(crate) struct PersistentShellPool {
    shells: Mutex<HashMap<ShellKey, Vec<Arc<PersistentShell>>>>,
}

impl PersistentShellPool {
    /// Submits `request` to an idle shell for its `(session, cwd)` key,
    /// creating a shell when none is idle. Returns `None` when the key already
    /// has [`MAX_SHELLS_PER_KEY`] busy shells, letting the caller fall back to
    /// a per-command process.
    pub(crate) fn submit(
        &self,
        request: &CreateTerminalRequest,
        command_line: &str,
        cap: usize,
        sandbox: Option<&ee_sandbox::SandboxSpec>,
    ) -> Result<Option<SubmittedCommand>, AgentError> {
        // Resource limits are per-command ceilings (wall clock, CPU, RSS). A
        // long-lived shell would hold them for the whole session and its
        // monitor would watch the wrong process lifetime, so bounded commands
        // use the per-command sandbox path, which applies rlimits and the
        // process-tree monitor to exactly one command.
        if sandbox.is_some_and(|spec| spec.limits.is_enabled()) {
            return Ok(None);
        }
        super::terminal::validate_terminal_env(request)?;
        let spawn_cwd = match request.cwd.clone() {
            Some(cwd) => cwd,
            None => std::env::current_dir().map_err(|error| {
                AgentError::Io(format!("terminal working directory unavailable: {error}"))
            })?,
        };
        let sandbox_key = sandbox
            .and_then(|spec| serde_json::to_string(spec).ok())
            .or_else(|| sandbox.map(|_| String::from("sandbox")));
        let key = ShellKey {
            session_id: request.session_id.0.to_string(),
            cwd: request.cwd.clone(),
            sandbox: sandbox_key,
        };
        let env: Vec<(String, String)> = terminal_child_env(request)
            .into_iter()
            .filter(|(name, _)| !super::terminal::is_reserved_env_name(name))
            .collect();
        let env = match sandbox {
            Some(spec) => {
                let env = super::terminal_spawn::sandbox_toolchain_env(env, spec.read);
                // The sandbox backend already installed sandbox-local values for
                // these keys on the shell process; re-exporting host values here
                // would point tools back at read-only host home paths.
                env.into_iter().filter(|(name, _)| !ee_sandbox::is_sandbox_env_name(name)).collect()
            }
            None => env,
        };

        let mut shells = self.shells.lock().expect("persistent shell pool poisoned");
        let entries = shells.entry(key).or_default();
        // Drop dead shells and reuse an idle one.
        entries.retain(|shell| shell.is_alive());
        if let Some(shell) = entries.iter().find(|shell| shell.is_idle()) {
            return submit_to(shell, command_line, request.cwd.as_deref(), &env, cap);
        }
        if entries.len() >= MAX_SHELLS_PER_KEY {
            return Ok(None);
        }
        let shell = PersistentShell::spawn(&spawn_cwd, &env, sandbox)?;
        entries.push(shell.clone());
        submit_to(&shell, command_line, request.cwd.as_deref(), &env, cap)
    }

    /// Kills every pooled shell (agent session shutdown).
    pub(crate) fn kill_all(&self) {
        let shells =
            std::mem::take(&mut *self.shells.lock().expect("persistent shell pool poisoned"));
        for shell in shells.into_values().flatten() {
            shell.kill();
            shell.join_readers();
        }
    }

    #[cfg(test)]
    pub(crate) fn shell_pids(&self) -> Vec<u32> {
        self.shells
            .lock()
            .expect("persistent shell pool poisoned")
            .values()
            .flatten()
            .map(|shell| shell.pid)
            .collect()
    }
}

impl Drop for PersistentShellPool {
    fn drop(&mut self) {
        self.kill_all();
    }
}

fn submit_to(
    shell: &Arc<PersistentShell>,
    command_line: &str,
    cwd: Option<&Path>,
    env: &[(String, String)],
    cap: usize,
) -> Result<Option<SubmittedCommand>, AgentError> {
    let handle = shell.submit(command_line, cwd, env, cap)?;
    let output = handle.output();
    Ok(Some((handle, output)))
}

fn read_stdout(mut stream: impl Read, core: Arc<Mutex<ShellCore>>) {
    let mut buffer = [0u8; SHELL_READ_CHUNK];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => consume_stdout(&core, &buffer[..read]),
        }
    }
    let mut core = core.lock().expect("persistent shell poisoned");
    core.alive = false;
    if let Some(active) = core.active.take() {
        let _ = active.exit_tx.send(true);
        core.completed.insert(active.id, TerminalExitStatus::new().signal(Some(String::from("9"))));
    }
}

fn consume_stdout(core: &Arc<Mutex<ShellCore>>, bytes: &[u8]) {
    let mut core = core.lock().expect("persistent shell poisoned");
    core.pending.extend_from_slice(bytes);
    loop {
        let Some((id, marker, output, exit_tx)) = core.active.as_ref().map(|active| {
            (active.id, active.marker.clone(), active.output.clone(), active.exit_tx.clone())
        }) else {
            core.pending.clear();
            return;
        };
        let Some(marker_start) = find_bytes(&core.pending, &marker) else {
            // Keep a possible partial marker prefix at the tail.
            let keep = longest_suffix_prefix(&core.pending, &marker);
            let flush = core.pending.len().saturating_sub(keep);
            if flush > 0 {
                let chunk: Vec<u8> = core.pending.drain(..flush).collect();
                output.lock().expect("output poisoned").push(TerminalOutputStream::Stdout, &chunk);
            }
            return;
        };
        if marker_start > 0 {
            let chunk: Vec<u8> = core.pending.drain(..marker_start).collect();
            output.lock().expect("output poisoned").push(TerminalOutputStream::Stdout, &chunk);
        }
        // Drop the marker bytes themselves.
        core.pending.drain(..marker.len());
        // Exit code digits followed by '\n', possibly split across reads.
        let Some(newline) = core.pending.iter().position(|byte| *byte == b'\n') else {
            return;
        };
        let digits: Vec<u8> = core.pending.drain(..newline).collect();
        core.pending.drain(..1);
        let code = std::str::from_utf8(&digits).ok().and_then(|text| text.parse::<u32>().ok());
        core.active = None;
        core.completed.insert(id, TerminalExitStatus::new().exit_code(code));
        let _ = exit_tx.send(true);
    }
}

fn read_stderr(mut stream: impl Read, core: Arc<Mutex<ShellCore>>) {
    let mut buffer = [0u8; SHELL_READ_CHUNK];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let core = core.lock().expect("persistent shell poisoned");
                if let Some(active) = core.active.as_ref() {
                    active
                        .output
                        .lock()
                        .expect("output poisoned")
                        .push(TerminalOutputStream::Stderr, &buffer[..read]);
                }
            }
        }
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Length of the longest suffix of `bytes` that is a prefix of `marker`.
fn longest_suffix_prefix(bytes: &[u8], marker: &[u8]) -> usize {
    let max = bytes.len().min(marker.len().saturating_sub(1));
    (1..=max).rev().find(|&len| bytes[bytes.len() - len..] == marker[..len]).unwrap_or(0)
}

#[cfg(test)]
#[path = "persistent_shell_tests.rs"]
mod tests;
