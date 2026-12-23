//! End-to-end CLI tests for `imp inspect` across all introspection surfaces
//! (`plugins`, `hooks`, `tools`, `methods`, `config`, `tables`, `trace`) and
//! side-effect-free `*scratch*` dry-runs (`rpc`, `tool`, `commit`) in both text and `--json` modes.

use agent_test_common as common;
use impromptu_store::backend::{CommitOp, Node, StoreRead, StoreReadResult};
use impromptu_store::open_store_path;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

struct TestEnv {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    xdg_data: PathBuf,
    xdg_cfg: PathBuf,
    config_path: PathBuf,
    store_path: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let xdg_data = tmp.path().join("data");
        let xdg_cfg = tmp.path().join("cfg");
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg_data).unwrap();
        std::fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
        std::fs::create_dir_all(&state).unwrap();

        // Install a user plugin with hooks, tools (two_way + one_way), and a custom table.
        let plug_dir = xdg_data.join("impromptu/plugins/demo_probe");
        std::fs::create_dir_all(&plug_dir).unwrap();
        std::fs::write(
            plug_dir.join("plugin.toml"),
            r#"
name = "demo_probe"
version = "0.2.0"
rpc_version = 1
description = "Demo probe plugin for imp inspect tests"
cmd = ["impromptu-demo-probe"]
emits = ["demo.*"]

[capabilities]
allow = ["tools", "events.blocking", "events.observe", "events.emit", "tables"]
emit_allow = ["demo.*"]
read_tables = ["demo_records"]
write_tables = ["demo_records"]

[[callbacks]]
pattern = "turn.*"
mode = "blocking"
priority = 15
state = "own"

[[callbacks]]
pattern = "tool.done"
mode = "async"
priority = 60
state = "none"
delivery = "reliable"

[[tools]]
name = "demo_lookup"
description = "Look up a demo record"
door = "two_way"

[tools.parameters]
type = "object"
required = ["key"]
additionalProperties = false

[tools.parameters.properties.key]
type = "string"
minLength = 1

[[tools]]
name = "demo_purge"
description = "Purge a demo record permanently"
door = "one_way"

[tools.parameters]
type = "object"
required = ["key"]

[tools.parameters.properties.key]
type = "string"

[[tables]]
name = "demo_records"
primary_key = "key"

[[tables.columns]]
name = "key"
type = "text"

[[tables.columns]]
name = "val"
type = "text"
indexed = true
"#,
        )
        .unwrap();

        let store_path = state.join("store.db");
        let store = open_store_path(&store_path).expect("open store");
        store
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("seed-1".into()),
                    tags: vec!["task".into()],
                    owner: "test".into(),
                    body: json!({"title": "seeded task"}),
                }],
            )
            .expect("seed node");
        drop(store);

        let config_path = xdg_cfg.join("impromptu/config.toml");
        std::fs::write(
            &config_path,
            format!(
                r#"
model = "config-layer-model"
api_key = "top-secret-never-leak-999"

[store]
path = "{store}"
role = "lead"

[plugins]
paths = ["{plug}"]

[plugins.demo_probe]
enabled = true
grant_manifest = true

[tool_policy]
deny = ["blocked_cmd"]
confirm_one_way = true

[roles.lead]
model = "role-layer-model"
"#,
                store = store_path.display(),
                plug = plug_dir.display(),
            ),
        )
        .unwrap();

        Self { _tmp: tmp, home, xdg_data, xdg_cfg, config_path, store_path }
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(common::find_imp_binary());
        c.env("HOME", &self.home)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_CONFIG_HOME", &self.xdg_cfg)
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env_remove("IMP_MODEL")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_SOCKET")
            .env_remove("IMP_TOOL_POLICY_DENY")
            .arg("--config")
            .arg(&self.config_path);
        c
    }

    fn run_json(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Value {
        let mut c = self.cmd();
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let out = c.args(args).output().expect("run imp inspect");
        assert!(
            out.status.success(),
            "imp {:?} failed ({:?}):\nstdout: {}\nstderr: {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from imp {:?}: {e}\nraw: {}",
                args,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn run_json_expect_fail(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Value {
        let mut c = self.cmd();
        c.args(args);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let out = c.output().expect("spawn imp");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "expected imp {args:?} to exit non-zero, got success:\nstdout: {stdout}\nstderr: {stderr}"
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON from imp {args:?}: {e}\nstdout: {stdout}"))
    }

    fn run_text(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().expect("run imp inspect text");
        assert!(
            out.status.success(),
            "imp {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        String::from_utf8(out.stdout).expect("utf8")
    }
}

fn live_store_head(path: &Path) -> (u64, bool, Option<Node>) {
    let s = open_store_path(path).expect("reopen store");
    let seq = s.head_seq().expect("head_seq");
    let scratch_exists =
        matches!(s.read(StoreRead::Node { id: "scratch-99".into() }).unwrap(), StoreReadResult::Node(Some(_)));
    let seed = match s.read(StoreRead::Node { id: "seed-1".into() }).unwrap() {
        StoreReadResult::Node(n) => n,
        _ => None,
    };
    (seq, scratch_exists, seed)
}

#[test]
fn imp_inspect_introspects_plugins_hooks_tools_methods_tables_config_and_trace() {
    let env = TestEnv::new();

    // 1. Full overview snapshot (JSON + text)
    let full = env.run_json(&["inspect", "--json"], &[]);
    assert!(full["summary"]["plugins_total"].as_u64().unwrap() >= 1);
    assert!(full["summary"]["tools_total"].as_u64().unwrap() >= 4);
    assert!(full["summary"]["methods_total"].as_u64().unwrap() >= 5);
    let full_text = env.run_text(&["inspect"]);
    assert!(full_text.contains("Runtime Inspector"), "overview missing header:\n{full_text}");
    assert!(full_text.contains("plugins:"), "overview missing plugins line:\n{full_text}");

    // 2. Plugins surface
    let plugins = env.run_json(&["inspect", "plugins", "demo_probe", "--json"], &[]);
    let plist = plugins.as_array().expect("plugins array");
    assert_eq!(plist.len(), 1);
    assert_eq!(plist[0]["name"], json!("demo_probe"));
    assert_eq!(plist[0]["version"], json!("0.2.0"));
    assert_eq!(plist[0]["enabled"], json!(true));

    // 3. Hooks surface (filtered to `turn.start` in priority order)
    let hooks = env.run_json(&["inspect", "hooks", "turn.start", "--json"], &[]);
    let hlist = hooks["hooks"].as_array().or_else(|| hooks.as_array()).expect("hooks list");
    assert!(
        hlist.iter().any(|h| h["plugin"] == "demo_probe" && h["pattern"] == "turn.*"),
        "expected demo_probe turn.* hook in {hooks}"
    );
    for pair in hlist.windows(2) {
        let a = pair[0]["priority"].as_i64().unwrap();
        let b = pair[1]["priority"].as_i64().unwrap();
        assert!(a <= b, "hooks not sorted by priority: {a} > {b}");
    }

    // 4. Tools surface (kernel + plugin tools, door classes, JSON Schemas)
    let tools = env.run_json(&["inspect", "tools", "--json"], &[]);
    let tlist = tools.as_array().expect("tools array");
    assert!(tlist.iter().any(|t| t["name"] == "get_input" && t["source_kind"] == "kernel"));
    assert!(tlist.iter().any(|t| t["name"] == "get_input" && t["source_kind"] == "kernel"));
    let lookup = tlist.iter().find(|t| t["name"] == "demo_lookup").expect("demo_lookup");
    assert_eq!(lookup["door"], json!("two_way"));
    assert_eq!(lookup["permitted"], json!(true));
    assert_eq!(lookup["parameters"]["required"], json!(["key"]));
    let purge = tlist.iter().find(|t| t["name"] == "demo_purge").expect("demo_purge");
    assert_eq!(purge["door"], json!("one_way"));

    // 5. JSON-RPC 2.0 MethodSpecs + schemas
    let methods = env.run_json(&["inspect", "methods", "store/read", "--json"], &[]);
    let mlist = methods.as_array().expect("methods array");
    assert!(mlist.iter().any(|m| m["method"] == "store/read" && m["input_schema"].is_object()));

    // 6. Store tables
    let tables = env.run_json(&["inspect", "tables", "demo_records", "--json"], &[]);
    let tbls = tables.as_array().expect("tables array");
    assert_eq!(tbls.len(), 1);
    assert_eq!(tbls[0]["owner"], json!("demo_probe"));
    assert_eq!(tbls[0]["primary_key"], json!("key"));

    // 7. Config + provenance stack (config -> role -> env -> CLI) + secret redaction
    let cfg_role = env.run_json(&["inspect", "config", "--json"], &[]);
    assert_eq!(cfg_role["effective"]["model"], json!("role-layer-model"));
    let cfg_dump = serde_json::to_string(&cfg_role).unwrap();
    assert!(!cfg_dump.contains("top-secret-never-leak-999"), "leaked api_key: {cfg_dump}");

    let cfg_cli = env.run_json(
        &["--model", "cli-override-model", "inspect", "config", "--json"],
        &[("IMP_TOOL_POLICY_DENY", "env_blocked")],
    );
    let entries = cfg_cli["entries"].as_array().expect("config entries");
    let model_entry = entries.iter().find(|e| e["key"] == "model").expect("model entry");
    assert_eq!(model_entry["value"], json!("cli-override-model"));
    assert_eq!(model_entry["source_kind"], json!("cli"));
    let overridden: Vec<&str> = model_entry["overridden"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["layer_id"].as_str())
        .collect();
    assert!(
        overridden.contains(&"config") && overridden.contains(&"role:lead"),
        "expected config+role:lead in overridden stack: {model_entry}"
    );
    let deny_entry =
        entries.iter().find(|e| e["key"] == "tool_policy.deny").expect("tool_policy.deny entry");
    assert_eq!(deny_entry["source_kind"], json!("env"));
    assert_eq!(deny_entry["value"], json!(["env_blocked"]));
    assert!(
        deny_entry["overridden"].as_array().unwrap().iter().any(|o| o["layer_id"] == "config"),
        "expected env to override config for tool_policy.deny: {deny_entry}"
    );

    // 8. Non-mutating Store event trace + live turn traces from traces.db (read-only)
    let tdb_path = impromptu_core::config::traces_db_path_for_store(&env.store_path);
    assert!(!tdb_path.exists());
    let pre_trace = env.run_json(&["inspect", "trace", "--limit", "10", "--json"], &[]);
    assert_eq!(pre_trace["trace_head_seq"], json!(0));
    assert!(pre_trace["traces"].as_array().unwrap().is_empty());
    assert!(!tdb_path.exists(), "imp inspect trace must never create missing traces.db");

    {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut spec = impromptu_core::plugin::load_plugins_from_roots(&[
                common::find_plugin_manifest("tape").parent().unwrap().to_path_buf(),
            ])
            .unwrap()
            .into_iter()
            .find(|s| s.name == "tape")
            .unwrap();
            spec.env.insert("IMP_STORE_PATH".into(), env.store_path.display().to_string());
            let mut exec = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
            exec.prepare().await.unwrap();
            let proxy = exec.plugin_proxy("tape").unwrap();
            for (kind, payload) in [
                ("turn.start", json!({"prompt": "hi"})),
                ("step.done", json!({"tokens_out": 12})),
                ("tool.done", json!({"tool": "read_file"})),
            ] {
                proxy.call_callback(kind, 1, payload, None, None).await.unwrap();
            }
            // Wait until all 3 async trace writes are visible via tape/latest_seq.
            for _ in 0..50 {
                let v = proxy
                    .call_rpc(
                        impromptu_tape::rpc::METHOD_TAPE_LATEST_SEQ,
                        json!({"store_path": env.store_path.display().to_string()}),
                        Some(std::time::Duration::from_secs(2)),
                    )
                    .await
                    .unwrap();
                if v["seq"].as_i64().unwrap_or(0) >= 3 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            exec.shutdown().await;
        });
    }

    let (seq_before, _, _) = live_store_head(&env.store_path);
    let trace = env.run_json(&["inspect", "trace", "--limit", "10", "--json"], &[]);
    assert_eq!(trace["connected"], json!(true));
    assert_eq!(trace["head_seq"].as_u64(), Some(seq_before));
    assert!(!trace["events"].as_array().unwrap().is_empty());
    let tdb_head_before = trace["trace_head_seq"].as_i64().unwrap();
    assert!(tdb_head_before >= 3, "expected >=3 traces seeded: {trace}");
    let traces_arr = trace["traces"].as_array().expect("traces array");
    assert_eq!(traces_arr.len(), 3, "expected 3 turn/model/tool traces: {trace}");

    let turn_only =
        env.run_json(&["inspect", "trace", "--kind", "turn.*", "--limit", "10", "--json"], &[]);
    let filtered = turn_only["traces"].as_array().unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["kind"], json!("turn.start"));

    let (seq_after, _, _) = live_store_head(&env.store_path);
    assert_eq!(seq_after, seq_before);
    let trace_again = env.run_json(&["inspect", "trace", "--limit", "10", "--json"], &[]);
    assert_eq!(trace_again["trace_head_seq"].as_i64(), Some(tdb_head_before));
}

#[test]
fn imp_inspect_dry_run_rpc_tool_and_scratch_commit_never_mutate_live_store() {
    let env = TestEnv::new();
    let (seq_before, _, seed_before) = live_store_head(&env.store_path);

    // 1. `imp inspect rpc`: valid and schema-invalid calls
    let ok_rpc = env.run_json(
        &["inspect", "rpc", "tools/call", r#"{"name":"demo_lookup","arguments":{"key":"k1"}}"#, "--json"],
        &[],
    );
    assert_eq!(ok_rpc["dry_run"], json!(true));
    assert_eq!(ok_rpc["persisted"], json!(false));
    assert_eq!(ok_rpc["valid"], json!(true), "ok_rpc: {ok_rpc}");

    let bad_rpc = env.run_json_expect_fail(
        &["inspect", "rpc", "tools/call", r#"{"name":123,"turn":"bad"}"#, "--json"],
        &[],
    );
    assert_eq!(bad_rpc["valid"], json!(false));
    assert!(!bad_rpc["errors"].as_array().unwrap().is_empty());

    let sim_read = env.run_json(
        &[
            "inspect",
            "rpc",
            "store/read",
            r#"{"read":{"Node":{"id":"seed-1"}}}"#,
            "--simulate-read",
            "--json",
        ],
        &[],
    );
    assert_eq!(sim_read["valid"], json!(true), "sim_read: {sim_read}");
    assert_eq!(sim_read["persisted"], json!(false));
    assert_eq!(
        sim_read["simulated_result"]["result"]["Node"]["body"]["title"],
        json!("seeded task"),
        "expected seeded node in simulated_result: {sim_read}"
    );
    let bad_sim = env
        .cmd()
        .args(["inspect", "rpc", "tools/call", r#"{"name":"demo_lookup","arguments":{"key":"k1"}}"#, "--simulate-read"])
        .output()
        .unwrap();
    assert!(!bad_sim.status.success());
    assert!(String::from_utf8_lossy(&bad_sim.stderr).contains("store/read"));

    // 2. `imp inspect tool`: schema + door + policy gate
    let ok_tool = env.run_json(&["inspect", "tool", "demo_lookup", r#"{"key":"abc"}"#, "--json"], &[]);
    assert_eq!(ok_tool["dry_run"], json!(true));
    assert_eq!(ok_tool["persisted"], json!(false));
    assert_eq!(ok_tool["valid"], json!(true), "ok_tool: {ok_tool}");
    assert_eq!(ok_tool["permitted"], json!(true));

    let bad_tool = env.run_json_expect_fail(
        &["inspect", "tool", "demo_lookup", r#"{"key":42,"extra":true}"#, "--json"],
        &[],
    );
    assert_eq!(bad_tool["valid"], json!(false));

    let one_way = env.run_json_expect_fail(
        &["inspect", "tool", "demo_purge", r#"{"key":"abc"}"#, "--json"],
        &[("IMP_TOOL_POLICY_MAX_DOOR", "two_way")],
    );
    assert_eq!(one_way["door"], json!("one_way"));
    assert_eq!(one_way["permitted"], json!(false), "max_door=two_way must block one_way: {one_way}");

    // 3. `imp inspect commit`: forks seeded SQLite store, checks CAS, diffs + reads, rolls back
    let scratch = env.run_json(
        &[
            "inspect",
            "commit",
            "--preconditions",
            r#"[{"NodeVersion":{"id":"seed-1","expected":1}}]"#,
            "--ops",
            r#"[{"PutNode":{"id":"scratch-99","tags":["note"],"owner":"test","body":{"title":"ephemeral"}}},{"PutNode":{"id":"seed-1","tags":["task"],"owner":"test","body":{"title":"edited-in-scratch"}}}]"#,
            "--reads",
            r#"[{"Node":{"id":"scratch-99"}}]"#,
            "--json",
        ],
        &[],
    );
    assert_eq!(scratch["ok"], json!(true), "scratch failed: {scratch}");
    assert_eq!(scratch["rolled_back"], json!(true));
    assert_eq!(scratch["fork"]["seeded_from_store"], json!(true));
    assert_eq!(scratch["diff"]["nodes_created"].as_array().unwrap().len(), 1);
    assert_eq!(scratch["diff"]["nodes_updated"].as_array().unwrap().len(), 1);
    assert_eq!(scratch["reads"].as_array().unwrap().len(), 1);

    // Prove live SQLite store was never written!
    let (seq_after, scratch_exists, seed_after) = live_store_head(&env.store_path);
    assert_eq!(seq_after, seq_before, "scratch commit must not advance live store seq");
    assert!(!scratch_exists, "scratch-99 must not persist in live store");
    assert_eq!(seed_after, seed_before, "seed-1 must remain untouched in live store");
}

#[test]
fn imp_inspect_tool_dry_run_matches_safe_fs_safe_shell_and_tool_policy_toggles() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let fs_manifest = common::find_plugin_manifest("fs");
    let shell_manifest = common::find_plugin_manifest("shell");
    let fs_bin = common::find_runfile("impromptu-fs");
    let bin_dir = fs_bin.parent().unwrap().to_path_buf();
    let imp_bin = common::find_imp_binary();

    let run_inspect = |cfg_path: &Path, tool: &str, args: &str| -> Value {
        let out = Command::new(&imp_bin)
            .current_dir(&ws)
            .env("IMP_PLUGIN_BIN_DIR", &bin_dir)
            .env("IMP_FS_ROOT", &ws)
            .env("IMP_SHELL_ROOT", &ws)
            .args([
                "--config",
                &cfg_path.to_string_lossy(),
                "inspect",
                "tool",
                tool,
                args,
                "--json",
            ])
            .output()
            .expect("spawn imp inspect tool");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "parse inspect stdout failed ({e}): status={:?} stdout={} stderr={}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    };

    let base_plugins = format!(
        "[plugins]\npaths = [\"{}\", \"{}\"]\n\
         [plugins.fs]\ngrant_manifest = true\n\
         [plugins.shell]\ngrant_manifest = true\n",
        fs_manifest.display(),
        shell_manifest.display(),
    );

    // 1. Default-on (`safe_fs`, `safe_shell`, `tool_policy` all active):
    //    - `read_file` on credential path is vetoed by `safe_fs` (dry-run, zero persistence).
    //    - `run_shell_command` matching `deny_prefixes` / credential access is vetoed by `safe_shell`.
    //    - `read_file` inside workspace passes.
    let cfg_on = tmp.path().join("on.toml");
    std::fs::write(
        &cfg_on,
        format!(
            "{base_plugins}\n[plugins.safe_shell]\ndeny_prefixes = [\"rm -rf\"]\n"
        ),
    )
    .unwrap();
    let inside = ws.join("ok.txt");
    std::fs::write(&inside, "hello").unwrap();
    let ok_fs = run_inspect(
        &cfg_on,
        "read_file",
        &json!({"file_path": inside.display().to_string()}).to_string(),
    );
    assert_eq!(ok_fs["valid"], json!(true), "ok_fs: {ok_fs}");
    assert_eq!(ok_fs["persisted"], json!(false));

    let cred_path = ws.join(".ssh/id_rsa");
    let deny_fs = run_inspect(
        &cfg_on,
        "read_file",
        &json!({"file_path": cred_path.display().to_string()}).to_string(),
    );
    assert_eq!(deny_fs["valid"], json!(false), "safe_fs must veto credential read: {deny_fs}");
    assert_eq!(deny_fs["permitted"], json!(false));

    let deny_sh = run_inspect(
        &cfg_on,
        "run_shell_command",
        r#"{"command":"rm -rf build"}"#,
    );
    assert_eq!(deny_sh["valid"], json!(false), "safe_shell must veto deny_prefixes: {deny_sh}");
    assert_eq!(deny_sh["permitted"], json!(false));

    // 2. Operator disables `safe_fs` and `safe_shell`: capability tools remain registered and
    //    both dry-run calls become `valid: true, permitted: true`.
    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(
        &cfg_off,
        format!(
            "{base_plugins}\n[plugins.safe_fs]\nenabled = false\n[plugins.safe_shell]\nenabled = false\n"
        ),
    )
    .unwrap();
    let pass_fs = run_inspect(
        &cfg_off,
        "read_file",
        &json!({"file_path": cred_path.display().to_string()}).to_string(),
    );
    assert_eq!(pass_fs["valid"], json!(true), "safe_fs=false must allow in inspect: {pass_fs}");
    assert_eq!(pass_fs["permitted"], json!(true));

    let pass_sh = run_inspect(
        &cfg_off,
        "run_shell_command",
        r#"{"command":"rm -rf build"}"#,
    );
    assert_eq!(pass_sh["valid"], json!(true), "safe_shell=false must allow in inspect: {pass_sh}");
    assert_eq!(pass_sh["permitted"], json!(true));

    // 3. `[plugins.tool_policy]` deny blocks `read_file`; `[plugins.tool_policy] enabled = false`
    //    restores permission verbatim.
    let cfg_tp_deny = tmp.path().join("tp_deny.toml");
    std::fs::write(
        &cfg_tp_deny,
        format!("{base_plugins}\n[plugins.tool_policy]\ndeny = [\"read_file\"]\n"),
    )
    .unwrap();
    let tp_blocked = run_inspect(
        &cfg_tp_deny,
        "read_file",
        &json!({"file_path": inside.display().to_string()}).to_string(),
    );
    assert_eq!(tp_blocked["valid"], json!(false), "tp_blocked: {tp_blocked}");
    assert_eq!(tp_blocked["permitted"], json!(false));

    let cfg_tp_off = tmp.path().join("tp_off.toml");
    std::fs::write(
        &cfg_tp_off,
        format!(
            "{base_plugins}\n[plugins.tool_policy]\nenabled = false\ndeny = [\"read_file\"]\n"
        ),
    )
    .unwrap();
    let tp_allowed = run_inspect(
        &cfg_tp_off,
        "read_file",
        &json!({"file_path": inside.display().to_string()}).to_string(),
    );
    assert_eq!(tp_allowed["valid"], json!(true), "tp_allowed: {tp_allowed}");
    assert_eq!(tp_allowed["permitted"], json!(true));
}

#[test]
fn inspect_config_resolves_canonical_agents_nested_types_and_legacy_roles() {
    let env = TestEnv::new();
    let cos_bundle = env.config_path.parent().unwrap().join("bundles/cos");
    let nested_bundle = cos_bundle.join("agents/workflow-auditor");
    std::fs::create_dir_all(&nested_bundle).unwrap();
    std::fs::write(cos_bundle.join("config.toml"), "model = \"cos-bundle-model\"\n").unwrap();
    std::fs::write(nested_bundle.join("config.toml"), "model = \"auditor-bundle-model\"\n")
        .unwrap();
    std::fs::write(
        &env.config_path,
        format!(
            r#"
model = "base-model"

[store]
path = "{store}"
role = "cos"

[agents.cos]
bundle = "bundles/cos"

[agents."cos/inline-sub".config]
model = "inline-sub-model"

[roles.lead]
model = "legacy-lead-model"
"#,
            store = env.store_path.display(),
        ),
    )
    .unwrap();

    for (args, role_id, expected_model, expected_label) in [
        (vec!["inspect", "config", "--json"], "cos", "cos-bundle-model", "[agents.cos.config]"),
        (
            vec!["--role", "cos/workflow-auditor", "inspect", "config", "--json"],
            "cos/workflow-auditor",
            "auditor-bundle-model",
            "[agents.cos/workflow-auditor.config]",
        ),
        (
            vec!["--role", "cos/inline-sub", "inspect", "config", "--json"],
            "cos/inline-sub",
            "inline-sub-model",
            "[agents.cos/inline-sub.config]",
        ),
        (
            vec!["--role", "lead", "inspect", "config", "--json"],
            "lead",
            "legacy-lead-model",
            "[roles.lead]",
        ),
    ] {
        let out = env.run_json(&args, &[]);
        assert_eq!(out["effective"]["model"], json!(expected_model), "role={role_id}");
        let layers = out["layers"].as_array().expect("layers");
        let role_layer = layers
            .iter()
            .find(|l| l["id"] == format!("role:{role_id}"))
            .expect("role layer");
        assert_eq!(role_layer["label"], json!(expected_label), "role={role_id}");
    }

    // Duplicate same-ID `[roles.<id>]` + `[agents.<id>]` fails loudly.
    std::fs::write(&env.config_path, "[roles.cos]\n[agents.cos]\n").unwrap();
    let bad = env
        .cmd()
        .args(["--role", "cos", "inspect", "config", "--json"])
        .output()
        .expect("run imp inspect on conflict");
    assert!(!bad.status.success(), "expected conflict error");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("conflicting agent definition"), "stderr={stderr}");
}

#[test]
fn inspect_arch_emits_deterministic_health_report_and_enforces_ratchet() {
    let env = TestEnv::new();
    let ws = env.config_path.parent().unwrap().join("arch_ws");
    let write = |rel: &str, body: &str| {
        let p = ws.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };

    write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"imp\", \"plugins/p1\"]\n");
    write("ARCHITECTURE.md", "# Arch\n- `plugins/p1/`\n");
    write("plugins/README.md", "# Plugins\n- `plugins/p1/`\n");
    write("core/Cargo.toml", "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\n[dependencies]\n");
    write("core/src/lib.rs", "pub fn ok() {}\n");
    write(
        "imp/Cargo.toml",
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_p1 = { path = \"../plugins/p1\" }\n",
    );
    write(
        "imp/src/builtins.rs",
        "//! 1 OSS plugins.\npub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[\"p1\"];\n",
    );
    write(
        "plugins/p1/Cargo.toml",
        "[package]\nname = \"impromptu_p1\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../../core\" }\n",
    );
    write(
        "plugins/p1/plugin.toml",
        "name = \"p1\"\nrpc_version = 1\ninproc_only = true\n\n[capabilities]\nallow = [\"p1_ping\"]\nemit_allow = [\"p1.done\"]\n\n[[groups]]\nname = \"p1\"\ntools = [\"p1_ping\"]\n\n[groups.config_schema]\ntype = \"object\"\nx-section = \"plugins.p1\"\n",
    );
    write("plugins/p1/src/lib.rs", "pub fn p1_ping() {}\n");
    write(
        "verifiers/arch_ratchet.toml",
        "schema_version = 1\n[metrics]\nl2_sibling_dep_edges = 0\nmissing_manifests_or_unbundled = 0\nempty_plugin_groups = 0\nundeclared_or_colliding_tools = 0\nedge_alias_and_unowned_seams = 0\ncross_plugin_state_or_config_peeks = 0\nmissing_config_x_sections = 0\nundeclared_orm_tables = 0\nui_manifest_drift = 0\ndead_or_unmounted_surfaces = 0\nprod_rs_files_over_2500_loc = 0\nui_plugin_dep_count = 0\nui_domain_api_loc = 0\narch_doc_drift = 0\n",
    );

    let ws_str = ws.display().to_string();
    let out1 = env
        .cmd()
        .args(["inspect", "arch", "--root", &ws_str, "--check", "--json"])
        .output()
        .expect("run imp inspect arch 1");
    let out2 = env
        .cmd()
        .args(["inspect", "arch", "--root", &ws_str, "--check", "--json"])
        .output()
        .expect("run imp inspect arch 2");
    assert!(out1.status.success(), "stderr={}", String::from_utf8_lossy(&out1.stderr));
    assert_eq!(out1.stdout, out2.stdout, "imp inspect arch --json must be byte-identical");
    let parsed: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(parsed["schema_version"], json!(1));
    assert_eq!(parsed["suite_id"], json!("arch"));
    assert_eq!(parsed["kind"], json!("architecture"));
    assert_eq!(parsed["status"], json!("pass"));

    // Regression fails `--check` non-zero with deterministic violation fingerprint.
    write("ARCHITECTURE.md", "# Arch\n");
    let fail = env
        .cmd()
        .args(["inspect", "arch", "--root", &ws_str, "--check", "--json"])
        .output()
        .expect("run imp inspect arch regressed");
    assert!(!fail.status.success(), "expected non-zero exit on arch regression");
    let fail_parsed: serde_json::Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(fail_parsed["status"], json!("fail"));
    assert!(!fail_parsed["violations"].as_array().unwrap().is_empty());
}

#[test]
fn inspect_efficiency_emits_canonical_health_report_and_respects_check_and_ratchet() {
    let env = TestEnv::new();
    let store_str = env.store_path.display().to_string();

    // Empty store passes cleanly and produces byte-identical JSON across runs.
    let out1 = env
        .cmd()
        .args([
            "inspect",
            "efficiency",
            "--store",
            &store_str,
            "--now-ms",
            "1800000000000",
            "--check",
            "--json",
        ])
        .output()
        .expect("run imp inspect efficiency 1");
    let out2 = env
        .cmd()
        .args([
            "inspect",
            "efficiency",
            "--store",
            &store_str,
            "--now-ms",
            "1800000000000",
            "--check",
            "--json",
        ])
        .output()
        .expect("run imp inspect efficiency 2");
    assert!(out1.status.success(), "stderr={}", String::from_utf8_lossy(&out1.stderr));
    assert_eq!(out1.stdout, out2.stdout, "imp inspect efficiency --json must be byte-identical");
    let parsed: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(parsed["schema_version"], json!(1));
    assert_eq!(parsed["suite_id"], json!("runtime-efficiency"));
    assert_eq!(parsed["kind"], json!("runtime"));
    assert_eq!(parsed["status"], json!("pass"));

    // Text mode renders cleanly as well.
    let txt = env
        .cmd()
        .args([
            "inspect",
            "efficiency",
            "--store",
            &store_str,
            "--now-ms",
            "1800000000000",
        ])
        .output()
        .expect("run imp inspect efficiency text");
    assert!(txt.status.success());
    let txt_str = String::from_utf8_lossy(&txt.stdout);
    assert!(txt_str.contains("(runtime-efficiency) -> status: pass"), "txt={txt_str}");

    // Seed efficiency violations directly into store.db (`compaction.done` thrash +
    // repeated `task_dispatch.failed`) -> `--check` and `--ratchet` fail non-zero!
    let store = open_store_path(&env.store_path).unwrap();
    let caller = impromptu_store::Caller::human("alice").unwrap();
    for i in 0..6 {
        store
            .emit_event(
                &caller,
                "task_dispatch.failed",
                "role:lead",
                Some(json!({
                    "task_id": format!("task-{i}"),
                    "reason": "env: 'node': No such file or directory",
                })),
            )
            .unwrap();
    }
    store
        .emit_event(
            &caller,
            "compaction.limit_reached",
            "agent:worker-1",
            Some(json!({ "agent_id": "worker-1", "tokens": 200_000 })),
        )
        .unwrap();
    drop(store);

    let ratchet_path = env._tmp.path().join("eff_ratchet.toml");
    std::fs::write(&ratchet_path, "schema_version = 1\n[metrics]\n").unwrap();
    let fail = env
        .cmd()
        .args([
            "inspect",
            "efficiency",
            "--store",
            &store_str,
            "--check",
            "--ratchet",
            &ratchet_path.display().to_string(),
            "--json",
        ])
        .output()
        .expect("run imp inspect efficiency failing");
    assert!(!fail.status.success(), "expected non-zero exit on efficiency violations");
    let fail_parsed: serde_json::Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(fail_parsed["status"], json!("fail"));
    assert!(!fail_parsed["violations"].as_array().unwrap().is_empty());
}
