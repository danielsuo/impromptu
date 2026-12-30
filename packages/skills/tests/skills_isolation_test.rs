//! Dedicated integration tests for host-global skill/verifier/agent isolation.
//! Kept in its own test binary so process-wide `HOME` / `IMP_*` mutations never race parallel tests.

use impromptu_core::Context;
use impromptu_skills::SkillsTurnState as State;
use impromptu_skills::isolation::{
    detect_workspace_root_with_home, is_host_global_config_path_with_roots,
    sanitize_verifiers_for_workspace_with_roots,
};
use impromptu_skills::store::{list_skill_paths, seed_skill_paths_from_config};
use impromptu_skills::{
    handle_app_start, handle_turn_start, Skills, SkillsConfigState, SkillsState,
};
use impromptu_store::human_caller;
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;

fn wsk(root: &Path, name: &str, content: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), content).unwrap();
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct ResetEnv(&'static str, Option<std::ffi::OsString>);
impl Drop for ResetEnv {
    fn drop(&mut self) {
        match self.1.take() {
            Some(v) => std::env::set_var(self.0, v),
            None => std::env::remove_var(self.0),
        }
    }
}

#[test]
fn pure_isolation_helpers_respect_boundaries_prefixes_and_verifier_args() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".agents/skills")).unwrap();
    std::fs::create_dir_all(home.join("skills")).unwrap();
    let scratch = home.join("scratch/sub");
    std::fs::create_dir_all(&scratch).unwrap();

    // Scratch dir under `$HOME` must never climb into `$HOME` and treat `$HOME/skills` as workspace.
    assert_eq!(
        detect_workspace_root_with_home(Some(&scratch), Some(&home)),
        None
    );

    // Multi-crate Rust workspace: member `Cargo.toml` (no `[workspace]`) must NOT stop climb
    // before finding parent workspace `skills/` and `tools/verify/`.
    let repo = tmp.path().join("repo");
    let member_sub = repo.join("packages/skills/src");
    std::fs::create_dir_all(&member_sub).unwrap();
    wsk(
        &repo.join("skills"),
        "root-skill",
        "---\nname: root-skill\ndescription: Root\n---\nOK",
    );
    std::fs::create_dir_all(repo.join("tools/verify")).unwrap();
    std::fs::write(
        repo.join("tools/verify/doctor.sh"),
        "#!/usr/bin/env bash\nexit 0\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"packages/skills\"]\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("packages/skills/Cargo.toml"),
        "[package]\nname = \"impromptu_skills\"\n",
    )
    .unwrap();
    assert_eq!(
        detect_workspace_root_with_home(Some(&member_sub), Some(&home)),
        Some(repo.clone())
    );

    // Prefix collision checks: `~/.config/impromptu_eval` and `~/.gemini-sandbox` are NOT host-global.
    let roots = vec![
        home.join(".config/impromptu"),
        home.join(".config/swarm"),
        home.join(".gemini"),
    ];
    assert!(is_host_global_config_path_with_roots(
        Path::new("~/.config/impromptu/skills"),
        &roots
    ));
    assert!(!is_host_global_config_path_with_roots(
        Path::new("~/.config/impromptu_eval/skills"),
        &roots
    ));
    assert!(!is_host_global_config_path_with_roots(
        Path::new("~/.gemini-sandbox/skills"),
        &roots
    ));
    assert!(!is_host_global_config_path_with_roots(
        &home.join(".config/impromptu_eval/skills"),
        &roots
    ));

    // Verifier rewriting preserves trailing CLI arguments and drops unmatched host-global ones when isolated.
    let mut verifiers = vec![
        "~/.config/impromptu/verifiers/doctor.sh --strict".to_string(),
        format!(
            "{} --fast",
            home.join(".config/impromptu/verifiers/missing.sh")
                .display()
        ),
        "./tools/verify/compile.sh --quiet".to_string(),
    ];
    sanitize_verifiers_for_workspace_with_roots(&mut verifiers, Some(&repo), true, &roots);
    assert_eq!(
        verifiers,
        vec![
            format!("{} --strict", repo.join("tools/verify/doctor.sh").display()),
            "./tools/verify/compile.sh --quiet".to_string(),
        ]
    );
}

#[tokio::test]
async fn isolated_workspace_blocks_host_global_config_skills_agents_and_verifiers() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _r_home = ResetEnv("HOME", std::env::var_os("HOME"));
    let _r_xdg = ResetEnv("XDG_CONFIG_HOME", std::env::var_os("XDG_CONFIG_HOME"));
    let _r_iso = ResetEnv(
        "IMP_SKILLS_ISOLATED",
        std::env::var_os("IMP_SKILLS_ISOLATED"),
    );
    let _r_fb = ResetEnv(
        "IMP_SKILL_FALLBACK_PATHS",
        std::env::var_os("IMP_SKILL_FALLBACK_PATHS"),
    );

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::create_dir_all(ws.join("tools/verify")).unwrap();
    std::fs::write(
        ws.join("tools/verify/doctor.sh"),
        "#!/usr/bin/env bash\nexit 0\n",
    )
    .unwrap();
    std::fs::write(ws.join("AGENTS.md"), "WS_AGENTS_OK\n").unwrap();

    // Host-global user directories that must NEVER leak when isolated.
    std::fs::create_dir_all(home.join(".config/impromptu/verifiers")).unwrap();
    std::fs::write(
        home.join(".config/impromptu/agents.md"),
        "HOST_GLOBAL_AGENTS_LEAK\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/impromptu/instructions.md"),
        "HOST_GLOBAL_INSTR_LEAK\n",
    )
    .unwrap();
    wsk(
        &home.join(".config/impromptu/skills"),
        "global-only",
        "---\nname: global-only\ndescription: Global leak\nverifiers:\n  - ~/.config/impromptu/verifiers/doctor.sh --strict\n---\nGLOBAL_SKILL_LEAK",
    );
    wsk(
        &home.join(".config/impromptu/skills"),
        "verify",
        "---\nname: verify\ndescription: Global verify\nverifiers:\n  - ~/.config/impromptu/verifiers/doctor.sh --strict\n---\nGLOBAL_VERIFY_LEAK",
    );
    let swarm_sk = home.join(".config/swarm/real_skills");
    wsk(
        &swarm_sk,
        "swarm-only",
        "---\nname: swarm-only\ndescription: Swarm leak\n---\nSWARM_LEAK",
    );
    std::fs::write(
        home.join(".config/swarm/skills.json"),
        serde_json::to_string(&json!({ "roots": [swarm_sk] })).unwrap(),
    )
    .unwrap();
    wsk(
        &home.join(".gemini/skills"),
        "gem-only",
        "---\nname: gem-only\ndescription: Gemini leak\n---\nGEMINI_LEAK",
    );

    let cwd = ws.join("sub/dir");
    std::fs::create_dir_all(&cwd).unwrap();
    wsk(
        &ws.join("skills"),
        "ws-only",
        "---\nname: ws-only\ndescription: Workspace skill\nverifiers:\n  - ~/.config/impromptu/verifiers/doctor.sh --strict\n---\nWS_SKILL_OK",
    );
    wsk(
        &ws.join("skills"),
        "verify",
        "---\nname: verify\ndescription: Workspace verify\n---\nWS_VERIFY_OK",
    );

    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        "[skills]\npaths = [\"~/.config/impromptu/skills\", \"~/.config/swarm/skills.json\", \"~/.gemini/skills\"]\n",
    )
    .unwrap();

    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var(
        "IMP_SKILL_FALLBACK_PATHS",
        home.join(".config/impromptu/skills"),
    );

    // A) IMP_SKILLS_ISOLATED=1 blocks all host-global agents/instructions/skills/manifests + Store seeding.
    std::env::set_var("IMP_SKILLS_ISOLATED", "1");
    let mut app = State::default();
    let cfg_st = Skills::default().to_config_state(Some(cfg.clone()), None, Some(cwd.clone()));
    app.plugin_state.insert(
        SkillsConfigState::KEY.into(),
        serde_json::to_value(&cfg_st).unwrap(),
    );
    let start_patch = handle_app_start(&app, &json!({ "cwd": cwd })).unwrap();
    let sys = start_patch.append_system.unwrap_or_default();
    assert!(sys.contains("WS_AGENTS_OK"), "sys={sys}");
    assert!(!sys.contains("HOST_GLOBAL_AGENTS_LEAK"), "sys={sys}");
    assert!(!sys.contains("HOST_GLOBAL_INSTR_LEAK"), "sys={sys}");

    let turn_patch =
        handle_turn_start(&app, &json!({ "user_input": "hello", "cwd": cwd })).unwrap();
    let ss: SkillsState =
        serde_json::from_value(turn_patch.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    let names: Vec<&str> = ss.available.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["verify", "ws-only"]);

    let store = impromptu_store::in_memory_store();
    seed_skill_paths_from_config(&store, &human_caller(), Some(&cfg)).unwrap();
    assert!(list_skill_paths(&store).unwrap().is_empty());

    // B) [skills].no_global_skills = true works identically without IMP_SKILLS_ISOLATED.
    std::env::remove_var("IMP_SKILLS_ISOLATED");
    let cfg_noglobal = tmp.path().join("config_noglobal.toml");
    std::fs::write(
        &cfg_noglobal,
        "[skills]\nno_global_skills = true\npaths = [\"~/.config/impromptu/skills\", \"~/.config/swarm/skills.json\"]\n",
    )
    .unwrap();
    let mut app_ng = State::default();
    let cfg_st_ng =
        Skills::default().to_config_state(Some(cfg_noglobal.clone()), None, Some(cwd.clone()));
    app_ng.plugin_state.insert(
        SkillsConfigState::KEY.into(),
        serde_json::to_value(&cfg_st_ng).unwrap(),
    );
    let start_ng = handle_app_start(&app_ng, &json!({ "cwd": cwd })).unwrap();
    assert!(!start_ng
        .append_system
        .unwrap_or_default()
        .contains("HOST_GLOBAL_AGENTS_LEAK"));
    let turn_ng =
        handle_turn_start(&app_ng, &json!({ "user_input": "hello", "cwd": cwd })).unwrap();
    let ss_ng: SkillsState =
        serde_json::from_value(turn_ng.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    let names_ng: Vec<&str> = ss_ng.available.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names_ng, vec!["verify", "ws-only"]);

    // C) Non-isolated mode: workspace skill overrides host-global skill of same name AND
    // host-global `~/.config/impromptu/verifiers/doctor.sh --strict` rewrites preserving `--strict`.
    let sk = Skills {
        cwd: Some(cwd.clone()),
        ..Default::default()
    };
    let mut ctx = Context::default();
    impromptu_core::tool::ContextToolExt::set_trusted(&mut ctx, "config_path", json!(cfg));
    let cat = sk.discover(&ctx).unwrap();
    let verify_sk = cat.iter().find(|s| s.name == "verify").unwrap();
    assert_eq!(verify_sk.description, "Workspace verify");
    let global_only_sk = cat.iter().find(|s| s.name == "global-only").unwrap();
    assert_eq!(
        global_only_sk.verifiers,
        vec![format!(
            "{} --strict",
            ws.join("tools/verify/doctor.sh").display()
        )]
    );
}
