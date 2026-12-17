//! Minimal tmux state tree (`Session -> Window -> SplitNode -> Pane`) and structural verbs.

use crate::queue::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir { #[default] Horizontal, Vertical }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutKind { EvenHorizontal, EvenVertical, MainVertical, MainHorizontal, #[default] Tiled }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pane { pub id: String, pub title: String, pub kind: String, #[serde(default)] pub spec: Value }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub chord: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Popup {
    pub title: String,
    pub kind: String,
    #[serde(default)]
    pub spec: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum SplitNode {
    Pane(Pane),
    Split { dir: SplitDir, ratio: f32, a: Box<SplitNode>, b: Box<SplitNode> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: String,
    pub name: String,
    pub root: SplitNode,
    pub active_pane: String,
    #[serde(default)]
    pub zoomed_pane: Option<String>,
    #[serde(default)]
    pub layout: LayoutKind,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub windows: Vec<Window>,
    #[serde(default)]
    pub active_window: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TmuxState {
    pub sessions: Vec<Session>,
    pub active_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popup: Option<Popup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub floating: Vec<Pane>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, KeyBinding>,
    #[serde(default)]
    next_session: u64,
    #[serde(default)]
    next_window: u64,
    #[serde(default)]
    next_pane: u64,
    #[serde(default)]
    next_floating: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum TmuxCmd {
    NewSession { name: Option<String> },
    #[serde(alias = "switch-session")]
    SwitchClient { target: String },
    RenameSession { target: Option<String>, name: String },
    KillSession { target: String },
    NewWindow { session: Option<String>, name: Option<String>, pane_kind: Option<String>, pane_title: Option<String>, pane_spec: Option<Value> },
    SelectWindow { target: String },
    RenameWindow { target: Option<String>, name: String },
    KillWindow { target: String },
    SplitWindow { target: Option<String>, dir: SplitDir, ratio: Option<f32>, pane_kind: Option<String>, pane_title: Option<String>, pane_spec: Option<Value> },
    SelectPane { target: String },
    ResizePane { target: Option<String>, #[serde(default)] peer: Option<String>, zoom: Option<bool>, delta: Option<f32>, ratio: Option<f32> },
    SelectLayout { target: Option<String>, layout: LayoutKind },
    SwapPane { a: String, b: String },
    KillPane { target: String },
    SetPane { target: Option<String>, title: Option<String>, kind: Option<String>, spec: Option<Value> },
    SetPaneSpec { target: String, spec: Value },
    DisplayPopup { title: Option<String>, kind: String, spec: Option<Value>, width: Option<String>, height: Option<String> },
    ClosePopup,
    DisplayFloating { id: Option<String>, title: Option<String>, kind: String, spec: Option<Value> },
    CloseFloating { target: Option<String> },
    DisplayMessage { text: String, level: Option<String>, duration_ms: Option<u64> },
    CloneWindow { source: String, name: Option<String>, #[serde(default)] params: BTreeMap<String, Value> },
    BindKey { chord: String, command: String, #[serde(default, skip_serializing_if = "Option::is_none")] title: Option<String> },
    UnbindKey { chord: String },
}

fn clamp_ratio(r: f32) -> f32 { if r.is_finite() { r.clamp(0.1, 0.9) } else { 0.5 } }

fn blank_node() -> SplitNode {
    SplitNode::Pane(Pane { id: String::new(), title: String::new(), kind: String::new(), spec: Value::Null })
}

impl SplitNode {
    fn contains(&self, id: &str) -> bool {
        match self {
            Self::Pane(p) => p.id == id,
            Self::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a Pane>) {
        match self {
            Self::Pane(p) => out.push(p),
            Self::Split { a, b, .. } => {
                a.collect(out);
                b.collect(out);
            }
        }
    }

    fn take_panes(self) -> Vec<Pane> {
        match self {
            Self::Pane(p) => vec![p],
            Self::Split { a, b, .. } => {
                let mut out = a.take_panes();
                out.extend(b.take_panes());
                out
            }
        }
    }

    fn find_mut(&mut self, id: &str) -> Option<&mut Pane> {
        match self {
            Self::Pane(p) => (p.id == id).then_some(p),
            Self::Split { a, b, .. } => a.find_mut(id).or_else(|| b.find_mut(id)),
        }
    }

    fn split_at(&mut self, target: &str, dir: SplitDir, ratio: f32, new_pane: Pane) -> bool {
        match self {
            Self::Pane(p) if p.id == target => {
                let existing = p.clone();
                *self = Self::Split {
                    dir,
                    ratio: clamp_ratio(ratio),
                    a: Box::new(Self::Pane(existing)),
                    b: Box::new(Self::Pane(new_pane)),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { a, b, .. } => {
                a.split_at(target, dir, ratio, new_pane.clone())
                    || b.split_at(target, dir, ratio, new_pane)
            }
        }
    }

    fn resize_at(&mut self, target: &str, peer: Option<&str>, ratio: Option<f32>, delta: Option<f32>) -> bool {
        let Self::Split { ratio: r, a, b, .. } = self else { return false; };
        let (in_a, in_b) = (a.contains(target), b.contains(target));
        if !in_a && !in_b { return false; }
        if let Some(p) = peer {
            let (pa, pb) = (a.contains(p), b.contains(p));
            if in_a && pa { return a.resize_at(target, Some(p), ratio, delta); }
            if in_b && pb { return b.resize_at(target, Some(p), ratio, delta); }
            if !((in_a && pb) || (in_b && pa)) { return false; }
        } else if a.resize_at(target, None, ratio, delta) || b.resize_at(target, None, ratio, delta) {
            return true;
        }
        *r = match (ratio, delta) {
            (Some(next), _) => clamp_ratio(next),
            (None, Some(d)) => clamp_ratio(if in_a { *r + d } else { *r - d }),
            (None, None) => *r,
        };
        true
    }

    fn remove_pane(self, target: &str) -> (Option<Self>, bool) {
        match self {
            Self::Pane(p) => if p.id == target { (None, true) } else { (Some(Self::Pane(p)), false) },
            Self::Split { dir, ratio, a, b } => {
                let (na, ra) = a.remove_pane(target);
                if ra {
                    let next = match na {
                        Some(l) => Self::Split { dir, ratio, a: Box::new(l), b },
                        None => *b,
                    };
                    return (Some(next), true);
                }
                let (nb, rb) = b.remove_pane(target);
                let l = na.unwrap();
                let next = match nb {
                    Some(r) => Self::Split { dir, ratio, a: Box::new(l), b: Box::new(r) },
                    None => l,
                };
                (Some(next), rb)
            }
        }
    }

    fn clone_with_ids(&self, state: &mut TmuxState) -> Self {
        match self {
            Self::Pane(p) => Self::Pane(Pane {
                id: state.alloc_pane_id(),
                title: p.title.clone(),
                kind: p.kind.clone(),
                spec: p.spec.clone(),
            }),
            Self::Split { dir, ratio, a, b } => Self::Split {
                dir: *dir,
                ratio: *ratio,
                a: Box::new(a.clone_with_ids(state)),
                b: Box::new(b.clone_with_ids(state)),
            },
        }
    }
}

fn stack_nodes(nodes: Vec<SplitNode>, dir: SplitDir) -> SplitNode {
    let mut iter = nodes.into_iter().rev();
    let mut node = iter.next().unwrap();
    let mut count = 1usize;
    for n in iter {
        count += 1;
        node = SplitNode::Split {
            dir,
            ratio: clamp_ratio(1.0 / count as f32),
            a: Box::new(n),
            b: Box::new(node),
        };
    }
    node
}

fn build_layout(panes: Vec<Pane>, layout: LayoutKind) -> SplitNode {
    if panes.len() <= 1 {
        return SplitNode::Pane(panes.into_iter().next().unwrap());
    }
    let to_nodes = |ps: Vec<Pane>| ps.into_iter().map(SplitNode::Pane).collect();
    match layout {
        LayoutKind::EvenHorizontal => stack_nodes(to_nodes(panes), SplitDir::Horizontal),
        LayoutKind::EvenVertical => stack_nodes(to_nodes(panes), SplitDir::Vertical),
        LayoutKind::MainVertical | LayoutKind::MainHorizontal => {
            let (outer, inner) = if matches!(layout, LayoutKind::MainVertical) {
                (SplitDir::Horizontal, SplitDir::Vertical)
            } else {
                (SplitDir::Vertical, SplitDir::Horizontal)
            };
            let mut rest = panes;
            let main = SplitNode::Pane(rest.remove(0));
            SplitNode::Split {
                dir: outer,
                ratio: 0.6,
                a: Box::new(main),
                b: Box::new(stack_nodes(to_nodes(rest), inner)),
            }
        }
        LayoutKind::Tiled => {
            let cols = (panes.len() as f32).sqrt().ceil() as usize;
            let rows: Vec<SplitNode> = panes
                .chunks(cols.max(1))
                .map(|c| stack_nodes(to_nodes(c.to_vec()), SplitDir::Horizontal))
                .collect();
            stack_nodes(rows, SplitDir::Vertical)
        }
    }
}

fn remove_window_at(s: &mut Session, wi: usize) -> Window {
    let removed = s.windows.remove(wi);
    if s.active_window.as_deref() == Some(&removed.id) {
        let ret = removed
            .params
            .get("return_to")
            .and_then(Value::as_str)
            .filter(|id| s.windows.iter().any(|w| w.id == *id))
            .map(ToString::to_string);
        s.active_window = ret.or_else(|| s.windows.first().map(|w| w.id.clone()));
    }
    removed
}

impl TmuxState {
    fn alloc_session_id(&mut self) -> String {
        self.next_session += 1;
        format!("s{}", self.next_session)
    }
    fn alloc_window_id(&mut self) -> String {
        self.next_window += 1;
        format!("w{}", self.next_window)
    }
    fn alloc_pane_id(&mut self) -> String {
        self.next_pane += 1;
        format!("p{}", self.next_pane)
    }
    fn alloc_floating_id(&mut self) -> String {
        self.next_floating += 1;
        format!("f{}", self.next_floating)
    }

    fn find_session_idx(&self, target: Option<&str>) -> Result<usize, String> {
        let key = target.or(self.active_session.as_deref()).ok_or("no active session")?;
        self.sessions
            .iter()
            .position(|s| s.id == key || s.name == key)
            .ok_or_else(|| format!("session not found: {key}"))
    }

    fn find_window_loc(&self, target: Option<&str>) -> Result<(usize, usize), String> {
        if let Some(key) = target {
            for (si, s) in self.sessions.iter().enumerate() {
                if let Some(wi) = s.windows.iter().position(|w| w.id == key || w.name == key) {
                    return Ok((si, wi));
                }
            }
            return Err(format!("window not found: {key}"));
        }
        let si = self.find_session_idx(None)?;
        let wid = self.sessions[si].active_window.as_deref().ok_or("no active window")?;
        let wi = self.sessions[si]
            .windows
            .iter()
            .position(|w| w.id == wid)
            .ok_or_else(|| format!("window not found: {wid}"))?;
        Ok((si, wi))
    }

    fn find_pane_loc(&self, target: Option<&str>) -> Result<(usize, usize, String), String> {
        if let Some(pid) = target {
            for (si, s) in self.sessions.iter().enumerate() {
                for (wi, w) in s.windows.iter().enumerate() {
                    if w.root.contains(pid) {
                        return Ok((si, wi, pid.to_string()));
                    }
                }
            }
            return Err(format!("pane not found: {pid}"));
        }
        let (si, wi) = self.find_window_loc(None)?;
        Ok((si, wi, self.sessions[si].windows[wi].active_pane.clone()))
    }

    fn make_pane(
        &mut self,
        kind: Option<String>,
        title: Option<String>,
        spec: Option<Value>,
    ) -> Pane {
        let id = self.alloc_pane_id();
        Pane {
            title: title.unwrap_or_else(|| format!("pane {id}")),
            kind: kind.unwrap_or_else(|| "blank".into()),
            spec: spec.unwrap_or(Value::Null),
            id,
        }
    }

    fn make_window(&mut self, name: String, pane: Pane) -> Window {
        let wid = self.alloc_window_id();
        let pid = pane.id.clone();
        Window {
            id: wid,
            name,
            root: SplitNode::Pane(pane),
            active_pane: pid,
            zoomed_pane: None,
            layout: LayoutKind::Tiled,
            params: BTreeMap::new(),
        }
    }

    pub(crate) fn apply(&mut self, cmd: TmuxCmd) -> Result<Vec<Event>, String> {
        match cmd {
            TmuxCmd::SetPane { target, title, kind, spec } => {
                let (si, wi, pid) = self.find_pane_loc(target.as_deref())?;
                let wid = self.sessions[si].windows[wi].id.clone();
                if let Some(p) = self.sessions[si].windows[wi].root.find_mut(&pid) {
                    if let Some(t) = title { p.title = t; }
                    if let Some(k) = kind { p.kind = k; }
                    if let Some(s) = spec { p.spec = s; }
                }
                Ok(vec![Event::new("pane.updated", json!({"window": wid, "pane": pid}))])
            }
            TmuxCmd::SetPaneSpec { target, spec } => {
                let (si, wi, pid) = self.find_pane_loc(Some(&target))?;
                let wid = self.sessions[si].windows[wi].id.clone();
                if let Some(p) = self.sessions[si].windows[wi].root.find_mut(&pid) { p.spec = spec; }
                Ok(vec![Event::new("pane.spec", json!({"window": wid, "pane": pid}))])
            }
            TmuxCmd::DisplayPopup { title, kind, spec, width, height } => {
                let kind = require_label("popup kind", &kind)?;
                let title = title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| kind.clone());
                self.popup = Some(Popup {
                    title: title.clone(), kind: kind.clone(),
                    spec: spec.unwrap_or(Value::Null), width, height,
                });
                Ok(vec![Event::new("popup.opened", json!({"kind": kind, "title": title}))])
            }
            TmuxCmd::ClosePopup => Ok(self
                .popup
                .take()
                .map(|_| vec![Event::new("popup.closed", json!({}))])
                .unwrap_or_default()),
            TmuxCmd::DisplayFloating { id, title, kind, spec } => {
                let kind = require_label("floating kind", &kind)?;
                let title = title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| kind.clone());
                let fid = id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| self.alloc_floating_id());
                let next_spec = spec.unwrap_or(Value::Null);
                if let Some(ex) = self.floating.iter_mut().find(|f| f.id == fid) {
                    (ex.title, ex.kind, ex.spec) = (title.clone(), kind.clone(), next_spec);
                } else {
                    self.floating.push(Pane { id: fid.clone(), title: title.clone(), kind: kind.clone(), spec: next_spec });
                }
                Ok(vec![Event::new("floating.opened", json!({"id": fid, "kind": kind, "title": title}))])
            }
            TmuxCmd::CloseFloating { target } => {
                let before = self.floating.len();
                match target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(t) => self.floating.retain(|f| f.id != t && f.kind != t),
                    None => self.floating.clear(),
                }
                if self.floating.len() < before {
                    Ok(vec![Event::new("floating.closed", json!({"target": target}))])
                } else {
                    Ok(Vec::new())
                }
            }
            TmuxCmd::DisplayMessage { text, level, duration_ms } => {
                let text = require_label("message", &text)?;
                let level = level.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "info".into());
                let duration_ms = duration_ms.unwrap_or(3500).clamp(400, 30_000);
                Ok(vec![Event::new(
                    "message.displayed",
                    json!({"text": text, "level": level, "duration_ms": duration_ms}),
                )])
            }
            TmuxCmd::BindKey { chord, command, title } => {
                let chord = require_label("key chord", &chord)?;
                let command = require_label("bound command", &command)?;
                let title = title.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                self.bindings.insert(chord.clone(), KeyBinding { chord: chord.clone(), command: command.clone(), title: title.clone() });
                Ok(vec![Event::new("binding.added", json!({"chord": chord, "command": command, "title": title}))])
            }
            TmuxCmd::UnbindKey { chord } => {
                let chord = require_label("key chord", &chord)?;
                if self.bindings.remove(&chord).is_some() {
                    Ok(vec![Event::new("binding.removed", json!({"chord": chord}))])
                } else {
                    Ok(Vec::new())
                }
            }
            TmuxCmd::NewSession { .. }
            | TmuxCmd::SwitchClient { .. }
            | TmuxCmd::RenameSession { .. }
            | TmuxCmd::KillSession { .. } => self.apply_session(cmd),
            TmuxCmd::NewWindow { .. }
            | TmuxCmd::SelectWindow { .. }
            | TmuxCmd::RenameWindow { .. }
            | TmuxCmd::KillWindow { .. }
            | TmuxCmd::CloneWindow { .. } => self.apply_window(cmd),
            _ => self.apply_pane(cmd),
        }
    }

    fn apply_session(&mut self, cmd: TmuxCmd) -> Result<Vec<Event>, String> {
        match cmd {
            TmuxCmd::NewSession { name } => {
                let sid = self.alloc_session_id();
                let sname = name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| sid.clone());
                let pane = self.make_pane(None, None, None);
                let win = self.make_window("main".into(), pane);
                let (wid, pid) = (win.id.clone(), win.active_pane.clone());
                self.sessions.push(Session {
                    id: sid.clone(),
                    name: sname.clone(),
                    windows: vec![win],
                    active_window: Some(wid.clone()),
                });
                self.active_session = Some(sid.clone());
                Ok(vec![Event::new(
                    "session.created",
                    json!({"session": sid, "name": sname, "window": wid, "pane": pid}),
                )])
            }
            TmuxCmd::SwitchClient { target } => {
                let si = self.find_session_idx(Some(&target))?;
                let sid = self.sessions[si].id.clone();
                self.active_session = Some(sid.clone());
                Ok(vec![Event::new("session.switched", json!({"session": sid}))])
            }
            TmuxCmd::RenameSession { target, name } => {
                let name = require_label("session name", &name)?;
                let si = self.find_session_idx(target.as_deref())?;
                self.sessions[si].name = name.clone();
                Ok(vec![Event::new(
                    "session.renamed",
                    json!({"session": self.sessions[si].id, "name": name}),
                )])
            }
            TmuxCmd::KillSession { target } => {
                let si = self.find_session_idx(Some(&target))?;
                let removed = self.sessions.remove(si);
                if self.active_session.as_deref() == Some(&removed.id) {
                    self.active_session = self.sessions.first().map(|s| s.id.clone());
                }
                Ok(vec![Event::new("session.killed", json!({"session": removed.id}))])
            }
            _ => unreachable!(),
        }
    }

    fn apply_window(&mut self, cmd: TmuxCmd) -> Result<Vec<Event>, String> {
        match cmd {
            TmuxCmd::NewWindow { session, name, pane_kind, pane_title, pane_spec } => {
                let si = self.find_session_idx(session.as_deref())?;
                let pane = self.make_pane(pane_kind, pane_title, pane_spec);
                let win = self.make_window(name.unwrap_or_default(), pane);
                let wid = win.id.clone();
                let pid = win.active_pane.clone();
                let mut win = win;
                if win.name.trim().is_empty() {
                    win.name = wid.clone();
                }
                let wname = win.name.clone();
                let s = &mut self.sessions[si];
                s.windows.push(win);
                s.active_window = Some(wid.clone());
                Ok(vec![Event::new(
                    "window.created",
                    json!({"session": s.id, "window": wid, "name": wname, "pane": pid}),
                )])
            }
            TmuxCmd::SelectWindow { target } => {
                let (si, wi) = self.find_window_loc(Some(&target))?;
                let sid = self.sessions[si].id.clone();
                let wid = self.sessions[si].windows[wi].id.clone();
                self.active_session = Some(sid.clone());
                self.sessions[si].active_window = Some(wid.clone());
                Ok(vec![Event::new("window.selected", json!({"session": sid, "window": wid}))])
            }
            TmuxCmd::RenameWindow { target, name } => {
                let name = require_label("window name", &name)?;
                let (si, wi) = self.find_window_loc(target.as_deref())?;
                self.sessions[si].windows[wi].name = name.clone();
                Ok(vec![Event::new(
                    "window.renamed",
                    json!({"window": self.sessions[si].windows[wi].id, "name": name}),
                )])
            }
            TmuxCmd::KillWindow { target } => {
                let (si, wi) = self.find_window_loc(Some(&target))?;
                let s = &mut self.sessions[si];
                let removed = remove_window_at(s, wi);
                Ok(vec![Event::new(
                    "window.killed",
                    json!({"session": s.id, "window": removed.id}),
                )])
            }
            TmuxCmd::CloneWindow { source, name, params } => {
                let (si, wi) = self.find_window_loc(Some(&source))?;
                let src = self.sessions[si].windows[wi].clone();
                let new_wid = self.alloc_window_id();
                let new_root = src.root.clone_with_ids(self);
                let active_pane = new_root.panes()[0].id.clone();
                let mut merged = src.params;
                merged.extend(params);
                let wname = name.unwrap_or_else(|| format!("{}-copy", src.name));
                self.sessions[si].windows.push(Window {
                    id: new_wid.clone(),
                    name: wname.clone(),
                    root: new_root,
                    active_pane,
                    zoomed_pane: None,
                    layout: src.layout,
                    params: merged,
                });
                self.sessions[si].active_window = Some(new_wid.clone());
                Ok(vec![Event::new(
                    "window.cloned",
                    json!({"source": src.id, "window": new_wid, "name": wname}),
                )])
            }
            _ => unreachable!(),
        }
    }

    fn apply_pane(&mut self, cmd: TmuxCmd) -> Result<Vec<Event>, String> {
        match cmd {
            TmuxCmd::SplitWindow { target, dir, ratio, pane_kind, pane_title, pane_spec } => {
                let (si, wi, pid) = self.find_pane_loc(target.as_deref())?;
                let new_pane = self.make_pane(pane_kind, pane_title, pane_spec);
                let new_id = new_pane.id.clone();
                let w = &mut self.sessions[si].windows[wi];
                if !w.root.split_at(&pid, dir, ratio.unwrap_or(0.5), new_pane) {
                    return Err(format!("pane not found: {pid}"));
                }
                w.active_pane = new_id.clone();
                w.zoomed_pane = None;
                Ok(vec![Event::new(
                    "pane.split",
                    json!({"window": w.id, "from": pid, "pane": new_id, "dir": dir}),
                )])
            }
            TmuxCmd::SelectPane { target } => {
                let (si, wi, pid) = self.find_pane_loc(Some(&target))?;
                let wid = {
                    let w = &mut self.sessions[si].windows[wi];
                    w.active_pane = pid.clone();
                    if w.zoomed_pane.is_some() {
                        w.zoomed_pane = Some(pid.clone());
                    }
                    w.id.clone()
                };
                self.sessions[si].active_window = Some(wid.clone());
                self.active_session = Some(self.sessions[si].id.clone());
                Ok(vec![Event::new("pane.focused", json!({"window": wid, "pane": pid}))])
            }
            TmuxCmd::ResizePane { target, peer, zoom, delta, ratio } => {
                let (si, wi, pid) = self.find_pane_loc(target.as_deref())?;
                let w = &mut self.sessions[si].windows[wi];
                let mut events = Vec::new();
                if let Some(z) = zoom {
                    let next = (z && w.zoomed_pane.as_deref() != Some(&pid)).then(|| pid.clone());
                    w.zoomed_pane = next.clone();
                    events.push(Event::new("pane.zoomed", json!({"window": w.id, "pane": pid, "zoomed": next.is_some()})));
                }
                if ratio.is_some() || delta.is_some() {
                    if !w.root.resize_at(&pid, peer.as_deref(), ratio, delta) {
                        return Err(format!("pane '{pid}' has no matching split to resize"));
                    }
                    events.push(Event::new("pane.resized", json!({"window": w.id, "pane": pid, "peer": peer, "ratio": ratio, "delta": delta})));
                }
                Ok(events)
            }
            TmuxCmd::SelectLayout { target, layout } => {
                let (si, wi) = self.find_window_loc(target.as_deref())?;
                let w = &mut self.sessions[si].windows[wi];
                let panes = std::mem::replace(&mut w.root, blank_node()).take_panes();
                w.root = build_layout(panes, layout);
                w.layout = layout;
                w.zoomed_pane = None;
                Ok(vec![Event::new("window.layout", json!({"window": w.id, "layout": layout}))])
            }
            TmuxCmd::SwapPane { a, b } => {
                if a == b {
                    return Ok(Vec::new());
                }
                let (si_a, wi_a, _) = self.find_pane_loc(Some(&a))?;
                let (si_b, wi_b, _) = self.find_pane_loc(Some(&b))?;
                let mut pa = self.sessions[si_a].windows[wi_a]
                    .root
                    .find_mut(&a)
                    .ok_or_else(|| format!("pane not found: {a}"))?
                    .clone();
                let mut pb = self.sessions[si_b].windows[wi_b]
                    .root
                    .find_mut(&b)
                    .ok_or_else(|| format!("pane not found: {b}"))?
                    .clone();
                std::mem::swap(&mut pa.title, &mut pb.title);
                std::mem::swap(&mut pa.kind, &mut pb.kind);
                std::mem::swap(&mut pa.spec, &mut pb.spec);
                *self.sessions[si_a].windows[wi_a].root.find_mut(&a).unwrap() = pa;
                *self.sessions[si_b].windows[wi_b].root.find_mut(&b).unwrap() = pb;
                Ok(vec![Event::new("pane.swapped", json!({"a": a, "b": b}))])
            }
            TmuxCmd::KillPane { target } => {
                let (si, wi, pid) = self.find_pane_loc(Some(&target))?;
                let wid = self.sessions[si].windows[wi].id.clone();
                let root = std::mem::replace(&mut self.sessions[si].windows[wi].root, blank_node());
                match root.remove_pane(&pid).0 {
                    Some(r) => {
                        let w = &mut self.sessions[si].windows[wi];
                        w.root = r;
                        if w.active_pane == pid {
                            w.active_pane = w.root.panes()[0].id.clone();
                        }
                        if w.zoomed_pane.as_deref() == Some(&pid) {
                            w.zoomed_pane = None;
                        }
                        Ok(vec![Event::new("pane.killed", json!({"window": wid, "pane": pid}))])
                    }
                    None => {
                        let s = &mut self.sessions[si];
                        let _ = remove_window_at(s, wi);
                        Ok(vec![
                            Event::new("pane.killed", json!({"window": wid, "pane": pid})),
                            Event::new("window.killed", json!({"session": s.id, "window": wid})),
                        ])
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        if self.sessions.is_empty() { return Err("tmux state has no sessions".into()); }
        let max_id = |ctr: &mut u64, id: &str, pfx: char| {
            if let Some(n) = id.strip_prefix(pfx).and_then(|s| s.parse::<u64>().ok()) { *ctr = (*ctr).max(n); }
        };
        for s in &mut self.sessions {
            if s.id.trim().is_empty() || s.windows.is_empty() { return Err(format!("invalid tmux session '{}'", s.id)); }
            max_id(&mut self.next_session, &s.id, 's');
            for w in &mut s.windows {
                let panes = w.root.panes();
                if w.id.trim().is_empty() || panes.is_empty() { return Err(format!("invalid tmux window '{}'", w.id)); }
                max_id(&mut self.next_window, &w.id, 'w');
                for p in &panes { max_id(&mut self.next_pane, &p.id, 'p'); }
                if !w.root.contains(&w.active_pane) { w.active_pane = panes[0].id.clone(); }
                if w.zoomed_pane.as_deref().is_some_and(|z| !w.root.contains(z)) { w.zoomed_pane = None; }
            }
            if !s.active_window.as_deref().is_some_and(|a| s.windows.iter().any(|w| w.id == a)) {
                s.active_window = s.windows.first().map(|w| w.id.clone());
            }
        }
        if !self.active_session.as_deref().is_some_and(|a| self.sessions.iter().any(|s| s.id == a)) {
            self.active_session = self.sessions.first().map(|s| s.id.clone());
        }
        for f in &self.floating { max_id(&mut self.next_floating, &f.id, 'f'); }
        Ok(())
    }
}

fn require_label(label: &str, s: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() {
        Err(format!("{label} must not be empty"))
    } else {
        Ok(t.to_string())
    }
}

