//! Optional Store-native `eval.*` node export (`eval.run`, `eval.trial`, `eval.comparison`).
//!
//! Programs strictly against `impromptu_store::Store` (zero `rusqlite`, zero backend-specific SQL)
//! so exports work transparently across in-memory, SQLite, and remote PostgreSQL stores:
//! - Strips `\0` bytes from all JSON strings and keys (PostgreSQL text/JSONB parity).
//! - Registers `eval.*` `NodeSchema`s and `EdgeSchema`s when the target `Store` is hooked.
//! - Uses deterministic `client_op_id` + `Precondition::NodeVersion { expected: 0 }` for
//!   idempotent, create-if-absent commits.
//! - Rejects embedded credentials in CLI `--export-store` targets and supports secret URL files
//!   via `impromptu_store::read_store_secret_file`.

use crate::ablate::AblationReport;
use crate::types::sha256_hex;
use crate::EvalRecord;
use impromptu_core::state::orm::{EdgeKind, EdgeSchema, NodeKind, NodeSchema};
use impromptu_core::state::wire::{
    normalize_tag, validate_id, Caller, CommitError, CommitMeta, CommitOp, Handle, Precondition,
};
use impromptu_store::{
    in_memory_store, open_store_target, read_store_secret_file, redact_store_url_secrets, Store,
    StoreTarget,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

pub const NODE_KIND_EVAL_RUN: &str = "eval.run";
pub const NODE_KIND_EVAL_TRIAL: &str = "eval.trial";
pub const NODE_KIND_EVAL_COMPARISON: &str = "eval.comparison";
pub const EDGE_KIND_HAS_TRIAL: &str = "eval.has_trial";
pub const EDGE_KIND_HAS_COMPARISON: &str = "eval.has_comparison";
const MAX_NODE_ID_LEN: usize = 256;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreExportSummary {
    pub run_node_id: String,
    pub runs_written: usize,
    pub trials_written: usize,
    pub comparisons_written: usize,
    pub skipped_existing: usize,
    pub trial_node_ids: Vec<String>,
    pub comparison_node_ids: Vec<String>,
}

/// Opens an export [`Store`] from either a credential-free CLI `--export-store` target or a
/// secret `--export-store-url-file`, using `impromptu_store::open_store_target` for SQLite and
/// remote PostgreSQL (`postgres://` / `postgresql://`) targets.
pub fn open_export_store(
    target: Option<&str>,
    url_file: Option<&Path>,
    cfg_path: Option<&Path>,
) -> Result<Store, String> {
    match (target, url_file) {
        (Some(_), Some(_)) => {
            Err("specify either --export-store or --export-store-url-file, not both".into())
        }
        (None, None) => Err("missing export store target".into()),
        (Some(raw), None) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("--export-store target must not be empty".into());
            }
            if redact_store_url_secrets(trimmed) != trimmed {
                return Err(format!(
                    "--export-store target '{}' embeds credentials in argv; use \
                     --export-store-url-file or a configured secret file instead",
                    redact_store_url_secrets(trimmed)
                ));
            }
            open_resolved_store_target(trimmed, cfg_path)
        }
        (None, Some(path)) => {
            let secret = read_store_secret_file("--export-store-url-file", path)?;
            open_resolved_store_target(secret.as_str(), cfg_path)
        }
    }
}

fn open_resolved_store_target(resolved: &str, cfg_path: Option<&Path>) -> Result<Store, String> {
    let parsed = StoreTarget::parse(resolved).map_err(|e| {
        format!("invalid export store target '{}': {e}", redact_store_url_secrets(resolved))
    })?;
    if matches!(parsed, StoreTarget::Memory)
        || parsed.scheme().is_some_and(|s| s.eq_ignore_ascii_case("memory"))
    {
        return Ok(in_memory_store());
    }
    open_store_target(resolved, cfg_path).map_err(|e| {
        format!(
            "open export store '{}': {}",
            parsed.redacted(),
            impromptu_store::redact_uri_passwords_in_text(&e)
        )
    })
}

/// Registers `eval.run`, `eval.trial`, `eval.comparison` node schemas and `eval.has_trial` /
/// `eval.has_comparison` edge schemas on a hooked [`Store`]. No-op on unhooked/remote stores
/// whose schemas are enforced server-side.
pub fn register_eval_graph_schemas(store: &Store) -> Result<(), String> {
    if store.hooks().is_none() {
        return Ok(());
    }
    let run_k = NodeKind::new(NODE_KIND_EVAL_RUN)?;
    let trial_k = NodeKind::new(NODE_KIND_EVAL_TRIAL)?;
    let cmp_k = NodeKind::new(NODE_KIND_EVAL_COMPARISON)?;
    store.register_graph_schemas(|reg| {
        for kind in [run_k.clone(), trial_k.clone(), cmp_k.clone()] {
            if reg.node_schema(kind.as_str()).is_none() {
                reg.register_node(NodeSchema::new(kind))?;
            }
        }
        let has_trial = EdgeKind::new(EDGE_KIND_HAS_TRIAL)?;
        if reg.edge_schema(has_trial.as_str()).is_none() {
            reg.register_edge(EdgeSchema::new(has_trial, [run_k.clone()], [trial_k]))?;
        }
        let has_cmp = EdgeKind::new(EDGE_KIND_HAS_COMPARISON)?;
        if reg.edge_schema(has_cmp.as_str()).is_none() {
            reg.register_edge(EdgeSchema::new(has_cmp, [run_k], [cmp_k]))?;
        }
        Ok(())
    })
}

/// Strips NUL (`\0`) bytes recursively from JSON strings and object keys for PostgreSQL parity.
pub fn strip_nul_json(val: &mut Value) {
    match val {
        Value::String(s) => {
            if s.contains('\0') {
                *s = s.replace('\0', "");
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_nul_json(item);
            }
        }
        Value::Object(map) => {
            let needs_rekey = map.keys().any(|k| k.contains('\0'));
            if needs_rekey {
                let mut cleaned = Map::with_capacity(map.len());
                for (k, mut v) in std::mem::take(map) {
                    strip_nul_json(&mut v);
                    cleaned.insert(k.replace('\0', ""), v);
                }
                *map = cleaned;
            } else {
                for v in map.values_mut() {
                    strip_nul_json(v);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn sanitize_id_part(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "none".into()
    } else {
        out
    }
}

fn bounded_node_id(raw: String) -> Result<String, String> {
    let id = if raw.len() <= MAX_NODE_ID_LEN {
        raw
    } else {
        let h = &sha256_hex(raw.as_bytes())[..16];
        let prefix = &raw[..MAX_NODE_ID_LEN - 17];
        format!("{prefix}:{h}")
    };
    validate_id("eval node id", &id)?;
    Ok(id)
}

fn push_safe_tag(tags: &mut Vec<String>, raw: &str) {
    if let Ok(norm) = normalize_tag(raw) {
        if !tags.contains(&norm) {
            tags.push(norm);
        }
    }
}

fn short_hex(opt: Option<&str>, len: usize) -> String {
    match opt.filter(|s| !s.is_empty()) {
        Some(s) => sanitize_id_part(&s.chars().take(len).collect::<String>()),
        None => "unpinned".into(),
    }
}

async fn commit_node_idempotent(
    store: &Store,
    caller: &Caller,
    node_id: &str,
    tags: Vec<String>,
    mut body: Value,
    parent_edge: Option<(&str, &str)>,
) -> Result<bool, String> {
    strip_nul_json(&mut body);
    let mut ops = vec![CommitOp::PutNode {
        id: Some(node_id.to_string()),
        tags,
        owner: caller.principal.clone(),
        body,
    }];
    if let Some((src, kind)) = parent_edge {
        ops.push(CommitOp::PutEdge {
            actor: caller.principal.clone(),
            src: src.to_string(),
            dst: Handle::Node(node_id.to_string()),
            kind: Some(kind.to_string()),
        });
    }
    let pre = [Precondition::NodeVersion { id: node_id.to_string(), expected: 0 }];
    let op_id = format!("eval-export:{}", &sha256_hex(node_id.as_bytes())[..32]);
    let meta = CommitMeta::with_client_op_id(op_id);
    match store.commit_async_with_meta(caller, &pre, &ops, meta).await {
        Ok(res) => Ok(!res.deduped),
        Err(CommitError::PreconditionFailed(_)) => {
            if let Some((src, kind)) = parent_edge {
                ensure_edge(store, caller, src, node_id, kind).await?;
            }
            Ok(false)
        }
        Err(e) => Err(format!("export node '{node_id}': {e}")),
    }
}

async fn ensure_edge(
    store: &Store,
    caller: &Caller,
    src: &str,
    dst: &str,
    kind: &str,
) -> Result<(), String> {
    let pre = [Precondition::EdgeExists {
        src: src.to_string(),
        dst: Handle::Node(dst.to_string()),
        kind: Some(kind.to_string()),
        exists: false,
    }];
    let ops = [CommitOp::PutEdge {
        actor: caller.principal.clone(),
        src: src.to_string(),
        dst: Handle::Node(dst.to_string()),
        kind: Some(kind.to_string()),
    }];
    let edge_key = format!("{src}\0{kind}\0{dst}");
    let meta = CommitMeta::with_client_op_id(format!(
        "eval-edge:{}",
        &sha256_hex(edge_key.as_bytes())[..32]
    ));
    match store.commit_async_with_meta(caller, &pre, &ops, meta).await {
        Ok(_) | Err(CommitError::PreconditionFailed(_)) => Ok(()),
        Err(e) => Err(format!("export edge '{src}' -[{kind}]-> '{dst}': {e}")),
    }
}

/// Exports an [`AblationReport`] and its raw [`EvalRecord`]s as `eval.run`, `eval.trial`, and
/// `eval.comparison` nodes into `store`.
pub async fn export_ablation_to_store(
    store: &Store,
    caller: &Caller,
    report: &AblationReport,
    records: &[EvalRecord],
) -> Result<StoreExportSummary, String> {
    register_eval_graph_schemas(store)?;
    let exp_slug = sanitize_id_part(&report.experiment_id);
    let run_slug = sanitize_id_part(&report.run_id);
    let run_node_id = bounded_node_id(format!("eval:run:{exp_slug}:{run_slug}"))?;

    let mut summary = StoreExportSummary { run_node_id: run_node_id.clone(), ..Default::default() };

    let mut run_tags = vec![NODE_KIND_EVAL_RUN.to_string()];
    push_safe_tag(&mut run_tags, &format!("level:{}", report.level.short_code()));
    push_safe_tag(&mut run_tags, &format!("exp:{exp_slug}"));
    push_safe_tag(&mut run_tags, "schema:v2");
    if let Some(split) = report.split {
        push_safe_tag(&mut run_tags, &format!("split:{}", split.as_str()));
    }
    let status = if report.dry_run {
        "dry_run"
    } else if report.comparison.as_ref().is_some_and(|c| c.arms.iter().any(|a| a.degraded)) {
        "degraded"
    } else {
        "complete"
    };
    push_safe_tag(&mut run_tags, &format!("status:{status}"));
    if report.confounded {
        push_safe_tag(&mut run_tags, "confounded:true");
    }

    let run_body = json!({
        "schema_version": 2,
        "experiment_id": report.experiment_id,
        "run_id": report.run_id,
        "level": report.level,
        "hypothesis": report.hypothesis,
        "seed": report.seed,
        "trials": report.trials,
        "split": report.split,
        "splits_sha256": report.splits_sha256,
        "task_set_sha256": report.task_set_sha256,
        "task_count": report.task_ids.len(),
        "dry_run": report.dry_run,
        "no_op": report.no_op,
        "confounded": report.confounded,
        "allow_confounded": report.allow_confounded,
        "confound_reason": report.confound_reason,
        "confounds": report.confounds,
        "arms": report.arms,
    });
    if commit_node_idempotent(store, caller, &run_node_id, run_tags, run_body, None).await? {
        summary.runs_written += 1;
    } else {
        summary.skipped_existing += 1;
    }

    for rec in records {
        let tid_slug = sanitize_id_part(&rec.task_id);
        let th8 = short_hex(rec.task_hash.as_deref(), 8);
        let dg12 = short_hex(rec.resolved_digest.as_deref(), 12);
        let trial_id =
            bounded_node_id(format!("eval:trial:{tid_slug}:{th8}:{dg12}:t{}:a1", rec.trial))?;
        let mut tags = vec![NODE_KIND_EVAL_TRIAL.to_string()];
        push_safe_tag(&mut tags, &format!("exp:{exp_slug}"));
        push_safe_tag(&mut tags, &format!("task:{tid_slug}"));
        push_safe_tag(&mut tags, &format!("arm:{}", sanitize_id_part(&rec.candidate_id)));
        push_safe_tag(
            &mut tags,
            if rec.resolved_digest.is_some() { "schema:v2" } else { "schema:legacy_v1" },
        );
        if let Some(ref pid) = rec.protocol_id {
            push_safe_tag(&mut tags, &format!("proto:{}", sanitize_id_part(pid)));
        }
        if let Some(o) = rec.outcome {
            push_safe_tag(&mut tags, &format!("outcome:{}", o.as_str()));
        }
        if let Some(fd) = rec.fault_domain {
            push_safe_tag(&mut tags, &format!("fault:{}", fd.as_str()));
        }
        if let Some(sp) = rec.split {
            push_safe_tag(&mut tags, &format!("split:{}", sp.as_str()));
        }
        let body = serde_json::to_value(rec).map_err(|e| format!("serialize trial: {e}"))?;
        let wrote = commit_node_idempotent(
            store,
            caller,
            &trial_id,
            tags,
            body,
            Some((&run_node_id, EDGE_KIND_HAS_TRIAL)),
        )
        .await?;
        if wrote {
            summary.trials_written += 1;
        } else {
            summary.skipped_existing += 1;
        }
        summary.trial_node_ids.push(trial_id);
    }

    if let Some(ref cmp_report) = report.comparison {
        for cmp in &cmp_report.comparisons {
            let base_slug = sanitize_id_part(&cmp.baseline_id);
            let cand_slug = sanitize_id_part(&cmp.candidate_id);
            let cmp_id =
                bounded_node_id(format!("eval:cmp:{exp_slug}:{run_slug}:{base_slug}:{cand_slug}"))?;
            let mut tags = vec![NODE_KIND_EVAL_COMPARISON.to_string()];
            push_safe_tag(&mut tags, &format!("exp:{exp_slug}"));
            push_safe_tag(&mut tags, &format!("verdict:{}", cmp.verdict.as_str()));
            push_safe_tag(&mut tags, "schema:v2");
            if report.confounded {
                push_safe_tag(&mut tags, "confounded:true");
            }
            let body = json!({
                "schema_version": 2,
                "experiment_id": report.experiment_id,
                "run_id": report.run_id,
                "confounded": report.confounded,
                "price_schedule_sha256": cmp_report.price_schedule_sha256,
                "comparison": cmp,
                "pareto_cost": cmp_report.pareto_cost,
                "pareto_wall_s": cmp_report.pareto_wall_s,
                "pareto_3d": cmp_report.pareto_3d,
            });
            let wrote = commit_node_idempotent(
                store,
                caller,
                &cmp_id,
                tags,
                body,
                Some((&run_node_id, EDGE_KIND_HAS_COMPARISON)),
            )
            .await?;
            if wrote {
                summary.comparisons_written += 1;
            } else {
                summary.skipped_existing += 1;
            }
            summary.comparison_node_ids.push(cmp_id);
        }
    }

    Ok(summary)
}
