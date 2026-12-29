//! Behavioral, RPC contract, and v2 `package.toml` tests for `packages/insights/`.

mod common {
    pub use agent_test_common::{s_ctx as ctx_m, tc};
    use impromptu_core::plugin::{register_builtin_plugins, BuiltinEntry};
    pub use impromptu_core::{Context, Event, Func, Input, Output};
    use impromptu_insights::{SkillUsageRecord, SkillUsageSummary, TraceEntry, TraceSource};
    use impromptu_tape::trace_db::TraceDb;
    pub use impromptu_tape::Tape;
    pub use impromptu_turn::{FuncToolExt, ModelReply, ToolCall};
    pub use serde_json::{json, Value};
    pub use std::path::{Path, PathBuf};
    use std::sync::Once;

    /// Registers in-process `impromptu-tape` (with `sqlite` feature) so `TapeRpcTraceClient`
    /// queries `traces.db` over live `tape/*` JSON-RPC across isolated test sandboxes.
    pub fn ensure_tape_rpc_builtin() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            register_builtin_plugins(vec![BuiltinEntry::new(
                "tape",
                "impromptu-tape",
                Some(impromptu_tape::TAPE_PLUGIN_TOML),
                |launch, r, w| async move {
                    let cfg = impromptu_tape::TapeEnvConfig::from_env_map(&launch.spec.env);
                    impromptu_tape::stdio_plugin::run_plugin_io(r, w, cfg).await
                },
            )]);
        });
    }

    /// Adapter bridging an in-memory `impromptu_tape::TraceDb` fixture to `TraceSource`.
    pub struct DbTraceSource<'a>(pub &'a TraceDb);

    fn cvt_entry(e: impromptu_tape::TraceEntry) -> TraceEntry {
        serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap()
    }

    impl TraceSource for DbTraceSource<'_> {
        fn since_seq(
            &self,
            after_seq: i64,
            agent_id: Option<&str>,
            limit: usize,
        ) -> Result<Vec<TraceEntry>, String> {
            Ok(self.0.since_seq(after_seq, agent_id, limit)?.into_iter().map(cvt_entry).collect())
        }

        fn tail(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<TraceEntry>, String> {
            let rows = match agent_id {
                Some(aid) => self.0.tail(aid, limit)?,
                None => self.0.tail_all(limit)?,
            };
            Ok(rows.into_iter().map(cvt_entry).collect())
        }

        fn skill_usage(
            &self,
            agent_id: Option<&str>,
            limit: usize,
        ) -> Result<(Vec<SkillUsageRecord>, Vec<SkillUsageSummary>), String> {
            let u: Vec<SkillUsageRecord> = serde_json::from_value(
                serde_json::to_value(self.0.skill_usage(agent_id, None, None, limit)?).unwrap(),
            )
            .unwrap();
            let s: Vec<SkillUsageSummary> = serde_json::from_value(
                serde_json::to_value(self.0.skill_usage_summary(agent_id, None, limit)?).unwrap(),
            )
            .unwrap();
            Ok((u, s))
        }

        fn skill_telemetry_traces(
            &self,
            after_seq: i64,
            agent_id: Option<&str>,
            limit: usize,
        ) -> Result<Vec<TraceEntry>, String> {
            Ok(self
                .0
                .skill_telemetry_traces(after_seq, agent_id, limit)?
                .into_iter()
                .map(cvt_entry)
                .collect())
        }
    }

    pub fn as_source(db: &TraceDb) -> DbTraceSource<'_> {
        DbTraceSource(db)
    }

    pub fn td() -> tempfile::TempDir {
        ensure_tape_rpc_builtin();
        tempfile::tempdir().unwrap()
    }

    pub fn ok_text(t: &str) -> Result<ModelReply, String> {
        Ok(ModelReply { text: t.into(), ..Default::default() })
    }

    pub fn tok_r(t: &str, calls: Vec<ToolCall>, ti: u64, to: u64) -> Result<ModelReply, String> {
        Ok(ModelReply {
            text: t.into(),
            calls,
            meta: [("tokens_in".into(), json!(ti)), ("tokens_out".into(), json!(to))]
                .into_iter()
                .collect(),
            ..Default::default()
        })
    }

    pub fn simple_tool<F, Fut>(name: &str, props: Value, f: F) -> Func
    where
        F: Fn(Input) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Output, String>> + Send + 'static,
    {
        Func::tool(
            json!({"name": name, "description": name, "parameters": {"type": "OBJECT", "properties": props}}),
            f,
        )
    }

    pub fn send_exts(mut ctx: Context, texts: &[&str], shutdown: bool) -> Context {
        if ctx.run_driver().is_none() {
            impromptu_turn::Turn::default().register(&mut ctx);
        }
        let mut evs: Vec<_> = texts
            .iter()
            .map(|t| Event::new("external", json!({"source": "u", "text": t})))
            .collect();
        if shutdown {
            evs.push(Event::new("shutdown", Value::Null));
        }
        ctx.source(move |sink, _| {
            let evs = evs.clone();
            async move {
                for e in evs {
                    sink.push(e);
                }
            }
        });
        ctx
    }

    pub fn walk_find(root: &Path, file: &str) -> Option<PathBuf> {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.file_name().and_then(|n| n.to_str()) == Some(file) && p.is_file() {
                    return Some(p);
                }
                if p.is_dir() {
                    stack.push(p);
                }
            }
        }
        None
    }

    pub fn find_insights_bin() -> PathBuf {
        if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-insights") {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return pb;
            }
        }
        if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
            let root = PathBuf::from(srcdir);
            if let Some(found) = walk_find(&root, "impromptu-insights") {
                return found;
            }
        }
        panic!("impromptu-insights binary not found in CARGO_BIN_EXE or TEST_SRCDIR");
    }

    pub fn find_tape_bin() -> Option<PathBuf> {
        if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
            let root = PathBuf::from(srcdir);
            if let Some(found) = walk_find(&root, "impromptu-tape") {
                return Some(found);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            for anc in exe.ancestors().skip(1).take(3) {
                let cand = anc.join("impromptu-tape");
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }
}

mod friction_test;
mod rpc_contract_test;
mod skill_telemetry_test;

use impromptu_core::pkg::{
    parse_package_manifest_str, validate_package_manifest, validate_slot_submanifest,
    AgentSlotRole, SlotKind, TrustRing,
};
use impromptu_insights::{
    insights_graph_schemas, register_insights_graph_schemas, traces_db_path_for_store,
    EDGE_IDEA_DISMISSED_BY, EDGE_IDEA_PROMOTED_TO, INSIGHTS_PACKAGE_TOML, INSIGHTS_PLUGIN_TOML,
    KIND_IDEA,
};
use impromptu_store::GraphSchemaRegistry;
use std::path::Path;
use std::sync::Mutex;

static IMP_STATE_DIR_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn insights_package_manifest_and_slot_submanifest_pass_strict_v2_validation() {
    let pkg = parse_package_manifest_str(INSIGHTS_PACKAGE_TOML).expect("parse package.toml");
    assert_eq!(pkg.schema_version, 2);
    assert_eq!(pkg.name, "insights");
    assert_eq!(pkg.namespace, "insights");
    assert_eq!(pkg.slots.agent.len(), 1);
    assert_eq!(pkg.slots.agent[0].id, "insights");
    assert_eq!(pkg.slots.agent[0].role, AgentSlotRole::Bridge);
    assert_eq!(pkg.slots.agent[0].manifest, "agent/insights/plugin.toml");

    validate_package_manifest(&pkg, TrustRing::Ring1a, &[], false).expect("validate Ring1a package.toml");
    validate_package_manifest(&pkg, TrustRing::Ring1b, &[], false).expect("validate Ring1b package.toml");

    let sub = validate_slot_submanifest(
        &pkg,
        SlotKind::Agent,
        Some("insights"),
        Some(AgentSlotRole::Bridge),
        TrustRing::Ring1a,
        INSIGHTS_PLUGIN_TOML,
    )
    .expect("validate agent/insights/plugin.toml");
    assert_eq!(sub.name.as_deref(), Some("insights"));
    assert_eq!(
        sub.capabilities.emit_allow,
        vec!["insights.idea_proposed".to_string(), "insights.skill_prune_audit".to_string()]
    );
    assert_eq!(sub.groups.len(), 2);
}

#[test]
fn insights_graph_schemas_and_remote_uri_redaction_are_idempotent() {
    let (nodes, edges) = insights_graph_schemas().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(edges.len(), 2);
    let mut reg = GraphSchemaRegistry::new();
    register_insights_graph_schemas(&mut reg).unwrap();
    register_insights_graph_schemas(&mut reg).unwrap();
    assert!(reg.node_schema(KIND_IDEA).is_some());
    assert!(reg.node_schema("decision").is_some());
    assert!(reg.edge_schema(EDGE_IDEA_PROMOTED_TO).is_some());
    assert!(reg.edge_schema(EDGE_IDEA_DISMISSED_BY).is_some());

    let raw_uri = Path::new("postgres://alice:secret_pw_42@db.example.com:5432/app/traces.db?password=qp9");
    let rotated = Path::new("postgres://alice:other_pw_99@db.example.com:5432/app/traces.db?password=qp0");
    {
        let _guard = IMP_STATE_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(traces_db_path_for_store(raw_uri), traces_db_path_for_store(rotated));
        assert_eq!(
            traces_db_path_for_store(raw_uri),
            impromptu_tape::traces_db_path_for_store(raw_uri),
        );
    }
    let fric_err = impromptu_insights::diagnose_friction(&impromptu_insights::FrictionDiagnosisInput {
        store_path: Some(raw_uri.to_string_lossy().into_owned()),
        ..Default::default()
    })
    .expect_err("missing remote sidecar traces.db must fail closed");
    assert!(
        !fric_err.contains("secret_pw_42")
            && !fric_err.contains("qp9")
            && !fric_err.contains("postgres:"),
        "leaked URI credential in error: {fric_err}"
    );
}

/// R1 parity suite:
/// - Real `impromptu_tape::Tape` session under `<state_dir>/trajectories/<dir>/` exercising flat
///   `<state_dir>/blobs/<sha>.json` `$blob` spills, `plugin_state_delta` (`set` + `removed` + blob
///   values), `input_messages_prefix`, and `skills.turn_usage`, asserted 1:1 against
///   `impromptu_tape::read_tape_log`, plus forked child-tape `parent_node_id` and cycle errors in
///   `extract_branch` (P1.1, P1.2, P1.3, P2.1).
/// - `infer_partition_root` parity for `<state_dir>/trajectories/<dir>/sess.jsonl`, empty
///   `state_dir`, and relative filenames (P1.5).
/// - `traces_db_path_for_store` `IMP_STATE_DIR` parity with both
///   `impromptu_tape::traces_db_path_for_store` and `impromptu_store::resolve_store_sidecar_path`
///   (P1.4).
/// - Fail-closed `permission denied` (`InvalidParams`) on `insights/diagnose_friction` and
///   `insights/distill_dream` when `store_alias` is combined with `store_path` or `tape_path` (P0).
/// - `insights/skill_telemetry` `limit: 0` fetches full `DEFAULT_TELEMETRY_TRACE_LIMIT` (`5_000`)
///   rows and enforces truncation window filtering on out-of-window `skill_usage` rows (P1.7).
/// - `Lightbulb` store-trust parity via `classify_turn_store_trust`: commits on a personal-remote
///   primary while failing closed on malformed `stores` / unscoped non-primary shared store (P1.6).
/// - Atomic `config/reload` rollback on invalid sibling group and partition `__delta.reset`
///   clearing stale `plugin_state` (P2.3).
#[tokio::test]
async fn r1_tape_io_partition_guard_trust_and_telemetry_limit_parity() {
    use impromptu_core::plugin::{
        ConfigReloadParams, EventParams, GroupConfigEntry, HelloParams, HelloReply, ShutdownParams,
        CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_core::{CancellationToken, EventQueue, Plugin};
    use impromptu_insights::{
        extract_branch, extract_skills_usage_from_state, infer_partition_root,
        read_tape_log as insights_read_tape_log, run_plugin_io, InsightsEnvConfig, Lightbulb,
        SkillTelemetryInput, SkillTelemetryReport, TapeHeader, TapeLog, TapeNode, TapeRecord,
        LIGHTBULB_NAME, METHOD_INSIGHTS_DIAGNOSE_FRICTION, METHOD_INSIGHTS_DISTILL_DREAM,
        METHOD_INSIGHTS_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_NAME,
    };
    use impromptu_store::adapter::StoreAccessMode;
    use impromptu_store::tools::{StoreRouter, StoreSlot};
    use impromptu_store::{in_memory_store, resolve_store_sidecar_path, Caller, NodeQuery};
    use impromptu_tape::trace_db::{SkillUsageItem as TapeSkillUsageItem, TraceDb};
    use impromptu_turn::{ContextTurnExt, InputTurnExt, OutputTurnExt};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use tokio::io::BufReader;

    common::ensure_tape_rpc_builtin();
    let tmp = common::td();

    // 1. Real `Tape::session` under `<state>/trajectories/<dir>/` with >2 KiB `$blob` payload,
    //    multi-turn `input_messages_prefix`, `plugin_state_delta` (`set` + `removed` + >2 KiB
    //    blobbed state value), and `skills.turn_usage`.
    let state_root = tmp.path().join("state_root");
    let big_reply_1 = format!("reply-1-{}", "A".repeat(4096));
    let big_reply_2 = format!("reply-2-{}", "B".repeat(4096));
    let big_state_blob = "S".repeat(3200);
    let (base_ctx, _) = common::ctx_m(vec![
        common::ok_text(&big_reply_1),
        common::ok_text(&big_reply_2),
    ]);
    let mut ctx = common::send_exts(base_ctx, &["first turn", "second turn"], true);
    ctx.on("parity_skills_state", ["turn.start"], move |i, _| {
        let blob = big_state_blob.clone();
        async move {
            let out = if i.turn() == 1 {
                common::Output::default()
                    .with_plugin_state("ephemeral", &json!("drop-on-turn-2"))
                    .with_plugin_state(
                        "skills",
                        &json!({
                            "turn_usage": [{
                                "name": "verify",
                                "origin": "override",
                                "source": "workspace",
                                "path": "/repo/skills/verify/SKILL.md",
                                "via": "$verify",
                                "mode": "injected",
                                "trigger": "user_dollar",
                                "matched": "verify"
                            }],
                            "loaded": ["verify"]
                        }),
                    )
            } else {
                let mut o = common::Output::default()
                    .with_plugin_state("big_slot", &json!({ "blob": blob }))
                    .with_plugin_state(
                        "skills",
                        &json!({
                            "turn_usage": [{
                                "name": "review",
                                "origin": "builtin",
                                "source": "global",
                                "mode": "deduped",
                                "trigger": "turn_match",
                                "matched": "review"
                            }],
                            "loaded": ["verify", "review"]
                        }),
                    );
                o.state_patch.insert("ephemeral".into(), None);
                o
            };
            Ok(out)
        }
    });
    let tape_path = common::Tape::session(&state_root, "parity-sess").run(&mut ctx).await.unwrap();
    assert!(
        tape_path
            .parent()
            .and_then(|p| p.parent())
            .is_some_and(|gd| gd == state_root.join("trajectories")),
        "expected <state>/trajectories/<dir>/sess.jsonl, got {}",
        tape_path.display()
    );
    let raw_jsonl = std::fs::read_to_string(&tape_path).unwrap();
    assert!(raw_jsonl.contains("\"$blob\""), "expected $blob spill in recorded tape");
    assert!(
        raw_jsonl.contains("\"plugin_state_delta\""),
        "expected plugin_state_delta in recorded tape"
    );
    assert!(
        raw_jsonl.contains("\"input_messages_prefix\""),
        "expected input_messages_prefix in recorded tape"
    );
    assert!(
        state_root.join("blobs").is_dir(),
        "expected flat blobs under <state>/blobs for <state>/trajectories/<dir>/ tape"
    );

    let want = impromptu_tape::read_tape_log(&tape_path).expect("tape::read_tape_log");
    let got = insights_read_tape_log(&tape_path).expect("insights::read_tape_log");
    assert_eq!(got.header.session_id, want.header.session_id);
    assert_eq!(got.header.parent_node_id, want.header.parent_node_id);
    assert_eq!(got.nodes.len(), want.nodes.len());
    for (idx, (g, w)) in got.nodes.iter().zip(want.nodes.iter()).enumerate() {
        assert_eq!(g.id, w.id, "node {idx} id");
        assert_eq!(g.parent_id, w.parent_id, "node {idx} parent_id");
        assert_eq!(g.record.kind, w.record.kind, "node {idx} kind");
        assert_eq!(g.record.input, w.record.input, "node {idx} input");
        assert_eq!(g.record.output, w.record.output, "node {idx} output");
        assert_eq!(g.record.plugin_state, w.record.plugin_state, "node {idx} plugin_state");
    }

    // P1.3: `turn_usage` preserves full metadata (origin/via/mode/trigger/matched).
    let last_skills = &got.nodes.last().unwrap().record.plugin_state["skills"];
    let ex = extract_skills_usage_from_state(last_skills);
    assert_eq!(ex.items.len(), 1);
    assert_eq!(ex.items[0].skill_name, "review");
    assert_eq!(ex.items[0].origin, "builtin");
    assert_eq!(ex.items[0].mode, "deduped");
    assert_eq!(ex.items[0].trigger, "turn_match");
    assert_eq!(ex.items[0].matched.as_deref(), Some("review"));
    assert!(
        !got.nodes.last().unwrap().record.plugin_state.contains_key("ephemeral"),
        "plugin_state_delta.removed must delete 'ephemeral'"
    );

    // P2.1: `extract_branch` allows forked child root pointing to `header.parent_node_id` and
    // rejects cycles in `parent_id`.
    let forked_log = TapeLog {
        header: TapeHeader {
            session_id: Some("child".into()),
            parent_node_id: Some("parent:turn-3".into()),
            ..Default::default()
        },
        nodes: vec![
            TapeNode {
                id: Some("child:1".into()),
                parent_id: Some("parent:turn-3".into()),
                record: TapeRecord { kind: "turn.done".into(), ..Default::default() },
            },
            TapeNode {
                id: Some("child:2".into()),
                parent_id: Some("child:1".into()),
                record: TapeRecord { kind: "turn.done".into(), ..Default::default() },
            },
        ],
    };
    assert_eq!(extract_branch(&forked_log, Some("child:2")).unwrap().len(), 2);
    let cyclic_log = TapeLog {
        header: TapeHeader::default(),
        nodes: vec![
            TapeNode {
                id: Some("a".into()),
                parent_id: Some("b".into()),
                record: TapeRecord { kind: "turn.done".into(), ..Default::default() },
            },
            TapeNode {
                id: Some("b".into()),
                parent_id: Some("a".into()),
                record: TapeRecord { kind: "turn.done".into(), ..Default::default() },
            },
        ],
    };
    assert!(
        extract_branch(&cyclic_log, Some("a")).unwrap_err().contains("cycle in tape parent_id")
    );

    // 2. P1.5: `infer_partition_root` unwraps `<state>/trajectories/<agent>/sess.jsonl` and empty
    //    `explicit_state_dir`.
    assert_eq!(infer_partition_root(None, Some(&tape_path)), Some(state_root.clone()));
    assert_eq!(
        infer_partition_root(Some(Path::new("")), Some(&tape_path)),
        Some(state_root.clone())
    );
    assert_eq!(
        infer_partition_root(None, Some(Path::new("solo.jsonl"))),
        Some(std::path::PathBuf::from("."))
    );

    // 3. P1.4: `traces_db_path_for_store` honors `IMP_STATE_DIR` identically with tape & store.
    let custom_state = tmp.path().join("custom_imp_state");
    let remote = Path::new("postgres://u:pw@db.example.com:5432/prod");
    let (ins_remote, tape_remote, store_remote) = {
        let _guard = IMP_STATE_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_state = std::env::var_os("IMP_STATE_DIR");
        std::env::set_var("IMP_STATE_DIR", &custom_state);
        let ins_r = traces_db_path_for_store(remote);
        let tape_r = impromptu_tape::traces_db_path_for_store(remote);
        let store_r = resolve_store_sidecar_path(remote, "traces.db");
        match prev_state {
            Some(v) => std::env::set_var("IMP_STATE_DIR", v),
            None => std::env::remove_var("IMP_STATE_DIR"),
        }
        (ins_r, tape_r, store_r)
    };
    assert!(ins_remote.starts_with(&custom_state), "{ins_remote:?}");
    assert_eq!(ins_remote, tape_remote);
    assert_eq!(ins_remote, store_remote);

    // 4. P0 + P1.7 + P2.3 over live OOP `run_plugin_io`.
    let personal_store = tmp.path().join("personal.db");
    let tdb = TraceDb::open(traces_db_path_for_store(&personal_store)).unwrap();
    // Out-of-window ancient `skill_usage` row followed (after a 15ms sleep so subsequent rows
    // carry a strictly later `created_at`) by 5,005 telemetry rows. With `limit: 0` (= 5,000),
    // all 5,000 latest rows are scanned (`truncated == true`) and the out-of-window `ancient_skill`
    // usage row is excluded by the `min_ts..=max_ts` window.
    tdb.record_skill_usage(
        "agent-lim",
        0,
        &[TapeSkillUsageItem {
            skill_name: "ancient_skill".into(),
            mode: "injected".into(),
            trigger: "turn_match".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    // Sleep briefly so subsequent rows have strictly higher `created_at` ms.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    for i in 1..=5_005u64 {
        tdb.append(
            "agent-lim",
            i,
            0,
            "turn.start",
            json!({ "turn": i, "user_input": "ping" }),
        )
        .unwrap();
    }
    drop(tdb);

    let cfg = InsightsEnvConfig {
        store_path: Some(personal_store.clone()),
        tape_path: Some(tape_path.clone()),
        state_dir: Some(state_root.clone()),
        principal: Some("agent-lim".into()),
        ..Default::default()
    };
    let (c_in, p_in) = tokio::io::duplex(64 * 1024);
    let (p_out, c_out) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move { run_plugin_io(p_in, p_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "agent-lim".into(),
                runtime_id: 1,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // P0: `store_alias` + (`tape_path` | `store_path`) MUST fail closed with `InvalidParams`.
    for method in [METHOD_INSIGHTS_DIAGNOSE_FRICTION, METHOD_INSIGHTS_DISTILL_DREAM] {
        for bad in [
            json!({ "store_alias": "team-a", "tape_path": tape_path.to_string_lossy() }),
            json!({ "store_alias": "team-a", "store_path": personal_store.to_string_lossy() }),
        ] {
            let err = peer
                .call(method, bad.clone(), None, None)
                .await
                .expect_err("store_alias + explicit path must be denied");
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "{method} {bad}: {err:?}");
            assert!(
                err.message.contains("permission denied"),
                "{method} {bad}: unexpected error {err:?}"
            );
        }
    }

    // P1.7: `insights/skill_telemetry` with `limit: 0` fetches 5,000 rows (`truncated == true`)
    // and filters out `ancient_skill` from before the truncated window.
    let tel: SkillTelemetryReport = peer
        .call_typed(
            METHOD_INSIGHTS_SKILL_TELEMETRY,
            &SkillTelemetryInput {
                store_path: Some(personal_store.to_string_lossy().into_owned()),
                agent_id: Some("agent-lim".into()),
                limit: 0,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tel.trace_entries_scanned, 5_000, "limit=0 must fetch 5,000 telemetry rows");
    assert_eq!(tel.total_injections, 0, "out-of-window injections must be pruned on truncation");
    assert!(
        !tel.skills.iter().any(|s| s.skill_name == "ancient_skill"),
        "out-of-window ancient_skill must be filtered when truncated: {:?}",
        tel.skills
    );

    // P2.3: Atomic `config/reload` — invalid `skill_prune_audit` config must not mutate `lightbulb`.
    let reload_err = peer
        .call_typed::<_, Value>(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([
                    (
                        LIGHTBULB_NAME.into(),
                        GroupConfigEntry { enabled: false, config: json!({}) },
                    ),
                    (
                        SKILL_PRUNE_AUDIT_NAME.into(),
                        GroupConfigEntry {
                            enabled: true,
                            config: json!({ "unknown_bad_key": 1 }),
                        },
                    ),
                ]),
            },
            None,
            None,
        )
        .await
        .expect_err("invalid sibling group config must fail reload");
    assert_eq!(reload_err.code, RpcErrorCode::InvalidParams.code());
    // Lightbulb remains enabled after failed atomic reload.
    for _ in 0..2 {
        let _: Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({ "name": "bash", "ok": false, "error": "exit 1" }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let td_res: impromptu_core::plugin::EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 1,
                payload: json!({ "turn": 1, "status": "ok", "dry_run": true }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(td_res.emit.len(), 1, "lightbulb must stay enabled after rolled-back reload");

    // Also verify partition-scoped `__delta.reset = true` clears stale slot `plugin_state` (P2.3).
    {
        use impromptu_core::plugin::lifecycle::EventEnvelope;
        let team_trusted = BTreeMap::from([(
            "turn_store".into(),
            json!({
                "origin_alias": "team-reset",
                "origin_profile": "shared",
                "origin_remote": true,
                "acl_hash": "r1",
                "allowed_read": ["team-reset"],
                "allowed_write": []
            }),
        )]);
        let _: impromptu_core::plugin::EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventEnvelope::from_parts(
                    &EventParams {
                        kind: "turn.start".into(),
                        turn: 10,
                        payload: json!({ "turn": 10 }),
                        state: Some(json!({
                            "plugin_state": {
                                "lightbulb.signals": {
                                    "turns_observed": 5,
                                    "buckets": {},
                                    "proposed_keys": ["stale_key"]
                                }
                            }
                        })),
                        state_meta: None,
                    },
                    team_trusted.clone(),
                ),
                None,
                None,
            )
            .await
            .unwrap();
        let reset_res: impromptu_core::plugin::EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventEnvelope::from_parts(
                    &EventParams {
                        kind: "turn.done".into(),
                        turn: 10,
                        payload: json!({ "turn": 10, "status": "ok", "dry_run": true }),
                        state: Some(json!({
                            "__delta": { "reset": true },
                            "plugin_state": {}
                        })),
                        state_meta: None,
                    },
                    team_trusted,
                ),
                None,
                None,
            )
            .await
            .unwrap();
        let patched = &reset_res.state_patch["lightbulb.signals"].as_ref().unwrap();
        assert_eq!(patched["turns_observed"], json!(1), "stale plugin_state must be cleared on reset: {patched}");
        assert!(
            patched["proposed_keys"].as_array().is_none_or(|a| a.is_empty()),
            "stale proposed_keys leaked across __delta.reset: {patched}"
        );
    }

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    drop(peer);
    srv.await.unwrap().unwrap();

    // 5. P1.6: In-process `Lightbulb` uses `classify_turn_store_trust` — allows a personal-remote
    //    primary (`profile: "personal", remote: true`) and fails closed on an unscoped single
    //    shared store omitting `primary: true`.
    let remote_personal = in_memory_store();
    let router_ok = StoreRouter::from_stores(vec![StoreSlot {
        alias: "my-cloud".into(),
        store: remote_personal.clone(),
        default_caller: Caller::new("agent:lead"),
        primary: true,
    }])
    .unwrap()
    .with_mode("my-cloud", StoreAccessMode::Rw);
    let mut ctx_ok = common::Context::new();
    ctx_ok.enable_memory_state();
    ctx_ok.extensions.insert(router_ok);
    ctx_ok.set_trusted(
        "stores",
        json!({
            "my-cloud": { "primary": true, "mode": "rw", "profile": "personal", "remote": true }
        }),
    );
    ctx_ok.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "my-cloud",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["my-cloud"],
            "allowed_write": ["my-cloud"]
        }),
    );
    Lightbulb::default()
        .with_store(remote_personal.clone())
        .with_principal("agent:lead")
        .register(&mut ctx_ok)
        .unwrap();
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    for _ in 0..2 {
        ctx_ok
            .dispatch_turn_event(
                common::Event::new(
                    "tool.done",
                    json!({ "name": "bash", "ok": false, "error": "exit 2" }),
                ),
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
    }
    ctx_ok
        .dispatch_turn_event(
            common::Event::new("turn.done", json!({ "turn": 1, "status": "ok" })),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert_eq!(
        remote_personal
            .node_query(NodeQuery { tags: vec![KIND_IDEA.into()], ..Default::default() })
            .unwrap()
            .len(),
        1,
        "personal-remote primary must NOT be misclassified as shared"
    );

    // Malformed `stores` trust payload fails closed (0 writes into attached personal store).
    let attached_personal = in_memory_store();
    let mut ctx_bad = common::Context::new();
    ctx_bad.enable_memory_state();
    ctx_bad.set_trusted("stores", json!("malformed-not-an-object"));
    Lightbulb::default()
        .with_store(attached_personal.clone())
        .with_principal("agent:lead")
        .register(&mut ctx_bad)
        .unwrap();
    for _ in 0..2 {
        ctx_bad
            .dispatch_turn_event(
                common::Event::new(
                    "tool.done",
                    json!({ "name": "bash", "ok": false, "error": "exit 2" }),
                ),
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
    }
    ctx_bad
        .dispatch_turn_event(
            common::Event::new("turn.done", json!({ "turn": 1, "status": "ok" })),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert!(
        attached_personal
            .node_query(NodeQuery { tags: vec![KIND_IDEA.into()], ..Default::default() })
            .unwrap()
            .is_empty(),
        "malformed stores metadata must fail closed"
    );

    // Unscoped single shared store omitting `primary: true` also fails closed against writing to
    // the attached personal store (`primary_store_entry` falls back to the first entry -> shared).
    let attached_personal2 = in_memory_store();
    let mut ctx_unscoped_shared = common::Context::new();
    ctx_unscoped_shared.enable_memory_state();
    ctx_unscoped_shared.set_trusted(
        "stores",
        json!({
            "team-only": { "mode": "rw", "profile": "shared" }
        }),
    );
    Lightbulb::default()
        .with_store(attached_personal2.clone())
        .with_principal("agent:lead")
        .register(&mut ctx_unscoped_shared)
        .unwrap();
    for _ in 0..2 {
        ctx_unscoped_shared
            .dispatch_turn_event(
                common::Event::new(
                    "tool.done",
                    json!({ "name": "bash", "ok": false, "error": "exit 2" }),
                ),
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
    }
    ctx_unscoped_shared
        .dispatch_turn_event(
            common::Event::new("turn.done", json!({ "turn": 1, "status": "ok" })),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert!(
        attached_personal2
            .node_query(NodeQuery { tags: vec![KIND_IDEA.into()], ..Default::default() })
            .unwrap()
            .is_empty(),
        "unscoped single shared store omitting primary:true must fail closed"
    );
}
