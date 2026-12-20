//! `impl App`: portable function-key aliases for agent actions whose default
//! bindings need keys legacy terminals cannot encode.
//!
//! The aliases are active on every platform, not just macOS, so key behavior
//! stays identical across operating systems. They exist because macOS
//! Terminal.app has no Insert key, collapses `Ctrl+Shift+<letter>` to the plain
//! Ctrl byte, reserves `Ctrl-S` for flow control, and does not send
//! `Option+Enter` as Meta by default. Linux terminals get the same aliases so
//! the same physical keys work everywhere.

use crossterm::event::{KeyCode, KeyEvent};

use super::super::*;

impl App {
    /// Handles the portable function-key aliases. Returns true when consumed.
    pub(super) fn agents_handle_key_alias(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::F(2) => self.agents_open_prompt_editor(),
            KeyCode::F(3) => self.request_agent_external_editor(),
            KeyCode::F(4) => self.agents_toggle_selected_response_group(),
            KeyCode::F(5) => self.agents_stash_draft(),
            KeyCode::F(6) => self.agents_restore_draft(),
            KeyCode::F(7) => self.agents_append_draft("\n"),
            KeyCode::F(8) => self.agents_open_queue_picker(),
            _ => return false,
        }
        true
    }
}
