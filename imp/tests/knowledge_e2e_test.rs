//! E2E tests verifying `default_oss_plugin_roots()` / `imp` auto-loads `impromptu-knowledge`,
//! executes `knowledge_{create,update,read,search}` (including typo fuzzy search) over `Store`,
//! and injects `kind:decision` + `scope:shared` artifacts on `turn.start`.

use agent_test_common as common;
use clap::Parser;
use common::{count_script, find_runfile, parse_jsonl, write_executable, write_file};
use impromptu::default_config::{default_oss_plugin_roots, resolve_default_oss_config};
use impromptu::{Agent, AgentCli};
use impromptu_turn::{ContextTurnExt, FuncToolExt};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

fn resolve_knowledge_manifest_from_default_oss_roots() -> std::path::PathBuf {
    default_oss_plugin_roots()
        .into_iter()
        .find(|p| p.to_string_lossy().ends_with("packages/knowledge/plugin.toml"))
        .expect("default_oss_plugin_roots() must include packages/knowledge/plugin.toml")
}

#[test]
fn default_oss_plugin_roots_and_config_include_knowledge() {
    let manifest = resolve_knowledge_manifest_from_default_oss_roots();
    assert!(manifest.is_file(), "missing manifest at {}", manifest.display());

    let root = manifest.parent().unwrap().to_path_buf();
    let specs = impromptu::runtime::plugin_fs::load_plugins_from_roots(&[root]).unwrap();
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec.name, "knowledge");
    let tool_names: Vec<&str> = spec.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        tool_names,
        vec!["knowledge_create", "knowledge_update", "knowledge_read", "knowledge_search"]
    );
    assert!(spec.callbacks.iter().any(|c| c.pattern == "turn.start"));

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = common::with_env("IMP_STATE_DIR", Some(tmp.path().to_str().unwrap()), || {
        resolve_default_oss_config().unwrap().expect("default OSS config path")
    });
    let raw = fs::read_to_string(&cfg_path).unwrap();
    assert!(raw.contains("knowledge/plugin.toml"), "missing knowledge manifest in {raw}");
    assert!(raw.contains("[plugins.knowledge]"), "missing [plugins.knowledge] in {raw}");
    assert!(!raw.contains("[plugins.oop"), "unexpected legacy [plugins.oop] in {raw}");
}

#[tokio::test]
async fn agent_builtin_plugin_roots_exposes_knowledge_tools_with_empty_plugins_paths() {
    let knowledge_manifest = resolve_knowledge_manifest_from_default_oss_roots();
    let knowledge_root = knowledge_manifest.parent().unwrap().to_path_buf();
    let knowledge_bin = find_runfile("impromptu-knowledge");
    let store_bin = find_runfile("impromptu-store");

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("builtin.db");
    let cfg = write_file(
        &tmp.path().join("cfg.toml"),
        &format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = []\n",
            db.display()
        ),
    );
    let sock = impromptu_store::resolve_shared_store_socket_path(&db);
    let _server =
        impromptu_store::SharedStoreServer::spawn(Some(&store_bin), Some(&db), &sock).unwrap();

    let tool_names = Arc::new(Mutex::new(Vec::<String>::new()));
    let tool_names_cb = Arc::clone(&tool_names);

    let cli = AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg.to_str().unwrap(),
        "--store",
        db.to_str().unwrap(),
        "run",
        "-p",
        "check tools",
    ])
    .unwrap();

    Agent::new()
        .with_builtin_plugin_roots([knowledge_root])
        .with_plugin_env(
            "knowledge",
            impromptu_store::STORE_SOCKET_ENV,
            sock.to_string_lossy().into_owned(),
        )
        .with_cli(cli)
        .with_model_wiring(move |ctx, _, _, _, _, _| {
            *tool_names_cb.lock().unwrap() = ctx
                .funcs
                .iter()
                .filter(|f| f.is_tool())
                .map(|f| f.name.clone())
                .collect();
            ctx.set_model(Arc::new(common::MockModel::static_reply("builtin-ok")));
        })
        .run()
        .await
        .unwrap();

    // Also keep `impromptu-knowledge` binary path verified alongside `builtin_plugin_roots`.
    assert!(knowledge_bin.is_file(), "missing {}", knowledge_bin.display());
    let got = tool_names.lock().unwrap();
    for expected in
        ["knowledge_create", "knowledge_update", "knowledge_read", "knowledge_search"]
    {
        assert!(got.iter().any(|n| n == expected), "missing tool {expected} in {got:?}");
    }
}

fn run_imp_with_knowledge(
    home: &Path,
    state: &Path,
    cfg: &Path,
    db: &Path,
    store_bin: &Path,
    plugin_bin_dir: &Path,
    prompt: &str,
) -> Vec<Value> {
    let mut cmd = Command::new(common::find_imp_binary());
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|s| s.starts_with("IMP_")) {
            cmd.env_remove(k);
        }
    }
    let out = cmd
        .env("HOME", home)
        .env("XDG_STATE_HOME", state)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IMP_STORE_BIN", store_bin)
        .env("IMP_PLUGIN_BIN_DIR", plugin_bin_dir)
        .args([
            "--config",
            &cfg.display().to_string(),
            "--store",
            &db.display().to_string(),
            "--principal",
            "worker-knowledge",
            "--output-format",
            "jsonl",
            "run",
            "-p",
            prompt,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "imp failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_jsonl(&out.stdout)
}

#[test]
fn imp_cli_e2e_knowledge_crud_fuzzy_search_and_shared_decision_injection() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let knowledge_manifest = resolve_knowledge_manifest_from_default_oss_roots();
    let knowledge_bin = find_runfile("impromptu-knowledge");
    let store_bin = find_runfile("impromptu-store");
    let plugin_bin_dir = knowledge_bin.parent().unwrap();
    let db = tmp.path().join("knowledge_e2e.db");

    // 1. Turn 1: Drive `knowledge_create` (doc + shared decision) -> `knowledge_update` ->
    //    `knowledge_search` (typo "fuYzy") -> `knowledge_read` ("aux://kn-000001") via `imp`.
    let req1_log = tmp.path().join("reqs1.jsonl");
    let cnt1 = tmp.path().join("cnt1");
    let body1 = format!(
        r#"cat >> "{log}"; echo "" >> "{log}"
if [ "$c" -eq 1 ]; then
  echo '{{"calls":[{{"id":"c1","name":"knowledge_create","args":{{"kind":"doc","title":"Fuzzy Search Architecture","summary":"Initial fuzzy doc","body":"initial fuzzy body","tags":["search"]}}}}],"tokens_in":10,"tokens_out":5}}'
elif [ "$c" -eq 2 ]; then
  echo '{{"calls":[{{"id":"c2","name":"knowledge_create","args":{{"kind":"decision","scope":"shared","title":"Always Use Store","summary":"Persist shared decisions in Store","body":"Shared decisions must survive restarts."}}}}],"tokens_in":10,"tokens_out":5}}'
elif [ "$c" -eq 3 ]; then
  echo '{{"calls":[{{"id":"c3","name":"knowledge_update","args":{{"id":"aux://kn-000001","expected_version":1,"summary":"Updated fuzzy summary","body":"updated fuzzy matching via Damerau-Levenshtein"}}}}],"tokens_in":10,"tokens_out":5}}'
elif [ "$c" -eq 4 ]; then
  echo '{{"calls":[{{"id":"c4","name":"knowledge_search","args":{{"query":"fuYzy"}}}}],"tokens_in":10,"tokens_out":5}}'
elif [ "$c" -eq 5 ]; then
  echo '{{"calls":[{{"id":"c5","name":"knowledge_read","args":{{"id":"aux://kn-000001"}}}}],"tokens_in":10,"tokens_out":5}}'
else
  echo '{{"text":"knowledge-e2e-ok","tokens_in":10,"tokens_out":5}}'
fi"#,
        log = req1_log.display()
    );
    let model1 = write_executable(&tmp.path().join("model1.sh"), &count_script(&cnt1, &body1));
    let cfg1 = write_file(
        &tmp.path().join("cfg1.toml"),
        &format!(
            "[models]\ncmd = \"/bin/bash {}\"\ntimeout_secs = 20\n\n[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.knowledge]\ngrant_manifest = true\n",
            model1.display(),
            db.display(),
            knowledge_manifest.display(),
        ),
    );

    let events1 = run_imp_with_knowledge(
        &home,
        &state,
        &cfg1,
        &db,
        &store_bin,
        plugin_bin_dir,
        "exercise knowledge tools",
    );
    let done1 = events1.into_iter().find(|v| v["event"] == "run.done").expect("run.done #1");
    assert_eq!(done1["ok"], true, "done1={done1}");
    assert_eq!(done1["output"], "knowledge-e2e-ok");

    let reqs1 = parse_jsonl(&fs::read(&req1_log).unwrap());
    assert_eq!(reqs1.len(), 6, "expected 6 model requests in turn 1, got {}", reqs1.len());

    // Verify codemode surfaces are exposed while secondary knowledge tools are deferred
    // (yet still authorized and executed across the turn).
    let tool_names: Vec<&str> = reqs1[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"tool_search"), "missing tool_search in {tool_names:?}");
    assert!(tool_names.contains(&"tool_execute"), "missing tool_execute in {tool_names:?}");
    for deferred in ["knowledge_create", "knowledge_update", "knowledge_read", "knowledge_search"]
    {
        assert!(
            !tool_names.contains(&deferred),
            "secondary tool {deferred} should be deferred when codemode is active: {tool_names:?}"
        );
    }

    // Verify tool results recorded across the 5 tool calls in the final request payload.
    let last_msgs = reqs1.last().unwrap()["messages"].as_array().unwrap();
    let tool_results_json = serde_json::to_string(last_msgs).unwrap();
    assert!(
        tool_results_json.contains("kn-000001") && tool_results_json.contains("aux://kn-000001"),
        "missing created kn-000001 / aux://kn-000001 in {tool_results_json}"
    );
    assert!(
        tool_results_json.contains("kn-000002"),
        "missing shared decision kn-000002 in {tool_results_json}"
    );
    assert!(
        tool_results_json.contains("updated fuzzy matching via Damerau-Levenshtein"),
        "missing updated body from knowledge_read in {tool_results_json}"
    );

    // Inspect exact search & read results from requests[4] (after knowledge_search) and requests[5].
    let search_res_str = serde_json::to_string(&reqs1[4]["messages"]).unwrap();
    assert!(
        search_res_str.contains("kn-000001") && search_res_str.contains("Updated fuzzy summary"),
        "typo query 'fuYzy' must hit kn-000001: {search_res_str}"
    );

    // 2. Turn 2 (fresh `imp` invocation against the same Store): verify `turn.start` injects
    //    `kind:decision` + `scope:shared` (`Always Use Store`) into the system prompt.
    let req2_log = tmp.path().join("reqs2.jsonl");
    let model2 = write_executable(
        &tmp.path().join("model2.sh"),
        &format!(
            "#!/bin/sh\ncat >> \"{0}\"; echo \"\" >> \"{0}\"\necho '{{\"text\":\"turn2-injected-ok\",\"tokens_in\":5,\"tokens_out\":3}}'\n",
            req2_log.display()
        ),
    );
    let cfg2 = write_file(
        &tmp.path().join("cfg2.toml"),
        &format!(
            "[models]\ncmd = \"/bin/sh {}\"\ntimeout_secs = 20\n\n[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.knowledge]\ngrant_manifest = true\n",
            model2.display(),
            db.display(),
            knowledge_manifest.display(),
        ),
    );
    let events2 = run_imp_with_knowledge(
        &home,
        &state,
        &cfg2,
        &db,
        &store_bin,
        plugin_bin_dir,
        "verify turn.start decision injection",
    );
    let done2 = events2.into_iter().find(|v| v["event"] == "run.done").expect("run.done #2");
    assert_eq!(done2["ok"], true, "done2={done2}");
    assert_eq!(done2["output"], "turn2-injected-ok");

    let reqs2 = parse_jsonl(&fs::read(&req2_log).unwrap());
    let sys_prompt = reqs2[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "system")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    assert!(
        sys_prompt.contains("## Shared Swarm Decisions")
            && sys_prompt.contains("kn-000002")
            && sys_prompt.contains("Persist shared decisions in Store"),
        "turn.start must inject shared decision into system prompt, got: {sys_prompt}"
    );
}
