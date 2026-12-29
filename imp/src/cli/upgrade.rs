//! OSS `imp upgrade` CLI (`check`, `sync`, `stage`, `apply`, `rollback`, `status`)
//! unifying `[upgrade]` pipelines with `U3` isolated slot staging & LKG rollback.

use crate::cli::OutputFormat;
use crate::supervise::{
    build_upgrade_status_snapshot, cleanup_staging_slot_dir, load_layout_upgrade_config,
    now_epoch_ms, read_slot_symlink, resolve_candidate_source_for_config, rollback_to_lkg,
    run_standalone_self_update, send_supervise_request, stage_candidate_into_slot,
    verify_staged_slot_canary, CanaryCheckOpts, CandidateSource, CandidateSourceInput,
    SelfUpdateLeaseGuard, SelfUpdateOpts, SelfUpdateOutcome, SuperviseLayout, SuperviseRequest,
    UpdateStageEvent, DEFAULT_BUILD_TIMEOUT, DEFAULT_CANARY_TIMEOUT, DEFAULT_LEASE_RENEW_INTERVAL,
    DEFAULT_SELF_UPDATE_LEASE_TTL_MS,
};
use clap::Subcommand;
use impromptu_services::auto_update::{
    build_detector, build_oss_pipeline, load_upgrade_config, rollback_binaries, UpgradeConfig,
    E_SOURCE_BUILD_DISABLED,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum UpgradeCommand {
    /// Probe the configured `[upgrade]` detector once.
    Check {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Run `Detector -> Updater -> Autoreloader` once from `[upgrade]` in config.toml.
    Sync {
        /// Print planned pipeline actions without applying updates or reloading.
        #[arg(long)]
        dry_run: bool,
        /// Apply and reload even if agents are currently working.
        #[arg(long)]
        force: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect `slots/{current,lkg,lkg.prev}`, quarantine markers, WAL, and update lease state.
    Status {
        /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
        #[arg(long = "data-dir", value_name = "PATH")]
        data_dir: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Stage and canary-verify a candidate slot in `slots/staging-<run_id>/` without touching live traffic.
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
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Apply an isolated self-update (stage + canary + backup + atomic swap + soak, with auto-LKG rollback).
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
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Roll back `*.prev` binaries in `--bin-dir` or restore `slots/current -> slots/lkg`.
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
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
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

fn spawn_stage_log_printer(
    stream_logs: bool,
) -> (mpsc::UnboundedSender<UpdateStageEvent>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<UpdateStageEvent>();
    let handle = tokio::spawn(async move {
        let t = super::style::Theme::stderr();
        while let Some(ev) = rx.recv().await {
            if stream_logs {
                if t.is_human() {
                    eprintln!(
                        "{} {} {}",
                        t.step(t.glyphs().step),
                        t.dim(&format!("{:?}", ev.stage)),
                        ev.message
                    );
                } else {
                    eprintln!("[upgrade:{:?}] {}", ev.stage, ev.message);
                }
            }
        }
    });
    (tx, handle)
}

async fn run_upgrade_check(cfg_path: Option<&Path>, as_json: bool) -> Result<(), String> {
    let cfg = load_upgrade_config(cfg_path)?;
    let det = build_detector(&cfg)
        .ok_or_else(|| "no [upgrade] detector or check_cmd configured".to_string())?;
    let spinner = super::style::Spinner::start_if(
        !as_json,
        format!("Checking for updates ({})...", det.kind()),
    );
    let cand = det.probe().await?;
    spinner.finish_clear();
    if as_json {
        super::style::print_json(&json!({
            "available": cand.is_some(),
            "detector": det.kind(),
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
            println!("{}", t.hint_line("run `imp upgrade sync` to install"));
        } else {
            println!("upgrade available ({}): {cur} -> {}", c.source, c.target_rev);
        }
    } else {
        let t = super::style::Theme::stdout();
        println!("{}", t.ok_line(&format!("up-to-date ({})", det.kind())));
    }
    Ok(())
}

async fn run_upgrade_sync(
    cfg_path: Option<&Path>,
    dry_run: bool,
    force: bool,
    as_json: bool,
) -> Result<(), String> {
    let mut cfg = load_upgrade_config(cfg_path)?;
    if force {
        cfg.enabled = true;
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
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let stream_logs = !as_json;
    let log_task = tokio::spawn(async move {
        let t = super::style::Theme::stderr();
        while let Some(line) = rx.recv().await {
            if stream_logs {
                if t.is_human() {
                    eprintln!("{}", t.step_line(&line));
                } else {
                    eprintln!("[upgrade] {line}");
                }
            }
        }
    });
    let report = runner.run_once(force, tx).await?;
    let _ = log_task.await;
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
        let t = super::style::Theme::stdout();
        let rev = report.new_rev.as_deref().unwrap_or("unknown");
        println!(
            "{}",
            t.ok_line(&format!(
                "upgrade sync: applied rev={} reloaded={}",
                t.code(rev),
                report.reloaded
            ))
        );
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
        json,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Stage".into());
    };
    let as_json = fmt_json || *json;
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

    let (tx, log_task) = spawn_stage_log_printer(!as_json);
    let stage_res = async {
        let (staging_dir, _) = stage_candidate_into_slot(
            &layout,
            &run_id,
            &slot_id,
            &source,
            DEFAULT_BUILD_TIMEOUT,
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
        println!(
            "{}",
            t.ok_line(&format!(
                "staged slot={} dir={} sha256={} canary_passed={}",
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
        json,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Apply".into());
    };
    let as_json = fmt_json || *json;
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
            if as_json {
                super::style::print_json(&resp)?;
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
            if !as_json {
                let t = super::style::Theme::stdout();
                let active = resp.active_slot.as_deref().unwrap_or("unknown");
                println!("{}", t.ok_line(&format!("upgrade apply: active_slot={}", t.code(active))));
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
    if let Some(secs) = soak_secs {
        opts.soak_duration = std::time::Duration::from_secs(*secs);
    }

    let (tx, log_task) = spawn_stage_log_printer(!as_json);
    let outcome = run_standalone_self_update(&layout, opts, false, Some(&tx)).await;
    drop(tx);
    let _ = log_task.await;
    let outcome = outcome?;

    if as_json {
        super::style::print_json(&outcome)?;
    }
    match outcome {
        SelfUpdateOutcome::Applied { new_slot, .. } => {
            if !as_json {
                let t = super::style::Theme::stdout();
                println!(
                    "{}",
                    t.ok_line(&format!("upgrade apply: applied slot={}", t.code(&new_slot)))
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
        json,
    } = cmd
    else {
        return Err("expected UpgradeCommand::Rollback".into());
    };
    let as_json = fmt_json || *json;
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
    let supervisor_live = send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status)
        .await
        .is_ok_and(|r| r.ok);
    if as_json {
        let mut val = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("supervisor_live".into(), json!(supervisor_live));
            obj.insert("supervisor_restart_required".into(), json!(supervisor_live));
        }
        super::style::print_json(&val)?;
    } else {
        let t = super::style::Theme::stdout();
        println!(
            "{}",
            t.ok_line(&format!(
                "rollback: restored slots/current -> {} (quarantined={})",
                t.code(&rep.restored_slot),
                t.dim(rep.quarantined_slot.as_deref().unwrap_or("none"))
            ))
        );
        if supervisor_live {
            println!(
                "{}",
                t.warn_line("note: supervisor is still running on the previous binary; restart `imp up` to switch live triad processes onto restored slots/lkg")
            );
        }
    }
    Ok(())
}

pub async fn run_upgrade_command(
    cmd: &UpgradeCommand,
    cfg_path: Option<&Path>,
    store_path: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let fmt_json = fmt == OutputFormat::Json;
    match cmd {
        UpgradeCommand::Check { json } => run_upgrade_check(cfg_path, fmt_json || *json).await,
        UpgradeCommand::Sync { dry_run, force, json } => {
            run_upgrade_sync(cfg_path, *dry_run, *force, fmt_json || *json).await
        }
        UpgradeCommand::Status { data_dir, json } => {
            run_upgrade_status(cfg_path, store_path, data_dir.as_deref(), fmt_json || *json).await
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

