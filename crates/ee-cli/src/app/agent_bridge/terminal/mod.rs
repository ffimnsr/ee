//! Bounded terminal registry, output capture, environment and command rules.
//!
//! Module layout:
//! - `output`: bounded raw output ring and structured snapshots
//! - `command`: command-mode environment, argv, exit-status, and process helpers
//! - `pty`: interactive PTY session backend
//! - `registry`: owner-scoped terminal tracking and protocol operations
//! - `tests`: focused terminal unit tests
//!
//! Typed terminal errors lock the stable error codes consumed by the MCP proxy:
//! `terminal_not_owned`, `terminal_not_found`, `terminal_kind_mismatch`, and
//! `terminal_limit_reached`. They map to JSON-RPC invalid params at the bridge.
//!
//! Locked Phase 2 MCP contract names:
//! - tools: `ee_terminal_open`, `ee_terminal_list`, `ee_terminal_input`,
//!   `ee_terminal_resize`, `ee_terminal_screen`, `ee_terminal_wait_activity`
//! - DTOs: `TerminalListResult`, `TerminalInputResult`, `TerminalResizeResult`,
//!   `TerminalScreenResult`, `TerminalWaitActivityResult`

use std::fmt;
use std::path::PathBuf;

use ee_agent_host::AgentError;
use ee_agent_protocol::{SessionId, TerminalExitStatus};

pub(crate) const BRIDGE_TERMINAL_OUTPUT_CAP: usize = 1024 * 1024;
pub(super) const TERMINAL_READER_CHUNK: usize = 4096;
pub(crate) const MAX_TERMINALS_PER_OWNER: usize = 32;
pub(crate) const PTY_SCROLLBACK_ROWS: usize = 1000;
pub(crate) const DEFAULT_PTY_COLS: u16 = 120;
pub(crate) const DEFAULT_PTY_ROWS: u16 = 30;
pub(crate) const MIN_PTY_COLS: u16 = 20;
pub(crate) const MAX_PTY_COLS: u16 = 400;
pub(crate) const MIN_PTY_ROWS: u16 = 5;
pub(crate) const MAX_PTY_ROWS: u16 = 200;
pub(crate) const MAX_PTY_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_WAIT_ACTIVITY_TIMEOUT_MS: u64 = 300_000;

/// Kind of tracked terminal backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalKind {
    Command,
    Pty,
}

impl TerminalKind {
    /// Stable wire label for summaries and diagnostics.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Pty => "pty",
        }
    }
}

/// Internal request to open one interactive PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOpenRequest {
    pub(crate) session_id: SessionId,
    pub(crate) command: Option<String>,
    pub(crate) args: Vec<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) cols: Option<u16>,
    pub(crate) rows: Option<u16>,
    pub(crate) name: Option<String>,
    pub(crate) output_byte_limit: Option<u64>,
}

impl TerminalOpenRequest {
    /// Creates a PTY open request with default shell/geometry/output caps.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            command: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            cols: None,
            rows: None,
            name: None,
            output_byte_limit: None,
        }
    }
}

/// Internal request to write bytes to one owned PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalInputRequest {
    pub(crate) session_id: SessionId,
    pub(crate) terminal_id: String,
    pub(crate) bytes: Vec<u8>,
}

/// Result of writing bounded input bytes to a PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalInputResult {
    pub(crate) bytes_written: usize,
}

/// Internal request to resize one owned PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalResizeRequest {
    pub(crate) session_id: SessionId,
    pub(crate) terminal_id: String,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

/// Result of resizing a PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalResizeResult {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) revision: u64,
}

/// Internal request for one rendered PTY screen snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalScreenRequest {
    pub(crate) session_id: SessionId,
    pub(crate) terminal_id: String,
}

/// Bounded rendered screen snapshot for one PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalScreenResult {
    pub(crate) text: String,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
    pub(crate) alternate_screen: bool,
    pub(crate) revision: u64,
    pub(crate) output_revision: u64,
    pub(crate) running: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
}

/// Internal request to wait for PTY activity/exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalWaitActivityRequest {
    pub(crate) session_id: SessionId,
    pub(crate) terminal_id: String,
    pub(crate) timeout_ms: u64,
    pub(crate) after_output_sequence: Option<u64>,
    pub(crate) after_screen_revision: Option<u64>,
}

/// Why `wait_activity` returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalActivityKind {
    Output,
    Screen,
    Exit,
    Timeout,
}

impl TerminalActivityKind {
    /// Stable wire label for the wait result.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Screen => "screen",
            Self::Exit => "exit",
            Self::Timeout => "timeout",
        }
    }
}

/// Result of waiting for PTY activity/exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalWaitActivityResult {
    pub(crate) activity: TerminalActivityKind,
    pub(crate) output_sequence: u64,
    pub(crate) screen_revision: u64,
    pub(crate) running: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    pub(crate) elapsed_ms: u64,
}

/// Clamps requested PTY geometry with the shared defaults and caps.
#[must_use]
pub(crate) fn clamp_pty_size(cols: Option<u16>, rows: Option<u16>) -> (u16, u16) {
    let cols = cols.unwrap_or(DEFAULT_PTY_COLS).clamp(MIN_PTY_COLS, MAX_PTY_COLS);
    let rows = rows.unwrap_or(DEFAULT_PTY_ROWS).clamp(MIN_PTY_ROWS, MAX_PTY_ROWS);
    (cols, rows)
}

mod command;
mod output;
mod pty;
#[cfg(all(test, unix))]
mod pty_test_support;
#[cfg(all(test, unix))]
mod pty_tests;
mod registry;
#[cfg(all(test, unix))]
mod registry_pty_tests;
#[cfg(test)]
mod tests;

/// Stable terminal error codes exposed to approval and MCP proxy diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalErrorCode {
    NotOwned,
    NotFound,
    KindMismatch,
    LimitReached,
}

impl TerminalErrorCode {
    /// Stable snake_case error code string.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NotOwned => "terminal_not_owned",
            Self::NotFound => "terminal_not_found",
            Self::KindMismatch => "terminal_kind_mismatch",
            Self::LimitReached => "terminal_limit_reached",
        }
    }
}

/// Typed terminal operation failure with a stable error-code prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalError {
    /// The terminal exists but belongs to another agent/session owner.
    NotOwned,
    /// No active terminal matches the requested id.
    NotFound,
    /// A PTY-only operation targeted a command-mode terminal.
    KindMismatch,
    /// The owner already holds the maximum number of active terminals.
    LimitReached { limit: usize },
}

impl TerminalError {
    /// Stable error code for this failure.
    #[must_use]
    pub(crate) const fn code(&self) -> TerminalErrorCode {
        match self {
            Self::NotOwned => TerminalErrorCode::NotOwned,
            Self::NotFound => TerminalErrorCode::NotFound,
            Self::KindMismatch => TerminalErrorCode::KindMismatch,
            Self::LimitReached { .. } => TerminalErrorCode::LimitReached,
        }
    }
}

impl fmt::Display for TerminalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOwned => write!(
                formatter,
                "{}: terminal does not belong to this session",
                self.code().as_str()
            ),
            Self::NotFound => write!(formatter, "{}: unknown terminal", self.code().as_str()),
            Self::KindMismatch => {
                write!(formatter, "{}: terminal is not a PTY session", self.code().as_str())
            }
            Self::LimitReached { limit } => write!(
                formatter,
                "{}: terminal limit of {limit} reached for this owner",
                self.code().as_str()
            ),
        }
    }
}

impl std::error::Error for TerminalError {}

impl From<TerminalError> for AgentError {
    fn from(error: TerminalError) -> Self {
        AgentError::invalid_params(error.to_string())
    }
}

/// Terminates a terminal's process group and every process in its session.
///
/// For PTY children `pid` is the session leader created by `setsid`; job-control
/// children may live in different process groups inside that same session.
#[cfg(unix)]
pub(super) fn kill_process_session(pid: u32) {
    let Ok(root) = i32::try_from(pid) else {
        return;
    };
    if root <= 0 {
        return;
    }
    #[cfg(target_os = "linux")]
    let targets = linux_session_processes(root);
    #[cfg(not(target_os = "linux"))]
    let targets = vec![root];

    // Signal the process group and every discovered session member. SIGKILL
    // guarantees cleanup even when a shell ignores termination after SIGINT.
    unsafe {
        libc::kill(-root, libc::SIGKILL);
        for target in targets {
            if target > 0 {
                libc::kill(target, libc::SIGKILL);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_session_processes(root: i32) -> Vec<i32> {
    use std::collections::{HashMap, HashSet, VecDeque};

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![root];
    };
    let mut parents = HashMap::new();
    let mut sessions = HashMap::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(tail) = stat.rsplit_once(')').map(|(_, tail)| tail) else {
            continue;
        };
        let fields = tail.split_whitespace().collect::<Vec<_>>();
        let Some(ppid) = fields.get(1).and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        let Some(session) = fields.get(3).and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        parents.insert(pid, ppid);
        sessions.insert(pid, session);
    }

    let mut selected = HashSet::new();
    let mut queue = VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        if !selected.insert(pid) {
            continue;
        }
        for (&child, &parent) in &parents {
            if parent == pid || sessions.get(&child) == Some(&root) {
                queue.push_back(child);
            }
        }
    }
    selected.into_iter().collect()
}

#[cfg(not(unix))]
pub(super) fn kill_process_session(_pid: u32) {}

#[cfg(test)]
pub(crate) use command::GIT_OPTIONAL_LOCKS_ENV;
pub(crate) use command::{
    is_reserved_env_name, terminal_child_env, terminal_command_line, validate_env_name,
    validate_terminal_env, validate_terminal_env_pairs,
};
pub(crate) use command::{is_secret_env_key, redact_env_display};
#[cfg(test)]
pub(crate) use output::TerminalOutputChunk;
pub(crate) use output::{BoundedOutput, TerminalOutputSnapshot, TerminalOutputStream};
pub(crate) use pty::resolve_pty_shell;
pub(crate) use registry::{
    AgentTerminals, OwnedTerminalAttach, OwnedTerminalStop, OwnedTerminalSummary,
    TerminalCompletion, TerminalOwner, TerminalValidationRun,
};
