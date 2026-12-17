//! Generic OSS `imp upgrade` CLI (`check`, `sync`, `rollback`) backed by
//! `impromptu_services::auto_update`.

use crate::cli::{OutputFormat, UpgradeCommand};
use impromptu_services::auto_update::{
    build_detector, build_oss_pipeline, load_upgrade_config, rollback_binaries,
};
use serde_json::json;
use std::path::Path;
use tokio::sync::mpsc;

async fn run_upgrade_check(cfg_path: Option<&Path>, as_json: bool) -> Result<(), String> {
    let cfg = load_upgrade_config(cfg_path)?;
    let det = build_detector(&cfg)
        .ok_or_else(|| "no [upgrade] detector or check_cmd configured".to_string())?;
    let cand = det.probe().await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "available": cand.is_some(),
                "detector": det.kind(),
                "candidate": cand,
            }))
            .map_err(|e| e.to_string())?
        );
    } else if let Some(c) = cand {
        println!(
            "upgrade available ({}): {} -> {}",
            c.source,
            c.current_rev.as_deref().unwrap_or("unknown"),
            c.target_rev
        );
    } else {
        println!("up-to-date ({})", det.kind());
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
        let cand = runner.detector.probe().await?;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "detector": runner.detector.kind(),
                    "updater": runner.updater.kind(),
                    "autoreloader": runner.autoreloader.kind(),
                    "candidate": cand,
                }))
                .map_err(|e| e.to_string())?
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
        return Ok(());
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stream_logs = !as_json;
    let log_task = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if stream_logs {
                eprintln!("[upgrade] {line}");
            }
        }
    });
    let report = runner.run_once(force, tx).await?;
    let _ = log_task.await;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?);
    } else if !report.changed {
        println!("upgrade sync: up-to-date");
    } else if report.deferred_busy {
        println!("upgrade sync: deferred (busy agents: {})", report.busy_agents.join(", "));
    } else {
        println!(
            "upgrade sync: applied rev={} reloaded={}",
            report.new_rev.as_deref().unwrap_or("unknown"),
            report.reloaded
        );
    }
    Ok(())
}

fn run_upgrade_rollback(
    bin_dir: &Path,
    binaries: &[String],
    dry_run: bool,
    as_json: bool,
) -> Result<(), String> {
    let names: Vec<String> = if binaries.is_empty() {
        std::fs::read_dir(bin_dir)
            .map_err(|e| format!("failed reading {}: {e}", bin_dir.display()))?
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".prev").map(str::to_string))
            .collect()
    } else {
        binaries.to_vec()
    };
    let restored = rollback_binaries(bin_dir, &names, dry_run)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "dry_run": dry_run, "restored": restored }))
                .map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "{}rollback: restored {} binary(ies) in {}",
            if dry_run { "[dry-run] " } else { "" },
            restored.len(),
            bin_dir.display()
        );
    }
    Ok(())
}

pub async fn run_upgrade_command(
    cmd: &UpgradeCommand,
    cfg_path: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let fmt_json = fmt == OutputFormat::Json;
    match cmd {
        UpgradeCommand::Check { json } => run_upgrade_check(cfg_path, fmt_json || *json).await,
        UpgradeCommand::Sync { dry_run, force, json } => {
            run_upgrade_sync(cfg_path, *dry_run, *force, fmt_json || *json).await
        }
        UpgradeCommand::Rollback { bin_dir, binaries, dry_run, json } => {
            run_upgrade_rollback(bin_dir, binaries, *dry_run, fmt_json || *json)
        }
    }
}
