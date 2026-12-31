//! `impl App` methods: key_sequence domain.
use super::*;

impl App {
    pub(crate) fn command_history(&self) -> &[String] {
        &self.command_history
    }
    pub(crate) fn restore_command_history(&mut self, mut history: Vec<String>) {
        const HISTORY_MAX: usize = 100;
        if history.len() > HISTORY_MAX {
            let keep_from = history.len() - HISTORY_MAX;
            history.drain(..keep_from);
        }
        self.command_history = history;
        self.history_idx = None;
        self.history_draft.clear();
    }
    pub(crate) fn handle_terminal_resize(&mut self, cols: u16, rows: u16) {
        self.last_terminal_size = (cols as usize, rows as usize);
        self.sync_backend_viewport_size();
        #[cfg(feature = "agents")]
        self.sync_terminal_attach_size(cols, rows);
    }

    pub(crate) fn handle_event(&mut self, event: Event) {
        self.expire_key_sequence_if_idle();
        self.last_input_at = Instant::now();

        match event {
            Event::Mouse(m) => {
                self.handle_mouse_event(m);
                return;
            }
            Event::Paste(text) => {
                #[cfg(feature = "agents")]
                if self.handle_terminal_attach_paste(&text) {
                    return;
                }
                self.handle_paste(text);
                return;
            }
            Event::Resize(cols, rows) => {
                self.handle_terminal_resize(cols, rows);
                return;
            }
            _ => {}
        }

        let Event::Key(mut key) = event else {
            return;
        };

        // Normalize terminal newline encodings to Enter. Ctrl+Enter arrives as
        // `KeyCode::Enter` + CONTROL (kitty CSI-u) and is preserved so the
        // prompt editor can distinguish it; only the legacy control-byte
        // aliases collapse here.
        if matches!(key.code, KeyCode::Char('\r' | '\n'))
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('m' | 'j')))
        {
            key.code = KeyCode::Enter;
            key.modifiers.remove(KeyModifiers::CONTROL);
        }
        // With kitty CSI-u encoding (pushed at startup) the legacy control
        // bytes are reported distinctly: Ctrl+[ vs Esc, Ctrl+H vs Backspace,
        // Ctrl+I vs Tab. Collapse them back so vim muscle memory behaves the
        // same on every terminal (legacy terminals already send the byte).
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('[') => {
                    key.code = KeyCode::Esc;
                    key.modifiers.remove(KeyModifiers::CONTROL);
                }
                KeyCode::Char('h') => {
                    key.code = KeyCode::Backspace;
                }
                KeyCode::Char('i') => {
                    key.code = KeyCode::Tab;
                    key.modifiers.remove(KeyModifiers::CONTROL);
                }
                _ => {}
            }
        }

        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }

        if self.plugin_picker_active() {
            if self.dispatch_context_key(key, Mode::Picker) {
                return;
            }
            self.handle_plugin_picker_text_input(key);
            return;
        }

        if self.picker.is_some() {
            if self.dispatch_context_key(key, Mode::Picker) {
                return;
            }
            self.handle_picker_text_input(key);
            return;
        }

        if self.hover_popup.is_some() && key.code == KeyCode::Esc {
            self.hover_popup = None;
            return;
        }

        if self.quickfix_focused {
            self.dispatch_context_key(key, Mode::Quickfix);
            return;
        }
        if self.location_list_focused {
            self.dispatch_context_key(key, Mode::LocationList);
            return;
        }

        if self.mode == Mode::SubstituteConfirm {
            self.dispatch_context_key(key, Mode::SubstituteConfirm);
            return;
        }
        if self.mode == Mode::PrivilegeConfirm {
            self.handle_privileged_save_confirm_key(key);
            return;
        }

        // Focused agents pane owns all keys (feature `agents`).
        #[cfg(feature = "agents")]
        if self.agents_focused() {
            if self.handle_agent_trust_key(key) {
                return;
            }
            if let Some(action) = self.lookup_action(key, Mode::Agent, None)
                && self.handle_agent_keybinding_action(action)
            {
                return;
            }
            self.handle_agent_key(key);
            return;
        }

        if self.tabs.focused_kind() == TabKind::Diff {
            if self.mode == Mode::Search {
                self.handle_diff_search_key(key);
                return;
            }
            if self.mode == Mode::Diff {
                self.handle_diff_key(key);
                return;
            }
        }

        if self.tabs.focused_kind() == TabKind::Merge && self.mode == Mode::Merge {
            self.handle_merge_key(key);
            return;
        }

        if self.handle_swift_motion_key(key) {
            return;
        }

        // Escape / Ctrl-c cancel any in-progress input (like vim).
        let cancel = key.code == KeyCode::Esc
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('c')));
        if cancel && self.has_pending_input_state() {
            self.cancel_pending_input_state();
            return;
        }

        // Capture keystrokes for the active macro recording (before processing).
        // We always push first and pop afterward if this key stops recording,
        // so the terminating `q` is not stored in the macro.
        if self.macro_register.is_some() && !self.macro_replaying {
            self.macro_buffer.push(key);
        }

        // Two-char awaiting states consume the next key unconditionally.
        if self.input_state.awaiting_register {
            self.input_state.awaiting_register = false;
            if self.input_state.awaiting_register_insert {
                self.input_state.awaiting_register_insert = false;
                if let KeyCode::Char(c) = key.code
                    && let Some(register) = RegisterName::from_char(c)
                {
                    self.insert_register_for_current_mode(register);
                }
                return;
            }
            if let KeyCode::Char(c) = key.code {
                // Uppercase designator (`"A`) appends to the lowercase register
                // on the next yank/delete; remember it for `take_register`.
                self.input_state.pending_register_append = RegisterName::is_append_char(c);
                self.input_state.pending_register = RegisterName::from_char(c);
            }
            return;
        }

        if self.input_state.awaiting_mark_set {
            self.input_state.awaiting_mark_set = false;
            if let KeyCode::Char(c) = key.code
                && c.is_ascii_lowercase()
            {
                self.set_mark(c);
            }
            return;
        }

        if let Some(line_start) = self.input_state.awaiting_mark_jump.take() {
            if let KeyCode::Char(c) = key.code {
                self.jump_to_mark(c, line_start);
            }
            return;
        }

        if self.input_state.awaiting_macro_record {
            self.input_state.awaiting_macro_record = false;
            if let KeyCode::Char(c) = key.code
                && c.is_ascii_lowercase()
            {
                self.start_macro_record(c);
            }
            return;
        }

        if self.input_state.awaiting_macro_replay {
            self.input_state.awaiting_macro_replay = false;
            if let KeyCode::Char(c) = key.code {
                let reg = if c == '@' {
                    self.last_macro
                } else if c.is_ascii_lowercase() {
                    Some(c)
                } else {
                    None
                };
                if let Some(r) = reg {
                    self.replay_macro(r);
                }
            }
            return;
        }

        if self.input_state.awaiting_window_cmd {
            self.input_state.awaiting_window_cmd = false;
            if let KeyCode::Char(c) = key.code {
                self.handle_window_cmd(c);
            }
            return;
        }

        if self.input_state.awaiting_replace_char {
            self.input_state.awaiting_replace_char = false;
            if let KeyCode::Char(c) = key.code {
                self.replace_with_char(c);
            }
            return;
        }

        // Consume the target character for `f`/`F`/`t`/`T` before normal-mode
        // key lookup so bound letters (e.g. `fi`, `fg`, `fx`) search for that
        // character instead of triggering the letter's normal-mode command.
        if self.mode != Mode::OperatorPending
            && let Some(find) = self.input_state.pending_find.take()
        {
            if let KeyCode::Char(ch) = key.code {
                let count = self.input_state.count();
                self.input_state.reset();
                for _ in 0..count {
                    self.jump_to_char(ch, find.forward, find.inclusive);
                }
            } else {
                self.input_state.reset();
            }
            self.finish_one_shot_normal(false);
            return;
        }

        if self.handle_key_sequence(key) {
            return;
        }

        let action = self.lookup_action(key, self.mode, self.input_state.prefix);

        if let Some(action) = action {
            let keep_one_shot = is_state_setting_action(&action);
            self.dispatch(action, key);
            // Reset first, then resolve the one-shot: the reset clears the
            // consumed count but must not clear the `Ctrl-o` flag itself.
            if (self.mode == Mode::Normal || self.mode.is_visual())
                && !matches!(key.code, KeyCode::Char(c) if c.is_ascii_digit())
                && self.input_state.prefix.is_none()
                && self.input_state.pending_find.is_none()
                && !self.input_state.awaiting_register
                && !self.input_state.awaiting_mark_set
                && self.input_state.awaiting_mark_jump.is_none()
                && !self.input_state.awaiting_macro_record
                && !self.input_state.awaiting_macro_replay
                && !self.input_state.awaiting_window_cmd
                && !self.input_state.awaiting_replace_char
            {
                self.input_state.reset();
            }
            self.finish_one_shot_normal(keep_one_shot);
        } else {
            self.handle_default(key);
            // Unbound key while a one-shot command is pending: resolve it now
            // (e.g. `Esc` cancels back to insert).
            self.finish_one_shot_normal(false);
        }
    }
    pub(super) fn lookup_action(
        &self,
        key: KeyEvent,
        mode: Mode,
        prefix: Option<char>,
    ) -> Option<Action> {
        let binding_key = BindingKey { mode, key: key.code, modifiers: key.modifiers, prefix };

        if let Some(action) = self.key_bindings.get(&binding_key).cloned() {
            return Some(action);
        }
        let fallback_key = BindingKey { modifiers: KeyModifiers::NONE, ..binding_key };
        if key.modifiers != KeyModifiers::NONE
            && let Some(action) = self.key_bindings.get(&fallback_key).cloned()
        {
            return Some(action);
        }

        self.plugin_keybinding_action(binding_key).or_else(|| {
            (key.modifiers != KeyModifiers::NONE)
                .then(|| self.plugin_keybinding_action(fallback_key))
                .flatten()
        })
    }

    fn plugin_keybinding_action(&self, binding: BindingKey) -> Option<Action> {
        if crate::plugin_ui::keybindings::user_unbinds(&self.config.keymap, &binding) {
            return None;
        }
        self.backend.plugin_ui.keybinding_action(&binding)
    }
    /// vim `Ctrl-o` one-shot normal: after the command completes, return to
    /// insert — unless the action only *starts* a normal-mode state (prefix,
    /// char-find, operator, register, mark, macro) or a count is mid-flight,
    /// in which case the next key continues the sequence and the flag stays.
    pub(super) fn finish_one_shot_normal(&mut self, keep: bool) {
        if !self.input_state.one_shot_normal {
            return;
        }
        if keep {
            return;
        }
        if self.mode == Mode::Normal
            && self.input_state.count_digits.is_empty()
            && self.input_state.prefix.is_none()
            && self.input_state.pending_find.is_none()
            && self.input_state.pending_operator.is_none()
            && !self.input_state.awaiting_register
            && !self.input_state.awaiting_mark_set
            && self.input_state.awaiting_mark_jump.is_none()
            && !self.input_state.awaiting_macro_record
            && !self.input_state.awaiting_macro_replay
            && !self.input_state.awaiting_window_cmd
            && !self.input_state.awaiting_replace_char
        {
            self.input_state.one_shot_normal = false;
            self.mode = Mode::Insert;
        }
    }
    pub(crate) fn active_key_sequence_node(&self) -> Option<&SequenceNode> {
        if self.input_state.key_sequence.is_empty() {
            return None;
        }
        self.key_sequences.node_for_sequence(self.mode, &self.input_state.key_sequence)
    }
    pub(crate) fn active_key_sequence_label(&self) -> Option<String> {
        self.active_key_sequence_node()?;
        Some(crate::keymap::format_key_sequence(&self.input_state.key_sequence))
    }
    pub(crate) fn active_key_hint_label(&self) -> Option<String> {
        if let Some(label) = self.active_key_sequence_label() {
            return Some(label);
        }
        if let Some(prefix) = self.input_state.prefix {
            return Some(prefix.to_string());
        }
        if self.input_state.awaiting_register {
            return Some(if self.input_state.awaiting_register_insert {
                String::from("Ctrl+r")
            } else {
                String::from("\"")
            });
        }
        if self.input_state.awaiting_mark_set {
            return Some(String::from("m"));
        }
        if let Some(line_start) = self.input_state.awaiting_mark_jump {
            return Some(if line_start { String::from("'") } else { String::from("`") });
        }
        if self.input_state.awaiting_macro_record {
            return Some(String::from("record macro"));
        }
        if self.input_state.awaiting_macro_replay {
            return Some(String::from("replay macro"));
        }
        if self.input_state.awaiting_window_cmd {
            return Some(String::from("Ctrl+w"));
        }
        if self.input_state.awaiting_replace_char {
            return Some(String::from("replace"));
        }
        None
    }
    pub(crate) fn active_key_hint_entries(&self) -> Option<Vec<crate::keymap::KeyHintEntry>> {
        let entries = if let Some(node) = self.active_key_sequence_node() {
            Some(node.hint_entries())
        } else if let Some(prefix) = self.input_state.prefix {
            let entries = crate::keymap::prefix_hint_entries(&self.key_bindings, self.mode, prefix);
            if entries.is_empty() { None } else { Some(entries) }
        } else if self.input_state.awaiting_register {
            Some(crate::keymap::register_hint_entries())
        } else if self.input_state.awaiting_mark_set {
            Some(crate::keymap::mark_set_hint_entries())
        } else if let Some(line_start) = self.input_state.awaiting_mark_jump {
            Some(crate::keymap::mark_jump_hint_entries(line_start))
        } else if self.input_state.awaiting_macro_record {
            Some(crate::keymap::macro_record_hint_entries())
        } else if self.input_state.awaiting_macro_replay {
            Some(crate::keymap::macro_replay_hint_entries())
        } else if self.input_state.awaiting_window_cmd {
            Some(crate::keymap::window_command_hint_entries())
        } else if self.input_state.awaiting_replace_char {
            Some(crate::keymap::replace_char_hint_entries())
        } else {
            None
        }?;

        Some(crate::keymap::with_cancel_hint(entries))
    }
    pub(super) fn has_pending_input_state(&self) -> bool {
        !self.input_state.key_sequence.is_empty()
            || self.input_state.prefix.is_some()
            || self.input_state.pending_find.is_some()
            || self.input_state.awaiting_register
            || self.input_state.awaiting_register_insert
            || self.input_state.awaiting_mark_set
            || self.input_state.awaiting_mark_jump.is_some()
            || self.input_state.awaiting_macro_record
            || self.input_state.awaiting_macro_replay
            || self.input_state.awaiting_window_cmd
            || self.input_state.awaiting_replace_char
    }
    pub(super) fn cancel_pending_input_state(&mut self) {
        self.clear_active_key_sequence();
        self.input_state.reset();
        self.backend.status_message = Some(String::from("pending input cancelled"));
    }
    pub(crate) fn pending_input_label(&self) -> Option<String> {
        if self.input_state.awaiting_register {
            return Some(if self.input_state.awaiting_register_insert {
                String::from("insert register | press register name")
            } else {
                String::from("register | press register name")
            });
        }
        if self.input_state.awaiting_mark_set {
            return Some(String::from("set mark | press a-z"));
        }
        if let Some(line_start) = self.input_state.awaiting_mark_jump {
            return Some(if line_start {
                String::from("jump to mark line | press mark")
            } else {
                String::from("jump to mark | press mark")
            });
        }
        if self.input_state.awaiting_macro_record {
            return Some(String::from("record macro | press a-z"));
        }
        if self.input_state.awaiting_macro_replay {
            return Some(String::from("replay macro | press a-z or @"));
        }
        if self.input_state.awaiting_replace_char {
            return Some(String::from("replace | press character"));
        }
        if self.mode != Mode::OperatorPending
            && let Some(find) = self.input_state.pending_find
        {
            let direction = if find.forward { "forward" } else { "backward" };
            let kind = if find.inclusive { "find" } else { "till" };
            return Some(format!("{kind} char {direction} | press target"));
        }
        None
    }
    pub(crate) fn expire_key_sequence_if_idle(&mut self) {
        self.expire_key_sequence_if_idle_at(Instant::now());
    }
    pub(crate) fn expire_key_sequence_if_idle_at(&mut self, now: Instant) {
        let Some(last_input_at) = self.input_state.key_sequence_last_input_at else {
            return;
        };
        let timeout_ms = self.config.keymap.sequence_timeout_ms;
        if timeout_ms == 0 {
            return;
        }
        if now.duration_since(last_input_at) >= Duration::from_millis(timeout_ms) {
            self.clear_active_key_sequence();
        }
    }
    pub(super) fn clear_active_key_sequence(&mut self) {
        self.input_state.key_sequence.clear();
        self.input_state.key_sequence_last_input_at = None;
    }
    pub(super) fn can_start_key_sequence(&self) -> bool {
        matches!(
            self.mode,
            Mode::Normal | Mode::Insert | Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) && self.input_state.pending_find.is_none()
            && self.input_state.pending_operator.is_none()
            && self.input_state.text_obj_inclusive.is_none()
            && self.input_state.prefix.is_none()
            && !self.input_state.awaiting_register
            && !self.input_state.awaiting_register_insert
            && !self.input_state.awaiting_mark_set
            && self.input_state.awaiting_mark_jump.is_none()
            && !self.input_state.awaiting_macro_record
            && !self.input_state.awaiting_macro_replay
            && !self.input_state.awaiting_window_cmd
            && !self.input_state.awaiting_replace_char
            && self.mode != Mode::OperatorPending
    }
    pub(super) fn handle_key_sequence(&mut self, key: KeyEvent) -> bool {
        let now = Instant::now();

        if !self.key_sequences.has_mode(self.mode) {
            self.clear_active_key_sequence();
            return false;
        }

        if key.code == KeyCode::Esc && !self.input_state.key_sequence.is_empty() {
            self.clear_active_key_sequence();
            self.backend.status_message = Some(String::from("key sequence cancelled"));
            return true;
        }

        if self.input_state.key_sequence.is_empty() && !self.can_start_key_sequence() {
            return false;
        }

        let key_press = crate::keymap::key_press_from_event(key);
        let attempted = if self.input_state.key_sequence.is_empty() {
            vec![key_press]
        } else {
            let mut sequence = self.input_state.key_sequence.clone();
            sequence.push(key_press);
            sequence
        };

        let Some((matched_sequence, has_children, action)) = self
            .key_sequences
            .advance(self.mode, &self.input_state.key_sequence, key_press)
            .map(|(matched_sequence, node)| {
                (matched_sequence, !node.children.is_empty(), node.action.clone())
            })
        else {
            if self.input_state.key_sequence.is_empty() {
                return false;
            }
            if self.mode == Mode::Insert
                && let Some(text) = self.literal_text_for_key_sequence(&attempted)
            {
                self.clear_active_key_sequence();
                self.insert_buffer.push_str(&text);
                let _ = self.backend.send_edit("insert", json!({ "chars": text }));
                self.backend.status_message = None;
                return true;
            }
            self.clear_active_key_sequence();
            self.backend.status_message =
                Some(format!("no binding: {}", crate::keymap::format_key_sequence(&attempted)));
            return true;
        };

        self.input_state.key_sequence = matched_sequence;
        self.input_state.key_sequence_last_input_at = Some(now);
        self.backend.status_message = None;

        if !has_children {
            let Some(action) = action else {
                self.clear_active_key_sequence();
                return true;
            };
            self.clear_active_key_sequence();
            let keep_one_shot = is_state_setting_action(&action);
            self.dispatch(action, key);
            self.finish_one_shot_normal(keep_one_shot);
        }

        true
    }
    pub(super) fn literal_text_for_key_sequence(
        &self,
        sequence: &[crate::keymap::KeyPress],
    ) -> Option<String> {
        let mut text = String::new();
        for key in sequence {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT)
            {
                return None;
            }
            match key.key {
                KeyCode::Char(ch) => text.push(ch),
                KeyCode::Enter => text.push('\n'),
                _ => return None,
            }
        }
        Some(text)
    }
    pub(super) fn dispatch_context_key(&mut self, key: KeyEvent, mode: Mode) -> bool {
        let Some(action) = self.lookup_action(key, mode, None) else {
            return false;
        };
        self.dispatch(action, key);
        true
    }
    pub(super) fn handle_picker_text_input(&mut self, key: KeyEvent) {
        #[cfg(feature = "agents")]
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.kind == crate::picker::PickerKind::AgentQueue)
            && (key.code == KeyCode::Delete
                || (key.code == KeyCode::Char('d')
                    && key.modifiers.contains(KeyModifiers::CONTROL)))
        {
            self.agents_queue_picker_confirm_selected();
            return;
        }
        if let KeyCode::Char(c) = key.code
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
            && let Some(picker) = self.picker.as_mut()
        {
            picker.push_char(c);
        }
    }
}

/// Actions that only *start* a normal-mode input state instead of completing
/// a command — `Ctrl-o` one-shot normal must stay across these until the
/// multi-key command finishes.
fn is_state_setting_action(action: &crate::keymap::Action) -> bool {
    matches!(
        action,
        crate::keymap::Action::SetPrefix(_)
            | crate::keymap::Action::PendingCharFind { .. }
            | crate::keymap::Action::SetOperator(_)
            | crate::keymap::Action::RegisterPrefix
            | crate::keymap::Action::MarkSetPrefix
            | crate::keymap::Action::MarkJumpPrefix { .. }
            | crate::keymap::Action::MacroRecordToggle
            | crate::keymap::Action::MacroReplayPrefix
            | crate::keymap::Action::OneShotNormal
    )
}
