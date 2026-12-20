//! Read-only human attach to one owned PTY terminal.
//!
//! The UI never writes input or waits on child processes here. Attach seeds a
//! bounded `vt100` snapshot and two nonblocking watches (screen revision and
//! exit); each `pump_agents` tick refreshes at most once when a watch signals.

use crossterm::event::{KeyCode, KeyEvent};
use ee_agent_protocol::TerminalExitStatus;
use tokio::sync::watch;

use crate::app::agent_bridge::{OwnedTerminalAttach, TerminalOwner, TerminalScreenResult};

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

/// One read-only live view of an owned PTY snapshot.
#[derive(Debug)]
pub(crate) struct TerminalAttachView {
    pub(crate) owner: TerminalOwner,
    pub(crate) terminal_id: String,
    pub(crate) name: Option<String>,
    pub(crate) kind: String,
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
    }

    fn mark_unavailable(&mut self, note: String) {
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

impl App {
    /// `/terminal <id>|attach <id>|list|detach`
    pub(super) fn agents_terminal_command(&mut self, args: &str) {
        let mut parts = args.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (None, None, None) => self.terminal_usage(),
            (Some("list"), None, None) => self.agents_list_owned_terminals(),
            (Some("detach"), None, None) => self.close_terminal_attach_command(),
            (Some("attach"), Some(id), None) => self.open_terminal_attach(id),
            (Some(id), None, None) if !matches!(id, "list" | "detach" | "attach") => {
                self.open_terminal_attach(id)
            }
            _ => self.terminal_usage(),
        }
    }

    fn terminal_usage(&mut self) {
        self.backend.status_message =
            Some(String::from("usage: /terminal <id>|attach <id>|list|detach"));
    }

    fn close_terminal_attach_command(&mut self) {
        if self.agents.terminal_attach.view.take().is_some() {
            self.backend.status_message = Some(String::from("terminal attach closed"));
        } else {
            self.backend.status_message = Some(String::from("no terminal attached"));
        }
    }

    fn open_terminal_attach(&mut self, terminal_id: &str) {
        let Some(owner) = self.active_terminal_owner() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        match self.agents.terminals.attach_owned(&owner, terminal_id) {
            Ok(owned) => {
                let name = terminal_name_label(owned.summary.name.as_deref());
                let summary = format!(
                    "attached read-only to terminal {} ({} · {}) — Esc detach",
                    owned.summary.terminal_id,
                    name,
                    owned.summary.kind.as_str()
                );
                self.agents.terminal_attach.view =
                    Some(TerminalAttachView::from_owned(owner, owned));
                self.backend.status_message = Some(summary);
            }
            Err(error) => {
                self.backend.status_message = Some(format!("terminal attach rejected: {error}"));
            }
        }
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
            match terminals.screen_owned(&view.owner, &view.terminal_id) {
                Ok(screen) => {
                    view.apply_screen(screen);
                    None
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

    /// Handles one key while a read-only terminal attach overlay is open.
    pub(crate) fn handle_terminal_attach_key(&mut self, key: KeyEvent) -> bool {
        if !self.agents.terminal_attach.is_open() {
            return false;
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

    /// Mouse wheel support while a terminal attach overlay is open.
    pub(crate) fn handle_terminal_attach_wheel(&mut self, delta: isize) -> bool {
        let Some(view) = self.agents.terminal_attach.view.as_mut() else {
            return false;
        };
        view.scroll_rows(delta);
        true
    }
}
