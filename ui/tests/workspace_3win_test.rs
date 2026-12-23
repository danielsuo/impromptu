use impromptu_turn::{ContextTurnExt, InputTurnExt};
use crate::common::*;
use agent_test_common::{reply_text, MockModel};
use impromptu_core::{Context, Event, Output};
use impromptu_skills::{
    ensure_skill_tables, store::Skill, BundledSkills, SkillTurnUsage, SkillsState,
};
use impromptu_store::Caller;
use impromptu_ui::{start_server, ServerConfig, Ui as ImpromptuUi};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn bundled_ui_skills_register_and_seed_store_idempotently() {
    let mut ctx = Context::default();
    ImpromptuUi::register_bundled_skills(&mut ctx);
    let bundled: BundledSkills = serde_json::from_value(
        ctx.turn_state().plugin_state
            .get(BundledSkills::KEY)
            .cloned()
            .expect("BundledSkills registered by Ui::register_bundled_skills"),
    )
    .expect("valid BundledSkills JSON");

    let expected_skills = [
        ("create-layout", "Creating Impromptu Layouts", None),
        ("ui-widgets", "UI Widgets", None),
        ("ui-interactions", "UI Interactions", None),
        ("web-ui-design", "frontend-design", Some("Apache-2.0 AND MIT")),
        ("ui-craft", "UI Craft", Some("Apache-2.0 AND MIT")),
        ("ui-animations", "UI Motion & Animation Engineering", Some("Apache-2.0 AND MIT")),
        ("ui-construct", "Live UI Construction Choreography", None),
        ("views", "Views: Authoring, Data Modeling & Class/Instance Lifecycle", None),
    ];
    for (name, marker, license) in expected_skills {
        let sk = bundled
            .skills
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("{name} skill bundled"));
        assert!(!sk.description.trim().is_empty(), "{name} missing description");
        assert!(
            sk.path.as_os_str().is_empty() || (sk.path.is_absolute() && sk.path.exists()),
            "{name} has invalid runtime path '{}'",
            sk.path.display()
        );
        if let Some(lic) = license {
            assert_eq!(sk.license.as_deref(), Some(lic), "{name} license mismatch");
        }
        let body = sk.body.as_deref().unwrap_or("");
        assert!(body.contains(marker), "{name} missing expected content marker '{marker}'");
        assert!(body.len() < 12_000, "{name} should stay concise (<12 KB)");
    }

    // Pre-seed a stale bundled UI skill + a same-named custom user skill + another custom skill.
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bundled_skill.db");
    let store = impromptu_store::open_store_path(&db_path).unwrap();
    ensure_skill_tables(&store).unwrap();
    let caller = Caller::new("test");
    store
        .table_put(
            &caller,
            &Skill {
                name: "legacy-bundled-view".into(),
                description: "stale bundled skill".into(),
                source: "bundled:ui/skills/legacy-bundled-view/SKILL.md".into(),
                path: "ui/skills/legacy-bundled-view/SKILL.md".into(),
                content: None,
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();
    store
        .table_put(
            &caller,
            &Skill {
                name: "ui-craft".into(),
                description: "custom user override".into(),
                source: "/tmp/custom/ui-craft/SKILL.md".into(),
                path: "/tmp/custom/ui-craft/SKILL.md".into(),
                content: Some("user override body".into()),
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();
    store
        .table_put(
            &caller,
            &Skill {
                name: "custom-user-skill".into(),
                description: "keep me".into(),
                source: "/tmp/custom/SKILL.md".into(),
                path: "/tmp/custom/SKILL.md".into(),
                content: Some("user body".into()),
                model_invocable: true,
                user_invocable: false,
            },
            None,
            true,
        )
        .unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db_path, store, srv);
    upsert_agent(&u.store, "lead", "lead", None, None, None);

    // Re-seeding an identical Store state via /api/store is idempotent (preserves row versions).
    let versions_before: Vec<(&str, u64)> = expected_skills
        .iter()
        .map(|(name, _, _)| {
            (
                *name,
                u.store
                    .table_get_versioned::<Skill>(*name)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{name} seeded in Store"))
                    .version,
            )
        })
        .collect();
    u.req(
        "POST",
        "/api/store",
        Some(&serde_json::json!({ "path": u.db.display().to_string() }).to_string()),
        200,
    )
    .await;
    let st = u.req("GET", "/api/state", None, 200).await;
    let skills = st["skills"].as_array().unwrap();
    for (name, _, _) in expected_skills {
        assert!(skills.iter().any(|s| s["name"] == name), "{name} missing from /api/state");
    }
    assert!(!skills.iter().any(|s| s["name"] == "legacy-bundled-view"));
    assert!(skills.iter().any(|s| s["name"] == "custom-user-skill"));
    let preserved_override = u.store.table_get::<Skill>("ui-craft").unwrap().unwrap();
    assert_eq!(preserved_override.source, "/tmp/custom/ui-craft/SKILL.md");
    assert_eq!(preserved_override.description, "custom user override");
    assert_eq!(preserved_override.content.as_deref(), Some("user override body"));
    for (name, v_before) in versions_before {
        let v_after = u
            .store
            .table_get_versioned::<Skill>(name)
            .unwrap()
            .unwrap_or_else(|| panic!("{name} still in Store"))
            .version;
        assert_eq!(v_before, v_after, "{name} seeding must be idempotent");
    }

    for (name, marker, _) in [
        ("create-layout", "plugins/workbench/ui/layouts/default.layout.json", ()),
        ("web-ui-design", "web-design-guidelines", ()),
        ("ui-animations", "emilkowalski/skills", ()),
        ("views", "validate_view.py", ()),
    ] {
        let path = format!("/api/skill_content?agent=lead&name={name}");
        let content = u.req("GET", &path, None, 200).await;
        assert_eq!(content["ok"], true);
        assert_eq!(content["source"], format!("bundled:ui/skills/{name}/SKILL.md"));
        assert!(content["content"].as_str().unwrap().contains(marker));
    }
    let override_content =
        u.req("GET", "/api/skill_content?agent=lead&name=ui-craft", None, 200).await;
    assert_eq!(override_content["ok"], true);
    assert_eq!(override_content["source"], "/tmp/custom/ui-craft/SKILL.md");
    assert_eq!(override_content["content"], "user override body");
    u.end().await;
}

#[tokio::test]
async fn bundled_ui_skill_turn_start_injects_body_instead_of_relative_read_file_hint() {
    let mock = Arc::new(MockModel::scripted(vec![reply_text("ok")]));
    let mut ctx = Context::with_model(mock.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    agent_test_common::attach_skills_oop_for_test(&mut ctx, None).await;
    ImpromptuUi::register_bundled_skills(&mut ctx);

    let captured_skills = Arc::new(Mutex::new(None::<SkillsState>));
    let cap_hook = Arc::clone(&captured_skills);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    ctx.on("td", ["turn.done"], move |inp, _app| {
        let tx = tx.clone();
        let cap_hook = Arc::clone(&cap_hook);
        if let Some(val) = inp.turn_state().plugin_state.get(SkillsState::KEY) {
            if let Ok(st) = serde_json::from_value::<SkillsState>(val.clone()) {
                *cap_hook.lock().unwrap() = Some(st);
            }
        }
        async move {
            let _ = tx.send(());
            Ok(Output::default())
        }
    });
    let rx_src = Arc::clone(&rx);
    ctx.source(move |sink, _| {
        let rx_src = Arc::clone(&rx_src);
        async move {
            sink.push(Event::new("external", json!({"source": "cli", "text": "use /ui-craft"})));
            rx_src.lock().await.recv().await.unwrap();
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    let skills_state = captured_skills.lock().unwrap().clone().expect("SkillsState present");
    let used: &SkillTurnUsage = skills_state
        .turn_usage
        .iter()
        .find(|u| u.name == "ui-craft")
        .expect("ui-craft matched on turn.start");
    assert_eq!(used.mode, "injected");
    assert_eq!(used.path, None);

    let reqs = mock.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let user_msg = reqs[0]
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(user_msg.contains("<skill_hint name=\"ui-craft\""), "missing skill_hint: {user_msg}");
    assert!(
        user_msg.contains("UI Craft: Static Layout, Typography, Color & Surfaces"),
        "expected injected ui-craft body in {user_msg}"
    );
    assert!(
        !user_msg.contains("Use read_file to read instructions on demand"),
        "must not emit relative read_file hint for embedded bundled skill: {user_msg}"
    );
}

