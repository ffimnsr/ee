//! Human attach to one owned PTY terminal.
//!
//! Attach starts in a read-only live view over a bounded `vt100` snapshot and
//! two nonblocking watches (screen revision and exit); each `pump_agents` tick
//! refreshes at most once when a watch signals. An explicit per-attach edit
//! toggle (`Ctrl+]` or `/terminal attach <id> edit`) enables key/paste input
//! routing, viewport-derived resize events, and serialized writes shared with
//! the owning agent. Esc/q detach only while locked read-only.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ee_agent_host::AgentError;
use ee_agent_protocol::TerminalExitStatus;
use tokio::sync::watch;

use crate::app::agent_bridge::{
    MAX_PTY_INPUT_BYTES, OwnedTerminalAttach, TerminalOwner, TerminalScreenResult,
};

use super::super::*;
use super::format::terminal_name_label;

const ATTACH_SCROLL_PAGE: isize = 12;
const ATTACH_SCROLL_HORIZONTAL: isize = 4;

#[derive(Debug, Default)]
pub(crate) struct TerminalAttachState {
    pub(crate) view: Option<TerminalAttachView>,
}

impl TerminalAttachState {
    pub(crate) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(crate) fn clear(&mut self) {
        self.view = None;
    }
}

/// One live view of an owned PTY snapshot, optionally forwarding human input.
#[derive(Debug)]
pub(crate) struct TerminalAttachView {
    pub(crate) owner: TerminalOwner,
    pub(crate) terminal_id: String,
    pub(crate) name: Option<String>,
    pub(crate) kind: String,
    pub(crate) editable: bool,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
    pub(crate) alternate_screen: bool,
    pub(crate) running: bool,
    pub(crate) exit_status: Option<TerminalExitStatus>,
    pub(crate) revision: u64,
    pub(crate) text: String,
    pub(crate) scroll_row: usize,
    pub(crate) scroll_col: usize,
    pub(crate) unavailable: bool,
    pub(crate) note: Option<String>,
    pub(crate) screen_rx: watch::Receiver<u64>,
    pub(crate) exit_rx: watch::Receiver<bool>,
}

impl TerminalAttachView {
    fn from_owned(owner: TerminalOwner, owned: OwnedTerminalAttach) -> Self {
        let summary = owned.summary;
        Self {
            owner,
            terminal_id: summary.terminal_id,
            name: summary.name,
            kind: summary.kind.as_str().to_owned(),
            editable: false,
            cols: owned.screen.cols,
            rows: owned.screen.rows,
            cursor_row: owned.screen.cursor_row,
            cursor_col: owned.screen.cursor_col,
            alternate_screen: owned.screen.alternate_screen,
            running: owned.screen.running,
            exit_status: owned.screen.exit_status,
            revision: owned.screen.revision,
            text: owned.screen.text,
            scroll_row: 0,
            scroll_col: 0,
            unavailable: false,
            note: None,
            screen_rx: owned.screen_rx,
            exit_rx: owned.exit_rx,
        }
    }

    fn apply_screen(&mut self, screen: TerminalScreenResult) {
        self.cols = screen.cols;
        self.rows = screen.rows;
        self.cursor_row = screen.cursor_row;
        self.cursor_col = screen.cursor_col;
        self.alternate_screen = screen.alternate_screen;
        self.running = screen.running;
        self.exit_status = screen.exit_status;
        self.revision = screen.revision;
        self.text = screen.text;
        self.scroll_row = self.scroll_row.min(self.max_scroll_row());
        self.scroll_col = self.scroll_col.min(self.max_scroll_col());
        if !self.running {
            self.editable = false;
        }
    }

    fn mark_unavailable(&mut self, note: String) {
        self.editable = false;
        if !self.unavailable {
            self.unavailable = true;
            self.note = Some(note);
        }
    }

    pub(crate) fn display_name(&self) -> String {
        terminal_name_label(self.name.as_deref())
    }

    pub(crate) fn status_label(&self) -> String {
        if self.unavailable {
            return String::from("unavailable");
        }
        if self.running {
            return String::from("running");
        }
        let Some(status) = &self.exit_status else {
            return String::from("exited");
        };
        if let Some(code) = status.exit_code {
            format!("exited (code {code})")
        } else if let Some(signal) = &status.signal {
            format!("exited (signal {signal})")
        } else {
            String::from("exited")
        }
    }

    pub(crate) fn screen_lines(&self) -> Vec<&str> {
        self.text.split('\n').collect()
    }

    fn max_scroll_row(&self) -> usize {
        self.text.split('\n').count().saturating_sub(1)
    }

    fn max_scroll_col(&self) -> usize {
        usize::from(self.cols.saturating_sub(1))
    }

    fn scroll_rows(&mut self, delta: isize) {
        let max = self.max_scroll_row();
        self.scroll_row = self.scroll_row.saturating_add_signed(delta).min(max);
    }

    fn scroll_cols(&mut self, delta: isize) {
        let max = self.max_scroll_col();
        self.scroll_col = self.scroll_col.saturating_add_signed(delta).min(max);
    }
}

fn is_terminal_attach_edit_toggle(key: KeyEvent) -> bool {
    (key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char(']')))
        || matches!(key.code, KeyCode::Char('\u{1d}'))
}

fn key_event_to_pty_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    if key.modifiers.contains(KeyModifiers::ALT) {
        bytes.push(0x1b);
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char(c) if control => {
            let lower = c.to_ascii_lowercase();
            let byte = match lower {
                'a'..='z' => (lower as u8) - b'a' + 1,
                '@' | ' ' => 0x00,
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                '^' => 0x1e,
                '_' => 0x1f,
                '?' => 0x7f,
                _ => return None,
            };
            bytes.push(byte);
        }
        KeyCode::Char(c) => {
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        }
        KeyCode::Enter => bytes.push(b'\r'),
        KeyCode::Tab => bytes.push(b'\t'),
        KeyCode::BackTab => bytes.extend_from_slice(b"\x1b[Z"),
        KeyCode::Backspace => bytes.push(0x7f),
        KeyCode::Esc => bytes.push(0x1b),
        KeyCode::Up => bytes.extend_from_slice(b"\x1b[A"),
        KeyCode::Down => bytes.extend_from_slice(b"\x1b[B"),
        KeyCode::Right => bytes.extend_from_slice(b"\x1b[C"),
        KeyCode::Left => bytes.extend_from_slice(b"\x1b[D"),
        KeyCode::Home => bytes.extend_from_slice(b"\x1b[H"),
        KeyCode::End => bytes.extend_from_slice(b"\x1b[F"),
        KeyCode::PageUp => bytes.extend_from_slice(b"\x1b[5~"),
        KeyCode::PageDown => bytes.extend_from_slice(b"\x1b[6~"),
        KeyCode::Insert => bytes.extend_from_slice(b"\x1b[2~"),
        KeyCode::Delete => bytes.extend_from_slice(b"\x1b[3~"),
        KeyCode::F(1) => bytes.extend_from_slice(b"\x1bOP"),
        KeyCode::F(2) => bytes.extend_from_slice(b"\x1bOQ"),
        KeyCode::F(3) => bytes.extend_from_slice(b"\x1bOR"),
        KeyCode::F(4) => bytes.extend_from_slice(b"\x1bOS"),
        KeyCode::F(5) => bytes.extend_from_slice(b"\x1b[15~"),
        KeyCode::F(6) => bytes.extend_from_slice(b"\x1b[17~"),
        KeyCode::F(7) => bytes.extend_from_slice(b"\x1b[18~"),
        KeyCode::F(8) => bytes.extend_from_slice(b"\x1b[19~"),
        KeyCode::F(9) => bytes.extend_from_slice(b"\x1b[20~"),
        KeyCode::F(10) => bytes.extend_from_slice(b"\x1b[21~"),
        KeyCode::F(11) => bytes.extend_from_slice(b"\x1b[23~"),
        KeyCode::F(12) => bytes.extend_from_slice(b"\x1b[24~"),
        _ => return None,
    }
    Some(bytes)
}

impl App {
    /// `/terminal <id>|attach <id> [edit]|edit <id>|list|detach`
    pub(super) fn agents_terminal_command(&mut self, args: &str) {
        let mut parts = args.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (None, None, None) => self.terminal_usage(),
            (Some("list"), None, None) => self.agents_list_owned_terminals(),
            (Some("detach"), None, None) => self.close_terminal_attach_command(),
            (Some("attach"), Some(id), None) => self.open_terminal_attach(id, false),
            (Some("attach"), Some(id), Some("edit")) => self.open_terminal_attach(id, true),
            (Some("edit"), Some(id), None) => self.open_terminal_attach(id, true),
            (Some(id), None, None) if !matches!(id, "list" | "detach" | "attach" | "edit") => {
                self.open_terminal_attach(id, false)
            }
            _ => self.terminal_usage(),
        }
    }

    fn terminal_usage(&mut self) {
        self.backend.status_message =
            Some(String::from("usage: /terminal <id>|attach <id> [edit]|edit <id>|list|detach"));
    }

    fn close_terminal_attach_command(&mut self) {
        if self.agents.terminal_attach.view.take().is_some() {
            self.backend.status_message = Some(String::from("terminal attach closed"));
        } else {
            self.backend.status_message = Some(String::from("no terminal attached"));
        }
    }

    fn open_terminal_attach(&mut self, terminal_id: &str, editable: bool) {
        let Some(owner) = self.active_terminal_owner() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        match self.agents.terminals.attach_owned(&owner, terminal_id) {
            Ok(owned) => {
                let name = terminal_name_label(owned.summary.name.as_deref());
                let summary = format!(
                    "attached read-only to terminal {} ({} · {}) — Esc detach; Ctrl+] edit",
                    owned.summary.terminal_id,
                    name,
                    owned.summary.kind.as_str()
                );
                self.agents.terminal_attach.view =
                    Some(TerminalAttachView::from_owned(owner, owned));
                self.backend.status_message = Some(summary);
                if editable {
                    self.set_terminal_attach_editable(true);
                }
            }
            Err(error) => {
                self.backend.status_message = Some(format!("terminal attach rejected: {error}"));
            }
        }
    }

    fn set_terminal_attach_editable(&mut self, editable: bool) {
        let (is_editable, unavailable, running) = {
            let Some(view) = self.agents.terminal_attach.view.as_ref() else {
                return;
            };
            (view.editable, view.unavailable, view.running)
        };
        if !editable {
            if is_editable {
                if let Some(view) = self.agents.terminal_attach.view.as_mut() {
                    view.editable = false;
                }
                self.backend.status_message =
                    Some(String::from("terminal attach: read-only — Esc/q detach"));
            } else {
                self.backend.status_message =
                    Some(String::from("terminal attach is already read-only"));
            }
            return;
        }
        if unavailable {
            self.backend.status_message =
                Some(String::from("terminal unavailable — attach remains read-only"));
            return;
        }
        if !running {
            self.backend.status_message =
                Some(String::from("terminal is not running — attach remains read-only"));
            return;
        }
        if let Some(view) = self.agents.terminal_attach.view.as_mut() {
            view.editable = true;
            view.scroll_row = 0;
            view.scroll_col = 0;
        }
        self.backend.status_message = Some(String::from(
            "terminal attach: editable — keys/paste -> PTY (shared with agent); Ctrl+] locks read-only",
        ));
        let (cols, rows) = self.last_terminal_size;
        let cols = cols.min(usize::from(u16::MAX)) as u16;
        let rows = rows.min(usize::from(u16::MAX)) as u16;
        self.sync_terminal_attach_size(cols, rows);
    }

    /// Resizes an editable attach PTY to the overlay viewport; read-only attach
    /// never changes PTY geometry.
    pub(crate) fn sync_terminal_attach_size(&mut self, cols: u16, rows: u16) {
        let (owner, terminal_id, content_cols, content_rows) = {
            let Some(view) = self.agents.terminal_attach.view.as_ref() else {
                return;
            };
            if !view.editable || view.unavailable || !view.running {
                return;
            }
            let Some((content_cols, content_rows)) = crate::ui::terminal_attach_content_size(
                ratatui::layout::Rect::new(0, 0, cols, rows),
            ) else {
                return;
            };
            if content_cols == view.cols && content_rows == view.rows {
                return;
            }
            (view.owner.clone(), view.terminal_id.clone(), content_cols, content_rows)
        };
        match self.agents.terminals.resize_owned(&owner, &terminal_id, content_cols, content_rows) {
            Ok(_) => match self.agents.terminals.screen_owned(&owner, &terminal_id) {
                Ok(screen) => {
                    if let Some(view) = self.agents.terminal_attach.view.as_mut() {
                        view.apply_screen(screen);
                    }
                }
                Err(error) => self.disable_terminal_attach_edit(&error),
            },
            Err(error) => self.disable_terminal_attach_edit(&error),
        }
    }

    fn disable_terminal_attach_edit(&mut self, error: &AgentError) {
        if let Some(view) = self.agents.terminal_attach.view.as_mut() {
            view.editable = false;
        }
        self.backend.status_message =
            Some(format!("terminal attach: edit disabled ({error}) — snapshot remains read-only"));
    }

    /// Refreshes the attached screen at most once per pump tick when a watch fires.
    pub(super) fn pump_terminal_attach(&mut self) {
        let transition = {
            let terminals = &self.agents.terminals;
            let Some(view) = self.agents.terminal_attach.view.as_mut() else {
                return;
            };
            if view.unavailable {
                return;
            }
            let screen_watch = view.screen_rx.has_changed();
            let exit_watch = view.exit_rx.has_changed();
            let screen_changed = matches!(screen_watch, Ok(true));
            // The PTY waiter drops its exit sender after publishing exit.
            // Treat that closed watch as one pending exit refresh while running,
            // and let the exact-owner screen lookup distinguish release/removal.
            let exit_changed =
                matches!(exit_watch, Ok(true)) || (exit_watch.is_err() && view.running);
            let screen_closed = screen_watch.is_err();
            if !screen_changed && !exit_changed && !screen_closed {
                return;
            }
            if screen_changed {
                view.screen_rx.borrow_and_update();
            }
            if matches!(exit_watch, Ok(true)) {
                view.exit_rx.borrow_and_update();
            }
            let was_editable = view.editable;
            match terminals.screen_owned(&view.owner, &view.terminal_id) {
                Ok(screen) => {
                    view.apply_screen(screen);
                    (was_editable && !view.editable)
                        .then(|| String::from("terminal exited — edit mode locked"))
                }
                Err(error) => {
                    let note = if screen_closed {
                        String::from("terminal released")
                    } else {
                        format!("terminal unavailable: {error}")
                    };
                    view.mark_unavailable(note.clone());
                    Some(note)
                }
            }
        };
        if let Some(note) = transition {
            self.backend.status_message =
                Some(format!("terminal attach: {note} — last snapshot kept; Esc detach"));
        }
    }

    /// Handles one key while a terminal attach overlay is open. In read-only
    /// mode keys scroll or detach; in edit mode every key except `Ctrl+]` is
    /// routed to the PTY.
    pub(crate) fn handle_terminal_attach_key(&mut self, key: KeyEvent) -> bool {
        if !self.agents.terminal_attach.is_open() {
            return false;
        }
        if is_terminal_attach_edit_toggle(key) {
            let editable =
                self.agents.terminal_attach.view.as_ref().is_some_and(|view| view.editable);
            self.set_terminal_attach_editable(!editable);
            return true;
        }
        let editable = self.agents.terminal_attach.view.as_ref().is_some_and(|view| view.editable);
        if editable {
            let ready = self
                .agents
                .terminal_attach
                .view
                .as_ref()
                .is_some_and(|view| !view.unavailable && view.running);
            if !ready {
                if let Some(view) = self.agents.terminal_attach.view.as_mut() {
                    view.editable = false;
                }
                self.backend.status_message =
                    Some(String::from("terminal is not running — edit mode locked"));
                return true;
            }
            if let Some(bytes) = key_event_to_pty_bytes(&key) {
                self.send_terminal_attach_input(&bytes);
            }
            return true;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
                self.agents.terminal_attach.view = None;
                self.backend.status_message = Some(String::from("terminal attach closed"));
                return true;
            }
            _ => {}
        }
        if let Some(view) = self.agents.terminal_attach.view.as_mut() {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => view.scroll_rows(-1),
                KeyCode::Down | KeyCode::Char('j') => view.scroll_rows(1),
                KeyCode::PageUp => view.scroll_rows(-ATTACH_SCROLL_PAGE),
                KeyCode::PageDown | KeyCode::Char(' ') => view.scroll_rows(ATTACH_SCROLL_PAGE),
                KeyCode::Left | KeyCode::Char('h') => view.scroll_cols(-ATTACH_SCROLL_HORIZONTAL),
                KeyCode::Right | KeyCode::Char('l') => view.scroll_cols(ATTACH_SCROLL_HORIZONTAL),
                KeyCode::Home | KeyCode::Char('g') => {
                    view.scroll_row = 0;
                    view.scroll_col = 0;
                }
                KeyCode::End | KeyCode::Char('G') => {
                    view.scroll_row = view.max_scroll_row();
                }
                _ => {}
            }
        }
        true
    }

    fn send_terminal_attach_input(&mut self, bytes: &[u8]) {
        let Some((owner, terminal_id)) = self
            .agents
            .terminal_attach
            .view
            .as_ref()
            .map(|view| (view.owner.clone(), view.terminal_id.clone()))
        else {
            return;
        };
        if let Err(error) = self.agents.terminals.input_owned(&owner, &terminal_id, bytes) {
            if let Some(view) = self.agents.terminal_attach.view.as_mut() {
                view.editable = false;
            }
            self.backend.status_message = Some(format!(
                "terminal input failed: {error} — edit disabled; snapshot remains read-only"
            ));
        }
    }

    /// Routes pasted text while an attach overlay is open. Always consumes the
    /// paste so it can never leak into the agents composer; read-only attach
    /// discards it, editable attach writes bounded chunks to the PTY.
    pub(crate) fn handle_terminal_attach_paste(&mut self, text: &str) -> bool {
        let Some((editable, unavailable, running)) = self
            .agents
            .terminal_attach
            .view
            .as_ref()
            .map(|view| (view.editable, view.unavailable, view.running))
        else {
            return false;
        };
        if !editable {
            self.backend.status_message =
                Some(String::from("terminal attach read-only — Ctrl+] enables edit input"));
            return true;
        }
        if unavailable || !running {
            if let Some(view) = self.agents.terminal_attach.view.as_mut() {
                view.editable = false;
            }
            self.backend.status_message =
                Some(String::from("terminal is not running — edit mode locked"));
            return true;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if normalized.is_empty() {
            return true;
        }
        let mut offset = 0usize;
        while offset < normalized.len() {
            let mut end = (offset + MAX_PTY_INPUT_BYTES).min(normalized.len());
            while end > offset && !normalized.is_char_boundary(end) {
                end -= 1;
            }
            if end == offset {
                break;
            }
            self.send_terminal_attach_input(&normalized.as_bytes()[offset..end]);
            let still_editable =
                self.agents.terminal_attach.view.as_ref().is_some_and(|view| view.editable);
            if !still_editable {
                break;
            }
            offset = end;
        }
        true
    }

    /// Mouse wheel support while a terminal attach overlay is open.
    pub(crate) fn handle_terminal_attach_wheel(&mut self, delta: isize) -> bool {
        let Some(view) = self.agents.terminal_attach.view.as_mut() else {
            return false;
        };
        view.scroll_rows(delta);
        true
    }
}
