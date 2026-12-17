//! Minimal, domain-free `ui/tmux` workspace engine, priority `EventQueue`, and thin web shell.

mod parser;
pub mod queue;
pub mod state;
pub mod web;

use queue::{event_matches, EventQueue};
use std::sync::Arc;

pub use queue::Event;
pub use state::{
    KeyBinding, LayoutKind, Pane, Popup, Session, SplitDir, SplitNode, TmuxCmd, TmuxState, Window,
};

const MAX_DISPATCH_DEPTH: usize = 32;
const MAX_EVENT_HISTORY: usize = 200;

#[derive(Debug, Default)]
pub struct HookOutcome {
    pub cmds: Vec<TmuxCmd>,
    pub events: Vec<Event>,
}

type HookHandlerFn = Arc<dyn Fn(&TmuxState, &Event) -> Result<HookOutcome, String> + Send + Sync>;

struct HookEntry {
    pattern: String,
    priority: i32,
    reg_seq: usize,
    handler: HookHandlerFn,
}

pub struct TmuxEngine {
    state: TmuxState,
    queue: EventQueue,
    handlers: Vec<HookEntry>,
    history: Vec<Event>,
    next_reg: usize,
    max_dispatch_depth: usize,
}

impl Default for TmuxEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TmuxEngine {
    pub fn new() -> Self {
        let mut engine = Self::empty();
        let _ = engine.run(TmuxCmd::NewSession {
            name: Some("default".into()),
        });
        engine
    }

    pub fn empty() -> Self {
        Self {
            state: TmuxState::default(),
            queue: EventQueue::default(),
            handlers: Vec::new(),
            history: Vec::new(),
            next_reg: 0,
            max_dispatch_depth: MAX_DISPATCH_DEPTH,
        }
    }

    pub fn from_script(script: &str) -> Result<Self, String> {
        let mut engine = Self::empty();
        for (idx, raw) in script.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cmd =
                TmuxCmd::parse(line).map_err(|e| format!("script line {}: {e}", idx + 1))?;
            engine.run(cmd).map_err(|e| format!("script line {}: {e}", idx + 1))?;
        }
        Ok(engine)
    }

    /// Constructs a [`TmuxEngine`] directly from a persisted [`TmuxState`] after validating
    /// structural invariants and normalizing `next_*` ID counters.
    pub fn from_state(mut state: TmuxState) -> Result<Self, String> {
        state.validate_and_normalize()?;
        Ok(Self {
            state,
            ..Self::default()
        })
    }

    pub fn state(&self) -> &TmuxState {
        &self.state
    }

    pub fn history(&self) -> &[Event] {
        &self.history
    }

    pub fn set_window_param(&mut self, window_id: &str, key: &str, val: &str) {
        for sess in &mut self.state.sessions {
            if let Some(win) = sess.windows.iter_mut().find(|w| w.id == window_id) {
                win.params.insert(key.into(), serde_json::Value::String(val.into()));
                return;
            }
        }
    }

    pub fn on<F>(&mut self, pattern: impl Into<String>, priority: i32, handler: F)
    where
        F: Fn(&TmuxState, &Event) -> Result<HookOutcome, String> + Send + Sync + 'static,
    {
        self.next_reg += 1;
        let reg_seq = self.next_reg;
        self.handlers.push(HookEntry {
            pattern: pattern.into(),
            priority,
            reg_seq,
            handler: Arc::new(handler),
        });
        self.handlers
            .sort_by(|a, b| b.priority.cmp(&a.priority).then(a.reg_seq.cmp(&b.reg_seq)));
    }

    pub fn set_hook(
        &mut self,
        pattern: impl Into<String>,
        priority: i32,
        cmd_line: impl Into<String>,
    ) -> Result<(), String> {
        let cmd = TmuxCmd::parse(&cmd_line.into())?;
        self.on(pattern, priority, move |_, _| {
            Ok(HookOutcome {
                cmds: vec![cmd.clone()],
                events: Vec::new(),
            })
        });
        Ok(())
    }

    pub fn run(&mut self, cmd: TmuxCmd) -> Result<Vec<Event>, String> {
        let initial = self.state.apply(cmd)?;
        for ev in initial {
            self.queue.push(ev);
        }
        self.drain_queue()
    }

    pub fn emit(&mut self, event: Event) -> Result<Vec<Event>, String> {
        self.queue.push(event);
        self.drain_queue()
    }

    fn drain_queue(&mut self) -> Result<Vec<Event>, String> {
        let mut dispatched = Vec::new();
        let mut steps = 0usize;
        while let Some(ev) = self.queue.try_pop() {
            steps += 1;
            if steps > self.max_dispatch_depth {
                return Err(format!(
                    "event dispatch exceeded max depth ({})",
                    self.max_dispatch_depth
                ));
            }
            self.push_history(ev.clone());
            dispatched.push(ev.clone());
            let matching: Vec<HookHandlerFn> = self
                .handlers
                .iter()
                .filter(|h| event_matches(&h.pattern, &ev.kind))
                .map(|h| Arc::clone(&h.handler))
                .collect();
            for h in matching {
                let outcome = h(&self.state, &ev)?;
                for follow_cmd in outcome.cmds {
                    for spawned in self.state.apply(follow_cmd)? {
                        self.queue.push(spawned);
                    }
                }
                for follow_ev in outcome.events {
                    self.queue.push(follow_ev);
                }
            }
        }
        Ok(dispatched)
    }

    fn push_history(&mut self, ev: Event) {
        self.history.push(ev);
        if self.history.len() > MAX_EVENT_HISTORY {
            let excess = self.history.len() - MAX_EVENT_HISTORY;
            self.history.drain(..excess);
        }
    }
}
