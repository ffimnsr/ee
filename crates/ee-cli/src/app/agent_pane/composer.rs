//! Composer draft editing: char/word cursor movement and edits.
//!
//! Kept separate from `thread_ui.rs` so the transcript model stays under the
//! repository's 1K LOC module-size threshold while preserving its public API.

use super::thread_ui::AgentThreadUi;

/// Byte offset in `text` for the `char_index`-th char (clamped to the end).
fn draft_char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices().nth(char_index).map(|(index, _)| index).unwrap_or(text.len())
}

fn draft_char_count(text: &str) -> usize {
    text.chars().count()
}

/// Char index of the start of the word before `cursor` (skips whitespace).
fn draft_word_start_left(text: &str, cursor: usize) -> usize {
    let byte = draft_char_to_byte(text, cursor);
    let mut index = cursor;
    let mut skipping_whitespace = true;
    for (_, character) in text[..byte].char_indices().rev() {
        if skipping_whitespace {
            if character.is_whitespace() {
                index = index.saturating_sub(1);
                continue;
            }
            skipping_whitespace = false;
        }
        if character.is_whitespace() {
            break;
        }
        index = index.saturating_sub(1);
    }
    index
}

/// Char index just past the next word after `cursor`. From the middle of a
/// word it lands at the word end; from whitespace it lands at the start of
/// the next word.
fn draft_word_end_right(text: &str, cursor: usize) -> usize {
    let byte = draft_char_to_byte(text, cursor);
    let mut index = cursor;
    let at_word = text[byte..].chars().next().is_some_and(|character| !character.is_whitespace());
    if at_word {
        for character in text[byte..].chars() {
            if character.is_whitespace() {
                break;
            }
            index += 1;
        }
    } else {
        for character in text[byte..].chars() {
            if !character.is_whitespace() {
                break;
            }
            index += 1;
        }
    }
    index
}

impl AgentThreadUi {
    /// Byte offset of the composer caret in the draft string.
    pub(crate) fn draft_byte_at_cursor(&self) -> usize {
        draft_char_to_byte(&self.draft, self.draft_cursor)
    }

    /// Inserts text at the caret and advances it.
    pub(crate) fn draft_insert_at_cursor(&mut self, text: &str) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.insert_str(byte, text);
        self.draft_cursor += text.chars().count();
    }

    /// Removes the char before the caret.
    pub(crate) fn draft_backspace_at_cursor(&mut self) {
        if self.draft_cursor == 0 {
            return;
        }
        let start = draft_char_to_byte(&self.draft, self.draft_cursor - 1);
        let end = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.drain(start..end);
        self.draft_cursor -= 1;
    }

    /// Removes the char at the caret (forward delete); the caret stays put.
    pub(crate) fn draft_delete_forward_at_cursor(&mut self) {
        let count = draft_char_count(&self.draft);
        if self.draft_cursor >= count {
            return;
        }
        let start = draft_char_to_byte(&self.draft, self.draft_cursor);
        let end = draft_char_to_byte(&self.draft, self.draft_cursor + 1);
        self.draft.drain(start..end);
    }

    /// Moves the caret one char; clamps at the draft edges.
    pub(crate) fn draft_cursor_move(&mut self, delta: isize) {
        let count = draft_char_count(&self.draft);
        self.draft_cursor = (self.draft_cursor as isize + delta).clamp(0, count as isize) as usize;
    }

    /// Moves the caret to the previous/next word boundary.
    pub(crate) fn draft_cursor_move_word(&mut self, delta: isize) {
        if delta < 0 {
            self.draft_cursor = draft_word_start_left(&self.draft, self.draft_cursor);
        } else {
            self.draft_cursor = draft_word_end_right(&self.draft, self.draft_cursor);
        }
    }

    /// Deletes the word before the caret.
    pub(crate) fn draft_delete_word_backward(&mut self) {
        let start = draft_word_start_left(&self.draft, self.draft_cursor);
        if start == self.draft_cursor {
            return;
        }
        let end = draft_char_to_byte(&self.draft, self.draft_cursor);
        self.draft.drain(start..end);
        self.draft_cursor = start;
    }

    /// Pins the caret to the end (used after whole-draft replacements such as
    /// history navigation, stash/restore, and mention completion).
    pub(crate) fn draft_cursor_to_end(&mut self) {
        self.draft_cursor = draft_char_count(&self.draft);
    }

    /// Moves the caret to the start of the current line.
    pub(crate) fn draft_cursor_line_start(&mut self) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        let line_start = self.draft[..byte].rfind('\n').map_or(0, |index| index + 1);
        self.draft_cursor = self.draft[..line_start].chars().count();
    }

    /// Moves the caret to the end of the current line.
    pub(crate) fn draft_cursor_line_end(&mut self) {
        let byte = draft_char_to_byte(&self.draft, self.draft_cursor);
        let line_end = self.draft[byte..].find('\n').map_or(self.draft.len(), |index| byte + index);
        self.draft_cursor = self.draft[..line_end].chars().count();
    }
}
