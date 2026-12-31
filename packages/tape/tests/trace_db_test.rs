use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
use crate::common::*;
use impromptu_tape::trace_db::{
    traces_db_path_for_store, TraceDb, TraceEntry, MAX_SUMMARY_TRACES_PER_AGENT,
    MAX_TRACES_PER_AGENT,
};
use rusqlite::{types::Value as SqlValue, Connection};
use std::collections::BTreeSet;

#[test] // allow_core_test
fn agent_traces_schema_and_explain_query_plan() {
    let (dir, al, n) = (td(), SqlValue::Text("alice".into()), SqlValue::Integer);
    let db_path = dir.path().join("traces.db");
    TraceDb::open(&db_path).unwrap().append("alice", 1, 0, "step.start", json!({})).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let iq = "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='agent_traces'";
    let idxs: BTreeSet<String> =
        conn.prepare(iq).unwrap().query_map([], |r| r.get(0)).unwrap().flatten().collect();
    assert!(idxs.contains("idx_agent_traces_agent_seq"), "{idxs:?}");

    let q = |p: &str, t: &str| format!("{p} FROM agent_traces WHERE agent_id=?1{t}");
    let (a1, a2) = (vec![al.clone(), n(50)], vec![al.clone(), n(0), n(100)]);
    let a3 = vec![al.clone(), n(2000)];
    let summary_in =
        "('step.done', 'model.error', 'turn.done', 'turn.preempted', 'turn.start', 'skills.usage')";
    let cases = [
        ("since", q("SELECT *", " AND seq>?2 ORDER BY seq ASC LIMIT ?3"), a2),
        ("tail", q("SELECT *", " ORDER BY seq DESC LIMIT ?2"), a1),
        ("prune_sub", q("SELECT seq", " ORDER BY seq DESC LIMIT 1 OFFSET ?2"), a3.clone()),
        (
            "prune_noisy_sub",
            q("SELECT seq", &format!(" AND kind NOT IN {summary_in} ORDER BY seq DESC LIMIT 1 OFFSET ?2")),
            a3.clone(),
        ),
        (
            "prune_summary_sub",
            q("SELECT seq", &format!(" AND kind IN {summary_in} ORDER BY seq DESC LIMIT 1 OFFSET ?2")),
            a3,
        ),
        ("prune_del", q("DELETE", " AND seq<=?2"), vec![al.clone(), n(5)]),
        (
            "prune_noisy_del",
            q("DELETE", &format!(" AND kind NOT IN {summary_in} AND seq<=?2")),
            vec![al, n(5)],
        ),
    ];
    for (lbl, sql, args) in cases {
        let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows =
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3)).unwrap();
        let plan: Vec<String> = rows.flatten().collect();
        assert!(plan.iter().any(|p| p.contains("idx_agent_traces_agent_seq")), "{lbl}: {plan:?}");
        let ok = |p: &String| {
            !p.to_ascii_uppercase().contains("TEMP B-TREE")
                && (!p.starts_with("SCAN agent_traces") || p.contains("USING INDEX"))
        };
        assert!(plan.iter().all(ok), "{lbl}: {plan:?}");
    }
    for (lbl, sql, args) in [
        ("since_seq_all", "SELECT * FROM agent_traces WHERE seq>?1 ORDER BY seq ASC LIMIT ?2", vec![n(0), n(100)]),
        ("latest_seq", "SELECT COALESCE(MAX(seq), 0) FROM agent_traces", vec![]),
    ] {
        let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows =
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3)).unwrap();
        let plan: Vec<String> = rows.flatten().collect();
        let ok = |p: &String| {
            let up = p.to_ascii_uppercase();
            !up.contains("TEMP B-TREE") && !up.starts_with("SCAN AGENT_TRACES")
        };
        assert!(plan.iter().all(ok), "{lbl}: {plan:?}");
    }
}

#[test] // allow_core_test
fn trace_latest_seq_and_since_seq_filters_boundaries_and_redaction() {
    let traces = TraceDb::open_in_memory().unwrap();
    assert_eq!(traces.latest_seq().unwrap(), 0);
    assert!(traces.since_seq(0, None, 10).unwrap().is_empty());
    assert!(traces.since_seq(0, Some("alice"), 10).unwrap().is_empty());
    assert!(traces.since_seq(0, Some(""), 10).is_err());
    assert!(traces.since_seq(0, Some("   "), 10).is_err());

    let oai = ["sk", "-proj-", "SinceSeqSecretRedaction1234"].join("");
    let e1 = traces.append("alice", 1, 0, "turn.start", json!({"text": "hi"})).unwrap();
    let e2 = traces.append("bob", 1, 1, "model.thought", json!({"text": "plan"})).unwrap();
    let e3 = traces.append("alice", 1, 1, "model.chunk", json!({"text": "ans"})).unwrap();
    let e4 = traces
        .append("bob", 1, 2, "tool.call", json!({"name": "shell", "api_key": oai}))
        .unwrap();
    let e5 = traces.append("alice", 1, 2, "turn.done", json!({"status": "completed"})).unwrap();

    assert_eq!(traces.latest_seq().unwrap(), e5.seq);
    assert!(traces.since_seq(0, None, 0).unwrap().is_empty());

    let first2 = traces.since_seq(-5, None, 2).unwrap();
    assert_eq!(first2.iter().map(|e| e.seq).collect::<Vec<_>>(), [e1.seq, e2.seq]);

    let rest = traces.since_seq(e2.seq, None, 10).unwrap();
    assert_eq!(rest.iter().map(|e| e.seq).collect::<Vec<_>>(), [e3.seq, e4.seq, e5.seq]);
    assert_eq!(rest.iter().map(|e| e.agent_id.as_str()).collect::<Vec<_>>(), ["alice", "bob", "alice"]);
    let tool_entry = rest.iter().find(|e| e.seq == e4.seq).unwrap();
    let dumped = tool_entry.payload.to_string();
    assert!(!dumped.contains(&oai) && dumped.contains("[REDACTED]"), "{dumped}");

    let alice_all = traces.since_seq(0, Some("alice"), 10).unwrap();
    assert_eq!(alice_all.iter().map(|e| e.seq).collect::<Vec<_>>(), [e1.seq, e3.seq, e5.seq]);
    let alice_after = traces.since_seq(e1.seq, Some("alice"), 1).unwrap();
    assert_eq!(alice_after.iter().map(|e| e.seq).collect::<Vec<_>>(), [e3.seq]);

    assert!(traces.since_seq(traces.latest_seq().unwrap(), None, 10).unwrap().is_empty());
}

#[test] // allow_core_test
fn trace_append_since_tail_and_agent_isolation() {
    let traces = TraceDb::open_in_memory().unwrap();
    for s in 1..=5u32 {
        traces.append("alice", 1, s, "model.chunk", json!({"text": format!("c{s}")})).unwrap();
    }
    traces.append("bob", 1, 1, "model.chunk", json!({"text": "b1"})).unwrap();
    assert!(traces.since("alice", 0, 0).unwrap().is_empty());
    let p1 = traces.since("alice", 0, 2).unwrap();
    let steps = |v: Vec<TraceEntry>| v.into_iter().map(|e| e.step).collect::<Vec<_>>();
    assert_eq!(steps(p1.clone()), [1, 2]);
    assert_eq!(steps(traces.since("alice", p1[1].seq, 10).unwrap()), [3, 4, 5]);
    assert_eq!(steps(traces.tail("alice", 2).unwrap()), [4, 5]);
    assert_eq!(traces.since("bob", 0, 10).unwrap().len(), 1);
    assert!(traces.append("", 1, 1, "turn.start", json!({})).is_err());
    assert!(traces.append("alice", 1, 1, "   ", json!({})).is_err());
    assert_eq!(traces_db_path_for_store(Path::new("/r/s.db")), Path::new("/r/traces.db"));
    assert_eq!(traces_db_path_for_store(Path::new("store.db")), Path::new("traces.db"));
}

#[test] // allow_core_test
fn trace_append_bounded_retention_prunes_on_turn_done_and_preempted() {
    let (traces, max_n) = (TraceDb::open_in_memory().unwrap(), MAX_TRACES_PER_AGENT);
    for i in 0..10u32 {
        traces.append("bob", 1, i, "step.start", json!({"b": i})).unwrap();
    }
    for i in 0..(max_n + 50) {
        traces.append("alice", 1, i as u32, "model.chunk", json!({"idx": i})).unwrap();
    }
    let done =
        traces.append("alice", 1, max_n as u32 + 50, "turn.done", json!({"s": "ok"})).unwrap();
    let r1 = traces.since("alice", 0, 5000).unwrap();
    let chunks1: Vec<_> = r1.iter().filter(|e| e.kind == "model.chunk").collect();
    assert_eq!(chunks1.len(), max_n);
    assert_eq!(chunks1[0].payload["idx"], 50);
    assert_eq!(r1.last().unwrap().seq, done.seq);
    assert_eq!(r1.last().unwrap().kind, "turn.done");
    assert_eq!(traces.since("bob", 0, 50).unwrap().len(), 10);
    for i in 0..15u32 {
        traces.append("alice", 2, i, "model.chunk", json!({"p": i})).unwrap();
    }
    let pre = traces.append("alice", 2, 15, "turn.preempted", json!({"reason": "i"})).unwrap();
    let r2 = traces.since("alice", 0, 5000).unwrap();
    let chunks2: Vec<_> = r2.iter().filter(|e| e.kind == "model.chunk").collect();
    let summary2: Vec<_> =
        r2.iter().filter(|e| matches!(e.kind.as_str(), "turn.done" | "turn.preempted")).collect();
    let l2 = r2.last().unwrap();
    assert_eq!(chunks2.len(), max_n);
    assert_eq!(summary2.len(), 2);
    assert!(l2.seq == pre.seq && l2.kind == "turn.preempted");
}

#[test] // allow_core_test
fn step_done_telemetry_survives_model_chunk_spam_and_caps_at_summary_limit() {
    let traces = TraceDb::open_in_memory().unwrap();
    let mut expected_tokens_in = 0u64;
    for turn in 1..=20u64 {
        traces.append("busy", turn, 0, "turn.start", json!({"user_input": "go"})).unwrap();
        for c in 0..130u32 {
            let kind = if c % 2 == 0 { "model.chunk" } else { "model.thought" };
            traces.append("busy", turn, 1, kind, json!({"text": "x"})).unwrap();
        }
        let ti = 1000 * turn;
        expected_tokens_in += ti;
        traces
            .append(
                "busy",
                turn,
                1,
                "step.done",
                json!({
                    "tokens_in": ti,
                    "tokens_cached": 500 * turn,
                    "tokens_out": 100,
                    "tokens_thought": 50,
                    "model": "model-alpha-high",
                    "ms": 320,
                    "ttft_ms": 45
                }),
            )
            .unwrap();
        traces.append("busy", turn, 1, "turn.done", json!({"status": "completed"})).unwrap();
    }
    let all = traces.since("busy", 0, 5000).unwrap();
    let noisy_count =
        all.iter().filter(|e| matches!(e.kind.as_str(), "model.chunk" | "model.thought")).count();
    let step_dones: Vec<_> = all.iter().filter(|e| e.kind == "step.done").collect();
    let turn_dones: Vec<_> = all.iter().filter(|e| e.kind == "turn.done").collect();
    assert_eq!(noisy_count, MAX_TRACES_PER_AGENT);
    assert_eq!(step_dones.len(), 20);
    assert_eq!(turn_dones.len(), 20);
    let actual_tokens_in: u64 =
        step_dones.iter().filter_map(|e| e.payload["tokens_in"].as_u64()).sum();
    assert_eq!(actual_tokens_in, expected_tokens_in);

    // Summary rows themselves are still bounded at MAX_SUMMARY_TRACES_PER_AGENT.
    for i in 0..MAX_SUMMARY_TRACES_PER_AGENT {
        traces
            .append("cap", (i + 1) as u64, 1, "step.done", json!({"tokens_in": i + 1}))
            .unwrap();
    }
    traces
        .append(
            "cap",
            (MAX_SUMMARY_TRACES_PER_AGENT + 1) as u64,
            1,
            "turn.done",
            json!({"status": "completed"}),
        )
        .unwrap();
    let mut cap_rows = Vec::new();
    let mut cursor = 0i64;
    loop {
        let batch = traces.since_seq(cursor, Some("cap"), 5000).unwrap();
        if batch.is_empty() {
            break;
        }
        cursor = batch.last().unwrap().seq;
        cap_rows.extend(batch);
    }
    assert_eq!(cap_rows.len(), MAX_SUMMARY_TRACES_PER_AGENT);
    assert_eq!(cap_rows[0].payload["tokens_in"], json!(2));
    assert_eq!(cap_rows.last().unwrap().kind, "turn.done");
}

#[tokio::test] // allow_core_test
async fn trace_trajectory_truncates_all_preview_keys() {
    use impromptu_core::{Context, Event};
    use impromptu_tape::trace_db::{TapeTrajectory, MAX_TRACE_PREVIEW_BYTES};
    let dir = td();
    let db_path = dir.path().join("traces.db");
    let traces = TraceDb::open(&db_path).unwrap();
    let mut ctx = Context::default();
    TapeTrajectory::new(traces.clone(), "alice").attach(&mut ctx);
    ctx.set_trusted("principal", json!("alice"));
    ctx.on("emit", ["turn.start"], |_, _| async { Ok(Default::default()) });
    let big = "E".repeat(MAX_TRACE_PREVIEW_BYTES + 200);
    ctx.source(move |sink, _| {
        let big = big.clone();
        async move {
            sink.push(Event::new("turn.start", json!({"user_input": "short", "error": big})));
            sink.push(Event::new("shutdown", serde_json::Value::Null));
        }
    });
    ctx.run().await.unwrap();
    let entries = traces.since("alice", 0, 20).unwrap();
    let ts = entries.iter().find(|e| e.kind == "turn.start").expect("turn.start trace");
    assert_eq!(ts.payload["user_input"], "short");
    assert_eq!(ts.payload["truncated"], true);
    assert!(
        ts.payload["error"].as_str().unwrap().len() <= MAX_TRACE_PREVIEW_BYTES,
        "subsequent key 'error' was not truncated: len={}",
        ts.payload["error"].as_str().unwrap().len()
    );
}

#[test] // allow_core_test
fn skill_usage_schema_queries_summary_and_pruning_isolation() {
    use impromptu_tape::trace_db::{
        format_skill_usage, SkillUsageItem, SkillUsageRecord, SkillUsageSummary,
    };

    let dir = td();
    let db_path = dir.path().join("traces.db");
    let db = TraceDb::open(&db_path).unwrap();
    let items = vec![
        SkillUsageItem {
            skill_name: "rust-readability".into(),
            origin: "fallback".into(),
            source: "/sk/rust/SKILL.md".into(),
            path: Some("/sk/rust/SKILL.md".into()),
            via: Some("/sk".into()),
            mode: "injected".into(),
            trigger: "auto_name".into(),
            matched: Some("rust-readability".into()),
        },
        SkillUsageItem {
            skill_name: "commit".into(),
            origin: "workspace".into(),
            source: "/ws/.agents/skills/commit/SKILL.md".into(),
            path: Some("/ws/.agents/skills/commit/SKILL.md".into()),
            via: Some("/ws/.agents/skills".into()),
            mode: "injected".into(),
            trigger: "user_slash".into(),
            matched: Some("/commit".into()),
        },
    ];
    let rec = db.record_skill_usage("alice", 1, &items).unwrap();
    assert_eq!(rec.len(), 2);
    db.record_skill_usage("alice", 2, &items[..1]).unwrap();
    db.record_skill_usage("alice", 3, &items[..1]).unwrap();
    db.record_skill_usage("bob", 1, &items[1..]).unwrap();

    // Verify EXPLAIN QUERY PLAN uses skill_usage indexes.
    let conn = Connection::open(&db_path).unwrap();
    let plan = |sql: &str, args: Vec<SqlValue>| -> String {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, String>(3))
            .unwrap()
            .flatten()
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let p_agent = plan(
        "SELECT * FROM skill_usage WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2",
        vec![SqlValue::Text("alice".into()), SqlValue::Integer(10)],
    );
    assert!(p_agent.contains("idx_skill_usage_agent_turn"), "plan: {p_agent}");
    let p_skill = plan(
        "SELECT * FROM skill_usage WHERE skill_name = ?1 ORDER BY seq DESC LIMIT ?2",
        vec![SqlValue::Text("commit".into()), SqlValue::Integer(10)],
    );
    assert!(p_skill.contains("idx_skill_usage_skill_agent"), "plan: {p_skill}");

    // Verify filters, summary aggregation, and formatting.
    let alice_t1: Vec<SkillUsageRecord> = db.skill_usage(Some("alice"), None, Some(1), 50).unwrap();
    assert_eq!(alice_t1.len(), 2);
    let rust_all = db.skill_usage(None, Some("rust-readability"), None, 50).unwrap();
    assert_eq!(rust_all.len(), 3);
    let summary: Vec<SkillUsageSummary> = db.skill_usage_summary(None, None, 50).unwrap();
    assert_eq!(summary[0].skill_name, "rust-readability");
    assert_eq!(summary[0].uses, 3);
    assert_eq!(summary[1].agents, vec!["alice", "bob"]);
    let filtered_summary = db.skill_usage_summary(Some("alice"), Some("commit"), 50).unwrap();
    assert_eq!(filtered_summary.len(), 1);
    assert_eq!((filtered_summary[0].skill_name.as_str(), filtered_summary[0].uses), ("commit", 1));
    let fmt = format_skill_usage(&rust_all, &summary);
    assert!(fmt.contains("rust-readability") && fmt.contains("origin=fallback"));

    // Verify skill_usage survives agent_traces MAX_TRACES_PER_AGENT pruning.
    for i in 0..MAX_TRACES_PER_AGENT {
        db.append("alice", (i + 1) as u64, 1, "model.chunk", json!({"text": "x"})).unwrap();
    }
    db.append("alice", (MAX_TRACES_PER_AGENT + 1) as u64, 1, "turn.done", json!({"ms": 1}))
        .unwrap();
    assert_eq!(db.skill_usage(Some("alice"), None, None, 50).unwrap().len(), 4);
}

#[tokio::test] // allow_core_test
async fn trace_db_and_trajectory_scrub_secrets_before_sqlite_write() {
    let tmp = td();
    let db = TraceDb::open(tmp.path().join("traces.db")).unwrap();
    let gh = ["gh", "p_", "TraceDbSecretToken98765432"].join("");
    let oai = ["sk", "-proj-", "TraceDbOpenAi12345678"].join("");

    let appended = db
        .append(
            "a1",
            1,
            1,
            "tool.done",
            json!({
                "api_key": oai,
                "output": format!("{} Bearer {gh}", "pad ".repeat(600))
            }),
        )
        .unwrap();
    let rows = db.tail("a1", 10).unwrap();
    assert_eq!(rows.len(), 1);
    let dumped = format!("{} {}", appended.payload, rows[0].payload);
    assert!(!dumped.contains(&gh) && !dumped.contains(&oai));
    assert!(dumped.contains("[REDACTED]"));

    let items = vec![impromptu_tape::SkillUsageItem {
        skill_name: "auth-check".into(),
        origin: "workspace".into(),
        source: format!("https://u:pw@host.test/skill?token={gh}"),
        path: Some(format!("/tmp/x?api_key={oai}")),
        via: None,
        mode: "injected".into(),
        trigger: format!("Bearer {gh}"),
        matched: Some(oai.clone()),
    }];
    let recs = db.record_skill_usage("a1", 1, &items).unwrap();
    let stored = db.skill_usage(Some("a1"), None, Some(1), 10).unwrap();
    let check = format!("{recs:?} {stored:?}");
    assert!(!check.contains(&gh) && !check.contains(&oai) && !check.contains("u:pw"));
}

#[tokio::test] // allow_core_test
async fn tool_ui_renderer_preserved_in_trace_db_and_trajectory() {
    use crate::common::*;
    use impromptu_core::{Context, Func, Output};
    use impromptu_tape::TapeTrajectory;

    let tmp = td();
    let db = TraceDb::open(tmp.path().join("traces.db")).unwrap();

    let model = Arc::new(MockModel::streamed(vec![
        step(
            vec![],
            0,
            Ok(ModelReply {
                calls: vec![tc("call-1", "safe_bash", json!({"command": "ls -la"}))],
                ..Default::default()
            }),
        ),
        step(vec![], 0, ok_text("done")),
    ]));
    let mut ctx = Context::with_model(model);
    TapeTrajectory::new(db.clone(), "agent-ui").attach(&mut ctx);
    ctx.tool(
        Func::tool(
            json!({
                "name": "safe_bash",
                "description": "Wrapped bash",
                "parameters": { "type": "object", "properties": { "command": { "type": "string" } } }
            }),
            |_inp| async { Ok(Output::text("line1\nline2")) },
        )
        .with_ui_renderer("bash"),
    );
    send_exts(ctx, &["run"], false).run().await.unwrap();

    let rows = db.tail("agent-ui", 20).unwrap();
    let tc_row = rows.iter().find(|r| r.kind == "tool.call").unwrap();
    assert_eq!(tc_row.payload["name"], "safe_bash");
    assert_eq!(tc_row.payload["ui_renderer"], "bash");

    let td_row = rows.iter().find(|r| r.kind == "tool.done").unwrap();
    assert_eq!(td_row.payload["name"], "safe_bash", "payload={}", td_row.payload);
    assert_eq!(td_row.payload["ui_renderer"], "bash", "payload={}", td_row.payload);
}

#[test]
fn traces_db_path_for_store_derives_sibling_traces_db() {
    assert_eq!(
        impromptu_tape::traces_db_path_for_store(std::path::Path::new("/tmp/store.db")),
        std::path::Path::new("/tmp/traces.db")
    );
}

#[test]
fn traces_db_path_for_store_hashes_remote_uris_without_leaking_credentials() {
    let u1 = Path::new(
        "postgres://alice:trace_pw_one@127.0.0.1:55432/impromptu?sslmode=verify-full&sslrootcert=/etc/certs/ca.crt",
    );
    let u2 = Path::new(
        "postgres://alice:trace_pw_two@127.0.0.1:55432/impromptu?sslmode=verify-full&sslrootcert=/etc/certs/ca.crt",
    );
    let u_red = Path::new(
        "postgres://alice:<redacted>@127.0.0.1:55432/impromptu?sslmode=verify-full&sslrootcert=/etc/certs/ca.crt",
    );
    let u_alt = Path::new(
        "postgresql://alice:trace_pw_one@127.0.0.1:55433/alt_app?sslmode=require&schema=alt",
    );
    let p1 = traces_db_path_for_store(u1);
    let p2 = traces_db_path_for_store(u2);
    let p_red = traces_db_path_for_store(u_red);
    let p_alt = traces_db_path_for_store(u_alt);

    let expected_base = std::env::var("IMP_STATE_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
            std::env::var_os("XDG_STATE_HOME")
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .or(fb)
                .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
                .join("impromptu")
        });

    for (p, label) in [(&p1, "p1"), (&p2, "p2"), (&p_red, "p_red"), (&p_alt, "p_alt")] {
        let s = p.to_string_lossy();
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("traces.db"), "{label}: {s}");
        assert!(p.starts_with(&expected_base), "{label}: {s} not under {}", expected_base.display());
        for forbidden in [
            "trace_pw_one",
            "trace_pw_two",
            "postgres:",
            "postgresql:",
            "alice",
            "sslrootcert",
            "<redacted>",
        ] {
            assert!(!s.contains(forbidden), "{label}: leaked '{forbidden}' in {s}");
        }
    }
    assert_eq!(p1, p2, "remote traces.db path must stay stable across password rotation");
    assert_eq!(p1, p_red, "redacted and raw remote URIs must share one traces.db path");
    assert_ne!(p1, p_alt, "distinct remote endpoints must isolate traces.db paths");

    // Defense in depth: opening a raw remote URI directly must fail closed with
    // a redacted error and never create a relative `<scheme>:` directory.
    let raw_uri = Path::new("pgtapeleak://alice:trace_pw_raw@127.0.0.1:55432/app/traces.db");
    let res = TraceDb::open(raw_uri);
    let stray = Path::new("pgtapeleak:");
    let created_stray = stray.exists();
    if created_stray {
        let _ = std::fs::remove_dir_all(stray);
    }
    let err = match res {
        Ok(_) => panic!("TraceDb::open must reject raw remote URI (created_stray={created_stray})"),
        Err(e) => e,
    };
    assert!(!created_stray, "TraceDb::open created relative pgtapeleak: directory");
    assert!(!err.contains("trace_pw_raw"), "password leaked in error: {err}");
    assert!(TraceDb::open_readonly(raw_uri).unwrap().is_none());

    // Even a remote URI whose last path segment is `traces.db` must resolve to a redacted sidecar.
    let sidecar = traces_db_path_for_store(raw_uri);
    let sidecar_s = sidecar.to_string_lossy();
    assert!(
        !sidecar_s.contains("trace_pw_raw") && !sidecar_s.contains("pgtapeleak:"),
        "{sidecar_s}"
    );
}

#[test] // allow_core_test
fn open_readonly_handles_uninitialized_and_concurrent_schema_init() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Barrier,
    };

    let dir = td();

    // 1. 0-byte file created by Connection::open before PRAGMA/DDL must return Ok(None)
    //    without mutating the file or creating WAL sidecars.
    let empty = dir.path().join("empty.db");
    std::fs::File::create(&empty).unwrap();
    assert!(TraceDb::open_readonly(&empty).unwrap().is_none(), "0-byte DB must return Ok(None)");
    assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0);
    assert!(!dir.path().join("empty.db-wal").exists());
    assert!(!dir.path().join("empty.db-shm").exists());

    // 2. WAL-initialized 0-table file (between PRAGMA journal_mode=WAL and SCHEMA_SQL).
    let wal_only = dir.path().join("wal_only.db");
    let wal_conn = Connection::open(&wal_only).unwrap();
    wal_conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    assert!(
        TraceDb::open_readonly(&wal_only).unwrap().is_none(),
        "WAL-only 0-table DB must return Ok(None)"
    );
    drop(wal_conn);

    // 3. Legacy/minimal schema (agent_traces only, without skill_usage) stays readable without
    //    mutating the file, serves empty skill_usage queries, and upgrades cleanly on open().
    let legacy = dir.path().join("legacy.db");
    let legacy_conn = Connection::open(&legacy).unwrap();
    legacy_conn
        .execute_batch(
            "CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, step INTEGER NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);
             INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES ('agent:legacy', 1, 2, 'tool.call', '{\"id\":\"c1\"}', 12345);",
        )
        .unwrap();
    drop(legacy_conn);
    let legacy_bytes = std::fs::read(&legacy).unwrap();
    let legacy_ro = TraceDb::open_readonly(&legacy)
        .unwrap()
        .expect("legacy agent_traces-only DB must remain readable");
    assert_eq!(legacy_ro.latest_seq().unwrap(), 1);
    let legacy_rows = legacy_ro.since_seq(0, None, 10).unwrap();
    assert_eq!(legacy_rows.len(), 1);
    assert_eq!(legacy_rows[0].agent_id, "agent:legacy");
    assert_eq!(legacy_rows[0].kind, "tool.call");
    assert!(legacy_ro.skill_usage(None, None, None, 10).unwrap().is_empty());
    assert!(legacy_ro.skill_usage(Some("agent:legacy"), Some("verify"), Some(1), 10).unwrap().is_empty());
    assert!(legacy_ro.skill_usage_summary(None, None, 10).unwrap().is_empty());
    assert!(legacy_ro.skill_usage_summary(Some("agent:legacy"), Some("verify"), 10).unwrap().is_empty());
    drop(legacy_ro);
    assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes, "open_readonly must not mutate legacy DB");
    assert!(!dir.path().join("legacy.db-wal").exists());
    let upgraded = TraceDb::open(&legacy).unwrap();
    assert_eq!(upgraded.since_seq(0, None, 10).unwrap().len(), 1);
    assert!(upgraded.skill_usage(None, None, None, 10).unwrap().is_empty());
    drop(upgraded);

    // 4. Unrelated SQLite DB must not be silently masked as an uninitialized or legacy traces.db.
    let unrelated = dir.path().join("unrelated.db");
    let other_conn = Connection::open(&unrelated).unwrap();
    other_conn.execute_batch("CREATE TABLE other_table (id INTEGER PRIMARY KEY);").unwrap();
    drop(other_conn);
    let other_db = TraceDb::open_readonly(&unrelated)
        .unwrap()
        .expect("unrelated SQLite DB must not be masked as uninitialized");
    let other_err = other_db.since_seq(0, None, 10).unwrap_err();
    assert!(other_err.contains("no such table: agent_traces"), "{other_err}");
    let other_su_err = other_db.skill_usage(None, None, None, 10).unwrap_err();
    assert!(other_su_err.contains("no such table: skill_usage"), "{other_su_err}");
    let other_sum_err = other_db.skill_usage_summary(None, None, 10).unwrap_err();
    assert!(other_sum_err.contains("no such table: skill_usage"), "{other_sum_err}");

    // 5. Corrupt non-SQLite file must fail closed.
    let corrupt = dir.path().join("corrupt.db");
    std::fs::write(&corrupt, b"not a valid sqlite database header").unwrap();
    assert!(TraceDb::open_readonly(&corrupt).err().is_some(), "corrupt DB must fail closed");

    // 6. Fully initialized empty traces.db opens cleanly and serves empty queries;
    //    re-opening while another writer holds BEGIN EXCLUSIVE avoids taking a write lock.
    let init_db = dir.path().join("init.db");
    drop(TraceDb::open(&init_db).unwrap());
    let ro = TraceDb::open_readonly(&init_db).unwrap().expect("initialized DB must open");
    assert!(ro.since_seq(0, None, 10).unwrap().is_empty());
    assert!(ro.skill_usage(None, None, None, 10).unwrap().is_empty());
    drop(ro);
    let lock_conn = Connection::open(&init_db).unwrap();
    lock_conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let reopened = TraceDb::open(&init_db).unwrap();
    assert!(reopened.since_seq(0, None, 10).unwrap().is_empty());
    drop(reopened);
    lock_conn.execute_batch("COMMIT;").unwrap();
    drop(lock_conn);

    // 7. Concurrent TraceDb::open + append vs TraceDb::open_readonly must never observe
    //    `no such table: agent_traces` or `no such table: skill_usage`.
    for i in 0..32 {
        let p = dir.path().join(format!("race-{i}.db"));
        let pw = p.clone();
        let barrier = Arc::new(Barrier::new(2));
        let bw = Arc::clone(&barrier);
        let done = Arc::new(AtomicBool::new(false));
        let dw = Arc::clone(&done);
        let writer = std::thread::spawn(move || {
            bw.wait();
            let db = TraceDb::open(&pw).unwrap();
            db.append("agent:race", 0, 0, "app.start", json!({"i": i})).unwrap();
            dw.store(true, Ordering::Release);
        });
        barrier.wait();
        let mut saw_row = false;
        loop {
            let writer_done = done.load(Ordering::Acquire) || writer.is_finished();
            if let Some(db) = TraceDb::open_readonly(&p).unwrap() {
                let rows = db.since_seq(0, None, 10).unwrap();
                let _ = db.skill_usage_summary(None, None, 10).unwrap();
                if !rows.is_empty() {
                    saw_row = true;
                    break;
                }
            }
            if writer_done {
                break;
            }
            std::thread::yield_now();
        }
        writer.join().unwrap();
        assert!(saw_row, "race-{i}: expected appended row after writer finished");
    }
}
