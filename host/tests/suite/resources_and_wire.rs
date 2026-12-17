use impromptu_host::{ContextTurnExt};
use super::*;

#[tokio::test] // allow_core_test
async fn extensions_typemap_isolation_and_context_access() {
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct StoreHandle(&'static str);
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct StateDir(&'static str);

    let mut ctx =
        crate::common::with_test_turn_driver(Context::with_model(Arc::new(crate::common::EchoModel)));
    assert!(ctx.extensions.get::<StoreHandle>().is_none());
    assert!(!ctx.extensions.contains::<StoreHandle>());

    assert!(ctx.extensions.insert(StoreHandle("primary")).is_none());
    assert!(ctx.extensions.insert(StateDir("/var/lib/imp")).is_none());
    assert!(ctx.extensions.contains::<StoreHandle>());
    assert_eq!(ctx.extensions.get::<StoreHandle>().as_deref(), Some(&StoreHandle("primary")));
    assert_eq!(ctx.extensions.get::<StateDir>().as_deref(), Some(&StateDir("/var/lib/imp")));

    let prev = ctx.extensions.insert(StoreHandle("secondary"));
    assert_eq!(prev.as_deref(), Some(&StoreHandle("primary")));
    assert_eq!(ctx.extensions.get::<StoreHandle>().as_deref(), Some(&StoreHandle("secondary")));

    // Clone shares existing extensions via Arc and uses CoW isolation on mutation.
    let mut child = ctx.clone();
    assert_eq!(child.extensions.get::<StoreHandle>().as_deref(), Some(&StoreHandle("secondary")));
    assert_eq!(
        child.extensions.remove::<StoreHandle>().as_deref(),
        Some(&StoreHandle("secondary"))
    );
    assert!(child.extensions.get::<StoreHandle>().is_none());
    assert_eq!(ctx.extensions.get::<StoreHandle>().as_deref(), Some(&StoreHandle("secondary")));

    // Callbacks and tools receive typed extensions through `inp.ctx().extensions`.
    let seen = Arc::new(Mutex::new(None));
    let seen_cb = seen.clone();
    ctx.on("ext_probe", ["turn.start"], move |inp, _| {
        let val = inp.ctx().and_then(|c| c.extensions.get::<StateDir>()).map(|s| s.0);
        *seen_cb.lock().unwrap() = val;
        async { Ok(Output::default()) }
    });
    ctx.source(|s, _| async move {
        s.push(ext("hi"));
    });
    tmo(3, ctx.run()).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), Some("/var/lib/imp"));
}

#[tokio::test] // allow_core_test
async fn plugin_trait_and_context_install_register_funcs_sources_and_extensions() {
    #[derive(Debug, PartialEq, Eq)]
    struct Tag(&'static str);

    struct Demo {
        label: &'static str,
        fail: bool,
    }
    impl Plugin for Demo {
        fn name(&self) -> &str {
            self.label
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            if self.fail {
                return Err(format!("{} refused", self.label));
            }
            let tag = self.label;
            ctx.extensions.insert(Tag(tag));
            ctx.on(tag, ["ping"], move |_, _| async move {
                Ok(Output::default().with_state_put(tag, json!(tag)))
            });
            ctx.on_emit("demo", |inp, _| async move {
                Ok(Output { emit: vec![Event::new("ping", inp.event.payload)], ..Default::default() })
            });
            ctx.source(|q, _| async move {
                q.push(Event::new("ping", json!({})));
                q.push(Event::new("shutdown", json!({})));
            });
            Ok(())
        }
    }

    let ok_plugin: &dyn Plugin = &Demo { label: "alpha", fail: false };
    assert_eq!(ok_plugin.name(), "alpha");
    let mut ctx = Context::default();
    ctx.enable_memory_state();
    ctx.install(ok_plugin).unwrap();
    assert_eq!(ctx.extensions.get::<Tag>().as_deref(), Some(&Tag("alpha")));

    let bad = Demo { label: "broken", fail: true };
    assert_eq!(ctx.install(&bad).err().as_deref(), Some("broken refused"));

    tmo(3, ctx.run()).await.unwrap();
    assert_eq!(ctx.plugin_state_get("alpha").as_ref(), Some(&json!("alpha")));
}

#[tokio::test] // allow_core_test
async fn tool_typed_null_safe_defaults_null_payload_and_rejects_bad_types() {
    use impromptu_host::{parse_null_default, DoorClass, FuncToolExt};

    #[derive(Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema)]
    struct ListArgs {
        limit: Option<u32>,
    }

    assert_eq!(parse_null_default::<ListArgs>(Value::Null).unwrap(), ListArgs::default());
    assert!(parse_null_default::<ListArgs>(json!({ "limit": "bad" })).is_err());

    let tool = Func::tool_typed_null_safe_with_door(
        "list_items",
        "List items",
        DoorClass::Read,
        |args: ListArgs, _| async move { Ok(Output::text(format!("{:?}", args.limit))) },
    );
    assert_eq!(tool.door(), DoorClass::Read);
    let out = tool.invoke(Input::new("list_items", Event::new("tool", Value::Null), 0), None).await.unwrap();
    assert_eq!(out.as_text(), Some("None"));
    let err = tool
        .invoke(Input::new("list_items", Event::new("tool", json!({"limit": "oops"})), 0), None)
        .await
        .unwrap_err();
    assert!(err.contains("Invalid arguments for 'list_items'"));
}

