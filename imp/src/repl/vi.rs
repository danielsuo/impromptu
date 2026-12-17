//! Vi normal-mode motions, operators, and editing handlers for [`LineEditor`].

use super::editor::{
    next_char_boundary, prev_char_boundary, word_backward_idx, word_end_idx, word_forward_idx,
    EditorOutcome, KeyEvent, LineEditor, ViMode,
};

impl LineEditor {
    pub(super) fn handle_vi_normal(&mut self, key: KeyEvent) -> EditorOutcome {
        if let Some(op) = self.pending_vi_op.take() {
            return self.handle_vi_operator(op, key);
        }
        if let Some(outcome) = self.handle_vi_motion(&key) {
            return outcome;
        }
        self.handle_vi_edit(key)
    }

    fn handle_vi_motion(&mut self, key: &KeyEvent) -> Option<EditorOutcome> {
        match key {
            KeyEvent::Enter => Some(self.submit_current()),
            KeyEvent::Char('v') => Some(EditorOutcome::OpenEditor),
            KeyEvent::Char('i') => {
                self.vi_mode = ViMode::Insert;
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('a') => {
                if self.cursor < self.buf.len() {
                    self.cursor = next_char_boundary(&self.buf, self.cursor);
                }
                self.vi_mode = ViMode::Insert;
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('I') => {
                self.cursor = 0;
                self.vi_mode = ViMode::Insert;
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('A') => {
                self.cursor = self.buf.len();
                self.vi_mode = ViMode::Insert;
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('h') | KeyEvent::Left | KeyEvent::Backspace => {
                self.cursor = prev_char_boundary(&self.buf, self.cursor);
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('l') | KeyEvent::Right => {
                let next = next_char_boundary(&self.buf, self.cursor);
                if next < self.buf.len() {
                    self.cursor = next;
                }
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('0') | KeyEvent::Char('^') | KeyEvent::Home => {
                self.cursor = 0;
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('$') | KeyEvent::End => {
                self.cursor = prev_char_boundary(&self.buf, self.buf.len());
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('w') => {
                let next = word_forward_idx(&self.buf, self.cursor);
                self.cursor = if next >= self.buf.len() {
                    prev_char_boundary(&self.buf, self.buf.len())
                } else {
                    next
                };
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('b') => {
                self.cursor = word_backward_idx(&self.buf, self.cursor);
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('e') => {
                self.cursor = word_end_idx(&self.buf, self.cursor);
                Some(EditorOutcome::Redraw)
            }
            KeyEvent::Char('k') | KeyEvent::Up => Some(if self.history_prev() {
                self.clamp_vi_normal_cursor();
                EditorOutcome::Redraw
            } else {
                EditorOutcome::Noop
            }),
            KeyEvent::Char('j') | KeyEvent::Down => Some(if self.history_next() {
                self.clamp_vi_normal_cursor();
                EditorOutcome::Redraw
            } else {
                EditorOutcome::Noop
            }),
            _ => None,
        }
    }

    fn handle_vi_edit(&mut self, key: KeyEvent) -> EditorOutcome {
        match key {
            KeyEvent::Char('x') | KeyEvent::Delete => {
                if self.delete_at_cursor() {
                    self.clamp_vi_normal_cursor();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Char('X') => {
                if self.cursor > 0 {
                    let prev = prev_char_boundary(&self.buf, self.cursor);
                    self.kill_range(prev, self.cursor);
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Char('D') => {
                let len = self.buf.len();
                if self.kill_range(self.cursor, len) {
                    self.clamp_vi_normal_cursor();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Char('C') => {
                let len = self.buf.len();
                self.kill_range(self.cursor, len);
                self.vi_mode = ViMode::Insert;
                EditorOutcome::Redraw
            }
            KeyEvent::Char('S') => {
                let len = self.buf.len();
                self.kill_range(0, len);
                self.vi_mode = ViMode::Insert;
                EditorOutcome::Redraw
            }
            KeyEvent::Char(op @ ('d' | 'c' | 'y')) => {
                self.pending_vi_op = Some(op);
                EditorOutcome::Noop
            }
            KeyEvent::Char('p') => self.vi_paste(true),
            KeyEvent::Char('P') => self.vi_paste(false),
            KeyEvent::Char('u') => {
                if self.undo() {
                    self.clamp_vi_normal_cursor();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            _ => EditorOutcome::Noop,
        }
    }

    fn vi_paste(&mut self, after: bool) -> EditorOutcome {
        if self.yank.is_empty() {
            return EditorOutcome::Noop;
        }
        self.save_undo();
        let pos = if !after || self.buf.is_empty() {
            self.cursor
        } else {
            next_char_boundary(&self.buf, self.cursor)
        };
        self.buf.insert_str(pos, &self.yank);
        self.cursor = prev_char_boundary(&self.buf, pos + self.yank.len());
        EditorOutcome::Redraw
    }

    fn handle_vi_operator(&mut self, op: char, motion: KeyEvent) -> EditorOutcome {
        let len = self.buf.len();
        let range = match motion {
            KeyEvent::Char(m) if m == op => Some((0, len)),
            KeyEvent::Char('w') => Some((self.cursor, word_forward_idx(&self.buf, self.cursor))),
            KeyEvent::Char('b') => Some((word_backward_idx(&self.buf, self.cursor), self.cursor)),
            KeyEvent::Char('$') => Some((self.cursor, len)),
            KeyEvent::Char('0') | KeyEvent::Char('^') => Some((0, self.cursor)),
            _ => None,
        };
        let Some((start, end)) = range else {
            return EditorOutcome::Noop;
        };
        if op == 'y' {
            if start < end && end <= len {
                self.yank = self.buf[start..end].to_string();
            }
            return EditorOutcome::Noop;
        }
        self.kill_range(start, end);
        if op == 'c' {
            self.vi_mode = ViMode::Insert;
        } else {
            self.clamp_vi_normal_cursor();
        }
        EditorOutcome::Redraw
    }
}
