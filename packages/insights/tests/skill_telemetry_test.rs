//! Behavioral tests for `Tape` hinted-vs-read `SKILL.md` telemetry and `SkillPruneAudit`.

use crate::common::{as_source, ensure_tape_rpc_builtin};
use impromptu_core::{Context, Plugin};
use impromptu_insights::{
    collect_skill_telemetry, collect_skill_telemetry_with_source, format_skill_prune_audit_report,
    format_skill_telemetry_report, run_skill_prune_audit_at, PruneAuditTrigger, SkillPruneAudit,
    SkillPruneAuditInput, SkillPruneAuditState, SkillPruneReason, SkillReadStatus,
    SkillTelemetryInput, TapeHeader, TapeLog, TapeNode, TapeRecord, EVENT_CRON_TICK,
    EVENT_INSIGHTS_SKILL_PRUNE_AUDIT, EVENT_TRACE_MODEL_GENERATION_CHANGED,
    EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST, EVENT_TRACE_SPARE_QUOTA_DISPATCH,
    SKILL_PRUNE_AUDIT_NAME, SPARE_QUOTA_AUDIT_PRIORITY, STATE_SKILL_PRUNE_AUDIT,
};
use impromptu_tape::trace_db::{SkillUsageItem, TraceDb};
use serde_json::json;
use std::fs;
use std::path::Path;

fn write(p: &Path, body: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn node(seq: u64, kind: &str, input: serde_json::Value, output: serde_json::Value) -> TapeNode {
    TapeNode {
        id: Some(format!("n{seq}")),
        parent_id: (seq > 1).then(|| format!("n{}", seq - 1)),
        record: TapeRecord { seq, kind: kind.into(), input, output, ..Default::default() },
    }
}

fn seed_repo(root: &Path) {
    write(
        &root.join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: Alpha skill.\nmodel_generation: gen-2\n---\nBody\n",
    );
    write(
        &root.join("clients/web/skills/beta/SKILL.md"),
        "---\nname: beta\ndescription: Beta UI skill.\nmodel_generation: gen-1\n---\nBody\n",
    );
    write(
        &root.join("packages/p1/skills/gamma/SKILL.md"),
        "---\nname: gamma\ndescription: Gamma plugin skill.\n---\nBody\n",
    );
    write(
        &root.join("vendor/skills/delta/SKILL.md"),
        "---\nname: delta\ndescription: Downstream skill.\n---\nBody\n",
    );
    write(&root.join("skills/broken/SKILL.md"), "# Missing YAML frontmatter\n");
}

#[test] // allow_core_test
fn empty_tape_logs_and_malformed_frontmatter_report_cleanly() {
    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let repo = tmp.path().join("repo");
    seed_repo(&repo);

    let tapes_dir = tmp.path().join("tapes");
    write(&tapes_dir.join("zero.jsonl"), "");
    write(&tapes_dir.join("header_only.jsonl"), "{\"header\":{\"session_id\":\"s0\"}}\n");

    let rep = collect_skill_telemetry(&SkillTelemetryInput {
        repo_root: Some(repo.display().to_string()),
        tape_dir: Some(tapes_dir.display().to_string()),
        ..Default::default()
    })
    .unwrap();

    assert_eq!(rep.tape_files_scanned, 2);
    assert_eq!(rep.sessions_scanned, 0);
    assert_eq!(rep.empty_sessions, 2);
    assert_eq!(rep.registered_skill_count, 5);
    assert_eq!(rep.total_hints, 0);
    assert_eq!(rep.total_reads, 0);
    assert_eq!(rep.zero_read_skills, vec!["alpha", "beta", "broken", "delta", "gamma"]);
    assert_eq!(rep.unused_skills, vec!["alpha", "beta", "broken", "delta", "gamma"]);
    assert_eq!(rep.malformed_skills.len(), 1);
    assert!(rep.malformed_skills[0].path.ends_with("skills/broken/SKILL.md"));
    assert!(rep.skills.iter().all(|s| s.reads_per_session == 0.0 && s.session_read_rate == 0.0));
}

#[test] // allow_core_test
fn separates_skill_hints_injections_and_explicit_read_file_across_tapes_and_trace_db() {
    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let repo = tmp.path().join("repo");
    seed_repo(&repo);

    // Extra root registered via skills.json manifest.
    let ext_root = tmp.path().join("ext_skills");
    write(
        &ext_root.join("omega/SKILL.md"),
        "---\nname: omega\ndescription: External manifest skill.\n---\nBody\n",
    );
    let manifest = tmp.path().join("skills.json");
    write(&manifest, &json!({ "skills": [ext_root.display().to_string()] }).to_string());

    let alpha_path = repo.join("skills/alpha/SKILL.md");
    let beta_path = repo.join("clients/web/skills/beta/SKILL.md");
    let delta_path = repo.join("vendor/skills/delta/SKILL.md");
    let user_msg = format!(
        "<skill_hint name=\"alpha\" trigger=\"auto_name\" path=\"{}\">Use read_file.</skill_hint>\n\
         <skill_hint name=\"beta\" trigger=\"auto_tag\" path=\"{}\" overlays=\"{}\">Use read_file.</skill_hint>\n\
         <skill_hint name=\"inline-doc\" trigger=\"explicit\">\nInline body\n</skill_hint>\nDo work.",
        alpha_path.display(),
        beta_path.display(),
        delta_path.display(),
    );

    // Session 1 (TapeLog): repeated `model` step repeats the same user message (must dedup hint),
    // explicitly reads `alpha` via relative path and `default_api:read_file`, fails reading `beta`,
    // and reads a non-SKILL.md file (ignored).
    let s1 = TapeLog {
        header: TapeHeader { session_id: Some("sess-1".into()), ..Default::default() },
        nodes: vec![
            node(1, "model", json!({"messages": [{"role": "user", "content": user_msg}]}), json!({})),
            node(
                2,
                "tool",
                json!({"id": "c1", "name": "default_api:read_file", "args": {"file_path": "skills/alpha/SKILL.md"}}),
                json!({"output": {"Ok": "body"}}),
            ),
            node(
                3,
                "tool",
                json!({"id": "c2", "name": "read_file", "args": {"file_path": beta_path.display().to_string()}}),
                json!({"output": {"Err": "permission denied"}}),
            ),
            node(
                4,
                "tool",
                json!({"id": "c3", "name": "read_file", "args": {"file_path": "skills/alpha/README.md"}}),
                json!({"output": {"Ok": "readme"}}),
            ),
            node(5, "model", json!({"messages": [{"role": "user", "content": user_msg}]}), json!({})),
        ],
    };

    // Session 2 (TraceDb): hints `alpha` and `beta`, reads `alpha` from a sibling workspace path,
    // plus a failed `read_file` on `gamma` (reported via tool.done ok=false).
    let db = TraceDb::open_in_memory().unwrap();
    db.record_skill_usage(
        "sess-2",
        1,
        &[
            SkillUsageItem {
                skill_name: "alpha".into(),
                path: Some(alpha_path.display().to_string()),
                mode: "hinted".into(),
                trigger: "auto_name".into(),
                ..Default::default()
            },
            SkillUsageItem {
                skill_name: "beta".into(),
                path: Some(beta_path.display().to_string()),
                mode: "hinted".into(),
                trigger: "auto_tag".into(),
                ..Default::default()
            },
        ],
    )
    .unwrap();
    db.append(
        "sess-2",
        1,
        1,
        "tool.call",
        json!({"id": "t1", "name": "read_file", "args": {"file_path": "/other/checkout/skills/alpha/SKILL.md"}}),
    )
    .unwrap();
    db.append("sess-2", 1, 1, "tool.done", json!({"id": "t1", "name": "read_file", "ok": true}))
        .unwrap();
    db.append(
        "sess-2",
        1,
        2,
        "tool.call",
        json!({"id": "t2", "name": "read_file", "args": {"file_path": "packages/p1/skills/gamma/SKILL.md"}}),
    )
    .unwrap();
    db.append(
        "sess-2",
        1,
        2,
        "tool.done",
        json!({"id": "t2", "name": "read_file", "ok": false, "error": "missing"}),
    )
    .unwrap();

    // Also include a duplicate `sess-1` `c1` read via TraceDb to prove cross-source dedup.
    db.append(
        "sess-1",
        1,
        1,
        "tool.call",
        json!({"id": "c1", "name": "read_file", "args": {"file_path": "skills/alpha/SKILL.md"}}),
    )
    .unwrap();

    let rep = collect_skill_telemetry_with_source(
        Some(&as_source(&db)),
        &[("sess-1".into(), s1)],
        &SkillTelemetryInput {
            repo_root: Some(repo.display().to_string()),
            skills_manifests: vec![manifest.display().to_string()],
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(rep.sessions_scanned, 2);
    assert_eq!(rep.registered_skill_count, 6);
    assert_eq!(rep.read_skills, vec!["alpha"]);
    assert_eq!(rep.hinted_never_read_skills, vec!["beta", "delta"]);
    assert_eq!(rep.zero_read_skills, vec!["beta", "broken", "delta", "gamma", "omega"]);
    assert_eq!(rep.unused_skills, vec!["broken", "gamma", "omega"]);
    assert_eq!(rep.total_reads, 2);
    assert_eq!(rep.total_failed_reads, 2);
    assert_eq!(rep.total_injections, 1);

    let find = |n: &str| rep.skills.iter().find(|s| s.skill_name == n).unwrap();
    let alpha = find("alpha");
    assert_eq!(alpha.status, SkillReadStatus::Read);
    assert_eq!(alpha.hint_count, 2);
    assert_eq!(alpha.read_count, 2);
    assert_eq!(alpha.hint_to_read_rate, Some(1.0));
    assert_eq!(alpha.reads_per_session, 1.0);

    let beta = find("beta");
    assert_eq!(beta.status, SkillReadStatus::HintedOnly);
    assert_eq!(beta.hint_count, 2);
    assert_eq!(beta.read_count, 0);
    assert_eq!(beta.failed_read_count, 1);
    assert_eq!(beta.hint_to_read_rate, Some(0.0));

    let inline = find("inline-doc");
    assert!(!inline.registered);
    assert_eq!(inline.status, SkillReadStatus::InjectedOnly);
    assert_eq!(inline.injected_count, 1);

    let rendered = format_skill_telemetry_report(&rep);
    assert!(rendered.contains("alpha") && rendered.contains("MALFORMED FRONTMATTER"));
}

#[tokio::test] // allow_core_test
async fn skill_prune_audit_hook_handles_periodic_spare_quota_upgrade_and_disable() {
    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let repo = tmp.path().join("repo");
    seed_repo(&repo);
    let tapes_dir = tmp.path().join("tapes");
    let beta_path = repo.join("clients/web/skills/beta/SKILL.md");
    let s1_line = json!({
        "id": "n1",
        "seq": 1,
        "kind": "turn.start",
        "input": {
            "turn": 1,
            "user_input": format!("<skill_hint name=\"beta\" trigger=\"auto\" path=\"{}\">x</skill_hint>", beta_path.display())
        },
        "output": {}
    });
    let s1_read = json!({
        "id": "n2",
        "parent_id": "n1",
        "seq": 2,
        "kind": "tool",
        "input": {"id": "r1", "name": "read_file", "args": {"file_path": "skills/alpha/SKILL.md"}},
        "output": {"output": {"Ok": "ok"}}
    });
    write(
        &tapes_dir.join("s1.jsonl"),
        &format!("{{\"header\":{{\"session_id\":\"s1\"}}}}\n{s1_line}\n{s1_read}\n"),
    );

    // Contract metadata & disabled registration.
    let mut disabled_ctx = Context::new();
    let mut disabled = SkillPruneAudit::default();
    disabled.enabled = false;
    disabled.register(&mut disabled_ctx).unwrap();
    assert!(disabled_ctx.funcs.is_empty());

    let mut ctx = Context::new();
    let unconfigured = SkillPruneAudit::default();
    assert_eq!(Plugin::name(&unconfigured), SKILL_PRUNE_AUDIT_NAME);
    unconfigured.register(&mut ctx).unwrap();
    let f = ctx.funcs.iter().find(|f| f.name == "skill_prune_audit.policy").unwrap();
    assert_eq!(f.meta["emits"], json!([EVENT_INSIGHTS_SKILL_PRUNE_AUDIT]));
    assert_eq!(f.meta["state_keys"]["reads"], json!([STATE_SKILL_PRUNE_AUDIT]));

    // Unconfigured roots => zero-I/O no-op on routine turn.done.
    let noop = unconfigured
        .evaluate_event("turn.done", &json!({}), SkillPruneAuditState::default(), false, 1_000_000)
        .await;
    assert!(noop.report.is_none() && noop.emit.is_empty() && !noop.state_changed);

    // Invalid config rejected fail-closed.
    assert!(SkillPruneAudit::from_config_value(&json!({"low_read_through_pct": 101})).is_err());
    assert!(SkillPruneAudit::from_config_value(&json!({"unknown_key": true})).is_err());

    let mut policy = SkillPruneAudit::default();
    policy.interval_secs = 3600;
    policy.min_sessions = 1;
    policy.min_hints_for_low_read = 1;
    policy.model_generation = Some("gen-1".into());
    policy.repo_root = Some(repo.display().to_string());
    policy.tape_dir = Some(tapes_dir.display().to_string());

    // 1. SpareQuota dispatch fires when due.
    let t0 = 10_000_000i64;
    let ev1 = policy
        .evaluate_event(
            EVENT_TRACE_SPARE_QUOTA_DISPATCH,
            &json!({}),
            SkillPruneAuditState::default(),
            false,
            t0,
        )
        .await;
    let r1 = ev1.report.unwrap();
    assert_eq!(r1.trigger, PruneAuditTrigger::SpareQuota);
    assert_eq!(r1.suggested_priority, SPARE_QUOTA_AUDIT_PRIORITY);
    assert!(r1.spare_quota_tags.contains(&"spare-quota".to_string()));
    assert!(r1.candidates.iter().any(|c| c.skill_name == "broken" && c.reason == SkillPruneReason::MalformedFrontmatter));
    assert!(r1.candidates.iter().any(|c| c.skill_name == "beta" && c.reason == SkillPruneReason::HintedNeverRead));
    assert!(r1.candidates.iter().any(|c| c.skill_name == "gamma" && c.reason == SkillPruneReason::ZeroRead));
    assert!(!r1.candidates.iter().any(|c| c.skill_name == "alpha"));

    // 2. Periodic cron.tick / turn.done within interval is suppressed.
    let ev2 = policy
        .evaluate_event(EVENT_CRON_TICK, &json!({}), ev1.state.clone(), false, t0 + 1_000)
        .await;
    assert!(ev2.report.is_none());

    // 3. Model-generation upgrade bypasses interval and flags skills not pinned to gen-2
    //    (even when min_sessions isn't met); `alpha` is already pinned to gen-2 so skipped.
    let mut high_min = policy.clone();
    high_min.min_sessions = 99;
    let ev3 = high_min
        .evaluate_event(
            EVENT_TRACE_MODEL_GENERATION_CHANGED,
            &json!({"model_generation": "gen-2"}),
            ev1.state.clone(),
            false,
            t0 + 2_000,
        )
        .await;
    let r3 = ev3.report.unwrap();
    assert_eq!(r3.trigger, PruneAuditTrigger::ModelGenerationUpgrade);
    assert!(r3.model_generation_changed);
    assert!(!r3.sufficient_sample);
    assert!(!r3.candidates.iter().any(|c| c.skill_name == "alpha"));
    assert!(r3.candidates.iter().any(|c| c.skill_name == "beta" && c.reason == SkillPruneReason::ModelGenerationUpgrade));
    assert!(r3.candidates.iter().any(|c| c.skill_name == "gamma" && c.reason == SkillPruneReason::ModelGenerationUpgrade));
    assert_eq!(ev3.state.last_model_generation.as_deref(), Some("gen-2"));

    // 4. On-demand request always executes and formats cleanly.
    let ev4 = policy
        .evaluate_event(
            EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST,
            &json!({"force": true}),
            ev3.state,
            true,
            t0 + 3_000,
        )
        .await;
    assert_eq!(ev4.report.as_ref().unwrap().trigger, PruneAuditTrigger::OnDemand);
    assert_eq!(ev4.emit.len(), 1);
    assert_eq!(ev4.emit[0].kind, EVENT_INSIGHTS_SKILL_PRUNE_AUDIT);

    // 5. Insufficient sample suppresses zero-read candidates while still flagging malformed frontmatter.
    let low_sample = run_skill_prune_audit_at(
        &SkillPruneAuditInput {
            telemetry: SkillTelemetryInput {
                repo_root: Some(repo.display().to_string()),
                tape_dir: Some(tapes_dir.display().to_string()),
                ..Default::default()
            },
            min_sessions: Some(50),
            ..Default::default()
        },
        t0,
    )
    .unwrap();
    assert!(!low_sample.sufficient_sample);
    assert_eq!(low_sample.candidates.len(), 1);
    assert_eq!(low_sample.candidates[0].skill_name, "broken");
    assert!(format_skill_prune_audit_report(&low_sample).contains("broken"));
}

#[test] // allow_core_test
fn trace_db_skips_noisy_chunks_and_aligns_skill_usage_to_truncated_window() {
    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let repo = tmp.path().join("repo");
    seed_repo(&repo);
    let db = TraceDb::open_in_memory().unwrap();

    // Older session: hinted AND read `alpha`.
    db.append("old-sess", 1, 0, "turn.start", json!({"user_input": "old"})).unwrap();
    db.record_skill_usage(
        "old-sess",
        1,
        &[SkillUsageItem {
            skill_name: "alpha".into(),
            path: Some(repo.join("skills/alpha/SKILL.md").display().to_string()),
            mode: "hinted".into(),
            trigger: "auto_name".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    db.append(
        "old-sess",
        1,
        1,
        "tool.call",
        json!({"id": "old-r1", "name": "read_file", "args": {"file_path": "skills/alpha/SKILL.md"}}),
    )
    .unwrap();

    // Flood with streaming thought/chunk rows; they must not evict `old-sess` under limit=2.
    for i in 0..20 {
        db.append("old-sess", 1, 2, "model.thought", json!({"text": format!("t{i}")})).unwrap();
    }
    let with_noise = collect_skill_telemetry_with_source(
        Some(&as_source(&db)),
        &[],
        &SkillTelemetryInput {
            repo_root: Some(repo.display().to_string()),
            limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    let alpha = with_noise.skills.iter().find(|s| s.skill_name == "alpha").unwrap();
    assert_eq!(alpha.hint_count, 1);
    assert_eq!(alpha.read_count, 1);
    assert_eq!(alpha.hint_to_read_rate, Some(1.0));

    // Newer session pushes `old-sess` out of the `limit=2` trace window; `old-sess`'s older
    // `skill_usage` hint must also drop so `alpha` is not falsely flagged as HintedOnly (0%).
    std::thread::sleep(std::time::Duration::from_millis(5));
    db.append("new-sess", 1, 0, "turn.start", json!({"user_input": "new"})).unwrap();
    db.record_skill_usage(
        "new-sess",
        1,
        &[SkillUsageItem {
            skill_name: "beta".into(),
            path: Some(repo.join("clients/web/skills/beta/SKILL.md").display().to_string()),
            mode: "hinted".into(),
            trigger: "auto_tag".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    db.append(
        "new-sess",
        1,
        1,
        "tool.call",
        json!({"id": "new-r1", "name": "read_file", "args": {"file_path": "clients/web/skills/beta/SKILL.md"}}),
    )
    .unwrap();

    let windowed = collect_skill_telemetry_with_source(
        Some(&as_source(&db)),
        &[],
        &SkillTelemetryInput {
            repo_root: Some(repo.display().to_string()),
            limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(windowed.sessions_scanned, 1);
    let alpha_w = windowed.skills.iter().find(|s| s.skill_name == "alpha").unwrap();
    assert_eq!(alpha_w.status, SkillReadStatus::Unused);
    assert_eq!(alpha_w.hint_count, 0);
    let beta_w = windowed.skills.iter().find(|s| s.skill_name == "beta").unwrap();
    assert_eq!(beta_w.status, SkillReadStatus::Read);
    assert_eq!(beta_w.hint_to_read_rate, Some(1.0));
}
