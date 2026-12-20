//! Terminal process spawning: plain and OS-sandboxed.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use tokio::sync::watch;

use ee_agent_host::AgentError;
use ee_agent_protocol::CreateTerminalRequest;
use ee_sandbox::{ProcessLimits, ProcessTreeMonitor, ReadAccess, SandboxSpec};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

use super::terminal::{
    BoundedOutput, TERMINAL_READER_CHUNK, TerminalOutputStream, terminal_child_env,
};

/// One per-command process plus its bounded output and reader threads.
pub(super) type TerminalProcessSpawn =
    (Arc<Mutex<BoundedOutput>>, Vec<thread::JoinHandle<()>>, Child, watch::Receiver<bool>);

#[derive(Clone)]
struct ReaderExitSignal {
    remaining: Arc<AtomicUsize>,
    sender: watch::Sender<bool>,
}

impl ReaderExitSignal {
    fn new(expected_readers: usize) -> (Self, watch::Receiver<bool>) {
        let (sender, receiver) = watch::channel(false);
        if expected_readers == 0 {
            let _ = sender.send(true);
        }
        (Self { remaining: Arc::new(AtomicUsize::new(expected_readers)), sender }, receiver)
    }

    fn reader_finished(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.sender.send(true);
        }
    }
}

pub(super) fn spawn_terminal_process(
    request: &CreateTerminalRequest,
    command_line: &str,
    cap: usize,
) -> Result<TerminalProcessSpawn, AgentError> {
    let cwd = request.cwd.as_deref().unwrap_or_else(|| Path::new("."));
    let mut command = crate::terminal::shell_command(command_line, cwd);
    command.envs(terminal_child_env(request));
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| AgentError::Io(format!("terminal spawn failed: {error}")))?;
    let output = Arc::new(Mutex::new(BoundedOutput::new(cap)));
    let expected_readers =
        usize::from(child.stdout.is_some()) + usize::from(child.stderr.is_some());
    let (exit_signal, exit_rx) = ReaderExitSignal::new(expected_readers);
    let readers = [
        spawn_output_reader(
            child.stdout.take(),
            Arc::clone(&output),
            TerminalOutputStream::Stdout,
            Some(exit_signal.clone()),
        ),
        spawn_output_reader(
            child.stderr.take(),
            Arc::clone(&output),
            TerminalOutputStream::Stderr,
            Some(exit_signal),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok((output, readers, child, exit_rx))
}

/// Sandbox HOME is a fresh writable temp dir, so toolchains that resolve their
/// installation from HOME (rustup, cargo) would lose the host toolchain and try
/// to reinstall it. Point those well-known homes at the host-owned directories
/// instead; the sandbox still mounts them read-only, so this adds no write
/// authority. Explicit request env always wins. With `read = workspace` the
/// host home tree is masked, so leave the variables unset rather than pointing
/// at paths that do not exist inside the sandbox.
pub(super) fn sandbox_toolchain_env(
    mut env: Vec<(String, String)>,
    read: ReadAccess,
) -> Vec<(String, String)> {
    if read == ReadAccess::Broad
        && let Some(home) = std::env::var_os("HOME")
    {
        apply_sandbox_toolchain_homes(&mut env, Path::new(&home));
    }
    env
}

fn apply_sandbox_toolchain_homes(env: &mut Vec<(String, String)>, home: &Path) {
    for (name, relative) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        if env.iter().any(|(key, _)| key == name) {
            continue;
        }
        let candidate = home.join(relative);
        if candidate.is_dir() {
            env.push((name.to_string(), candidate.to_string_lossy().into_owned()));
        }
    }
}

pub(super) fn spawn_sandboxed_terminal_process(
    request: &CreateTerminalRequest,
    command_line: &str,
    cap: usize,
    spec: &SandboxSpec,
) -> Result<TerminalProcessSpawn, AgentError> {
    let probe = ee_sandbox::cached_probe();
    if !probe.available {
        return Err(AgentError::Io(format!("terminal sandbox unavailable: {}", probe.summary())));
    }
    let program = probe
        .program
        .clone()
        .ok_or_else(|| AgentError::Io(String::from("terminal sandbox backend path is missing")))?;
    let env = terminal_child_env(request);
    let env = sandbox_toolchain_env(env, spec.read);

    #[cfg(target_os = "linux")]
    let sandbox = ee_sandbox::bwrap_command(&program, spec, command_line, &env)
        .map_err(|error| AgentError::Io(format!("terminal sandbox setup failed: {error}")))?;
    #[cfg(target_os = "macos")]
    let sandbox = {
        let temp = sandbox_temp_dir()?;
        ee_sandbox::seatbelt_command(&program, spec, command_line, &env, &temp)
            .map_err(|error| AgentError::Io(format!("terminal sandbox setup failed: {error}")))?
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let sandbox = return Err(AgentError::Io(String::from(
        "terminal sandbox is supported only on Linux and macOS",
    )));

    let cwd = request.cwd.as_deref().unwrap_or_else(|| Path::new("."));
    let mut command = Command::new(&sandbox.program);
    command.args(&sandbox.args);
    command.env_clear();
    if !sandbox.env.is_empty() {
        command.envs(sandbox.env.iter().map(|(name, value)| (name, value)));
    }
    command.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let limits = spec.limits;
    apply_process_limits(&mut command, limits);
    let mut child = command
        .spawn()
        .map_err(|error| AgentError::Io(format!("sandboxed terminal spawn failed: {error}")))?;
    let output = Arc::new(Mutex::new(BoundedOutput::new(cap)));
    let expected_readers =
        usize::from(child.stdout.is_some()) + usize::from(child.stderr.is_some());
    let (exit_signal, exit_rx) = ReaderExitSignal::new(expected_readers);
    let mut readers = [
        spawn_output_reader(
            child.stdout.take(),
            Arc::clone(&output),
            TerminalOutputStream::Stdout,
            Some(exit_signal.clone()),
        ),
        spawn_output_reader(
            child.stderr.take(),
            Arc::clone(&output),
            TerminalOutputStream::Stderr,
            Some(exit_signal),
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if limits.is_enabled() {
        readers.push(spawn_limit_monitor(child.id(), limits));
    }
    Ok((output, readers, child, exit_rx))
}

#[cfg(unix)]
fn apply_process_limits(command: &mut Command, limits: ProcessLimits) {
    if !limits.is_enabled() {
        return;
    }
    unsafe {
        let _ = command.pre_exec(move || {
            let set = |resource: libc::c_int, value: u64| {
                let limit = libc::rlimit { rlim_cur: value, rlim_max: value };
                // Explicitly configured limits are best-effort at exec time; a
                // kernel refusal surfaces as a normal spawn failure.
                let _ = libc::setrlimit(resource as _, &limit);
            };
            if let Some(value) = limits.max_cpu_seconds {
                set(libc::RLIMIT_CPU as _, value);
            }
            if let Some(value) = limits.max_rss_bytes {
                set(libc::RLIMIT_AS as _, value);
            }
            if let Some(value) = limits.max_open_files {
                set(libc::RLIMIT_NOFILE as _, value);
            }
            if let Some(value) = limits.max_file_bytes {
                set(libc::RLIMIT_FSIZE as _, value);
            }
            if let Some(value) = limits.max_processes {
                set(libc::RLIMIT_NPROC as _, value);
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn apply_process_limits(_command: &mut Command, _limits: ProcessLimits) {}

pub(super) fn spawn_limit_monitor(root_pid: u32, limits: ProcessLimits) -> thread::JoinHandle<()> {
    spawn_limit_monitor_inner(root_pid, limits, None)
}

pub(super) fn spawn_limit_monitor_with_shutdown(
    root_pid: u32,
    limits: ProcessLimits,
    shutdown: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    spawn_limit_monitor_inner(root_pid, limits, Some(shutdown))
}

fn spawn_limit_monitor_inner(
    root_pid: u32,
    limits: ProcessLimits,
    shutdown: Option<Arc<AtomicBool>>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name(String::from("ee-agent-terminal-limits"))
        .spawn(move || {
            let monitor = ProcessTreeMonitor::started_now(limits);
            let hard_deadline = limits.wall_seconds.map(|seconds| seconds.saturating_add(60));
            let started = std::time::Instant::now();
            loop {
                if shutdown.as_ref().is_some_and(|shutdown| shutdown.load(Ordering::Acquire)) {
                    return;
                }
                if let Some(breach) = monitor.observe(root_pid) {
                    super::terminal::kill_process_session(root_pid);
                    tracing::warn!(pid = root_pid, %breach, "terminal resource limit breached");
                    return;
                }
                if !process_alive(root_pid) {
                    return;
                }
                if hard_deadline.is_some_and(|seconds| started.elapsed().as_secs() > seconds) {
                    super::terminal::kill_process_session(root_pid);
                    return;
                }
                for _ in 0..10 {
                    if shutdown.as_ref().is_some_and(|shutdown| shutdown.load(Ordering::Acquire)) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        })
        .expect("spawn terminal limit monitor")
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0 probes existence without sending a signal.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "macos")]
pub(super) fn sandbox_temp_dir() -> Result<PathBuf, AgentError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "ee-sandbox-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).map_err(|error| {
        AgentError::Io(format!("sandbox temp dir {} failed: {error}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(path)
}

fn spawn_output_reader(
    stream: Option<impl std::io::Read + Send + 'static>,
    output: Arc<Mutex<BoundedOutput>>,
    stream_kind: TerminalOutputStream,
    exit_signal: Option<ReaderExitSignal>,
) -> Option<thread::JoinHandle<()>> {
    let mut stream = stream?;
    Some(
        std::thread::Builder::new()
            .name(String::from("ee-agent-terminal-output"))
            .spawn(move || {
                let mut buffer = [0u8; TERMINAL_READER_CHUNK];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            output.lock().expect("output poisoned").push(stream_kind, &buffer[..n])
                        }
                    }
                }
                if let Some(signal) = exit_signal {
                    signal.reader_finished();
                }
            })
            .expect("spawn terminal output reader"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolchain_homes_preserve_existing_request_env() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cargo")).unwrap();
        std::fs::create_dir(home.path().join(".rustup")).unwrap();

        let mut env = vec![(String::from("CARGO_HOME"), String::from("/custom/cargo"))];
        apply_sandbox_toolchain_homes(&mut env, home.path());

        assert_eq!(
            env,
            vec![
                (String::from("CARGO_HOME"), String::from("/custom/cargo")),
                (
                    String::from("RUSTUP_HOME"),
                    home.path().join(".rustup").to_string_lossy().into_owned()
                ),
            ]
        );
    }

    #[test]
    fn toolchain_homes_skip_missing_host_dirs() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cargo")).unwrap();

        let mut env = Vec::new();
        apply_sandbox_toolchain_homes(&mut env, home.path());

        assert_eq!(
            env,
            vec![(
                String::from("CARGO_HOME"),
                home.path().join(".cargo").to_string_lossy().into_owned()
            )]
        );
    }
}
