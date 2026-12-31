//! Focused M0.2 tests for `[agents.<id>]`, `[deploy.<name>]`, flat `StackEntry` bundle resolution,
//! `extends` DAG/cycle detection, pinned-policy & monotonic `tool_policy` preservation, lexical
//! nested sub-agent scoping, `agent/profiles/cos/AGENT.md` frontmatter stripping, and legacy
//! `[roles.*]` / `[swarm.pools.*]` rolling-deploy compatibility.

use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
use impromptu_swarm::agent_bundle::StackEntry;
use impromptu_swarm::{
    collect_registered_agent_types, parse_role_pools_from_root, resolve_agent_and_swarm_models,
    strip_yaml_frontmatter, AgentCatalog, AgentEntryOrigin, AgentRuntime, AgentRuntimeKind,
    AgentTypeId, BundleResolveOptions, ExecProtocol, PoolBinding, PoolScope, RoleLifecycle,
    ScopeResolveError, WorkspaceMode,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn load_config_json(path: &Path) -> Result<serde_json::Value, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    parse_config_str(Some(ConfigFormat::from_path(path).as_str()), &raw)
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn repo_cos_bundle_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let from_manifest = manifest_dir.join("../../agent/profiles/cos");
    if from_manifest.join("AGENT.md").is_file() {
        return from_manifest;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(srcdir)];
        while let Some(dir) = stack.pop() {
            let candidate = dir.join("agent/profiles/cos/AGENT.md");
            if candidate.is_file() {
                return dir.join("agent/profiles/cos");
            }
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() && p.components().count() < 16 {
                        stack.push(p);
                    }
                }
            }
        }
    }
    panic!("could not locate checked-in agent/profiles/cos/AGENT.md bundle");
}

#[test]
fn parses_imp_exec_and_endpoint_agents_and_deployments() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    write_file(
        &cfg,
        r#"
[agents.worker]
trust_domain = "repo-dev"
description = "Base worker"
[agents.worker.config]
model = "base-model"

[agents.worker-rust]
extends = "worker"
[agents.worker-rust.config]
model = "strong-coding-model"
[agents.worker-rust.config.skills]
paths = ["skills/verify"]

[agents.ci-watcher]
runtime = "exec"
trust_domain = "ci-ro"
protocol = "stdio-v1"
command = ["./tools/ci-watcher"]
args = ["--poll-secs", "60"]
env_passthrough = ["CI_READ_TOKEN"]
[agents.ci-watcher.env]
MODE = "ro"

[agents.remote-triage]
runtime = "endpoint"
trust_domain = "external"
uri = "https://triage.example.test/events"

[deploy.worker-local]
type = "worker-rust"
handles = ["type:worker-rust", "role:worker"]
target = "proc://"
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
workspace = "isolated"
sandbox = "dev"

[deploy.worker-remote]
type = "worker"
target = "ssh://build-a"
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 2
workspace = "isolated"
[deploy.worker-remote.config]
model = "remote-model"

[deploy.ci-watcher]
type = "ci-watcher"
lifecycle = "oneshot"

[deploy.remote-triage]
type = "remote-triage"
lifecycle = "standing"
"#,
    );

    let catalog = AgentCatalog::from_config_path(&cfg).unwrap();
    assert!(catalog.warnings.is_empty(), "unexpected warnings: {:?}", catalog.warnings);

    let rust_id = AgentTypeId::parse("worker-rust").unwrap();
    let rust = catalog.resolve_agent(&rust_id, &BundleResolveOptions::default()).unwrap();
    assert_eq!(rust.runtime.kind(), AgentRuntimeKind::Imp);
    assert_eq!(rust.trust_domain.as_deref(), Some("repo-dev"));
    assert_eq!(rust.description.as_deref(), Some("Base worker"));
    assert_eq!(rust.config["model"], json!("strong-coding-model"));
    assert_eq!(
        rust.config["skills"]["paths"],
        json!([tmp.path().join("skills/verify").to_string_lossy().into_owned()])
    );

    let ci_id = AgentTypeId::parse("ci-watcher").unwrap();
    let ci = catalog.resolve_agent(&ci_id, &BundleResolveOptions::default()).unwrap();
    match &ci.runtime {
        AgentRuntime::Exec(ex) => {
            assert_eq!(ex.protocol, ExecProtocol::StdioV1);
            assert_eq!(ex.command, vec!["./tools/ci-watcher"]);
            assert_eq!(ex.args, vec!["--poll-secs", "60"]);
            assert_eq!(ex.env_passthrough, vec!["CI_READ_TOKEN"]);
            assert_eq!(ex.env.get("MODE").map(String::as_str), Some("ro"));
        }
        other => panic!("expected exec runtime, got {other:?}"),
    }

    let ep_id = AgentTypeId::parse("remote-triage").unwrap();
    let ep = catalog.resolve_agent(&ep_id, &BundleResolveOptions::default()).unwrap();
    match &ep.runtime {
        AgentRuntime::Endpoint(spec) => {
            assert_eq!(spec.uri.as_deref(), Some("https://triage.example.test/events"));
        }
        other => panic!("expected endpoint runtime, got {other:?}"),
    }

    let root = load_config_json(&cfg).unwrap();
    let pools = parse_role_pools_from_root(&root, &cfg).unwrap();
    // Endpoint deployments have zero local process supervision.
    assert!(!pools.contains_key("remote-triage"));
    assert_eq!(pools["worker-local"].agent_type.as_deref(), Some("worker-rust"));
    assert_eq!(pools["worker-local"].role_model.as_deref(), Some("strong-coding-model"));
    assert_eq!(pools["worker-local"].lifecycle, RoleLifecycle::Scoped);
    assert_eq!(pools["worker-local"].scope, PoolScope::Task);
    assert_eq!(pools["worker-local"].binding, PoolBinding::TaskClaim);
    assert_eq!(pools["worker-local"].workspace_mode, Some(WorkspaceMode::Isolated));
    assert_eq!(pools["worker-local"].target_uri, None);

    assert_eq!(pools["worker-remote"].agent_type.as_deref(), Some("worker"));
    assert_eq!(pools["worker-remote"].target_scheme.as_deref(), Some("ssh"));
    assert_eq!(pools["worker-remote"].target_uri.as_deref(), Some("ssh://build-a"));
    assert_eq!(pools["worker-remote"].model.as_deref(), Some("remote-model"));

    assert_eq!(pools["ci-watcher"].command, vec!["./tools/ci-watcher"]);
    assert_eq!(pools["ci-watcher"].target_scheme.as_deref(), Some("stdio"));

    let (m, _) = resolve_agent_and_swarm_models(&root, &cfg, Some("worker-rust")).unwrap();
    assert_eq!(m.as_deref(), Some("strong-coding-model"));

    // Reject runtime = "exec" deployed on inproc://.
    let bad_inproc = tmp.path().join("bad_inproc.toml");
    write_file(
        &bad_inproc,
        r#"
[agents.ext]
runtime = "exec"
command = ["/bin/true"]
[deploy.ext]
type = "ext"
target = "inproc://"
"#,
    );
    let err = AgentCatalog::from_config_path(&bad_inproc).unwrap_err();
    assert!(err.contains("inproc://"), "unexpected error: {err}");
}

#[test]
fn extends_detects_cycles_unknown_base_depth_and_supports_dag() {
    let tmp = tempfile::tempdir().unwrap();

    let self_cycle = tmp.path().join("self.toml");
    write_file(&self_cycle, "[agents.a]\nextends = \"a\"\n");
    let err = AgentCatalog::from_config_path(&self_cycle).unwrap_err();
    assert!(err.contains("cycle") && err.contains("a -> a"), "unexpected error: {err}");

    let two_cycle = tmp.path().join("two.toml");
    write_file(&two_cycle, "[agents.a]\nextends = \"b\"\n[agents.b]\nextends = \"a\"\n");
    let err = AgentCatalog::from_config_path(&two_cycle).unwrap_err();
    assert!(err.contains("cycle") && err.contains("a -> b -> a"), "unexpected error: {err}");

    let missing = tmp.path().join("missing.toml");
    write_file(&missing, "[agents.a]\nextends = \"ghost\"\n");
    let err = AgentCatalog::from_config_path(&missing).unwrap_err();
    assert!(err.contains("ghost") && err.contains("unknown"), "unexpected error: {err}");

    // Depth > 8 rejected deterministically.
    let mut deep_toml = String::from("[agents.n0]\n");
    for i in 1..=10 {
        deep_toml.push_str(&format!("[agents.n{i}]\nextends = \"n{}\"\n", i - 1));
    }
    let deep = tmp.path().join("deep.toml");
    write_file(&deep, &deep_toml);
    let err = AgentCatalog::from_config_path(&deep).unwrap_err();
    assert!(err.contains("depth"), "unexpected error: {err}");

    // Diamond DAG merges cleanly in deterministic bottom-to-top order without false cycle error.
    let dag = tmp.path().join("dag.toml");
    write_file(
        &dag,
        r#"
[agents.base.config]
model = "m-base"
[agents.base.config.plugins.alpha]
enabled = true

[agents.left]
extends = "base"
[agents.left.config]
model = "m-left"
[agents.left.config.plugins.left]
enabled = true

[agents.right]
extends = "base"
[agents.right.config]
model = "m-right"
[agents.right.config.plugins.right]
enabled = true

[agents.leaf]
extends = ["left", "right"]
"#,
    );
    let cat = AgentCatalog::from_config_path(&dag).unwrap();
    let leaf_id = AgentTypeId::parse("leaf").unwrap();
    let order: Vec<String> =
        cat.extends_order(&leaf_id).unwrap().into_iter().map(|i| i.to_string()).collect();
    assert_eq!(order, vec!["base", "left", "right", "leaf"]);
    let resolved = cat.resolve_agent(&leaf_id, &BundleResolveOptions::default()).unwrap();
    assert_eq!(resolved.config["model"], json!("m-right"));
    assert_eq!(resolved.config["plugins"]["alpha"]["enabled"], json!(true));
    assert_eq!(resolved.config["plugins"]["left"]["enabled"], json!(true));
    assert_eq!(resolved.config["plugins"]["right"]["enabled"], json!(true));
}

#[test]
fn resolves_checked_in_cos_agent_md_and_strips_yaml_frontmatter() {
    assert_eq!(
        strip_yaml_frontmatter("---\nname: cos\ntags:\n  - a\n---\n\n# Title\nBody\n").trim(),
        "# Title\nBody"
    );
    assert_eq!(strip_yaml_frontmatter("---\r\nname: cos\r\n---\r\n# Title\r\n").trim(), "# Title");
    assert_eq!(strip_yaml_frontmatter("# No frontmatter\n"), "# No frontmatter\n");

    let cos_dir = repo_cos_bundle_dir();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    write_file(
        &cfg,
        &format!(
            "[agents.cos]\nbundle = \"{}\"\ntrust_domain = \"personal\"\ndescription = \"Standing Chief of Staff\"\n",
            cos_dir.display()
        ),
    );
    let cat = AgentCatalog::from_config_path(&cfg).unwrap();
    let cos_id = AgentTypeId::parse("cos").unwrap();
    let resolved = cat.resolve_agent(&cos_id, &BundleResolveOptions::default()).unwrap();
    let prompt = resolved.system_prompt.expect("cos AGENT.md system prompt");
    assert!(
        prompt.starts_with("# Chief of Staff (`cos`)"),
        "got: {}",
        &prompt[..prompt.len().min(80)]
    );
    assert!(!prompt.contains("name: cos"), "YAML frontmatter leaked into prompt");
    assert!(!prompt.contains("chief-of-staff"), "YAML tags leaked into prompt");
    assert_eq!(resolved.stack_entries.len(), 1);
    assert_eq!(
        resolved.tool_policy, None,
        "minimal cos bundle omits explicit tool_policy so callers fail closed"
    );

    // A deployment override cannot widen a minimal fail-closed custom agent type.
    let widen_dep = tmp.path().join("widen_dep.toml");
    write_file(
        &widen_dep,
        &format!(
            "[agents.cos]\nbundle = \"{}\"\n[deploy.cos]\ntype = \"cos\"\nlifecycle = \"standing\"\n[deploy.cos.config.tool_policy]\nmax_door = \"two_way\"\n",
            cos_dir.display()
        ),
    );
    let wcat = AgentCatalog::from_config_path(&widen_dep).unwrap();
    let err = wcat.resolve_deployment("cos", &BundleResolveOptions::default()).unwrap_err();
    assert!(err.contains("cannot widen") && err.contains("max_door"), "unexpected error: {err}");
}

#[test]
fn flattens_bundle_stack_conventions_overlays_and_preserves_pinned_policies() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    write_file(
        &base_dir.join("plugins/guard/plugin.toml"),
        r#"
name = "guard"
version = "0.1.0"

[[groups]]
name = "safety_gate"
kind = "policy"
default_enabled = true
"#,
    );
    write_file(
        &base_dir.join("config.toml"),
        "[plugins.safety_gate]\nenabled = true\nstrict = true\n",
    );

    let parent_dir = tmp.path().join("agents/parent");
    write_file(
        &parent_dir.join("config.toml"),
        r#"
model = "parent-model"
[tool_policy]
max_door = "two_way"
allow = ["node_*", "store_reply"]
deny = ["run_shell_command"]
require_one_way_confirmation = true
"#,
    );
    write_file(&parent_dir.join("prompt.md"), "Parent prompt.");
    fs::create_dir_all(parent_dir.join("skills")).unwrap();

    let child_dir = tmp.path().join("agents/child");
    write_file(
        &child_dir.join("config.toml"),
        r#"
[tool_policy]
max_door = "read"
allow = ["node_get"]
deny = ["edit_file"]
"#,
    );
    write_file(&child_dir.join("AGENT.md"), "---\nname: child\n---\nChild prompt.");
    fs::create_dir_all(child_dir.join("skills")).unwrap();
    fs::create_dir_all(child_dir.join("ui/panes")).unwrap();
    fs::create_dir_all(child_dir.join("ui/windows")).unwrap();
    fs::create_dir_all(child_dir.join("tools")).unwrap();

    let distro_root = tmp.path().join("distro/agents");
    write_file(&distro_root.join("child/config.toml"), "model = \"distro-model\"\n");

    let op_root = tmp.path().join("op/agents");
    write_file(&op_root.join("child/config.toml"), "model = \"op-model\"\n");
    write_file(&op_root.join("child/prompt.md"), "Operator addendum.");

    let cfg = tmp.path().join("config.toml");
    write_file(
        &cfg,
        r#"
[agents.parent]
bundle = "agents/parent"

[agents.child]
extends = "parent"
bundle = "agents/child"

[agents.bad-door]
extends = "parent"
[agents.bad-door.tool_policy]
max_door = "one_way"

[agents.bad-allow]
extends = "parent"
[agents.bad-allow.tool_policy]
allow = ["edit_file"]

[agents.bad-confirm]
extends = "parent"
[agents.bad-confirm.tool_policy]
require_one_way_confirmation = false

[agents.bad-pinned]
extends = "parent"
[agents.bad-pinned.config.plugins.safety_gate]
enabled = false

[deploy.child-widen]
type = "child"
[deploy.child-widen.config.tool_policy]
max_door = "two_way"
"#,
    );

    let opts = BundleResolveOptions {
        base_stack: vec![StackEntry::on_disk("base", &base_dir)],
        distro_overlay_roots: vec![distro_root],
        operator_overlay_root: Some(op_root),
        ..Default::default()
    };
    let cat = AgentCatalog::from_config_path(&cfg).unwrap();
    let child = cat.resolve_agent(&AgentTypeId::parse("child").unwrap(), &opts).unwrap();
    assert_eq!(child.stack_entries.len(), 5, "base + parent + child + distro + operator");
    assert_eq!(child.config["model"], json!("op-model"));
    assert_eq!(child.system_prompt.as_deref(), Some("Child prompt.\n\nOperator addendum."));
    assert_eq!(child.skill_paths.len(), 2);
    assert_eq!(child.pane_paths, vec![child_dir.join("ui/panes")]);
    assert_eq!(child.window_paths, vec![child_dir.join("ui/windows")]);
    assert_eq!(child.tool_paths, vec![child_dir.join("tools")]);
    let tp = child.tool_policy.expect("narrowed tool_policy");
    assert_eq!(tp["max_door"], json!("read"));
    assert_eq!(tp["allow"], json!(["node_get"]));
    assert_eq!(tp["deny"], json!(["run_shell_command", "edit_file"]));
    assert_eq!(tp["require_one_way_confirmation"], json!(true));

    // Pinned tool_policy ceiling widening & pinned stack policy disable are rejected.
    for (bad, needle) in [
        ("bad-door", "max_door"),
        ("bad-allow", "allow"),
        ("bad-confirm", "require_one_way_confirmation"),
        ("bad-pinned", "pinned policy group"),
    ] {
        let err = cat.resolve_agent(&AgentTypeId::parse(bad).unwrap(), &opts).unwrap_err();
        assert!(err.contains(needle), "{bad}: expected '{needle}' in '{err}'");
    }
    let dep_err = cat.resolve_deployment("child-widen", &opts).unwrap_err();
    assert!(dep_err.contains("cannot widen") && dep_err.contains("max_door"), "{dep_err}");
}

#[test]
fn lexical_nested_subagent_scoping_and_traversal_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(&tmp.path().join("agents/cos/AGENT.md"), "---\nname: cos\n---\nCoS.");
    write_file(
        &tmp.path().join("agents/cos/config.toml"),
        r#"
[tool_policy]
max_door = "read"
deny = ["run_shell_command"]

[agents.shared-helper]
exported = true
[agents.shared-helper.config]
system_prompt = "Exported helper."
"#,
    );
    write_file(
        &tmp.path().join("agents/cos/agents/workflow-auditor/AGENT.md"),
        "---\nname: workflow-auditor\n---\nAudit workflows.",
    );
    write_file(
        &tmp.path().join("agents/cos/agents/escalator/config.toml"),
        "[tool_policy]\nmax_door = \"two_way\"\n",
    );

    let cfg = tmp.path().join("config.toml");
    write_file(
        &cfg,
        r#"
[agents.cos]
bundle = "agents/cos"

[agents.worker]
[agents.worker.config]
system_prompt = "Worker."
"#,
    );
    let cat = AgentCatalog::from_config_path(&cfg).unwrap();
    assert!(cat.agents.contains_key(&AgentTypeId::parse("cos/workflow-auditor").unwrap()));

    // Parent resolves short name and qualified name.
    assert_eq!(
        cat.resolve_id_in_scope(Some("cos"), "workflow-auditor").unwrap().as_str(),
        "cos/workflow-auditor"
    );
    assert_eq!(
        cat.resolve_id_in_scope(Some("cos"), "cos/workflow-auditor").unwrap().as_str(),
        "cos/workflow-auditor"
    );
    // Parent with nested children cannot escape to enclosing scope without `allow_parent_types`.
    assert!(matches!(
        cat.resolve_id_in_scope(Some("cos"), "worker"),
        Err(ScopeResolveError::Forbidden(_))
    ));
    // Sibling and root cannot resolve private nested sub-agent.
    assert!(matches!(
        cat.resolve_id_in_scope(Some("worker"), "cos/workflow-auditor"),
        Err(ScopeResolveError::Forbidden(_))
    ));
    assert!(matches!(
        cat.resolve_id_in_scope(None, "cos/workflow-auditor"),
        Err(ScopeResolveError::Forbidden(_))
    ));
    // Exported nested sub-agent is visible to root and siblings.
    assert_eq!(
        cat.resolve_id_in_scope(Some("worker"), "cos/shared-helper").unwrap().as_str(),
        "cos/shared-helper"
    );
    // Root picker excludes private nested sub-agents and includes exported ones.
    let reg: Vec<String> = collect_registered_agent_types(Some(&cfg), &[])
        .unwrap()
        .into_iter()
        .map(|r| r.id.to_string())
        .collect();
    assert!(reg.iter().any(|r| r == "cos"));
    assert!(reg.iter().any(|r| r == "cos/shared-helper"));
    assert!(!reg.iter().any(|r| r == "cos/workflow-auditor"));

    // Nested sub-agent cannot widen its lexical parent's `tool_policy`.
    let esc_err = cat
        .resolve_agent(
            &AgentTypeId::parse("cos/escalator").unwrap(),
            &BundleResolveOptions::default(),
        )
        .unwrap_err();
    assert!(esc_err.contains("cannot widen"), "unexpected error: {esc_err}");

    // Path traversal / invalid AgentTypeId segments are rejected.
    for bad in ["../worker", "cos/../worker", "cos/BadCase", "cos/a..b", "/cos", "cos/"] {
        assert!(
            matches!(cat.resolve_id_in_scope(Some("cos"), bad), Err(ScopeResolveError::Invalid(_))),
            "expected Invalid for '{bad}'"
        );
    }

    // Invalid nested directory name fails catalog load.
    let bad_dir_tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(bad_dir_tmp.path().join("agents/cos/agents/Bad_Sub")).unwrap();
    let bad_cfg = bad_dir_tmp.path().join("config.toml");
    write_file(&bad_cfg, "[agents.cos]\nbundle = \"agents/cos\"\n");
    assert!(AgentCatalog::from_config_path(&bad_cfg).is_err());

    // Bundle-local `[agents.sub].bundle = "../../outside"` traversal fails catalog load.
    let trav_tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(trav_tmp.path().join("outside")).unwrap();
    write_file(
        &trav_tmp.path().join("agents/cos/config.toml"),
        "[agents.sub]\nbundle = \"../../outside\"\n",
    );
    let trav_cfg = trav_tmp.path().join("config.toml");
    write_file(&trav_cfg, "[agents.cos]\nbundle = \"agents/cos\"\n");
    let trav_err = AgentCatalog::from_config_path(&trav_cfg).unwrap_err();
    assert!(trav_err.contains("escapes") || trav_err.contains(".."), "{trav_err}");

    // Symlink escaping nested `agents/` fails catalog load.
    #[cfg(unix)]
    {
        let sym_tmp = tempfile::tempdir().unwrap();
        let outside = sym_tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let nested = sym_tmp.path().join("agents/cos/agents");
        fs::create_dir_all(&nested).unwrap();
        std::os::unix::fs::symlink(&outside, nested.join("escape")).unwrap();
        let sym_cfg = sym_tmp.path().join("config.toml");
        write_file(&sym_cfg, "[agents.cos]\nbundle = \"agents/cos\"\n");
        assert!(AgentCatalog::from_config_path(&sym_cfg).is_err());
    }
}

#[test]
fn legacy_roles_and_pools_shim_parity_warnings_and_conflict_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy = tmp.path().join("legacy.toml");
    write_file(
        &legacy,
        r#"
[roles.Worker]
model = "role-worker-m"
system_prompt = "Legacy worker"
skills = ["skills/verify"]

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 12
workspace_mode = "isolated"

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 4
"#,
    );
    let cat = AgentCatalog::from_config_path(&legacy).unwrap();
    assert_eq!(cat.warnings.len(), 2, "expected deprecation warnings for roles & swarm.pools");
    assert!(cat.warnings.iter().any(|w| w.contains("[roles.*]")));
    assert!(cat.warnings.iter().any(|w| w.contains("[swarm.pools.*]")));
    assert_eq!(
        cat.agents[&AgentTypeId::parse("worker").unwrap()].origin,
        AgentEntryOrigin::LegacyRole
    );
    assert_eq!(
        cat.agents[&AgentTypeId::parse("lead").unwrap()].origin,
        AgentEntryOrigin::LegacyPool
    );

    let root = load_config_json(&legacy).unwrap();
    let pools = parse_role_pools_from_root(&root, &legacy).unwrap();
    assert_eq!(pools["worker"].max_concurrent, Some(12));
    assert_eq!(pools["worker"].role_model.as_deref(), Some("role-worker-m"));
    assert_eq!(pools["worker"].role_skills, vec!["skills/verify"]);
    assert_eq!(pools["lead"].lifecycle, RoleLifecycle::Standing);
    assert_eq!(pools["lead"].max_forks, 4);

    // Duplicate same-ID `[roles.foo]` + `[agents.foo]` is rejected deterministically.
    let dup_role = tmp.path().join("dup_role.toml");
    write_file(&dup_role, "[roles.Foo]\nmodel = \"a\"\n[agents.foo.config]\nmodel = \"b\"\n");
    let err = AgentCatalog::from_config_path(&dup_role).unwrap_err();
    assert!(err.contains("conflicting") && err.contains("foo"), "{err}");

    // Duplicate same-ID `[swarm.pools.foo]` + `[deploy.foo]` is rejected deterministically.
    let dup_pool = tmp.path().join("dup_pool.toml");
    write_file(
        &dup_pool,
        "[agents.foo]\n[deploy.foo]\ntype = \"foo\"\n[swarm.pools.Foo]\nlifecycle = \"scoped\"\n",
    );
    let err = AgentCatalog::from_config_path(&dup_pool).unwrap_err();
    assert!(err.contains("conflicting") && err.contains("foo"), "{err}");
}

#[test]
fn economy_topology_effort_token_job_and_allowed_peers_clamping() {
    use impromptu_swarm::resolve_role_spawn_bounds;
    use impromptu_core::agent::{ReasoningEffort, TokenJob};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("economy.toml");
    write_file(
        &cfg,
        r#"
[agents.parent]
effort = "medium"
token_job = "coding"
allowed_peers = ["lead", "reviewer"]

[agents.narrow]
extends = "parent"
effort = "low"
allowed_peers = ["lead", "extra_ignored"]

[agents.attempt-widen]
extends = "parent"
effort = "high"
token_job = "review"
allowed_peers = ["extra_only"]

[agents.deny-all-peers]
extends = "parent"
allowed_peers = []

[deploy.narrow-deploy]
type = "narrow"
lifecycle = "scoped"
"#,
    );

    let cat = AgentCatalog::from_config_path(&cfg).unwrap();
    let opts = BundleResolveOptions::default();

    let parent = cat.resolve_agent(&AgentTypeId::parse("parent").unwrap(), &opts).unwrap();
    assert_eq!(parent.effort, Some(ReasoningEffort::Medium));
    assert_eq!(parent.token_job, Some(TokenJob::Coding));
    assert_eq!(parent.allowed_peers, Some(vec!["lead".into(), "reviewer".into()]));

    let narrow = cat.resolve_agent(&AgentTypeId::parse("narrow").unwrap(), &opts).unwrap();
    assert_eq!(narrow.effort, Some(ReasoningEffort::Low));
    assert_eq!(narrow.token_job, Some(TokenJob::Coding));
    assert_eq!(narrow.allowed_peers, Some(vec!["lead".into()]));

    // Child trying to widen `effort` from `medium` -> `high` clamps back to `medium`, and
    // disjoint `allowed_peers` intersects to empty (deny all peers, fail-closed).
    let widen = cat.resolve_agent(&AgentTypeId::parse("attempt-widen").unwrap(), &opts).unwrap();
    assert_eq!(widen.effort, Some(ReasoningEffort::Medium));
    assert_eq!(widen.token_job, Some(TokenJob::Review));
    assert_eq!(widen.allowed_peers, Some(Vec::new()));

    let deny = cat.resolve_agent(&AgentTypeId::parse("deny-all-peers").unwrap(), &opts).unwrap();
    assert_eq!(deny.allowed_peers, Some(Vec::new()));

    let root = load_config_json(&cfg).unwrap();
    let bounds = resolve_role_spawn_bounds(&root, &cfg, Some("narrow-deploy")).unwrap();
    assert_eq!(bounds.effort, Some(ReasoningEffort::Low));
    assert_eq!(bounds.token_job, Some(TokenJob::Coding));
    assert_eq!(bounds.allowed_peers, Some(vec!["lead".into()]));
}

#[test]
fn catalog_skips_peer_runtime_agent_profiles_and_keeps_native_validation_strict() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[agents.worker]
description = "native imp worker"

[agents.agy]
runtime = "acp"
display_name = "AGY Builder"
mcp_capabilities = ["store", "swarm"]

[agents.agy.runtime_config]
preset = "agy"

[agents.claude]
runtime = "claude"
display_name = "Claude Reviewer"
model = "sonnet"
"#,
    )
    .unwrap();
    let root = load_config_json(&cfg).unwrap();
    let cat = AgentCatalog::from_config_root(&root, &cfg).expect("mixed native + peer config");
    assert!(cat.agents.contains_key(&AgentTypeId::parse("worker").unwrap()));
    assert!(!cat.agents.contains_key(&AgentTypeId::parse("agy").unwrap()));
    assert!(!cat.agents.contains_key(&AgentTypeId::parse("claude").unwrap()));

    for bad in [
        "[agents.bad]\nruntime = \"\"\n",
        "[agents.bad]\nruntime = \"   \"\n",
        "[agents.bad]\nruntime = \" imp \"\n",
        "[agents.bad]\nruntime = \" exec \"\n",
        "[agents.bad]\nruntime = 42\n",
        "[agents.bad]\nruntime = \"imp\"\ndisplay_name = \"nope\"\n",
        "[agents.bad]\ndisplay_name = \"nope\"\n",
    ] {
        std::fs::write(&cfg, bad).unwrap();
        let bad_root = load_config_json(&cfg).unwrap();
        assert!(
            AgentCatalog::from_config_root(&bad_root, &cfg).is_err(),
            "must fail closed on: {bad}"
        );
    }
}

#[test]
fn standing_peer_runtime_deploy_validates_and_skips_native_role_pools() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(
        &cfg,
        format!(
            r##"
[agents.worker]
description = "native imp worker"

[agents.peer-lead]
runtime = "acp"
display_name = "Peer Lead"
mcp_capabilities = ["store", "swarm", "tasks"]

[deploy.worker]
type = "worker"
lifecycle = "scoped"
scope = "task"
binding = "task_claim"

[deploy.peer-side]
type = "peer-lead"
principal = "peer-side"
handles = ["type:peer-lead", "role:lead"]
leads = ["imp::sandbox", "#lab"]
cwd = "{}"
lifecycle = "standing"
max_concurrent = 1
restart = {{ policy = "on_failure", min_backoff_ms = 500, max_backoff_ms = 30000 }}

[deploy.lead]
type = "peer-lead"
principal = "agent:lead"
handles = ["type:lead", "role:lead"]
workspace = {{ source_cwd = "{}" }}
lifecycle = "standing"
target = "proc://"
"##,
            ws.display(),
            ws.display()
        ),
    )
    .unwrap();
    let root = load_config_json(&cfg).unwrap();
    let cat = AgentCatalog::from_config_root(&root, &cfg).expect("valid standing peer deploys");
    assert!(!cat.agents.contains_key(&AgentTypeId::parse("peer-lead").unwrap()));
    assert!(cat.deployments.contains_key("peer-side"));
    assert!(cat.deployments.contains_key("lead"));
    let pools = impromptu_swarm::role_pool::parse_role_pools_from_root(&root, &cfg)
        .expect("parse role pools skipping peer deployments");
    assert!(pools.contains_key("worker"));
    assert!(!pools.contains_key("peer-side"));
    assert!(!pools.contains_key("lead"));
    assert!(
        cat.resolve_deployment("peer-side", &BundleResolveOptions::default())
            .is_err(),
        "native resolve_deployment must reject peer-managed deployment"
    );

    let invalid_cases = [
        (
            "omitted lifecycle defaults to scoped",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\n",
        ),
        (
            "oneshot lifecycle",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"oneshot\"\n",
        ),
        (
            "inproc target",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\ntarget = \"inproc://\"\n",
        ),
        (
            "task_claim binding",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"scoped\"\nscope = \"task\"\nbinding = \"task_claim\"\n",
        ),
        (
            "task_review binding",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nscope = \"task\"\nbinding = \"task_review\"\n",
        ),
        (
            "max_forks > 0",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nmax_forks = 1\n",
        ),
        (
            "max_concurrent > 1",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nmax_concurrent = 2\n",
        ),
        (
            "reserved principal agents",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nprincipal = \"agents\"\n",
        ),
        (
            "human principal",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nprincipal = \"human:alice\"\n",
        ),
        (
            "ephemeral handle",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nhandles = [\"ephemeral\"]\n",
        ),
        (
            "privileged role handle",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nhandles = [\"role:admin\"]\n",
        ),
        (
            "mismatched agent handle",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nhandles = [\"agent:other\"]\n",
        ),
        (
            "invalid leads channel",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nleads = [\"bad channel!\"]\n",
        ),
        (
            "isolated workspace",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\nworkspace = \"isolated\"\n",
        ),
        (
            "inline imp config",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.pl]\ntype = \"pl\"\nlifecycle = \"standing\"\n[deploy.pl.config]\nmodel = \"x\"\n",
        ),
        (
            "duplicate principal",
            "[agents.pl]\nruntime = \"acp\"\n[deploy.a]\ntype = \"pl\"\nlifecycle = \"standing\"\nprincipal = \"same\"\n[deploy.b]\ntype = \"pl\"\nlifecycle = \"standing\"\nprincipal = \"agent:same\"\n",
        ),
        (
            "builtin-named peer profile still enforces standing",
            "[agents.lead]\nruntime = \"acp\"\n[deploy.lead]\ntype = \"lead\"\nlifecycle = \"scoped\"\n",
        ),
        (
            "unknown agent type still rejected",
            "[deploy.ghost]\ntype = \"does-not-exist\"\nlifecycle = \"standing\"\n",
        ),
    ];
    for (label, body) in invalid_cases {
        std::fs::write(&cfg, body).unwrap();
        let bad_root = load_config_json(&cfg).unwrap();
        assert!(
            AgentCatalog::from_config_root(&bad_root, &cfg).is_err(),
            "must reject {label}: {body}"
        );
    }
}

#[test]
fn deploy_store_binding_mode_and_mirror_children_default_fail_closed() {
    use impromptu_swarm::{DeployStoreBinding, StoreAccessMode};

    assert_eq!(StoreAccessMode::default(), StoreAccessMode::Rw);
    assert_eq!(StoreAccessMode::Rw.as_str(), "rw");
    assert_eq!(StoreAccessMode::Ro.as_str(), "ro");
    assert!(!StoreAccessMode::Rw.is_read_only());
    assert!(StoreAccessMode::Ro.is_read_only());

    let default_binding = DeployStoreBinding::default();
    assert!(!default_binding.is_read_only());
    assert_eq!(default_binding.effective_mode(StoreAccessMode::Rw), StoreAccessMode::Rw);
    assert_eq!(default_binding.effective_mode(StoreAccessMode::Ro), StoreAccessMode::Ro);
    assert!(!default_binding.mirrors_children());
    assert!(!default_binding.mirrors_children_with_mode(StoreAccessMode::Rw));
    assert!(!default_binding.mirrors_children_with_mode(StoreAccessMode::Ro));

    let explicit_false = DeployStoreBinding {
        path: Some(PathBuf::from("/tmp/team-a.db")),
        mode: StoreAccessMode::Rw,
        mirror_children: Some(false),
        ..Default::default()
    };
    assert!(!explicit_false.mirrors_children());

    let opt_in_rw = DeployStoreBinding {
        path: Some(PathBuf::from("/tmp/team-a.db")),
        mode: StoreAccessMode::Rw,
        mirror_children: Some(true),
        ..Default::default()
    };
    assert!(opt_in_rw.mirrors_children());
    assert!(opt_in_rw.mirrors_children_with_mode(StoreAccessMode::Rw));
    assert!(
        !opt_in_rw.mirrors_children_with_mode(StoreAccessMode::Ro),
        "base mode=ro must monotonically veto mirror_children=true"
    );

    let opt_in_ro = DeployStoreBinding {
        path: Some(PathBuf::from("/tmp/team-b.db")),
        mode: StoreAccessMode::Ro,
        mirror_children: Some(true),
        ..Default::default()
    };
    assert!(opt_in_ro.is_read_only());
    assert_eq!(opt_in_ro.effective_mode(StoreAccessMode::Rw), StoreAccessMode::Ro);
    assert_eq!(opt_in_ro.effective_mode(StoreAccessMode::Ro), StoreAccessMode::Ro);
    assert!(!opt_in_ro.mirrors_children());
    assert!(!opt_in_ro.mirrors_children_with_mode(StoreAccessMode::Rw));

    let primary_default = DeployStoreBinding {
        path: Some(PathBuf::from("/tmp/personal.db")),
        primary: true,
        ..Default::default()
    };
    assert!(!primary_default.mirrors_children());

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("imp.toml");
    write_file(
        &cfg,
        r#"
[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.lead.stores.personal]
path = "personal.db"
primary = true

[deploy.lead.stores.team-a]
path = "team-a.db"

[deploy.lead.stores.team-mirror]
path = "team-mirror.db"
mode = "rw"
mirror_children = true

[deploy.lead.stores.team-ro]
path = "team-ro.db"
mode = "ro"
mirror_children = true
"#,
    );
    let catalog = AgentCatalog::from_config_path(&cfg).unwrap();
    let stores = &catalog.deployments.get("lead").unwrap().stores;
    assert!(!stores["personal"].mirrors_children());
    assert!(!stores["team-a"].is_read_only());
    assert!(!stores["team-a"].mirrors_children());
    assert!(stores["team-mirror"].mirrors_children());
    assert!(!stores["team-mirror"].mirrors_children_with_mode(StoreAccessMode::Ro));
    assert!(stores["team-ro"].is_read_only());
    assert!(!stores["team-ro"].mirrors_children());

    write_file(
        &cfg,
        r#"
[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.lead.stores.bad]
path = "bad.db"
mode = "admin"
"#,
    );
    assert!(AgentCatalog::from_config_path(&cfg).is_err(), "invalid mode must fail closed");
}

#[test]
fn m4_3e_deploy_store_binding_quota_attribution_and_client_only_validation() {
    use impromptu_core::agent::models_wire::QuotaScope;
    use impromptu_swarm::{DeployConfig, DeployStoreBinding, StoreAccessMode};
    use std::collections::BTreeMap;

    // Default omits all four optional fields when serialized.
    let default_binding = DeployStoreBinding::default();
    assert_eq!(default_binding.client_only, None);
    assert_eq!(default_binding.quota_scope, None);
    assert_eq!(default_binding.has_team_key, None);
    assert_eq!(default_binding.controller_principal, None);
    let default_json = serde_json::to_value(&default_binding).unwrap();
    let default_obj = default_json.as_object().unwrap();
    for key in ["client_only", "quota_scope", "has_team_key", "controller_principal"] {
        assert!(!default_obj.contains_key(key), "default binding must omit {key}: {default_json}");
    }

    // All accepted quota_scope spellings parse cleanly, including the "personal" alias.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("imp.toml");
    write_file(
        &cfg,
        r#"
[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.lead.stores.s-deny]
path = "deny.db"
mode = "rw"
client_only = false
quota_scope = "team_or_deny"
has_team_key = true
controller_principal = "human:alice"

[deploy.lead.stores.s-capped]
path = "capped.db"
mode = "ro"
client_only = true
quota_scope = "personal_capped"
has_team_key = false
controller_principal = " human:bob "

[deploy.lead.stores.s-unlimited]
path = "unlimited.db"
quota_scope = "personal_unlimited"

[deploy.lead.stores.s-personal-alias]
path = "alias.db"
quota_scope = "personal"
"#,
    );
    let catalog = AgentCatalog::from_config_path(&cfg).unwrap();
    let stores = &catalog.deployments["lead"].stores;
    assert_eq!(stores["s-deny"].client_only, Some(false));
    assert_eq!(stores["s-deny"].quota_scope, Some(QuotaScope::TeamOrDeny));
    assert_eq!(stores["s-deny"].has_team_key, Some(true));
    assert_eq!(stores["s-deny"].controller_principal.as_deref(), Some("human:alice"));
    assert_eq!(stores["s-capped"].client_only, Some(true));
    assert_eq!(stores["s-capped"].quota_scope, Some(QuotaScope::PersonalCapped));
    assert_eq!(stores["s-capped"].has_team_key, Some(false));
    assert_eq!(stores["s-capped"].controller_principal.as_deref(), Some(" human:bob "));
    assert_eq!(stores["s-unlimited"].quota_scope, Some(QuotaScope::PersonalUnlimited));
    assert_eq!(stores["s-personal-alias"].quota_scope, Some(QuotaScope::PersonalUnlimited));

    let deny_json = serde_json::to_value(&stores["s-deny"]).unwrap();
    assert_eq!(deny_json["client_only"], json!(false));
    assert_eq!(deny_json["quota_scope"], json!("team_or_deny"));
    assert_eq!(deny_json["has_team_key"], json!(true));
    assert_eq!(deny_json["controller_principal"], json!("human:alice"));

    // Unknown quota_scope variants and unknown fields (including non-goal keys) fail closed.
    for extra in [
        "quota_scope = \"enterprise\"",
        "quota_scope = \"\"",
        "quota_scope = \"TEAM_OR_DENY\"",
        "is_team_runner = true",
        "personal_cap_tokens = 1000",
        "personal_cap_requests = 10",
        "billing_scope = \"team\"",
        "unexpected_flag = true",
    ] {
        write_file(
            &cfg,
            &format!(
                "[deploy.lead]\ntype = \"lead\"\n\n[deploy.lead.stores.bad]\npath = \"bad.db\"\n{extra}\n"
            ),
        );
        assert!(
            AgentCatalog::from_config_path(&cfg).is_err(),
            "expected failure for {extra}"
        );
    }

    // mode = "ro" + client_only = false fails in DeployConfig::validate (and TOML load).
    write_file(
        &cfg,
        "[deploy.lead]\ntype = \"lead\"\n\n[deploy.lead.stores.ro-bad]\npath = \"ro.db\"\nmode = \"ro\"\nclient_only = false\n",
    );
    let ro_err = AgentCatalog::from_config_path(&cfg).expect_err("ro + client_only=false must fail");
    assert!(ro_err.contains("client_only"), "unexpected error: {ro_err}");

    let make_deploy = |binding: DeployStoreBinding| {
        let mut dep: DeployConfig = serde_json::from_value(json!({"type": "lead"})).unwrap();
        dep.stores = BTreeMap::from([("team-a".to_string(), binding)]);
        dep
    };
    let direct_ro_err = make_deploy(DeployStoreBinding {
        path: Some(PathBuf::from("team-a.db")),
        mode: StoreAccessMode::Ro,
        client_only: Some(false),
        ..Default::default()
    })
    .validate("lead")
    .expect_err("direct validate must reject ro + client_only=false");
    assert!(direct_ro_err.contains("client_only"), "unexpected error: {direct_ro_err}");

    // Invalid controller_principal values fail closed.
    let too_long = format!("human:{}", "a".repeat(257));
    for bad in [
        "",
        "   ",
        "alice",
        "agent:alice",
        "store",
        "human",
        "human:",
        "human:   ",
        "human:a:b",
        "human: alice",
        "human:a b",
        "human:a\tb",
        "human:a\0b",
        "human:https://example.com",
        too_long.as_str(),
    ] {
        let err = make_deploy(DeployStoreBinding {
            path: Some(PathBuf::from("team-a.db")),
            controller_principal: Some(bad.to_string()),
            ..Default::default()
        })
        .validate("lead")
        .err()
        .unwrap_or_else(|| panic!("controller_principal {bad:?} must fail"));
        assert!(err.contains("controller_principal"), "unexpected error for {bad:?}: {err}");
    }
}
