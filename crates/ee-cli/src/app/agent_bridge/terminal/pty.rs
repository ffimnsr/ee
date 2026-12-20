//! PTY-backed interactive terminal sessions.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use ee_agent_host::AgentError;
use ee_agent_protocol::TerminalExitStatus;
use ee_sandbox::{ProcessLimits, SandboxSpec};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtyPair, PtySize};
use tokio::sync::watch;

use super::output::{BoundedOutput, TerminalOutputStream};
use super::{PTY_SCROLLBACK_ROWS, TerminalScreenResult};

/// Resolves the default PTY shell from `$SHELL`, falling back to `/bin/sh`.
#[must_use]
pub(crate) fn resolve_pty_shell(shell_env: Option<&str>) -> String {
    shell_env
        .filter(|shell| {
            !shell.is_empty()
                && Path::new(shell).is_absolute()
                && is_executable_file(Path::new(shell))
        })
        .map_or_else(|| String::from("/bin/sh"), str::to_owned)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Adds the default xterm terminfo entry when the child environment lacks `TERM`.
pub(super) fn ensure_pty_term(env: &mut Vec<(String, String)>) {
    if !env.iter().any(|(name, _)| name == "TERM") {
        env.push((String::from("TERM"), String::from("xterm-256color")));
    }
}

/// Inputs for spawning one PTY session.
pub(super) struct PtySpawnConfig<'a> {
    pub(super) program: &'a str,
    pub(super) args: &'a [String],
    pub(super) env: &'a [(String, String)],
    pub(super) cwd: &'a Path,
    pub(super) cols: u16,
    pub(super) rows: u16,
    pub(super) sandbox: Option<&'a SandboxSpec>,
}

struct PtyScreenState {
    parser: vt100::Parser,
    revision: u64,
}

impl PtyScreenState {
    fn new(rows: u16, cols: u16) -> Self {
        Self { parser: vt100::Parser::new(rows, cols, PTY_SCROLLBACK_ROWS), revision: 0 }
    }

    fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.revision = self.revision.saturating_add(1);
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(rows, cols);
        self.revision = self.revision.saturating_add(1);
    }

    fn snapshot(
        &self,
        running: bool,
        exit_status: Option<TerminalExitStatus>,
        output_revision: u64,
    ) -> TerminalScreenResult {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        TerminalScreenResult {
            text: screen.contents(),
            cols,
            rows,
            cursor_row,
            cursor_col,
            alternate_screen: screen.alternate_screen(),
            revision: self.revision,
            output_revision,
            running,
            exit_status,
        }
    }
}

struct PtyEffects {
    screen: PtyScreenState,
    exit_status: Option<TerminalExitStatus>,
    screen_tx: watch::Sender<u64>,
}

/// Live PTY process, screen parser, reader/reaper workers, and bounded output.
/// Cloneable bounded input handle for one live PTY.
#[derive(Clone)]
pub(super) struct PtyInput {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master_fd: Option<i32>,
}

impl PtyInput {
    /// Writes bounded bytes without allowing a non-reading child to block the
    /// caller indefinitely.
    pub(super) fn write_all(&self, bytes: &[u8], timeout: Duration) -> Result<(), AgentError> {
        #[cfg(not(unix))]
        let _ = timeout;
        #[cfg(unix)]
        if let Some(fd) = self.master_fd {
            let _guard = self.writer.lock().expect("pty writer poisoned");
            return write_fd_bounded(fd, bytes, timeout);
        }
        let mut writer = self.writer.lock().expect("pty writer poisoned");
        writer
            .write_all(bytes)
            .map_err(|error| AgentError::Io(format!("terminal input failed: {error}")))?;
        writer
            .flush()
            .map_err(|error| AgentError::Io(format!("terminal input failed: {error}")))?;
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn write_fd_bounded(
    fd: std::os::fd::RawFd,
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + timeout;
    let mut written = 0usize;
    while written < bytes.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(AgentError::Io(format!(
                "terminal input timed out after {} ms",
                timeout.as_millis()
            )));
        }
        let wait_ms = i32::try_from(remaining.as_millis().clamp(1, 100)).unwrap_or(100);
        let mut poll_fd = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll_fd, 1, wait_ms) };
        if ready == 0 {
            continue;
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(AgentError::Io(format!("terminal input failed: {error}")));
        }
        if poll_fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(AgentError::Io(String::from("terminal input failed: PTY closed")));
        }
        if poll_fd.revents & libc::POLLOUT == 0 {
            continue;
        }
        let end = (written + 4096).min(bytes.len());
        let chunk = &bytes[written..end];
        let count = unsafe { libc::write(fd, chunk.as_ptr().cast::<libc::c_void>(), chunk.len()) };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            if matches!(
                error.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(AgentError::Io(format!("terminal input failed: {error}")));
        }
        if count == 0 {
            return Err(AgentError::Io(String::from("terminal input failed: PTY closed")));
        }
        written += count as usize;
    }
    Ok(())
}

pub(super) struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master_fd: Option<i32>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    effects: Arc<Mutex<PtyEffects>>,
    output: Arc<Mutex<BoundedOutput>>,
    reader: Option<thread::JoinHandle<()>>,
    reader_shutdown: Arc<AtomicBool>,
    wait: Option<thread::JoinHandle<()>>,
    monitor: Option<thread::JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    sandbox_temp: Option<PathBuf>,
    pid: Option<u32>,
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if self.wait.is_some() || self.reader.is_some() || self.monitor.is_some() {
            let mut status = None;
            let _ = self.kill_and_reap(&mut status);
        }
        self.reader_shutdown.store(true, Ordering::Release);
        #[cfg(target_os = "macos")]
        if let Some(path) = self.sandbox_temp.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

impl std::fmt::Debug for PtySession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PtySession")
            .field("pid", &self.pid)
            .field("reading", &self.reader.is_some())
            .field("waiting", &self.wait.is_some())
            .finish_non_exhaustive()
    }
}

impl PtySession {
    /// Spawns a direct-argv PTY session and starts reader, reaper, and optional
    /// resource-limit workers.
    pub(super) fn spawn(
        config: &PtySpawnConfig<'_>,
        output: Arc<Mutex<BoundedOutput>>,
        exit_tx: watch::Sender<bool>,
    ) -> Result<Self, AgentError> {
        let (builder, sandbox_temp) = build_pty_command(config)?;
        #[cfg(not(target_os = "macos"))]
        let _ = &sandbox_temp;
        let pty_system = portable_pty::native_pty_system();
        let PtyPair { slave, master } = pty_system
            .openpty(PtySize {
                rows: config.rows,
                cols: config.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| AgentError::Io(format!("PTY allocation failed: {error}")))?;
        let reader = master
            .try_clone_reader()
            .map_err(|error| AgentError::Io(format!("PTY reader setup failed: {error}")))?;
        let writer = master
            .take_writer()
            .map_err(|error| AgentError::Io(format!("PTY writer setup failed: {error}")))?;
        let child = slave
            .spawn_command(builder)
            .map_err(|error| AgentError::Io(format!("PTY spawn failed: {error}")))?;
        drop(slave);

        let pid = child.process_id();
        let killer = child.clone_killer();
        let (screen_tx, _) = watch::channel(0u64);
        let effects = Arc::new(Mutex::new(PtyEffects {
            screen: PtyScreenState::new(config.rows, config.cols),
            exit_status: None,
            screen_tx,
        }));

        let shutdown = Arc::new(AtomicBool::new(false));
        let monitor = match (config.sandbox, pid) {
            (Some(spec), Some(pid)) if spec.limits.is_enabled() => {
                apply_pty_process_limits(pid, spec.limits);
                Some(super::super::terminal_spawn::spawn_limit_monitor_with_shutdown(
                    pid,
                    spec.limits,
                    Arc::clone(&shutdown),
                ))
            }
            _ => None,
        };
        let master_fd: Option<i32> = {
            #[cfg(unix)]
            {
                master.as_raw_fd()
            }
            #[cfg(not(unix))]
            {
                None
            }
        };
        #[cfg(unix)]
        if let Some(fd) = master_fd {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        let reader_done = Arc::new((Mutex::new(false), Condvar::new()));
        let reader_handle = spawn_pty_reader(
            reader,
            Arc::clone(&output),
            Arc::clone(&effects),
            Arc::clone(&shutdown),
            Arc::clone(&reader_done),
            master_fd,
        );
        let wait_handle = spawn_pty_waiter(
            child,
            Arc::clone(&effects),
            Arc::clone(&output),
            exit_tx,
            reader_done,
        );
        Ok(Self {
            master,
            writer: Arc::new(Mutex::new(writer)),
            master_fd,
            killer: Mutex::new(killer),
            effects,
            output,
            reader: Some(reader_handle),
            reader_shutdown: shutdown,
            wait: Some(wait_handle),
            monitor,
            #[cfg(target_os = "macos")]
            sandbox_temp,
            pid,
        })
    }

    /// Cloned bounded input handle for serialized writes.
    pub(super) fn input_handle(&self) -> PtyInput {
        PtyInput { writer: Arc::clone(&self.writer), master_fd: self.master_fd }
    }

    /// Test-only: OS pid of the session leader.
    #[cfg(test)]
    pub(super) fn pid_for_test(&self) -> Option<u32> {
        self.pid
    }

    /// Current shared exit status, if the process exited.
    pub(super) fn exit_status(&self) -> Option<TerminalExitStatus> {
        self.effects.lock().expect("pty state poisoned").exit_status.clone()
    }

    /// Current monotonic screen revision.
    pub(super) fn screen_revision(&self) -> u64 {
        self.effects.lock().expect("pty state poisoned").screen.revision
    }

    /// Subscribes to screen revision changes for live human attach.
    pub(super) fn subscribe_screen(&self) -> watch::Receiver<u64> {
        self.effects.lock().expect("pty state poisoned").screen_tx.subscribe()
    }

    /// Builds one rendered screen snapshot with current dims/cursor/mode.
    pub(super) fn screen_snapshot(
        &self,
        running: bool,
        exit_status: Option<TerminalExitStatus>,
        output_revision: u64,
    ) -> TerminalScreenResult {
        self.effects.lock().expect("pty state poisoned").screen.snapshot(
            running,
            exit_status,
            output_revision,
        )
    }

    /// Resizes the kernel PTY, parser, and state revision.
    pub(super) fn resize(&self, cols: u16, rows: u16) -> Result<u64, AgentError> {
        if self.effects.lock().expect("pty state poisoned").exit_status.is_some() {
            return Err(AgentError::invalid_params("terminal is not running"));
        }
        self.master
            .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|error| AgentError::Io(format!("PTY resize failed: {error}")))?;
        let revision = {
            let mut effects = self.effects.lock().expect("pty state poisoned");
            effects.screen.resize(rows, cols);
            let revision = effects.screen.revision;
            effects.screen_tx.send_replace(revision);
            revision
        };
        self.output.lock().expect("output poisoned").touch();
        Ok(revision)
    }

    /// Signals the process group and session without waiting. A shell that
    /// already exited may still have session descendants holding the PTY.
    pub(super) fn signal_stop(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            super::kill_process_session(pid);
            if let Some(foreground) = self.master.process_group_leader()
                && foreground > 0
                && foreground as u32 != pid
            {
                unsafe {
                    libc::kill(-foreground, libc::SIGKILL);
                }
            }
            return;
        }
        #[cfg(not(unix))]
        if self.exit_status().is_some() {
            return;
        }
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
    }

    /// Kills the process session and joins the reaper.
    pub(super) fn kill_and_reap(
        &mut self,
        exit_status: &mut Option<TerminalExitStatus>,
    ) -> Result<(), AgentError> {
        self.signal_stop();
        self.reader_shutdown.store(true, Ordering::Release);
        if let Some(wait) = self.wait.take() {
            let _ = wait.join();
        }
        let shared = self.effects.lock().expect("pty state poisoned").exit_status.clone();
        if let Some(status) = shared {
            *exit_status = Some(status);
        } else if exit_status.is_none() {
            *exit_status = Some(TerminalExitStatus::new().exit_code(Some(1)));
        }
        if let Some(reader) = self.reader.take() {
            #[cfg(unix)]
            {
                let _ = reader.join();
            }
            #[cfg(not(unix))]
            if reader.is_finished() {
                let _ = reader.join();
            }
        }
        if let Some(monitor) = self.monitor.take() {
            let _ = monitor.join();
        }
        Ok(())
    }
}

fn build_pty_command(
    config: &PtySpawnConfig<'_>,
) -> Result<(CommandBuilder, Option<PathBuf>), AgentError> {
    #[cfg(target_os = "macos")]
    let mut sandbox_temp: Option<PathBuf> = None;
    #[cfg(not(target_os = "macos"))]
    let sandbox_temp: Option<PathBuf> = None;
    let mut builder = if let Some(spec) = config.sandbox {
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
        let wrapped = ee_sandbox::bwrap_direct_command(
            &program,
            spec,
            config.program,
            config.args,
            config.env,
        )
        .map_err(|error| AgentError::Io(format!("terminal sandbox setup failed: {error}")))?;
        #[cfg(target_os = "macos")]
        let wrapped = {
            let temp = super::super::terminal_spawn::sandbox_temp_dir()?;
            let wrapped = ee_sandbox::seatbelt_direct_command(
                &program,
                spec,
                config.program,
                config.args,
                config.env,
                &temp,
            )
            .map_err(|error| AgentError::Io(format!("terminal sandbox setup failed: {error}")))?;
            sandbox_temp = Some(temp);
            wrapped
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let wrapped = return Err(AgentError::Io(String::from(
            "terminal sandbox is supported only on Linux and macOS",
        )));

        let mut builder = CommandBuilder::new(&wrapped.program);
        builder.args(wrapped.args.iter());
        builder.env_clear();
        for (name, value) in &wrapped.env {
            builder.env(name.as_str(), value.as_str());
        }
        builder
    } else {
        let mut builder = CommandBuilder::new(config.program);
        builder.args(config.args.iter());
        builder.env_clear();
        for (name, value) in config.env {
            builder.env(name.as_str(), value.as_str());
        }
        builder
    };
    builder.cwd(config.cwd);
    Ok((builder, sandbox_temp))
}

fn signal_reader_done(done: &Arc<(Mutex<bool>, Condvar)>) {
    let (lock, cvar) = &**done;
    *lock.lock().expect("reader done poisoned") = true;
    cvar.notify_all();
}

fn wait_reader_done(done: &Arc<(Mutex<bool>, Condvar)>, timeout: Duration) {
    let (lock, cvar) = &**done;
    let guard = lock.lock().expect("reader done poisoned");
    let _ = cvar.wait_timeout_while(guard, timeout, |done| !*done).expect("reader done poisoned");
}

fn spawn_pty_reader(
    mut reader: Box<dyn Read + Send>,
    output: Arc<Mutex<BoundedOutput>>,
    effects: Arc<Mutex<PtyEffects>>,
    shutdown: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    reader_fd: Option<i32>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(String::from("ee-agent-terminal-pty-output"))
        .spawn(move || {
            let mut buffer = [0u8; super::TERMINAL_READER_CHUNK];
            loop {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                #[cfg(unix)]
                if let Some(fd) = reader_fd {
                    let mut poll_fd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                    let ready = unsafe { libc::poll(&mut poll_fd, 1, 25) };
                    if ready == 0 {
                        continue;
                    }
                    if ready < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if poll_fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                        continue;
                    }
                }
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buffer[..n];
                        // A PTY is one raw stream; expose it as stdout chunk data.
                        output
                            .lock()
                            .expect("output poisoned")
                            .push(TerminalOutputStream::Stdout, chunk);
                        {
                            let mut effects = effects.lock().expect("pty state poisoned");
                            effects.screen.process(chunk);
                            let revision = effects.screen.revision;
                            effects.screen_tx.send_replace(revision);
                        }
                        output.lock().expect("output poisoned").touch();
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            signal_reader_done(&done);
            output.lock().expect("output poisoned").touch();
        })
        .expect("spawn PTY reader")
}

fn spawn_pty_waiter(
    mut child: Box<dyn Child + Send + Sync>,
    effects: Arc<Mutex<PtyEffects>>,
    output: Arc<Mutex<BoundedOutput>>,
    exit_tx: watch::Sender<bool>,
    reader_done: Arc<(Mutex<bool>, Condvar)>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(String::from("ee-agent-terminal-pty-wait"))
        .spawn(move || {
            let exit_status = match child.wait() {
                Ok(status) => exit_status_from_pty(status),
                Err(_) => TerminalExitStatus::new().exit_code(Some(1)),
            };
            // Let the reader drain final bytes when the PTY closes. Background
            // descendants can hold the slave open indefinitely, so bound the
            // wait before publishing the exit status.
            wait_reader_done(&reader_done, Duration::from_millis(500));
            effects.lock().expect("pty state poisoned").exit_status = Some(exit_status);
            let _ = exit_tx.send(true);
            output.lock().expect("output poisoned").touch();
        })
        .expect("spawn PTY waiter")
}

fn exit_status_from_pty(status: portable_pty::ExitStatus) -> TerminalExitStatus {
    if let Some(signal) = status.signal() {
        TerminalExitStatus::new().signal(Some(signal.to_owned()))
    } else {
        TerminalExitStatus::new().exit_code(Some(status.exit_code()))
    }
}

#[cfg(target_os = "linux")]
fn apply_pty_process_limits(pid: u32, limits: ProcessLimits) {
    let set = |resource: i32, value: u64| {
        let limit = libc::rlimit { rlim_cur: value, rlim_max: value };
        unsafe {
            let _ = libc::prlimit(pid as libc::pid_t, resource as _, &limit, std::ptr::null_mut());
        }
    };
    if let Some(value) = limits.max_cpu_seconds {
        set(libc::RLIMIT_CPU as i32, value);
    }
    if let Some(value) = limits.max_rss_bytes {
        set(libc::RLIMIT_AS as i32, value);
    }
    if let Some(value) = limits.max_open_files {
        set(libc::RLIMIT_NOFILE as i32, value);
    }
    if let Some(value) = limits.max_file_bytes {
        set(libc::RLIMIT_FSIZE as i32, value);
    }
    if let Some(value) = limits.max_processes {
        set(libc::RLIMIT_NPROC as i32, value);
    }
}

#[cfg(not(target_os = "linux"))]
fn apply_pty_process_limits(_pid: u32, _limits: ProcessLimits) {}
