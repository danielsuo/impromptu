use super::ansi::AnsiKeyDecoder;
use super::editor::{
    classify_repl_line, EditorOutcome, KeyEvent, Keymap, LineEditor, ReplLineAction, ViMode,
};
use super::tty::{compose_with_editor, run_term_handoff, RawModeGuard, TermOps};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Default)]
struct RecordingTermState {
    raw_active: Arc<AtomicBool>,
    enters: Arc<AtomicUsize>,
    restores: Arc<AtomicUsize>,
}

impl TermOps for RecordingTermState {
    type Saved = ();
    fn enter_raw(&self) -> Result<Self::Saved, String> {
        self.enters.fetch_add(1, Ordering::SeqCst);
        self.raw_active.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn restore(&self, _: &Self::Saved) -> Result<(), String> {
        self.restores.fetch_add(1, Ordering::SeqCst);
        self.raw_active.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn type_str(ed: &mut LineEditor, s: &str) {
    for ch in s.chars() {
        ed.handle_key(KeyEvent::Char(ch));
    }
}

#[test]
fn emacs_editing_history_kill_yank_and_shortcuts() {
    let mut ed = LineEditor::new(Keymap::Emacs);
    type_str(&mut ed, "alpha beta");
    assert_eq!(ed.buf, "alpha beta");
    ed.handle_key(KeyEvent::Ctrl('w'));
    assert_eq!(ed.buf, "alpha ");
    ed.handle_key(KeyEvent::Ctrl('a'));
    ed.handle_key(KeyEvent::Ctrl('y'));
    assert_eq!(ed.buf, "betaalpha ");

    assert_eq!(ed.handle_key(KeyEvent::Enter), EditorOutcome::Submit("betaalpha ".into()));
    type_str(&mut ed, "second");
    assert_eq!(ed.handle_key(KeyEvent::Enter), EditorOutcome::Submit("second".into()));
    type_str(&mut ed, "draft");
    ed.handle_key(KeyEvent::Up);
    assert_eq!(ed.buf, "second");
    ed.handle_key(KeyEvent::Up);
    assert_eq!(ed.buf, "betaalpha");
    ed.handle_key(KeyEvent::Down);
    assert_eq!(ed.buf, "second");
    ed.handle_key(KeyEvent::Down);
    assert_eq!(ed.buf, "draft");

    assert_eq!(ed.handle_key(KeyEvent::Ctrl('g')), EditorOutcome::OpenEditor);
    assert_eq!(ed.handle_key(KeyEvent::Ctrl('x')), EditorOutcome::Noop);
    assert_eq!(ed.handle_key(KeyEvent::Ctrl('e')), EditorOutcome::OpenEditor);

    assert_eq!(ed.handle_key(KeyEvent::Ctrl('c')), EditorOutcome::Interrupt);
    assert!(ed.buf.is_empty());
    assert_eq!(ed.handle_key(KeyEvent::Ctrl('d')), EditorOutcome::Eof);
}

#[test]
fn vi_mode_motions_edits_undo_and_editor_trigger() {
    let mut ed = LineEditor::new(Keymap::Vi);
    assert_eq!(ed.prompt_prefix(), "[vi:ins] imp> ");
    type_str(&mut ed, "hello brave world");
    ed.handle_key(KeyEvent::Esc);
    assert_eq!(ed.vi_mode, ViMode::Normal);
    assert_eq!(ed.prompt_prefix(), "[vi:cmd] imp> ");

    ed.handle_key(KeyEvent::Char('b'));
    ed.handle_key(KeyEvent::Char('b'));
    ed.handle_key(KeyEvent::Char('d'));
    ed.handle_key(KeyEvent::Char('w'));
    assert_eq!(ed.buf, "hello world");

    ed.handle_key(KeyEvent::Char('u'));
    assert_eq!(ed.buf, "hello brave world");

    ed.handle_key(KeyEvent::Char('0'));
    ed.handle_key(KeyEvent::Char('c'));
    ed.handle_key(KeyEvent::Char('w'));
    assert_eq!(ed.vi_mode, ViMode::Insert);
    type_str(&mut ed, "hi ");
    assert_eq!(ed.buf, "hi brave world");
    ed.handle_key(KeyEvent::Esc);
    assert_eq!(ed.handle_key(KeyEvent::Char('v')), EditorOutcome::OpenEditor);
}

#[test]
fn ansi_decoder_parses_arrows_csi_alt_utf8_and_standalone_esc() {
    let mut dec = AnsiKeyDecoder::default();
    assert_eq!(
        dec.feed(b"\x1b[A\x1b[B\x1b[C\x1b[D\x1b[3~\x1bb"),
        vec![
            KeyEvent::Up,
            KeyEvent::Down,
            KeyEvent::Right,
            KeyEvent::Left,
            KeyEvent::Delete,
            KeyEvent::Alt('b'),
        ]
    );
    assert!(dec.feed(b"\x1b").is_empty());
    assert_eq!(dec.flush_pending_esc(), Some(KeyEvent::Esc));
    assert_eq!(dec.feed("é".as_bytes()), vec![KeyEvent::Char('é')]);
}

#[test]
fn raw_mode_guard_restores_on_drop_suspend_and_panic() {
    let state = RecordingTermState::default();
    {
        let _g = RawModeGuard::enter(state.clone()).unwrap();
        assert!(state.raw_active.load(Ordering::SeqCst));
        assert_eq!(state.enters.load(Ordering::SeqCst), 1);
        assert_eq!(state.restores.load(Ordering::SeqCst), 0);
    }
    assert!(!state.raw_active.load(Ordering::SeqCst));
    assert_eq!(state.restores.load(Ordering::SeqCst), 1);

    let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = RawModeGuard::enter(state.clone()).unwrap();
        assert!(state.raw_active.load(Ordering::SeqCst));
        panic!("boom");
    }));
    assert!(panic_res.is_err());
    assert!(!state.raw_active.load(Ordering::SeqCst));
    assert_eq!(state.restores.load(Ordering::SeqCst), 2);
}

#[test]
fn classify_repl_line_preserves_slash_commands_and_handles_repl_builtins() {
    assert_eq!(classify_repl_line("  "), ReplLineAction::Noop);
    assert_eq!(classify_repl_line("exit"), ReplLineAction::Exit);
    assert_eq!(classify_repl_line("quit"), ReplLineAction::Exit);
    assert_eq!(classify_repl_line("/help"), ReplLineAction::Help);
    assert_eq!(classify_repl_line("/vi"), ReplLineAction::SetKeymap(Keymap::Vi));
    assert_eq!(classify_repl_line("/emacs"), ReplLineAction::SetKeymap(Keymap::Emacs));
    assert_eq!(classify_repl_line("/edit"), ReplLineAction::Edit(String::new()));
    assert_eq!(classify_repl_line("/compose draft prompt"), ReplLineAction::Edit("draft prompt".into()));
    assert_eq!(classify_repl_line("/term"), ReplLineAction::Term(None));
    assert_eq!(classify_repl_line("/term ls -la"), ReplLineAction::Term(Some("ls -la".into())));
    for pass in ["/undo", "/context", "/compact focus auth", "/btw why?"] {
        assert_eq!(classify_repl_line(pass), ReplLineAction::Submit(pass.to_string()));
    }
}

#[test]
fn editor_compose_and_term_handoff_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let ed_script = dir.path().join("mock_ed.sh");
    std::fs::write(
        &ed_script,
        "#!/bin/sh\nprintf 'edited: ' >> \"$1.tmp\"\ncat \"$1\" >> \"$1.tmp\"\necho 'extra line' >> \"$1.tmp\"\nmv \"$1.tmp\" \"$1\"\n",
    )
    .unwrap();
    let out = compose_with_editor("hello", Some(&format!("sh {}", ed_script.display())), false)
        .unwrap();
    assert_eq!(out, "edited: hello\nextra line");

    let marker = dir.path().join("term_ran");
    let code = run_term_handoff(Some(&format!("touch {} && exit 0", marker.display())), false)
        .unwrap();
    assert_eq!(code, 0);
    assert!(marker.exists());
}

#[test]
fn vi_set_buffer_after_editor_clamps_normal_cursor_and_allows_edits() {
    let mut ed = LineEditor::new(Keymap::Vi);
    type_str(&mut ed, "abc");
    ed.handle_key(KeyEvent::Esc);
    assert_eq!(ed.vi_mode, ViMode::Normal);
    assert_eq!(ed.handle_key(KeyEvent::Char('v')), EditorOutcome::OpenEditor);

    ed.set_buffer("hello".into());
    assert_eq!(ed.vi_mode, ViMode::Normal);
    assert_eq!(ed.cursor, 4);
    ed.handle_key(KeyEvent::Char('x'));
    assert_eq!(ed.buf, "hell");
    ed.handle_key(KeyEvent::Char('0'));
    ed.handle_key(KeyEvent::Char('D'));
    assert_eq!(ed.buf, "");
}

#[test]
fn vi_fast_esc_plus_motion_and_edit_in_single_chunk() {
    let mut ed = LineEditor::new(Keymap::Vi);
    type_str(&mut ed, "foo bar");
    let mut dec = AnsiKeyDecoder::default();
    for k in dec.feed(b"\x1bbx") {
        ed.handle_key(k);
    }
    assert_eq!(ed.vi_mode, ViMode::Normal);
    assert_eq!(ed.buf, "foo ar");
}
