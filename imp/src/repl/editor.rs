//! Line editor state machine (Emacs & Vi keymaps, history, kill/yank, undo) and REPL slash classification.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Keymap {
    Emacs,
    Vi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ViMode {
    Insert,
    Normal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum KeyEvent {
    Char(char),
    Ctrl(char),
    Alt(char),
    Esc,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EditorOutcome {
    Noop,
    Redraw,
    Submit(String),
    OpenEditor,
    Interrupt,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReplLineAction {
    Noop,
    Exit,
    Help,
    SetKeymap(Keymap),
    Edit(String),
    Term(Option<String>),
    Submit(String),
}

pub(super) fn classify_repl_line(raw: &str) -> ReplLineAction {
    let t = raw.trim();
    if t.is_empty() {
        return ReplLineAction::Noop;
    }
    if matches!(t, "exit" | "quit") {
        return ReplLineAction::Exit;
    }
    if matches!(t, "/help" | "/?") {
        return ReplLineAction::Help;
    }
    if t == "/vi" {
        return ReplLineAction::SetKeymap(Keymap::Vi);
    }
    if t == "/emacs" {
        return ReplLineAction::SetKeymap(Keymap::Emacs);
    }
    if t == "/edit" || t == "/compose" {
        return ReplLineAction::Edit(String::new());
    }
    if let Some(rest) = t.strip_prefix("/edit ").or_else(|| t.strip_prefix("/compose ")) {
        return ReplLineAction::Edit(rest.trim_start().to_string());
    }
    if t == "/term" {
        return ReplLineAction::Term(None);
    }
    if let Some(rest) = t.strip_prefix("/term ") {
        let cmd = rest.trim();
        return ReplLineAction::Term((!cmd.is_empty()).then(|| cmd.to_string()));
    }
    ReplLineAction::Submit(t.to_string())
}

pub(super) fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(super) fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i >= s.len() {
        return s.len();
    }
    i += 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(super) fn word_backward_idx(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 {
        let p = prev_char_boundary(s, i);
        let ch = s[p..i].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        i = p;
    }
    if i == 0 {
        return 0;
    }
    let p0 = prev_char_boundary(s, i);
    let first_is_word = s[p0..i].chars().next().is_some_and(is_word_char);
    while i > 0 {
        let p = prev_char_boundary(s, i);
        let ch = s[p..i].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != first_is_word {
            break;
        }
        i = p;
    }
    i
}

pub(super) fn word_forward_idx(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i >= s.len() {
        return s.len();
    }
    let first = s[i..].chars().next().unwrap_or(' ');
    if !first.is_whitespace() {
        let first_is_word = is_word_char(first);
        while i < s.len() {
            let ch = s[i..].chars().next().unwrap_or(' ');
            if ch.is_whitespace() || is_word_char(ch) != first_is_word {
                break;
            }
            i = next_char_boundary(s, i);
        }
    }
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        i = next_char_boundary(s, i);
    }
    i
}

pub(super) fn word_end_idx(s: &str, idx: usize) -> usize {
    let mut i = next_char_boundary(s, idx.min(s.len()));
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        i = next_char_boundary(s, i);
    }
    if i >= s.len() {
        return prev_char_boundary(s, s.len());
    }
    let first_is_word = s[i..].chars().next().is_some_and(is_word_char);
    let mut last = i;
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != first_is_word {
            break;
        }
        last = i;
        i = next_char_boundary(s, i);
    }
    last
}

pub(super) struct LineEditor {
    pub(super) buf: String,
    pub(super) cursor: usize,
    pub(super) keymap: Keymap,
    pub(super) vi_mode: ViMode,
    history: Vec<String>,
    history_idx: Option<usize>,
    draft_before_history: String,
    pub(super) yank: String,
    undo_stack: Vec<(String, usize)>,
    pub(super) pending_vi_op: Option<char>,
    pending_ctrl_x: bool,
}

impl LineEditor {
    pub(super) fn new(keymap: Keymap) -> Self {
        Self {
            buf: String::new(),
            cursor: 0,
            keymap,
            vi_mode: ViMode::Insert,
            history: Vec::new(),
            history_idx: None,
            draft_before_history: String::new(),
            yank: String::new(),
            undo_stack: Vec::new(),
            pending_vi_op: None,
            pending_ctrl_x: false,
        }
    }

    pub(super) fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
        self.vi_mode = ViMode::Insert;
        self.pending_vi_op = None;
        self.pending_ctrl_x = false;
    }

    pub(super) fn set_buffer(&mut self, text: String) {
        self.save_undo();
        self.buf = text;
        self.cursor = self.buf.len();
        if self.keymap == Keymap::Vi && self.vi_mode == ViMode::Normal {
            self.clamp_vi_normal_cursor();
        }
        self.history_idx = None;
        self.pending_vi_op = None;
    }

    pub(super) fn prompt_prefix(&self) -> &'static str {
        match self.keymap {
            Keymap::Emacs => "imp> ",
            Keymap::Vi => match self.vi_mode {
                ViMode::Insert => "[vi:ins] imp> ",
                ViMode::Normal => "[vi:cmd] imp> ",
            },
        }
    }

    pub(super) fn save_undo(&mut self) {
        if self
            .undo_stack
            .last()
            .is_some_and(|(b, c)| b == &self.buf && *c == self.cursor)
        {
            return;
        }
        self.undo_stack.push((self.buf.clone(), self.cursor));
        if self.undo_stack.len() > 64 {
            self.undo_stack.remove(0);
        }
    }

    pub(super) fn undo(&mut self) -> bool {
        if let Some((b, c)) = self.undo_stack.pop() {
            self.buf = b;
            self.cursor = c.min(self.buf.len());
            true
        } else {
            false
        }
    }

    pub(super) fn push_history(&mut self, line: &str) {
        let t = line.trim();
        if t.is_empty() {
            return;
        }
        if self.history.last().is_some_and(|prev| prev == t) {
            return;
        }
        self.history.push(t.to_string());
        if self.history.len() > 500 {
            self.history.remove(0);
        }
    }

    pub(super) fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let next_idx = match self.history_idx {
            None => {
                self.draft_before_history = self.buf.clone();
                self.history.len() - 1
            }
            Some(0) => return false,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.buf = self.history[next_idx].clone();
        self.cursor = self.buf.len();
        true
    }

    pub(super) fn history_next(&mut self) -> bool {
        let Some(idx) = self.history_idx else {
            return false;
        };
        if idx + 1 < self.history.len() {
            let next_idx = idx + 1;
            self.history_idx = Some(next_idx);
            self.buf = self.history[next_idx].clone();
        } else {
            self.history_idx = None;
            self.buf = std::mem::take(&mut self.draft_before_history);
        }
        self.cursor = self.buf.len();
        true
    }

    pub(super) fn submit_current(&mut self) -> EditorOutcome {
        let out = std::mem::take(&mut self.buf);
        self.cursor = 0;
        self.history_idx = None;
        self.draft_before_history.clear();
        self.undo_stack.clear();
        self.pending_vi_op = None;
        self.pending_ctrl_x = false;
        if self.keymap == Keymap::Vi {
            self.vi_mode = ViMode::Insert;
        }
        self.push_history(&out);
        EditorOutcome::Submit(out)
    }

    pub(super) fn clamp_vi_normal_cursor(&mut self) {
        if self.buf.is_empty() {
            self.cursor = 0;
        } else if self.cursor >= self.buf.len() {
            self.cursor = prev_char_boundary(&self.buf, self.buf.len());
        }
    }

    fn insert_char(&mut self, c: char) {
        self.save_undo();
        self.buf.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.save_undo();
        let prev = prev_char_boundary(&self.buf, self.cursor);
        self.buf.drain(prev..self.cursor);
        self.cursor = prev;
        true
    }

    pub(super) fn delete_at_cursor(&mut self) -> bool {
        if self.cursor >= self.buf.len() {
            return false;
        }
        self.save_undo();
        let next = next_char_boundary(&self.buf, self.cursor);
        self.yank = self.buf.drain(self.cursor..next).collect();
        true
    }

    pub(super) fn kill_range(&mut self, start: usize, end: usize) -> bool {
        if start >= end || end > self.buf.len() {
            return false;
        }
        self.save_undo();
        self.yank = self.buf.drain(start..end).collect();
        self.cursor = start;
        true
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> EditorOutcome {
        if self.pending_ctrl_x {
            self.pending_ctrl_x = false;
            if matches!(key, KeyEvent::Ctrl('e') | KeyEvent::Char('e')) {
                return EditorOutcome::OpenEditor;
            }
        }
        if matches!(key, KeyEvent::Ctrl('x')) {
            self.pending_ctrl_x = true;
            return EditorOutcome::Noop;
        }
        if matches!(key, KeyEvent::Ctrl('c')) {
            self.buf.clear();
            self.cursor = 0;
            self.history_idx = None;
            self.pending_vi_op = None;
            if self.keymap == Keymap::Vi {
                self.vi_mode = ViMode::Insert;
            }
            return EditorOutcome::Interrupt;
        }
        if matches!(key, KeyEvent::Ctrl('d')) && self.buf.is_empty() {
            return EditorOutcome::Eof;
        }
        if matches!(key, KeyEvent::Ctrl('g')) {
            return EditorOutcome::OpenEditor;
        }

        match (self.keymap, self.vi_mode) {
            (Keymap::Vi, ViMode::Normal) => self.handle_vi_normal(key),
            (Keymap::Vi, ViMode::Insert) => self.handle_insert(key, true),
            (Keymap::Emacs, _) => self.handle_insert(key, false),
        }
    }

    fn handle_insert(&mut self, key: KeyEvent, vi_insert: bool) -> EditorOutcome {
        match key {
            KeyEvent::Esc => {
                if vi_insert {
                    self.vi_mode = ViMode::Normal;
                    self.pending_vi_op = None;
                    self.clamp_vi_normal_cursor();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Enter => self.submit_current(),
            KeyEvent::Char(c) => {
                self.insert_char(c);
                EditorOutcome::Redraw
            }
            KeyEvent::Backspace | KeyEvent::Ctrl('h') => Self::redraw_if(self.backspace()),
            KeyEvent::Delete | KeyEvent::Ctrl('d') => Self::redraw_if(self.delete_at_cursor()),
            KeyEvent::Left | KeyEvent::Ctrl('b') => {
                let prev = prev_char_boundary(&self.buf, self.cursor);
                if prev != self.cursor {
                    self.cursor = prev;
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Right | KeyEvent::Ctrl('f') => {
                let next = next_char_boundary(&self.buf, self.cursor);
                if next != self.cursor {
                    self.cursor = next;
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Home | KeyEvent::Ctrl('a') => {
                if self.cursor != 0 {
                    self.cursor = 0;
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::End | KeyEvent::Ctrl('e') => {
                if self.cursor != self.buf.len() {
                    self.cursor = self.buf.len();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            KeyEvent::Alt(c) => self.handle_insert_alt(c, vi_insert),
            KeyEvent::Up | KeyEvent::Ctrl('p') => Self::redraw_if(self.history_prev()),
            KeyEvent::Down | KeyEvent::Ctrl('n') => Self::redraw_if(self.history_next()),
            KeyEvent::Ctrl('w') => {
                let start = word_backward_idx(&self.buf, self.cursor);
                Self::redraw_if(self.kill_range(start, self.cursor))
            }
            KeyEvent::Ctrl('u') => Self::redraw_if(self.kill_range(0, self.cursor)),
            KeyEvent::Ctrl('k') => {
                let len = self.buf.len();
                Self::redraw_if(self.kill_range(self.cursor, len))
            }
            KeyEvent::Ctrl('y') => {
                if !self.yank.is_empty() {
                    self.save_undo();
                    self.buf.insert_str(self.cursor, &self.yank);
                    self.cursor += self.yank.len();
                    EditorOutcome::Redraw
                } else {
                    EditorOutcome::Noop
                }
            }
            _ => EditorOutcome::Noop,
        }
    }

    fn redraw_if(changed: bool) -> EditorOutcome {
        if changed {
            EditorOutcome::Redraw
        } else {
            EditorOutcome::Noop
        }
    }

    fn handle_insert_alt(&mut self, c: char, vi_insert: bool) -> EditorOutcome {
        if vi_insert {
            self.vi_mode = ViMode::Normal;
            self.pending_vi_op = None;
            self.clamp_vi_normal_cursor();
            return match self.handle_vi_normal(KeyEvent::Char(c)) {
                EditorOutcome::Noop => EditorOutcome::Redraw,
                other => other,
            };
        }
        match c.to_ascii_lowercase() {
            'b' => {
                self.cursor = word_backward_idx(&self.buf, self.cursor);
                EditorOutcome::Redraw
            }
            'f' => {
                self.cursor = word_forward_idx(&self.buf, self.cursor);
                EditorOutcome::Redraw
            }
            _ => EditorOutcome::Noop,
        }
    }
}
