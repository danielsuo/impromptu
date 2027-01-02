//! Integration tests for slim O(1) `ChannelPolicy` topic validation, channel CRUD round-trip,
//! `plugin.toml` contract parity (retired `goal_sync`/`goal_upsert`, opt-in `path_locks`), and
//! out-of-process `impromptu-swarm` startup + live config reload.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::plugin::HostContext;
use impromptu_store::{in_memory_store, Caller, CommitError, CommitOp, Handle, NodePutReq, Store};
use impromptu_swarm::channel_policy::parse_channel_scope;
use impromptu_swarm::{
    channel_create, channel_delete, channel_update, list_registered_user_channels, ChannelCreateReq, ChannelPolicy, ChannelPolicyError,
    ChannelUpdateReq, Swarm, CHANNEL_POLICY_NAME, SWARM_STORE_GROUPS, TAG_CHANNEL,
};
use impromptu_tasks::{create_task_in_store, TaskCreateReq};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn swarm_bin() -> PathBuf {
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()].into_iter().flatten() {
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let candidate = base.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
}

fn raw_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        }
    }
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml"))
        .expect("read packages/swarm/plugin.toml")
}

fn write_oop_plugin_dir(root: &Path) -> PathBuf {
    let bin = swarm_bin();
    let plug_dir = root.join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    assert!(rewritten.contains(&bin.display().to_string()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();
    plug_dir
}

fn write_oop_config(cfg_path: &Path, plug_dir: &Path, extra: &str) {
    std::fs::write(
        cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n\n{extra}\n",
            plug_dir.display()
        ),
    )
    .unwrap();
}

fn hooked_store(swarm: &Swarm) -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    st.install_hook_plugin(swarm).unwrap();
    st
}

#[test]
fn pure_o1_topic_validation_and_channel_node_alignment() {
    assert_eq!(parse_channel_scope("main"), Some("channel:main".into()));
    assert_eq!(parse_channel_scope("#Feature-1_a"), Some("channel:feature-1_a".into()));
    assert_eq!(parse_channel_scope("channel:imp::flywheel"), Some("channel:imp::flywheel".into()));
    assert_eq!(parse_channel_scope(""), None);
    assert_eq!(parse_channel_scope("channel:"), None);
    assert_eq!(parse_channel_scope("bad slug!"), None);
    assert_eq!(parse_channel_scope("imp:::bad"), None);

    let st = hooked_store(&Swarm::default());
    let owner = Caller::new("human:owner");
    let worker = Caller::new("agent:w1");

    // Valid topic scopes (user slug + namespaced `plugin::slug`) succeed for any caller and kind,
    // including tasks on `#general` (no human-vs-agent channel gating or `leads` ownership checks).
    let t = create_task_in_store(
        &st,
        &worker,
        TaskCreateReq {
            title: "Ship slim channel_policy".into(),
            channel: Some("general".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t.task.channel.as_deref(), Some("general"));

    st.node_put(
        &worker,
        NodePutReq {
            id: Some("msg-ns".into()),
            tags: vec!["message".into(), "channel:imp::flywheel".into()],
            body: json!({"body": "sweep ok", "channel": "imp::flywheel"}),
            expected_version: None,
        },
    )
    .unwrap();

    // Malformed `channel:*` tags, `body.channel`, and `channel:*` node IDs are vetoed in O(1).
    for (id, tags, body) in [
        ("bad-tag", vec!["message", "channel:bad.dot"], json!({"body": "x"})),
        ("bad-ns", vec!["message", "channel:imp::a::b"], json!({"body": "x"})),
        ("bad-body", vec!["message"], json!({"body": "x", "channel": "nope/slash"})),
        ("bad-type-untyped", vec!["custom"], json!({"channel": 42})),
        ("channel:BadUpper", vec![TAG_CHANNEL], json!({"name": "badupper"})),
        ("channel:ops", vec![TAG_CHANNEL, "channel:other"], json!({"name": "ops"})),
        ("channel:ops", vec![TAG_CHANNEL], json!({"name": "other"})),
    ] {
        let err = st
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: owner.principal.clone(),
                    body,
                }],
            )
            .unwrap_err();
        assert!(
            matches!(&err, CommitError::Vetoed { func, .. } if func == CHANNEL_POLICY_NAME),
            "case {id} expected channel_policy veto, got {err:?}"
        );
    }
    // Non-string `channel` on a typed `message` is rejected even earlier by `GraphSchemaRegistry`.
    let bad_msg_type = st
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("bad-type".into()),
                tags: vec!["message".into()],
                owner: owner.principal.clone(),
                body: json!({"body": "x", "channel": 42}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(&bad_msg_type, CommitError::Validation(msg) if msg.contains("field 'channel'")),
        "expected schema Validation error, got {bad_msg_type:?}"
    );

    // Malformed `AddTags` is also vetoed.
    let err = st
        .commit_as(
            &worker,
            &[],
            &[CommitOp::AddTags {
                id: "msg-ns".into(),
                tags: vec!["channel:not.valid".into()],
                actor: worker.principal.clone(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Vetoed { func, .. } if func == CHANNEL_POLICY_NAME));

    // Typed error check on direct `ChannelPolicy::check_commit`.
    let policy = ChannelPolicy::default();
    let mismatch = policy
        .check_commit(
            "agent:w1",
            &[CommitOp::PutNode {
                id: Some("channel:alpha".into()),
                tags: vec![TAG_CHANNEL.into(), "channel:beta".into()],
                owner: "agent:w1".into(),
                body: json!({"name": "alpha"}),
            }],
        )
        .unwrap_err();
    assert!(matches!(mismatch, ChannelPolicyError::MismatchedChannelTopic { .. }));
}

#[test]
fn channel_crud_legacy_read_compat_and_manifest_contract() {
    assert!(SWARM_STORE_GROUPS.contains(&CHANNEL_POLICY_NAME));
    assert!(!SWARM_STORE_GROUPS.contains(&"goal_sync"));
    assert!(serde_json::from_value::<ChannelPolicy>(json!({"unknown": true})).is_err());
    assert!(serde_json::from_value::<ChannelPolicy>(json!({"primary_lead": "agent:lead"})).is_err());

    let st = hooked_store(&Swarm::default());
    st.seed_owner("human:owner").unwrap();
    let owner = Caller::new("human:owner");
    impromptu_swarm::actor_upsert(
        &st,
        &owner,
        impromptu_swarm::ActorUpsertReq { id: Some("human:owner".into()), ..Default::default() },
    )
    .unwrap();

    // Channel create / update / list / delete round-trip.
    let created = channel_create(
        &st,
        &owner,
        ChannelCreateReq {
            name: "alpha".into(),
            description: Some("Alpha workstream".into()),
        },
    )
    .unwrap();
    assert_eq!(created.label, "alpha");
    assert_eq!(created.description, "Alpha workstream");

    let updated = channel_update(
        &st,
        &owner,
        "alpha",
        ChannelUpdateReq {
            name: None,
            description: Some("Updated description".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(updated.channel.description, "Updated description");

    // Legacy `channel` node carrying retired `channel_kind:human` remains readable.
    st.node_put(
        &owner,
        NodePutReq {
            id: Some("channel:legacy".into()),
            tags: vec![
                TAG_CHANNEL.into(),
                "user_channel".into(),
                "channel:legacy".into(),
                "channel-kind:human".into(),
            ],
            body: json!({"name": "legacy", "label": "legacy", "source": "user", "description": "old human channel", "kind": "human"}),
            expected_version: None,
        },
    )
    .unwrap();
    let names: Vec<String> =
        list_registered_user_channels(&st).unwrap().into_iter().map(|c| c.label).collect();
    assert!(names.contains(&"alpha".to_string()), "{names:?}");
    assert!(names.contains(&"legacy".to_string()), "{names:?}");

    let deleted = channel_delete(&st, &owner, "alpha").unwrap();
    assert_eq!(deleted.id, "alpha");

    // Manifest contract: retired `goal_sync` group, `goal_upsert` tool, and `trace.goal_nudge`
    // event are gone; `path_locks` is `default_enabled = false`; before-commit hooks stay <= 4.
    let manifest: Value = impromptu_core::pkg::runtime::parse_toml_str(&raw_plugin_toml()).unwrap();
    let groups = manifest["groups"].as_array().unwrap();
    assert!(!groups.iter().any(|g| g["name"] == "goal_sync"));
    let pl = groups.iter().find(|g| g["name"] == "path_locks").expect("path_locks group");
    assert_eq!(pl["default_enabled"], json!(false));
    let cp = groups.iter().find(|g| g["name"] == "channel_policy").expect("channel_policy group");
    assert!(cp.get("default_enabled").and_then(Value::as_bool).unwrap_or(true));
    assert!(
        cp.get("state_reads").is_none_or(|v| v == &json!([])),
        "pure O(1) channel_policy has zero state_reads: {cp:?}"
    );

    let mut before_hooks: Vec<&str> = groups
        .iter()
        .filter(|g| {
            g["on"]
                .as_array()
                .is_some_and(|on| on.iter().any(|h| h.as_str() == Some("store.commit.before")))
        })
        .filter_map(|g| g["name"].as_str())
        .collect();
    before_hooks.sort_unstable();
    assert_eq!(
        before_hooks,
        vec!["channel_policy", "path_locks", "review_gate"],
        "packages/swarm must keep zero extra store.commit.before hooks (path_locks opt-in)"
    );
    let ac = groups.iter().find(|g| g["name"] == "attention_cap").expect("attention_cap group");
    assert!(
        !ac["on"].as_array().unwrap().iter().any(|h| h.as_str() == Some("store.commit.before")),
        "attention_cap must not hook store.commit.before: {ac:?}"
    );

    let tools: Vec<&str> = manifest
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    assert!(!tools.contains(&"goal_upsert"));
    let emits = manifest["lifecycle_emits"].as_array().unwrap();
    assert!(!emits.iter().any(|e| e == "trace.goal_nudge"));
    let emit_allow: Vec<&str> = manifest["capabilities"]["emit_allow"]
        .as_array()
        .expect("capabilities.emit_allow")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(!emit_allow.contains(&"trace.goal_nudge"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_impromptu_swarm_startup_disable_and_live_reload_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = write_oop_plugin_dir(dir.path());
    let cfg_path = dir.path().join("config.toml");

    // 1. Disabled at startup: malformed topic passes, while `review_gate` stays active.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = false");
    let st = in_memory_store();
    configure_swarm_store(&st);
    let hooks = st.hooks().expect("StoreHooks");
    assert_eq!(
        hooks.load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default()).await.unwrap(),
        1
    );
    let w1 = Caller::new("agent:w1");
    st.node_put(
        &w1,
        NodePutReq {
            id: Some("t-off".into()),
            tags: vec!["task".into(), "status:in_review".into(), "channel:bad.dot".into()],
            body: json!({"title": "allowed while disabled", "required_approvals": 1}),
            expected_version: None,
        },
    )
    .unwrap();
    assert!(st.edge_put_kind(&w1, "agent:w1", &Handle::Node("t-off".into()), "approves").is_err());

    // 2. Live-enable `channel_policy` via reload: malformed topic is now vetoed, valid topic passes.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = true");
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);
    assert!(st
        .node_put(
            &w1,
            NodePutReq {
                id: Some("m-bad".into()),
                tags: vec!["message".into(), "channel:bad.dot".into()],
                body: json!({"body": "blocked"}),
                expected_version: None,
            },
        )
        .is_err());
    st.node_put(
        &w1,
        NodePutReq {
            id: Some("m-ok".into()),
            tags: vec!["message".into(), "channel:impromptu".into()],
            body: json!({"body": "ok", "channel": "impromptu"}),
            expected_version: None,
        },
    )
    .unwrap();
    drop(st);
}
