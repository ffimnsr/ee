//! Shared helpers for Unix PTY terminal tests.

use std::ops::Deref;
use std::thread;
use std::time::{Duration, Instant};

use ee_agent_host::AgentError;
use ee_agent_protocol::{
    KillTerminalRequest, ReleaseTerminalRequest, SessionId, TerminalExitStatus, TerminalId,
    TerminalOutputRequest,
};

use super::{
    AgentTerminals, TerminalInputRequest, TerminalOpenRequest, TerminalOutputSnapshot,
    TerminalResizeRequest, TerminalScreenRequest, TerminalScreenResult,
    TerminalWaitActivityRequest,
};

/// RAII wrapper that reaps every spawned terminal even when a test panics.
pub(super) struct TestTerminals {
    terminals: AgentTerminals,
}

impl TestTerminals {
    pub(super) fn new() -> Self {
        Self { terminals: AgentTerminals::default() }
    }

    pub(super) fn handle(&self) -> AgentTerminals {
        self.terminals.clone()
    }
}

impl Deref for TestTerminals {
    type Target = AgentTerminals;

    fn deref(&self) -> &Self::Target {
        &self.terminals
    }
}

impl Drop for TestTerminals {
    fn drop(&mut self) {
        self.terminals.kill_all();
    }
}

pub(super) fn base_open_request(session_id: &str) -> TerminalOpenRequest {
    TerminalOpenRequest::new(SessionId::new(session_id))
}

pub(super) fn open_program_request(
    session_id: &str,
    program: &str,
    args: &[&str],
) -> TerminalOpenRequest {
    let mut request = base_open_request(session_id);
    request.command = Some(program.to_owned());
    request.args = args.iter().map(|arg| (*arg).to_owned()).collect();
    request
}

pub(super) fn open_program(
    harness: &TestTerminals,
    session_id: &str,
    owner: Option<&str>,
    program: &str,
    args: &[&str],
) -> String {
    open_program_result(harness, session_id, owner, program, args)
        .expect("PTY terminal should open")
}

pub(super) fn open_program_result(
    harness: &TestTerminals,
    session_id: &str,
    owner: Option<&str>,
    program: &str,
    args: &[&str],
) -> Result<String, AgentError> {
    harness.open_pty(&open_program_request(session_id, program, args), owner, None)
}

pub(super) fn open_default_shell(
    harness: &TestTerminals,
    session_id: &str,
    owner: Option<&str>,
) -> String {
    harness
        .open_pty(&base_open_request(session_id), owner, None)
        .expect("default shell PTY should open")
}

pub(super) fn output_request(session_id: &str, terminal_id: &str) -> TerminalOutputRequest {
    TerminalOutputRequest::new(SessionId::new(session_id), TerminalId::new(terminal_id.to_owned()))
}

pub(super) fn screen_request(session_id: &str, terminal_id: &str) -> TerminalScreenRequest {
    TerminalScreenRequest {
        session_id: SessionId::new(session_id),
        terminal_id: terminal_id.to_owned(),
    }
}

pub(super) fn input_request(
    session_id: &str,
    terminal_id: &str,
    bytes: &[u8],
) -> TerminalInputRequest {
    TerminalInputRequest {
        session_id: SessionId::new(session_id),
        terminal_id: terminal_id.to_owned(),
        bytes: bytes.to_vec(),
    }
}

pub(super) fn resize_request(
    session_id: &str,
    terminal_id: &str,
    cols: u16,
    rows: u16,
) -> TerminalResizeRequest {
    TerminalResizeRequest {
        session_id: SessionId::new(session_id),
        terminal_id: terminal_id.to_owned(),
        cols,
        rows,
    }
}

pub(super) fn wait_activity_request(
    session_id: &str,
    terminal_id: &str,
    timeout_ms: u64,
) -> TerminalWaitActivityRequest {
    TerminalWaitActivityRequest {
        session_id: SessionId::new(session_id),
        terminal_id: terminal_id.to_owned(),
        timeout_ms,
        after_output_sequence: None,
        after_screen_revision: None,
    }
}

pub(super) fn kill_request(session_id: &str, terminal_id: &str) -> KillTerminalRequest {
    KillTerminalRequest::new(SessionId::new(session_id), TerminalId::new(terminal_id.to_owned()))
}

pub(super) fn release_request(session_id: &str, terminal_id: &str) -> ReleaseTerminalRequest {
    ReleaseTerminalRequest::new(SessionId::new(session_id), TerminalId::new(terminal_id.to_owned()))
}

pub(super) fn error_message<T>(result: Result<T, AgentError>) -> String {
    match result {
        Ok(_) => panic!("operation should have failed"),
        Err(error) => error.to_string(),
    }
}

pub(super) fn wait_until<T>(
    what: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> Option<T>,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn wait_screen_contains(
    harness: &TestTerminals,
    request: &TerminalScreenRequest,
    needle: &str,
) -> TerminalScreenResult {
    wait_until(&format!("screen to contain {needle:?}"), Duration::from_secs(10), || {
        let screen = harness.screen(request).ok()?;
        screen.text.contains(needle).then_some(screen)
    })
}

pub(super) fn wait_output_contains(
    harness: &TestTerminals,
    request: &TerminalOutputRequest,
    needle: &str,
) -> TerminalOutputSnapshot {
    wait_until(&format!("output to contain {needle:?}"), Duration::from_secs(10), || {
        let snapshot = harness.output_snapshot(request).ok()?;
        snapshot.combined_output.contains(needle).then_some(snapshot)
    })
}

pub(super) fn wait_exit(
    harness: &TestTerminals,
    session_id: &str,
    terminal_id: &str,
) -> TerminalExitStatus {
    let request = output_request(session_id, terminal_id);
    wait_until(&format!("terminal {terminal_id} to exit"), Duration::from_secs(10), || {
        harness.output_snapshot(&request).ok()?.exit_status
    })
}

pub(super) fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(super) fn wait_process_gone(pid: u32) {
    wait_until(&format!("process {pid} to be reaped"), Duration::from_secs(10), || {
        (!process_alive(pid)).then_some(())
    });
}
