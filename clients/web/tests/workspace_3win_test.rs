use crate::common::{json, Value};
use agent_test_common::{reply_text, MockModel};
use impromptu_core::{Context, Event, Output};
use impromptu_skills::{BundledSkills, SkillTurnUsage, SkillsState};
use impromptu_turn::{ContextTurnExt, InputTurnExt};
use impromptu_ui::Ui as ImpromptuUi;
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

    let expected_skills: [(&str, &str, Option<&str>); 1] = [(
        "construct-view",
        "Construct View: Declarative Views, Store Lifecycle & Live `ui_construct`",
        None,
    )];
    assert_eq!(bundled.skills.len(), expected_skills.len());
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

    // Disk-only `design-ui` preserves the Apache-2.0 AND MIT license & upstream attributions
    // migrated from the retired `web-ui-design`, `ui-craft`, and `ui-animations` skills.
    let design_ui_path = std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .map(std::path::PathBuf::from)
        .map(|p| p.join("skills/design-ui/SKILL.md"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/design-ui/SKILL.md")
        });
    let design_ui_raw = std::fs::read_to_string(&design_ui_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", design_ui_path.display()));
    let design_ui =
        impromptu_skills::parse_skill_markdown("clients/web/skills/design-ui/SKILL.md", &design_ui_raw)
            .expect("parse design-ui/SKILL.md");
    assert_eq!(design_ui.license.as_deref(), Some("Apache-2.0 AND MIT"));
    for attr in [
        "anthropics/skills",
        "vercel-labs/web-interface-guidelines",
        "pbakaus/impeccable",
        "Dammyjay93/interface-design",
        "jakubkrehel/make-interfaces-feel-better",
        "emilkowalski/skills",
    ] {
        assert!(design_ui_raw.contains(attr), "design-ui missing attribution '{attr}'");
    }


    // Re-registering bundled UI skills is strictly idempotent.
    ImpromptuUi::register_bundled_skills(&mut ctx);
    let again: BundledSkills = serde_json::from_value(
        ctx.turn_state().plugin_state.get(BundledSkills::KEY).cloned().unwrap(),
    )
    .unwrap();
    assert_eq!(again.skills.len(), 1);
    assert_eq!(again.skills[0].name, "construct-view");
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
            sink.push(Event::new("external", json!({"source": "cli", "text": "use /construct-view"})));
            rx_src.lock().await.recv().await.unwrap();
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    let skills_state = captured_skills.lock().unwrap().clone().expect("SkillsState present");
    let used: &SkillTurnUsage = skills_state
        .turn_usage
        .iter()
        .find(|u| u.name == "construct-view")
        .expect("construct-view matched on turn.start");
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
    assert!(
        user_msg.contains("<skill_hint name=\"construct-view\""),
        "missing skill_hint: {user_msg}"
    );
    assert!(
        user_msg.contains("Construct View: Declarative Views, Store Lifecycle & Live `ui_construct`"),
        "expected injected construct-view body in {user_msg}"
    );
    assert!(
        !user_msg.contains("Use read_file to read instructions on demand"),
        "must not emit relative read_file hint for embedded bundled skill: {user_msg}"
    );
}

