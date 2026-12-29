//! S2.2 behavioral tests: narrow-role catalog isolation, fence-safe `AGENTS.md` slicing,
//! bounded `pinned_skills` + `compaction.done` refresh, channel `prompt_files` canonical dedup,
//! and OSS `.config/swarm/agents.md` fallback removal.

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    ConfigReloadParams,
    ConfigReloadResult,
    EventHandleResult,
    EventParams,
    GroupConfigEntry,
    HelloParams,
    HelloReply,
    HostContext,
    PluginPolicyConfig,
    ShutdownParams,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_skills::{SkillsStatePatch, SkillsTurnState as State};

fn decode_patch(res: EventHandleResult) -> SkillsStatePatch {
    res.patch
        .map(|v| serde_json::from_value(v).unwrap())
        .unwrap_or_default()
}
use impromptu_skills::{
    discover_agents_md_sections_from, find_skills_bin, handle_app_start, handle_compaction_done,
    handle_turn_start, render_pinned_skills_block, resolve_confined_relative_file,
    resolve_pinned_skill_path, scope_agents_md_to_role, validate_channel_prompt_files,
    validate_pinned_skills, BundledSkills, ChannelPromptFiles, DynamicSkillPaths,
    PinnedSkillConfig, RoleSkillBindings, Skill, SkillSelection, SkillsConfigState,
    SkillsPluginConfig, SkillsState, SkillsSyncState, EVENT_APP_START, EVENT_COMPACTION_DONE,
    EVENT_TURN_START,
    MAX_CHANNEL_PROMPT_FILES, MAX_PINNED_SKILLS, MAX_PINNED_SKILLS_TOTAL_BYTES,
    MAX_PINNED_SKILL_BYTES, PINNED_SKILLS_TOTAL_TRUNCATED_MARKER, PINNED_SKILL_TRUNCATED_MARKER,
    PLUGIN_NAME, RPC_VERSION, SKILLS_PLUGIN_TOML,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;

fn write_file(path: &Path, body: &str) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
    path.to_path_buf()
}

fn write_skill(root: &Path, name: &str, desc: &str, body: &str) -> PathBuf {
    write_file(
        &root.join(name).join("SKILL.md"),
        &format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n"),
    )
}

fn state_with_cfg(cfg: SkillsConfigState) -> State {
    let mut s = State::default();
    s.plugin_state
        .insert(SkillsConfigState::KEY.into(), serde_json::to_value(cfg).unwrap());
    s
}

fn read_skills_state(s: &State) -> SkillsState {
    s.plugin_state
        .get(SkillsState::KEY)
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .unwrap_or_default()
}

fn read_sync_state(s: &State) -> Option<SkillsSyncState> {
    s.plugin_state
        .get(SkillsSyncState::KEY)
        .map(|v| serde_json::from_value(v.clone()).unwrap())
}

fn available_names(st: &SkillsState) -> Vec<String> {
    st.available.iter().map(|e| e.name.clone()).collect()
}

fn enabled_names(st: &SkillsState) -> Vec<String> {
    st.available
        .iter()
        .filter(|e| e.enabled)
        .map(|e| e.name.clone())
        .collect()
}

#[test]
fn narrow_role_drops_shared_catalog_and_blocks_agent_override_widening() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let global_dir = tmp.path().join("global_skills");
    let fallback_dir = tmp.path().join("fallback_skills");
    let dyn_dir = tmp.path().join("dyn_skills");
    let bundled_dir = tmp.path().join("bundled_skills");
    let doc_dir = tmp.path().join("doc_skills");
    let pm_dir = tmp.path().join("pm_skills");

    write_skill(&global_dir, "global-bash", "Global shell tool", "run bash");
    write_skill(&global_dir, "shared-bound", "Bound via role_skills", "bound body");
    // Unrelated malformed skill in shared dir must not break a narrow role resolving `shared-bound`.
    write_file(&global_dir.join("broken-unbound/SKILL.md"), "not frontmatter");
    write_skill(&fallback_dir, "fallback-sk", "Fallback skill", "fb");
    write_skill(&dyn_dir, "dyn-sk", "Dynamic store skill", "dyn");
    write_skill(&bundled_dir, "bundled-dir-sk", "Bundled dir skill", "bd");
    write_skill(&ws.join("skills"), "ws-sk", "Workspace skill", "ws");
    write_skill(&doc_dir, "doc-write", "Write docs", "docs");
    write_skill(&doc_dir, "doc-disabled", "Disabled by role_skills", "no");
    write_skill(&pm_dir, "pm-triage", "Triage board", "triage");

    let cfg_path = tmp.path().join("config.toml");
    write_file(
        &cfg_path,
        &format!(
            r#"
[skills]
paths = [{global:?}]
workspace = {ws:?}
no_global_skills = true

[roles.chat]
shell_access = false

[roles.documentarian]
shell_access = false
[roles.documentarian.skills]
paths = [{doc:?}]

[roles.program_manager]
shell_access = false
skills = [{pm:?}]

[roles.worker]
shell_access = true
"#,
            global = global_dir.to_string_lossy(),
            ws = ws.to_string_lossy(),
            doc = doc_dir.to_string_lossy(),
            pm = pm_dir.to_string_lossy(),
        ),
    );

    let seed_shared = |s: &mut State| {
        s.plugin_state.insert(
            DynamicSkillPaths::KEY.into(),
            serde_json::to_value(DynamicSkillPaths {
                paths: vec![dyn_dir.to_string_lossy().into()],
                ..Default::default()
            })
            .unwrap(),
        );
        s.plugin_state.insert(
            BundledSkills::KEY.into(),
            serde_json::to_value(BundledSkills {
                paths: vec![bundled_dir.clone()],
                skills: vec![Skill {
                    name: "bundled-inline".into(),
                    description: "inline".into(),
                    ..Default::default()
                }],
            })
            .unwrap(),
        );
    };

    // 1. `chat` (shell_access = false, no role skills, no role_skills bindings): empty catalog even
    //    when agent selection tries to explicitly enable `global-bash`.
    let mut chat = state_with_cfg(SkillsConfigState {
        fallback_paths: vec![fallback_dir.clone()],
        config_path: Some(cfg_path.clone()),
        role: Some("chat".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    seed_shared(&mut chat);
    chat.plugin_state.insert(
        SkillSelection::KEY.into(),
        serde_json::to_value(SkillSelection {
            enabled: Some(vec!["global-bash".into(), "ws-sk".into()]),
            disabled: vec![],
        })
        .unwrap(),
    );
    let patch = handle_turn_start(&chat, &json!({"user_input": "hello"})).unwrap();
    assert!(patch.append_system.is_none(), "chat must get zero skills index");
    chat.apply_patch(patch);
    assert!(read_skills_state(&chat).available.is_empty());

    // 2. `documentarian` loads `[roles.documentarian.skills]` + `role_skills` enabled binding,
    //    drops global/dyn/bundled/workspace, and blocks agent override from re-enabling
    //    `role_skills`-disabled `doc-disabled`.
    let mut doc = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path.clone()),
        role: Some("documentarian".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    seed_shared(&mut doc);
    doc.plugin_state.insert(
        RoleSkillBindings::KEY.into(),
        serde_json::to_value(RoleSkillBindings {
            enabled_skills: vec!["shared-bound".into()],
            disabled_skills: vec!["doc-disabled".into()],
            store_skills: vec![],
        })
        .unwrap(),
    );
    doc.plugin_state.insert(
        SkillSelection::KEY.into(),
        serde_json::to_value(SkillSelection {
            enabled: Some(vec![
                "doc-write".into(),
                "doc-disabled".into(),
                "shared-bound".into(),
                "global-bash".into(),
            ]),
            disabled: vec![],
        })
        .unwrap(),
    );
    let patch = handle_turn_start(&doc, &json!({"user_input": "write docs"})).unwrap();
    let sys = patch.append_system.clone().unwrap_or_default();
    assert!(sys.contains("doc-write") && sys.contains("shared-bound"), "sys={sys}");
    assert!(!sys.contains("doc-disabled") && !sys.contains("global-bash"), "sys={sys}");
    doc.apply_patch(patch);
    let doc_st = read_skills_state(&doc);
    assert_eq!(
        available_names(&doc_st),
        vec!["doc-disabled", "doc-write", "shared-bound"]
    );
    assert_eq!(enabled_names(&doc_st), vec!["doc-write", "shared-bound"]);

    // 3. Rollback on Turn 2 for a narrow role still honors `role_skills` disabled bindings.
    write_file(&doc_dir.join("doc-write/SKILL.md"), "---\n: [broken\n---\n");
    let rb_patch = handle_turn_start(&doc, &json!({"user_input": "turn 2"})).unwrap();
    doc.apply_patch(rb_patch);
    let rb_st = read_skills_state(&doc);
    assert!(rb_st.rolled_back);
    assert_eq!(enabled_names(&rb_st), vec!["doc-write", "shared-bound"]);

    // 4. `program-manager` (hyphenated) matches `[roles.program_manager]`.
    let mut pm = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path.clone()),
        role: Some("program-manager".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    seed_shared(&mut pm);
    let pm_patch = handle_turn_start(&pm, &json!({"user_input": "triage"})).unwrap();
    pm.apply_patch(pm_patch);
    assert_eq!(available_names(&read_skills_state(&pm)), vec!["pm-triage"]);

    // 5. `worker` (shell_access = true) retains the full shared catalog (once broken file removed).
    std::fs::remove_dir_all(global_dir.join("broken-unbound")).unwrap();
    let mut worker = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path),
        role: Some("worker".into()),
        cwd: Some(ws),
        no_global_skills: true,
        ..Default::default()
    });
    seed_shared(&mut worker);
    let w_patch = handle_turn_start(&worker, &json!({"user_input": "build"})).unwrap();
    worker.apply_patch(w_patch);
    let w_names = available_names(&read_skills_state(&worker));
    for expected in [
        "bundled-dir-sk",
        "bundled-inline",
        "dyn-sk",
        "global-bash",
        "shared-bound",
        "ws-sk",
    ] {
        assert!(w_names.iter().any(|n| n == expected), "missing {expected} in {w_names:?}");
    }

    // 6. Non-boolean `shell_access` fails loudly instead of silently defaulting to `true`.
    let bad_cfg = write_file(
        &tmp.path().join("bad_role.toml"),
        "[roles.chat]\nshell_access = \"false\"\n",
    );
    let bad_state = state_with_cfg(SkillsConfigState {
        config_path: Some(bad_cfg),
        role: Some("chat".into()),
        cwd: Some(tmp.path().to_path_buf()),
        no_global_skills: true,
        ..Default::default()
    });
    let err = handle_turn_start(&bad_state, &json!({"user_input": "hi"})).unwrap_err();
    assert!(err.contains("shell_access") && err.contains("boolean"), "err={err}");
}

#[test]
fn canonical_agents_config_resolves_cos_nested_extends_and_legacy_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let global_dir = tmp.path().join("global");
    let inline_dir = tmp.path().join("inline_sk");
    let legacy_dir = tmp.path().join("legacy_sk");
    let cos_bundle = tmp.path().join("bundles/cos");
    let nested_bundle = cos_bundle.join("agents/workflow-auditor");
    std::fs::create_dir_all(&ws).unwrap();
    write_file(&ws.join("prompts/ops.md"), "OPS_CHANNEL_PROMPT_MARKER\n");

    let write_sk = |dir: &Path, name: &str| {
        write_file(
            &dir.join(name).join("SKILL.md"),
            &format!("---\nname: {name}\ndescription: {name} skill\n---\nbody\n"),
        );
    };
    write_sk(&global_dir, "global-only");
    write_sk(&cos_bundle.join("skills"), "cos-pulse");
    write_sk(&nested_bundle.join("skills"), "audit-cycle");
    write_sk(&inline_dir, "inline-sub-sk");
    write_sk(&legacy_dir, "legacy-rev-sk");

    write_file(
        &cos_bundle.join("config.toml"),
        "shell_access = false\nchannel = \"ops\"\n",
    );
    write_file(
        &nested_bundle.join("config.toml"),
        "shell_access = false\n",
    );

    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r#"
[skills]
paths = [{global:?}]
workspace = {ws:?}
no_global_skills = true

[channels.ops]
prompt_files = ["prompts/ops.md"]

[agents.cos]
bundle = "bundles/cos"

[agents."cos/inline-sub"]
extends = "cos"
[agents."cos/inline-sub".config.skills]
paths = [{inline:?}]
enforce_allowed_tools = true

[agents.program_manager.config]
shell_access = false
skills = [{inline:?}]

[roles.reviewer]
shell_access = false
skills = [{legacy:?}]
"#,
            global = global_dir.to_string_lossy(),
            ws = ws.to_string_lossy(),
            inline = inline_dir.to_string_lossy(),
            legacy = legacy_dir.to_string_lossy(),
        ),
    );

    let run_role = |role: &str| -> Vec<String> {
        let mut st = state_with_cfg(SkillsConfigState {
            config_path: Some(cfg_path.clone()),
            role: Some(role.into()),
            cwd: Some(ws.clone()),
            no_global_skills: true,
            ..Default::default()
        });
        let patch = handle_turn_start(&st, &json!({"user_input": "go"})).unwrap();
        st.apply_patch(patch);
        available_names(&read_skills_state(&st))
    };

    // Custom `cos` bundle loads `shell_access = false`, sibling `skills/`, and `channel = "ops"`.
    assert_eq!(run_role("cos"), vec!["cos-pulse"]);
    let cos_app = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path.clone()),
        role: Some("cos".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    let app_patch = handle_app_start(&cos_app, &json!({"cwd": ws.to_string_lossy()})).unwrap();
    assert!(
        app_patch
            .append_system
            .as_deref()
            .is_some_and(|s| s.contains("OPS_CHANNEL_PROMPT_MARKER")),
        "expected cos channel prompt file in {:?}",
        app_patch.append_system
    );

    // Discovered `/`-nested bundle, inline `/`-nested `extends`, hyphenated lookup, and legacy fallback.
    assert_eq!(run_role("cos/workflow-auditor"), vec!["audit-cycle"]);
    assert_eq!(run_role("cos/inline-sub"), vec!["cos-pulse", "inline-sub-sk"]);
    assert_eq!(run_role("program-manager"), vec!["inline-sub-sk"]);
    assert_eq!(run_role("reviewer"), vec!["legacy-rev-sk"]);

    // Duplicate `[roles.<id>]` + `[agents.<id>]` and malformed `shell_access` fail loudly.
    let dup_cfg = write_file(&tmp.path().join("dup.toml"), "[roles.Cos]\n[agents.cos]\n");
    let dup_state = state_with_cfg(SkillsConfigState {
        config_path: Some(dup_cfg),
        role: Some("cos".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    let dup_err = handle_turn_start(&dup_state, &json!({"user_input": "hi"})).unwrap_err();
    assert!(dup_err.contains("conflicting agent definition"), "err={dup_err}");

    let bad_cfg = write_file(
        &tmp.path().join("bad_agent.toml"),
        "[agents.cos.config]\nshell_access = \"no\"\n",
    );
    let bad_state = state_with_cfg(SkillsConfigState {
        config_path: Some(bad_cfg),
        role: Some("cos".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    let bad_err = handle_turn_start(&bad_state, &json!({"user_input": "hi"})).unwrap_err();
    assert!(
        bad_err.contains("[agents.cos.config].shell_access") && bad_err.contains("boolean"),
        "err={bad_err}"
    );

    // Nested bundle traversal outside parent bundle root is rejected.
    write_file(
        &nested_bundle.join("config.toml"),
        "shell_access = false\nskills = [\"../../../global\"]\n",
    );
    let esc_state = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path),
        role: Some("cos/workflow-auditor".into()),
        cwd: Some(ws),
        no_global_skills: true,
        ..Default::default()
    });
    let esc_err = handle_turn_start(&esc_state, &json!({"user_input": "hi"})).unwrap_err();
    assert!(esc_err.contains("escapes confined bundle root"), "err={esc_err}");
}

#[test]
fn agents_md_role_slicing_is_commonmark_fence_safe() {
    let md = "\
# Shared Header
Always keep shared intro.

## 1. Core Rules
Shared rule.
````markdown
## Worker Role (`worker`)
FENCED_BACKTICK_KEEP
```
## Lead Role (`lead`)
NESTED_FENCE_STILL_KEEP
````
~~~md
## Role: reviewer
FENCED_TILDE_KEEP
~~~
    ## Role: worker
    INDENTED_CODE_KEEP

## 2. Worker Role (`worker`)
WORKER_ONLY_DROP
```markdown
## Documentarian Role (`documentarian`)
FAKE_DOC_INSIDE_WORKER_FENCE_DROP
```
STILL_WORKER_DROP

## 3. Documentarian Role (`documentarian`)
DOC_KEEP

## 4. Program Manager Role
PM_BARE_DROP

## 5. Role Guidance
Container intro keep.
### Worker (`worker1`)
H3_WORKER_DROP
### Documentarian (`documentarian`)
H3_DOC_KEEP
### Role: chat
H3_CHAT_DROP

## 6. Trailing Shared
TRAILING_KEEP
";

    let sliced = scope_agents_md_to_role(md, "documentarian");
    for keep in [
        "Always keep shared intro.",
        "Shared rule.",
        "FENCED_BACKTICK_KEEP",
        "NESTED_FENCE_STILL_KEEP",
        "FENCED_TILDE_KEEP",
        "INDENTED_CODE_KEEP",
        "DOC_KEEP",
        "Container intro keep.",
        "H3_DOC_KEEP",
        "TRAILING_KEEP",
    ] {
        assert!(sliced.contains(keep), "expected to keep {keep:?} in:\n{sliced}");
    }
    for drop in [
        "WORKER_ONLY_DROP",
        "FAKE_DOC_INSIDE_WORKER_FENCE_DROP",
        "STILL_WORKER_DROP",
        "PM_BARE_DROP",
        "H3_WORKER_DROP",
        "H3_CHAT_DROP",
    ] {
        assert!(!sliced.contains(drop), "expected to drop {drop:?} in:\n{sliced}");
    }

    // Single bare `## <X> Role` heading without sibling role headings is kept conservatively.
    let single = "# Doc\n## Security Role\nKEEP_SINGLE\n";
    assert_eq!(scope_agents_md_to_role(single, "chat"), single);

    // Hyphen/underscore/space equivalence for `program-manager`.
    let pm_sliced = scope_agents_md_to_role(md, "program-manager");
    assert!(pm_sliced.contains("PM_BARE_DROP"));
    assert!(!pm_sliced.contains("DOC_KEEP"));
}

#[test]
fn pinned_skills_validates_bounds_and_rejects_path_escapes_and_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    write_skill(&root.join("skills"), "good", "Good skill", "safe body");
    let outside_skill = write_skill(&outside, "evil", "Evil", "SECRET_OUTSIDE");
    let env_file = write_file(&root.join(".env"), "API_KEY=secret\n");
    write_file(&root.join(".ssh/SKILL.md"), "---\nname: ssh\ndescription: x\n---\nsecret\n");

    // 1. Entry count cap: 16 ok, 17 rejected.
    let sixteen: Vec<PinnedSkillConfig> = (0..MAX_PINNED_SKILLS)
        .map(|i| PinnedSkillConfig {
            path: format!("skills/s{i}/SKILL.md"),
            roles: vec!["worker".into()],
        })
        .collect();
    assert!(validate_pinned_skills(&sixteen).is_ok());
    let mut seventeen = sixteen;
    seventeen.push(PinnedSkillConfig {
        path: "skills/s16/SKILL.md".into(),
        roles: vec![],
    });
    let err = validate_pinned_skills(&seventeen).unwrap_err();
    assert!(err.contains("16") && err.contains("17"), "err={err}");

    // 2. Lexical rejections: `..`, `.`, absolute, `~`, `//`, backslash, drive, non-SKILL.md, NUL.
    for bad in [
        "",
        "../outside/evil/SKILL.md",
        "skills/../../outside/evil/SKILL.md",
        "skills/./good/SKILL.md",
        "/etc/passwd/SKILL.md",
        "~/skills/good/SKILL.md",
        "skills//good/SKILL.md",
        "skills\\good\\SKILL.md",
        "C:skills/good/SKILL.md",
        "skills/good/README.md",
        "skills/good/",
        "skills/good\0/SKILL.md",
    ] {
        let res = resolve_pinned_skill_path(bad, std::slice::from_ref(&root));
        assert!(res.is_err(), "expected rejection for {bad:?}, got {res:?}");
    }

    // 3. `SkillsPluginConfig` schema validation rejects unknown fields and bad paths.
    let bad_cfg = SkillsPluginConfig::from_plugin_value(&json!({
        "pinned_skills": [{"path": "../SKILL.md", "roles": ["worker"]}]
    }));
    assert!(bad_cfg.is_err());

    // 4. Credential path rejected via `impromptu_shell::path_guard::check_credential_path`.
    assert!(resolve_pinned_skill_path(".ssh/SKILL.md", std::slice::from_ref(&root)).is_err());
    assert!(
        resolve_confined_relative_file("prompt_files", ".env", std::slice::from_ref(&root), false)
            .is_err()
    );

    // 5. Symlink escapes (leaf, parent dir, broken symlink) and symlink-to-credential rejected;
    //    in-root symlink to a safe `SKILL.md` succeeds.
    #[cfg(unix)]
    {
        let link_leaf = root.join("skills/escape_leaf/SKILL.md");
        std::fs::create_dir_all(link_leaf.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside_skill, &link_leaf).unwrap();
        let err = resolve_pinned_skill_path(
            "skills/escape_leaf/SKILL.md",
            std::slice::from_ref(&root),
        )
        .unwrap_err();
        assert!(err.contains("escapes"), "err={err}");

        std::os::unix::fs::symlink(&outside, root.join("skills/escape_dir")).unwrap();
        let err = resolve_pinned_skill_path(
            "skills/escape_dir/evil/SKILL.md",
            std::slice::from_ref(&root),
        )
        .unwrap_err();
        assert!(err.contains("escapes"), "err={err}");

        let broken = root.join("skills/broken/SKILL.md");
        std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.join("skills/nope/SKILL.md"), &broken).unwrap();
        assert!(
            resolve_pinned_skill_path("skills/broken/SKILL.md", std::slice::from_ref(&root))
                .is_err()
        );

        let cred_link = root.join("prompts/notes.md");
        std::fs::create_dir_all(cred_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&env_file, &cred_link).unwrap();
        assert!(
            resolve_confined_relative_file(
                "prompt_files",
                "prompts/notes.md",
                std::slice::from_ref(&root),
                false
            )
            .is_err(),
            "in-root symlink targeting .env must be blocked"
        );

        let ok_link = root.join("skills/alias/SKILL.md");
        std::fs::create_dir_all(ok_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.join("skills/good/SKILL.md"), &ok_link).unwrap();
        let resolved =
            resolve_pinned_skill_path("skills/alias/SKILL.md", std::slice::from_ref(&root))
                .unwrap();
        assert_eq!(resolved, std::fs::canonicalize(root.join("skills/good/SKILL.md")).unwrap());
    }
    let _ = (outside_skill, env_file);
}

#[test]
fn pinned_skills_enforces_16k_per_skill_and_32k_total_utf8_safe_caps() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("ws");
    // Multi-byte UTF-8 (3 bytes per char) exceeding 16 KiB per skill.
    let big_utf8 = "é".repeat(12_000); // 24,000 bytes
    let big_cjk = "漢".repeat(8_000); // 24,000 bytes
    let third = "Z".repeat(10_000);
    write_skill(&root.join("skills"), "alpha", "Alpha", &big_utf8);
    write_skill(&root.join("skills"), "beta", "Beta", &big_cjk);
    write_skill(&root.join("skills"), "gamma", "Gamma", &third);
    write_skill(&root.join("skills"), "only-lead", "Lead only", "LEAD_SECRET_PIN");

    // Single skill truncated at <= 16 KiB body with explicit per-skill marker.
    let one = render_pinned_skills_block(
        &[
            PinnedSkillConfig {
                path: "skills/alpha/SKILL.md".into(),
                roles: vec!["worker".into()],
            },
            PinnedSkillConfig {
                path: "skills/only-lead/SKILL.md".into(),
                roles: vec!["lead".into()],
            },
        ],
        Some("worker"),
        std::slice::from_ref(&root),
    )
    .unwrap()
    .unwrap();
    assert!(one.truncated);
    assert_eq!(one.names, vec!["alpha"]);
    assert!(one.block.contains(PINNED_SKILL_TRUNCATED_MARKER));
    assert!(!one.block.contains("LEAD_SECRET_PIN"));
    let inner = one
        .block
        .split_once(">\n")
        .unwrap()
        .1
        .rsplit_once("\n</pinned_skill>")
        .unwrap()
        .0;
    assert!(
        inner.len() <= MAX_PINNED_SKILL_BYTES,
        "per-skill body {} > {}",
        inner.len(),
        MAX_PINNED_SKILL_BYTES
    );

    // Three skills combined exceed 32 KiB total -> hard-capped at <= 32 KiB with total marker.
    let three = render_pinned_skills_block(
        &[
            PinnedSkillConfig {
                path: "skills/alpha/SKILL.md".into(),
                roles: vec![],
            },
            PinnedSkillConfig {
                path: "skills/beta/SKILL.md".into(),
                roles: vec!["*".into()],
            },
            PinnedSkillConfig {
                path: "skills/gamma/SKILL.md".into(),
                roles: vec!["worker".into()],
            },
        ],
        Some("worker"),
        std::slice::from_ref(&root),
    )
    .unwrap()
    .unwrap();
    assert!(three.truncated);
    assert!(
        three.block.len() <= MAX_PINNED_SKILLS_TOTAL_BYTES,
        "total block {} > {}",
        three.block.len(),
        MAX_PINNED_SKILLS_TOTAL_BYTES
    );
    assert!(three.block.contains(PINNED_SKILL_TRUNCATED_MARKER));
    assert!(three.block.contains(PINNED_SKILLS_TOTAL_TRUNCATED_MARKER));
    assert!(!three.names.contains(&"gamma".to_string()));

    // Non-matching role yields `Ok(None)`.
    let none = render_pinned_skills_block(
        &[PinnedSkillConfig {
            path: "skills/only-lead/SKILL.md".into(),
            roles: vec!["lead".into()],
        }],
        Some("chat"),
        std::slice::from_ref(&root),
    )
    .unwrap();
    assert!(none.is_none());

    // Literal `</pinned_skill>` (any ASCII case) inside a skill body is escaped before capping.
    write_skill(
        &root.join("skills"),
        "tricky",
        "Tricky",
        "before </pinned_skill> middle </PINNED_SKILL> after",
    );
    let escaped = render_pinned_skills_block(
        &[PinnedSkillConfig {
            path: "skills/tricky/SKILL.md".into(),
            roles: vec![],
        }],
        Some("worker"),
        std::slice::from_ref(&root),
    )
    .unwrap()
    .unwrap();
    assert_eq!(escaped.block.matches("</pinned_skill>").count(), 1, "{}", escaped.block);
    assert!(escaped.block.contains("&lt;/pinned_skill>"));
    assert!(escaped.block.contains("&lt;/PINNED_SKILL>"));
}

#[test]
fn pinned_skills_freeze_across_turns_and_refresh_on_compaction_done_inproc() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    // Use two ~20 KiB skills so the rendered pinned block sits right at the 32 KiB total cap;
    // any accidental duplicate across `system_prompt` + `messages` immediately breaches 32 KiB.
    let v1_a = format!("PIN_BODY_V1_{}", "a".repeat(20 * 1024));
    let v1_b = format!("PIN_B_V1_{}", "b".repeat(20 * 1024));
    let v2_a = format!("PIN_BODY_V2_{}", "c".repeat(20 * 1024));
    let pin_path = write_skill(&ws.join("skills"), "pin", "Pinned", &v1_a);
    write_skill(&ws.join("skills"), "pin2", "Pinned 2", &v1_b);
    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n\
             [[skills.pinned_skills]]\npath = \"skills/pin/SKILL.md\"\nroles = [\"worker\"]\n\
             [[skills.pinned_skills]]\npath = \"skills/pin2/SKILL.md\"\nroles = [\"worker\"]\n",
            ws = ws.to_string_lossy()
        ),
    );

    let assert_single_capped_copy = |s: &State, label: &str| {
        let sys_blocks = s.system_prompt.matches("### Pinned Skills").count();
        let msg_blocks: usize = s
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .map(|m| m.content.matches("### Pinned Skills").count())
            .sum();
        assert_eq!(sys_blocks + msg_blocks, 1, "{label}: sys={sys_blocks} msg={msg_blocks}");
        assert_eq!(msg_blocks, 0, "{label}: pinned block must not leak into messages");
        let sys_pinned_bytes = s
            .system_prompt
            .find("### Pinned Skills")
            .map_or(0, |idx| s.system_prompt[idx..].len());
        let msg_pinned_bytes: usize = s
            .messages
            .iter()
            .filter(|m| m.role != "system" && m.content.contains("<pinned_skill "))
            .map(|m| m.content.len())
            .sum();
        assert!(
            sys_pinned_bytes + msg_pinned_bytes <= MAX_PINNED_SKILLS_TOTAL_BYTES,
            "{label}: pinned bytes {} > {}",
            sys_pinned_bytes + msg_pinned_bytes,
            MAX_PINNED_SKILLS_TOTAL_BYTES
        );
    };

    let mut state = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path.clone()),
        role: Some("worker".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });

    // Turn 1 inlines V1 in `append_system` and freezes it in `SkillsSyncState`.
    // Mirror `packages/turn/src/engine.rs:247`, which resets `system_prompt` to base prompt per turn.
    state.system_prompt = "BASE".into();
    let t1 = handle_turn_start(&state, &json!({"user_input": "t1"})).unwrap();
    let sys1 = t1.append_system.clone().unwrap();
    assert!(sys1.contains("PIN_BODY_V1_"));
    state.apply_patch(t1);
    let sync1 = read_sync_state(&state).unwrap();
    assert_eq!(sync1.pinned_refresh_generation, 1);
    assert_eq!(read_skills_state(&state).pinned_skills, vec!["pin", "pin2"]);
    assert_single_capped_copy(&state, "turn 1");

    // Unchanged `compaction.done` #1 (even with empty `messages` under `StateView::Own`) leaves
    // `frozen_pinned` byte-identical, emits zero `append_messages`, and records generation 1.
    let own_c1 = State {
        plugin_state: state.plugin_state.clone(),
        ..Default::default()
    };
    let c1 = handle_compaction_done(
        &own_c1,
        &json!({"compaction_count": 1, "freed_tokens": 1200}),
    )
    .unwrap();
    assert!(c1.append_messages.is_empty());
    state.apply_patch(c1);
    let sync_after_c1 = read_sync_state(&state).unwrap();
    assert_eq!(sync_after_c1.pinned_refresh_generation, 1);
    assert_eq!(sync_after_c1.frozen_pinned, sync1.frozen_pinned);
    assert_eq!(sync_after_c1.last_compaction_generation, Some(1));
    assert_single_capped_copy(&state, "after unchanged compaction 1");

    // Duplicate `compaction.done` for same generation + digest is a complete no-op.
    let dup = handle_compaction_done(
        &State {
            plugin_state: state.plugin_state.clone(),
            ..Default::default()
        },
        &json!({"compaction_count": 1, "freed_tokens": 1200}),
    )
    .unwrap();
    assert!(dup.append_messages.is_empty() && dup.plugin_state_patch.is_empty());

    // Edit pinned skill on disk: Turn 2 keeps V1 frozen byte-for-byte for KV-cache stability.
    write_file(
        &pin_path,
        &format!("---\nname: pin\ndescription: Pinned\n---\n{v2_a}\n"),
    );
    state.system_prompt = "BASE".into();
    let t2 = handle_turn_start(&state, &json!({"user_input": "t2"})).unwrap();
    let sys2 = t2.append_system.clone().unwrap();
    assert_eq!(sys2, sys1);
    assert!(!sys2.contains("PIN_BODY_V2_"));
    state.apply_patch(t2);
    assert_single_capped_copy(&state, "turn 2");

    // Changed `compaction.done` #2 refreshes `frozen_pinned` to V2 without appending a duplicate
    // message into `append_messages`.
    let c2 = handle_compaction_done(
        &state,
        &json!({
            "compaction_count": 2,
            "freed_tokens": 1200,
            "est_tokens_after": 4000,
            "reason": "threshold"
        }),
    )
    .unwrap();
    assert!(c2.append_messages.is_empty());
    state.apply_patch(c2);
    let sync2 = read_sync_state(&state).unwrap();
    assert_eq!(sync2.pinned_refresh_generation, 2);
    assert_eq!(sync2.last_compaction_generation, Some(2));
    assert!(sync2.frozen_pinned.contains("PIN_BODY_V2_"));

    // Subsequent Turn 3 carries the single refreshed V2 in `append_system` (<= 32 KiB total).
    state.system_prompt = "BASE".into();
    let t3 = handle_turn_start(&state, &json!({"user_input": "t3"})).unwrap();
    let sys3 = t3.append_system.clone().unwrap();
    assert!(sys3.contains("PIN_BODY_V2_") && !sys3.contains("PIN_BODY_V1_"));
    state.apply_patch(t3);
    assert_single_capped_copy(&state, "turn 3");

    // Removing `pinned_skills` clears `frozen_pinned` on the next `compaction.done`.
    write_file(
        &cfg_path,
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n",
            ws = ws.to_string_lossy()
        ),
    );
    let c3 = handle_compaction_done(
        &state,
        &json!({"compaction_count": 3, "freed_tokens": 500}),
    )
    .unwrap();
    assert!(c3.append_messages.is_empty());
    state.apply_patch(c3);
    assert!(read_sync_state(&state).unwrap().frozen_pinned.is_empty());
    assert!(read_skills_state(&state).pinned_skills.is_empty());

    // Pre-Turn-1 `compaction.done` is a no-op so Turn 1 emits a single copy alongside the catalog.
    write_file(
        &cfg_path,
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n\
             [[skills.pinned_skills]]\npath = \"skills/pin/SKILL.md\"\nroles = [\"worker\"]\n",
            ws = ws.to_string_lossy()
        ),
    );
    let mut fresh = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path),
        role: Some("worker".into()),
        cwd: Some(ws),
        no_global_skills: true,
        ..Default::default()
    });
    let pre = handle_compaction_done(&fresh, &json!({"compaction_count": 1})).unwrap();
    assert!(pre.append_messages.is_empty() && pre.plugin_state_patch.is_empty());
    fresh.apply_patch(pre);
    assert!(read_sync_state(&fresh).is_none());
    fresh.system_prompt = "BASE".into();
    let first_turn = handle_turn_start(&fresh, &json!({"user_input": "first"})).unwrap();
    assert!(first_turn.append_system.as_deref().unwrap().contains("PIN_BODY_V2_"));
    fresh.apply_patch(first_turn);
    assert_single_capped_copy(&fresh, "pre-turn-1 then turn 1");
}

#[test]
fn channel_prompt_files_dedup_against_agents_md_and_oss_fallback_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    write_file(&ws.join(".git/HEAD"), "ref: refs/heads/main\n");

    // 1. OSS purity: `.config/swarm/agents.md` is ignored; `.config/impromptu/agents.md` loads.
    write_file(&home.join(".config/swarm/agents.md"), "LEGACY_SWARM_FALLBACK\n");
    write_file(&home.join(".config/impromptu/instructions.md"), "IMP_USER_INSTR\n");
    let agents_path = write_file(
        &ws.join("AGENTS.md"),
        "# Repo\nSHARED_REPO_RULE\n\n## Worker Role (`worker`)\nWORKER_RULE\n\n## Chat Role (`chat`)\nCHAT_RULE\n",
    );
    let discovered = discover_agents_md_sections_from(Some(&home), &ws, "").join("\n");
    assert!(!discovered.contains("LEGACY_SWARM_FALLBACK"));
    assert!(discovered.contains("IMP_USER_INSTR"));
    assert!(discovered.contains("SHARED_REPO_RULE"));

    // 2. Channel `prompt_files` cap: 16 ok, 17 rejected.
    let ok16: Vec<String> = (0..MAX_CHANNEL_PROMPT_FILES)
        .map(|i| format!("prompts/p{i}.md"))
        .collect();
    assert!(validate_channel_prompt_files("test", &ok16).is_ok());
    let mut bad17 = ok16;
    bad17.push("prompts/p16.md".into());
    assert!(validate_channel_prompt_files("test", &bad17).is_err());

    // 3. Canonical-path dedup (including symlink alias to `AGENTS.md` and pre-existing `source:`)
    //    plus role-section slicing on `app.start` for a narrow role.
    write_file(&ws.join("prompts/channel.md"), "CHANNEL_EXTRA_RULE\n");
    write_file(&ws.join("prompts/dup_content.md"), "CHANNEL_EXTRA_RULE\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&agents_path, ws.join("prompts/agents_alias.md")).unwrap();
    #[cfg(not(unix))]
    write_file(&ws.join("prompts/agents_alias.md"), &std::fs::read_to_string(&agents_path).unwrap());

    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            r##"
[skills]
workspace = {ws:?}
no_global_skills = true

[skills.channel_prompt_files]
"#ops" = ["prompts/channel.md", "prompts/dup_content.md"]

[channels.ops]
prompt_files = ["AGENTS.md", "prompts/agents_alias.md", "prompts/missing.md"]

[roles.chat]
shell_access = false
channel = "ops"
"##,
            ws = ws.to_string_lossy()
        ),
    );
    let mut state = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path.clone()),
        role: Some("chat".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    state.plugin_state.insert(
        ChannelPromptFiles::KEY.into(),
        serde_json::to_value(ChannelPromptFiles {
            channel: Some("ops".into()),
            prompt_files: vec!["AGENTS.md".into(), "prompts/channel.md".into()],
        })
        .unwrap(),
    );
    let patch = handle_app_start(&state, &json!({"cwd": ws.to_string_lossy()})).unwrap();
    let appended = patch.append_system.unwrap();
    assert_eq!(appended.matches("SHARED_REPO_RULE").count(), 1, "appended={appended}");
    assert_eq!(appended.matches("CHAT_RULE").count(), 1, "appended={appended}");
    assert_eq!(appended.matches("CHANNEL_EXTRA_RULE").count(), 1, "appended={appended}");
    assert!(!appended.contains("WORKER_RULE"), "narrow role must slice AGENTS.md: {appended}");

    // Pre-existing `source: <AGENTS.md>` in `system_prompt` also prevents re-injection even if
    // the file text was altered/sliced differently.
    let mut preloaded = state_with_cfg(SkillsConfigState {
        config_path: Some(cfg_path),
        role: Some("chat".into()),
        cwd: Some(ws.clone()),
        no_global_skills: true,
        ..Default::default()
    });
    preloaded.system_prompt = format!("source: {}\nPRELOADED_ONLY", agents_path.display());
    let p2 = handle_app_start(&preloaded, &json!({"cwd": ws.to_string_lossy()})).unwrap();
    let a2 = p2.append_system.unwrap();
    assert!(!a2.contains("SHARED_REPO_RULE"), "must dedup by canonical source path: {a2}");
    assert_eq!(a2.matches("CHANNEL_EXTRA_RULE").count(), 1);
}

#[tokio::test]
async fn oop_skills_binary_handles_compaction_done_reload_and_group_disable() {
    // Manifest parity: `compaction.done` mirrored in `consumes`, `callbacks`, and `groups.on`.
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        SKILLS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert!(spec.consumes.iter().any(|e| e == EVENT_COMPACTION_DONE));
    assert!(spec.callbacks.iter().any(|c| c.pattern == EVENT_COMPACTION_DONE));
    let skills_group = spec.groups.iter().find(|g| g.name == PLUGIN_NAME).unwrap();
    assert!(skills_group.on.iter().any(|e| e == EVENT_COMPACTION_DONE));

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let pin_a = write_skill(&ws.join("skills"), "pin-a", "Pin A", "OOP_PIN_A_V1");
    write_skill(&ws.join("skills"), "pin-b", "Pin B", "OOP_PIN_B_V1");

    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-skills");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-s22".into(),
                config: json!({
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "pinned_skills": [{"path": "skills/pin-a/SKILL.md", "roles": ["worker"]}]
                }),
                host: HostContext {
                    cwd: Some(ws.clone()),
                    role: Some("worker".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(hello.events.iter().any(|c| c.pattern == EVENT_COMPACTION_DONE));

    // Turn 1 freezes `OOP_PIN_A_V1`.
    let t1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({"user_input": "start"}),
                state: Some(json!({"plugin_state": {}})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let t1_patch = decode_patch(t1);
    assert!(t1_patch.append_system.as_deref().unwrap().contains("OOP_PIN_A_V1"));
    let mut ps: BTreeMap<String, Value> = t1_patch.plugin_state_patch;

    // Update `pin-a` on disk and send `compaction.done` (with `StateView::Own`, no `messages`).
    write_file(&pin_a, "---\nname: pin-a\ndescription: Pin A\n---\nOOP_PIN_A_V2\n");
    let c1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_COMPACTION_DONE.into(),
                turn: 1,
                payload: json!({"compaction_count": 1, "freed_tokens": 900}),
                state: Some(json!({"turns": 1, "plugin_state": ps})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c1_patch = decode_patch(c1);
    assert!(c1_patch.append_messages.is_empty());
    ps.extend(c1_patch.plugin_state_patch);
    let c1_sync: SkillsSyncState =
        serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(c1_sync.frozen_pinned.contains("OOP_PIN_A_V2"));

    // Live `config/reload` switches `pinned_skills` to `pin-b`, then rejects an escaping path.
    let rr: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "pinned_skills": [{"path": "skills/pin-b/SKILL.md", "roles": ["worker"]}]
                }),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(rr.ok);

    let bad_rr: Result<ConfigReloadResult, _> = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "pinned_skills": [{"path": "../evil/SKILL.md", "roles": ["worker"]}]
                }),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(bad_rr.is_err());

    let c2: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_COMPACTION_DONE.into(),
                turn: 2,
                payload: json!({"compaction_count": 2, "freed_tokens": 400}),
                state: Some(json!({"turns": 2, "plugin_state": ps})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c2_patch = decode_patch(c2);
    assert!(c2_patch.append_messages.is_empty());
    ps.extend(c2_patch.plugin_state_patch);
    let c2_sync: SkillsSyncState =
        serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(c2_sync.frozen_pinned.contains("OOP_PIN_B_V1"));

    // Disabling the `skills` group via `config/reload` makes `compaction.done` a no-op.
    let mut gc = BTreeMap::new();
    gc.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: false,
            ..Default::default()
        },
    );
    let _: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: gc,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c3: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_COMPACTION_DONE.into(),
                turn: 3,
                payload: json!({"compaction_count": 3, "freed_tokens": 400}),
                state: Some(json!({"turns": 3, "plugin_state": ps})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c3_patch = decode_patch(c3);
    assert!(c3_patch.append_messages.is_empty() && c3_patch.plugin_state_patch.is_empty());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "role_scoping_test done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn oop_skills_with_host_config_path_follows_disk_edits_and_explicit_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    write_file(&ws.join(".git/HEAD"), "ref: refs/heads/main\n");
    write_skill(&ws.join("skills"), "pin-a", "Pin A", "DISK_PIN_A");
    write_skill(&ws.join("skills"), "pin-b", "Pin B", "DISK_PIN_B");
    write_file(&ws.join("prompts/old.md"), "OLD_CHANNEL_PROMPT\n");
    write_file(&ws.join("prompts/new.md"), "NEW_CHANNEL_PROMPT\n");

    let cfg_path = write_file(
        &tmp.path().join("config.toml"),
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n\
             [[skills.pinned_skills]]\npath = \"skills/pin-a/SKILL.md\"\nroles = [\"worker\"]\n\
             [skills.channel_prompt_files]\nops = [\"prompts/new.md\"]\n",
            ws = ws.to_string_lossy()
        ),
    );

    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-skills");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );

    // Startup `plugin/hello` carries both `host.config_path` AND stale/initial `config` entries
    // (mirroring how `host` spawns `impromptu-skills` from `config.toml`).
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-cfg".into(),
                config: json!({
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "pinned_skills": [{"path": "skills/pin-a/SKILL.md", "roles": ["worker"]}],
                    "channel_prompt_files": {"ops": ["prompts/old.md"]}
                }),
                host: HostContext {
                    config_path: Some(cfg_path.clone()),
                    cwd: Some(ws.clone()),
                    role: Some("worker".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    // `app.start` reads `channel_prompt_files` from `config.toml`, not the stale startup hello map.
    let app_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_APP_START.into(),
                turn: 0,
                payload: json!({"cwd": ws.to_string_lossy(), "channel": "ops"}),
                state: Some(json!({"plugin_state": {}})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let app_sys = decode_patch(app_res).append_system.unwrap_or_default();
    assert!(app_sys.contains("NEW_CHANNEL_PROMPT"), "app_sys={app_sys}");
    assert!(!app_sys.contains("OLD_CHANNEL_PROMPT"), "app_sys={app_sys}");

    // Turn 1 loads `pin-a` from `config.toml`.
    let t1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({"user_input": "t1"}),
                state: Some(json!({"plugin_state": {}})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let t1_patch = decode_patch(t1);
    assert!(t1_patch.append_system.as_deref().unwrap().contains("DISK_PIN_A"));
    let mut ps: BTreeMap<String, Value> = t1_patch.plugin_state_patch;

    let send_compact = |count: usize, ps: &BTreeMap<String, Value>| {
        let params = EventParams {
            kind: EVENT_COMPACTION_DONE.into(),
            turn: count as u64,
            payload: json!({"compaction_count": count, "freed_tokens": 500}),
            state: Some(json!({"turns": count, "plugin_state": ps})),
            state_meta: None,
        };
        let peer_ref = &peer;
        async move {
            let res: EventHandleResult = peer_ref
                .call_typed(METHOD_EVENT_HANDLE, &params, Some(Duration::from_secs(5)), None)
                .await
                .unwrap();
            decode_patch(res)
        }
    };

    // 1. Edit `config.toml` on disk (`pin-a` -> `pin-b`) WITHOUT calling `config/reload`.
    write_file(
        &cfg_path,
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n\
             [[skills.pinned_skills]]\npath = \"skills/pin-b/SKILL.md\"\nroles = [\"worker\"]\n",
            ws = ws.to_string_lossy()
        ),
    );
    let c1 = send_compact(1, &ps).await;
    assert!(c1.append_messages.is_empty());
    ps.extend(c1.plugin_state_patch);
    let s1: SkillsSyncState = serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(s1.frozen_pinned.contains("DISK_PIN_B") && !s1.frozen_pinned.contains("DISK_PIN_A"));

    // 2. Clear `pinned_skills = []` on disk WITHOUT calling `config/reload`.
    write_file(
        &cfg_path,
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\npinned_skills = []\n",
            ws = ws.to_string_lossy()
        ),
    );
    let c2 = send_compact(2, &ps).await;
    assert!(c2.append_messages.is_empty());
    ps.extend(c2.plugin_state_patch);
    let s2: SkillsSyncState = serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(s2.frozen_pinned.is_empty());

    // 3. Explicit `config/reload` overrides `config.toml` (both non-empty and clearing to `[]`).
    write_file(
        &cfg_path,
        &format!(
            "[skills]\nworkspace = {ws:?}\nno_global_skills = true\n\
             [[skills.pinned_skills]]\npath = \"skills/pin-a/SKILL.md\"\nroles = [\"worker\"]\n",
            ws = ws.to_string_lossy()
        ),
    );
    let _: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "pinned_skills": [{"path": "skills/pin-b/SKILL.md", "roles": ["worker"]}]
                }),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c3 = send_compact(3, &ps).await;
    ps.extend(c3.plugin_state_patch);
    let s3: SkillsSyncState = serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(s3.frozen_pinned.contains("DISK_PIN_B"));

    let _: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "pinned_skills": []
                }),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let c4 = send_compact(4, &ps).await;
    ps.extend(c4.plugin_state_patch);
    let s4: SkillsSyncState = serde_json::from_value(ps[SkillsSyncState::KEY].clone()).unwrap();
    assert!(s4.frozen_pinned.is_empty(), "explicit reload to [] must override config.toml");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "oop config_path test done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
}

#[cfg(feature = "store")]
#[test]
fn store_role_skill_bindings_and_channel_prompt_files_round_trip() {
    use impromptu_skills::{
        ensure_skill_tables, read_channel_prompt_files, read_role_skill_bindings,
        set_role_skill_enabled, sync_skills_state_to_store, SkillEntry, Skills,
    };
    use impromptu_core::state::{Caller, NodePutReq};

    let tmp = tempfile::tempdir().unwrap();
    let sk_path = write_skill(tmp.path(), "kb-cite", "Cite KB", "cite carefully");
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();

    sync_skills_state_to_store(
        &store,
        &caller,
        "seed",
        None,
        &SkillsState {
            available: vec![
                SkillEntry {
                    name: "kb-cite".into(),
                    description: "Cite KB".into(),
                    source: sk_path.to_string_lossy().into(),
                    enabled: true,
                    ..Default::default()
                },
                SkillEntry {
                    name: "shell-admin".into(),
                    description: "Admin shell".into(),
                    source: "inline".into(),
                    enabled: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
    )
    .unwrap();
    set_role_skill_enabled(&store, &caller, "program_manager", "kb-cite", true).unwrap();
    set_role_skill_enabled(&store, &caller, "program_manager", "shell-admin", false).unwrap();

    // Hyphenated lookup matches `program_manager` rows and hydrates `kb-cite` from `skills`.
    let bindings = read_role_skill_bindings(&store, Some("program-manager")).unwrap();
    assert_eq!(bindings.enabled_skills, vec!["kb-cite"]);
    assert_eq!(bindings.disabled_skills, vec!["shell-admin"]);
    assert_eq!(bindings.store_skills.len(), 1);
    assert_eq!(bindings.store_skills[0].name, "kb-cite");

    // Store `channel:ops` node `prompt_files` validates and rejects traversal.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("channel:ops".into()),
                tags: vec!["channel".into()],
                body: json!({"prompt_files": ["AGENTS.md", "prompts/ops.md"]}),
                expected_version: None,
            },
        )
        .unwrap();
    let cp = read_channel_prompt_files(&store, Some("#ops")).unwrap();
    assert_eq!(cp.channel.as_deref(), Some("ops"));
    assert_eq!(cp.prompt_files, vec!["AGENTS.md", "prompts/ops.md"]);

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("channel:bad".into()),
                tags: vec!["channel".into()],
                body: json!({"prompt_files": ["../secret.md"]}),
                expected_version: None,
            },
        )
        .unwrap();
    let err = read_channel_prompt_files(&store, Some("bad")).unwrap_err();
    assert!(err.contains(".."), "err={err}");

    // Ensure `Skills` narrow role loads `kb-cite` directly from Store bindings with zero shared paths.
    let mut state = state_with_cfg(
        Skills {
            shell_access: Some(false),
            no_global_skills: true,
            ..Default::default()
        }
        .to_config_state(None, Some("program_manager".into()), Some(tmp.path().to_path_buf())),
    );
    state.plugin_state.insert(
        RoleSkillBindings::KEY.into(),
        serde_json::to_value(bindings).unwrap(),
    );
    let patch = handle_turn_start(&state, &json!({"user_input": "cite"})).unwrap();
    state.apply_patch(patch);
    assert_eq!(available_names(&read_skills_state(&state)), vec!["kb-cite"]);
}

#[test]
fn workspace_agents_md_and_channel_prompt_files_emit_repo_relative_source_identical_across_workspaces() {
    let tmp = tempfile::tempdir().unwrap();
    let mut outputs = Vec::new();
    for ws_name in ["worker6527-ws-a", "worker6528-ws-b"] {
        let ws = tmp.path().join(ws_name).join("repo");
        let sub = ws.join("packages/compaction");
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        std::fs::create_dir_all(ws.join("prompts")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(ws.join("AGENTS.md"), "# Shared Repo Instructions\nBe concise.\n").unwrap();
        std::fs::write(ws.join("prompts/ops.md"), "Channel ops rules.\n").unwrap();

        let cfg = ws.join("impromptu.toml");
        std::fs::write(
            &cfg,
            "[channels.impromptu]\nprompt_files = [\"prompts/ops.md\"]\n",
        )
        .unwrap();

        let st = state_with_cfg(SkillsConfigState {
            config_path: Some(cfg),
            channel: Some("impromptu".into()),
            cwd: Some(sub.clone()),
            no_global_skills: true,
            ..Default::default()
        });
        let patch = handle_app_start(&st, &json!({"cwd": sub.to_string_lossy()})).unwrap();
        let sys = patch.append_system.expect("expected prompt sections");
        assert!(
            !sys.contains(ws_name),
            "workspace-specific path leaked into system prompt: {sys}"
        );
        assert!(sys.contains("source: AGENTS.md\n"), "expected relative source: AGENTS.md in:\n{sys}");
        assert!(
            sys.contains("source: prompts/ops.md\n"),
            "expected relative source: prompts/ops.md in:\n{sys}"
        );

        // Pre-existing relative `source: AGENTS.md` deduplicates cleanly on re-discovery.
        let mut pre = st;
        pre.system_prompt = sys.clone();
        let patch2 = handle_app_start(&pre, &json!({"cwd": sub.to_string_lossy()})).unwrap();
        assert!(
            patch2.append_system.is_none(),
            "relative source: AGENTS.md must deduplicate cleanly: {:?}",
            patch2.append_system
        );
        outputs.push(sys);
    }
    assert_eq!(outputs[0], outputs[1], "two distinct workspace dirs must produce byte-identical cold prefix");
}
