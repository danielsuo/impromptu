//! Shared, zero-dependency terminal styling, glyph fallback, RAII TTY spinner,
//! `clap` theme, and structured `--agent` output/error helpers for the `imp` CLI.
//!
//! Color precedence (evaluated independently for `stdout` and `stderr`):
//! `--agent` / `IMP_AGENT=1` > `NO_COLOR` (non-empty) > `FORCE_COLOR` / `CLICOLOR_FORCE`
//! > `TERM=dumb` > `stream.is_terminal()`.
//!
//! All styling uses standard 16-color ANSI SGR attributes with no hardcoded
//! background colors so both light and dark terminals stay legible. Spinners
//! animate strictly on a real `stderr` TTY in [`OutputMode::Human`] (never on
//! pipes, even when color is forced) and erase their line on finish, drop, or
//! panic unwind.

use clap::builder::styling::{AnsiColor, Effects, Style, Styles};
use serde::Serialize;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Schema identifier emitted by [`AgentError`] in [`OutputMode::Agent`].
pub const AGENT_ERROR_SCHEMA: &str = "imp.error@v1";
/// Environment variable enabling [`OutputMode::Agent`] (`1`, `true`, or `yes`).
pub const ENV_IMP_AGENT: &str = "IMP_AGENT";
/// Upper bound accepted when parsing `COLUMNS` or `stty size`.
pub const MAX_TERMINAL_COLUMNS: usize = 1000;
/// Fallback terminal width when `COLUMNS` is unset or invalid.
pub const DEFAULT_TERMINAL_COLUMNS: usize = 80;

const MIN_CARD_WIDTH: usize = 36;
const MAX_CARD_WIDTH: usize = 96;
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);
const SPINNER_ELAPSED_AFTER: Duration = Duration::from_millis(200);
const ANSI_RESET: &str = "\x1b[0m";
const ANSI_CLEAR_LINE: &str = "\r\x1b[2K";
const OSC8_CLOSE: &str = "\x1b]8;;\x1b\\";

static AGENT_FLAG: AtomicBool = AtomicBool::new(false);

/// Effective CLI presentation mode for a single output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Interactive TTY (or forced color): ANSI colors, glyphs, and crisp cards.
    Human,
    /// Non-TTY pipe, `NO_COLOR`, or `TERM=dumb`: ANSI-free, animation-free text.
    Plain,
    /// `--agent` or `IMP_AGENT=1`: deterministic, ANSI-free, compact JSON and error envelopes.
    Agent,
}

/// Snapshot of environment and stream signals used to resolve [`OutputMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModeEnv<'a> {
    pub agent_flag: bool,
    pub imp_agent: Option<&'a str>,
    pub no_color: Option<&'a str>,
    pub force_color: Option<&'a str>,
    pub clicolor_force: Option<&'a str>,
    pub term: Option<&'a str>,
    pub is_tty: bool,
}

/// Crisp Unicode glyphs with ASCII fallback for non-UTF-8 locales and `TERM=dumb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyphs {
    pub brand: &'static str,
    pub ok: &'static str,
    pub err: &'static str,
    pub warn: &'static str,
    pub step: &'static str,
    pub dot: &'static str,
    pub rule: &'static str,
    pub arrow: &'static str,
    pub dash: &'static str,
    pub tl: &'static str,
    pub tr: &'static str,
    pub bl: &'static str,
    pub br: &'static str,
    pub vert: &'static str,
    pub tail: &'static str,
    pub spinner: &'static [&'static str],
}

/// Unicode glyph set for UTF-8 terminals.
pub const UNICODE_GLYPHS: Glyphs = Glyphs {
    brand: "◆",
    ok: "✓",
    err: "✗",
    warn: "!",
    step: "▸",
    dot: "·",
    rule: "─",
    arrow: "→",
    dash: "—",
    tl: "╭",
    tr: "╮",
    bl: "╰",
    br: "╯",
    vert: "│",
    tail: "╰─▶",
    spinner: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
};

/// Pure-ASCII glyph set for `LC_ALL=C`, `POSIX`, and `TERM=dumb`.
pub const ASCII_GLYPHS: Glyphs = Glyphs {
    brand: "*",
    ok: "+",
    err: "x",
    warn: "!",
    step: ">",
    dot: ".",
    rule: "-",
    arrow: "->",
    dash: "-",
    tl: "+",
    tr: "+",
    bl: "+",
    br: "+",
    vert: "|",
    tail: "`->",
    spinner: &["-", "\\", "|", "/"],
};

/// Sets the process-wide `--agent` flag state.
pub fn set_agent_mode(enabled: bool) {
    AGENT_FLAG.store(enabled, Ordering::Relaxed);
}

/// Scans an argv iterator (stopping at `--`) for `--agent` and records it.
pub fn init_from_args<I, S>(args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut found = false;
    for arg in args.into_iter().skip(1) {
        let s = arg.as_ref();
        if s == OsStr::new("--") {
            break;
        }
        if s == OsStr::new("--agent") {
            found = true;
            break;
        }
    }
    if found {
        set_agent_mode(true);
    }
}

/// Initializes the process-wide `--agent` flag from `std::env::args_os()`.
pub fn init_from_env_args() {
    init_from_args(std::env::args_os());
}

fn parse_truthy_env(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn parse_force_color_env(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let trimmed = v.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

/// Returns `true` when `IMP_AGENT` is set to `1`, `true`, or `yes`.
pub fn env_agent_enabled() -> bool {
    let raw = std::env::var(ENV_IMP_AGENT).ok();
    parse_truthy_env(raw.as_deref())
}

/// Returns `true` when `--agent` was passed or `IMP_AGENT` is enabled.
pub fn is_agent() -> bool {
    AGENT_FLAG.load(Ordering::Relaxed) || env_agent_enabled()
}

/// Returns `true` when `NO_COLOR` is set to a non-empty value.
pub fn env_no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Returns `true` when `TERM` is `dumb` (case-insensitive).
pub fn is_dumb_term(term: Option<&str>) -> bool {
    term.is_some_and(|t| t.trim().eq_ignore_ascii_case("dumb"))
}

/// Returns `true` when the process `TERM` is `dumb`.
pub fn env_is_dumb_term() -> bool {
    let raw = std::env::var("TERM").ok();
    is_dumb_term(raw.as_deref())
}

/// Resolves [`OutputMode`] deterministically from [`ModeEnv`].
pub fn resolve_output_mode(env: ModeEnv<'_>) -> OutputMode {
    if env.agent_flag || parse_truthy_env(env.imp_agent) {
        return OutputMode::Agent;
    }
    if env.no_color.is_some_and(|v| !v.is_empty()) {
        return OutputMode::Plain;
    }
    if parse_force_color_env(env.force_color) || parse_force_color_env(env.clicolor_force) {
        return OutputMode::Human;
    }
    if is_dumb_term(env.term) || !env.is_tty {
        return OutputMode::Plain;
    }
    OutputMode::Human
}

fn detect_mode_for_tty(is_tty: bool) -> OutputMode {
    let imp_agent = std::env::var(ENV_IMP_AGENT).ok();
    let no_color = env_no_color().then_some("1");
    let force_color = std::env::var("FORCE_COLOR").ok();
    let clicolor_force = std::env::var("CLICOLOR_FORCE").ok();
    let term = std::env::var("TERM").ok();
    resolve_output_mode(ModeEnv {
        agent_flag: AGENT_FLAG.load(Ordering::Relaxed),
        imp_agent: imp_agent.as_deref(),
        no_color,
        force_color: force_color.as_deref(),
        clicolor_force: clicolor_force.as_deref(),
        term: term.as_deref(),
        is_tty,
    })
}

/// Detects UTF-8 support from `LC_ALL`, `LC_CTYPE`, and `LANG` (in POSIX precedence order).
/// Defaults to `true` when none of the three locale variables is set.
pub fn detect_utf8_locale(
    lc_all: Option<&str>,
    lc_ctype: Option<&str>,
    lang: Option<&str>,
) -> bool {
    let chosen = [lc_all, lc_ctype, lang]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty());
    match chosen {
        None => true,
        Some(val) => {
            let lc = val.to_ascii_lowercase();
            lc.contains("utf-8") || lc.contains("utf8")
        }
    }
}

/// Detects UTF-8 locale support from the current process environment.
pub fn env_is_utf8() -> bool {
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_ctype = std::env::var("LC_CTYPE").ok();
    let lang = std::env::var("LANG").ok();
    detect_utf8_locale(lc_all.as_deref(), lc_ctype.as_deref(), lang.as_deref())
}

/// Parses a positive terminal column count clamped to `1..=MAX_TERMINAL_COLUMNS`.
pub fn parse_columns(raw: &str) -> Option<usize> {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|&c| (1..=MAX_TERMINAL_COLUMNS).contains(&c))
}

/// Returns the terminal column count from `COLUMNS`, defaulting to `80`.
pub fn terminal_columns() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|s| parse_columns(&s))
        .unwrap_or(DEFAULT_TERMINAL_COLUMNS)
}

/// Semantic terminal theme bound to a resolved [`OutputMode`], [`Glyphs`], and width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub mode: OutputMode,
    pub glyphs: &'static Glyphs,
    pub columns: usize,
    pub is_tty: bool,
}

impl Theme {
    /// Constructs a theme explicitly (useful for deterministic rendering and tests).
    pub const fn new(mode: OutputMode, unicode: bool, columns: usize, is_tty: bool) -> Self {
        Self {
            mode,
            glyphs: if unicode { &UNICODE_GLYPHS } else { &ASCII_GLYPHS },
            columns,
            is_tty,
        }
    }

    /// Resolves the theme for `stdout`.
    pub fn stdout() -> Self {
        Self::for_stream(io::stdout().is_terminal())
    }

    /// Resolves the theme for `stderr`.
    pub fn stderr() -> Self {
        Self::for_stream(io::stderr().is_terminal())
    }

    fn for_stream(is_tty: bool) -> Self {
        let mode = detect_mode_for_tty(is_tty);
        let unicode = env_is_utf8() && !env_is_dumb_term();
        Self::new(mode, unicode, terminal_columns(), is_tty)
    }

    /// Returns `true` when rich ANSI styling is active.
    pub const fn is_human(self) -> bool {
        matches!(self.mode, OutputMode::Human)
    }

    /// Returns `true` when `--agent` / `IMP_AGENT=1` is active.
    pub const fn is_agent(self) -> bool {
        matches!(self.mode, OutputMode::Agent)
    }

    /// Returns the active glyph table.
    pub const fn glyphs(self) -> &'static Glyphs {
        self.glyphs
    }

    /// Returns the matching [`clap::ColorChoice`] for this stream.
    pub const fn color_choice(self) -> clap::ColorChoice {
        match self.mode {
            OutputMode::Human => clap::ColorChoice::Always,
            OutputMode::Plain | OutputMode::Agent => clap::ColorChoice::Never,
        }
    }

    fn paint(self, sgr: &str, text: &str) -> String {
        if self.is_human() && !text.is_empty() {
            format!("\x1b[{sgr}m{text}{ANSI_RESET}")
        } else {
            text.to_string()
        }
    }

    /// Primary accent (cyan): paths, URLs, key metrics, and labels of interest.
    pub fn accent(self, text: &str) -> String {
        self.paint("36", text)
    }

    /// Positive status (green): pass, ready, active, enabled, complete.
    pub fn ok(self, text: &str) -> String {
        self.paint("32", text)
    }

    /// Warning status (amber/yellow): warnings, dry-run, deferred, needs action.
    pub fn warn(self, text: &str) -> String {
        self.paint("33", text)
    }

    /// Error status (bold red): failures, blocked states, and causal arrows.
    pub fn err(self, text: &str) -> String {
        self.paint("1;31", text)
    }

    /// Subtle chrome (dim): borders, separators, field labels, and hashes.
    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    /// High-contrast emphasis (bold): titles and primary names.
    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    /// Inline command, flag, short code, or identifier (bold cyan).
    pub fn code(self, text: &str) -> String {
        self.paint("1;36", text)
    }

    /// Sub-tool or live step attribution (magenta).
    pub fn step(self, text: &str) -> String {
        self.paint("35", text)
    }

    /// Wraps `label` in an OSC 8 clickable hyperlink to `url` strictly on an
    /// interactive `Human` TTY (`NO_COLOR`, pipes, `TERM=dumb`, and `--agent`
    /// emit `label` verbatim with zero escape sequences).
    pub fn link(self, label: &str, url: &str) -> String {
        if self.is_human()
            && self.is_tty
            && !label.is_empty()
            && !url.is_empty()
            && !url.chars().any(char::is_control)
        {
            format!("\x1b]8;;{url}\x1b\\{label}{OSC8_CLOSE}")
        } else {
            label.to_string()
        }
    }

    /// Formats a section/banner header with the brand glyph in `Human` mode.
    pub fn header(self, title: &str, subtitle: Option<&str>) -> String {
        if !self.is_human() {
            return match subtitle {
                Some(sub) if !sub.is_empty() => format!("{title} ({sub})"),
                _ => title.to_string(),
            };
        }
        let g = self.glyphs;
        match subtitle {
            Some(sub) if !sub.is_empty() => {
                format!(
                    "{} {} {} {}",
                    self.accent(g.brand),
                    self.bold(title),
                    self.dim(g.dot),
                    self.dim(sub)
                )
            }
            _ => format!("{} {}", self.accent(g.brand), self.bold(title)),
        }
    }

    /// Formats a `✓ <msg>` success line (no extra prefix in `Plain`/`Agent`).
    pub fn ok_line(self, msg: &str) -> String {
        if self.is_human() {
            format!("{} {msg}", self.ok(self.glyphs.ok))
        } else {
            msg.to_string()
        }
    }

    /// Formats a `! <msg>` warning line.
    pub fn warn_line(self, msg: &str) -> String {
        if self.is_human() {
            format!("{} {msg}", self.warn(self.glyphs.warn))
        } else {
            msg.to_string()
        }
    }

    /// Formats a `▸ <msg>` step/info line.
    pub fn step_line(self, msg: &str) -> String {
        if self.is_human() {
            format!("{} {msg}", self.step(self.glyphs.step))
        } else {
            msg.to_string()
        }
    }

    /// Formats an indented `hint: <msg>` line.
    pub fn hint_line(self, msg: &str) -> String {
        if self.is_human() {
            format!("  {} {msg}", self.accent("hint:"))
        } else {
            format!("hint: {msg}")
        }
    }

    /// Formats a scoped warning (`! scope: msg` in `Human`, `[scope] warning: msg` otherwise).
    pub fn scoped_warning(self, scope: &str, msg: &str) -> String {
        if self.is_human() {
            format!("{} {} {msg}", self.warn(self.glyphs.warn), self.dim(&format!("{scope}:")))
        } else {
            format!("[{scope}] warning: {msg}")
        }
    }

    /// Middle-truncates a path only in `Human` mode when it exceeds `max_chars`.
    pub fn fit_path(self, path: &str, max_chars: usize) -> String {
        if self.is_human() {
            middle_truncate(path, max_chars)
        } else {
            path.to_string()
        }
    }

    /// Renders a width-bounded rounded-border summary card (`╭─ ◆ title ─╮`).
    ///
    /// Every rendered line has the exact same visible character width and stays
    /// within `self.columns` (down to `MIN_CARD_WIDTH`, or `self.columns` if
    /// even narrower than that, floored at 16).
    pub fn card(self, title: &str, badge: Option<&str>, rows: &[(&str, String)]) -> String {
        let g = self.glyphs;
        let max_outer = self.columns.clamp(16, MAX_CARD_WIDTH);
        let min_outer = MIN_CARD_WIDTH.min(max_outer);

        let title_plain_len = visible_width(title);
        let badge_plain_len = badge.map_or(0, |b| visible_width(b) + 1);
        // `╭─ ◆ <title>[ <badge>] ─╮` -> fixed chrome is 8 chars (tl, rule, sp, brand, sp, sp, rule, tr).
        let header_chrome = 8;
        let title_max = max_outer.saturating_sub(header_chrome);
        let (title_shown, badge_shown) = if title_plain_len + badge_plain_len <= title_max {
            (title.to_string(), badge.map(str::to_string))
        } else {
            (truncate_visible(title, title_max), None)
        };
        let header_inner_len =
            visible_width(&title_shown) + badge_shown.as_deref().map_or(0, |b| visible_width(b) + 1);

        let key_w = rows
            .iter()
            .map(|(k, _)| visible_width(k))
            .max()
            .unwrap_or(0)
            .min(max_outer.saturating_sub(10));
        let max_row_inner = max_outer.saturating_sub(4); // `│ ` + ` │`
        let val_max = if key_w == 0 {
            max_row_inner
        } else {
            max_row_inner.saturating_sub(key_w + 2)
        };

        let prepared: Vec<(String, String, usize)> = rows
            .iter()
            .map(|(k, v)| {
                let k_fit = truncate_visible(k, key_w);
                let v_fit = truncate_visible(v, val_max);
                let row_len = if key_w == 0 {
                    visible_width(&v_fit)
                } else {
                    key_w + 2 + visible_width(&v_fit)
                };
                (k_fit, v_fit, row_len)
            })
            .collect();

        let needed_outer = prepared
            .iter()
            .map(|(_, _, len)| len + 4)
            .max()
            .unwrap_or(0)
            .max(header_inner_len + header_chrome);
        let outer = needed_outer.clamp(min_outer, max_outer);
        let inner = outer.saturating_sub(4);

        let mut out = String::new();
        let top_fill = outer.saturating_sub(header_inner_len + 7); // tl, rule, sp, brand, sp, sp, tr
        let _ = write!(
            out,
            "{} {} {}",
            self.dim(&format!("{}{}", g.tl, g.rule)),
            self.accent(g.brand),
            self.bold(&title_shown),
        );
        if let Some(ref b) = badge_shown {
            let _ = write!(out, " {b}");
        }
        let _ = writeln!(out, " {}", self.dim(&format!("{}{}", g.rule.repeat(top_fill), g.tr)));

        let vert = self.dim(g.vert);
        for (k_fit, v_fit, row_len) in prepared {
            let pad = inner.saturating_sub(row_len);
            if key_w == 0 {
                let _ = writeln!(out, "{vert} {v_fit}{} {vert}", " ".repeat(pad));
            } else {
                let k_pad = key_w.saturating_sub(visible_width(&k_fit));
                let _ = writeln!(
                    out,
                    "{vert} {}{}  {v_fit}{} {vert}",
                    self.dim(&k_fit),
                    " ".repeat(k_pad),
                    " ".repeat(pad),
                );
            }
        }

        let bottom_fill = outer.saturating_sub(2);
        let _ = write!(out, "{}", self.dim(&format!("{}{}{}", g.bl, g.rule.repeat(bottom_fill), g.br)));
        out
    }

    /// Formats a structured error for this stream's [`OutputMode`].
    pub fn format_error(self, err: &AgentError, raw_plain: &str) -> String {
        match self.mode {
            OutputMode::Agent => err.to_json_compact(),
            OutputMode::Plain => format!("Error: {}", strip_ansi(raw_plain)),
            OutputMode::Human => {
                let g = self.glyphs;
                let lines: Vec<&str> = err
                    .message
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.is_empty())
                    .collect();
                let headline = lines.first().copied().unwrap_or("command failed");
                let mut out = if err.code == "E_COMMAND_FAILED" {
                    format!("{} {}", self.err(g.err), self.bold(headline))
                } else {
                    format!(
                        "{} {} {}",
                        self.err(g.err),
                        self.err(&format!("[{}]", err.code)),
                        self.bold(headline)
                    )
                };
                if lines.len() > 1 {
                    let last = lines.len() - 1;
                    for (idx, line) in lines.iter().enumerate().skip(1) {
                        if idx == last {
                            let _ = write!(out, "\n  {} {line}", self.err(g.tail));
                        } else {
                            let _ = write!(out, "\n  {} {}", self.dim(g.vert), self.dim(line));
                        }
                    }
                }
                if let Some(ref hint) = err.hint {
                    let _ = write!(out, "\n{}", self.hint_line(hint));
                }
                out
            }
        }
    }
}

/// Returns the shared `clap` color palette (light- and dark-terminal safe).
pub fn clap_styles() -> Styles {
    Styles::styled()
        .header(Style::new().fg_color(Some(AnsiColor::Green.into())).effects(Effects::BOLD))
        .usage(Style::new().fg_color(Some(AnsiColor::Green.into())).effects(Effects::BOLD))
        .literal(Style::new().fg_color(Some(AnsiColor::Cyan.into())).effects(Effects::BOLD))
        .placeholder(Style::new().fg_color(Some(AnsiColor::Cyan.into())))
        .valid(Style::new().fg_color(Some(AnsiColor::Green.into())).effects(Effects::BOLD))
        .invalid(Style::new().fg_color(Some(AnsiColor::Yellow.into())).effects(Effects::BOLD))
        .error(Style::new().fg_color(Some(AnsiColor::Red.into())).effects(Effects::BOLD))
}

/// Prints a JSON value to `stdout`: compact single-line in [`OutputMode::Agent`],
/// pretty-printed otherwise (preserving existing `--json` behavior).
pub fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    let rendered = format_json(value)?;
    println!("{rendered}");
    Ok(())
}

/// Serializes a JSON value: compact in [`OutputMode::Agent`], pretty otherwise.
pub fn format_json<T: Serialize>(value: &T) -> Result<String, String> {
    if is_agent() {
        serde_json::to_string(value).map_err(|e| e.to_string())
    } else {
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())
    }
}

/// Returns the first 12 characters of a digest for compact `Human` display.
pub fn short_sha(sha: &str) -> &str {
    match sha.char_indices().nth(12) {
        Some((idx, _)) => &sha[..idx],
        None => sha,
    }
}

/// Formats a short elapsed duration (e.g. `42ms`, `1.3s`).
pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

fn csi_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&0x1b) || bytes.get(start + 1) != Some(&b'[') {
        return None;
    }
    let mut i = start + 2;
    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
        i += 1;
    }
    if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
        Some(i + 1)
    } else {
        None
    }
}

fn osc8_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start..start + 4) != Some(b"\x1b]8;") {
        return None;
    }
    let mut i = start + 4;
    while i < bytes.len() {
        if bytes[i] == 0x07 {
            return Some(i + 1);
        }
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
            return Some(i + 2);
        }
        if bytes[i] < 0x20 || bytes[i] == 0x7f {
            return None;
        }
        i += 1;
    }
    None
}

fn ansi_seq_end(bytes: &[u8], start: usize) -> Option<usize> {
    csi_end(bytes, start).or_else(|| osc8_end(bytes, start))
}

/// Strips ANSI CSI (`\x1b[...<final>`) and OSC 8 hyperlink escape sequences from `input`.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = ansi_seq_end(bytes, i) {
            i = end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Counts visible Unicode scalar values after ignoring ANSI CSI and OSC 8 escape sequences.
pub fn visible_width(input: &str) -> usize {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() {
        if let Some(end) = ansi_seq_end(bytes, i) {
            i = end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        count += 1;
        i += ch.len_utf8();
    }
    count
}

/// Truncates `input` (preserving ANSI CSI and OSC 8 sequences and closing any
/// open sequence if truncated) so its [`visible_width`] is at most `max_chars`.
pub fn truncate_visible(input: &str, max_chars: usize) -> String {
    if visible_width(input) <= max_chars {
        return input.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let ellipsis = if max_chars >= 4 { "..." } else { "" };
    let keep = max_chars.saturating_sub(ellipsis.len());
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut seen = 0;
    let mut saw_ansi = false;
    let mut open_osc8 = false;
    while i < bytes.len() && seen < keep {
        if let Some(end) = csi_end(bytes, i) {
            out.push_str(&input[i..end]);
            i = end;
            saw_ansi = true;
            continue;
        }
        if let Some(end) = osc8_end(bytes, i) {
            let seq = &input[i..end];
            out.push_str(seq);
            open_osc8 = !matches!(seq, "\x1b]8;;\x1b\\" | "\x1b]8;;\x07");
            i = end;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
        seen += 1;
    }
    out.push_str(ellipsis);
    if open_osc8 {
        out.push_str(OSC8_CLOSE);
    }
    if saw_ansi {
        out.push_str(ANSI_RESET);
    }
    out
}

/// Middle-truncates plain text (e.g. long file paths) to at most `max_chars`
/// using an ASCII `...` marker so both prefix and basename stay visible.
pub fn middle_truncate(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let budget = max_chars - 3;
    let head_len = budget / 2;
    let tail_len = budget - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(total - tail_len).collect();
    format!("{head}...{tail}")
}

/// Machine-readable, ANSI-free error envelope emitted on `stderr` in [`OutputMode::Agent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentError {
    pub ok: bool,
    pub schema: &'static str,
    pub code: String,
    pub category: &'static str,
    pub message: String,
    pub exit_code: u8,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

fn is_error_code_token(tok: &str) -> bool {
    tok.len() >= 3
        && tok.starts_with("E_")
        && tok.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn extract_leading_code(msg: &str) -> Option<(&str, &str)> {
    let trimmed = msg.trim_start();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((code, after)) = rest.split_once(']') {
            if is_error_code_token(code) {
                return Some((code, after.trim_start_matches([':', ' '])));
            }
        }
    }
    if let Some((code, after)) = trimmed.split_once(':') {
        if is_error_code_token(code) {
            return Some((code, after.trim_start()));
        }
    }
    None
}

fn classify_error(explicit_code: Option<&str>, msg: &str) -> (String, &'static str, bool, Option<&'static str>) {
    if let Some(code) = explicit_code {
        let (cat, retryable, hint) = if code == "E_MISSING_PROVIDER" {
            (
                "capability",
                false,
                Some("Rebuild with the listed Cargo feature(s), or run `imp inspect`."),
            )
        } else if code.starts_with("E_PKG_") {
            (
                "package",
                false,
                Some("Run `imp pkg check` or `imp pkg --help` to check package requirements."),
            )
        } else if code.starts_with("E_PAIR_") || code == "E_OWNER_ALREADY_PAIRED" {
            (
                "auth",
                false,
                Some("Run `imp pair --help` or `imp up --setup` to check pairing state."),
            )
        } else if code == "E_SOURCE_BUILD_DISABLED" {
            (
                "config",
                false,
                Some("Pass a prebuilt `--bin` or `--staging-dir`, or enable source builds in `[upgrade]`."),
            )
        } else {
            ("runtime", false, Some("Run `imp <command> --help` or `imp status --check` for diagnostics."))
        };
        return (code.to_string(), cat, retryable, hint);
    }

    let lc = msg.to_ascii_lowercase();
    if lc.contains("no [upgrade]") {
        (
            "E_CONFIG".into(),
            "config",
            false,
            Some("Add an `[upgrade]` section to config.toml, or run `imp upgrade status`."),
        )
    } else if lc.contains("secret store") || lc.contains("doctor found") {
        (
            "E_DOCTOR".into(),
            "health",
            false,
            Some("Run `imp status --check` or `imp pkg setup <pkg>` to resolve readiness issues."),
        )
    } else if lc.contains("mutually exclusive")
        || lc.contains("cannot be combined")
        || lc.starts_with("invalid ")
    {
        (
            "INVALID_INPUT".into(),
            "input",
            false,
            Some("Run `imp --help` or `imp <command> --help` for valid flag combinations."),
        )
    } else if lc.contains("timed out") || lc.contains("timeout") {
        (
            "TIMEOUT".into(),
            "timeout",
            true,
            Some("Retry the command or increase `--timeout`."),
        )
    } else if lc.contains("no such file")
        || lc.contains("failed to read")
        || lc.contains("failed reading")
        || lc.contains("not found")
    {
        (
            "NOT_FOUND".into(),
            "io",
            false,
            Some("Verify the path or name exists (run `imp status` to inspect active paths)."),
        )
    } else {
        (
            "E_COMMAND_FAILED".into(),
            "runtime",
            false,
            Some("Run `imp <command> --help` for usage or `imp status --check` to check health."),
        )
    }
}

impl AgentError {
    /// Builds a structured [`AgentError`] from a raw CLI error string and exit code.
    pub fn from_message(raw: &str, exit_code: u8) -> Self {
        let clean = strip_ansi(raw).replace('\r', "");
        let (explicit, body) = match extract_leading_code(&clean) {
            Some((code, rest)) if !rest.is_empty() => (Some(code), rest),
            Some((code, _)) => (Some(code), clean.trim()),
            None => (None, clean.trim()),
        };
        let (code, category, retryable, hint) = classify_error(explicit, body);
        Self {
            ok: false,
            schema: AGENT_ERROR_SCHEMA,
            code,
            category,
            message: body.to_string(),
            exit_code: exit_code.max(1),
            retryable,
            hint: hint.map(str::to_string),
        }
    }

    /// Builds a structured [`AgentError`] from a non-help/non-version [`clap::Error`].
    pub fn from_clap(err: &clap::Error) -> Self {
        let plain = strip_ansi(&err.render().to_string()).replace('\r', "");
        let exit_code = u8::try_from(err.exit_code().clamp(1, 255)).unwrap_or(2);
        let usage_line = plain.lines().find_map(|l| l.trim().strip_prefix("Usage:").map(str::trim));
        let usage_cmd = usage_line.and_then(extract_usage_command);

        if err.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
            let cmd = usage_cmd.unwrap_or_else(|| "imp".into());
            let wants_subcmd = usage_line.is_some_and(|u| u.contains("<COMMAND>"));
            let message = if wants_subcmd {
                format!("missing required subcommand for `{cmd}`")
            } else {
                format!("missing required argument or subcommand for `{cmd}`")
            };
            let hint = if wants_subcmd && cmd != "imp" {
                format!("Run `{cmd} --help` for available subcommands and options.")
            } else {
                format!("Run `{cmd} --help` for available commands and options.")
            };
            return Self {
                ok: false,
                schema: AGENT_ERROR_SCHEMA,
                code: "INVALID_INPUT".into(),
                category: "input",
                message,
                exit_code,
                retryable: false,
                hint: Some(hint),
            };
        }

        let mut message: Option<String> = None;
        let mut in_message = false;
        let mut tip = None;
        for line in plain.lines() {
            let trimmed = line.trim();
            if message.is_none() {
                if let Some(rest) = trimmed.strip_prefix("error:") {
                    message = Some(rest.trim().to_string());
                    in_message = true;
                } else if !trimmed.is_empty() {
                    message = Some(trimmed.to_string());
                    in_message = true;
                }
                continue;
            }
            if in_message {
                let indented = line.starts_with(' ') || line.starts_with('\t');
                if indented && !trimmed.is_empty() && !trimmed.starts_with("tip:") {
                    if let Some(ref mut msg) = message {
                        if !msg.is_empty() {
                            msg.push(' ');
                        }
                        msg.push_str(trimmed);
                    }
                    continue;
                }
                in_message = false;
            }
            if tip.is_none() {
                if let Some(rest) = trimmed.strip_prefix("tip:") {
                    tip = Some(rest.trim().to_string());
                }
            }
        }
        let default_hint = || {
            let cmd = usage_cmd.as_deref().unwrap_or("imp");
            format!("Run `{cmd} --help` for available commands and options.")
        };
        Self {
            ok: false,
            schema: AGENT_ERROR_SCHEMA,
            code: "INVALID_INPUT".into(),
            category: "input",
            message: message.unwrap_or_else(|| "invalid CLI arguments".into()),
            exit_code,
            retryable: false,
            hint: Some(tip.unwrap_or_else(default_hint)),
        }
    }

    /// Serializes this error as compact single-line JSON without panicking.
    pub fn to_json_compact(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                "{{\"ok\":false,\"schema\":\"{AGENT_ERROR_SCHEMA}\",\"code\":\"E_COMMAND_FAILED\",\"category\":\"runtime\",\"message\":\"error serialization failed\",\"exit_code\":{},\"retryable\":false}}",
                self.exit_code
            )
        })
    }
}

fn extract_usage_command(usage: &str) -> Option<String> {
    let tokens: Vec<&str> = usage
        .split_whitespace()
        .take_while(|tok| !tok.starts_with('[') && !tok.starts_with('<') && !tok.starts_with('-'))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

/// Emits a formatted error to `stderr` according to `Theme::stderr()`.
pub fn emit_error(raw: &str, exit_code: u8) {
    let theme = Theme::stderr();
    let err = AgentError::from_message(raw, exit_code);
    eprintln!("{}", theme.format_error(&err, raw));
}

/// Emits a formatted [`clap::Error`] (for invalid arguments) to `stderr`.
pub fn emit_clap_error(err: &clap::Error) {
    let theme = Theme::stderr();
    match theme.mode {
        OutputMode::Agent => {
            eprintln!("{}", AgentError::from_clap(err).to_json_compact());
        }
        OutputMode::Human => {
            eprint!("{}", err.render().ansi());
        }
        OutputMode::Plain => {
            eprint!("{}", err.render());
        }
    }
}

/// Subcommand group headings replacing root `Commands:` in `imp --help` right before each anchor.
const ROOT_HELP_GROUPS: &[(&str, &str)] = &[
    ("up", "Lifecycle"),
    ("state", "Services"),
    ("pair", "Configure"),
    ("map", "Verify"),
];

/// Decorates rendered `clap` help text with the brand glyph on the header line,
/// grouped section headings on root `imp --help`, and a styled footer hint.
///
/// Strictly emits zero ANSI escape sequences in `Plain` and `Agent` modes, and
/// keeps every subcommand line starting with `"  <name>"` for script/test parity.
pub fn decorate_help(rendered: &str, theme: Theme, is_root: bool) -> String {
    let g = theme.glyphs;
    let mut out = String::with_capacity(rendered.len() + 128);
    let mut in_commands = false;
    let mut emitted_command_heading = false;
    let mut heading_wrap: (String, String) = (String::new(), String::new());
    let mut first_non_empty = true;

    for line in rendered.lines() {
        let plain = strip_ansi(line);
        if first_non_empty && !plain.trim().is_empty() {
            first_non_empty = false;
            if is_root {
                if let Some((head, about)) = plain.split_once(" - ") {
                    let (name, ver) = head.split_once(' ').unwrap_or((head, ""));
                    let sep = if g.dot == "." { "-" } else { g.dot };
                    if theme.is_human() {
                        let ver_part = if ver.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", theme.dim(ver))
                        };
                        let _ = writeln!(
                            out,
                            "{} {}{ver_part} {} {}",
                            theme.accent(g.brand),
                            theme.bold(name),
                            theme.dim(sep),
                            theme.dim(about.trim_end_matches('.'))
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "{} {head} {sep} {}",
                            g.brand,
                            about.trim_end_matches('.')
                        );
                    }
                    continue;
                }
            }
        }

        let emitted = if theme.is_human() { line } else { plain.as_str() };
        if is_root {
            if plain == "Commands:" {
                in_commands = true;
                emitted_command_heading = false;
                heading_wrap = if theme.is_human() {
                    line.split_once("Commands:")
                        .map(|(pre, post)| (pre.to_string(), post.to_string()))
                        .unwrap_or_default()
                } else {
                    (String::new(), String::new())
                };
                continue;
            }
            if in_commands {
                if plain.is_empty() || (!plain.starts_with(' ') && plain.ends_with(':')) {
                    in_commands = false;
                } else if let Some(cmd_name) = plain
                    .strip_prefix("  ")
                    .filter(|s| !s.starts_with(' '))
                    .and_then(|s| s.split_whitespace().next())
                {
                    if let Some((_, label)) =
                        ROOT_HELP_GROUPS.iter().find(|(anchor, _)| *anchor == cmd_name)
                    {
                        if emitted_command_heading {
                            let _ = writeln!(out);
                        }
                        let _ = writeln!(out, "{}{label}:{}", heading_wrap.0, heading_wrap.1);
                        emitted_command_heading = true;
                    } else if !emitted_command_heading {
                        let _ = writeln!(out, "{}Commands:{}", heading_wrap.0, heading_wrap.1);
                        emitted_command_heading = true;
                    }
                }
            }
        }

        if let Some(rest) = plain.strip_prefix("Runtime: ") {
            if theme.is_human() {
                let _ = writeln!(out, "{} {}", theme.dim("Runtime:"), theme.dim(rest));
            } else {
                let _ = writeln!(out, "{plain}");
            }
            continue;
        }
        if plain.starts_with("         --") {
            let _ = writeln!(out, "{}", theme.dim(&plain));
            continue;
        }
        if plain.starts_with("Run `imp ") {
            let _ = writeln!(out, "{} {}", theme.step(g.step), theme.dim(&plain));
            continue;
        }

        let _ = writeln!(out, "{emitted}");
    }
    out
}

struct SpinnerState {
    message: String,
    stopped: bool,
}

struct SpinnerInner {
    state: Arc<(Mutex<SpinnerState>, Condvar)>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    handle: Option<JoinHandle<()>>,
    theme: Theme,
    started: Instant,
}

/// Animated, TTY-only RAII progress spinner writing strictly to `stderr`.
///
/// In [`OutputMode::Plain`], [`OutputMode::Agent`], `TERM=dumb`, or whenever
/// `stderr` is not a real TTY, `Spinner` is a silent no-op (zero threads, zero
/// bytes, zero `\r`, zero `\x1b[`). Dropping an active `Spinner` immediately
/// stops its thread and erases the current line (`\r\x1b[2K`).
pub struct Spinner {
    inner: Option<SpinnerInner>,
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_spinner_frame(
    writer: &Mutex<Box<dyn Write + Send>>,
    theme: Theme,
    frame: &str,
    message: &str,
    elapsed: Duration,
) {
    let suffix = if elapsed >= SPINNER_ELAPSED_AFTER {
        format!(" {}", format_duration(elapsed))
    } else {
        String::new()
    };
    // Reserve space for `<frame> ` (2) + suffix + 1 margin so the line never wraps.
    let max_msg = theme.columns.saturating_sub(3 + suffix.len()).max(8);
    let clean_msg = message.lines().next().unwrap_or("");
    let fitted = truncate_visible(clean_msg, max_msg);
    let mut w = lock_unpoisoned(writer);
    let _ = write!(
        w,
        "{ANSI_CLEAR_LINE}{} {fitted}{}",
        theme.accent(frame),
        theme.dim(&suffix)
    );
    let _ = w.flush();
}

impl Spinner {
    /// Starts an animated spinner on `stderr` if `stderr` is an interactive
    /// `Human` TTY; otherwise returns a silent no-op spinner.
    pub fn start(message: impl Into<String>) -> Self {
        let theme = Theme::stderr();
        if !theme.is_human() || !theme.is_tty || env_is_dumb_term() {
            return Self { inner: None };
        }
        Self::spawn_with_writer(message.into(), theme, Box::new(io::stderr()), SPINNER_INTERVAL)
    }

    /// Starts a spinner only when `enabled` is `true` (e.g. `!as_json`).
    pub fn start_if(enabled: bool, message: impl Into<String>) -> Self {
        if enabled {
            Self::start(message)
        } else {
            Self { inner: None }
        }
    }

    fn spawn_with_writer(
        message: String,
        theme: Theme,
        writer: Box<dyn Write + Send>,
        interval: Duration,
    ) -> Self {
        if !theme.is_human() || !theme.is_tty {
            return Self { inner: None };
        }
        let started = Instant::now();
        let state = Arc::new((Mutex::new(SpinnerState { message, stopped: false }), Condvar::new()));
        let writer = Arc::new(Mutex::new(writer));

        // Paint the first frame immediately so short operations still feel responsive.
        {
            let st = lock_unpoisoned(&state.0);
            let frame = theme.glyphs.spinner[0];
            write_spinner_frame(&writer, theme, frame, &st.message, Duration::ZERO);
        }

        let state_bg = Arc::clone(&state);
        let writer_bg = Arc::clone(&writer);
        let handle = thread::Builder::new()
            .name("imp-spinner".into())
            .spawn(move || {
                let frames = theme.glyphs.spinner;
                let mut idx = 1usize;
                loop {
                    let msg = {
                        let (lock, cvar) = &*state_bg;
                        let guard = lock_unpoisoned(lock);
                        if guard.stopped {
                            break;
                        }
                        let (guard, _) = cvar
                            .wait_timeout(guard, interval)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if guard.stopped {
                            break;
                        }
                        guard.message.clone()
                    };
                    let frame = frames[idx % frames.len()];
                    idx = idx.wrapping_add(1);
                    write_spinner_frame(&writer_bg, theme, frame, &msg, started.elapsed());
                }
            })
            .ok();

        Self { inner: Some(SpinnerInner { state, writer, handle, theme, started }) }
    }

    /// Returns `true` when this spinner is actively animating on a TTY.
    pub const fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    /// Updates the message shown next to the active spinner frame.
    pub fn set_message(&self, message: impl Into<String>) {
        if let Some(ref inner) = self.inner {
            let mut st = lock_unpoisoned(&inner.state.0);
            st.message = message.into();
        }
    }

    fn stop_and_clear(&mut self) -> Option<SpinnerInner> {
        let mut inner = self.inner.take()?;
        {
            let (lock, cvar) = &*inner.state;
            let mut st = lock_unpoisoned(lock);
            st.stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = inner.handle.take() {
            let _ = handle.join();
        }
        {
            let mut w = lock_unpoisoned(&inner.writer);
            let _ = w.write_all(ANSI_CLEAR_LINE.as_bytes());
            let _ = w.flush();
        }
        Some(inner)
    }

    /// Stops the spinner and erases its line without printing a replacement.
    pub fn finish_clear(mut self) {
        let _ = self.stop_and_clear();
    }

    /// Stops the spinner, erases its line, and prints a timed `✓` line when active.
    pub fn finish_ok(mut self, message: &str) {
        if let Some(inner) = self.stop_and_clear() {
            let elapsed = format_duration(inner.started.elapsed());
            let mut w = lock_unpoisoned(&inner.writer);
            let _ = writeln!(
                w,
                "{} {message} {}",
                inner.theme.ok(inner.theme.glyphs.ok),
                inner.theme.dim(&elapsed)
            );
            let _ = w.flush();
        }
    }

    /// Stops the spinner, erases its line, and prints a `✗` line when active.
    pub fn finish_err(mut self, message: &str) {
        if let Some(inner) = self.stop_and_clear() {
            let mut w = lock_unpoisoned(&inner.writer);
            let _ = writeln!(w, "{} {message}", inner.theme.err(inner.theme.glyphs.err));
            let _ = w.flush();
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        let _ = self.stop_and_clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl SharedBuf {
        fn text(&self) -> String {
            String::from_utf8_lossy(&lock_unpoisoned(&self.0)).into_owned()
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            lock_unpoisoned(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_mode_precedence() {
        // Default non-TTY -> Plain, TTY -> Human.
        assert_eq!(resolve_output_mode(ModeEnv::default()), OutputMode::Plain);
        assert_eq!(
            resolve_output_mode(ModeEnv { is_tty: true, ..Default::default() }),
            OutputMode::Human
        );
        // TERM=dumb -> Plain on TTY, unless forced.
        assert_eq!(
            resolve_output_mode(ModeEnv { is_tty: true, term: Some("dumb"), ..Default::default() }),
            OutputMode::Plain
        );
        // FORCE_COLOR / CLICOLOR_FORCE enable Human on pipes; "0"/"false" do not.
        assert_eq!(
            resolve_output_mode(ModeEnv { clicolor_force: Some("1"), ..Default::default() }),
            OutputMode::Human
        );
        assert_eq!(
            resolve_output_mode(ModeEnv { force_color: Some("1"), ..Default::default() }),
            OutputMode::Human
        );
        assert_eq!(
            resolve_output_mode(ModeEnv { clicolor_force: Some("0"), ..Default::default() }),
            OutputMode::Plain
        );
        assert_eq!(
            resolve_output_mode(ModeEnv { force_color: Some("false"), ..Default::default() }),
            OutputMode::Plain
        );
        // NO_COLOR (non-empty) beats FORCE_COLOR, CLICOLOR_FORCE, and TTY.
        assert_eq!(
            resolve_output_mode(ModeEnv {
                is_tty: true,
                no_color: Some("1"),
                force_color: Some("1"),
                clicolor_force: Some("1"),
                ..Default::default()
            }),
            OutputMode::Plain
        );
        assert_eq!(
            resolve_output_mode(ModeEnv { is_tty: true, no_color: Some(""), ..Default::default() }),
            OutputMode::Human
        );
        // --agent and IMP_AGENT=1/true/yes beat everything.
        assert_eq!(
            resolve_output_mode(ModeEnv {
                agent_flag: true,
                is_tty: true,
                force_color: Some("1"),
                no_color: Some("1"),
                ..Default::default()
            }),
            OutputMode::Agent
        );
        for val in ["1", "true", "YES", " 1 "] {
            assert_eq!(
                resolve_output_mode(ModeEnv {
                    imp_agent: Some(val),
                    is_tty: true,
                    ..Default::default()
                }),
                OutputMode::Agent
            );
        }
        assert_eq!(
            resolve_output_mode(ModeEnv { imp_agent: Some("0"), is_tty: true, ..Default::default() }),
            OutputMode::Human
        );
    }

    #[test]
    fn card_widths_align_in_unicode_and_ascii_at_80_and_narrow_cols() {
        for (unicode, cols) in [(true, 80), (false, 80), (true, 40), (false, 24)] {
            let t = Theme::new(OutputMode::Human, unicode, cols, true);
            let long_path = "/very/long/nested/directory/path/that/exceeds/eighty/columns/easily/config.toml";
            let rows = [
                ("Config", format!("{} {}", t.accent(long_path), t.ok("exists"))),
                ("Packages", t.bold("0 installed")),
            ];
            let card = t.card("imp status", Some(&t.warn("[dry-run]")), &rows);
            let widths: Vec<usize> = card.lines().map(visible_width).collect();
            assert_eq!(widths.len(), 4);
            assert!(widths.iter().all(|&w| w == widths[0]), "jagged card ({unicode}, {cols}): {widths:?}\n{card}");
            assert!(widths[0] <= cols, "card overflowed {cols}: {}", widths[0]);
            if !unicode {
                assert!(strip_ansi(&card).is_ascii(), "expected ASCII card:\n{card}");
            }
        }
    }

    #[test]
    fn plain_and_agent_emit_zero_ansi_and_truncate_is_utf8_safe() {
        for mode in [OutputMode::Plain, OutputMode::Agent] {
            let t = Theme::new(mode, false, 80, false);
            assert_eq!(t.accent("hi"), "hi");
            assert_eq!(t.ok("ok"), "ok");
            assert_eq!(t.warn("w"), "w");
            assert_eq!(t.err("e"), "e");
            assert_eq!(t.dim("d"), "d");
            assert_eq!(t.bold("b"), "b");
            assert_eq!(t.code("c"), "c");
            assert_eq!(t.step("s"), "s");
        }
        assert_eq!(middle_truncate("abcdef", 10), "abcdef");
        assert_eq!(middle_truncate("abcdefghij", 7), "ab...ij");
        assert_eq!(middle_truncate("éééééééé", 5), "é...é");
        assert_eq!(middle_truncate("abcdef", 2), "ab");
        assert_eq!(short_sha("0123456789abcdef0123"), "0123456789ab");
        assert_eq!(short_sha("abc"), "abc");
    }

    #[test]
    fn spinner_is_silent_in_plain_agent_and_non_tty_forced_color() {
        for theme in [
            Theme::new(OutputMode::Plain, true, 80, true),
            Theme::new(OutputMode::Agent, true, 80, true),
            Theme::new(OutputMode::Human, true, 80, false),
        ] {
            let buf = SharedBuf::default();
            let sp = Spinner::spawn_with_writer(
                "working".into(),
                theme,
                Box::new(buf.clone()),
                Duration::from_millis(5),
            );
            assert!(!sp.is_active());
            sp.set_message("still working");
            sp.finish_ok("done");
            assert!(buf.text().is_empty(), "expected silent spinner, got {:?}", buf.text());
        }
    }

    #[test]
    fn spinner_animates_and_erases_on_finish_drop_and_panic() {
        // Unicode finish_ok
        let buf = SharedBuf::default();
        let theme = Theme::new(OutputMode::Human, true, 80, true);
        let sp = Spinner::spawn_with_writer(
            "checking".into(),
            theme,
            Box::new(buf.clone()),
            Duration::from_millis(10),
        );
        assert!(sp.is_active());
        thread::sleep(Duration::from_millis(30));
        sp.set_message("almost done");
        sp.finish_ok("ready");
        let text = buf.text();
        assert!(text.contains('⠋'), "missing initial spinner frame: {text:?}");
        assert!(text.contains("\r\x1b[2K\x1b[32m✓\x1b[0m ready"), "missing cleared ok line: {text:?}");

        // ASCII panic unwind erases line via Drop without double-panic.
        let panic_buf = SharedBuf::default();
        let ascii_theme = Theme::new(OutputMode::Human, false, 40, true);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _sp = Spinner::spawn_with_writer(
                "a very long message that must stay on a single terminal line".into(),
                ascii_theme,
                Box::new(panic_buf.clone()),
                Duration::from_millis(10),
            );
            panic!("boom");
        }));
        assert!(res.is_err());
        let ptext = panic_buf.text();
        assert!(ptext.ends_with(ANSI_CLEAR_LINE), "spinner did not erase on panic: {ptext:?}");
        assert!(strip_ansi(&ptext).is_ascii(), "expected ASCII spinner: {ptext:?}");
        assert!(!ptext.contains('\n'), "spinner must not emit newlines before finish: {ptext:?}");

        // finish_err also clears and prints error glyph.
        let err_buf = SharedBuf::default();
        let sp = Spinner::spawn_with_writer(
            "probing".into(),
            theme,
            Box::new(err_buf.clone()),
            Duration::from_millis(50),
        );
        sp.finish_err("failed");
        assert!(err_buf.text().contains("\r\x1b[2K\x1b[1;31m✗\x1b[0m failed\n"));
    }

    #[test]
    fn agent_error_formats_across_modes() {
        let raw = "[E_PKG_MANIFEST_INVALID] bad manifest\nfile: package.toml\nmissing `name`";
        let err = AgentError::from_message(raw, 1);
        assert_eq!(err.code, "E_PKG_MANIFEST_INVALID");
        assert_eq!(err.category, "package");
        assert_eq!(err.exit_code, 1);
        assert!(!err.retryable);
        assert!(err.hint.is_some());

        let agent_out = Theme::new(OutputMode::Agent, true, 80, true).format_error(&err, raw);
        assert!(!agent_out.contains("\x1b[") && !agent_out.contains('\r'));
        let parsed: serde_json::Value = serde_json::from_str(&agent_out).expect("valid JSON");
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["schema"], AGENT_ERROR_SCHEMA);
        assert_eq!(parsed["code"], "E_PKG_MANIFEST_INVALID");
        assert_eq!(parsed["exit_code"], 1);

        let plain_out = Theme::new(OutputMode::Plain, true, 80, false).format_error(&err, raw);
        assert!(!plain_out.contains("\x1b["));
        assert!(plain_out.starts_with("Error: [E_PKG_MANIFEST_INVALID]"));

        let human_out = Theme::new(OutputMode::Human, true, 80, true).format_error(&err, raw);
        assert!(human_out.contains("\x1b[1;31m✗\x1b[0m"));
        assert!(human_out.contains('│'));
        assert!(human_out.contains("╰─▶"));
        assert!(human_out.contains("hint:"));

        let ascii_out = Theme::new(OutputMode::Human, false, 80, true).format_error(&err, raw);
        assert!(strip_ansi(&ascii_out).is_ascii());
        assert!(ascii_out.contains("`->"));
    }

    #[test]
    fn agent_error_from_clap_keeps_missing_args_and_handles_missing_subcommand() {
        let cmd = || {
            clap::Command::new("imp")
                .subcommand(
                    clap::Command::new("pkg")
                        .about("Manage packages, slots, manifests, and plugin tooling")
                        .subcommand_required(true)
                        .arg_required_else_help(true)
                        .subcommand(
                            clap::Command::new("install")
                                .arg(clap::Arg::new("source").value_name("SOURCE").required(true)),
                        )
                        .subcommand(clap::Command::new("list")),
                )
        };

        let missing_arg = cmd().try_get_matches_from(["imp", "pkg", "install"]).unwrap_err();
        let arg_err = AgentError::from_clap(&missing_arg);
        assert_eq!(arg_err.code, "INVALID_INPUT");
        assert_eq!(arg_err.exit_code, 2);
        assert!(
            arg_err.message.contains("required arguments were not provided:")
                && arg_err.message.contains("<SOURCE>"),
            "got: {:?}",
            arg_err.message
        );
        assert_eq!(
            arg_err.hint.as_deref(),
            Some("Run `imp pkg install --help` for available commands and options.")
        );

        let missing_sub = cmd().try_get_matches_from(["imp", "pkg"]).unwrap_err();
        let sub_err = AgentError::from_clap(&missing_sub);
        assert_eq!(sub_err.code, "INVALID_INPUT");
        assert_eq!(sub_err.exit_code, 2);
        assert_eq!(sub_err.message, "missing required subcommand for `imp pkg`");
        assert_eq!(
            sub_err.hint.as_deref(),
            Some("Run `imp pkg --help` for available subcommands and options.")
        );
    }

    #[test]
    fn decorate_help_strips_ansi_in_plain_and_ignores_wrapped_lines_and_unterminated_csi() {
        let raw = "imp 0.0.1 - CLI\n\x1b[1;36mCommands:\x1b[0m\n  \x1b[36mup\x1b[0m  Start\n      state wrapped continuation\n      pair wrapped continuation\n";
        for mode in [OutputMode::Plain, OutputMode::Agent] {
            let out = decorate_help(raw, Theme::new(mode, true, 80, false), true);
            assert!(!out.contains("\x1b["), "mode={mode:?} leaked ANSI: {out:?}");
            assert_eq!(out.matches("Lifecycle:").count(), 1, "got:\n{out}");
            assert!(!out.contains("Services:"), "wrapped line triggered heading:\n{out}");
            assert!(!out.contains("Configure:"), "wrapped line triggered heading:\n{out}");
        }

        // Unterminated CSI or non-parameter bytes must not swallow trailing text to EOF.
        assert_eq!(strip_ansi("a\x1b[123"), "a\x1b[123");
        assert_eq!(strip_ansi("a\x1b[1\nhello"), "a\x1b[1\nhello");
        assert_eq!(strip_ansi("a\x1b[1;36mok\x1b[0mb"), "aokb");
    }
}
