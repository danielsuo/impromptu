//! Integration tests for headless I/O (`--output-format text|json|jsonl`, `--output-schema`,
//! remote HTTP `/events`, `emit --stdio` JSONL loops, and resume/fork tape recording).

use agent_test_common as common;
use clap::Parser;
use impromptu_turn::ContextTurnExt;
mod headless_replay_test;
mod role_inheritance_test;

use common::{
    agent_cmd, find_tapes, oss_plugins_toml, parse_jsonl, parse_run_outcome, read_tape_summary,
    run_agent_ok, run_cfg_ok, write_exec_model_config, write_file, MockModel,
};
use impromptu_core::Context;
use impromptu::runtime::plugin_fs::load_plugins_from_roots;
use impromptu_core::plugin::{Capability, CapabilitySet, EmitMsg, METHOD_AGENT_PING, METHOD_EVENT_EMIT};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use serde_json::json;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::BufReader;
use tokio::process::Command as TokioCommand;

async fn assert_offline_replay(dir: &Path, cfg: &Path, tape: &Path) {
    let _ = (std::fs::remove_file(dir.join("model.sh")), std::fs::remove_file(cfg));
    let summary = read_tape_summary(tape);
    assert_eq!(summary.turn_done_count, 1);
}

#[test] // allow_core_test
fn imp_run_and_spawn_json_format_emit_clean_stdout_without_banners() {
    let tmp = tempfile::tempdir().unwrap();
    let args = ["--output-format", "json", "run", "-p", "hi"];
    let out = run_agent_ok(tmp.path(), &tmp.path().join("st"), &args);
    let s = String::from_utf8(out.stdout).unwrap();
    let r = parse_run_outcome(s.as_bytes());
    assert!(!s.contains("[imp]") && !s.contains("[agent]") && s.lines().count() == 1);
    let echoed = r.output.as_ref().and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        r.ok && r.tokens_in >= 1
            && r.tokens_out >= 1
            && echoed.starts_with("echo: hi\nnow: ")
            && echoed.ends_with(" (UTC)"),
        "unexpected run outcome: {r:?}"
    );
}

#[tokio::test] // allow_core_test
async fn imp_run_jsonl_streams_events_and_records_replayable_tape() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let sh = "req=$(cat)\ncase \"$req\" in\n  *'\"results\":['*) printf '{\"text\":\"final-jsonl-reply\",\"tokens_in\":4,\"tokens_out\":3}\\n' ;;\n  *) printf '{\"thought\":\"check\",\"calls\":[{\"id\":\"t1\",\"name\":\"run_shell_command\",\"args\":{\"command\":\"printf ok-tool\"}}],\"tokens_in\":3,\"tokens_out\":2}\\n' ;;\nesac\n";
    let base_cfg = write_exec_model_config(h, sh);
    let cfg = write_file(
        &base_cfg,
        &format!(
            "{}\n{}\n",
            std::fs::read_to_string(&base_cfg).unwrap(),
            oss_plugins_toml(&["shell", "tape", "telemetry"])
        ),
    );
    let out = run_cfg_ok(h, &st, &cfg, "jsonl", &["run", "-p", "go"]);
    let (raw, events) = (String::from_utf8_lossy(&out.stdout), parse_jsonl(&out.stdout));
    let names: Vec<&str> = events.iter().filter_map(|e| e["event"].as_str()).collect();
    assert!(!raw.contains("[imp]") && !raw.contains("[agent]"));
    assert!("turn.start step.start model.thought model.chunk tool.call tool.done step.done turn.done run.done".split(' ').all(|e| names.contains(&e)), "{names:?}");
    let l = events.last().unwrap();
    let tapes = find_tapes(&st.join("impromptu"));
    assert!(
        l["event"] == "run.done"
            && l["ok"] == true
            && l["output"] == "final-jsonl-reply"
            && l["tokens_in"] == 7
            && l["tokens_out"] == 5
            && tapes.len() == 1
            && l["tape_path"].as_str() == tapes[0].to_str()
    );
    assert_offline_replay(h, &cfg, &tapes[0]).await;
}

#[tokio::test] // allow_core_test
async fn imp_output_schema_inline_and_file_enforces_structured_return_output() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let sh = "req=$(cat)\ncase \"$req\" in\n  *'skip-return'*) printf '{\"text\":\"forgot tool\",\"tokens_in\":1,\"tokens_out\":1}\\n' ;;\n  *) printf '{\"calls\":[{\"id\":\"r1\",\"name\":\"return_output\",\"args\":{\"answer\":42,\"tag\":\"verified\"}}],\"tokens_in\":5,\"tokens_out\":4}\\n' ;;\nesac\n";
    let base_cfg = write_exec_model_config(h, sh);
    let cfg = write_file(
        &base_cfg,
        &format!(
            "{}\n{}\n",
            std::fs::read_to_string(&base_cfg).unwrap(),
            oss_plugins_toml(&["tape"])
        ),
    );
    let sch = r#"{"type":"OBJECT","properties":{"answer":{"type":"INTEGER"},"tag":{"type":"STRING"}},"required":["answer","tag"]}"#;
    let sch_f = write_file(&h.join("out_schema.json"), sch);

    for s in [sch, sch_f.to_str().unwrap()] {
        let out = run_cfg_ok(h, &st, &cfg, "json", &["run", "--output-schema", s, "-p", "give"]);
        let r = parse_run_outcome(&out.stdout);
        assert!(r.ok && r.output == Some(json!({"answer": 42, "tag": "verified"})));
    }
    let s = format!(
        "--config {} --output-format=json run --output-schema {sch} -p skip-return",
        cfg.display()
    );
    let bad = agent_cmd(h, &st).args(s.split_whitespace()).output().unwrap();
    let r_bad = parse_run_outcome(&bad.stdout);
    assert!(!bad.status.success() && !r_bad.ok && r_bad.error.unwrap().contains("return_output"));
    assert_offline_replay(h, &cfg, &find_tapes(&st.join("impromptu"))[0]).await;
}

#[tokio::test] // allow_core_test
async fn imp_emit_target_http_delivers_event_and_emits_json() {
    let saw_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sd2 = saw_done.clone();
    let mock = Arc::new(MockModel::scripted(vec![Ok(impromptu_turn::ModelReply {
        text: "sum=9".into(),
        ..Default::default()
    })]));
    let mut srv_c = Context::with_model(mock.clone());
    impromptu::Turn::default().register(&mut srv_c);
    srv_c.on("test.done", ["turn.done"], move |_, _| {
        sd2.store(true, std::sync::atomic::Ordering::Release);
        async { Ok(impromptu_core::Output::default()) }
    });
    let mut spec = load_plugins_from_roots(&[common::find_plugin_manifest("net")
        .parent()
        .unwrap()
        .to_path_buf()])
    .unwrap()
    .into_iter()
    .find(|s| s.name == "net")
    .unwrap();
    spec.allowed = CapabilitySet([Capability::EventsEmit].into_iter().collect());
    let mut exec = ExecPlugins::from_specs(vec![spec]);
    exec.prepare().await.unwrap();
    let bound = exec
        .plugin_proxy("net")
        .unwrap()
        .call_rpc(
            "net/serve",
            json!({"http_listen": "127.0.0.1:0", "bearer_token": "tok-h"}),
            Some(std::time::Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let addr = bound["http_addr"].as_str().expect("http_addr").to_string();
    exec.register(&mut srv_c);
    let cancel = srv_c.cancel.clone();
    let srv_task = tokio::spawn(async move { srv_c.run().await });

    let (url, tmp) = (format!("http://{addr}/events"), tempfile::tempdir().unwrap());
    let (st, h) = (tmp.path().join("st"), tmp.path().to_path_buf());
    let out = tokio::task::spawn_blocking(move || {
        let out = agent_cmd(&h, &st)
            .env("IMP_TEST_EMIT_TOK", "tok-h")
            .args([
                "--output-format=json",
                "emit",
                "--kind=external",
                "--payload",
                r#"{"source":"cli","text":"4+5"}"#,
                "--target",
                &url,
                "--bearer-token-env=IMP_TEST_EMIT_TOK",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        out
    })
    .await
    .unwrap();
    for _ in 0..80 {
        if saw_done.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    cancel.cancel();
    let _ = srv_task.await;
    let resp: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(resp["ok"], json!(true), "emit resp={resp:?}");
    assert!(saw_done.load(std::sync::atomic::Ordering::Acquire), "target did not run turn");
}

#[tokio::test] // allow_core_test
async fn imp_emit_target_self_and_delay_ms_work_on_local_and_http_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let log_file = h.join("self_emit.log");
    let cfg = write_exec_model_config(
        h,
        &format!("cat >> \"{}\"\nprintf '{{\"text\":\"self-ok\"}}\\n'\n", log_file.display()),
    );

    let (h_c, st_c, cfg_c) = (h.to_path_buf(), st.clone(), cfg.clone());
    let self_out = tokio::task::spawn_blocking(move || {
        run_cfg_ok(
            &h_c,
            &st_c,
            &cfg_c,
            "json",
            &[
                "emit",
                "--kind",
                "external",
                "--payload",
                r#"{"source":"cli","text":"self-hello"}"#,
                "--target",
                "self",
                "--delay-ms",
                "40",
            ],
        )
    })
    .await
    .unwrap();
    let self_resp: serde_json::Value = serde_json::from_slice(&self_out.stdout).unwrap();
    assert_eq!(self_resp["ok"], json!(true), "self_resp={self_resp:?}");
    assert_eq!(self_resp["receipts"][0]["target"], json!("self"));
    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains("self-hello"), "logged={logged}");

    // Remote HTTP target with --delay-ms must sleep and deliver before exiting.
    let saw_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sd2 = saw_done.clone();
    let mock = Arc::new(MockModel::scripted(vec![Ok(impromptu_turn::ModelReply {
        text: "delayed-ok".into(),
        ..Default::default()
    })]));
    let mut srv_c = Context::with_model(mock);
    impromptu::Turn::default().register(&mut srv_c);
    srv_c.on("test.done", ["turn.done"], move |_, _| {
        sd2.store(true, std::sync::atomic::Ordering::Release);
        async { Ok(impromptu_core::Output::default()) }
    });
    let mut spec = load_plugins_from_roots(&[common::find_plugin_manifest("net")
        .parent()
        .unwrap()
        .to_path_buf()])
    .unwrap()
    .into_iter()
    .find(|s| s.name == "net")
    .unwrap();
    spec.allowed = CapabilitySet([Capability::EventsEmit].into_iter().collect());
    let mut exec = ExecPlugins::from_specs(vec![spec]);
    exec.prepare().await.unwrap();
    let bound = exec
        .plugin_proxy("net")
        .unwrap()
        .call_rpc(
            "net/serve",
            json!({"http_listen": "127.0.0.1:0", "bearer_token": "tok-d"}),
            Some(std::time::Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let addr = bound["http_addr"].as_str().expect("http_addr").to_string();
    exec.register(&mut srv_c);
    let cancel = srv_c.cancel.clone();
    let srv_task = tokio::spawn(async move { srv_c.run().await });

    let url = format!("http://{addr}/events");
    let (h_r, st_r) = (h.to_path_buf(), st.clone());
    let t0 = std::time::Instant::now();
    let http_out = tokio::task::spawn_blocking(move || {
        let out = agent_cmd(&h_r, &st_r)
            .env("IMP_TEST_EMIT_TOK", "tok-d")
            .args([
                "--output-format=json",
                "emit",
                "--kind=external",
                "--payload",
                r#"{"source":"cli","text":"delayed-http"}"#,
                "--target",
                &url,
                "--bearer-token-env=IMP_TEST_EMIT_TOK",
                "--delay-ms=60",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        out
    })
    .await
    .unwrap();
    assert!(t0.elapsed() >= std::time::Duration::from_millis(50));
    for _ in 0..80 {
        if saw_done.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    cancel.cancel();
    let _ = srv_task.await;
    let http_resp: serde_json::Value = serde_json::from_slice(&http_out.stdout).unwrap();
    assert_eq!(http_resp["ok"], json!(true), "http_resp={http_resp:?}");
    assert!(saw_done.load(std::sync::atomic::Ordering::Acquire), "delayed target did not run");
}

#[tokio::test] // allow_core_test
async fn imp_run_text_format_routes_through_custom_turn_driver() {
    struct TestDriver(Arc<std::sync::atomic::AtomicBool>);
    impl impromptu_core::RunDriver for TestDriver {
        fn run<'a>(
            &'a self,
            _ctx: &'a mut Context,
            _q: &'a impromptu_core::EventQueue,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<impromptu_core::Output, String>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.0.store(true, std::sync::atomic::Ordering::Release);
                Ok(impromptu_core::Output::text("driver-ok"))
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut ctx = Context::default();
    ctx.set_run_driver(Arc::new(TestDriver(hit.clone())));
    let opts = impromptu::EngineRunOpts {
        bin_name: "imp",
        dir: tmp.path(),
        cfg_path: None,
        session: "s",
        resume: None,
        fork: None,
        output_format: impromptu::OutputFormat::Text,
        output_schema: None,
        verbose: false,
        has_bg: false,
        print_banner: false,
    };
    impromptu::execute_engine_command(
        impromptu::EngineCommand::Run {
            prompt: Some("hi".into()),
            keep_alive: false,
            idle_timeout_ms: None,
        },
        &mut ctx,
        opts,
    )
    .await
    .unwrap();
    assert!(hit.load(std::sync::atomic::Ordering::Acquire), "turn_driver was bypassed");
}

#[tokio::test] // allow_core_test
async fn stdio_single_multiline_pretty_and_persistent_jsonl_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let log_file = h.join("stdio_model.log");
    let cfg = write_exec_model_config(
        h,
        &format!("cat >> \"{}\"\nprintf '{{\"text\":\"stdio-ok\"}}\\n'\n", log_file.display()),
    );

    let mut c = agent_cmd(h, &st);
    c.args(["--config", &cfg.display().to_string(), "emit", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut ch = TokioCommand::from(c).kill_on_drop(true).spawn().unwrap();
    let (stdin, stdout) = (ch.stdin.take().unwrap(), BufReader::new(ch.stdout.take().unwrap()));
    let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());

    let ping: serde_json::Value =
        peer.call_typed(METHOD_AGENT_PING, &serde_json::Value::Null, None, None).await.unwrap();
    assert_eq!(ping["ok"], json!(true));

    for text in ["alpha", "beta"] {
        let msg = EmitMsg {
            kind: "external".into(),
            payload: json!({"source": "stdio", "text": text}),
            ..Default::default()
        };
        let r: serde_json::Value =
            peer.call_typed(METHOD_EVENT_EMIT, &msg, None, None).await.unwrap();
        assert_eq!(r["ok"], json!(true));
    }
    for _ in 0..80 {
        let logged = std::fs::read_to_string(&log_file).unwrap_or_default();
        if logged.contains("alpha") && logged.contains("beta") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    peer.close();
    peer.wait_closed().await;
    drop(peer);
    assert!(ch.wait().await.unwrap().success());
    let logged = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(logged.contains("alpha") && logged.contains("beta"), "logged={logged}");
}

fn models_table_spec() -> impromptu_store::orm::TableSpec {
    use impromptu_store::orm::{ColSpec, ColType, TableSpec};
    TableSpec {
        name: "models".into(),
        primary_key: "id".into(),
        versioned: true,
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("provider", ColType::Text),
            ColSpec::new("tier", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("available", ColType::Bool),
            ColSpec::nullable("cooldown_until", ColType::Int),
            ColSpec::nullable("last_error", ColType::Text),
            ColSpec::nullable("quota_pct", ColType::Real),
            ColSpec::nullable("bucket_id", ColType::Text),
            ColSpec::nullable("bucket_display_name", ColType::Text),
            ColSpec::nullable("surface", ColType::Text),
            ColSpec::nullable("sharing_scope", ColType::Text),
            ColSpec::nullable("reset_time", ColType::Text),
            ColSpec::nullable("capacity", ColType::Int),
            ColSpec::nullable("capacity_unit", ColType::Text),
            ColSpec::nullable("window", ColType::Text),
            ColSpec::new("no_limit", ColType::Bool),
            ColSpec::nullable("remaining_units_est", ColType::Int),
            ColSpec::nullable("max_tokens", ColType::Int),
            ColSpec::nullable("max_output_tokens", ColType::Int),
            ColSpec::nullable("metering", ColType::Text),
            ColSpec::nullable("probe_detail", ColType::Text),
            ColSpec::nullable("ttl_ms", ColType::Int),
            ColSpec::new("meta", ColType::Json),
        ],
        indexes: Vec::new(),
    }
}

fn profiles_table_spec() -> impromptu_store::orm::TableSpec {
    use impromptu_store::orm::{ColSpec, ColType, TableSpec};
    TableSpec {
        name: "quota_profiles".into(),
        primary_key: "bucket_key".into(),
        versioned: true,
        columns: vec![
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::nullable("provider", ColType::Text),
            ColSpec::nullable("surface", ColType::Text),
            ColSpec::nullable("bucket_id", ColType::Text),
            ColSpec::nullable("rollup_group", ColType::Text),
            ColSpec::new("display_name", ColType::Text),
            ColSpec::new("pool_kind", ColType::Text),
            ColSpec::new("sharing_scope", ColType::Text),
            ColSpec::new("stale_after_ms", ColType::Int),
            ColSpec::new("updated_ms", ColType::Int),
            ColSpec::new("errors_429_tracked", ColType::Bool),
            ColSpec::nullable("circuit_open_until_ms", ColType::Int),
            ColSpec::new("constraints", ColType::Json),
            ColSpec::nullable("health_signals", ColType::Json),
            ColSpec::nullable("meta", ColType::Json),
        ],
        indexes: Vec::new(),
    }
}

fn snapshots_table_spec() -> impromptu_store::orm::TableSpec {
    use impromptu_store::orm::{ColSpec, ColType, TableSpec};
    TableSpec {
        name: "quota_snapshots".into(),
        primary_key: "id".into(),
        versioned: false,
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("bucket_key", ColType::Text),
            ColSpec::new("constraint_id", ColType::Text),
            ColSpec::new("ts_ms", ColType::Int),
            ColSpec::nullable("remaining_fraction", ColType::Real),
            ColSpec::nullable("remaining_units", ColType::Real),
            ColSpec::nullable("limit_units", ColType::Real),
            ColSpec::nullable("reset_at_ms", ColType::Int),
            ColSpec::new("errors_429", ColType::Int),
        ],
        indexes: Vec::new(),
    }
}

fn col_json(row: &impromptu_store::RowData, name: &str) -> serde_json::Value {
    match row.columns.get(name) {
        Some(impromptu_store::SqlVal::Json(v)) => v.clone(),
        Some(impromptu_store::SqlVal::Text(s)) => {
            serde_json::from_str(s).unwrap_or(serde_json::Value::Null)
        }
        _ => serde_json::Value::Null,
    }
}

fn read_table_rows(
    store: &impromptu_store::Store,
    table: &str,
    _pk: &str,
    _versioned: bool,
) -> Vec<impromptu_store::RowData> {
    let spec = match table {
        "models" => models_table_spec(),
        "quota_profiles" => profiles_table_spec(),
        "quota_snapshots" => snapshots_table_spec(),
        other => panic!("unexpected table helper call: {other}"),
    };
    let target = if matches!(table, "quota_profiles" | "quota_snapshots") {
        store
            .open_sibling("telemetry.db")
            .unwrap()
            .unwrap_or_else(|| store.clone())
    } else {
        store.clone()
    };
    match target
        .try_read_table_spec(
            &spec,
            impromptu_store::StoreRead::TableQuery {
                table: table.into(),
                query: impromptu_store::TableQuery::new(),
            },
        )
        .unwrap()
    {
        Some(impromptu_store::StoreReadResult::TableRows(rows)) => rows,
        _ => Vec::new(),
    }
}

fn col_str<'a>(row: &'a impromptu_store::RowData, k: &str) -> &'a str {
    match row.columns.get(k) {
        Some(impromptu_store::SqlVal::Text(s)) => s.as_str(),
        _ => "",
    }
}

fn col_opt_str<'a>(row: &'a impromptu_store::RowData, k: &str) -> Option<&'a str> {
    match row.columns.get(k) {
        Some(impromptu_store::SqlVal::Text(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn col_bool(row: &impromptu_store::RowData, k: &str) -> bool {
    matches!(
        row.columns.get(k),
        Some(impromptu_store::SqlVal::Bool(true) | impromptu_store::SqlVal::Int(1))
    )
}

fn col_f64(row: &impromptu_store::RowData, k: &str) -> Option<f64> {
    match row.columns.get(k) {
        Some(&impromptu_store::SqlVal::Real(v)) => Some(v),
        _ => None,
    }
}

#[tokio::test] // allow_core_test
async fn imp_routes_gemini_provider_through_gemini_plugin_with_thinking_config() {
    use common::http::{LoopbackServer, Resp};

    let body = json!({
        "candidates": [{
            "finishReason": "STOP",
            "content": {"parts": [{"text": "gemini-ok"}]}
        }],
        "usageMetadata": {
            "promptTokenCount": 4000,
            "candidatesTokenCount": 200,
            "thoughtsTokenCount": 100,
            "cachedContentTokenCount": 1000
        }
    })
    .to_string();
    let srv = LoopbackServer::start(vec![Resp::raw(
        200,
        "application/json\r\nx-ratelimit-limit-requests: 100\r\nx-ratelimit-remaining-requests: 80\r\nx-ratelimit-reset-requests: 45s\r\nx-ratelimit-bucket: rpm-bucket",
        &body,
    )])
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let db = tmp.path().join("store.db");
    let db_str = db.display().to_string();
    let cfg = write_file(
        &h.join("gemini.toml"),
        &format!(
            "[gemini]\nbase_url = \"{}\"\napi_key = \"test-gem-key\"\nstream = false\nthinking_budget = 256\ntier = \"paid\"\n\n{}\n",
            srv.base_url,
            oss_plugins_toml(&["gemini", "models", "telemetry"])
        ),
    );
    let out = tokio::task::spawn_blocking({
        let (h, st, cfg, db_str) = (h.to_path_buf(), st.clone(), cfg.clone(), db_str.clone());
        move || {
            run_cfg_ok(
                &h,
                &st,
                &cfg,
                "json",
                &["--store", &db_str, "run", "--model", "gemini/gemini-2.5-flash", "-p", "hi"],
            )
        }
    })
    .await
    .unwrap();
    let resp = parse_run_outcome(&out.stdout);
    assert!(resp.ok && resp.output == Some(json!("gemini-ok")));
    assert_eq!(resp.tokens_in, 4000);
    assert_eq!(resp.tokens_out, 200);
    assert_eq!(resp.tokens_thought, 100);
    assert_eq!(resp.tokens_cached, 1000);
    assert!(resp.cost_usd.is_some_and(|c| c > 0.0));
    let rec = &srv.recorded()[0];
    assert_eq!(rec.path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(rec.headers.get("x-goog-api-key").map(String::as_str), Some("test-gem-key"));
    assert_eq!(rec.body["generationConfig"]["thinkingConfig"]["thinkingBudget"], json!(256));

    let store = impromptu_store::open_store_path(&db).unwrap();
    let models = read_table_rows(&store, "models", "id", true);
    let gm = models.iter().find(|r| col_str(r, "id") == "gemini/gemini-2.5-flash").unwrap();
    assert_eq!(col_str(gm, "provider"), "gemini");
    assert_eq!(col_str(gm, "tier"), "paid");
    assert!(col_bool(gm, "available"));
    assert_eq!(col_opt_str(gm, "bucket_id"), Some("rpm-bucket"));
    assert_eq!(col_f64(gm, "quota_pct"), Some(80.0));
    let profiles = read_table_rows(&store, "quota_profiles", "bucket_key", true);
    let gb = profiles
        .iter()
        .find(|b| {
            col_opt_str(b, "provider") == Some("gemini")
                && col_opt_str(b, "bucket_id") == Some("rpm-bucket")
        })
        .unwrap();
    let gb_constraints = col_json(gb, "constraints");
    assert_eq!(gb_constraints[0]["kind"], "rate_limit", "constraints={gb_constraints}");
    let snapshots = read_table_rows(&store, "quota_snapshots", "id", false);
    let gb_key = col_str(gb, "bucket_key");
    let matching_samples: Vec<_> =
        snapshots.iter().filter(|s| col_str(s, "bucket_key") == gb_key).collect();
    assert!(!matching_samples.is_empty(), "snapshots={snapshots:?}");
    assert_eq!(col_f64(matching_samples[0], "remaining_fraction"), Some(0.8));
    let ts = store
        .open_sibling("telemetry.db")
        .unwrap()
        .unwrap_or_else(|| store.clone());
    let usage_rows = match ts
        .try_read_table_spec(
            &impromptu_store::orm::TableSpec {
                name: "usage_events".into(),
                primary_key: "event_id".into(),
                versioned: false,
                columns: vec![
                    impromptu_store::orm::ColSpec::new(
                        "event_id",
                        impromptu_store::orm::ColType::Text,
                    ),
                    impromptu_store::orm::ColSpec::new(
                        "bucket_key",
                        impromptu_store::orm::ColType::Text,
                    ),
                    impromptu_store::orm::ColSpec::new(
                        "input_uncached",
                        impromptu_store::orm::ColType::Int,
                    ),
                    impromptu_store::orm::ColSpec::new(
                        "cache_read",
                        impromptu_store::orm::ColType::Int,
                    ),
                    impromptu_store::orm::ColSpec::new(
                        "output_thought",
                        impromptu_store::orm::ColType::Int,
                    ),
                ],
                indexes: vec![],
            },
            impromptu_store::StoreRead::TableQuery {
                table: "usage_events".into(),
                query: impromptu_store::TableQuery::new()
                    .filter(impromptu_store::Filter::eq("bucket_key", gb_key.to_string())),
            },
        )
        .unwrap()
    {
        Some(impromptu_store::StoreReadResult::TableRows(rows)) => rows,
        other => panic!("unexpected usage query result: {other:?}"),
    };
    assert_eq!(usage_rows.len(), 1);
    assert_eq!(
        usage_rows[0].columns.get("input_uncached"),
        Some(&impromptu_store::SqlVal::Int(3000))
    );
    assert_eq!(
        usage_rows[0].columns.get("cache_read"),
        Some(&impromptu_store::SqlVal::Int(1000))
    );
    assert_eq!(
        usage_rows[0].columns.get("output_thought"),
        Some(&impromptu_store::SqlVal::Int(100))
    );
}

#[tokio::test] // allow_core_test
async fn imp_gemini_preserves_other_models_buckets_handles_errors_and_bad_config() {
    use common::http::{LoopbackServer, Resp};
    use impromptu_store::{CommitOp, SqlVal};

    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let db = tmp.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);

    // Seed another discovered gemini model + populated QuotaProfile before running turns.
    store.ensure_table_spec(&models_table_spec()).unwrap();
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "models".into(),
                pk: SqlVal::Text("gemini/gemini-2.5-pro".into()),
                values: [
                    ("id".into(), SqlVal::Text("gemini/gemini-2.5-pro".into())),
                    ("provider".into(), SqlVal::Text("gemini".into())),
                    ("tier".into(), SqlVal::Text("paid".into())),
                    ("display_name".into(), SqlVal::Text("Gemini 2.5 Pro".into())),
                    ("status".into(), SqlVal::Text("live".into())),
                    ("available".into(), SqlVal::Bool(true)),
                    ("surface".into(), SqlVal::Text("127.0.0.1".into())),
                    ("no_limit".into(), SqlVal::Bool(false)),
                    ("meta".into(), SqlVal::Json("{}".into())),
                ]
                .into_iter()
                .collect(),
                actor: "test".into(),
                silent: false,
            }],
        )
        .unwrap();
    let ts = store
        .open_sibling("telemetry.db")
        .unwrap()
        .expect("sqlite store must resolve sibling telemetry.db");
    ts.ensure_table_spec(&profiles_table_spec()).unwrap();
    let seeded_constraints = json!([{
        "kind": "rate_limit",
        "id": "rpm",
        "window_ms": 60_000,
        "axes": [{ "unit": "rpm", "limit": 500.0, "remaining": 375.0 }],
        "source": "response_headers",
    }]);
    ts.commit(
        &[],
        &[CommitOp::TablePut {
            table: "quota_profiles".into(),
            pk: SqlVal::Text("gemini:127.0.0.1:paid".into()),
            values: [
                ("bucket_key".into(), SqlVal::Text("gemini:127.0.0.1:paid".into())),
                ("provider".into(), SqlVal::Text("gemini".into())),
                ("surface".into(), SqlVal::Text("127.0.0.1".into())),
                ("bucket_id".into(), SqlVal::Text("paid".into())),
                ("display_name".into(), SqlVal::Text("Gemini (paid)".into())),
                ("pool_kind".into(), SqlVal::Text("model".into())),
                ("sharing_scope".into(), SqlVal::Text("isolated".into())),
                ("stale_after_ms".into(), SqlVal::Int(900_000)),
                ("updated_ms".into(), SqlVal::Int(now_ms)),
                ("errors_429_tracked".into(), SqlVal::Bool(true)),
                ("constraints".into(), SqlVal::Json(seeded_constraints)),
            ]
            .into_iter()
            .collect(),
            actor: "test".into(),
            silent: false,
        }],
    )
    .unwrap();

    // 1) Headerless 200 response must preserve existing gemini/gemini-2.5-pro AND QuotaProfile headroom.
    let ok_body = json!({
        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
        "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5}
    })
    .to_string();
    let body_429 = json!({
        "error": {
            "status": "RESOURCE_EXHAUSTED",
            "message": "quota exhausted",
            "details": [{
                "@type": "type.googleapis.com/google.rpc.RetryInfo",
                "retryDelay": "45s"
            }]
        }
    })
    .to_string();
    let srv = LoopbackServer::start(vec![
        Resp::raw(200, "application/json", &ok_body),
        Resp::raw(404, "application/json", "{\"error\":\"not found\"}"),
        Resp::raw(503, "application/json", "{\"error\":\"backend down\"}"),
        Resp::raw(
            429,
            "application/json\r\nRetry-After: 45\r\nx-ratelimit-bucket: paid-429-bucket",
            &body_429,
        ),
    ])
    .await;
    let db_str = db.display().to_string();
    let cfg = write_file(
        &h.join("gemini.toml"),
        &format!(
            "[gemini]\ndefault_model = \"gemini-2.5-flash\"\nbase_url = \"{}\"\napi_key = \"test-gem-key\"\nstream = false\ntier = \"paid\"\n\n[gemini.retry]\nmax_retries = 0\n\n{}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\n",
            srv.base_url,
            oss_plugins_toml(&["models"])
        ),
    );
    let out = tokio::task::spawn_blocking({
        let (h, st, cfg, db_str) = (h.to_path_buf(), st.clone(), cfg.clone(), db_str.clone());
        move || run_cfg_ok(&h, &st, &cfg, "json", &["--store", &db_str, "run", "-p", "hi"])
    })
    .await
    .unwrap();
    assert!(parse_run_outcome(&out.stdout).ok);

    let models = read_table_rows(&store, "models", "id", true);
    assert!(
        models.iter().any(|r| col_str(r, "id") == "gemini/gemini-2.5-pro"),
        "existing gemini/gemini-2.5-pro was wiped!"
    );
    let profiles = read_table_rows(&store, "quota_profiles", "bucket_key", true);
    let paid_b =
        profiles.iter().find(|b| col_str(b, "bucket_key") == "gemini:127.0.0.1:paid").unwrap();
    let paid_c = col_json(paid_b, "constraints");
    assert_eq!(paid_c[0]["axes"][0]["limit"], 500.0);
    assert_eq!(paid_c[0]["axes"][0]["remaining"], 375.0);

    // 2) HTTP 404 marks model dead & available=false with last_error (not "live").
    let out_404 = tokio::task::spawn_blocking({
        let (h, st, cfg, db_str) = (h.to_path_buf(), st.clone(), cfg.clone(), db_str.clone());
        move || {
            agent_cmd(&h, &st)
                .args([
                    "--config",
                    &cfg.display().to_string(),
                    "--store",
                    &db_str,
                    "--output-format",
                    "json",
                    "run",
                    "-p",
                    "hi",
                ])
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(!out_404.status.success());
    let m404 = read_table_rows(&store, "models", "id", true)
        .into_iter()
        .find(|r| col_str(r, "id") == "gemini/gemini-2.5-flash")
        .unwrap();
    assert_eq!(col_str(&m404, "status"), "dead");
    assert!(!col_bool(&m404, "available"));
    assert!(col_opt_str(&m404, "last_error").is_some());

    // 3) HTTP 503 marks model transient with last_error (not "live").
    let out_503 = tokio::task::spawn_blocking({
        let (h, st, cfg, db_str) = (h.to_path_buf(), st.clone(), cfg.clone(), db_str.clone());
        move || {
            agent_cmd(&h, &st)
                .args([
                    "--config",
                    &cfg.display().to_string(),
                    "--store",
                    &db_str,
                    "--output-format",
                    "json",
                    "run",
                    "-p",
                    "hi",
                ])
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(!out_503.status.success());
    let m503 = read_table_rows(&store, "models", "id", true)
        .into_iter()
        .find(|r| col_str(r, "id") == "gemini/gemini-2.5-flash")
        .unwrap();
    assert_eq!(col_str(&m503, "status"), "transient");
    assert!(col_opt_str(&m503, "last_error").is_some());

    // 3b) HTTP 429 preserves GeminiUsageEvent quota/cooldown across OOP error boundary.
    let out_429 = tokio::task::spawn_blocking({
        let (h, st, cfg, db_str) = (h.to_path_buf(), st.clone(), cfg.clone(), db_str.clone());
        move || {
            agent_cmd(&h, &st)
                .args([
                    "--config",
                    &cfg.display().to_string(),
                    "--store",
                    &db_str,
                    "--output-format",
                    "json",
                    "run",
                    "-p",
                    "hi",
                ])
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(!out_429.status.success());
    let m429 = read_table_rows(&store, "models", "id", true)
        .into_iter()
        .find(|r| col_str(r, "id") == "gemini/gemini-2.5-flash")
        .unwrap();
    assert_eq!(col_str(&m429, "status"), "429_exhausted");
    assert!(!col_bool(&m429, "available"));
    assert!(matches!(m429.columns.get("cooldown_until"), Some(impromptu_store::SqlVal::Int(_))));
    let b429 = read_table_rows(&store, "quota_profiles", "bucket_key", true)
        .into_iter()
        .find(|b| col_opt_str(b, "bucket_id") == Some("paid-429-bucket"))
        .expect("expected paid-429-bucket to be recorded");
    assert!(
        matches!(b429.columns.get("circuit_open_until_ms"), Some(impromptu_store::SqlVal::Int(_)))
            || col_json(&b429, "constraints")
                .as_array()
                .is_some_and(|cs| cs.iter().any(|c| c["retry_after_ms"].as_i64().is_some())),
        "b429={b429:?}"
    );

    // 4) Invalid [gemini] config (non-loopback http://) must surface InvalidConfig instead of silent fallback.
    let bad_cfg = write_file(
        &h.join("bad_gemini.toml"),
        &format!(
            "[gemini]\nbase_url = \"http://remote.example.com\"\napi_key = \"k\"\n\n{}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\n",
            oss_plugins_toml(&["models"])
        ),
    );
    let out_bad = tokio::task::spawn_blocking({
        let (h, st, bad_cfg) = (h.to_path_buf(), st.clone(), bad_cfg.clone());
        move || {
            agent_cmd(&h, &st)
                .args([
                    "--config",
                    &bad_cfg.display().to_string(),
                    "run",
                    "--model",
                    "gemini/gemini-2.5-flash",
                    "--output-format",
                    "json",
                    "-p",
                    "hi",
                ])
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(!out_bad.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out_bad.stdout),
        String::from_utf8_lossy(&out_bad.stderr)
    );
    assert!(
        combined.contains("https required") || combined.contains("invalid"),
        "expected InvalidConfig error, got: {combined}"
    );
}

#[tokio::test] // allow_core_test
async fn imp_gemini_startup_discovers_models_into_store_for_live_lead() {
    use common::http::{LoopbackServer, Resp};
    use common::poll_until;

    let srv = LoopbackServer::start(vec![Resp::ok(json!({
        "models": [
            {
                "name": "models/gemini-2.5-flash",
                "displayName": "Gemini 2.5 Flash",
                "supportedGenerationMethods": ["generateContent"],
                "inputTokenLimit": 1000000,
                "outputTokenLimit": 65536
            },
            {
                "name": "models/gemini-2.5-pro",
                "displayName": "Gemini 2.5 Pro",
                "supportedGenerationMethods": ["generateContent"],
                "inputTokenLimit": 2000000,
                "outputTokenLimit": 65536,
                "thinking": true
            }
        ]
    }))])
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let (h, st, db) = (tmp.path().join("h"), tmp.path().join("s"), tmp.path().join("store.db"));
    std::fs::create_dir_all(&h).unwrap();
    std::fs::create_dir_all(&st).unwrap();
    let cfg = write_file(
        &h.join("gemini.toml"),
        &format!(
            "[gemini]\nbase_url = \"{}\"\napi_key = \"test-gem-key\"\ntier = \"paid\"\n\n{}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\n",
            srv.base_url,
            oss_plugins_toml(&["models", "store"])
        ),
    );
    let mut cmd = agent_cmd(&h, &st);
    cmd.args([
        "--config",
        &cfg.display().to_string(),
        "--store",
        &db.display().to_string(),
        "run",
        "--principal",
        "lead",
        "--role",
        "lead",
        "--keep-alive",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    let mut child = common::ChildProcessGroup::spawn(cmd, true).unwrap();

    poll_until(15_000, "gemini startup discovery populated models", || {
        impromptu_store::open_store_path(&db).ok().is_some_and(|s| {
            let rows = read_table_rows(&s, "models", "id", true);
            rows.iter().any(|r| col_str(r, "id") == "gemini/gemini-2.5-flash")
                && rows.iter().any(|r| col_str(r, "id") == "gemini/gemini-2.5-pro")
        })
    })
    .await;

    child.kill_group();
    let _ = child.wait();
    assert_eq!(srv.recorded()[0].path, "/v1beta/models?pageSize=100");
}

#[tokio::test] // allow_core_test
async fn imp_net_ingress_auto_wires_impromptu_net_via_exec_plugins() {
    use common::poll_until;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let tmp = tempfile::tempdir().unwrap();
    let (h, st, db, sock) = (
        tmp.path().join("h"),
        tmp.path().join("s"),
        tmp.path().join("store.db"),
        tmp.path().join("ingress.sock"),
    );
    std::fs::create_dir_all(&h).unwrap();
    std::fs::create_dir_all(&st).unwrap();
    let cfg = write_file(
        &h.join("net.toml"),
        &format!(
            "[net-events]\nunix_listen = \"{}\"\nbearer_token = \"tok\"\n\n{}\n",
            sock.display(),
            oss_plugins_toml(&["net"])
        ),
    );
    let mut cmd = agent_cmd(&h, &st);
    cmd.args([
        "--config",
        &cfg.display().to_string(),
        "--store",
        &db.display().to_string(),
        "run",
        "--principal",
        "net-a",
        "--keep-alive",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    let mut child = common::ChildProcessGroup::spawn(cmd, true).unwrap();

    poll_until(5_000, "impromptu-net unix ingress listener bound", || sock.exists()).await;

    let mut us = UnixStream::connect(&sock).await.unwrap();
    us.write_all(
        b"{\"kind\":\"external\",\"payload\":{\"source\":\"unix\",\"text\":\"hi\"},\"token\":\"tok\"}\n",
    )
    .await
    .unwrap();
    let mut resp = String::new();
    BufReader::new(&mut us).read_line(&mut resp).await.unwrap();
    assert!(resp.contains("\"ok\":true"), "unexpected unix ingress response: {resp}");

    child.kill_group();
    let _ = child.wait();
}

#[tokio::test] // allow_core_test
async fn imp_verbose_console_and_telemetry_jsonl_via_oop_plugin() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let sh = "printf '{\"thought\":\"plan\",\"text\":\"streamed-reply\",\"tokens_in\":3,\"tokens_out\":2}\\n'";
    let base = write_exec_model_config(h, sh);
    let cfg = write_file(
        &base,
        &format!(
            "{}\n{}\n",
            std::fs::read_to_string(&base).unwrap(),
            oss_plugins_toml(&["telemetry"])
        ),
    );
    let out = run_cfg_ok(h, &st, &cfg, "text", &["--verbose", "run", "-p", "hello"]);
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(raw.contains("Harness v"), "missing banner in stdout:\n{raw}");
    assert!(raw.contains("] hello"), "missing turn.start console line:\n{raw}");
    assert!(raw.contains("#1.1 thought: plan"), "missing thought line:\n{raw}");
    assert!(raw.contains("streamed-reply"), "missing verbose chunk/reply:\n{raw}");

    let tel_path = st.join("impromptu/telemetry.jsonl");
    assert!(tel_path.is_file(), "expected telemetry.jsonl at {}", tel_path.display());
    let tel_raw = std::fs::read_to_string(&tel_path).unwrap();
    assert!(
        tel_raw.contains("\"kind\":\"step.done\"") && tel_raw.contains("\"kind\":\"turn.done\"")
    );

    let sum = parse_jsonl(tel_raw.as_bytes()).into_iter().fold((0u64, 0u64), |(ti, to), ev| {
        if ev["kind"] == "step.done" {
            (
                ti + ev["tokens_in"].as_u64().unwrap_or(0),
                to + ev["tokens_out"].as_u64().unwrap_or(0),
            )
        } else {
            (ti, to)
        }
    });
    assert_eq!(sum, (3, 2));
}

#[tokio::test] // allow_core_test
async fn imp_telemetry_config_and_env_precedence_and_missing_binary_diagnostic() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let sh = "printf '{\"text\":\"ok\",\"tokens_in\":2,\"tokens_out\":1}\\n'";

    // 1. [telemetry] config section path + console_prefix apply in built-in mode.
    let cfg_tel = h.join("cfg_telemetry.jsonl");
    let base_cfg_path = write_exec_model_config(h, sh);
    let base_cfg = format!(
        "{}\n{}\n",
        std::fs::read_to_string(&base_cfg_path).unwrap(),
        oss_plugins_toml(&["telemetry"])
    );
    let cfg_custom = write_file(
        &h.join("custom_tel.toml"),
        &format!(
            "{base_cfg}\n[telemetry]\npath = \"{}\"\nconsole_prefix = \"cfgpfx\"\n",
            cfg_tel.display()
        ),
    );
    let out = run_cfg_ok(h, &st, &cfg_custom, "text", &["run", "-p", "hi"]);
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(raw.contains("[cfgpfx] hi"), "expected [telemetry] console_prefix in:\n{raw}");
    assert!(cfg_tel.is_file(), "expected [telemetry].path at {}", cfg_tel.display());
    assert!(!st.join("impromptu/telemetry.jsonl").exists(), "should not write default path");

    // 2. Parent IMP_TELEMETRY_PATH overrides [telemetry].path.
    let env_tel = h.join("env_telemetry.jsonl");
    let out_env = agent_cmd(h, &st)
        .env("IMP_TELEMETRY_PATH", &env_tel)
        .args(["--config", &cfg_custom.display().to_string(), "run", "-p", "env"])
        .output()
        .unwrap();
    assert!(out_env.status.success(), "{}", String::from_utf8_lossy(&out_env.stderr));
    assert!(env_tel.is_file(), "expected IMP_TELEMETRY_PATH override at {}", env_tel.display());

    // 3. [telemetry] enabled = false suppresses telemetry.jsonl.
    let st_dis = h.join("st_dis");
    let cfg_dis = write_file(
        &h.join("disabled_tel.toml"),
        &format!("{base_cfg}\n[telemetry]\nenabled = false\n"),
    );
    let _ = run_cfg_ok(h, &st_dis, &cfg_dis, "text", &["run", "-p", "no-tel"]);
    assert!(!st_dis.join("impromptu/telemetry.jsonl").exists());

    // 4. Isolated `imp` (no standalone `impromptu-telemetry` binary) runs telemetry in-process,
    // while an explicit missing `cmd` override still errors in both text and jsonl modes.
    let iso_dir = h.join("isolated_bin");
    let iso_tel_dir = h.join("isolated_tel_plugin");
    std::fs::create_dir_all(&iso_dir).unwrap();
    std::fs::create_dir_all(&iso_tel_dir).unwrap();
    let iso_tel_manifest = iso_tel_dir.join("plugin.toml");
    std::fs::copy(agent_test_common::find_plugin_manifest("telemetry"), &iso_tel_manifest).unwrap();
    let iso_inproc_cfg = write_file(
        &h.join("iso_tel_inproc.toml"),
        &format!(
            "{}\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.observe\", \"events.emit\"]\nemit_allow = [\"io.stdout\"]\nallow_in_subagent = true\n",
            std::fs::read_to_string(&base_cfg_path).unwrap(),
            iso_tel_manifest.display()
        ),
    );
    let missing_bin = iso_dir.join("missing-telemetry-bin");
    let iso_cfg = write_file(
        &h.join("iso_tel.toml"),
        &format!(
            "{}\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\ncmd = [\"{}\"]\nallow = [\"events.observe\", \"events.emit\"]\nemit_allow = [\"io.stdout\"]\nallow_in_subagent = true\n",
            std::fs::read_to_string(&base_cfg_path).unwrap(),
            iso_tel_manifest.display(),
            missing_bin.display()
        ),
    );
    let imp_src = agent_cmd(h, &st).get_program().to_owned();
    let imp_iso = iso_dir.join("imp");
    common::copy_executable(Path::new(&imp_src), &imp_iso);
    let inproc_ok = common::retry_etxtbsy(|| {
        std::process::Command::new(&imp_iso)
            .env("HOME", h)
            .env("XDG_STATE_HOME", h.join("st_iso_inproc"))
            .env("PATH", "/bin:/usr/bin")
            .env_remove("TEST_SRCDIR")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("IMP_PLUGIN_BIN_DIR")
            .args(["--config", &iso_inproc_cfg.display().to_string(), "run", "-p", "hi"])
            .output()
    })
    .unwrap();
    assert!(
        inproc_ok.status.success(),
        "isolated imp should run built-in telemetry in-process: {}",
        String::from_utf8_lossy(&inproc_ok.stderr)
    );
    let missing_text = common::retry_etxtbsy(|| {
        std::process::Command::new(&imp_iso)
            .env("HOME", h)
            .env("XDG_STATE_HOME", h.join("st_iso"))
            .env("PATH", "/bin:/usr/bin")
            .env_remove("TEST_SRCDIR")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("IMP_PLUGIN_BIN_DIR")
            .args(["--config", &iso_cfg.display().to_string(), "run", "-p", "hi"])
            .output()
    })
    .unwrap();
    assert!(!missing_text.status.success());
    assert!(
        String::from_utf8_lossy(&missing_text.stderr).contains("telemetry"),
        "expected error on stderr: {}",
        String::from_utf8_lossy(&missing_text.stderr)
    );
    let missing_jsonl = common::retry_etxtbsy(|| {
        std::process::Command::new(&imp_iso)
            .env("HOME", h)
            .env("XDG_STATE_HOME", h.join("st_iso"))
            .env("PATH", "/bin:/usr/bin")
            .env_remove("TEST_SRCDIR")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("IMP_PLUGIN_BIN_DIR")
            .args([
                "--config",
                &iso_cfg.display().to_string(),
                "--output-format",
                "jsonl",
                "run",
                "-p",
                "hi",
            ])
            .output()
    })
    .unwrap();
    assert!(!missing_jsonl.status.success());
    assert!(
        String::from_utf8_lossy(&missing_jsonl.stderr).contains("telemetry"),
        "expected explicit error on stderr: {}",
        String::from_utf8_lossy(&missing_jsonl.stderr)
    );
}

#[tokio::test] // allow_core_test
async fn imp_get_input_respects_imp_headless_child_depth_and_input_handler() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, st) = (tmp.path(), tmp.path().join("st"));
    let log = h.join("tool_results.log");
    let sh = format!(
        "req=$(cat)\ncase \"$req\" in\n  *'\"results\":['*) printf '%s\\n' \"$req\" > {}; printf '{{\"text\":\"done\",\"tokens_in\":2,\"tokens_out\":1}}\\n' ;;\n  *) printf '{{\"calls\":[{{\"id\":\"g1\",\"name\":\"get_input\",\"args\":{{\"prompt\":\"confirm?\"}}}}],\"tokens_in\":2,\"tokens_out\":1}}\\n' ;;\nesac\n",
        log.display()
    );
    let cfg = write_exec_model_config(h, &sh);
    for (k, v) in [("IMP_HEADLESS", "1"), ("IMP_SPAWN_DEPTH", "1")] {
        let out = agent_cmd(h, &st)
            .env(k, v)
            .args(["--config", cfg.to_str().unwrap(), "run", "-p", "ask"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{k}={v} failed: {}", String::from_utf8_lossy(&out.stderr));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("get_input requires a terminal or host InputHandler"),
            "{k}={v} expected get_input rejection, got: {logged}"
        );
    }
    let _ = std::fs::remove_file(&log);
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_h = seen.clone();
    let handler: impromptu_services::InputHandler = Arc::new(move |req| {
        seen_h.lock().unwrap().push(req.prompt);
        Box::pin(async {
            Ok(impromptu_services::InputResponse { value: json!("host-ok"), parts: vec![] })
        })
    });
    let cli = impromptu::AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg.to_str().unwrap(),
        "--store",
        st.join("host_input.db").to_str().unwrap(),
        "run",
        "-p",
        "ask",
    ])
    .unwrap();
    impromptu::Agent::new().with_cli(cli).with_input_handler(handler).run().await.unwrap();
    assert_eq!(seen.lock().unwrap().as_slice(), &["confirm?"]);
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("host-ok"), "expected host handler reply in tool result: {logged}");

    // 3. Non-TTY Store-attached `imp spawn` resolves `get_input` asynchronously via Store Inbox.
    let _ = std::fs::remove_file(&log);
    let store_bin = common::find_runfile("impromptu-store");
    let store_db = st.join("store_input.db");
    let sock = impromptu_store::resolve_shared_store_socket_path(&store_db);
    let _server = impromptu_store::SharedStoreServer::spawn(Some(&store_bin), None, &sock).unwrap();
    let store = impromptu_store::Store::from_backend(Arc::new(
        impromptu_store::RpcStoreBackend::connect_unix(
            &sock,
            impromptu_store::StoreOpenParams {
                target: store_db.display().to_string(),
                ..Default::default()
            },
        )
        .unwrap(),
    ));
    let responder = tokio::spawn(async move {
        for _ in 0..200 {
            let nodes = store
                .node_query(impromptu_store::NodeQuery {
                    tags: vec!["inbox".into()],
                    ..Default::default()
                })
                .unwrap();
            if let Some(node) = nodes
                .into_iter()
                .find(|n| n.body["kind"] == "input_request" && n.body["status"] == "pending")
            {
                let mut body = node.body.clone();
                body["status"] = json!("responded");
                body["response"] = json!({"text": "store-inbox-ok"});
                store
                    .commit_as(
                        &impromptu_store::human_caller(),
                        &[impromptu_store::Precondition::NodeVersion {
                            id: node.id.clone(),
                            expected: node.version,
                        }],
                        &[
                            impromptu_store::CommitOp::PutNode {
                                id: Some(node.id.clone()),
                                tags: vec!["inbox".into()],
                                owner: node.owner.clone(),
                                body: body.clone(),
                            },
                            impromptu_store::CommitOp::EmitEvent {
                                kind: "input.responded".into(),
                                actor: "human:owner".into(),
                                target: node.id,
                                payload: body,
                            },
                        ],
                    )
                    .unwrap();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for store inbox input_request node");
    });

    let store_cli = impromptu::AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg.to_str().unwrap(),
        "--store",
        store_db.to_str().unwrap(),
        "run",
        "-p",
        "ask",
    ])
    .unwrap();
    impromptu::Agent::new().with_cli(store_cli).run().await.unwrap();
    responder.await.unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("store-inbox-ok"),
        "expected store inbox reply in tool result: {logged}"
    );
}

#[tokio::test]
async fn in_process_multistore_store_tools_not_clobbered_by_store_plugin_hello() {
    use clap::Parser;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let primary_db = tmp.path().join("primary.db");
    let secondary_db = tmp.path().join("secondary.db");
    let sec_store = impromptu_store::open_store_path(&secondary_db).unwrap();
    sec_store
        .node_put(
            &impromptu_store::human_caller(),
            impromptu_store::NodePutReq {
                id: Some("sec-node".into()),
                tags: vec!["note".into()],
                body: json!({ "from": "secondary" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Point [plugins].paths at a `store` plugin manifest with `[[tools]]` + `impromptu-store`
    // and `[plugins.store] allow = ["tools"]` so `prepare_oop_plugins` exercises the
    // store-backend plugin path alongside multi-store in-process StoreRouter.
    let store_bin_canon =
        std::env::current_dir().unwrap().join(common::find_runfile("impromptu-store"));
    let manifest_raw = std::fs::read_to_string(common::find_plugin_manifest("store")).unwrap();
    let plugin_dir = tmp.path().join("store_plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let manifest = manifest_raw.replace(
        "cmd = [\"impromptu-store\"]",
        &format!("cmd = [\"{}\"]", store_bin_canon.display()),
    );
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[stores.secondary]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.store]\nallow = [\"tools\"]\nallow_in_subagent = true\n",
            primary_db.display(),
            secondary_db.display(),
            plugin_dir.display(),
        ),
    )
    .unwrap();

    let calls = Arc::new(std::sync::Mutex::new(Vec::<Vec<impromptu_turn::Message>>::new()));
    let calls_cb = calls.clone();
    let model = Arc::new(common::MockModel::dynamic(move |msgs| {
        let mut g = calls_cb.lock().unwrap();
        g.push(msgs.to_vec());
        if g.len() == 1 {
            common::reply_calls(vec![common::tc(
                "1",
                "node_get",
                json!({ "store": "secondary", "id": "sec-node" }),
            )])
        } else {
            common::reply_text("verified-secondary")
        }
    }));

    let cli = impromptu::AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg.to_str().unwrap(),
        "--output-format",
        "json",
        "run",
        "-p",
        "read sec-node from secondary",
    ])
    .unwrap();
    impromptu::Agent::new()
        .with_cli(cli)
        .with_model_wiring(move |ctx, _, _, _, _, _| {
            ctx.set_model(model.clone());
        })
        .run()
        .await
        .unwrap();

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "expected 2 model calls, got {}", calls.len());
    let turn2 = serde_json::to_string(&calls[1]).unwrap();
    assert!(
        turn2.contains("secondary"),
        "in-process multi-store `node_get` was overwritten by OOP proxy: {turn2}"
    );
    assert!(!turn2.contains("unknown store"), "unexpected store routing error: {turn2}");
}
