//! Shell-quoted `TmuxCmd::parse` parser for `ui/tmux`.

use crate::state::{LayoutKind, SplitDir, TmuxCmd};
use serde_json::Value;
use std::collections::BTreeMap;

fn take_opt(toks: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    toks.get(*idx).cloned().ok_or_else(|| format!("missing value after {flag}"))
}

fn parse_json_spec(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|_| "invalid JSON spec".into())
}

fn parse_f32_opt(toks: &[String], idx: &mut usize, flag: &str, lbl: &str) -> Result<f32, String> {
    take_opt(toks, idx, flag)?.parse::<f32>().map_err(|_| format!("invalid {lbl}"))
}

#[derive(Default)]
struct ParsedFlags {
    target: Option<String>,
    source: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    title: Option<String>,
    ratio: Option<f32>,
    delta: Option<f32>,
    spec: Option<Value>,
    width: Option<String>,
    height: Option<String>,
    level: Option<String>,
    dir: SplitDir,
    zoom: bool,
    pos: Vec<String>,
}

impl ParsedFlags {
    fn parse(verb: &str, toks: &[String]) -> Result<Self, String> {
        let (mut f, mut i) = (Self::default(), 1usize);
        let is_bind = matches!(verb, "bind-key" | "bind");
        while i < toks.len() {
            let tok = toks[i].as_str();
            if is_bind && !f.pos.is_empty() {
                f.pos.push(tok.to_string());
                i += 1;
                continue;
            }
            if let Some(raw_spec) = tok.strip_prefix("--spec=") {
                f.spec = Some(parse_json_spec(raw_spec)?);
                i += 1;
                continue;
            }
            match tok {
                "-t" => f.target = Some(take_opt(toks, &mut i, "-t")?),
                "-s" => f.source = Some(take_opt(toks, &mut i, "-s")?),
                "-n" if is_bind => {}
                "-n" => f.name = Some(take_opt(toks, &mut i, "-n")?),
                "-k" => f.kind = Some(take_opt(toks, &mut i, "-k")?),
                "-T" => f.title = Some(take_opt(toks, &mut i, "-T")?),
                "-S" | "--spec" => f.spec = Some(parse_json_spec(&take_opt(toks, &mut i, tok)?)?),
                "-w" | "--width" => f.width = Some(take_opt(toks, &mut i, tok)?),
                "-H" | "--height" => f.height = Some(take_opt(toks, &mut i, tok)?),
                "-h" if verb == "display-popup" => f.height = Some(take_opt(toks, &mut i, "-h")?),
                "-l" | "--level" => f.level = Some(take_opt(toks, &mut i, tok)?),
                "-r" => f.ratio = Some(parse_f32_opt(toks, &mut i, "-r", "ratio")?),
                "-d" => f.delta = Some(parse_f32_opt(toks, &mut i, "-d", "delta")?),
                "-h" => f.dir = SplitDir::Horizontal,
                "-v" => f.dir = SplitDir::Vertical,
                "-Z" => f.zoom = true,
                other if other.starts_with('-') => return Err(format!("unknown flag: {other}")),
                other => f.pos.push(other.to_string()),
            }
            i += 1;
        }
        Ok(f)
    }
}

impl TmuxCmd {
    pub fn parse(line: &str) -> Result<Self, String> {
        let toks = shlex::split(line).ok_or("unclosed quote or escape in tmux command")?;
        let verb = toks.first().map(String::as_str).ok_or("empty tmux command")?;
        let f = ParsedFlags::parse(verb, &toks)?;
        let mut p = f.pos.into_iter();
        let req = |opt: Option<String>, msg: &str| opt.ok_or_else(|| msg.to_string());
        match verb {
            "new-session" => Ok(Self::NewSession { name: f.name.or(f.source).or_else(|| p.next()) }),
            "switch-client" | "switch-session" => {
                Ok(Self::SwitchClient { target: req(f.target.or_else(|| p.next()), "switch-client requires target")? })
            }
            "rename-session" => {
                Ok(Self::RenameSession { target: f.target, name: req(f.name.or_else(|| p.next()), "rename-session requires name")? })
            }
            "kill-session" => {
                Ok(Self::KillSession { target: req(f.target.or_else(|| p.next()), "kill-session requires target")? })
            }
            "new-window" => Ok(Self::NewWindow {
                session: f.target, name: f.name.or_else(|| p.next()),
                pane_kind: f.kind, pane_title: f.title, pane_spec: f.spec,
            }),
            "select-window" => {
                Ok(Self::SelectWindow { target: req(f.target.or_else(|| p.next()), "select-window requires target")? })
            }
            "rename-window" => {
                Ok(Self::RenameWindow { target: f.target, name: req(f.name.or_else(|| p.next()), "rename-window requires name")? })
            }
            "kill-window" => {
                Ok(Self::KillWindow { target: req(f.target.or_else(|| p.next()), "kill-window requires target")? })
            }
            "split-window" => Ok(Self::SplitWindow {
                target: f.target, dir: f.dir, ratio: f.ratio,
                pane_kind: f.kind, pane_title: f.title, pane_spec: f.spec,
            }),
            "select-pane" => {
                Ok(Self::SelectPane { target: req(f.target.or_else(|| p.next()), "select-pane requires target")? })
            }
            "resize-pane" => Ok(Self::ResizePane {
                target: f.target, peer: f.source, zoom: f.zoom.then_some(true), delta: f.delta, ratio: f.ratio,
            }),
            "select-layout" => {
                let raw = p.next().ok_or("select-layout requires layout name")?;
                let layout = match raw.as_str() {
                    "even-horizontal" => LayoutKind::EvenHorizontal,
                    "even-vertical" => LayoutKind::EvenVertical,
                    "main-vertical" => LayoutKind::MainVertical,
                    "main-horizontal" => LayoutKind::MainHorizontal,
                    "tiled" => LayoutKind::Tiled,
                    _ => return Err(format!("unknown layout: {raw}")),
                };
                Ok(Self::SelectLayout { target: f.target, layout })
            }
            "swap-pane" => Ok(Self::SwapPane {
                a: req(f.source.or_else(|| p.next()), "swap-pane requires two pane targets")?,
                b: req(f.target.or_else(|| p.next()), "swap-pane requires second pane target")?,
            }),
            "kill-pane" => {
                Ok(Self::KillPane { target: req(f.target.or_else(|| p.next()), "kill-pane requires target")? })
            }
            "set-pane" => Ok(Self::SetPane { target: f.target, title: f.title, kind: f.kind, spec: f.spec }),
            "set-pane-spec" => {
                let target = req(f.target.or_else(|| p.next()), "set-pane-spec requires target")?;
                let spec = match f.spec {
                    Some(s) => s,
                    None => {
                        let raw = p.collect::<Vec<_>>().join(" ");
                        if raw.is_empty() { Value::Null } else { parse_json_spec(&raw)? }
                    }
                };
                Ok(Self::SetPaneSpec { target, spec })
            }
            "display-popup" => Ok(Self::DisplayPopup {
                title: f.title,
                kind: req(f.kind.or_else(|| p.next()), "display-popup requires kind")?,
                spec: f.spec, width: f.width, height: f.height,
            }),
            "close-popup" => Ok(Self::ClosePopup),
            "display-floating" => Ok(Self::DisplayFloating {
                id: f.target.or(f.name), title: f.title,
                kind: req(f.kind.or_else(|| p.next()), "display-floating requires kind")?,
                spec: f.spec,
            }),
            "close-floating" => Ok(Self::CloseFloating { target: f.target.or_else(|| p.next()) }),
            "display-message" => Ok(Self::DisplayMessage {
                text: p.collect::<Vec<_>>().join(" "),
                level: f.level,
                duration_ms: f.delta.map(|d| d.max(0.0) as u64),
            }),
            "clone-window" => Ok(Self::CloneWindow {
                source: req(f.source.or(f.target).or_else(|| p.next()), "clone-window requires source window")?,
                name: f.name.or_else(|| p.next()),
                params: BTreeMap::new(),
            }),
            "bind-key" | "bind" => {
                let chord = req(p.next(), "bind-key requires key chord")?;
                let rest: Vec<String> = p.collect();
                let command = match rest.len() {
                    0 => return Err("bind-key requires bound command".into()),
                    1 => rest.into_iter().next().unwrap(),
                    _ => rest
                        .iter()
                        .map(|t| shlex::try_quote(t).map(|q| q.into_owned()))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("invalid bound command token: {e}"))?
                        .join(" "),
                };
                if command.trim().is_empty() {
                    return Err("bind-key requires bound command".into());
                }
                Ok(Self::BindKey { chord, command, title: f.title })
            }
            "unbind-key" | "unbind" => Ok(Self::UnbindKey {
                chord: req(f.target.or_else(|| p.next()), "unbind-key requires key chord")?,
            }),
            _ => Err(format!("unknown tmux verb: {verb}")),
        }
    }
}
