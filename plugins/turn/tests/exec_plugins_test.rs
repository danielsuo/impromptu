use impromptu_core::plugin::load_plugins_from_config;
use impromptu_core::{Context, Event, EventQueue, Output};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{ContextTurnExt, OutputTurnExt};
use serde_json::{json, Value};
use tempfile::TempDir;

fn push_external_event(
    sink: &EventQueue,
    allowed_kinds: &[String],
    ev: Event,
) -> Result<(), String> {
    let kind = ev.kind.trim();
    if kind.is_empty() {
        return Err("external event 'kind' must not be empty".into());
    }
    if !allowed_kinds.is_empty() && !allowed_kinds.iter().any(|k| k == "*" || k == kind) {
        return Err(format!("external event kind '{kind}' is not allowed"));
    }
    sink.push(ev);
    Ok(())
}

#[tokio::test]
async fn skip_spawn_and_external_ingress_unit() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/rep");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("rep.sh"), "#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(
        pdir.join("plugin.toml"),
        "name = \"rep\"\ncmd = [\"/bin/sh\", \"rep.sh\"]\nhandshake = false\n",
    )
    .unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, format!("[plugins]\npaths = [\"{}\"]\n", pdir.display())).unwrap();

    let specs = load_plugins_from_config(Some(&cfg)).unwrap();
    let mut oop_skip = ExecPlugins::from_specs(specs).with_skip_spawn(true);
    oop_skip.prepare().await.unwrap();
    assert!(!oop_skip.has_persistent_children());

    let mut ctx = Context::default();
    ctx.enable_memory_state();
    ctx.on("seen", ["external"], |i, _| async move {
        Ok(OutputTurnExt::with_plugin_state(Output::default(), "seen", &i.event.payload["text"]))
    });
    ctx.source(|q, _| async move {
        assert!(push_external_event(&q, &["external".into()], Event::new("steer", json!({})))
            .is_err());
        push_external_event(
            &q,
            &["external".into()],
            Event::new("external", json!({"text": "ok-ext"})),
        )
        .unwrap();
        q.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();
    assert_eq!(ContextTurnExt::plugin_state_get(&ctx, "seen"), Some(json!("ok-ext")));
}
