//! Unified OSS `imp upgrade` CLI (bare `imp upgrade`, `--check`, `--rollback`, `--status`,
//! `--version <TAG>`, `--force`, `--dry-run`, `--data-dir`) plus hidden legacy compatibility
//! subcommands (`check`, `sync`, `stage`, `apply`, `rollback`, `status`).

use crate::cli::style::Theme;
use crate::cli::OutputFormat;
use crate::supervise::{
    build_upgrade_status_snapshot, cleanup_staging_slot_dir, ensure_initial_slot_seeded_from,
    fetch_latest_release_tag_from_base_url, is_slot_quarantined, load_layout_upgrade_config,
    normalize_release_tag, now_epoch_ms, read_slot_symlink, resolve_candidate_source_for_config,
    resolve_cli_sync_target, resolve_fast_cargo_build_async, rollback_to_lkg,
    run_standalone_self_update, scrub_update_log_line_ansi, send_supervise_request,
    stage_candidate_into_slot_with_color, stage_release_channel_archive, strip_ansi_sequences,
    sync_cli_binary_to_current_slot, verify_staged_slot_canary, CanaryCheckOpts, CandidateSource,
    CandidateSourceInput, CliBinSyncReport, CliBinSyncStatus, FastCargoBuild,
    ReleaseChannelDownloadSpec, SelfUpdateLeaseGuard, SelfUpdateOpts, SelfUpdateOutcome,
    SuperviseLayout, SuperviseRequest, UpdateStageEvent, UpdateStageKind, DEFAULT_BUILD_TIMEOUT,
    DEFAULT_CANARY_TIMEOUT, DEFAULT_LEASE_RENEW_INTERVAL, DEFAULT_SELF_UPDATE_LEASE_TTL_MS,
    ENV_IMP_INSTALL_DIR, ENV_IMP_RELEASE_BASE_URL, INITIAL_SLOT_ID,
};
use clap::{Args, Subcommand};
use impromptu_core::redact::redact_secrets;
use impromptu_services::auto_update::{
    build_detector, build_oss_pipeline, current_release_archive_triple, load_upgrade_config,
    rollback_binaries, DetectorConfig, SyncRunReport, UpdateCandidate, UpdaterConfig,
    UpgradeConfig, DEFAULT_RELEASE_BASE_URL, DEFAULT_SIGNING_PUBKEY_PATH, E_SOURCE_BUILD_DISABLED,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const RELEASE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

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
        /// Skip running `ui/scripts/build_frontend.sh` in source-build mode.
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
            if matches!(verb, "Building" | "Updating" | "Cloning" | "Installing" | "Installed") {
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

fn spawn_stage_log_printer(
    stream_logs: bool,
) -> (mpsc::UnboundedSender<UpdateStageEvent>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<UpdateStageEvent>();
    let handle = tokio::spawn(async move {
        let t = Theme::stderr();
        let mut last_stage: Option<(UpdateStageKind, Instant)> = None;
        while let Some(ev) = rx.recv().await {
            if !stream_logs {
                continue;
            }
            let now = Instant::now();
            let (is_new, prev_elapsed) = match last_stage {
                Some((prev, started)) if prev != ev.stage => (true, Some(now.duration_since(started))),
                Some(_) => (false, None),
                None => (true, None),
            };
            if is_new {
                last_stage = Some((ev.stage, now));
            }
            for line in format_stage_event(t, &ev, is_new, prev_elapsed) {
                eprintln!("{line}");
            }
        }
    });
    (tx, handle)
}

fn env_release_base_url() -> Option<String> {
    std::env::var(ENV_IMP_RELEASE_BASE_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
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

fn is_release_channel_without_custom_updater(cfg: &UpgradeConfig) -> bool {
    cfg.updater.is_none()
        && cfg.apply_cmd.is_none()
        && (matches!(cfg.detector, Some(DetectorConfig::GithubRelease { .. }))
            || (cfg.channel == "release" && cfg.detector.is_none() && cfg.check_cmd.is_none()))
}

fn version_matches_current(tag: &str) -> bool {
    tag.trim().trim_start_matches('v') == crate::build_version().trim().trim_start_matches('v')
}

async fn probe_release_base_url(
    base_url: &str,
    allow_loopback_http: bool,
) -> Result<Option<UpdateCandidate>, String> {
    let triple = current_release_archive_triple()?;
    let tag = fetch_latest_release_tag_from_base_url(
        base_url,
        triple,
        allow_loopback_http,
        RELEASE_CHECK_TIMEOUT,
    )
    .await?;
    if version_matches_current(&tag) {
        return Ok(None);
    }
    Ok(Some(UpdateCandidate {
        source: "release".into(),
        current_rev: Some(crate::build_version().to_string()),
        target_rev: tag,
        summary: None,
        metadata: json!({
            "release_base_url": base_url,
            "target_triple": triple,
        }),
    }))
}

fn resolve_release_base_url(cfg: &UpgradeConfig) -> String {
    if let Some(ref url) = cfg.release_base_url {
        return url.clone();
    }
    if let Some(DetectorConfig::GithubRelease { ref repo, .. }) = cfg.detector {
        let trimmed = repo.trim().trim_matches('/');
        if !trimmed.is_empty() {
            return format!("https://github.com/{trimmed}/releases");
        }
    }
    DEFAULT_RELEASE_BASE_URL.to_string()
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
        let cand = probe_release_base_url(&base, true).await?;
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
            let cand = probe_release_base_url(&base, false).await?;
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

    let target_tag = if let Some(raw) = opts.version {
        Some(normalize_release_tag(raw)?)
    } else if let Some(det) = env_base.is_none().then(|| build_detector(cfg)).flatten() {
        let spinner = super::style::Spinner::start_if(
            !opts.as_json,
            format!("Checking for updates ({})...", det.kind()),
        );
        let cand = det.probe().await?;
        spinner.finish_clear();
        match cand {
            Some(c) => Some(normalize_release_tag(&c.target_rev)?),
            None if opts.force => {
                let spinner =
                    super::style::Spinner::start_if(!opts.as_json, "Checking latest release...");
                let tag = fetch_latest_release_tag_from_base_url(
                    &base_url,
                    triple,
                    allow_loopback_http,
                    RELEASE_CHECK_TIMEOUT,
                )
                .await?;
                spinner.finish_clear();
                Some(tag)
            }
            None => None,
        }
    } else {
        let spinner =
            super::style::Spinner::start_if(!opts.as_json, "Checking latest release...");
        let tag = fetch_latest_release_tag_from_base_url(
            &base_url,
            triple,
            allow_loopback_http,
            RELEASE_CHECK_TIMEOUT,
        )
        .await?;
        spinner.finish_clear();
        if !opts.force && version_matches_current(&tag) {
            None
        } else {
            Some(tag)
        }
    };

    let Some(tag) = target_tag else {
        if opts.as_json {
            super::style::print_json(&json!({
                "ok": true,
                "changed": false,
                "available": false,
                "dry_run": opts.dry_run,
                "channel": "release",
                "detector": "release",
                "updater": "github_release",
                "current_version": crate::build_version(),
            }))?;
        } else {
            let t = super::style::Theme::stdout();
            let prefix = if opts.dry_run { format!("{} ", t.warn("[dry-run]")) } else { String::new() };
            println!("{}", t.ok_line(&format!("{prefix}upgrade: up-to-date (release)")));
        }
        return Ok(());
    };

    if opts.dry_run {
        if opts.as_json {
            super::style::print_json(&json!({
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
            }))?;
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
    let stderr_theme = Theme::stderr();
    if should_color_upgrade(opts.as_json, stderr_theme) {
        eprintln!(
            "{}",
            format_upgrade_banner(
                stderr_theme,
                "release",
                Some(crate::build_version()),
                &tag,
                None,
            )
        );
    }
    let dl_started = Instant::now();
    let spinner = super::style::Spinner::start_if(
        !opts.as_json,
        format!("Downloading and verifying {tag} ({triple})..."),
    );
    let (staging_dir, _) = stage_release_channel_archive(layout, &run_id, &slot_id, &spec).await?;
    spinner.finish_clear();
    if should_color_upgrade(opts.as_json, stderr_theme) {
        eprintln!(
            "{}",
            stderr_theme.ok_line(&format!(
                "downloaded and verified {} {}",
                stderr_theme.code(&tag),
                stderr_theme.dim(&format!("in {}", format_elapsed(dl_started.elapsed())))
            ))
        );
    }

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
    let res = run_upgrade_apply(opts.cfg_path, opts.store_path, opts.as_json, &apply_cmd).await;
    if res.is_err() {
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
    let spinner = super::style::Spinner::start_if(!as_json, "Checking for updates...");
    let cand = runner.detector.probe().await?;
    spinner.finish_clear();

    let mut report = if let Some(candidate) = cand {
        let stderr_theme = Theme::stderr();
        let color = should_color_upgrade(as_json, stderr_theme);
        let has_cmd_updater = matches!(
            cfg.updater,
            Some(UpdaterConfig::SourceBuild { .. } | UpdaterConfig::Command { .. })
        ) || (cfg.updater.is_none() && cfg.apply_cmd.is_some());
        let (active_runner, tuning) = if has_cmd_updater {
            let tuning = resolve_fast_cargo_build_async(color).await;
            let mut tuned_cfg = cfg.clone();
            match &mut tuned_cfg.updater {
                Some(UpdaterConfig::SourceBuild { argv, .. } | UpdaterConfig::Command { argv }) => {
                    *argv = tuning.apply_to_command_argv(argv);
                }
                None => {
                    if let Some(ref mut argv) = tuned_cfg.apply_cmd {
                        *argv = tuning.apply_to_command_argv(argv);
                    }
                }
                _ => {}
            }
            let tuned_runner = build_oss_pipeline(&tuned_cfg).ok_or_else(|| {
                "no [upgrade] pipeline configured (or [upgrade].enabled = false)".to_string()
            })?;
            (tuned_runner, Some(tuning))
        } else {
            (runner, None)
        };
        if color {
            eprintln!(
                "{}",
                format_upgrade_banner(
                    stderr_theme,
                    &candidate.source,
                    candidate.current_rev.as_deref(),
                    &candidate.target_rev,
                    tuning.as_ref(),
                )
            );
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let stream_logs = !as_json;
        let log_task = tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if stream_logs {
                    eprintln!("{}", format_upgrade_log_line(stderr_theme, &line));
                }
            }
        });
        let apply_res = active_runner.apply_candidate(candidate, force, tx).await;
        let _ = log_task.await;
        apply_res.map_err(|e| scrub_plain_line(&e))?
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
    if report.changed && !report.deferred_busy && !report.reloaded {
        if let Ok(layout) = SuperviseLayout::resolve(cfg_path, store_path, data_dir, None) {
            if read_slot_symlink(&layout.current_slot_link()).ok().flatten().as_deref()
                == Some(INITIAL_SLOT_ID)
            {
                let install_dir_env = std::env::var_os(ENV_IMP_INSTALL_DIR).map(PathBuf::from);
                let current_exe = std::env::current_exe().ok();
                let argv0 = std::env::args_os().next().map(PathBuf::from);
                if let Some(updated_bin) = resolve_cli_sync_target(
                    &layout,
                    cfg_path,
                    current_exe.as_deref(),
                    argv0.as_deref(),
                    install_dir_env.as_deref(),
                ) {
                    if updated_bin.is_file() {
                        ensure_initial_slot_seeded_from(&layout, &updated_bin)?;
                        let reload = reload_live_supervisor_if_running(&layout, as_json).await;
                        if let Some(err) = reload.error {
                            return Err(format!(
                                "upgrade sync applied, but reloading live triad failed: {err}"
                            ));
                        }
                        if reload.reloaded {
                            report.reloaded = true;
                        }
                    }
                }
            }
        }
    }
    if as_json {
        super::style::print_json(&report)?;
    } else if !report.changed {
        println!("{}", super::style::Theme::stdout().ok_line("upgrade sync: up-to-date"));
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
        if t.is_human() {
            let g = t.glyphs();
            let rev_display = match report.candidate.as_ref().and_then(|c| c.current_rev.as_deref())
            {
                Some(cur) => format_version_transition(t, cur, rev),
                None => t.code(short_rev_label(rev)),
            };
            let reload_label = if report.reloaded {
                t.ok("reloaded")
            } else {
                t.dim("reload=false")
            };
            println!(
                "{}",
                t.ok_line(&format!(
                    "{} {rev_display} {} {reload_label} {} {}",
                    t.bold("upgrade sync: applied"),
                    t.dim(g.dot),
                    t.dim(g.dot),
                    t.dim(&format!("in {}", format_elapsed(started.elapsed())))
                ))
            );
        } else {
            println!("upgrade sync: applied rev={rev} reloaded={}", report.reloaded);
        }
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
    let color = should_color_upgrade(as_json, Theme::stderr());
    let (tx, log_task) = spawn_stage_log_printer(!as_json);
    let stage_res = async {
        let (staging_dir, _) = stage_candidate_into_slot_with_color(
            &layout,
            &run_id,
            &slot_id,
            &source,
            DEFAULT_BUILD_TIMEOUT,
            color,
            Some(&tx),
        )
        .await?;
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
            Ok(rep) => Ok(rep),
            Err(e) => {
                cleanup_staging_slot_dir(&staging_dir);
                Err(e)
            }
        }
    }
    .await;
    drop(tx);
    let _ = log_task.await;
    let _ = guard.release(&layout, store_url.as_deref(), None).await;

    let report = stage_res?;
    if as_json {
        super::style::print_json(&report)?;
    } else {
        let t = super::style::Theme::stdout();
        let sha = if t.is_human() {
            super::style::short_sha(&report.bin_sha256)
        } else {
            report.bin_sha256.as_str()
        };
        let elapsed = if t.is_human() {
            format!(" {}", t.dim(&format!("in {}", format_elapsed(started.elapsed()))))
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

async fn run_upgrade_apply(
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt_json: bool,
    cmd: &UpgradeCommand,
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
            let spinner = super::style::Spinner::start_if(
                !as_json,
                "Applying update via live supervisor...",
            );
            let resp = send_supervise_request(&layout.supervise_sock, &req).await?;
            spinner.finish_clear();
            let cli_sync = if resp.ok {
                Some(sync_cli_binary_to_current_slot(&layout, cfg_path)?)
            } else {
                None
            };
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
            }
            return Ok(());
        }
    }

    let started = Instant::now();
    let mut opts = SelfUpdateOpts::new(source);
    opts.slot_id = slot.clone();
    opts.expected_version = expected_version.clone();
    opts.force_quarantined = *force;
    opts.allow_source_build = Some(cfg.allow_source_build && !cfg.is_release_artifact_mode());
    opts.retain_slots = Some(cfg.retain_slots);
    opts.pre_migrate_backup = Some(cfg.pre_migrate_backup);
    opts.color_output = should_color_upgrade(as_json, Theme::stderr());
    if let Some(secs) = soak_secs {
        opts.soak_duration = std::time::Duration::from_secs(*secs);
    }

    let (tx, log_task) = spawn_stage_log_printer(!as_json);
    let outcome = run_standalone_self_update(&layout, opts, false, Some(&tx)).await;
    drop(tx);
    let _ = log_task.await;
    let outcome = outcome?;
    let cli_sync = if matches!(outcome, SelfUpdateOutcome::Applied { .. }) {
        Some(sync_cli_binary_to_current_slot(&layout, cfg_path)?)
    } else {
        None
    };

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
        super::style::print_json(&val)?;
    }
    match outcome {
        SelfUpdateOutcome::Applied { new_slot, .. } => {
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
                        t.dim(&format!("in {}", format_elapsed(started.elapsed())))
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

