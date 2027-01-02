//! Unified OSS `imp upgrade` CLI (bare `imp upgrade`, `--check`, `--rollback`, `--status`,
//! `--version <TAG>`, `--force`, `--dry-run`, `--data-dir`) plus hidden legacy compatibility
//! subcommands (`check`, `sync`, `stage`, `apply`, `rollback`, `status`).

use crate::cli::style::{
    env_is_dumb_term, truncate_visible, visible_width, Theme, UNICODE_GLYPHS,
};
use crate::cli::OutputFormat;
use crate::supervise::{
    apply_fast_cargo_tuning, build_upgrade_status_snapshot, cleanup_staging_slot_dir,
    duration_to_ms, ensure_initial_slot_seeded_from, env_release_base_url,
    fetch_latest_release_tag_from_base_url, has_command_updater,
    is_external_binary_drifted_from_current_slot, is_release_channel_without_custom_updater,
    is_slot_quarantined, load_layout_upgrade_config, normalize_release_tag, now_epoch_ms,
    probe_release_base_url_for_version, read_slot_manifest, read_slot_symlink,
    resolve_candidate_source_for_config, resolve_cli_sync_target, resolve_fast_cargo_build_async,
    resolve_release_base_url, rollback_to_lkg, run_standalone_self_update,
    scrub_update_log_line_ansi, send_supervise_request, stage_candidate_into_slot_timed,
    stage_release_channel_archive, strip_ansi_sequences, sync_active_slot_from_binary,
    sync_cli_binary_to_current_slot, sync_slot_id_for_rev, updater_reload_target,
    verify_staged_slot_canary, CanaryCheckOpts, CandidateSource, CandidateSourceInput,
    CliBinSyncReport, CliBinSyncStatus, FastCargoBuild, ReleaseChannelDownloadSpec,
    SelfUpdateLeaseGuard, SelfUpdateOpts, SelfUpdateOutcome, StepEmitter, StepStatus, StepTiming,
    SuperviseLayout, SuperviseRequest, UpdateStageEvent, UpdateStageKind, UpdateStepSignal,
    DEFAULT_BUILD_TIMEOUT, DEFAULT_CANARY_TIMEOUT, DEFAULT_LEASE_RENEW_INTERVAL,
    DEFAULT_SELF_UPDATE_LEASE_TTL_MS, ENV_IMP_INSTALL_DIR, INITIAL_SLOT_ID, RELEASE_CHECK_TIMEOUT,
};
use clap::{Args, Subcommand};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::redact_secrets;
use impromptu_services::auto_update::{
    build_detector, build_oss_pipeline, current_release_archive_triple, load_upgrade_config,
    rollback_binaries, SyncRunReport, UpdaterConfig, UpgradeConfig, DEFAULT_SIGNING_PUBKEY_PATH,
    E_SOURCE_BUILD_DISABLED,
};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const STEP_TIMER_INTERVAL: Duration = Duration::from_millis(100);
const ANSI_CLEAR_LINE: &str = "\r\x1b[2K";
const SUMMARY_CARD_MAX_WIDTH: usize = 96;
const SUMMARY_CARD_KEY_WIDTH: usize = 7;

/// CLI arguments for unified `imp upgrade` (`EngineCommand::Upgrade`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeArgs {
    /// Hidden legacy subcommands kept for CL 1 compatibility.
    #[command(subcommand)]
    pub command: Option<UpgradeCommand>,
    /// Check whether an update is available without downloading or applying it.
    #[arg(long, conflicts_with_all = ["rollback", "status"])]
    pub check: bool,
    /// Restore `slots/current -> slots/lkg`, sync the CLI binary, and reload a live triad.
    #[arg(long, conflicts_with_all = ["check", "status"])]
    pub rollback: bool,
    /// Show active/LKG slots, quarantine markers, WAL, and update lease state.
    #[arg(long, conflicts_with_all = ["check", "rollback"])]
    pub status: bool,
    /// Install a specific release tag (e.g. `v0.1.2`) or record target revision.
    #[arg(long, value_name = "TAG", conflicts_with_all = ["check", "rollback", "status"])]
    pub version: Option<String>,
    /// Apply even when already on the target version, agents are busy, or a slot is quarantined.
    #[arg(long)]
    pub force: bool,
    /// Preview planned upgrade or rollback actions without modifying files or processes.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Pre-built candidate `imp` binary to stage, canary-verify, and apply (CI/internal).
    #[arg(long, hide = true, conflicts_with = "repo")]
    pub bin: Option<PathBuf>,
    /// Optional pre-built UI asset directory to copy into the candidate slot (CI/internal).
    #[arg(long = "ui-dir", hide = true, requires = "bin")]
    pub ui_dir: Option<PathBuf>,
    /// Source repository directory for isolated `cargo build --release --bin imp` (CI/internal).
    #[arg(long, hide = true, conflicts_with = "bin")]
    pub repo: Option<PathBuf>,
    /// Expected candidate version string checked against `--version` / `--build-info` (CI/internal).
    #[arg(long = "expected-version", hide = true)]
    pub expected_version: Option<String>,
    /// Override post-swap health soak duration in seconds (CI/internal; default 60s).
    #[arg(long = "soak-secs", hide = true)]
    pub soak_secs: Option<u64>,
    /// Target slot ID for apply, or failed slot ID to quarantine on `--rollback` (CI/internal).
    #[arg(long, hide = true)]
    pub slot: Option<String>,
    /// Human-readable reason recorded in `.failed` quarantine metadata on `--rollback` (CI/internal).
    #[arg(long, hide = true)]
    pub reason: Option<String>,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum UpgradeCommand {
    /// Probe the configured `[upgrade]` detector once.
    #[command(hide = true)]
    Check,
    /// Run `Detector -> Updater -> Autoreloader` once from `[upgrade]` in config.toml.
    #[command(hide = true)]
    Sync {
        /// Print planned pipeline actions without applying updates or reloading.
        #[arg(long)]
        dry_run: bool,
        /// Apply and reload even if agents are currently working.
        #[arg(long)]
        force: bool,
    },
    /// Inspect `slots/{current,lkg,lkg.prev}`, quarantine markers, WAL, and update lease state.
    #[command(hide = true)]
    Status {
        /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
        #[arg(long = "data-dir", value_name = "PATH")]
        data_dir: Option<PathBuf>,
    },
    /// Stage and canary-verify a candidate slot in `slots/staging-<run_id>/` without touching live traffic.
    #[command(hide = true)]
    Stage {
        /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
        #[arg(long = "data-dir", value_name = "PATH")]
        data_dir: Option<PathBuf>,
        /// Target slot identifier (defaults to `slot-<timestamp>`).
        #[arg(long)]
        slot: Option<String>,
        /// Pre-built candidate `imp` binary to stage and canary-verify.
        #[arg(long, conflicts_with = "repo")]
        bin: Option<PathBuf>,
        /// Optional pre-built UI asset directory to copy into the staged slot.
        #[arg(long = "ui-dir", requires = "bin")]
        ui_dir: Option<PathBuf>,
        /// Source repository directory for isolated `cargo build --release --bin imp`.
        #[arg(long, conflicts_with = "bin")]
        repo: Option<PathBuf>,
        /// Target git revision / version label recorded in `slot-manifest.json`.
        #[arg(long = "target-rev")]
        target_rev: Option<String>,
        /// Expected candidate version string checked against `--version` / `--build-info`.
        #[arg(long = "expected-version")]
        expected_version: Option<String>,
        /// Skip running `clients/web/scripts/build_frontend.sh` in source-build mode.
        #[arg(long = "skip-frontend")]
        skip_frontend: bool,
        /// Skip the ephemeral `imp state --http` canary probe (checksum + `--version` still run).
        #[arg(long = "skip-canary-http", num_args = 0..=1, default_missing_value = "true")]
        skip_canary_http: bool,
    },
    /// Apply an isolated self-update (stage + canary + backup + atomic swap + soak, with auto-LKG rollback).
    #[command(hide = true)]
    Apply {
        /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
        #[arg(long = "data-dir", value_name = "PATH")]
        data_dir: Option<PathBuf>,
        /// Target slot identifier (defaults to `slot-<timestamp>`).
        #[arg(long)]
        slot: Option<String>,
        /// Pre-staged `slots/staging-<run_id>` directory produced by `imp upgrade stage`.
        #[arg(long = "staging-dir", conflicts_with_all = ["bin", "repo"])]
        staging_dir: Option<PathBuf>,
        /// Pre-built candidate `imp` binary to stage, canary-verify, and swap.
        #[arg(long, conflicts_with = "repo")]
        bin: Option<PathBuf>,
        /// Optional pre-built UI asset directory to copy into the candidate slot.
        #[arg(long = "ui-dir", requires = "bin")]
        ui_dir: Option<PathBuf>,
        /// Source repository directory for isolated `cargo build --release --bin imp`.
        #[arg(long, conflicts_with = "bin")]
        repo: Option<PathBuf>,
        /// Target git revision / version label.
        #[arg(long = "target-rev")]
        target_rev: Option<String>,
        /// Expected candidate version string checked against `--version` / `--build-info`.
        #[arg(long = "expected-version")]
        expected_version: Option<String>,
        /// Override post-swap health soak duration in seconds (default 60s).
        #[arg(long = "soak-secs")]
        soak_secs: Option<u64>,
        /// Allow re-attempting a previously `.failed` quarantined slot id.
        #[arg(long)]
        force: bool,
    },
    /// Roll back `*.prev` binaries in `--bin-dir` or restore `slots/current -> slots/lkg`.
    #[command(hide = true)]
    Rollback {
        /// Legacy binary directory containing `*.prev` backups.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
        /// Specific binary names to roll back (defaults to all `*.prev` backups in `--bin-dir`).
        #[arg(long = "binary")]
        binaries: Vec<String>,
        /// Override supervisor state/data directory for slot rollback.
        #[arg(long = "data-dir", value_name = "PATH")]
        data_dir: Option<PathBuf>,
        /// Optional failed slot ID to quarantine with `.failed`.
        #[arg(long)]
        slot: Option<String>,
        /// Human-readable reason recorded in `.failed` quarantine metadata.
        #[arg(long)]
        reason: Option<String>,
        /// Preview rollback without mutating files.
        #[arg(long)]
        dry_run: bool,
    },
}

fn load_effective_upgrade_config(
    cfg_path: Option<&Path>,
    layout: &SuperviseLayout,
) -> Result<UpgradeConfig, String> {
    if let Some(p) = cfg_path {
        return load_upgrade_config(Some(p));
    }
    load_layout_upgrade_config(layout)
}

fn resolve_cli_candidate_source(
    cfg: &UpgradeConfig,
    input: CandidateSourceInput,
    as_json: bool,
) -> Result<CandidateSource, String> {
    match resolve_candidate_source_for_config(cfg, input) {
        Ok(src) => Ok(src),
        Err(err) => {
            if as_json && err.starts_with(E_SOURCE_BUILD_DISABLED) {
                println!(
                    "{}",
                    json!({
                        "ok": false,
                        "code": E_SOURCE_BUILD_DISABLED,
                        "error": err,
                    })
                );
            }
            Err(err)
        }
    }
}

/// Returns `true` when upgrade subprocesses and banners should emit ANSI color.
///
/// Strictly `false` for `--json`, `--agent` / `IMP_AGENT=1`, `NO_COLOR`, `TERM=dumb`, and
/// non-TTY streams (delegating stream/env precedence to [`Theme`]).
pub const fn should_color_upgrade(as_json: bool, theme: Theme) -> bool {
    !as_json && theme.is_human()
}

/// Formats a compact human-readable elapsed duration (`420ms`, `12.3s`, `2m 05s`).
pub fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        super::style::format_duration(d)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// Formats a fixed-tenth-second duration for live step timers and upgrade summaries
/// (`0.4s`, `12.3s`, `1m 14.2s`, `1h 02m 05.4s`) using integer rounding so `59.96s`
/// rolls cleanly to `1m 00.0s` instead of `60.0s`.
pub fn format_step_duration(d: Duration) -> String {
    let total_tenths = d.as_millis().saturating_add(50) / 100;
    let total_secs = total_tenths / 10;
    let tenths = total_tenths % 10;
    if total_secs < 60 {
        format!("{total_secs}.{tenths}s")
    } else if total_secs < 3600 {
        format!("{}m {:02}.{tenths}s", total_secs / 60, total_secs % 60)
    } else {
        format!(
            "{}h {:02}m {:02}.{tenths}s",
            total_secs / 3600,
            (total_secs % 3600) / 60,
            total_secs % 60
        )
    }
}

/// Formats a byte count using decimal SI units (`B`, `KB`, `MB`, `GB`) matching `install.sh`.
pub fn format_binary_size(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let b = u128::from(bytes);
    let kb_tenths = (b + 50) / 100;
    if kb_tenths < 10_000 {
        return format!("{}.{} KB", kb_tenths / 10, kb_tenths % 10);
    }
    let mb_tenths = (b + 50_000) / 100_000;
    if mb_tenths < 10_000 {
        return format!("{}.{} MB", mb_tenths / 10, mb_tenths % 10);
    }
    let gb_tenths = (b + 50_000_000) / 100_000_000;
    format!("{}.{} GB", gb_tenths / 10, gb_tenths % 10)
}

fn scrub_plain_line(raw: &str) -> String {
    let cleaned: String = strip_ansi_sequences(raw)
        .chars()
        .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
        .collect();
    redact_secrets(&cleaned)
}

fn short_rev_label(rev: &str) -> &str {
    if rev.len() >= 12 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        super::style::short_sha(rev)
    } else {
        rev
    }
}

/// Formats a version or revision transition (`v0.0.1 → v0.0.2` in `Human`, `v0.0.1 -> v0.0.2` plain).
pub fn format_version_transition(t: Theme, from: &str, to: &str) -> String {
    if t.is_human() {
        format!(
            "{} {} {}",
            t.dim(short_rev_label(from)),
            t.dim(t.glyphs().arrow),
            t.code(short_rev_label(to))
        )
    } else {
        format!("{from} -> {to}")
    }
}

/// Formats the opening upgrade banner with optional build-profile subtitle.
pub fn format_upgrade_banner(
    t: Theme,
    source: &str,
    current: Option<&str>,
    target: &str,
    tuning: Option<&FastCargoBuild>,
) -> String {
    let transition = format_version_transition(t, current.unwrap_or("unknown"), target);
    if !t.is_human() {
        return match tuning {
            Some(cfg) => format!("imp upgrade ({source}): {transition} [{}]", cfg.summary()),
            None => format!("imp upgrade ({source}): {transition}"),
        };
    }
    let g = t.glyphs();
    let mut out = format!(
        "{} {} {} {} {}",
        t.accent(g.brand),
        t.bold("imp upgrade"),
        t.dim(&format!("({source})")),
        t.dim(g.dot),
        transition
    );
    if let Some(cfg) = tuning {
        out.push_str(&format!("\n  {} {}", t.dim("build:"), t.dim(&cfg.summary())));
    }
    out
}

fn is_semver_token(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('v') else {
        return false;
    };
    let core = rest.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [a, b, c].iter().all(|p| !p.is_empty() && p.bytes().all(|ch| ch.is_ascii_digit()))
}

fn split_rev_range(s: &str) -> Option<(&str, &str)> {
    let (a, b) = s.split_once("..")?;
    let is_hex = |x: &str| (7..=40).contains(&x.len()) && x.bytes().all(|c| c.is_ascii_hexdigit());
    (is_hex(a) && is_hex(b)).then_some((a, b))
}

fn is_duration_token(s: &str) -> bool {
    let num = if let Some(n) = s.strip_suffix("ms") {
        n
    } else if let Some(n) = s.strip_suffix('s').or_else(|| s.strip_suffix('m')) {
        n
    } else {
        return false;
    };
    !num.is_empty()
        && num.bytes().any(|b| b.is_ascii_digit())
        && num.bytes().filter(|&b| b == b'.').count() <= 1
        && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn is_path_token(s: &str) -> bool {
    if s.starts_with('/') || s.starts_with("~/") || s.starts_with("./") || s.starts_with("../") {
        return s.len() > 1 && !s.starts_with("///");
    }
    if !s.contains('/') || s.contains("://") {
        return false;
    }
    let base = s.split(':').next().unwrap_or(s);
    [".rs", ".ts", ".js", ".sh", ".toml", ".md", ".json", ".yml", ".yaml", ".py", ".bzl", ".lock"]
        .iter()
        .any(|ext| base.ends_with(ext))
}

fn split_token_punct(tok: &str) -> (&str, &str, &str) {
    let is_lead = |c: char| matches!(c, '(' | '[' | '\'' | '"');
    let is_trail = |c: char| matches!(c, ')' | ']' | ',' | ';' | ':' | '.' | '\'' | '"');
    let start = tok.find(|c: char| !is_lead(c)).unwrap_or(tok.len());
    let rest = &tok[start..];
    let end = rest.rfind(|c: char| !is_trail(c)).map_or(0, |i| i + rest[i..].chars().next().map_or(0, char::len_utf8));
    (&tok[..start], &rest[..end], &rest[end..])
}

fn highlight_plain_token(t: Theme, tok: &str) -> String {
    let (lead, core, trail) = split_token_punct(tok);
    if core.is_empty() {
        return tok.to_string();
    }
    let styled = if is_semver_token(core) {
        t.code(core)
    } else if let Some((a, b)) = split_rev_range(core) {
        format!("{}{}{}", t.dim(a), t.dim(".."), t.code(b))
    } else if is_duration_token(core) {
        t.dim(core)
    } else if is_path_token(core) {
        t.accent(core)
    } else {
        return tok.to_string();
    };
    format!("{lead}{styled}{trail}")
}

fn highlight_inline_segment(t: Theme, seg: &str) -> String {
    let mut pieces: Vec<(&str, bool)> = Vec::new();
    let mut idx = 0;
    while idx < seg.len() {
        let is_ws = seg[idx..].chars().next().is_some_and(char::is_whitespace);
        let next = seg[idx..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace() != is_ws)
            .map_or(seg.len(), |(off, _)| idx + off);
        pieces.push((&seg[idx..next], is_ws));
        idx = next;
    }
    let mut out = String::with_capacity(seg.len());
    let mut i = 0;
    while i < pieces.len() {
        let (tok, is_ws) = pieces[i];
        if is_ws {
            out.push_str(tok);
            i += 1;
            continue;
        }
        // Highlight `v0.0.1 -> v0.0.2` (or `→`) as a paired version transition.
        if i + 4 < pieces.len()
            && pieces[i + 1].1
            && matches!(pieces[i + 2].0, "->" | "→")
            && pieces[i + 3].1
            && !pieces[i + 4].1
        {
            let (l1, c1, r1) = split_token_punct(tok);
            let (l2, c2, r2) = split_token_punct(pieces[i + 4].0);
            if is_semver_token(c1) && is_semver_token(c2) {
                out.push_str(l1);
                out.push_str(&t.dim(c1));
                out.push_str(r1);
                out.push_str(pieces[i + 1].0);
                out.push_str(&t.dim(t.glyphs().arrow));
                out.push_str(pieces[i + 3].0);
                out.push_str(l2);
                out.push_str(&t.code(c2));
                out.push_str(r2);
                i += 5;
                continue;
            }
        }
        out.push_str(&highlight_plain_token(t, tok));
        i += 1;
    }
    out
}

fn highlight_inline(t: Theme, text: &str) -> String {
    if !t.is_human() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        out.push_str(&highlight_inline_segment(t, &rest[..open]));
        let after = &rest[open + 1..];
        if let Some(close) = after.find('`') {
            out.push_str(&t.code(&rest[open..=open + 1 + close]));
            rest = &after[close + 1..];
        } else {
            out.push_str(&highlight_inline_segment(t, &rest[open..]));
            return out;
        }
    }
    out.push_str(&highlight_inline_segment(t, rest));
    out
}

fn is_rust_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
    )
}

fn highlight_rust_snippet(t: Theme, code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            out.push_str(&t.dim(&code[i..]));
            break;
        }
        if bytes[i] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(bytes.len());
                    continue;
                }
                if bytes[j] == b'"' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            while j < bytes.len() && !code.is_char_boundary(j) {
                j += 1;
            }
            out.push_str(&t.ok(&code[i..j]));
            i = j;
            continue;
        }
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let word = &code[i..j];
            if is_rust_keyword(word) {
                out.push_str(&t.step(word));
            } else if bytes.get(j) == Some(&b'!') {
                out.push_str(&t.accent(&code[i..=j]));
                j += 1;
            } else if word.as_bytes()[0].is_ascii_uppercase() {
                out.push_str(&t.accent(word));
            } else {
                out.push_str(word);
            }
            i = j;
            continue;
        }
        let ch = code[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn highlight_git_diffstat(t: Theme, line: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once(" | ")?;
    let path = lhs.trim();
    if path.is_empty() || path.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let rhs_trim = rhs.trim_start();
    let rhs_pad = &rhs[..rhs.len() - rhs_trim.len()];
    let (count, graph) = match rhs_trim.split_once(' ') {
        Some((c, g))
            if !c.is_empty()
                && c.bytes().all(|b| b.is_ascii_digit())
                && !g.is_empty()
                && g.bytes().all(|b| b == b'+' || b == b'-') =>
        {
            (c, Some(g))
        }
        None if !rhs_trim.is_empty() && rhs_trim.bytes().all(|b| b.is_ascii_digit()) => {
            (rhs_trim, None)
        }
        _ if rhs_trim.starts_with("Bin ") => {
            return Some(format!(
                "{} {} {rhs_pad}{}",
                t.accent(lhs),
                t.dim("|"),
                t.dim(rhs_trim)
            ));
        }
        _ => return None,
    };
    let mut out = format!("{} {} {rhs_pad}{}", t.accent(lhs), t.dim("|"), t.dim(count));
    if let Some(g) = graph {
        out.push(' ');
        let plus_end = g.find(|c| c != '+').unwrap_or(g.len());
        if plus_end > 0 {
            out.push_str(&t.ok(&g[..plus_end]));
        }
        if plus_end < g.len() {
            out.push_str(&t.err(&g[plus_end..]));
        }
    }
    Some(out)
}

fn highlight_diag_prefix(t: Theme, indent: &str, trimmed: &str) -> Option<String> {
    for (kind, is_err) in [("error", true), ("warning", false)] {
        if let Some(after) = trimmed.strip_prefix(kind) {
            let split = if after.starts_with(':') {
                Some(kind.len() + 1)
            } else if after.starts_with('[') {
                after.find("]:").map(|idx| kind.len() + idx + 2)
            } else {
                None
            };
            if let Some(pos) = split {
                let (head, body) = trimmed.split_at(pos);
                let styled_head = if is_err { t.err(head) } else { t.warn(head) };
                return Some(format!("{indent}{styled_head}{}", t.bold(body)));
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("note:") {
        return Some(format!("{indent}{}{}", t.accent("note:"), highlight_inline(t, rest)));
    }
    if let Some(rest) = trimmed.strip_prefix("help:") {
        return Some(format!("{indent}{}{}", t.ok("help:"), highlight_inline(t, rest)));
    }
    if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        return Some(format!("{indent}{}{}", t.err("ERROR:"), highlight_inline(t, rest)));
    }
    if let Some(rest) = trimmed.strip_prefix("WARNING:") {
        return Some(format!("{indent}{}{}", t.warn("WARNING:"), highlight_inline(t, rest)));
    }
    if let Some(rest) = trimmed.strip_prefix("INFO:") {
        return Some(format!("{indent}{}{}", t.accent("INFO:"), highlight_inline(t, rest)));
    }
    None
}

fn is_cargo_status_verb(verb: &str) -> bool {
    matches!(
        verb,
        "Compiling"
            | "Checking"
            | "Downloading"
            | "Downloaded"
            | "Updating"
            | "Locking"
            | "Fetching"
            | "Fresh"
            | "Finished"
            | "Packaging"
            | "Documenting"
            | "Blocking"
            | "Unpacking"
            | "Adding"
            | "Removing"
    )
}

/// Applies ANSI syntax highlighting to a single streamed upgrade log line in `Human` mode,
/// preserving native safe ANSI SGR sequences (e.g. Cargo/rustc `--color always`) and leading
/// indentation. In `Plain`/`Agent` modes, strips all ANSI escapes and redacts secrets.
pub fn highlight_upgrade_line(t: Theme, raw: &str) -> String {
    if !t.is_human() {
        return scrub_plain_line(raw);
    }
    let safe = scrub_update_log_line_ansi(raw);
    if safe.as_bytes().contains(&0x1b) {
        return safe;
    }
    let trimmed = safe.trim_start();
    if trimmed.is_empty() {
        return String::new();
    }
    let indent = &safe[..safe.len() - trimmed.len()];
    let g = t.glyphs();

    if let Some(rest) = trimmed.strip_prefix("[imp-install] error: ") {
        return format!("{} {} {}", t.err(g.err), t.err("error:"), highlight_inline(t, rest));
    }
    if let Some(rest) = trimmed.strip_prefix("[imp-install] warning: ") {
        return format!("{} {} {}", t.warn(g.warn), t.warn("warning:"), highlight_inline(t, rest));
    }
    if let Some(rest) = trimmed.strip_prefix("[imp-install] ") {
        if let Some((verb, tail)) = rest.split_once(' ') {
            if matches!(
                verb,
                "Building"
                    | "Compiled"
                    | "Updating"
                    | "Cloning"
                    | "Fetched"
                    | "Installing"
                    | "Installed"
                    | "Build"
            ) {
                return format!("{} {} {}", t.step(g.step), t.bold(verb), highlight_inline(t, tail));
            }
        }
        return t.step_line(&highlight_inline(t, rest));
    }
    if let Some(diag) = highlight_diag_prefix(t, indent, trimmed) {
        return diag;
    }
    for arrow in ["--> ", "::: "] {
        if let Some(loc) = trimmed.strip_prefix(arrow) {
            return format!("{indent}{} {}", t.accent(arrow.trim_end()), t.code(loc));
        }
    }
    for label in ["note:", "help:"] {
        if let Some(rest) = trimmed.strip_prefix("= ").and_then(|s| s.strip_prefix(label)) {
            return format!(
                "{indent}{} {}{}",
                t.accent("="),
                t.bold(label),
                highlight_inline(t, rest)
            );
        }
    }
    if let Some(range) = trimmed.strip_prefix("Updating ").and_then(split_rev_range) {
        return format!(
            "{} {} {}",
            t.step(g.step),
            t.bold("Updating"),
            format_version_transition(t, range.0, range.1)
        );
    }
    if trimmed == "Fast-forward" {
        return format!("{indent}{}", t.dim(trimmed));
    }
    if let Some((verb, rest)) = trimmed.split_once(' ') {
        if is_cargo_status_verb(verb) {
            let styled_verb = match verb {
                "Blocking" => t.accent(verb),
                "Removing" => t.warn(verb),
                _ => t.ok(verb),
            };
            return format!("{indent}{styled_verb} {}", highlight_inline(t, rest));
        }
    }
    // Unified diff lines (column 0).
    if indent.is_empty() {
        if safe.starts_with("diff --git ") || safe.starts_with("+++ ") || safe.starts_with("--- ") {
            return t.bold(&safe);
        }
        if safe.starts_with("index ") {
            return t.dim(&safe);
        }
        if safe.starts_with("@@ ") {
            return t.accent(&safe);
        }
        if safe.starts_with('+') {
            return t.ok(&safe);
        }
        if safe.starts_with('-') && !safe.starts_with("--") && !safe.starts_with("- ") {
            return t.err(&safe);
        }
    }
    // Git diffstat summary (`3 files changed, 12 insertions(+), 4 deletions(-)`).
    if trimmed.contains("file changed") || trimmed.contains("files changed") {
        let parts: Vec<String> = trimmed
            .split(", ")
            .map(|part| {
                if part.contains("insertion") {
                    t.ok(part)
                } else if part.contains("deletion") {
                    t.err(part)
                } else {
                    t.bold(part)
                }
            })
            .collect();
        return format!("{indent}{}", parts.join(", "));
    }
    // rustc source gutter (`  12 | let x = 1;` or `     |     ^^^`).
    if let Some((lhs, rhs)) = trimmed.split_once('|') {
        if lhs.trim_end().bytes().all(|b| b.is_ascii_digit()) {
            let gutter = t.accent(&format!("{lhs}|"));
            let rhs_trim = rhs.trim_start();
            let body = if rhs_trim.starts_with('^') {
                t.warn(rhs)
            } else if rhs_trim.starts_with("---") || rhs_trim.starts_with('|') {
                t.accent(rhs)
            } else {
                highlight_rust_snippet(t, rhs)
            };
            return format!("{indent}{gutter}{body}");
        }
    }
    if let Some(stat) = highlight_git_diffstat(t, &safe) {
        return stat;
    }
    if let Some(cmd) = trimmed.strip_prefix("$ ") {
        return format!("{indent}{} {}", t.dim("$"), t.code(cmd));
    }
    t.step_line(&highlight_inline(t, &safe))
}

/// Formats a single `imp upgrade sync` streamed line for `stderr`.
pub fn format_upgrade_log_line(t: Theme, raw: &str) -> String {
    if t.is_human() {
        highlight_upgrade_line(t, raw)
    } else {
        format!("[upgrade] {}", scrub_plain_line(raw))
    }
}

/// Formats an [`UpdateStageEvent`] into one or more `stderr` lines, emitting a crisp phase
/// header on stage transitions and avoiding a noisy `Building` prefix on every compiler line.
pub fn format_stage_event(
    t: Theme,
    ev: &UpdateStageEvent,
    is_new_stage: bool,
    prev_elapsed: Option<Duration>,
) -> Vec<String> {
    if !t.is_human() {
        return vec![format!("[upgrade:{:?}] {}", ev.stage, scrub_plain_line(&ev.message))];
    }
    let g = t.glyphs();
    let elapsed_suffix = prev_elapsed
        .filter(|d| d.as_millis() >= 10)
        .map_or_else(String::new, |d| format!(" {}", t.dim(&format!("(+{})", format_elapsed(d)))));
    let label = format!("{:?}", ev.stage);
    match ev.stage {
        UpdateStageKind::Building => {
            let mut lines = Vec::with_capacity(2);
            if is_new_stage {
                lines.push(format!("{} {}{elapsed_suffix}", t.step(g.step), t.bold("Building")));
            }
            lines.push(highlight_upgrade_line(t, &ev.message));
            lines
        }
        UpdateStageKind::Complete => {
            let plain = redact_secrets(&strip_ansi_sequences(&ev.message));
            vec![t.ok_line(&format!(
                "{} {}{elapsed_suffix}",
                t.bold(&label),
                highlight_inline(t, &plain)
            ))]
        }
        UpdateStageKind::Failed | UpdateStageKind::RollingBack => {
            let plain = redact_secrets(&strip_ansi_sequences(&ev.message));
            vec![format!(
                "{} {} {}{elapsed_suffix}",
                t.err(g.err),
                t.err(&label),
                highlight_inline(t, &plain)
            )]
        }
        _ => {
            let plain = redact_secrets(&strip_ansi_sequences(&ev.message));
            vec![format!(
                "{} {} {}{elapsed_suffix}",
                t.step(g.step),
                if is_new_stage { t.bold(&label) } else { t.dim(&label) },
                highlight_inline(t, &plain)
            )]
        }
    }
}

/// Output mode for [`StepTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutputMode {
    /// Interactive `Human` TTY: live in-place `\r\x1b[2K` spinner + elapsed timer on `stderr`.
    Tty,
    /// Non-TTY pipe, `NO_COLOR`, or `TERM=dumb`: clean start/completion lines, zero `\r`/spinner.
    Plain,
    /// `--json` / `--agent`: zero output bytes and zero background threads; timings still tracked.
    Silent,
}

/// Resolves [`StepOutputMode`] deterministically from `--json`, [`Theme`], and `TERM=dumb`.
pub const fn resolve_step_output_mode(
    as_json: bool,
    theme: Theme,
    is_dumb_term: bool,
) -> StepOutputMode {
    if as_json {
        StepOutputMode::Silent
    } else if theme.is_human() && theme.is_tty && !is_dumb_term {
        StepOutputMode::Tty
    } else {
        StepOutputMode::Plain
    }
}

struct ActiveStep {
    name: String,
    label: String,
    done_label: String,
    started: Instant,
    action: Option<(String, Instant)>,
}

struct TrackerState {
    active: Option<ActiveStep>,
    completed: Vec<StepTiming>,
    stopped: bool,
    frame_idx: usize,
    line_dirty: bool,
}

struct StepTrackerShared {
    theme: Theme,
    mode: StepOutputMode,
    interval: Duration,
    state: Mutex<TrackerState>,
    cvar: Condvar,
    // Lock order: `handle` -> `state` -> `writer`; never hold `state`/`writer` when locking `handle`.
    writer: Mutex<Box<dyn Write + Send>>,
}

fn ellipsis_for(theme: Theme) -> &'static str {
    if theme.glyphs() == &UNICODE_GLYPHS {
        "…"
    } else {
        "..."
    }
}

fn format_step_start_line(theme: Theme, label: &str) -> String {
    if theme.is_human() {
        format!("{} {label}{}", theme.step(theme.glyphs().step), ellipsis_for(theme))
    } else {
        format!("[upgrade] {label}...")
    }
}

fn format_step_settled_line(
    theme: Theme,
    label: &str,
    status: StepStatus,
    elapsed_ms: u64,
) -> String {
    let dur = format_step_duration(Duration::from_millis(elapsed_ms));
    let g = theme.glyphs();
    match (status, theme.is_human()) {
        (StepStatus::Ok, true) => {
            format!("{} {label} {}", theme.ok(g.ok), theme.dim(&format!("({dur})")))
        }
        (StepStatus::Ok, false) => format!("[upgrade] {label} ({dur})"),
        (StepStatus::Failed, true) => {
            format!("{} {label} failed {}", theme.err(g.err), theme.dim(&format!("({dur})")))
        }
        (StepStatus::Failed, false) => format!("[upgrade] {label} failed ({dur})"),
        (StepStatus::Cancelled, true) => {
            format!("{} {label} cancelled {}", theme.warn(g.warn), theme.dim(&format!("({dur})")))
        }
        (StepStatus::Cancelled, false) => format!("[upgrade] {label} cancelled ({dur})"),
    }
}

fn paint_active_to_writer(
    w: &mut dyn Write,
    theme: Theme,
    st: &mut TrackerState,
    now: Instant,
) {
    let Some(ref active) = st.active else {
        return;
    };
    let frames = theme.glyphs().spinner;
    let frame = frames[st.frame_idx % frames.len()];
    let elapsed = format_step_duration(now.saturating_duration_since(active.started));
    let suffix = format!(" {elapsed}");
    let ellipsis = ellipsis_for(theme);
    let msg = match &active.action {
        Some((detail, act_started)) => {
            let act_elapsed = format_step_duration(now.saturating_duration_since(*act_started));
            format!(
                "{} {} {detail} ({act_elapsed}){ellipsis}",
                active.label,
                theme.glyphs().dot
            )
        }
        None => format!("{}{ellipsis}", active.label),
    };
    // Reserve `<frame> ` (2) + suffix + 1 column margin so `\r\x1b[2K` never leaves wrapped lines.
    let max_msg = theme.columns.saturating_sub(3 + suffix.len()).max(8);
    let fitted = truncate_visible(msg.lines().next().unwrap_or(""), max_msg);
    let _ = write!(w, "{ANSI_CLEAR_LINE}{} {fitted}{}", theme.accent(frame), theme.dim(&suffix));
    st.line_dirty = true;
}

impl StepTrackerShared {
    fn write_settled_locked(
        &self,
        st: &mut TrackerState,
        label: &str,
        status: StepStatus,
        elapsed_ms: u64,
    ) {
        if self.mode == StepOutputMode::Silent {
            return;
        }
        let line = format_step_settled_line(self.theme, label, status, elapsed_ms);
        let mut w = lock_or_recover(&self.writer);
        if self.mode == StepOutputMode::Tty && st.line_dirty {
            let _ = w.write_all(ANSI_CLEAR_LINE.as_bytes());
            st.line_dirty = false;
        }
        let _ = writeln!(w, "{line}");
        let _ = w.flush();
    }

    fn settle_active_locked(
        &self,
        st: &mut TrackerState,
        status: StepStatus,
        label_override: Option<&str>,
        elapsed_override_ms: Option<u64>,
    ) -> Option<StepTiming> {
        let active = st.active.take()?;
        let elapsed_ms =
            elapsed_override_ms.unwrap_or_else(|| duration_to_ms(active.started.elapsed()));
        let label = label_override.unwrap_or(match status {
            StepStatus::Ok => active.done_label.as_str(),
            StepStatus::Failed | StepStatus::Cancelled => active.label.as_str(),
        });
        self.write_settled_locked(st, label, status, elapsed_ms);
        let timing = StepTiming { name: active.name, elapsed_ms, status };
        st.completed.push(timing.clone());
        Some(timing)
    }

    fn write_log_locked(&self, st: &mut TrackerState, line: &str, now: Instant) {
        if self.mode == StepOutputMode::Silent || st.stopped {
            return;
        }
        let mut w = lock_or_recover(&self.writer);
        if self.mode == StepOutputMode::Tty && st.line_dirty {
            let _ = w.write_all(ANSI_CLEAR_LINE.as_bytes());
            st.line_dirty = false;
        }
        let _ = writeln!(w, "{line}");
        if self.mode == StepOutputMode::Tty && st.active.is_some() {
            paint_active_to_writer(&mut *w, self.theme, st, now);
        }
        let _ = w.flush();
    }
}

/// RAII per-step elapsed timer and structured [`StepTiming`] recorder for `imp upgrade`.
///
/// Keeps the terminal cursor visible (so even `SIGKILL` cannot strand a hidden cursor), erases
/// and repaints its active line atomically around streamed build output on a real `Human` TTY,
/// and stops/joins its timer thread on [`Self::cancel`], [`Self::shutdown`], or `Drop`.
pub struct StepTracker {
    shared: Arc<StepTrackerShared>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl StepTracker {
    /// Creates a tracker writing to `stderr` according to `as_json` and `Theme::stderr()`.
    pub fn new_stderr(as_json: bool) -> Self {
        let theme = Theme::stderr();
        let mode = resolve_step_output_mode(as_json, theme, env_is_dumb_term());
        Self::with_writer(theme, mode, Box::new(io::stderr()), STEP_TIMER_INTERVAL)
    }

    /// Creates a tracker backed by an explicit writer and tick interval (for deterministic tests).
    pub fn with_writer(
        theme: Theme,
        mode: StepOutputMode,
        writer: Box<dyn Write + Send>,
        interval: Duration,
    ) -> Self {
        Self {
            shared: Arc::new(StepTrackerShared {
                theme,
                mode,
                interval: interval.max(Duration::from_millis(5)),
                state: Mutex::new(TrackerState {
                    active: None,
                    completed: Vec::new(),
                    stopped: false,
                    frame_idx: 0,
                    line_dirty: false,
                }),
                cvar: Condvar::new(),
                writer: Mutex::new(writer),
            }),
            handle: Mutex::new(None),
        }
    }

    pub fn mode(&self) -> StepOutputMode {
        self.shared.mode
    }

    pub fn theme(&self) -> Theme {
        self.shared.theme
    }

    pub fn is_active(&self) -> bool {
        lock_or_recover(&self.shared.state).active.is_some()
    }

    pub fn is_stopped(&self) -> bool {
        lock_or_recover(&self.shared.state).stopped
    }

    pub fn steps(&self) -> Vec<StepTiming> {
        lock_or_recover(&self.shared.state).completed.clone()
    }

    pub fn record_step(&self, timing: StepTiming) {
        lock_or_recover(&self.shared.state).completed.push(timing);
    }

    fn ensure_timer_thread(&self) {
        if self.shared.mode != StepOutputMode::Tty {
            return;
        }
        let mut slot = lock_or_recover(&self.handle);
        if slot.is_some() || lock_or_recover(&self.shared.state).stopped {
            return;
        }
        let shared = Arc::clone(&self.shared);
        *slot = thread::Builder::new()
            .name("imp-step-timer".into())
            .spawn(move || {
                let mut st = lock_or_recover(&shared.state);
                loop {
                    while !st.stopped && st.active.is_none() {
                        st = shared
                            .cvar
                            .wait(st)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    if st.stopped {
                        break;
                    }
                    let (next, _) = shared
                        .cvar
                        .wait_timeout(st, shared.interval)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st = next;
                    if st.stopped {
                        break;
                    }
                    if st.active.is_some() {
                        st.frame_idx = st.frame_idx.wrapping_add(1);
                        let mut w = lock_or_recover(&shared.writer);
                        paint_active_to_writer(&mut *w, shared.theme, &mut st, Instant::now());
                        let _ = w.flush();
                    }
                }
            })
            .ok();
    }

    fn join_timer_thread(&self) {
        let handle = lock_or_recover(&self.handle).take();
        if let Some(h) = handle {
            if h.thread().id() != thread::current().id() {
                let _ = h.join();
            }
        }
    }

    fn begin_inner(&self, name: &str, label: &str, done_label: &str, skip_if_same: bool) {
        let should_spawn = {
            let mut st = lock_or_recover(&self.shared.state);
            if st.stopped || (skip_if_same && st.active.as_ref().is_some_and(|a| a.name == name)) {
                return;
            }
            let _ = self.shared.settle_active_locked(&mut st, StepStatus::Ok, None, None);
            let now = Instant::now();
            st.active = Some(ActiveStep {
                name: name.to_string(),
                label: label.to_string(),
                done_label: done_label.to_string(),
                started: now,
                action: None,
            });
            st.frame_idx = 0;
            match self.shared.mode {
                StepOutputMode::Tty => {
                    let mut w = lock_or_recover(&self.shared.writer);
                    paint_active_to_writer(&mut *w, self.shared.theme, &mut st, now);
                    let _ = w.flush();
                    self.shared.cvar.notify_all();
                    true
                }
                StepOutputMode::Plain => {
                    let line = format_step_start_line(self.shared.theme, label);
                    let mut w = lock_or_recover(&self.shared.writer);
                    let _ = writeln!(w, "{line}");
                    let _ = w.flush();
                    false
                }
                StepOutputMode::Silent => false,
            }
        };
        if should_spawn {
            self.ensure_timer_thread();
        }
    }

    /// Starts a timed step, settling any previously active step as [`StepStatus::Ok`].
    pub fn begin(&self, name: &str, label: &str, done_label: &str) {
        self.begin_inner(name, label, done_label, false);
    }

    /// Starts `name` only when it is not already the active step.
    pub fn begin_if_different(&self, name: &str, label: &str, done_label: &str) {
        self.begin_inner(name, label, done_label, true);
    }

    /// Prints a streamed log line above the active TTY spinner without tearing the frame.
    pub fn log_line(&self, line: &str) {
        let mut st = lock_or_recover(&self.shared.state);
        self.shared.write_log_locked(&mut st, line, Instant::now());
    }

    /// Logs a `Compiling`/`Checking` line annotated with its `[+X.Xs]` start offset since the
    /// active step began, and updates the live TTY spinner's latest-action timer.
    pub fn log_compile_action(&self, line: &str, action: &str) {
        let mut st = lock_or_recover(&self.shared.state);
        if st.stopped {
            return;
        }
        let now = Instant::now();
        let offset = st.active.as_mut().map(|active| {
            let elapsed = now.saturating_duration_since(active.started);
            active.action = Some((action.to_string(), now));
            elapsed
        });
        if self.shared.mode == StepOutputMode::Silent {
            return;
        }
        let rendered = match offset {
            Some(elapsed) => {
                let tag = format!("[+{}]", format_step_duration(elapsed));
                if self.shared.theme.is_human() {
                    format!("{line}  {}", self.shared.theme.dim(&tag))
                } else {
                    format!("{line}  {tag}")
                }
            }
            None => line.to_string(),
        };
        self.shared.write_log_locked(&mut st, &rendered, now);
    }

    /// Settles the currently active step (if any) and returns its recorded [`StepTiming`].
    pub fn finish_active(
        &self,
        status: StepStatus,
        label_override: Option<&str>,
    ) -> Option<StepTiming> {
        let mut st = lock_or_recover(&self.shared.state);
        self.shared.settle_active_locked(&mut st, status, label_override, None)
    }

    /// Settles the active step only when its name matches `name`.
    pub fn finish_active_named(&self, name: &str, status: StepStatus) -> Option<StepTiming> {
        let mut st = lock_or_recover(&self.shared.state);
        if st.active.as_ref().is_some_and(|a| a.name == name) {
            self.shared.settle_active_locked(&mut st, status, None, None)
        } else {
            None
        }
    }

    /// Settles a step using an authoritative [`StepTiming`] emitted by `staging` or `updater`.
    pub fn finish_with_timing(&self, timing: StepTiming, label: &str) {
        let mut st = lock_or_recover(&self.shared.state);
        if st.stopped {
            return;
        }
        if st.active.as_ref().is_some_and(|a| a.name == timing.name) {
            let _ = self.shared.settle_active_locked(
                &mut st,
                timing.status,
                Some(label),
                Some(timing.elapsed_ms),
            );
            return;
        }
        let _ = self.shared.settle_active_locked(&mut st, StepStatus::Ok, None, None);
        self.shared.write_settled_locked(&mut st, label, timing.status, timing.elapsed_ms);
        st.completed.push(timing);
    }

    /// Stops the timer thread, erases the active spinner line, and settles any active step as
    /// [`StepStatus::Cancelled`].
    pub fn cancel(&self) -> Option<StepTiming> {
        let settled = {
            let mut st = lock_or_recover(&self.shared.state);
            st.stopped = true;
            let res = self.shared.settle_active_locked(&mut st, StepStatus::Cancelled, None, None);
            if self.shared.mode == StepOutputMode::Tty && st.line_dirty {
                let mut w = lock_or_recover(&self.shared.writer);
                let _ = w.write_all(ANSI_CLEAR_LINE.as_bytes());
                let _ = w.flush();
                st.line_dirty = false;
            }
            self.shared.cvar.notify_all();
            res
        };
        self.join_timer_thread();
        settled
    }

    /// Stops and joins the timer thread and erases any active TTY spinner line without printing
    /// an extra line (recording any unfinished step as [`StepStatus::Cancelled`]).
    pub fn shutdown(&self) {
        {
            let mut st = lock_or_recover(&self.shared.state);
            st.stopped = true;
            if let Some(active) = st.active.take() {
                st.completed.push(StepTiming {
                    name: active.name,
                    elapsed_ms: duration_to_ms(active.started.elapsed()),
                    status: StepStatus::Cancelled,
                });
            }
            if self.shared.mode == StepOutputMode::Tty && st.line_dirty {
                let mut w = lock_or_recover(&self.shared.writer);
                let _ = w.write_all(ANSI_CLEAR_LINE.as_bytes());
                let _ = w.flush();
                st.line_dirty = false;
            }
            self.shared.cvar.notify_all();
        }
        self.join_timer_thread();
    }
}

impl Drop for StepTracker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Server reload outcome displayed in the final [`UpgradeSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeReloadStatus {
    Reloaded,
    RestartRequired,
    NotRunning,
}

impl UpgradeReloadStatus {
    fn label(self, dash: &str) -> String {
        match self {
            Self::Reloaded => "Reloaded running server".to_string(),
            Self::RestartRequired => format!("Restart required {dash} restart imp up"),
            Self::NotRunning => format!("Not running {dash} start with imp up"),
        }
    }
}

/// Structured inputs for rendering the final `imp upgrade` summary card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeSummary {
    pub from_rev: String,
    pub to_rev: String,
    pub mode: String,
    pub profile: Option<String>,
    pub steps: Vec<StepTiming>,
    pub total_elapsed_ms: u64,
    pub binary_size_bytes: Option<u64>,
    pub reload_status: UpgradeReloadStatus,
}

fn format_phase_item(t: Theme, step: &StepTiming) -> String {
    let dur = format_step_duration(Duration::from_millis(step.elapsed_ms));
    match step.status {
        StepStatus::Ok => format!("{} {}", step.name, t.dim(&dur)),
        StepStatus::Failed => format!("{} {} {}", step.name, t.dim(&dur), t.err("(failed)")),
        StepStatus::Cancelled => {
            format!("{} {} {}", step.name, t.dim(&dur), t.warn("(cancelled)"))
        }
    }
}

fn wrap_joined_items(items: &[String], sep: &str, max_width: usize) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let sep_w = visible_width(sep);
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for item in items {
        let item_w = visible_width(item);
        if cur.is_empty() {
            cur.push_str(item);
            cur_w = item_w;
        } else if cur_w + sep_w + item_w <= max_width {
            cur.push_str(sep);
            cur.push_str(item);
            cur_w += sep_w + item_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(item);
            cur_w = item_w;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Renders the concise final upgrade stats summary as a rounded [`Theme::card`] in `Human` mode
/// (wrapping `Phases` and `Profile` so narrow terminals never clip timings) or clean ANSI-free
/// key/value lines in `Plain`/`Agent` mode.
pub fn format_upgrade_summary(t: Theme, summary: &UpgradeSummary) -> String {
    let g = t.glyphs();
    let transition = format_version_transition(t, &summary.from_rev, &summary.to_rev);
    let total = format_step_duration(Duration::from_millis(summary.total_elapsed_ms));
    let reload_text = summary.reload_status.label(g.dash);
    let sep = if t.is_human() {
        format!(" {} ", t.dim(g.dot))
    } else {
        format!(" {} ", g.dot)
    };
    let phase_items: Vec<String> = summary.steps.iter().map(|s| format_phase_item(t, s)).collect();

    if !t.is_human() {
        let mode_line = match summary.profile.as_deref() {
            Some(p) => format!("{} ({p})", summary.mode),
            None => summary.mode.clone(),
        };
        let mut lines = vec![
            "upgrade summary:".to_string(),
            format!("  Version: {transition}"),
            format!("  Mode: {mode_line}"),
        ];
        if !phase_items.is_empty() {
            lines.push(format!("  Phases: {}", phase_items.join(&sep)));
        }
        lines.push(format!("  Total: {total}"));
        if let Some(bytes) = summary.binary_size_bytes {
            lines.push(format!("  Binary: {}", format_binary_size(bytes)));
        }
        lines.push(format!("  Reload: {reload_text}"));
        return lines.join("\n");
    }

    let max_outer = t.columns.clamp(16, SUMMARY_CARD_MAX_WIDTH);
    let val_max = max_outer.saturating_sub(4 + SUMMARY_CARD_KEY_WIDTH + 2).max(16);
    let mut rows: Vec<(&str, String)> = vec![("Version", transition)];
    match summary.profile.as_deref() {
        Some(profile) => {
            let combined = format!("{}{sep}{}", summary.mode, t.dim(profile));
            if visible_width(&combined) <= val_max {
                rows.push(("Mode", combined));
            } else {
                rows.push(("Mode", summary.mode.clone()));
                let parts: Vec<String> = profile.split(", ").map(str::to_string).collect();
                for (idx, line) in wrap_joined_items(&parts, ", ", val_max).into_iter().enumerate()
                {
                    rows.push((if idx == 0 { "Profile" } else { "" }, t.dim(&line)));
                }
            }
        }
        None => rows.push(("Mode", summary.mode.clone())),
    }
    for (idx, line) in wrap_joined_items(&phase_items, &sep, val_max).into_iter().enumerate() {
        rows.push((if idx == 0 { "Phases" } else { "" }, line));
    }
    rows.push(("Total", t.bold(&total)));
    if let Some(bytes) = summary.binary_size_bytes {
        rows.push(("Binary", format_binary_size(bytes)));
    }
    let reload_styled = match summary.reload_status {
        UpgradeReloadStatus::Reloaded => format!("{} {}", t.ok(g.ok), t.ok(&reload_text)),
        UpgradeReloadStatus::RestartRequired => {
            format!("{} {}", t.warn(g.warn), t.warn(&reload_text))
        }
        UpgradeReloadStatus::NotRunning => t.dim(&reload_text),
    };
    rows.push(("Reload", reload_styled));
    let badge = t.ok(&format!("{} done", g.ok));
    t.card("upgrade summary", Some(&badge), &rows)
}

/// Inserts backwards-compatible additive `steps` and `total_elapsed_ms` fields into a JSON object.
pub fn attach_timing_json(val: &mut Value, steps: &[StepTiming], total_elapsed_ms: u64) {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("steps".into(), json!(steps));
        obj.insert("total_elapsed_ms".into(), json!(total_elapsed_ms));
    }
}

fn read_binary_size_bytes(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len())
}

fn extract_cargo_compile_action(plain_trimmed: &str) -> Option<String> {
    let rest = plain_trimmed
        .strip_prefix("Compiling ")
        .or_else(|| plain_trimmed.strip_prefix("Checking "))?;
    let mut parts = rest.split_whitespace();
    let name = parts.next()?;
    if name.starts_with('(') {
        return None;
    }
    let raw_action = match parts.next() {
        Some(ver) if !ver.starts_with('(') => format!("{name} {ver}"),
        _ => name.to_string(),
    };
    Some(scrub_plain_line(&raw_action))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SyncLineEvent {
    BeginFetch,
    FinishFetch,
    BeginFrontend,
    BeginCargo,
    CargoCompile(String),
    FinishCargo,
    BeginInstall,
    FinishInstall,
    None,
}

fn classify_sync_log_line(raw: &str) -> SyncLineEvent {
    let plain = strip_ansi_sequences(raw);
    let trimmed = plain.trim();
    if let Some(rest) = trimmed.strip_prefix("[imp-install] ") {
        if rest.starts_with("Updating managed ")
            || rest.starts_with("Cloning ")
            || rest.starts_with("Downloading ")
        {
            return SyncLineEvent::BeginFetch;
        }
        if rest.starts_with("Fetched source") {
            return SyncLineEvent::FinishFetch;
        }
        if rest.starts_with("Building frontend")
            || rest.starts_with("Building UI")
            || rest.contains("build_frontend.sh")
        {
            return SyncLineEvent::BeginFrontend;
        }
        if rest.starts_with("Building imp from source") {
            return SyncLineEvent::BeginCargo;
        }
        if rest.starts_with("Compiled imp") {
            return SyncLineEvent::FinishCargo;
        }
        if rest.starts_with("Installing imp ") {
            return SyncLineEvent::BeginInstall;
        }
        if rest.starts_with("Installed binary") || rest.starts_with("Installed ") {
            return SyncLineEvent::FinishInstall;
        }
        return SyncLineEvent::None;
    }
    if trimmed.strip_prefix("Updating ").and_then(split_rev_range).is_some() {
        return SyncLineEvent::BeginFetch;
    }
    if (trimmed.starts_with("$ ") || trimmed.starts_with("Running "))
        && trimmed.contains("build_frontend.sh")
    {
        return SyncLineEvent::BeginFrontend;
    }
    if let Some(action) = extract_cargo_compile_action(trimmed) {
        return SyncLineEvent::CargoCompile(action);
    }
    if trimmed.starts_with("Finished ")
        && (trimmed.contains("target(s) in ") || trimmed.contains("profile "))
    {
        return SyncLineEvent::FinishCargo;
    }
    // Match Cargo-specific prefixes so git output (`Fetching origin`, `Unpacking objects:`)
    // never ends the `fetch` phase prematurely.
    if trimmed.starts_with("Updating crates.io")
        || trimmed.starts_with("Locking ")
        || trimmed.starts_with("Downloading crates")
        || (trimmed.starts_with("Downloaded ")
            && (trimmed.contains(" v") || trimmed.contains(" crate")))
        || trimmed.starts_with("Blocking waiting for file lock")
    {
        return SyncLineEvent::BeginCargo;
    }
    SyncLineEvent::None
}

async fn wait_for_ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn run_with_ctrl_c<T, F>(tracker: &StepTracker, fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    tokio::select! {
        biased;
        res = fut => res,
        () = wait_for_ctrl_c() => {
            tracker.cancel();
            Err("upgrade cancelled (interrupted)".to_string())
        }
    }
}

async fn run_timed_step<T, F>(
    tracker: &StepTracker,
    name: &str,
    label: &str,
    done_label: &str,
    fut: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    tracker.begin(name, label, done_label);
    match run_with_ctrl_c(tracker, fut).await {
        Ok(val) => {
            tracker.finish_active(StepStatus::Ok, None);
            Ok(val)
        }
        Err(err) => {
            tracker.finish_active(StepStatus::Failed, None);
            Err(err)
        }
    }
}

fn spawn_stage_log_printer(
    tracker: Arc<StepTracker>,
) -> (mpsc::UnboundedSender<UpdateStageEvent>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<UpdateStageEvent>();
    let handle = tokio::spawn(async move {
        let t = tracker.theme();
        let mut last_stage: Option<(UpdateStageKind, Instant)> = None;
        while let Some(ev) = rx.recv().await {
            if let Some(signal) = ev.step {
                match signal {
                    UpdateStepSignal::Started { name, label } => {
                        tracker.begin(&name, &label, &label);
                    }
                    UpdateStepSignal::Finished { timing, label } => {
                        tracker.finish_with_timing(timing, &label);
                    }
                }
                continue;
            }
            if tracker.mode() == StepOutputMode::Silent {
                continue;
            }
            let now = Instant::now();
            let (is_new, prev_elapsed) = match last_stage {
                Some((prev, started)) if prev != ev.stage => {
                    (true, Some(now.duration_since(started)))
                }
                Some(_) => (false, None),
                None => (true, None),
            };
            if is_new {
                last_stage = Some((ev.stage, now));
            }
            let compile_action = (ev.stage == UpdateStageKind::Building)
                .then(|| extract_cargo_compile_action(strip_ansi_sequences(&ev.message).trim()))
                .flatten();
            let lines = format_stage_event(t, &ev, is_new, prev_elapsed);
            let last_idx = lines.len().saturating_sub(1);
            for (idx, line) in lines.into_iter().enumerate() {
                if idx == last_idx {
                    if let Some(ref action) = compile_action {
                        tracker.log_compile_action(&line, action);
                        continue;
                    }
                }
                tracker.log_line(&line);
            }
        }
    });
    (tx, handle)
}

fn spawn_sync_log_printer(
    tracker: Arc<StepTracker>,
    cargo_profile: Option<String>,
) -> (mpsc::UnboundedSender<String>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let (cargo_label, cargo_done) = match cargo_profile {
        Some(p) => (format!("Compiling imp ({p})"), format!("Compiled imp ({p})")),
        None => ("Compiling imp".to_string(), "Compiled imp".to_string()),
    };
    let handle = tokio::spawn(async move {
        let t = tracker.theme();
        let mut cargo_finished = false;
        while let Some(line) = rx.recv().await {
            let plain = strip_ansi_sequences(&line);
            let trimmed = plain.trim();
            let event = classify_sync_log_line(&line);
            // Suppress `install.sh`'s standalone timer/summary lines when `StepTracker` renders
            // its own settled `✓` lines and final summary card (keep `Installed <ver>` and Cargo's
            // `Finished` line).
            let is_duplicate_installer_timer = trimmed
                .strip_prefix("[imp-install] ")
                .is_some_and(|rest| {
                    rest.starts_with("Fetched source")
                        || rest.starts_with("Compiled imp")
                        || rest.starts_with("Installed binary")
                        || rest.starts_with("Build summary:")
                });
            let formatted = (tracker.mode() != StepOutputMode::Silent
                && !is_duplicate_installer_timer)
                .then(|| format_upgrade_log_line(t, &line));
            match event {
                SyncLineEvent::BeginFetch => {
                    tracker.begin_if_different("fetch", "Fetching source", "Fetched source");
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                }
                SyncLineEvent::FinishFetch => {
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                    tracker.finish_active_named("fetch", StepStatus::Ok);
                }
                SyncLineEvent::BeginFrontend => {
                    tracker.begin_if_different("frontend", "Building frontend", "Built frontend");
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                }
                SyncLineEvent::BeginCargo => {
                    let explicit_build = strip_ansi_sequences(&line)
                        .trim()
                        .starts_with("[imp-install] Building imp from source");
                    if !cargo_finished || explicit_build {
                        cargo_finished = false;
                        tracker.begin_if_different("cargo", &cargo_label, &cargo_done);
                    }
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                }
                SyncLineEvent::CargoCompile(action) => {
                    cargo_finished = false;
                    tracker.begin_if_different("cargo", &cargo_label, &cargo_done);
                    tracker.log_compile_action(formatted.as_deref().unwrap_or(""), &action);
                }
                SyncLineEvent::FinishCargo => {
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                    if tracker.finish_active_named("cargo", StepStatus::Ok).is_some() {
                        cargo_finished = true;
                    }
                }
                SyncLineEvent::BeginInstall => {
                    tracker.begin_if_different("install", "Installing binary", "Installed binary");
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                }
                SyncLineEvent::FinishInstall => {
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                    tracker.finish_active_named("install", StepStatus::Ok);
                }
                SyncLineEvent::None => {
                    if let Some(ref out) = formatted {
                        tracker.log_line(out);
                    }
                }
            }
        }
    });
    (tx, handle)
}

fn emit_cli_sync_notice(sync: &CliBinSyncReport, as_json: bool) {
    if as_json {
        return;
    }
    if sync.status == CliBinSyncStatus::SkippedUnwritable {
        let msg = sync
            .detail
            .as_deref()
            .unwrap_or("installed CLI binary is not writable; re-link manually to avoid drift");
        eprintln!("{}", super::style::Theme::stderr().warn_line(msg));
    }
}

fn version_matches_current(tag: &str) -> bool {
    tag.trim().trim_start_matches('v') == crate::build_version().trim().trim_start_matches('v')
}

async fn run_upgrade_check(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    data_dir: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let (det_kind, cand) = if let Some(base) = env_release_base_url() {
        let spinner =
            super::style::Spinner::start_if(!as_json, "Checking for updates (release)...");
        let cand = probe_release_base_url_for_version(&base, true, crate::build_version()).await?;
        spinner.finish_clear();
        ("release".to_string(), cand)
    } else {
        let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir, None)?;
        let cfg = load_effective_upgrade_config(cfg_path, &layout)?;
        if let Some(det) = build_detector(&cfg) {
            let kind = det.kind().to_string();
            let spinner = super::style::Spinner::start_if(
                !as_json,
                format!("Checking for updates ({kind})..."),
            );
            let cand = det.probe().await?;
            spinner.finish_clear();
            (kind, cand)
        } else if cfg.is_release_artifact_mode()
            || is_release_channel_without_custom_updater(&cfg)
        {
            let base = resolve_release_base_url(&cfg);
            let spinner =
                super::style::Spinner::start_if(!as_json, "Checking for updates (release)...");
            let cand =
                probe_release_base_url_for_version(&base, false, crate::build_version()).await?;
            spinner.finish_clear();
            ("release".to_string(), cand)
        } else {
            return Err("no [upgrade] detector or check_cmd configured".to_string());
        }
    };
    if as_json {
        super::style::print_json(&json!({
            "available": cand.is_some(),
            "detector": det_kind,
            "candidate": cand,
        }))?;
    } else if let Some(c) = cand {
        let t = super::style::Theme::stdout();
        let cur = c.current_rev.as_deref().unwrap_or("unknown");
        if t.is_human() {
            let g = t.glyphs();
            println!(
                "{} {} {} {} {} {}",
                t.warn(g.step),
                t.bold("upgrade available"),
                t.dim(&format!("({})", c.source)),
                t.dim(cur),
                t.dim(g.arrow),
                t.code(&c.target_rev)
            );
            println!("{}", t.hint_line("run `imp upgrade` to install"));
        } else {
            println!("upgrade available ({}): {cur} -> {}", c.source, c.target_rev);
        }
    } else {
        let t = super::style::Theme::stdout();
        println!("{}", t.ok_line(&format!("up-to-date ({det_kind})")));
    }
    Ok(())
}

struct ReleaseUpgradeOpts<'a> {
    cfg_path: Option<&'a Path>,
    store_path: Option<&'a Path>,
    data_dir: Option<&'a Path>,
    version: Option<&'a str>,
    slot: Option<&'a str>,
    expected_version: Option<&'a str>,
    soak_secs: Option<u64>,
    force: bool,
    dry_run: bool,
    as_json: bool,
}

async fn run_upgrade_release_channel(
    cfg: &UpgradeConfig,
    layout: &SuperviseLayout,
    env_base: Option<&str>,
    opts: ReleaseUpgradeOpts<'_>,
) -> Result<(), String> {
    let triple = current_release_archive_triple()?;
    let (base_url, allow_loopback_http) = match env_base {
        Some(b) => (b.to_string(), true),
        None => (resolve_release_base_url(cfg), false),
    };
    let signing_pubkey_path = if cfg.is_release_artifact_mode() {
        Some(
            cfg.signing_pubkey_path
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_SIGNING_PUBKEY_PATH)),
        )
    } else {
        cfg.signing_pubkey_path.clone()
    };

    let started = Instant::now();
    let tracker = Arc::new(StepTracker::new_stderr(opts.as_json));
    let target_tag = if let Some(raw) = opts.version {
        Some(normalize_release_tag(raw)?)
    } else if let Some(det) = env_base.is_none().then(|| build_detector(cfg)).flatten() {
        let label = format!("Checking for updates ({})", det.kind());
        run_timed_step(&tracker, "check", &label, "Checked for updates", async {
            let cand = det.probe().await?;
            match cand {
                Some(c) => Ok(Some(normalize_release_tag(&c.target_rev)?)),
                None if opts.force => {
                    let tag = fetch_latest_release_tag_from_base_url(
                        &base_url,
                        triple,
                        allow_loopback_http,
                        RELEASE_CHECK_TIMEOUT,
                    )
                    .await?;
                    Ok(Some(tag))
                }
                None => Ok(None),
            }
        })
        .await?
    } else {
        let tag = run_timed_step(
            &tracker,
            "check",
            "Checking latest release",
            "Checked latest release",
            fetch_latest_release_tag_from_base_url(
                &base_url,
                triple,
                allow_loopback_http,
                RELEASE_CHECK_TIMEOUT,
            ),
        )
        .await?;
        if !opts.force && version_matches_current(&tag) {
            None
        } else {
            Some(tag)
        }
    };

    let Some(tag) = target_tag else {
        tracker.shutdown();
        if opts.as_json {
            let mut val = json!({
                "ok": true,
                "changed": false,
                "available": false,
                "dry_run": opts.dry_run,
                "channel": "release",
                "detector": "release",
                "updater": "github_release",
                "current_version": crate::build_version(),
            });
            attach_timing_json(&mut val, &tracker.steps(), duration_to_ms(started.elapsed()));
            super::style::print_json(&val)?;
        } else {
            let t = super::style::Theme::stdout();
            let prefix = if opts.dry_run { format!("{} ", t.warn("[dry-run]")) } else { String::new() };
            println!("{}", t.ok_line(&format!("{prefix}upgrade: up-to-date (release)")));
        }
        return Ok(());
    };

    if opts.dry_run {
        tracker.shutdown();
        if opts.as_json {
            let mut val = json!({
                "ok": true,
                "dry_run": true,
                "available": true,
                "channel": "release",
                "detector": "release",
                "updater": "github_release",
                "current_version": crate::build_version(),
                "target_tag": tag,
                "target_triple": triple,
                "release_base_url": base_url,
                "require_signature": signing_pubkey_path.is_some(),
            });
            attach_timing_json(&mut val, &tracker.steps(), duration_to_ms(started.elapsed()));
            super::style::print_json(&val)?;
        } else {
            let t = super::style::Theme::stdout();
            println!(
                "{} upgrade release {} -> {} ({triple}) from {base_url}",
                t.warn("[dry-run]"),
                t.dim(crate::build_version()),
                t.code(&tag),
            );
        }
        return Ok(());
    }

    let now_ms = now_epoch_ms();
    let run_id = format!("rel-{now_ms}");
    let slot_id = opts.slot.map(str::to_string).unwrap_or_else(|| {
        let base = format!("slot-{tag}");
        if opts.force
            && layout.slots_dir.join(&base).exists()
            && !is_slot_quarantined(layout, &base)
        {
            format!("{base}-{now_ms}")
        } else {
            base
        }
    });
    let max_archive_bytes = cfg.max_staging_disk_mb.saturating_mul(1024 * 1024);
    let spec = ReleaseChannelDownloadSpec {
        release_base_url: base_url,
        tag: tag.clone(),
        target_triple: triple.to_string(),
        signing_pubkey_path,
        max_archive_bytes,
        allow_loopback_http,
        timeout: DEFAULT_BUILD_TIMEOUT,
    };
    let stderr_theme = tracker.theme();
    if should_color_upgrade(opts.as_json, stderr_theme) {
        tracker.log_line(&format_upgrade_banner(
            stderr_theme,
            "release",
            Some(crate::build_version()),
            &tag,
            None,
        ));
    }
    let fetch_label = format!("Downloading and verifying {tag} ({triple})");
    let fetch_done = format!("Downloaded and verified {tag}");
    let (staging_dir, _) = match run_timed_step(
        &tracker,
        "fetch",
        &fetch_label,
        &fetch_done,
        stage_release_channel_archive(layout, &run_id, &slot_id, &spec),
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            cleanup_staging_slot_dir(&layout.slots_dir.join(format!("staging-{run_id}")));
            return Err(err);
        }
    };

    let apply_cmd = UpgradeCommand::Apply {
        data_dir: opts.data_dir.map(Path::to_path_buf),
        slot: Some(slot_id),
        staging_dir: Some(staging_dir.clone()),
        bin: None,
        ui_dir: None,
        repo: None,
        target_rev: Some(tag),
        expected_version: opts.expected_version.map(str::to_string),
        soak_secs: opts.soak_secs,
        force: opts.force,
    };
    let mut supervisor_in_flight = false;
    let apply_ctx = ApplyRunContext {
        started,
        tracker,
        mode_override: Some("prebuilt release".to_string()),
        supervisor_in_flight: &mut supervisor_in_flight,
    };
    let res = run_upgrade_apply_with_ctx(
        opts.cfg_path,
        opts.store_path,
        opts.as_json,
        &apply_cmd,
        apply_ctx,
    )
    .await;
    // Do not delete `staging_dir` out from under a live supervisor whose `ApplyUpdate` RPC was
    // interrupted; the supervisor still owns it and cleans it up on failure or promotes it.
    if res.is_err() && !supervisor_in_flight {
        cleanup_staging_slot_dir(&staging_dir);
    }
    res
}

struct LiveReloadOutcome {
    live: bool,
    reloaded: bool,
    restart_required: bool,
    active_slot: Option<String>,
    error: Option<String>,
}

async fn reload_live_supervisor_if_running(
    layout: &SuperviseLayout,
    as_json: bool,
) -> LiveReloadOutcome {
    let supervisor_live = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
        .await
        .is_ok_and(|r| r.ok);
    if !supervisor_live {
        return LiveReloadOutcome {
            live: false,
            reloaded: false,
            restart_required: false,
            active_slot: None,
            error: None,
        };
    }
    let spinner =
        super::style::Spinner::start_if(!as_json, "Reloading live triad onto active slot...");
    let reload_res = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Reload).await;
    spinner.finish_clear();
    match reload_res {
        Ok(resp) if resp.ok => LiveReloadOutcome {
            live: true,
            reloaded: true,
            restart_required: false,
            active_slot: resp.active_slot,
            error: None,
        },
        Ok(resp) => {
            let err = resp.error.unwrap_or_else(|| "supervisor reload failed".into());
            // Older supervisors from before `SuperviseRequest::Reload` reject the unknown op;
            // report `supervisor_restart_required = true` instead of failing the completed swap.
            let error = (!err.starts_with("invalid supervisor request:")).then_some(err);
            LiveReloadOutcome {
                live: true,
                reloaded: false,
                restart_required: true,
                active_slot: None,
                error,
            }
        }
        Err(err) => LiveReloadOutcome {
            live: true,
            reloaded: false,
            restart_required: true,
            active_slot: None,
            error: Some(err),
        },
    }
}

async fn run_upgrade_sync(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    data_dir: Option<&Path>,
    dry_run: bool,
    force: bool,
    as_json: bool,
) -> Result<(), String> {
    let mut cfg = load_upgrade_config(cfg_path)?;
    if force {
        cfg.enabled = true;
    }
    let env_base = env_release_base_url();
    if cfg.enabled
        && (is_release_channel_without_custom_updater(&cfg)
            || (env_base.is_some() && cfg.updater.is_none() && cfg.apply_cmd.is_none()))
    {
        let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir, None)?;
        return run_upgrade_release_channel(
            &cfg,
            &layout,
            env_base.as_deref(),
            ReleaseUpgradeOpts {
                cfg_path,
                store_path,
                data_dir,
                version: None,
                slot: None,
                expected_version: None,
                soak_secs: None,
                force,
                dry_run,
                as_json,
            },
        )
        .await;
    }
    let runner = build_oss_pipeline(&cfg)
        .ok_or_else(|| "no [upgrade] pipeline configured (or [upgrade].enabled = false)".to_string())?;
    if dry_run {
        let spinner = super::style::Spinner::start_if(!as_json, "Checking upgrade pipeline...");
        let cand = runner.detector.probe().await?;
        spinner.finish_clear();
        if as_json {
            super::style::print_json(&json!({
                "dry_run": true,
                "detector": runner.detector.kind(),
                "updater": runner.updater.kind(),
                "autoreloader": runner.autoreloader.kind(),
                "candidate": cand,
            }))?;
        } else {
            let t = super::style::Theme::stdout();
            if t.is_human() {
                let g = t.glyphs();
                let avail = if cand.is_some() { t.warn("available") } else { t.ok("up-to-date") };
                println!(
                    "{} {} {} {} {} {} {} {} {avail}",
                    t.warn("[dry-run]"),
                    t.bold("upgrade sync"),
                    t.accent(runner.detector.kind()),
                    t.dim(g.arrow),
                    t.accent(runner.updater.kind()),
                    t.dim(g.arrow),
                    t.accent(runner.autoreloader.kind()),
                    t.dim(g.dot),
                );
            } else {
                println!(
                    "[dry-run] upgrade sync ({} -> {} -> {}) available={}",
                    runner.detector.kind(),
                    runner.updater.kind(),
                    runner.autoreloader.kind(),
                    cand.is_some()
                );
            }
        }
        return Ok(());
    }
    let started = Instant::now();
    let tracker = Arc::new(StepTracker::new_stderr(as_json));
    let updater_kind = runner.updater.kind().to_string();
    let autoreloader_kind = runner.autoreloader.kind().to_string();
    let cand = run_timed_step(
        &tracker,
        "check",
        "Checking for updates",
        "Checked for updates",
        runner.detector.probe(),
    )
    .await?;

    let mut build_profile: Option<String> = None;
    let mut report = if let Some(candidate) = cand {
        let stderr_theme = tracker.theme();
        let color = should_color_upgrade(as_json, stderr_theme);
        let (active_runner, tuning) = if has_command_updater(&cfg) {
            let tuning = resolve_fast_cargo_build_async(color).await;
            let mut tuned_cfg = cfg.clone();
            apply_fast_cargo_tuning(&mut tuned_cfg, &tuning);
            let tuned_runner = build_oss_pipeline(&tuned_cfg).ok_or_else(|| {
                "no [upgrade] pipeline configured (or [upgrade].enabled = false)".to_string()
            })?;
            (tuned_runner, Some(tuning))
        } else {
            (runner, None)
        };
        build_profile = tuning.as_ref().map(FastCargoBuild::profile_label);
        if color {
            tracker.log_line(&format_upgrade_banner(
                stderr_theme,
                &candidate.source,
                candidate.current_rev.as_deref(),
                &candidate.target_rev,
                tuning.as_ref(),
            ));
        }
        let steps_before = tracker.steps().len();
        let apply_started = Instant::now();
        let (tx, log_task) = spawn_sync_log_printer(
            Arc::clone(&tracker),
            tuning.as_ref().map(FastCargoBuild::short_profile),
        );
        let apply_res =
            run_with_ctrl_c(&tracker, active_runner.apply_candidate(candidate, force, tx)).await;
        if tracker.is_stopped() {
            log_task.abort();
        }
        let _ = log_task.await;
        match apply_res {
            Ok(rep) => {
                if tracker.is_active() {
                    tracker.finish_active(StepStatus::Ok, None);
                } else if rep.changed
                    && !rep.deferred_busy
                    && tracker.steps().len() == steps_before
                {
                    tracker.record_step(StepTiming {
                        name: "apply".to_string(),
                        elapsed_ms: duration_to_ms(apply_started.elapsed()),
                        status: StepStatus::Ok,
                    });
                }
                rep
            }
            Err(err) => {
                tracker.finish_active(StepStatus::Failed, None);
                return Err(scrub_plain_line(&err));
            }
        }
    } else {
        SyncRunReport {
            changed: false,
            deferred_busy: false,
            busy_agents: Vec::new(),
            candidate: None,
            new_rev: None,
            reloaded: false,
        }
    };
    // `NoopAutoreloader` still sets `SyncRunReport.reloaded = true` when `restart_needed` is true;
    // keep the JSON field unchanged, but only report `Reloaded` in the summary when a real
    // reloader ran (or the live supervisor reload below succeeded).
    let mut reload_status = if report.reloaded && autoreloader_kind != "noop" {
        UpgradeReloadStatus::Reloaded
    } else {
        UpgradeReloadStatus::NotRunning
    };
    let mut probed_supervisor = false;
    let mut synced_slot: Option<String> = None;
    let explicit_reload_target = updater_reload_target(&cfg).map(Path::to_path_buf);
    let can_auto_sync_slot =
        !report.deferred_busy && reload_status != UpgradeReloadStatus::Reloaded && cfg.autoreload.is_none();
    let resolved_layout = (!report.deferred_busy
        && (report.changed || (can_auto_sync_slot && explicit_reload_target.is_some())))
        .then(|| SuperviseLayout::resolve(cfg_path, store_path, data_dir, None).ok())
        .flatten();
    let sync_target_bin = resolved_layout.as_ref().and_then(|layout| {
        if let Some(ref target) = explicit_reload_target {
            if target.is_file() {
                return Some(target.clone());
            }
        }
        if !report.changed {
            return None;
        }
        let install_dir_env = std::env::var_os(ENV_IMP_INSTALL_DIR).map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        let argv0 = std::env::args_os().next().map(PathBuf::from);
        resolve_cli_sync_target(
            layout,
            cfg_path,
            current_exe.as_deref(),
            argv0.as_deref(),
            install_dir_env.as_deref(),
        )
    });
    if can_auto_sync_slot {
        if let (Some(ref layout), Some(ref updated_bin)) = (&resolved_layout, &sync_target_bin) {
            if updated_bin.is_file() {
                if let Some(cur_slot) = read_slot_symlink(&layout.current_slot_link())? {
                    let drifted = is_external_binary_drifted_from_current_slot(layout, updated_bin)?;
                    if report.changed || drifted {
                        tracker.begin(
                            "reload",
                            "Syncing slot and reloading server",
                            "Synced slot and reloaded server",
                        );
                        if cur_slot == INITIAL_SLOT_ID {
                            if let Err(err) = ensure_initial_slot_seeded_from(layout, updated_bin) {
                                tracker.finish_active(StepStatus::Failed, None);
                                return Err(err);
                            }
                            synced_slot = Some(INITIAL_SLOT_ID.to_string());
                            // Pass `as_json = true` to suppress a competing `Spinner` inside
                            // `reload_live_supervisor_if_running` while `tracker` owns the line.
                            let reload = run_with_ctrl_c(&tracker, async {
                                Ok(reload_live_supervisor_if_running(layout, true).await)
                            })
                            .await?;
                            probed_supervisor = true;
                            if let Some(err) = reload.error {
                                tracker.finish_active(StepStatus::Failed, None);
                                return Err(format!(
                                    "upgrade sync applied, but reloading live triad failed: {err}"
                                ));
                            }
                            if reload.reloaded {
                                report.reloaded = true;
                                reload_status = UpgradeReloadStatus::Reloaded;
                                tracker.finish_active(StepStatus::Ok, None);
                            } else if reload.restart_required {
                                reload_status = UpgradeReloadStatus::RestartRequired;
                                tracker.finish_active(
                                    StepStatus::Ok,
                                    Some("Synced slot (restart required)"),
                                );
                            } else {
                                tracker.finish_active(StepStatus::Ok, Some("Synced active slot"));
                            }
                        } else if drifted {
                            let supervisor_live = send_supervise_request(
                                &layout.supervise_sock,
                                &SuperviseRequest::Status,
                            )
                            .await
                            .is_ok_and(|r| r.ok);
                            probed_supervisor = true;
                            if supervisor_live {
                                let slot_id = sync_slot_id_for_rev(
                                    layout,
                                    report.new_rev.as_deref(),
                                    now_epoch_ms(),
                                );
                                let req = SuperviseRequest::ApplyUpdate {
                                    slot_id: Some(slot_id.clone()),
                                    staging_dir: None,
                                    bin_path: Some(updated_bin.clone()),
                                    ui_dir: None,
                                    repo_dir: None,
                                    target_rev: report.new_rev.clone(),
                                    expected_version: None,
                                    soak_secs: None,
                                    force,
                                };
                                let resp = match run_with_ctrl_c(
                                    &tracker,
                                    send_supervise_request(&layout.supervise_sock, &req),
                                )
                                .await
                                {
                                    Ok(r) => r,
                                    Err(err) => {
                                        tracker.finish_active(StepStatus::Failed, None);
                                        return Err(format!(
                                            "upgrade sync applied, but applying slot via live supervisor failed: {err}"
                                        ));
                                    }
                                };
                                if !resp.ok {
                                    let err = resp.error.unwrap_or_else(|| match resp.update_outcome {
                                        Some(SelfUpdateOutcome::RolledBack {
                                            failed_slot,
                                            restored_slot,
                                            reason,
                                            ..
                                        }) => format!(
                                            "rolled back slot '{failed_slot}' to '{restored_slot}': {reason}"
                                        ),
                                        _ => "supervisor apply_update failed".into(),
                                    });
                                    tracker.finish_active(StepStatus::Failed, None);
                                    return Err(format!(
                                        "upgrade sync applied, but applying slot via live supervisor failed: {err}"
                                    ));
                                }
                                if let Err(err) = sync_cli_binary_to_current_slot(layout, cfg_path) {
                                    tracker.finish_active(StepStatus::Failed, None);
                                    return Err(err);
                                }
                                synced_slot = Some(resp.active_slot.unwrap_or(slot_id));
                                report.reloaded = true;
                                reload_status = UpgradeReloadStatus::Reloaded;
                                tracker.finish_active(StepStatus::Ok, None);
                            } else {
                                match sync_active_slot_from_binary(
                                    layout,
                                    updated_bin,
                                    report.new_rev.as_deref(),
                                    cfg.retain_slots,
                                ) {
                                    Ok(slot) => {
                                        synced_slot = slot;
                                        tracker.finish_active(
                                            StepStatus::Ok,
                                            Some("Synced active slot"),
                                        );
                                    }
                                    Err(err) => {
                                        tracker.finish_active(StepStatus::Failed, None);
                                        return Err(err);
                                    }
                                }
                            }
                        } else {
                            tracker.finish_active(StepStatus::Ok, Some("Active slot already current"));
                        }
                    }
                }
            }
        }
    }
    if report.changed
        && !report.deferred_busy
        && !as_json
        && !probed_supervisor
        && reload_status == UpgradeReloadStatus::NotRunning
    {
        if let Some(ref layout) = resolved_layout {
            if layout.supervise_sock.exists()
                && send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
                    .await
                    .is_ok_and(|r| r.ok)
            {
                reload_status = UpgradeReloadStatus::RestartRequired;
            }
        }
    }
    tracker.shutdown();
    let steps = tracker.steps();
    let total_elapsed = started.elapsed();
    let total_elapsed_ms = duration_to_ms(total_elapsed);
    if as_json {
        let mut val = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        if let (Some(slot), Some(obj)) = (&synced_slot, val.as_object_mut()) {
            obj.insert("slot_synced".into(), json!(slot));
        }
        attach_timing_json(&mut val, &steps, total_elapsed_ms);
        super::style::print_json(&val)?;
    } else if !report.changed {
        if let Some(ref slot) = synced_slot {
            let state = match reload_status {
                UpgradeReloadStatus::Reloaded => "reloaded",
                UpgradeReloadStatus::RestartRequired => "restart required",
                UpgradeReloadStatus::NotRunning => "not running",
            };
            println!(
                "{}",
                super::style::Theme::stdout()
                    .ok_line(&format!("upgrade sync: synced active slot {slot} ({state})"))
            );
        } else {
            println!("{}", super::style::Theme::stdout().ok_line("upgrade sync: up-to-date"));
        }
    } else if report.deferred_busy {
        let t = super::style::Theme::stdout();
        println!(
            "{}",
            t.warn_line(&format!(
                "upgrade sync: deferred (busy agents: {})",
                report.busy_agents.join(", ")
            ))
        );
    } else {
        let t = Theme::stdout();
        let rev = report.new_rev.as_deref().unwrap_or("unknown");
        let from_rev = report
            .candidate
            .as_ref()
            .and_then(|c| c.current_rev.as_deref())
            .unwrap_or_else(|| crate::build_version());
        if t.is_human() {
            let g = t.glyphs();
            let rev_display = match report.candidate.as_ref().and_then(|c| c.current_rev.as_deref())
            {
                Some(cur) => format_version_transition(t, cur, rev),
                None => t.code(short_rev_label(rev)),
            };
            let reload_label = match reload_status {
                UpgradeReloadStatus::Reloaded => t.ok("reloaded"),
                UpgradeReloadStatus::RestartRequired => t.warn("restart required"),
                UpgradeReloadStatus::NotRunning => t.dim("not running"),
            };
            println!(
                "{}",
                t.ok_line(&format!(
                    "{} {rev_display} {} {reload_label} {} {}",
                    t.bold("upgrade sync: applied"),
                    t.dim(g.dot),
                    t.dim(g.dot),
                    t.dim(&format!("in {}", format_step_duration(total_elapsed)))
                ))
            );
        } else {
            println!(
                "upgrade sync: applied rev={rev} reloaded={}",
                reload_status == UpgradeReloadStatus::Reloaded
            );
        }
        let binary_size_bytes = match &cfg.updater {
            Some(UpdaterConfig::SourceBuild { reload_target: Some(p), .. }) => {
                read_binary_size_bytes(p)
            }
            _ => None,
        }
        .or_else(|| sync_target_bin.as_deref().and_then(read_binary_size_bytes));
        let mode = if cfg.channel == "head" {
            "source (--head)".to_string()
        } else if updater_kind == "source_build" {
            "source (sync)".to_string()
        } else {
            updater_kind
        };
        let summary = UpgradeSummary {
            from_rev: from_rev.to_string(),
            to_rev: rev.to_string(),
            mode,
            profile: build_profile,
            steps,
            total_elapsed_ms,
            binary_size_bytes,
            reload_status,
        };
        println!("{}", format_upgrade_summary(t, &summary));
    }
    Ok(())
}

async fn run_upgrade_status(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    data_dir: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir, None)?;
    let live_status = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
        .await
        .ok()
        .filter(|r| r.ok);
    let store_url = live_status.as_ref().and_then(|r| r.store_url.as_deref());
    let snap =
        build_upgrade_status_snapshot(&layout, store_url, None, live_status.is_some()).await?;
    if as_json {
        super::style::print_json(&snap)?;
    } else {
        let t = super::style::Theme::stdout();
        if t.is_human() {
            let g = t.glyphs();
            let slot_fmt = |s: Option<&str>| match s {
                Some(v) => t.code(v),
                None => t.dim("none"),
            };
            let sup = if snap.supervisor_live {
                format!("{} {}", t.ok(g.ok), t.ok("live"))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim("offline"))
            };
            let sync = if snap.head_sync_busy {
                format!("{} {}", t.warn(g.warn), t.warn("busy"))
            } else {
                t.dim("idle")
            };
            let mut rows = vec![
                ("Current", slot_fmt(snap.current_slot.as_deref())),
                ("LKG", slot_fmt(snap.lkg_slot.as_deref())),
                ("Previous", slot_fmt(snap.lkg_prev_slot.as_deref())),
                ("Supervisor", sup),
                ("Head sync", sync),
            ];
            if !snap.quarantined_slots.is_empty() {
                rows.push(("Quarantined", t.warn(&snap.quarantined_slots.join(", "))));
            }
            println!("{}", t.card("upgrade status", None, &rows));
        } else {
            println!(
                "upgrade status: current={} lkg={} lkg.prev={} supervisor_live={} head_sync_busy={}",
                snap.current_slot.as_deref().unwrap_or("none"),
                snap.lkg_slot.as_deref().unwrap_or("none"),
                snap.lkg_prev_slot.as_deref().unwrap_or("none"),
                snap.supervisor_live,
                snap.head_sync_busy
            );
            if !snap.quarantined_slots.is_empty() {
                println!("quarantined slots: {}", snap.quarantined_slots.join(", "));
            }
        }
    }
    Ok(())
}

async fn run_upgrade_stage(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt_json: bool,
    cmd: &UpgradeCommand,
) -> Result<(), String> {
    let UpgradeCommand::Stage {
        data_dir,
        slot,
        bin,
        ui_dir,
        repo,
        target_rev,
        expected_version,
        skip_frontend,
        skip_canary_http,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Stage".into());
    };
    let as_json = fmt_json;
    let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir.as_deref(), None)?;
    let cfg = load_effective_upgrade_config(cfg_path, &layout)?;
    let source = resolve_cli_candidate_source(
        &cfg,
        CandidateSourceInput {
            staging_dir: None,
            bin_path: bin.clone(),
            ui_dir: ui_dir.clone(),
            repo_dir: repo.clone(),
            target_rev: target_rev.clone(),
            skip_frontend: *skip_frontend,
        },
        as_json,
    )?;
    let live_status = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
        .await
        .ok()
        .filter(|r| r.ok);
    let store_url = live_status.as_ref().and_then(|r| r.store_url.clone());

    let run_id = format!("stage-{}", now_epoch_ms());
    let slot_id = slot.clone().unwrap_or_else(|| format!("slot-{}", now_epoch_ms()));
    let guard = SelfUpdateLeaseGuard::acquire(
        &layout,
        &run_id,
        store_url.as_deref(),
        None,
        DEFAULT_SELF_UPDATE_LEASE_TTL_MS,
        DEFAULT_LEASE_RENEW_INTERVAL,
    )
    .await?;

    let started = Instant::now();
    let tracker = Arc::new(StepTracker::new_stderr(as_json));
    let color = should_color_upgrade(as_json, tracker.theme());
    let (tx, log_task) = spawn_stage_log_printer(Arc::clone(&tracker));
    let stage_res = run_with_ctrl_c(&tracker, async {
        let staged = stage_candidate_into_slot_timed(
            &layout,
            &run_id,
            &slot_id,
            &source,
            DEFAULT_BUILD_TIMEOUT,
            color,
            Some(&tx),
        )
        .await?;
        let staging_dir = staged.staging_dir;
        let mut steps = staged.steps;
        let emitter = StepEmitter { tx: Some(&tx), run_id: &run_id, slot_id: &slot_id };
        let canary_started =
            emitter.start(UpdateStageKind::Canary, "canary", "Verifying candidate canary");
        match verify_staged_slot_canary(
            &layout,
            &staging_dir,
            &run_id,
            &slot_id,
            CanaryCheckOpts {
                expected_version: expected_version.as_deref(),
                expected_sha256: None,
                canary_timeout: DEFAULT_CANARY_TIMEOUT,
                skip_canary_http: *skip_canary_http,
            },
            Some(&tx),
        )
        .await
        {
            Ok(rep) => {
                steps.push(emitter.finish(
                    UpdateStageKind::Canary,
                    "canary",
                    "Verified candidate canary",
                    canary_started,
                    StepStatus::Ok,
                ));
                Ok((rep, steps))
            }
            Err(e) => {
                let _ = emitter.finish(
                    UpdateStageKind::Canary,
                    "canary",
                    "Verifying candidate canary",
                    canary_started,
                    StepStatus::Failed,
                );
                cleanup_staging_slot_dir(&staging_dir);
                Err(e)
            }
        }
    })
    .await;
    drop(tx);
    if tracker.is_stopped() {
        log_task.abort();
        cleanup_staging_slot_dir(&layout.slots_dir.join(format!("staging-{run_id}")));
    }
    let _ = log_task.await;
    if stage_res.is_err() {
        tracker.finish_active(StepStatus::Failed, None);
    }
    tracker.shutdown();
    let _ = guard.release(&layout, store_url.as_deref(), None).await;

    let (report, steps) = stage_res?;
    let total_elapsed = started.elapsed();
    if as_json {
        let mut val = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        attach_timing_json(&mut val, &steps, duration_to_ms(total_elapsed));
        super::style::print_json(&val)?;
    } else {
        let t = super::style::Theme::stdout();
        let sha = if t.is_human() {
            super::style::short_sha(&report.bin_sha256)
        } else {
            report.bin_sha256.as_str()
        };
        let elapsed = if t.is_human() {
            format!(" {}", t.dim(&format!("in {}", format_step_duration(total_elapsed))))
        } else {
            String::new()
        };
        println!(
            "{}",
            t.ok_line(&format!(
                "staged slot={} dir={} sha256={} canary_passed={}{elapsed}",
                t.code(&report.slot_id),
                t.accent(&report.staging_dir.display().to_string()),
                t.dim(sha),
                report.canary_passed
            ))
        );
    }
    Ok(())
}

struct ApplyRunContext<'a> {
    started: Instant,
    tracker: Arc<StepTracker>,
    mode_override: Option<String>,
    supervisor_in_flight: &'a mut bool,
}

fn describe_apply_mode(
    cfg: &UpgradeConfig,
    source: &CandidateSource,
    mode_override: Option<String>,
) -> String {
    if let Some(mode) = mode_override {
        return mode;
    }
    match source {
        CandidateSource::ReleaseArtifact { .. } => "prebuilt release".to_string(),
        CandidateSource::SourceBuild { .. } if cfg.channel == "head" => {
            "source (--head)".to_string()
        }
        CandidateSource::SourceBuild { .. } => "source (--repo)".to_string(),
        CandidateSource::StagedBinary { .. } => "prebuilt binary".to_string(),
        CandidateSource::PreStagedDir { .. } => "staged slot".to_string(),
    }
}

fn resolve_slot_target_rev(
    layout: &SuperviseLayout,
    slot_id: &str,
    target_rev: Option<&str>,
) -> String {
    if let Some(rev) = target_rev.filter(|r| !r.trim().is_empty()) {
        return rev.to_string();
    }
    if let Ok(Some(manifest)) = read_slot_manifest(&layout.slots_dir.join(slot_id)) {
        if let Some(rev) = manifest.version.or(manifest.git_sha) {
            if !rev.trim().is_empty() {
                return rev;
            }
        }
    }
    slot_id.to_string()
}

fn merge_apply_steps(
    mut prior: Vec<StepTiming>,
    outcome_steps: &[StepTiming],
    fallback: Option<StepTiming>,
    cli_sync_ms: u64,
) -> Vec<StepTiming> {
    if !outcome_steps.is_empty() {
        prior.extend_from_slice(outcome_steps);
        if cli_sync_ms > 0 {
            if let Some(last) = prior.iter_mut().rev().find(|s| s.name == "install/reload") {
                last.elapsed_ms = last.elapsed_ms.saturating_add(cli_sync_ms);
            }
        }
    } else if let Some(step) = fallback {
        prior.push(step);
    }
    prior
}

async fn run_upgrade_apply(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt_json: bool,
    cmd: &UpgradeCommand,
) -> Result<(), String> {
    let mut supervisor_in_flight = false;
    let ctx = ApplyRunContext {
        started: Instant::now(),
        tracker: Arc::new(StepTracker::new_stderr(fmt_json)),
        mode_override: None,
        supervisor_in_flight: &mut supervisor_in_flight,
    };
    run_upgrade_apply_with_ctx(cfg_path, store_path, fmt_json, cmd, ctx).await
}

async fn run_upgrade_apply_with_ctx(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt_json: bool,
    cmd: &UpgradeCommand,
    ctx: ApplyRunContext<'_>,
) -> Result<(), String> {
    let UpgradeCommand::Apply {
        data_dir,
        slot,
        staging_dir,
        bin,
        ui_dir,
        repo,
        target_rev,
        expected_version,
        soak_secs,
        force,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Apply".into());
    };
    let ApplyRunContext { started, tracker, mode_override, supervisor_in_flight } = ctx;
    let prior_steps = tracker.steps();
    let as_json = fmt_json;
    let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir.as_deref(), None)?;
    let cfg = load_effective_upgrade_config(cfg_path, &layout)?;
    let source = resolve_cli_candidate_source(
        &cfg,
        CandidateSourceInput {
            staging_dir: staging_dir.clone(),
            bin_path: bin.clone(),
            ui_dir: ui_dir.clone(),
            repo_dir: repo.clone(),
            target_rev: target_rev.clone(),
            skip_frontend: false,
        },
        as_json,
    )?;
    let mode = describe_apply_mode(&cfg, &source, mode_override);
    if let Ok(st) = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status).await {
        if st.ok {
            let req = SuperviseRequest::ApplyUpdate {
                slot_id: slot.clone(),
                staging_dir: staging_dir.clone(),
                bin_path: bin.clone(),
                ui_dir: ui_dir.clone(),
                repo_dir: repo.clone(),
                target_rev: target_rev.clone(),
                expected_version: expected_version.clone(),
                soak_secs: *soak_secs,
                force: *force,
            };
            tracker.begin(
                "install/reload",
                "Applying update via live supervisor",
                "Applied update and reloaded server",
            );
            let resp = match run_with_ctrl_c(
                &tracker,
                send_supervise_request(&layout.supervise_sock, &req),
            )
            .await
            {
                Ok(r) => r,
                Err(err) => {
                    if tracker.is_stopped() {
                        *supervisor_in_flight = true;
                        return Err(
                            "upgrade interrupted; the live supervisor update may still be running (check `imp upgrade --status`)"
                                .to_string(),
                        );
                    }
                    tracker.finish_active(StepStatus::Failed, None);
                    return Err(err);
                }
            };
            let (cli_sync, cli_sync_ms) = if resp.ok {
                let sync_started = Instant::now();
                match sync_cli_binary_to_current_slot(&layout, cfg_path) {
                    Ok(sync) => (Some(sync), duration_to_ms(sync_started.elapsed())),
                    Err(err) => {
                        tracker.finish_active(StepStatus::Failed, None);
                        return Err(err);
                    }
                }
            } else {
                (None, 0)
            };
            let fallback_step = tracker.finish_active(
                if resp.ok { StepStatus::Ok } else { StepStatus::Failed },
                None,
            );
            tracker.shutdown();
            let outcome_steps =
                resp.update_outcome.as_ref().map_or(&[][..], SelfUpdateOutcome::steps);
            let steps = merge_apply_steps(prior_steps, outcome_steps, fallback_step, cli_sync_ms);
            let total_elapsed_ms = duration_to_ms(started.elapsed());
            if as_json {
                let mut val = serde_json::to_value(&resp).map_err(|e| e.to_string())?;
                if let Some(obj) = val.as_object_mut() {
                    if resp.ok {
                        obj.insert(
                            "canary_passed".into(),
                            json!(resp.canary_passed.unwrap_or(true)),
                        );
                    }
                    if let Some(ref sync) = cli_sync {
                        obj.insert("cli_sync".into(), json!(sync));
                    }
                }
                attach_timing_json(&mut val, &steps, total_elapsed_ms);
                super::style::print_json(&val)?;
            }
            if !resp.ok {
                if let Some(SelfUpdateOutcome::RolledBack {
                    failed_slot,
                    restored_slot,
                    reason,
                    ..
                }) = resp.update_outcome
                {
                    return Err(format!(
                        "upgrade apply rolled back slot '{failed_slot}' to '{restored_slot}': {reason}"
                    ));
                }
                return Err(resp.error.unwrap_or_else(|| "supervisor apply_update failed".into()));
            }
            if let Some(ref sync) = cli_sync {
                emit_cli_sync_notice(sync, as_json);
            }
            if !as_json {
                let t = super::style::Theme::stdout();
                let active = resp.active_slot.as_deref().unwrap_or("unknown");
                println!("{}", t.ok_line(&format!("upgrade apply: active_slot={}", t.code(active))));
                let profile = resp
                    .update_outcome
                    .as_ref()
                    .and_then(SelfUpdateOutcome::build_profile)
                    .map(str::to_string);
                let summary = UpgradeSummary {
                    from_rev: crate::build_version().to_string(),
                    to_rev: resolve_slot_target_rev(&layout, active, target_rev.as_deref()),
                    mode,
                    profile,
                    steps,
                    total_elapsed_ms,
                    binary_size_bytes: read_binary_size_bytes(
                        &layout.current_slot_link().join("bin/imp"),
                    ),
                    reload_status: UpgradeReloadStatus::Reloaded,
                };
                println!("{}", format_upgrade_summary(t, &summary));
            }
            return Ok(());
        }
    }

    let mut opts = SelfUpdateOpts::new(source);
    opts.slot_id = slot.clone();
    opts.expected_version = expected_version.clone();
    opts.force_quarantined = *force;
    opts.allow_source_build = Some(cfg.allow_source_build && !cfg.is_release_artifact_mode());
    opts.retain_slots = Some(cfg.retain_slots);
    opts.pre_migrate_backup = Some(cfg.pre_migrate_backup);
    opts.color_output = should_color_upgrade(as_json, tracker.theme());
    if let Some(secs) = soak_secs {
        opts.soak_duration = std::time::Duration::from_secs(*secs);
    }

    let (tx, log_task) = spawn_stage_log_printer(Arc::clone(&tracker));
    let outcome = run_with_ctrl_c(
        &tracker,
        run_standalone_self_update(&layout, opts, false, Some(&tx)),
    )
    .await;
    drop(tx);
    if tracker.is_stopped() {
        log_task.abort();
    }
    let _ = log_task.await;
    if outcome.is_err() {
        tracker.finish_active(StepStatus::Failed, None);
    }
    tracker.shutdown();
    let outcome = outcome?;
    let (cli_sync, cli_sync_ms) = if matches!(outcome, SelfUpdateOutcome::Applied { .. }) {
        let sync_started = Instant::now();
        let sync = sync_cli_binary_to_current_slot(&layout, cfg_path)?;
        (Some(sync), duration_to_ms(sync_started.elapsed()))
    } else {
        (None, 0)
    };
    let steps = merge_apply_steps(prior_steps, outcome.steps(), None, cli_sync_ms);
    let total_elapsed = started.elapsed();
    let total_elapsed_ms = duration_to_ms(total_elapsed);

    if as_json {
        let mut val = serde_json::to_value(&outcome).map_err(|e| e.to_string())?;
        if let Some(obj) = val.as_object_mut() {
            if matches!(outcome, SelfUpdateOutcome::Applied { .. }) {
                obj.insert("ok".into(), json!(true));
                obj.insert("canary_passed".into(), json!(true));
            }
            if let Some(ref sync) = cli_sync {
                obj.insert("cli_sync".into(), json!(sync));
            }
        }
        attach_timing_json(&mut val, &steps, total_elapsed_ms);
        super::style::print_json(&val)?;
    }
    match outcome {
        SelfUpdateOutcome::Applied { new_slot, build_profile, .. } => {
            if let Some(ref sync) = cli_sync {
                emit_cli_sync_notice(sync, as_json);
            }
            if !as_json {
                let t = Theme::stdout();
                let suffix = if t.is_human() {
                    let rev_part = target_rev.as_deref().map_or_else(String::new, |rev| {
                        format!(
                            " {} {}",
                            t.dim(t.glyphs().dot),
                            format_version_transition(t, crate::build_version(), rev)
                        )
                    });
                    format!(
                        "{rev_part} {}",
                        t.dim(&format!("in {}", format_step_duration(total_elapsed)))
                    )
                } else {
                    String::new()
                };
                println!(
                    "{}",
                    t.ok_line(&format!(
                        "upgrade apply: applied slot={}{suffix}",
                        t.code(&new_slot)
                    ))
                );
                let summary = UpgradeSummary {
                    from_rev: crate::build_version().to_string(),
                    to_rev: resolve_slot_target_rev(&layout, &new_slot, target_rev.as_deref()),
                    mode,
                    profile: build_profile,
                    steps,
                    total_elapsed_ms,
                    binary_size_bytes: read_binary_size_bytes(
                        &layout.current_slot_link().join("bin/imp"),
                    ),
                    reload_status: UpgradeReloadStatus::NotRunning,
                };
                println!("{}", format_upgrade_summary(t, &summary));
            }
            Ok(())
        }
        SelfUpdateOutcome::RolledBack { failed_slot, restored_slot, reason, .. } => Err(format!(
            "upgrade apply rolled back slot '{failed_slot}' to '{restored_slot}': {reason}"
        )),
    }
}

async fn run_upgrade_rollback(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt_json: bool,
    cmd: &UpgradeCommand,
) -> Result<(), String> {
    let UpgradeCommand::Rollback {
        bin_dir,
        binaries,
        data_dir,
        slot,
        reason,
        dry_run,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Rollback".into());
    };
    let as_json = fmt_json;
    let dry_run = *dry_run;
    if let Some(dir) = bin_dir.as_deref() {
        let names: Vec<String> = if binaries.is_empty() {
            std::fs::read_dir(dir)
                .map_err(|e| format!("failed reading {}: {e}", dir.display()))?
                .flatten()
                .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".prev").map(str::to_string))
                .collect()
        } else {
            binaries.to_vec()
        };
        let restored = rollback_binaries(dir, &names, dry_run)?;
        if as_json {
            super::style::print_json(&json!({ "dry_run": dry_run, "restored": restored }))?;
        } else {
            let t = super::style::Theme::stdout();
            let prefix = if dry_run { format!("{} ", t.warn("[dry-run]")) } else { String::new() };
            println!(
                "{}",
                t.ok_line(&format!(
                    "{prefix}rollback: restored {} binary(ies) in {}",
                    t.bold(&restored.len().to_string()),
                    t.accent(&dir.display().to_string())
                ))
            );
        }
        return Ok(());
    }

    let layout = SuperviseLayout::resolve(cfg_path, store_path, data_dir.as_deref(), None)?;
    if dry_run {
        let current = read_slot_symlink(&layout.current_slot_link())?;
        let lkg = read_slot_symlink(&layout.lkg_slot_link())?;
        if as_json {
            super::style::print_json(&json!({
                "dry_run": true,
                "current_slot": current,
                "lkg_slot": lkg,
            }))?;
        } else {
            let t = super::style::Theme::stdout();
            println!(
                "{} slot rollback: current={} -> lkg={}",
                t.warn("[dry-run]"),
                t.code(current.as_deref().unwrap_or("none")),
                t.code(lkg.as_deref().unwrap_or("none"))
            );
        }
        return Ok(());
    }

    let rep = rollback_to_lkg(
        &layout,
        slot.as_deref(),
        reason.as_deref().unwrap_or("manual imp upgrade rollback"),
    )?;
    // Reload the live triad regardless of whether CLI symlink sync fails, so `slots/current`
    // and the running triad never stay split-brained after `rollback_to_lkg` already swapped.
    let cli_sync_res = sync_cli_binary_to_current_slot(&layout, cfg_path);
    let LiveReloadOutcome {
        live: supervisor_live,
        reloaded: supervisor_reloaded,
        restart_required: supervisor_restart_required,
        active_slot,
        error: reload_err,
    } = reload_live_supervisor_if_running(&layout, as_json).await;
    if as_json {
        let mut val = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("supervisor_live".into(), json!(supervisor_live));
            obj.insert("supervisor_reloaded".into(), json!(supervisor_reloaded));
            obj.insert(
                "supervisor_restart_required".into(),
                json!(supervisor_restart_required),
            );
            if let Some(ref active) = active_slot {
                obj.insert("active_slot".into(), json!(active));
            }
            if let Some(ref err) = reload_err {
                obj.insert("reload_error".into(), json!(err));
            }
            match &cli_sync_res {
                Ok(cli_sync) => {
                    obj.insert("cli_sync".into(), json!(cli_sync));
                }
                Err(err) => {
                    obj.insert("cli_sync_error".into(), json!(err));
                }
            }
        }
        super::style::print_json(&val)?;
    } else {
        let t = super::style::Theme::stdout();
        let reload_suffix = if supervisor_reloaded { " (live triad reloaded)" } else { "" };
        println!(
            "{}",
            t.ok_line(&format!(
                "rollback: restored slots/current -> {} (quarantined={}){reload_suffix}",
                t.code(&rep.restored_slot),
                t.dim(rep.quarantined_slot.as_deref().unwrap_or("none"))
            ))
        );
        if let Ok(ref cli_sync) = cli_sync_res {
            emit_cli_sync_notice(cli_sync, false);
        }
        if supervisor_restart_required && reload_err.is_none() {
            println!(
                "{}",
                t.warn_line("note: supervisor predates live reload; restart `imp up` to switch live triad processes onto restored slots/lkg")
            );
        }
    }
    match (reload_err, cli_sync_res.err()) {
        (Some(re), Some(se)) => Err(format!(
            "rolled back slots/current -> '{}', but reloading live triad failed ({re}) and syncing CLI binary failed ({se})",
            rep.restored_slot
        )),
        (Some(re), None) => Err(format!(
            "rolled back slots/current -> '{}', but reloading live triad failed: {re}",
            rep.restored_slot
        )),
        (None, Some(se)) => Err(format!(
            "rolled back slots/current -> '{}', but syncing CLI binary failed: {se}",
            rep.restored_slot
        )),
        (None, None) => Ok(()),
    }
}

pub async fn run_upgrade_args(
    args: &UpgradeArgs,
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let effective_fmt = fmt;
    if let Some(ref sub) = args.command {
        return run_upgrade_command(sub, cfg_path, store_path, effective_fmt).await;
    }
    let as_json = effective_fmt == OutputFormat::Json;
    if args.check {
        return run_upgrade_check(cfg_path, store_path, args.data_dir.as_deref(), as_json).await;
    }
    if args.status {
        return run_upgrade_status(cfg_path, store_path, args.data_dir.as_deref(), as_json).await;
    }
    if args.rollback {
        let rb = UpgradeCommand::Rollback {
            bin_dir: None,
            binaries: Vec::new(),
            data_dir: args.data_dir.clone(),
            slot: args.slot.clone(),
            reason: args.reason.clone(),
            dry_run: args.dry_run,
        };
        return run_upgrade_rollback(cfg_path, store_path, as_json, &rb).await;
    }
    if args.bin.is_some() || args.repo.is_some() {
        if args.dry_run {
            let source_kind = if args.bin.is_some() { "binary" } else { "repo" };
            let source_path = args.bin.as_deref().or(args.repo.as_deref());
            if as_json {
                super::style::print_json(&json!({
                    "ok": true,
                    "dry_run": true,
                    "source": source_kind,
                    "path": source_path,
                    "slot": args.slot,
                    "target_rev": args.version,
                }))?;
            } else {
                let t = super::style::Theme::stdout();
                println!(
                    "{} upgrade from {source_kind} {}",
                    t.warn("[dry-run]"),
                    source_path.map(|p| p.display().to_string()).unwrap_or_default()
                );
            }
            return Ok(());
        }
        let apply = UpgradeCommand::Apply {
            data_dir: args.data_dir.clone(),
            slot: args.slot.clone(),
            staging_dir: None,
            bin: args.bin.clone(),
            ui_dir: args.ui_dir.clone(),
            repo: args.repo.clone(),
            target_rev: args.version.clone(),
            expected_version: args.expected_version.clone(),
            soak_secs: args.soak_secs,
            force: args.force,
        };
        return run_upgrade_apply(cfg_path, store_path, as_json, &apply).await;
    }

    let layout = SuperviseLayout::resolve(cfg_path, store_path, args.data_dir.as_deref(), None)?;
    let cfg = load_effective_upgrade_config(cfg_path, &layout)?;
    let env_base = env_release_base_url();
    let has_custom_updater = cfg.updater.is_some() || cfg.apply_cmd.is_some();
    if cfg.is_release_artifact_mode()
        || (!has_custom_updater
            && (env_base.is_some()
                || args.version.is_some()
                || is_release_channel_without_custom_updater(&cfg)))
    {
        if !cfg.enabled && !args.force {
            return Err(
                "no [upgrade] pipeline configured (or [upgrade].enabled = false); pass --force to override"
                    .into(),
            );
        }
        return run_upgrade_release_channel(
            &cfg,
            &layout,
            env_base.as_deref(),
            ReleaseUpgradeOpts {
                cfg_path,
                store_path,
                data_dir: args.data_dir.as_deref(),
                version: args.version.as_deref(),
                slot: args.slot.as_deref(),
                expected_version: args.expected_version.as_deref(),
                soak_secs: args.soak_secs,
                force: args.force,
                dry_run: args.dry_run,
                as_json,
            },
        )
        .await;
    }

    if has_custom_updater && args.version.is_some() {
        return Err(
            "--version is not supported with a custom [upgrade] updater or apply_cmd".into(),
        );
    }

    run_upgrade_sync(
        cfg_path,
        store_path,
        args.data_dir.as_deref(),
        args.dry_run,
        args.force,
        as_json,
    )
    .await
}

pub async fn run_upgrade_command(
    cmd: &UpgradeCommand,
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let fmt_json = fmt == OutputFormat::Json;
    match cmd {
        UpgradeCommand::Check => {
            run_upgrade_check(cfg_path, store_path, None, fmt_json).await
        }
        UpgradeCommand::Sync { dry_run, force } => {
            run_upgrade_sync(cfg_path, store_path, None, *dry_run, *force, fmt_json).await
        }
        UpgradeCommand::Status { data_dir } => {
            run_upgrade_status(cfg_path, store_path, data_dir.as_deref(), fmt_json).await
        }
        UpgradeCommand::Stage { .. } => {
            run_upgrade_stage(cfg_path, store_path, fmt_json, cmd).await
        }
        UpgradeCommand::Apply { .. } => {
            run_upgrade_apply(cfg_path, store_path, fmt_json, cmd).await
        }
        UpgradeCommand::Rollback { .. } => {
            run_upgrade_rollback(cfg_path, store_path, fmt_json, cmd).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::OutputMode;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl SharedBuf {
        fn text(&self) -> String {
            String::from_utf8_lossy(&lock_or_recover(&self.0)).into_owned()
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            lock_or_recover(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn format_step_duration_and_binary_size_handle_rollover() {
        assert_eq!(format_step_duration(Duration::ZERO), "0.0s");
        assert_eq!(format_step_duration(Duration::from_millis(400)), "0.4s");
        assert_eq!(format_step_duration(Duration::from_millis(12_340)), "12.3s");
        assert_eq!(format_step_duration(Duration::from_millis(59_940)), "59.9s");
        assert_eq!(format_step_duration(Duration::from_millis(59_960)), "1m 00.0s");
        assert_eq!(format_step_duration(Duration::from_millis(65_300)), "1m 05.3s");
        assert_eq!(format_step_duration(Duration::from_millis(74_200)), "1m 14.2s");
        assert_eq!(format_step_duration(Duration::from_millis(3_599_960)), "1h 00m 00.0s");
        assert_eq!(format_step_duration(Duration::from_millis(3_725_400)), "1h 02m 05.4s");

        assert_eq!(format_binary_size(0), "0 B");
        assert_eq!(format_binary_size(999), "999 B");
        assert_eq!(format_binary_size(1_000), "1.0 KB");
        assert_eq!(format_binary_size(999_949), "999.9 KB");
        assert_eq!(format_binary_size(999_950), "1.0 MB");
        assert_eq!(format_binary_size(28_400_000), "28.4 MB");
        assert_eq!(format_binary_size(999_950_000), "1.0 GB");
        assert!(format_binary_size(u64::MAX).ends_with(" GB"));
    }

    #[test]
    fn resolve_step_output_mode_gates_tty_strictly() {
        let tty_human = Theme::new(OutputMode::Human, true, 80, true);
        let pipe_forced = Theme::new(OutputMode::Human, true, 80, false);
        let tty_plain = Theme::new(OutputMode::Plain, true, 80, true);
        let tty_agent = Theme::new(OutputMode::Agent, true, 80, true);

        assert_eq!(resolve_step_output_mode(false, tty_human, false), StepOutputMode::Tty);
        assert_eq!(resolve_step_output_mode(false, tty_human, true), StepOutputMode::Plain);
        assert_eq!(resolve_step_output_mode(false, pipe_forced, false), StepOutputMode::Plain);
        assert_eq!(resolve_step_output_mode(false, tty_plain, false), StepOutputMode::Plain);
        assert_eq!(resolve_step_output_mode(false, tty_agent, false), StepOutputMode::Plain);
        assert_eq!(resolve_step_output_mode(true, tty_human, false), StepOutputMode::Silent);
    }

    #[test]
    fn step_tracker_tty_ticks_interleaves_and_cleans_up_on_ok_fail_cancel_and_drop() {
        let theme = Theme::new(OutputMode::Human, true, 80, true);
        let buf = SharedBuf::default();
        let tracker = StepTracker::with_writer(
            theme,
            StepOutputMode::Tty,
            Box::new(buf.clone()),
            Duration::from_millis(10),
        );

        tracker.begin(
            "cargo",
            "Compiling imp (release, opt=1, lto=off)",
            "Compiled imp (release, opt=1, lto=off)",
        );
        assert!(tracker.is_active());
        // Wait for at least one background tick (frame 0 = ⠋, frame 1 = ⠙).
        let deadline = Instant::now() + Duration::from_secs(2);
        while !buf.text().contains('⠙') && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        tracker.log_compile_action("   Compiling impromptu v0.0.1", "impromptu v0.0.1");
        tracker.finish_with_timing(
            StepTiming { name: "cargo".into(), elapsed_ms: 42_300, status: StepStatus::Ok },
            "Compiled imp (release, opt=1, lto=off)",
        );

        tracker.begin("canary", "Verifying candidate canary", "Verified candidate canary");
        let failed = tracker.finish_active(StepStatus::Failed, None).expect("failed step");
        assert_eq!(failed.status, StepStatus::Failed);

        tracker.begin("install/reload", "Installing slot", "Installed slot");
        let cancelled = tracker.cancel().expect("cancelled step");
        assert_eq!(cancelled.status, StepStatus::Cancelled);
        assert!(tracker.is_stopped());
        assert!(!tracker.is_active());
        assert!(lock_or_recover(&tracker.handle).is_none(), "timer thread must be joined");

        let after_cancel = buf.text();
        thread::sleep(Duration::from_millis(40));
        tracker.log_line("late line after cancel");
        assert_eq!(buf.text(), after_cancel, "no bytes may be written after cancel");

        assert!(after_cancel.contains('⠋') && after_cancel.contains('⠙'), "{after_cancel:?}");
        assert!(!after_cancel.contains("\x1b[?25l"), "must never hide cursor");
        assert!(
            after_cancel.contains("\r\x1b[2K   Compiling impromptu v0.0.1  "),
            "log line must clear active spinner first: {after_cancel:?}"
        );
        assert!(after_cancel.contains("[+"), "compile line must carry offset: {after_cancel:?}");
        assert!(after_cancel.contains("impromptu v0.0.1 ("), "{after_cancel:?}");
        assert!(after_cancel.contains("Compiled imp (release, opt=1, lto=off)"), "{after_cancel:?}");
        assert!(after_cancel.contains("(42.3s)"), "{after_cancel:?}");
        assert!(after_cancel.contains("Verifying candidate canary failed"), "{after_cancel:?}");
        assert!(after_cancel.contains("Installing slot cancelled"), "{after_cancel:?}");
        assert!(after_cancel.ends_with('\n'), "{after_cancel:?}");

        let steps = tracker.steps();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].elapsed_ms, 42_300);
        assert_eq!(steps[0].status, StepStatus::Ok);
        assert_eq!(steps[1].status, StepStatus::Failed);
        assert_eq!(steps[2].status, StepStatus::Cancelled);

        // Drop without explicit finish/cancel stops thread and erases the active line cleanly.
        let drop_buf = SharedBuf::default();
        {
            let dropped = StepTracker::with_writer(
                theme,
                StepOutputMode::Tty,
                Box::new(drop_buf.clone()),
                Duration::from_millis(10),
            );
            dropped.begin("fetch", "Fetching source", "Fetched source");
        }
        let after_drop = drop_buf.text();
        assert!(after_drop.ends_with(ANSI_CLEAR_LINE), "{after_drop:?}");
        thread::sleep(Duration::from_millis(30));
        assert_eq!(drop_buf.text(), after_drop);
    }

    #[test]
    fn step_tracker_plain_forced_pipe_and_silent_modes_never_leak_spinners() {
        // Plain non-TTY: zero ANSI, zero \r, zero spinner glyphs, zero thread.
        let plain_buf = SharedBuf::default();
        let plain = StepTracker::with_writer(
            Theme::new(OutputMode::Plain, true, 80, false),
            StepOutputMode::Plain,
            Box::new(plain_buf.clone()),
            Duration::from_millis(10),
        );
        plain.begin("cargo", "Compiling imp", "Compiled imp");
        plain.log_compile_action("[upgrade] Compiling imp v0.0.1", "imp v0.0.1");
        plain.finish_with_timing(
            StepTiming { name: "cargo".into(), elapsed_ms: 400, status: StepStatus::Ok },
            "Compiled imp",
        );
        assert!(lock_or_recover(&plain.handle).is_none());
        let plain_out = plain_buf.text();
        assert!(!plain_out.contains('\r') && !plain_out.contains('\x1b'), "{plain_out:?}");
        assert!(UNICODE_GLYPHS.spinner.iter().all(|f| !plain_out.contains(f)), "{plain_out:?}");
        assert!(plain_out.contains("[upgrade] Compiling imp...\n"), "{plain_out:?}");
        assert!(plain_out.contains("[upgrade] Compiled imp (0.4s)\n"), "{plain_out:?}");

        // FORCE_COLOR=1 on a pipe: still zero \r, zero \x1b[2K, zero spinner glyphs, zero thread.
        let pipe_buf = SharedBuf::default();
        let pipe = StepTracker::with_writer(
            Theme::new(OutputMode::Human, true, 80, false),
            StepOutputMode::Plain,
            Box::new(pipe_buf.clone()),
            Duration::from_millis(10),
        );
        pipe.begin("fetch", "Fetching source", "Fetched source");
        pipe.finish_active(StepStatus::Ok, None);
        assert!(lock_or_recover(&pipe.handle).is_none());
        let pipe_out = pipe_buf.text();
        assert!(!pipe_out.contains('\r') && !pipe_out.contains("\x1b[2K"), "{pipe_out:?}");
        assert!(UNICODE_GLYPHS.spinner.iter().all(|f| !pipe_out.contains(f)), "{pipe_out:?}");

        // Silent (--json / --agent): zero bytes written, timings still captured.
        let silent_buf = SharedBuf::default();
        let silent = StepTracker::with_writer(
            Theme::new(OutputMode::Human, true, 80, true),
            StepOutputMode::Silent,
            Box::new(silent_buf.clone()),
            Duration::from_millis(10),
        );
        silent.begin("fetch", "Fetching source", "Fetched source");
        silent.log_line("should not appear");
        silent.log_compile_action("Compiling imp v0.0.1", "imp v0.0.1");
        silent.finish_active(StepStatus::Ok, None);
        silent.begin("cargo", "Compiling imp", "Compiled imp");
        silent.cancel();
        assert!(lock_or_recover(&silent.handle).is_none());
        assert!(silent_buf.text().is_empty(), "{:?}", silent_buf.text());
        assert_eq!(silent.steps().len(), 2);
        assert_eq!(silent.steps()[0].name, "fetch");
        assert_eq!(silent.steps()[1].status, StepStatus::Cancelled);
    }

    #[test]
    fn format_upgrade_summary_renders_wrapped_card_and_plain_variants() {
        let summary = UpgradeSummary {
            from_rev: "v0.0.1".into(),
            to_rev: "v0.0.2".into(),
            mode: "source (--head)".into(),
            profile: Some(
                "release, opt=1 (deps 2), lto=off, cgu=256, incremental, linker=mold".into(),
            ),
            steps: vec![
                StepTiming { name: "check".into(), elapsed_ms: 400, status: StepStatus::Ok },
                StepTiming { name: "fetch".into(), elapsed_ms: 1_200, status: StepStatus::Ok },
                StepTiming { name: "frontend".into(), elapsed_ms: 4_800, status: StepStatus::Ok },
                StepTiming { name: "cargo".into(), elapsed_ms: 38_600, status: StepStatus::Ok },
                StepTiming { name: "canary".into(), elapsed_ms: 2_100, status: StepStatus::Ok },
                StepTiming { name: "backup".into(), elapsed_ms: 500, status: StepStatus::Ok },
                StepTiming {
                    name: "install/reload".into(),
                    elapsed_ms: 900,
                    status: StepStatus::Ok,
                },
            ],
            total_elapsed_ms: 48_500,
            binary_size_bytes: Some(28_400_000),
            reload_status: UpgradeReloadStatus::Reloaded,
        };

        let card = format_upgrade_summary(Theme::new(OutputMode::Human, true, 80, true), &summary);
        let stripped = strip_ansi_sequences(&card);
        let widths: Vec<usize> = card.lines().map(visible_width).collect();
        assert!(widths.iter().all(|&w| w == widths[0] && w <= 80), "{widths:?}\n{stripped}");
        for expected in [
            "upgrade summary",
            "v0.0.1 → v0.0.2",
            "source (--head)",
            "Profile",
            "linker=mold",
            "check 0.4s",
            "fetch 1.2s",
            "frontend 4.8s",
            "cargo 38.6s",
            "canary 2.1s",
            "backup 0.5s",
            "install/reload 0.9s",
            "48.5s",
            "28.4 MB",
            "Reloaded running server",
        ] {
            assert!(stripped.contains(expected), "missing {expected:?} in:\n{stripped}");
        }

        let mut plain_summary = summary;
        plain_summary.mode = "prebuilt release".into();
        plain_summary.profile = None;
        plain_summary.binary_size_bytes = None;
        plain_summary.reload_status = UpgradeReloadStatus::NotRunning;
        plain_summary.steps = vec![
            StepTiming { name: "fetch".into(), elapsed_ms: 1_200, status: StepStatus::Ok },
            StepTiming {
                name: "install/reload".into(),
                elapsed_ms: 900,
                status: StepStatus::Failed,
            },
        ];
        plain_summary.total_elapsed_ms = 74_200;
        let ascii =
            format_upgrade_summary(Theme::new(OutputMode::Plain, false, 80, false), &plain_summary);
        assert!(!ascii.contains('\x1b') && ascii.is_ascii(), "{ascii:?}");
        assert!(ascii.contains("Version: v0.0.1 -> v0.0.2"), "{ascii}");
        assert!(ascii.contains("Mode: prebuilt release"), "{ascii}");
        assert!(ascii.contains("Phases: fetch 1.2s . install/reload 0.9s (failed)"), "{ascii}");
        assert!(ascii.contains("Total: 1m 14.2s"), "{ascii}");
        assert!(!ascii.contains("Binary:"), "{ascii}");
        assert!(ascii.contains("Reload: Not running - start with imp up"), "{ascii}");
    }

    #[test]
    fn attach_timing_json_and_merge_apply_steps_preserve_compat() {
        let prior = vec![StepTiming {
            name: "fetch".into(),
            elapsed_ms: 1_200,
            status: StepStatus::Ok,
        }];
        let server = vec![
            StepTiming { name: "canary".into(), elapsed_ms: 300, status: StepStatus::Ok },
            StepTiming { name: "install/reload".into(), elapsed_ms: 800, status: StepStatus::Ok },
        ];
        let fallback = StepTiming {
            name: "install/reload".into(),
            elapsed_ms: 1_500,
            status: StepStatus::Ok,
        };
        let merged = merge_apply_steps(prior.clone(), &server, Some(fallback.clone()), 50);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2].elapsed_ms, 850);

        let legacy = merge_apply_steps(prior, &[], Some(fallback), 50);
        assert_eq!(legacy.len(), 2);
        assert_eq!(legacy[1].elapsed_ms, 1_500);

        let mut payload = json!({
            "changed": true,
            "deferred_busy": false,
            "busy_agents": [],
            "new_rev": "v0.0.2",
            "reloaded": true,
        });
        attach_timing_json(&mut payload, &merged, 2_400);
        assert_eq!(payload["changed"], true);
        assert_eq!(payload["new_rev"], "v0.0.2");
        assert_eq!(payload["reloaded"], true);
        assert_eq!(payload["total_elapsed_ms"], 2_400);
        assert_eq!(
            payload["steps"],
            json!([
                { "name": "fetch", "elapsed_ms": 1_200, "status": "ok" },
                { "name": "canary", "elapsed_ms": 300, "status": "ok" },
                { "name": "install/reload", "elapsed_ms": 850, "status": "ok" },
            ])
        );
    }

    #[test]
    fn classify_sync_log_line_tracks_phases_ignores_git_noise_and_redacts_secrets() {
        assert_eq!(
            classify_sync_log_line("[imp-install] Updating managed Impromptu checkout in /x..."),
            SyncLineEvent::BeginFetch
        );
        assert_eq!(classify_sync_log_line("Fetching origin"), SyncLineEvent::None);
        assert_eq!(classify_sync_log_line("Unpacking objects: 100% (4/4)"), SyncLineEvent::None);
        assert_eq!(classify_sync_log_line("Updating 1234567..abcdef0"), SyncLineEvent::BeginFetch);
        assert_eq!(
            classify_sync_log_line("[imp-install] Fetched source (1.2s)"),
            SyncLineEvent::FinishFetch
        );
        assert_eq!(
            classify_sync_log_line("[imp-install] Building frontend..."),
            SyncLineEvent::BeginFrontend
        );
        assert_eq!(
            classify_sync_log_line("[imp-install] Building imp from source (/x)..."),
            SyncLineEvent::BeginCargo
        );
        assert_eq!(
            classify_sync_log_line("   \x1b[1;32mCompiling\x1b[0m impromptu v0.0.2 (/x/imp)"),
            SyncLineEvent::CargoCompile("impromptu v0.0.2".into())
        );
        let redacted = classify_sync_log_line("   Compiling sk-abc123def456 v0.1.0");
        assert!(
            matches!(&redacted, SyncLineEvent::CargoCompile(s) if !s.contains("sk-abc123def456") && s.contains("[REDACTED]")),
            "{redacted:?}"
        );
        assert_eq!(
            classify_sync_log_line("    Finished `release` profile [optimized] target(s) in 4.2s"),
            SyncLineEvent::FinishCargo
        );
        assert_eq!(
            classify_sync_log_line("[imp-install] Installing missing required prerequisites via apt-get: curl"),
            SyncLineEvent::None
        );
        assert_eq!(
            classify_sync_log_line("[imp-install] Installing imp to /opt/bin..."),
            SyncLineEvent::BeginInstall
        );
        assert_eq!(
            classify_sync_log_line("[imp-install] Installed binary (0.2s)"),
            SyncLineEvent::FinishInstall
        );
    }
}

