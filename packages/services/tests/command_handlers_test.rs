use impromptu_core::state::{
    ColSpec, ColType, CommandContext, CommandHandlerRegistry, CommitError, CommitMeta,
    CommitResult, DefaultCommandHandlerRegistry, Node, OpCompletion, OpReserveResult,
    OpStatusRecord, Precondition, SqlVal, StoreBackend, StoreEvent, StoreEventKind, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema, TableSpec, E_APPROVAL_REQUIRED,
    E_HANDLER_FAILED, E_INVALID_COMMAND, POLICY_RBAC, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_store::policy::{
    approval_vote_node_id, ApprovalVerdict, ApprovalVoteBody, STORE_META_NODE_ID,
};
use impromptu_store::{
    register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, StoreCommandLeaseBackend,
};
#[path = "support/spec.rs"]
mod test_spec;

use impromptu_core::plugin::manifest::{SetupAuthDecl, SetupBinaryDecl, SetupRecipe};
use impromptu_core::plugin::PluginSpec;

fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<PluginSpec, String> {
    test_spec::load_spec_with_grant(path, cfg_path, false)
}
use impromptu_services::plugin_bridge::upsert_plugin_spec;
use impromptu_services::plugin_setup::{
    AuthProbeOutcome, BinaryProbeOutcome, RawRecipeOutput, RecipeExecutor, SetupProbe,
};
use impromptu_services::secrets::{
    seal_host_envelope, HostSealPublicKey, SecretStore, SetSecretOptions,
    E_SEALED_ENVELOPE_INVALID, E_SEALED_FORBIDDEN, HOST_SEAL_KEY_NODE_ID,
    HOST_SEAL_KEY_WRITER_PRINCIPAL,
};
use impromptu_services::{
    plugin_setup_node_id, register_services_command_handlers, PluginCommandRuntime,
    OP_PLUGIN_DELETE, OP_PLUGIN_GROUP_CONFIG, OP_PLUGIN_GROUP_TOGGLE, OP_PLUGIN_RESTART,
    OP_PLUGIN_SETUP_AUTH, OP_PLUGIN_SETUP_AUTH_CANCEL, OP_PLUGIN_SETUP_INSTALL,
    OP_PLUGIN_SETUP_UNINSTALL, OP_PLUGIN_SETUP_VERIFY, OP_PLUGIN_TOGGLE,
    OP_SETUP_AUTH_CALLBACK_SEALED, OP_SETUP_AUTH_STATUS, OP_SETUP_LIST, OP_SETUP_MODELS,
    OP_SETUP_SECRET_DELETE, OP_SETUP_SECRET_SET_SEALED, OP_SETUP_TOGGLE_PLUGIN,
    PLUGIN_SETUP_NODE_TAG,
};
use impromptu_store::{sha256_hex_json, Caller, CommitOp, Handle, MemoryBackend, NodeQuery, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct FakeProbe {
    os: &'static str,
    bins: Mutex<BTreeMap<String, BinaryProbeOutcome>>,
    auth: Mutex<AuthProbeOutcome>,
    host_tools: BTreeSet<String>,
}

impl FakeProbe {
    fn new(os: &'static str, present: bool, auth_ok: bool) -> Self {
        let mut bins = BTreeMap::new();
        if present {
            bins.insert(
                "demo-cli".to_string(),
                BinaryProbeOutcome::Found {
                    path: "/usr/local/bin/demo-cli".into(),
                    version_output: "demo-cli 1.0.0".into(),
                },
            );
        }
        let auth = if auth_ok {
            AuthProbeOutcome::Authenticated {
                detail: Some("ok".into()),
            }
        } else {
            AuthProbeOutcome::Unauthenticated { detail: None }
        };
        Self {
            os,
            bins: Mutex::new(bins),
            auth: Mutex::new(auth),
            host_tools: ["npm", "brew", "curl", "echo"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        }
    }
}

impl SetupProbe for FakeProbe {
    fn target_os(&self) -> &'static str {
        self.os
    }

    fn has_binary(&self, binary: &str) -> bool {
        self.host_tools.contains(binary)
    }

    fn probe_binary(
        &self,
        decl: &SetupBinaryDecl,
        _override_path: Option<&str>,
    ) -> BinaryProbeOutcome {
        self.bins
            .lock()
            .unwrap()
            .get(decl.effective_binary())
            .cloned()
            .unwrap_or(BinaryProbeOutcome::Missing)
    }

    fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
        self.auth.lock().unwrap().clone()
    }
}

struct FakeExec;

impl RecipeExecutor for FakeExec {
    fn execute(
        &self,
        _recipe: &SetupRecipe,
        _timeout: Duration,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<RawRecipeOutput, String>> + Send + '_>>
    {
        Box::pin(async move {
            Ok(RawRecipeOutput {
                exit_code: 0,
                stdout: "ok".into(),
                stderr: String::new(),
            })
        })
    }
}

fn demo_spec(root: &Path) -> PluginSpec {
    let dir = root.join("demo");
    fs::create_dir_all(&dir).expect("mkdir plugin");
    fs::write(
        dir.join("plugin.toml"),
        r#"
name = "demo"
version = "1.0.0"
description = "Demo plugin"

[contracts]
model_provider = 1

[config_schema]
type = "object"
additionalProperties = false
[config_schema.properties.mode]
type = "string"
[config_schema.properties.api_key]
type = "string"

[[setup.requires_binaries]]
name = "Demo CLI"
binary = "demo-cli"

[[setup.requires_binaries.install.linux]]
id = "shell-install"
label = "Install demo-cli"
cmd = ["echo", "install"]
requires_bin = "echo"

[[setup.requires_binaries.uninstall.linux]]
id = "shell-install"
label = "Uninstall demo-cli"
cmd = ["echo", "uninstall"]
requires_bin = "echo"

[[setup.secrets]]
key = "DEMO_API_TOKEN"
description = "Demo API key"

[setup.auth]
label = "Demo account or API key"
probe_cmd = ["demo-cli", "status"]
device_login_cmd = ["sleep", "5"]
satisfies_secrets = ["DEMO_API_TOKEN"]
"#,
    )
    .expect("write plugin.toml");
    load_spec_from_path(&dir, None).expect("parse plugin.toml")
}

fn queue_two_way(store: &Store, caller: &Caller, cmd_id: &str, op: &str, params: Value) {
    store
        .commit_as(
            caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(cmd_id.into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "op": op,
                        "door": "two_way",
                        "params": params,
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: cmd_id.into(),
                    dst: Handle::parse("agent:worker-svc").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue two_way");
}

fn queue_one_way(
    store: &Store,
    cmd_owner: &Caller,
    cmd_id: &str,
    op: &str,
    params: &Value,
    approval: Option<(&str, &str, &str)>,
) {
    let human = Caller::new("human:alice");
    let mut approval_json = Value::Null;
    if let Some((appr_op, appr_sha, appr_ref)) = approval {
        if appr_ref.starts_with("approval:") || appr_ref.starts_with("inbox:") {
            store
                .commit_as(
                    &human,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(appr_ref.into()),
                        tags: vec!["approval".into(), "status:approved".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "kind": "command_approval",
                            "status": "approved",
                            "command_id": cmd_id,
                            "op": appr_op,
                            "params_sha256": appr_sha,
                            "decided_by": "human:alice",
                        }),
                    }],
                )
                .expect("create approval");
        }
        approval_json = json!({
            "approved_by": "human:alice",
            "approval_ref": appr_ref,
        });
    }
    let mut body = json!({
        "op": op,
        "door": "one_way",
        "params": params,
        "created_at_ms": store.now_ms(),
    });
    if !approval_json.is_null() {
        body["approval"] = approval_json;
    }
    store
        .commit_as(
            cmd_owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(cmd_id.into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: cmd_owner.principal.clone(),
                    body,
                },
                CommitOp::PutEdge {
                    actor: cmd_owner.principal.clone(),
                    src: cmd_id.into(),
                    dst: Handle::parse("agent:worker-svc").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue one_way");
}

#[tokio::test]
async fn services_commands_via_real_command_executor_and_security_gates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[plugins.demo]\nenabled = true\n").expect("write config");

    let secret_store = Arc::new(SecretStore::vault_only(tmp.path().join("state")));
    let secret_literal = "example-test-value-987654321";
    secret_store
        .set_secret(
            "DEMO_API_TOKEN",
            secret_literal,
            SetSecretOptions::for_plugin("demo"),
        )
        .expect("set secret");

    let spec = demo_spec(tmp.path());
    let rt = Arc::new(
        PluginCommandRuntime::default()
            .with_config_path(Some(cfg_path.clone()))
            .with_secret_store(Arc::clone(&secret_store))
            .with_probe(Arc::new(FakeProbe::new("linux", true, true)))
            .with_executor(Arc::new(FakeExec))
            .with_plugins_override(vec![(spec.clone(), true)]),
    );

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::clone(&rt)).expect("register");

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner("human:alice").unwrap();
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("agent schemas");
    let human = Caller::new("human:alice");
    upsert_plugin_spec(&store, &human, &spec, "external").expect("register plugin");

    let backend = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        "agent:worker-svc",
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "worker-svc",
            "agent:worker-svc",
            Some("worker".into()),
            "boot-svc",
        ),
        backend,
        Arc::new(reg),
    );
    let stop = CancellationToken::new();
    let peer = Caller::new("agent:peer");

    // 1. OneWay `plugin.setup.install`: unapproved fails, bad sha fails, deleted approval fails,
    //    both human-owned+approval:* and agent-owned+approval:* succeed through real CommandExecutor!
    let install_params = json!({ "plugin": "demo", "binary": "demo-cli" });
    queue_one_way(
        &store,
        &peer,
        "cmd:i0",
        OP_PLUGIN_SETUP_INSTALL,
        &install_params,
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:i0", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_one_way(
        &store,
        &peer,
        "cmd:i-bad",
        OP_PLUGIN_SETUP_INSTALL,
        &install_params,
        Some((
            OP_PLUGIN_SETUP_INSTALL,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "approval:cmd:i-bad",
        )),
    );
    assert!(matches!(
        exec.process_command("cmd:i-bad", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    let good_install_sha = sha256_hex_json(&install_params);
    queue_one_way(
        &store,
        &human,
        "cmd:i-human-ok",
        OP_PLUGIN_SETUP_INSTALL,
        &install_params,
        Some((
            OP_PLUGIN_SETUP_INSTALL,
            &good_install_sha,
            "approval:cmd:i-human-ok",
        )),
    );
    assert!(matches!(
        exec.process_command("cmd:i-human-ok", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let installed = &store.node_get("cmd:i-human-ok").unwrap().unwrap().body["result"];
    assert_eq!(installed["action"], json!("install"));
    assert_eq!(installed["executed"], json!(true));
    assert_eq!(installed["exit_code"], json!(0));

    // 2. TwoWay `plugin.setup.verify` runs cleanly and leaks zero plaintext secrets in Store nodes.
    queue_two_way(
        &store,
        &human,
        "cmd:verify",
        OP_PLUGIN_SETUP_VERIFY,
        json!({ "plugin": "demo" }),
    );
    assert!(matches!(
        exec.process_command("cmd:verify", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let verified = &store.node_get("cmd:verify").unwrap().unwrap().body["result"];
    assert_eq!(verified["plugin"], json!("demo"));
    for n in store.node_query(NodeQuery::default()).expect("nodes") {
        assert!(!n.body.to_string().contains(secret_literal));
    }

    // 3. `plugin.setup.auth` & `plugin.setup.auth.cancel` are reversible `DoorClass::TwoWay`
    //    (no pinned OneWay approval node), still restricted to active human Owner provenance.
    let auth_params = json!({ "plugin": "demo", "action": "device_login" });
    queue_two_way(&store, &peer, "cmd:a0", OP_PLUGIN_SETUP_AUTH, auth_params.clone());
    assert!(matches!(
        exec.process_command("cmd:a0", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_two_way(&store, &human, "cmd:a-ok", OP_PLUGIN_SETUP_AUTH, auth_params);
    assert!(matches!(
        exec.process_command("cmd:a-ok", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    let cancel_params = json!({ "plugin": "demo" });
    queue_two_way(
        &store,
        &peer,
        "cmd:ac-peer",
        OP_PLUGIN_SETUP_AUTH_CANCEL,
        cancel_params.clone(),
    );
    assert!(matches!(
        exec.process_command("cmd:ac-peer", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));
    queue_two_way(
        &store,
        &human,
        "cmd:ac-ok",
        OP_PLUGIN_SETUP_AUTH_CANCEL,
        cancel_params,
    );
    match exec.process_command("cmd:ac-ok", &stop).await.unwrap() {
        CommandProcessOutcome::Executed { .. } => {}
        CommandProcessOutcome::Failed { code, .. } => assert_eq!(code, E_INVALID_COMMAND),
        other => panic!("unexpected outcome: {other:?}"),
    }

    // 4. OneWay `plugin.setup.uninstall` with agent-owned command + pinned approval node.
    let un_params = json!({ "plugin": "demo", "binary": "demo-cli" });
    let un_sha = sha256_hex_json(&un_params);
    queue_one_way(
        &store,
        &peer,
        "cmd:un-agent-ok",
        OP_PLUGIN_SETUP_UNINSTALL,
        &un_params,
        Some((
            OP_PLUGIN_SETUP_UNINSTALL,
            &un_sha,
            "approval:cmd:un-agent-ok",
        )),
    );
    assert!(matches!(
        exec.process_command("cmd:un-agent-ok", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    // 5. Peer agent cannot invoke mutating `TwoWay` host commands (`plugin.group.toggle`, `plugin.group.config`, `plugin.toggle`, `plugin.restart`).
    queue_two_way(
        &store,
        &peer,
        "cmd:peer-gt",
        OP_PLUGIN_GROUP_TOGGLE,
        json!({ "group": "demo", "enabled": false }),
    );
    assert!(matches!(
        exec.process_command("cmd:peer-gt", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_two_way(
        &store,
        &peer,
        "cmd:peer-gc",
        OP_PLUGIN_GROUP_CONFIG,
        json!({ "group": "demo", "config": { "mode": "fast" } }),
    );
    assert!(matches!(
        exec.process_command("cmd:peer-gc", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_two_way(
        &store,
        &peer,
        "cmd:peer-pt",
        OP_PLUGIN_TOGGLE,
        json!({ "plugin": "demo", "enabled": false }),
    );
    assert!(matches!(
        exec.process_command("cmd:peer-pt", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_two_way(
        &store,
        &peer,
        "cmd:peer-pr",
        OP_PLUGIN_RESTART,
        json!({ "plugin": "demo" }),
    );
    assert!(matches!(
        exec.process_command("cmd:peer-pr", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 6. Human-owned `plugin.group.toggle` (dry_run + apply) and `plugin.group.config` (rejecting secrets + unknown fields).
    queue_two_way(
        &store,
        &human,
        "cmd:gt-dry",
        OP_PLUGIN_GROUP_TOGGLE,
        json!({ "group": "demo", "enabled": false, "dry_run": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:gt-dry", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:gt-apply",
        OP_PLUGIN_GROUP_TOGGLE,
        json!({ "group": "demo", "enabled": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:gt-apply", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:gc-secret",
        OP_PLUGIN_GROUP_CONFIG,
        json!({ "group": "demo", "config": { "api_key": "never-store-this" } }),
    );
    assert!(matches!(
        exec.process_command("cmd:gc-secret", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:gc-declared-secret",
        OP_PLUGIN_GROUP_CONFIG,
        json!({ "group": "demo", "config": { "DEMO_API_TOKEN": "raw-token" } }),
    );
    assert!(matches!(
        exec.process_command("cmd:gc-declared-secret", &stop)
            .await
            .unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:gc-bad",
        OP_PLUGIN_GROUP_CONFIG,
        json!({ "group": "demo", "config": { "unknown_field": 123 } }),
    );
    assert!(matches!(
        exec.process_command("cmd:gc-bad", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:gc-ok",
        OP_PLUGIN_GROUP_CONFIG,
        json!({ "group": "demo", "config": { "mode": "fast" } }),
    );
    assert!(matches!(
        exec.process_command("cmd:gc-ok", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let ok_cfg = &store.node_get("cmd:gc-ok").unwrap().unwrap().body["result"];
    assert_eq!(ok_cfg["ok"], json!(true));
    assert_eq!(ok_cfg["config"]["mode"], json!("fast"));

    // 7. Human-owned `plugin.toggle`, `plugin.restart`, and pinned OneWay `plugin.delete`.
    queue_two_way(
        &store,
        &human,
        "cmd:pt0",
        OP_PLUGIN_TOGGLE,
        json!({ "plugin": "demo", "enabled": false }),
    );
    assert!(matches!(
        exec.process_command("cmd:pt0", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(
        store.node_get("cmd:pt0").unwrap().unwrap().body["result"]["plugin"]["enabled"],
        json!(false)
    );

    queue_two_way(
        &store,
        &human,
        "cmd:pr0",
        OP_PLUGIN_RESTART,
        json!({ "plugin": "demo" }),
    );
    assert!(matches!(
        exec.process_command("cmd:pr0", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_HANDLER_FAILED
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:pt1",
        OP_PLUGIN_TOGGLE,
        json!({ "plugin": "demo", "enabled": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:pt1", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    queue_two_way(
        &store,
        &human,
        "cmd:pr1",
        OP_PLUGIN_RESTART,
        json!({ "plugin": "demo" }),
    );
    assert!(matches!(
        exec.process_command("cmd:pr1", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    let del_params = json!({ "plugin": "demo" });
    queue_one_way(&store, &peer, "cmd:del0", OP_PLUGIN_DELETE, &del_params, None);
    assert!(matches!(
        exec.process_command("cmd:del0", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    let del_sha = sha256_hex_json(&del_params);
    queue_one_way(
        &store,
        &human,
        "cmd:del-ok",
        OP_PLUGIN_DELETE,
        &del_params,
        Some((OP_PLUGIN_DELETE, &del_sha, "approval:cmd:del-ok")),
    );
    assert!(matches!(
        exec.process_command("cmd:del-ok", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let deleted = &store.node_get("cmd:del-ok").unwrap().unwrap().body["result"];
    assert_eq!(deleted["ok"], json!(true));
    assert_eq!(deleted["removed"], json!("demo"));

    // Inline human-owned OneWay (without approval:* node) also works at version=3 under real CommandExecutor!
    let verify_install_params = json!({ "plugin": "demo", "binary": "demo-cli" });
    queue_one_way(
        &store,
        &human,
        "cmd:inline-install",
        OP_PLUGIN_SETUP_INSTALL,
        &verify_install_params,
        Some((OP_PLUGIN_SETUP_INSTALL, "", "inline-confirmed")),
    );
    assert!(matches!(
        exec.process_command("cmd:inline-install", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
}

#[derive(Clone)]
enum NodeOverride {
    Node(Node),
    Err(String),
}

#[derive(Clone)]
enum EventsOverride {
    Err(String),
    Replace(Vec<StoreEvent>),
    StripBody,
    OmitBody,
    NonAdvancingSeq,
    OverflowPages,
}

struct OverlayBackend {
    inner: MemoryBackend,
    node_overrides: Mutex<BTreeMap<String, NodeOverride>>,
    events_overrides: Mutex<BTreeMap<String, EventsOverride>>,
    fail_store_members: Mutex<Option<String>>,
    event_query_calls: Mutex<usize>,
    node_get_calls: Mutex<BTreeMap<String, usize>>,
}

impl OverlayBackend {
    fn new() -> Self {
        Self {
            inner: MemoryBackend::new(),
            node_overrides: Mutex::new(BTreeMap::new()),
            events_overrides: Mutex::new(BTreeMap::new()),
            fail_store_members: Mutex::new(None),
            event_query_calls: Mutex::new(0),
            node_get_calls: Mutex::new(BTreeMap::new()),
        }
    }

    fn set_node_override(&self, id: &str, ov: NodeOverride) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(id.to_string(), ov);
    }

    fn clear_node_override(&self, id: &str) {
        self.node_overrides.lock().unwrap().remove(id);
    }

    fn set_events_override(&self, target: &str, ov: EventsOverride) {
        self.events_overrides
            .lock()
            .unwrap()
            .insert(target.to_string(), ov);
    }

    fn clear_events_override(&self, target: &str) {
        self.events_overrides.lock().unwrap().remove(target);
    }

    fn set_fail_store_members(&self, err: Option<&str>) {
        *self.fail_store_members.lock().unwrap() = err.map(str::to_string);
    }

    fn reset_event_query_calls(&self) {
        *self.event_query_calls.lock().unwrap() = 0;
    }

    fn event_query_calls(&self) -> usize {
        *self.event_query_calls.lock().unwrap()
    }

    fn reset_node_get_calls(&self) {
        self.node_get_calls.lock().unwrap().clear();
    }

    fn node_get_calls(&self, id: &str) -> usize {
        self.node_get_calls.lock().unwrap().get(id).copied().unwrap_or(0)
    }

    fn ensure_members(&self) {
        self.inner
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                    ColSpec::new("joined_at_ms", ColType::Int),
                    ColSpec::new("updated_at_ms", ColType::Int),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .expect("ensure store_members");
    }

    fn seed_member(&self, principal: &str, role: &str, status: &str) {
        self.ensure_members();
        self.inner
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .expect("seed store_members row");
    }

    fn set_multi_user_meta(&self) {
        self.inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["meta".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "tenancy": "multi_user" }),
                }],
            )
            .expect("seed store:meta");
    }

    fn seed_actor_node(&self, principal: &str, tags: &[&str]) {
        self.inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(principal.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .expect("seed actor node");
    }
}

impl StoreBackend for OverlayBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_with_meta(caller, preconditions, ops, meta)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_as_caller(caller, preconditions, ops, delegated_tags)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.inner
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.inner
            .reserve_op(caller, client_op_id, boot_id, request_hash)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        self.inner.renew_op(caller, client_op_id, boot_id)
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.inner
            .complete_op(caller, client_op_id, boot_id, completion)
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        self.inner.fail_op_unknown(caller, client_op_id, boot_id)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        self.inner.op_status(caller, client_op_id, current_boot_id)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            *self
                .node_get_calls
                .lock()
                .unwrap()
                .entry(id.clone())
                .or_insert(0) += 1;
            if let Some(ov) = self.node_overrides.lock().unwrap().get(id).cloned() {
                return match ov {
                    NodeOverride::Node(n) => Ok(StoreReadResult::Node(Some(n))),
                    NodeOverride::Err(e) => Err(e),
                };
            }
        }
        if let StoreRead::EventsQuery { ref query } = req {
            let target = query
                .any_of
                .first()
                .and_then(|f| f.targets.first())
                .cloned();
            if let Some(ref t) = target {
                *self.event_query_calls.lock().unwrap() += 1;
                if let Some(ov) = self.events_overrides.lock().unwrap().get(t).cloned() {
                    let lim = query.limit.unwrap_or(500);
                    return match ov {
                        EventsOverride::Err(e) => Err(e),
                        EventsOverride::Replace(evs) => Ok(StoreReadResult::Events(
                            evs.into_iter()
                                .filter(|e| e.seq > query.since_seq)
                                .take(lim)
                                .collect(),
                        )),
                        EventsOverride::StripBody | EventsOverride::OmitBody => {
                            let omit = matches!(ov, EventsOverride::OmitBody);
                            let mut res = self.inner.read(req)?;
                            if let StoreReadResult::Events(ref mut evs) = res {
                                for ev in evs {
                                    if ev.kind == StoreEventKind::NodePut.as_str() {
                                        if let Some(obj) = ev.payload.as_object_mut() {
                                            obj.remove("body");
                                            if omit {
                                                obj.insert("body_omitted".into(), json!(true));
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(res)
                        }
                        EventsOverride::NonAdvancingSeq => {
                            let since_seq = query.since_seq;
                            let mut res = self.inner.read(req)?;
                            if let StoreReadResult::Events(ref mut evs) = res {
                                for ev in evs {
                                    ev.seq = since_seq;
                                }
                            }
                            Ok(res)
                        }
                        EventsOverride::OverflowPages => {
                            let since_seq = query.since_seq;
                            let mut page = Vec::with_capacity(lim);
                            if since_seq == 0 {
                                if let StoreReadResult::Events(real) = self.inner.read(req)? {
                                    page.extend(real.into_iter().take(lim));
                                }
                            }
                            let mut next_seq = page
                                .last()
                                .map_or(since_seq, |e| e.seq)
                                .saturating_add(1);
                            while page.len() < lim {
                                page.push(StoreEvent {
                                    seq: next_seq,
                                    kind: "test.note".into(),
                                    actor: "human:alice".into(),
                                    target: t.clone(),
                                    payload: json!({}),
                                    created_at: 1,
                                    client_op_id: None,
                                });
                                next_seq += 1;
                            }
                            Ok(StoreReadResult::Events(page))
                        }
                    };
                }
            }
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if spec.name == "store_members" {
            if let Some(err) = self.fail_store_members.lock().unwrap().clone() {
                return Err(err);
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

fn raw_actor_node(id: &str, tags: &[&str], deleted: bool) -> Node {
    Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    }
}

struct SvcHarness {
    _tmp: tempfile::TempDir,
    cfg_path: std::path::PathBuf,
    spec: PluginSpec,
    overlay: Arc<OverlayBackend>,
    store: Store,
    reg: Arc<DefaultCommandHandlerRegistry>,
    exec: CommandExecutor,
    stop: CancellationToken,
}

impl SvcHarness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("config.toml");
        fs::write(&cfg_path, "[plugins.demo]\nenabled = true\n").expect("write config");
        let secret_store = Arc::new(SecretStore::vault_only(tmp.path().join("state")));
        let spec = demo_spec(tmp.path());
        let rt = Arc::new(
            PluginCommandRuntime::default()
                .with_config_path(Some(cfg_path.clone()))
                .with_secret_store(secret_store)
                .with_probe(Arc::new(FakeProbe::new("linux", true, true)))
                .with_executor(Arc::new(FakeExec))
                .with_plugins_override(vec![(spec.clone(), true)]),
        );
        let mut reg = DefaultCommandHandlerRegistry::new();
        register_services_command_handlers(&mut reg, rt).expect("register");
        let reg = Arc::new(reg);
        let overlay = Arc::new(OverlayBackend::new());
        let store = Store::from_backend(Arc::clone(&overlay) as Arc<dyn StoreBackend>);
        store
            .register_graph_schemas(register_agent_command_graph_schema)
            .expect("agent schemas");
        upsert_plugin_spec(&store, &Caller::store(), &spec, "external")
            .expect("register plugin");
        let lease_backend = Arc::new(StoreCommandLeaseBackend::new(
            store.clone(),
            "agent:worker-svc",
        ));
        let exec = CommandExecutor::new(
            CommandExecutorConfig::new(
                "default",
                "worker-svc",
                "agent:worker-svc",
                Some("worker".into()),
                "boot-svc",
            ),
            lease_backend,
            Arc::clone(&reg) as Arc<dyn CommandHandlerRegistry>,
        );
        Self {
            _tmp: tmp,
            cfg_path,
            spec,
            overlay,
            store,
            reg,
            exec,
            stop: CancellationToken::new(),
        }
    }

    fn direct_ctx(&self, cmd_id: &str, op: &str, door: DoorClass) -> CommandContext {
        CommandContext {
            store_id: "default".into(),
            store: self.store.backend().clone(),
            agent_id: None,
            agent_name: "worker-svc".into(),
            agent_principal: "agent:worker-svc".into(),
            role: Some("worker".into()),
            boot_id: "boot-svc".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms: self.store.now_ms(),
        }
    }

    fn raw_queue(&self, owner: &str, cmd_id: &str, body: Value) {
        self.overlay
            .inner
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(cmd_id.into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: owner.into(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: owner.into(),
                        src: cmd_id.into(),
                        dst: Handle::parse("agent:worker-svc").unwrap(),
                        kind: Some("assigned_to".into()),
                    },
                ],
            )
            .expect("raw queue command");
    }

    fn raw_queue_two_way(&self, owner: &str, cmd_id: &str, op: &str, params: &Value) {
        self.raw_queue(
            owner,
            cmd_id,
            json!({
                "op": op,
                "door": "two_way",
                "params": params,
                "created_at_ms": self.store.now_ms(),
            }),
        );
    }

    fn reseed_demo_plugin(&self) {
        upsert_plugin_spec(&self.store, &Caller::new("human:alice"), &self.spec, "external")
            .expect("reseed plugin");
    }
}

fn two_way_admin_ops() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("verify", OP_PLUGIN_SETUP_VERIFY, json!({ "plugin": "demo" })),
        ("toggle", OP_PLUGIN_TOGGLE, json!({ "plugin": "demo", "enabled": true })),
        ("restart", OP_PLUGIN_RESTART, json!({ "plugin": "demo" })),
        (
            "gtoggle",
            OP_PLUGIN_GROUP_TOGGLE,
            json!({ "group": "demo", "enabled": true }),
        ),
        (
            "gconfig",
            OP_PLUGIN_GROUP_CONFIG,
            json!({ "group": "demo", "config": { "mode": "safe" } }),
        ),
        (
            "stoggle",
            OP_SETUP_TOGGLE_PLUGIN,
            json!({ "plugin": "demo", "enabled": true }),
        ),
        (
            "smodels",
            OP_SETUP_MODELS,
            json!({ "plugin": "demo", "action": "refresh" }),
        ),
    ]
}

const REVOKED_TAG_VARIANTS: [&str; 4] = [
    "  STATUS:SUSPENDED ",
    " Role:Revoked",
    "RBAC:DENIED\t",
    " Disabled ",
];

fn queue_all_two_way(h: &SvcHarness, prefix: &str, actor: &str) {
    for (slug, op, params) in two_way_admin_ops() {
        let cmd_id = format!("cmd:{prefix}-{slug}");
        h.raw_queue_two_way(actor, &cmd_id, op, &params);
    }
}

async fn run_all_two_way(h: &SvcHarness, prefix: &str, actor: &str, expect_ok: bool) {
    for (slug, op, _) in two_way_admin_ops() {
        let cmd_id = format!("cmd:{prefix}-{slug}");
        let out = h
            .exec
            .process_command(&cmd_id, &h.stop)
            .await
            .unwrap_or_else(|e| panic!("{cmd_id} process error: {e}"));
        if expect_ok {
            assert!(
                matches!(out, CommandProcessOutcome::Executed { .. }),
                "{cmd_id} ({actor} / {op}) expected Executed, got {out:?} node={:?}",
                h.store.node_get(&cmd_id).ok().flatten().map(|n| n.body)
            );
        } else {
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "{cmd_id} ({actor} / {op}) expected E_APPROVAL_REQUIRED, got {out:?} node={:?}",
                h.store.node_get(&cmd_id).ok().flatten().map(|n| n.body)
            );
        }
    }
}

async fn assert_all_two_way(h: &SvcHarness, prefix: &str, actor: &str, expect_ok: bool) {
    queue_all_two_way(h, prefix, actor);
    run_all_two_way(h, prefix, actor, expect_ok).await;
}

fn seed_standard_roster(overlay: &OverlayBackend) {
    overlay.seed_member("human:alice", "owner", "active");
    overlay.seed_member("human:admin", "admin", "active");
    overlay.seed_member("human:member", "member", "active");
    overlay.seed_member("human:guest", "guest", "active");
    overlay.seed_member("human:suspended", "owner", "suspended");
    overlay.seed_member("human:revoked", "owner", "revoked");
}

#[tokio::test]
async fn m2_2a29_ec1_multi_user_roles_revocation_and_single_user_parity() {
    // Populated store_members both without and with store:meta.
    for with_meta in [false, true] {
        let h = SvcHarness::new();
        seed_standard_roster(&h.overlay);
        let tag_label = if with_meta { "meta" } else { "nometa" };
        // Pre-queue default-human commands before store:meta multi_user so the handler gate is
        // exercised on pre-existing queued commands.
        queue_all_two_way(&h, &format!("{tag_label}-def-lo"), "human:owner");
        queue_all_two_way(&h, &format!("{tag_label}-def-hi"), "human:OWNER");
        if with_meta {
            h.overlay.set_multi_user_meta();
        }

        // Active Owner succeeds across all five TwoWay ops.
        assert_all_two_way(&h, &format!("{tag_label}-alice"), "human:alice", true).await;

        // Non-Owner, inactive, unlisted, default human (both cases), and agent fail closed.
        let cfg_before = fs::read_to_string(&h.cfg_path).expect("read cfg");
        for (idx, denied) in [
            "human:admin",
            "human:member",
            "human:guest",
            "human:suspended",
            "human:revoked",
            "human:unlisted",
            "agent:peer",
        ]
        .into_iter()
        .enumerate()
        {
            assert_all_two_way(&h, &format!("{tag_label}-deny-{idx}"), denied, false).await;
        }
        run_all_two_way(&h, &format!("{tag_label}-def-lo"), "human:owner", false).await;
        run_all_two_way(&h, &format!("{tag_label}-def-hi"), "human:OWNER", false).await;
        assert_eq!(fs::read_to_string(&h.cfg_path).expect("read cfg"), cfg_before);

        // plugin.group.toggle dry_run: true stays non-mutating.
        let dry_id = format!("cmd:{tag_label}-dry");
        h.raw_queue_two_way(
            "human:member",
            &dry_id,
            OP_PLUGIN_GROUP_TOGGLE,
            &json!({ "group": "demo", "enabled": false, "dry_run": true }),
        );
        let dry_out = h.exec.process_command(&dry_id, &h.stop).await.unwrap();
        assert!(matches!(dry_out, CommandProcessOutcome::Executed { .. }), "{dry_out:?}");
        assert_eq!(
            h.store.node_get(&dry_id).unwrap().unwrap().body["result"]["applied"],
            json!(false)
        );
        assert_eq!(fs::read_to_string(&h.cfg_path).expect("read cfg"), cfg_before);

        // Active Owner carrying any of the 4 revocation tags (trimmed ASCII-CI) fails closed.
        for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
            h.overlay.set_node_override(
                "human:alice",
                NodeOverride::Node(raw_actor_node("human:alice", &[rev_tag], false)),
            );
            assert_all_two_way(&h, &format!("{tag_label}-rev-{idx}"), "human:alice", false).await;
        }

        // Deleted actor-node tombstone fails closed on populated store_members.
        h.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &REVOKED_TAG_VARIANTS, true)),
        );
        assert_all_two_way(&h, &format!("{tag_label}-tomb"), "human:alice", false).await;
        h.overlay.clear_node_override("human:alice");
    }

    // Empty-roster store:meta multi_user: only non-revoked role:owner non-default human succeeds.
    let h_meta = SvcHarness::new();
    h_meta.overlay.ensure_members();
    queue_all_two_way(&h_meta, "em-def-lo", "human:owner");
    queue_all_two_way(&h_meta, "em-def-hi", "human:OWNER");
    h_meta.overlay.set_multi_user_meta();
    h_meta.overlay.seed_actor_node("human:alice", &["role:owner"]);
    h_meta.overlay.seed_actor_node("human:carol", &["role:admin"]);
    h_meta.overlay.seed_actor_node("human:owner", &["role:owner"]);
    h_meta.overlay.seed_actor_node("human:OWNER", &["role:owner"]);
    assert_all_two_way(&h_meta, "em-alice", "human:alice", true).await;
    for (idx, denied) in ["human:carol", "human:bob", "agent:peer"]
        .into_iter()
        .enumerate()
    {
        assert_all_two_way(&h_meta, &format!("em-deny-{idx}"), denied, false).await;
    }
    run_all_two_way(&h_meta, "em-def-lo", "human:owner", false).await;
    run_all_two_way(&h_meta, "em-def-hi", "human:OWNER", false).await;
    for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
        h_meta.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &["role:owner", rev_tag], false)),
        );
        assert_all_two_way(&h_meta, &format!("em-rev-{idx}"), "human:alice", false).await;
    }
    // Deleted role:owner tombstone does not confer owner role on empty-roster multi_user.
    h_meta.overlay.set_node_override(
        "human:alice",
        NodeOverride::Node(raw_actor_node("human:alice", &["role:owner"], true)),
    );
    assert_all_two_way(&h_meta, "em-tomb", "human:alice", false).await;

    // SingleUser parity: human:alice and human:owner succeed; revoked human and agent fail closed.
    let h_solo = SvcHarness::new();
    h_solo.overlay.seed_member("human:alice", "owner", "active");
    h_solo.overlay.seed_member("human:owner", "owner", "active");
    assert_all_two_way(&h_solo, "solo-alice", "human:alice", true).await;
    assert_all_two_way(&h_solo, "solo-owner", "human:owner", true).await;
    assert_all_two_way(&h_solo, "solo-agent", "agent:peer", false).await;
    for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
        h_solo.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &[rev_tag], false)),
        );
        assert_all_two_way(&h_solo, &format!("solo-rev-{idx}"), "human:alice", false).await;
    }
    h_solo.overlay.set_node_override(
        "human:alice",
        NodeOverride::Node(raw_actor_node("human:alice", &["disabled"], true)),
    );
    assert_all_two_way(&h_solo, "solo-tomb", "human:alice", false).await;
    h_solo.overlay.clear_node_override("human:alice");

    // Backend read errors fail closed (actor node, store_members, store:meta, events).
    let verify_handler = h_solo.reg.resolve(OP_PLUGIN_SETUP_VERIFY).unwrap();
    let vparams = json!({ "plugin": "demo" });
    h_solo.raw_queue_two_way("human:alice", "cmd:solo-err", OP_PLUGIN_SETUP_VERIFY, &vparams);
    let vctx = h_solo.direct_ctx("cmd:solo-err", OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay);

    h_solo
        .overlay
        .set_node_override("human:alice", NodeOverride::Err("actor read boom".into()));
    assert_eq!(
        verify_handler.execute(&vctx, vparams.clone()).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
    h_solo.overlay.clear_node_override("human:alice");

    h_solo.overlay.set_fail_store_members(Some("members read boom"));
    assert_eq!(
        verify_handler.execute(&vctx, vparams.clone()).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
    h_solo.overlay.set_fail_store_members(None);

    // store:meta is no longer probed for tenancy (ADR 0001).
    h_solo
        .overlay
        .set_node_override(STORE_META_NODE_ID, NodeOverride::Err("meta read boom".into()));
    assert!(verify_handler.execute(&vctx, vparams.clone()).await.is_ok());
    h_solo.overlay.clear_node_override(STORE_META_NODE_ID);

    h_solo
        .overlay
        .set_events_override("cmd:solo-err", EventsOverride::Err("events read boom".into()));
    assert_eq!(
        verify_handler.execute(&vctx, vparams).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
}

fn simulate_executor_claim(overlay: &OverlayBackend, cmd_id: &str) {
    overlay
        .inner
        .commit_with_meta(
            "agent:worker-svc",
            &[],
            &[
                CommitOp::RemoveTags {
                    id: cmd_id.into(),
                    tags: vec!["status:queued".into()],
                    actor: "agent:worker-svc".into(),
                },
                CommitOp::AddTags {
                    id: cmd_id.into(),
                    tags: vec!["status:claimed".into()],
                    actor: "agent:worker-svc".into(),
                },
                CommitOp::PatchNode {
                    id: cmd_id.into(),
                    patch: json!({ "claimed_by": "agent:worker-svc", "fencing_token": 1 }),
                    actor: "agent:worker-svc".into(),
                },
            ],
            &CommitMeta::default(),
        )
        .expect("simulate claim");
}

#[tokio::test]
async fn m2_2a29_ec3_provenance_tampering_pinning_and_pagination() {
    for multi_user in [false, true] {
        let h = SvcHarness::new();
        h.overlay.seed_member("human:alice", "owner", "active");
        if multi_user {
            h.overlay.seed_member("human:bob", "member", "active");
        }
        let handler = h.reg.resolve(OP_PLUGIN_RESTART).unwrap();
        let params = json!({ "plugin": "demo" });

        // Pre-claim third-party human:bob PatchNode, PutNode, AddTags.
        // Also verify pre-claim owner tag mutation stays valid for TwoWay commands.
        h.raw_queue_two_way("human:alice", "cmd:pre-owner-tag", OP_PLUGIN_RESTART, &params);
        h.overlay
            .inner
            .commit_with_meta(
                "human:alice",
                &[],
                &[CommitOp::AddTags {
                    id: "cmd:pre-owner-tag".into(),
                    tags: vec!["note:alice".into()],
                    actor: "human:alice".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("alice pre-claim tag");
        let owner_tag_out = h
            .exec
            .process_command("cmd:pre-owner-tag", &h.stop)
            .await
            .unwrap();
        assert!(
            matches!(owner_tag_out, CommandProcessOutcome::Executed { .. }),
            "mu={multi_user} pre-owner-tag: {owner_tag_out:?}"
        );

        for (kind, op) in [
            (
                "patch",
                CommitOp::PatchNode {
                    id: "cmd:pre-patch".into(),
                    patch: json!({ "note": "tampered" }),
                    actor: "human:bob".into(),
                },
            ),
            (
                "put",
                CommitOp::PutNode {
                    id: Some("cmd:pre-put".into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: "human:bob".into(),
                    body: json!({ "op": OP_PLUGIN_RESTART, "door": "two_way", "params": params }),
                },
            ),
            (
                "tag",
                CommitOp::AddTags {
                    id: "cmd:pre-tag".into(),
                    tags: vec!["note:bob".into()],
                    actor: "human:bob".into(),
                },
            ),
        ] {
            let cmd_id = format!("cmd:pre-{kind}");
            h.raw_queue_two_way("human:alice", &cmd_id, OP_PLUGIN_RESTART, &params);
            h.overlay
                .inner
                .commit_with_meta("human:bob", &[], &[op], &CommitMeta::default())
                .expect("bob mutate");
            let out = h.exec.process_command(&cmd_id, &h.stop).await.unwrap();
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "mu={multi_user} {cmd_id}: got {out:?}"
            );
        }

        // Post-claim mutation by non-executor (even owner or another human/agent).
        for (slug, actor) in [("bob", "human:bob"), ("alice", "human:alice"), ("peer", "agent:peer")]
        {
            let cmd_id = format!("cmd:post-nonexec-{slug}");
            h.raw_queue_two_way("human:alice", &cmd_id, OP_PLUGIN_RESTART, &params);
            simulate_executor_claim(&h.overlay, &cmd_id);
            h.overlay
                .inner
                .commit_with_meta(
                    actor,
                    &[],
                    &[CommitOp::PatchNode {
                        id: cmd_id.clone(),
                        patch: json!({ "started_at_ms": 123 }),
                        actor: actor.into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("non-executor post-claim patch");
            let ctx = h.direct_ctx(&cmd_id, OP_PLUGIN_RESTART, DoorClass::TwoWay);
            let err = handler.execute(&ctx, params.clone()).await.unwrap_err();
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "mu={multi_user} {cmd_id}: {err:?}");
        }

        // Post-claim executor mutating each pinned field (op, door, params, approval).
        for (field, patch, exec_params) in [
            ("op", json!({ "op": OP_PLUGIN_TOGGLE }), params.clone()),
            ("door", json!({ "door": "read" }), params.clone()),
            (
                "params",
                json!({ "params": { "plugin": "demo", "extra": true } }),
                json!({ "plugin": "demo", "extra": true }),
            ),
            (
                "approval",
                json!({ "approval": { "approved_by": "human:alice", "approval_ref": "x" } }),
                params.clone(),
            ),
        ] {
            let cmd_id = format!("cmd:post-pin-{field}");
            h.raw_queue_two_way("human:alice", &cmd_id, OP_PLUGIN_RESTART, &params);
            simulate_executor_claim(&h.overlay, &cmd_id);
            h.overlay
                .inner
                .commit_with_meta(
                    "agent:worker-svc",
                    &[],
                    &[CommitOp::PatchNode {
                        id: cmd_id.clone(),
                        patch,
                        actor: "agent:worker-svc".into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("executor tamper");
            let ctx = h.direct_ctx(&cmd_id, OP_PLUGIN_RESTART, DoorClass::TwoWay);
            let err = handler.execute(&ctx, exec_params).await.unwrap_err();
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "mu={multi_user} {cmd_id}: {err:?}");
        }

        // Post-claim executor changing a non-status:* tag via AddTags or PutNode.
        h.raw_queue_two_way("human:alice", "cmd:post-tag", OP_PLUGIN_RESTART, &params);
        simulate_executor_claim(&h.overlay, "cmd:post-tag");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::AddTags {
                    id: "cmd:post-tag".into(),
                    tags: vec!["priority:high".into()],
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("executor add non-status tag");
        let err = handler
            .execute(
                &h.direct_ctx("cmd:post-tag", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                params.clone(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "mu={multi_user} post-tag: {err:?}");

        h.raw_queue_two_way("human:alice", "cmd:post-put-tag", OP_PLUGIN_RESTART, &params);
        simulate_executor_claim(&h.overlay, "cmd:post-put-tag");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:post-put-tag".into()),
                    tags: vec![
                        "agent_command".into(),
                        "status:running".into(),
                        "priority:high".into(),
                    ],
                    owner: "agent:worker-svc".into(),
                    body: json!({
                        "op": OP_PLUGIN_RESTART,
                        "door": "two_way",
                        "params": params,
                        "claimed_by": "agent:worker-svc",
                    }),
                }],
                &CommitMeta::default(),
            )
            .expect("executor put non-status tag");
        let err = handler
            .execute(
                &h.direct_ctx("cmd:post-put-tag", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                params.clone(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "mu={multi_user} post-put-tag: {err:?}");

        // Forged claimed_by transition splits: v1 pre-claimed, executor patching before claim
        // without claimed_by, executor clearing claimed_by post-claim, and bob claiming.
        h.raw_queue(
            "human:alice",
            "cmd:forge-v1",
            json!({
                "op": OP_PLUGIN_RESTART,
                "door": "two_way",
                "params": params,
                "claimed_by": "agent:worker-svc",
            }),
        );
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:forge-v1", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_two_way("human:alice", "cmd:forge-unclaim", OP_PLUGIN_RESTART, &params);
        simulate_executor_claim(&h.overlay, "cmd:forge-unclaim");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-unclaim".into(),
                    patch: json!({ "claimed_by": null }),
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("clear claimed_by");
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:forge-unclaim", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_two_way("human:alice", "cmd:forge-bob-claim", OP_PLUGIN_RESTART, &params);
        h.overlay
            .inner
            .commit_with_meta(
                "human:bob",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-bob-claim".into(),
                    patch: json!({ "claimed_by": "agent:worker-svc" }),
                    actor: "human:bob".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("bob forge claim");
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:forge-bob-claim", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_two_way("human:alice", "cmd:forge-other-claim", OP_PLUGIN_RESTART, &params);
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-other-claim".into(),
                    patch: json!({ "claimed_by": "agent:other" }),
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("other claimed_by");
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:forge-other-claim", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // Executor patching an unclaimed command without setting claimed_by fails closed.
        h.raw_queue_two_way("human:alice", "cmd:forge-exec-unclaimed", OP_PLUGIN_RESTART, &params);
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-exec-unclaimed".into(),
                    patch: json!({ "note": "pre-claim-exec" }),
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("exec unclaimed patch");
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:forge-exec-unclaimed", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // body_omitted: true, missing body, NodeDeleted (even if recreated by owner), and
        // live node.body mismatch.
        h.raw_queue_two_way("human:alice", "cmd:body-check", OP_PLUGIN_RESTART, &params);
        let bctx = h.direct_ctx("cmd:body-check", OP_PLUGIN_RESTART, DoorClass::TwoWay);
        h.overlay
            .set_events_override("cmd:body-check", EventsOverride::OmitBody);
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        h.overlay
            .set_events_override("cmd:body-check", EventsOverride::StripBody);
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        h.overlay.clear_events_override("cmd:body-check");

        // Real >16 KiB command body triggers backend body_omitted: true and fails closed.
        let big_params = json!({ "plugin": "demo", "pad": "x".repeat(17 * 1024) });
        h.raw_queue_two_way("human:alice", "cmd:body-big", OP_PLUGIN_RESTART, &big_params);
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:body-big", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    big_params,
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // NodeDeleted in history (delete + recreate by owner) fails closed.
        h.raw_queue_two_way("human:alice", "cmd:deleted", OP_PLUGIN_RESTART, &params);
        h.overlay
            .inner
            .commit_with_meta(
                "human:alice",
                &[],
                &[
                    CommitOp::DeleteNode {
                        id: "cmd:deleted".into(),
                        actor: "human:alice".into(),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:deleted".into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": OP_PLUGIN_RESTART,
                            "door": "two_way",
                            "params": params,
                        }),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("delete and recreate");
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:deleted", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // Live node.body mismatch against pinned event body fails closed.
        let mut drifted = h.store.node_get("cmd:body-check").unwrap().unwrap();
        drifted.body["params"] = json!({ "plugin": "demo", "drifted": true });
        h.overlay
            .set_node_override("cmd:body-check", NodeOverride::Node(drifted));
        assert_eq!(
            handler
                .execute(&bctx, json!({ "plugin": "demo", "drifted": true }))
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );
        h.overlay.clear_node_override("cmd:body-check");

        // Passed params diverging from live node.body fails closed.
        assert_eq!(
            handler
                .execute(&bctx, json!({ "plugin": "demo", "extra": 1 }))
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // Missing delta key in post-claim tag event (even after a valid claim) fails closed.
        h.overlay.set_events_override(
            "cmd:body-check",
            EventsOverride::Replace(vec![
                StoreEvent {
                    seq: 1,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "human:alice".into(),
                    target: "cmd:body-check".into(),
                    payload: json!({
                        "id": "cmd:body-check",
                        "tags": ["agent_command", "status:queued"],
                        "owner": "human:alice",
                        "version": 1,
                        "body": { "op": OP_PLUGIN_RESTART, "door": "two_way", "params": params },
                    }),
                    created_at: 1,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 2,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "agent:worker-svc".into(),
                    target: "cmd:body-check".into(),
                    payload: json!({
                        "id": "cmd:body-check",
                        "tags": ["agent_command", "status:claimed"],
                        "owner": "human:alice",
                        "version": 2,
                        "body": {
                            "op": OP_PLUGIN_RESTART,
                            "door": "two_way",
                            "params": params,
                            "claimed_by": "agent:worker-svc",
                        },
                    }),
                    created_at: 2,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 3,
                    kind: StoreEventKind::NodeTagsAdded.as_str().into(),
                    actor: "agent:worker-svc".into(),
                    target: "cmd:body-check".into(),
                    payload: json!({
                        "id": "cmd:body-check",
                        "tags": ["agent_command", "status:running"],
                        "version": 3,
                    }),
                    created_at: 3,
                    client_op_id: None,
                },
            ]),
        );
        let mut v3 = h.store.node_get("cmd:body-check").unwrap().unwrap();
        v3.version = 3;
        v3.tags = vec!["agent_command".into(), "status:running".into()];
        v3.body["claimed_by"] = json!("agent:worker-svc");
        h.overlay
            .set_node_override("cmd:body-check", NodeOverride::Node(v3));
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        h.overlay.clear_node_override("cmd:body-check");
        h.overlay.clear_events_override("cmd:body-check");

        // > 500 events: 501 benign events before tampering is paginated and caught;
        // 501 benign events without tampering still succeeds.
        h.raw_queue_two_way("human:alice", "cmd:page-ok", OP_PLUGIN_RESTART, &params);
        h.raw_queue_two_way("human:alice", "cmd:page-bad", OP_PLUGIN_RESTART, &params);
        for target in ["cmd:page-ok", "cmd:page-bad"] {
            let ops: Vec<CommitOp> = (0..501)
                .map(|i| CommitOp::EmitEvent {
                    actor: "human:alice".into(),
                    kind: "test.benign".into(),
                    target: target.into(),
                    payload: json!({ "i": i }),
                })
                .collect();
            h.overlay.inner.commit(&[], &ops).expect("emit 501 benign");
        }
        h.overlay
            .inner
            .commit_with_meta(
                "agent:peer",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:page-bad".into(),
                    patch: json!({ "note": "late-tamper" }),
                    actor: "agent:peer".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("late tamper");
        assert!(handler
            .execute(
                &h.direct_ctx("cmd:page-ok", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                params.clone(),
            )
            .await
            .is_ok());
        assert_eq!(
            handler
                .execute(
                    &h.direct_ctx("cmd:page-bad", OP_PLUGIN_RESTART, DoorClass::TwoWay),
                    params.clone(),
                )
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // Non-advancing seq and overflow past MAX_PAGES (20) fail closed.
        h.overlay
            .set_events_override("cmd:body-check", EventsOverride::NonAdvancingSeq);
        h.overlay.reset_event_query_calls();
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        assert_eq!(h.overlay.event_query_calls(), 1);

        h.overlay
            .set_events_override("cmd:body-check", EventsOverride::OverflowPages);
        h.overlay.reset_event_query_calls();
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        assert_eq!(h.overlay.event_query_calls(), 20);
        h.overlay.clear_events_override("cmd:body-check");
    }
}

fn commit_raw_approval(overlay: &OverlayBackend, author: &str, appr_id: &str, body: Value) {
    overlay
        .inner
        .commit_with_meta(
            author,
            &[],
            &[CommitOp::PutNode {
                id: Some(appr_id.into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: author.into(),
                body,
            }],
            &CommitMeta::default(),
        )
        .expect("commit approval");
}

fn commit_raw_vote(
    overlay: &OverlayBackend,
    appr_id: &str,
    voter: &str,
    op: &str,
    params_sha: &str,
    now_ms: i64,
) {
    let vote_id = approval_vote_node_id(appr_id, voter);
    let body = ApprovalVoteBody {
        approval_id: appr_id.into(),
        voter: voter.into(),
        verdict: ApprovalVerdict::Approve,
        op: op.into(),
        params_sha256: params_sha.into(),
        voted_at_ms: now_ms,
    };
    overlay
        .inner
        .commit_with_meta(
            voter,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(vote_id),
                    tags: vec![
                        "approval_vote".into(),
                        ApprovalVerdict::Approve.tag_str().into(),
                    ],
                    owner: voter.into(),
                    body: serde_json::to_value(body).expect("vote json"),
                },
                CommitOp::PutEdge {
                    actor: voter.into(),
                    src: voter.into(),
                    dst: Handle::Node(appr_id.into()),
                    kind: Some(ApprovalVerdict::Approve.edge_kind().into()),
                },
            ],
            &CommitMeta::default(),
        )
        .expect("commit vote");
}

async fn check_one_way_denied_direct_and_exec(
    h: &SvcHarness,
    cmd_id: &str,
    op: &str,
    params: &Value,
    label: &str,
) {
    let handler = h.reg.resolve(op).unwrap();
    let ctx = h.direct_ctx(cmd_id, op, DoorClass::OneWay);
    let direct_err = handler
        .execute(&ctx, params.clone())
        .await
        .expect_err(&format!("{label} ({cmd_id}): direct execute must fail"));
    assert_eq!(
        direct_err.code, E_APPROVAL_REQUIRED,
        "{label} ({cmd_id}): direct err={direct_err:?}"
    );
    let out = h
        .exec
        .process_command(cmd_id, &h.stop)
        .await
        .expect("process_command");
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{label} ({cmd_id}): exec out={out:?}"
    );
}

#[tokio::test]
async fn m2_2a29_ec4_one_way_min_approver_role_quorum_and_direct_calls() {
    let h = SvcHarness::new();
    seed_standard_roster(&h.overlay);
    let now_ms = h.store.now_ms();

    for (op_slug, op, params) in [
        (
            "inst",
            OP_PLUGIN_SETUP_INSTALL,
            json!({ "plugin": "demo", "binary": "demo-cli" }),
        ),
        ("del", OP_PLUGIN_DELETE, json!({ "plugin": "demo" })),
    ] {
        let sha = sha256_hex_json(&params);

        // Top-level min_approver_role downgrade ("member" / "admin") for non-Owner and Owner.
        for (role, author) in [
            ("member", "human:member"),
            ("admin", "human:admin"),
            ("member", "human:alice"),
            ("admin", "human:alice"),
        ] {
            let who = author.strip_prefix("human:").unwrap();
            let cmd_id = format!("cmd:ow-{op_slug}-top-{role}-{who}");
            let appr_id = format!("approval:{cmd_id}");
            commit_raw_approval(
                &h.overlay,
                author,
                &appr_id,
                json!({
                    "command_id": cmd_id,
                    "op": op,
                    "params_sha256": sha,
                    "min_approver_role": role,
                }),
            );
            h.raw_queue(
                "agent:peer",
                &cmd_id,
                json!({
                    "op": op,
                    "door": "one_way",
                    "params": params,
                    "approval": { "approved_by": author, "approval_ref": appr_id },
                }),
            );
            check_one_way_denied_direct_and_exec(&h, &cmd_id, op, &params, "top-level downgrade")
                .await;
        }

        // approval_policy.min_approver_role downgrade with quorum votes, where approved_by names
        // either an Owner (human:alice) or a Member/Admin, plus conflicting top-level downgrade.
        for (role, voter) in [("member", "human:member"), ("admin", "human:admin")] {
            for approved_by in ["human:alice", voter] {
                let who = approved_by.strip_prefix("human:").unwrap();
                let cmd_id = format!("cmd:ow-{op_slug}-pol-{role}-{who}");
                let appr_id = format!("approval:{cmd_id}");
                commit_raw_approval(
                    &h.overlay,
                    voter,
                    &appr_id,
                    json!({
                        "command_id": cmd_id,
                        "op": op,
                        "params_sha256": sha,
                        "approval_policy": {
                            "rule": "quorum",
                            "quorum_count": 1,
                            "min_approver_role": role,
                            "candidate_approvers": [voter, "human:alice"],
                        },
                    }),
                );
                commit_raw_vote(&h.overlay, &appr_id, voter, op, &sha, now_ms);
                h.raw_queue(
                    "agent:peer",
                    &cmd_id,
                    json!({
                        "op": op,
                        "door": "one_way",
                        "params": params,
                        "approval": { "approved_by": approved_by, "approval_ref": appr_id },
                    }),
                );
                check_one_way_denied_direct_and_exec(
                    &h,
                    &cmd_id,
                    op,
                    &params,
                    "quorum policy downgrade",
                )
                .await;
            }
        }

        // Conflicting approval_policy.min_approver_role = "owner" with top-level "member".
        let conflict_id = format!("cmd:ow-{op_slug}-conflict");
        let conflict_appr = format!("approval:{conflict_id}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &conflict_appr,
            json!({
                "command_id": conflict_id,
                "op": op,
                "params_sha256": sha,
                "min_approver_role": "member",
                "approval_policy": {
                    "rule": "first",
                    "min_approver_role": "owner",
                    "candidate_approvers": ["human:alice"],
                },
            }),
        );
        commit_raw_vote(&h.overlay, &conflict_appr, "human:alice", op, &sha, now_ms);
        h.raw_queue(
            "agent:peer",
            &conflict_id,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": conflict_appr },
            }),
        );
        check_one_way_denied_direct_and_exec(&h, &conflict_id, op, &params, "conflicting role")
            .await;

        // approved_by is non-Owner or human:owner on MultiUser (without min_approver_role).
        for (idx, bad_approver) in [
            "human:admin",
            "human:member",
            "human:guest",
            "human:owner",
            "human:OWNER",
        ]
        .into_iter()
        .enumerate()
        {
            let cmd_id = format!("cmd:ow-{op_slug}-badappr-{idx}");
            let appr_id = format!("approval:{cmd_id}");
            commit_raw_approval(
                &h.overlay,
                bad_approver,
                &appr_id,
                json!({ "command_id": cmd_id, "op": op, "params_sha256": sha }),
            );
            h.raw_queue(
                "agent:peer",
                &cmd_id,
                json!({
                    "op": op,
                    "door": "one_way",
                    "params": params,
                    "approval": { "approved_by": bad_approver, "approval_ref": appr_id },
                }),
            );
            check_one_way_denied_direct_and_exec(&h, &cmd_id, op, &params, "bad approver").await;
        }

        // approved_by is a revoked active Owner.
        h.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &[" Role:Revoked "], false)),
        );
        let rev_appr_cmd = format!("cmd:ow-{op_slug}-rev-appr");
        let rev_appr_id = format!("approval:{rev_appr_cmd}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &rev_appr_id,
            json!({ "command_id": rev_appr_cmd, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &rev_appr_cmd,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": rev_appr_id },
            }),
        );
        check_one_way_denied_direct_and_exec(&h, &rev_appr_cmd, op, &params, "revoked approver")
            .await;
        h.overlay.clear_node_override("human:alice");

        // cmd.owner is a revoked agent (even with valid active-Owner approval).
        h.overlay.set_node_override(
            "agent:peer",
            NodeOverride::Node(raw_actor_node("agent:peer", &[" STATUS:SUSPENDED "], false)),
        );
        let rev_agent_cmd = format!("cmd:ow-{op_slug}-rev-agent");
        let rev_agent_appr = format!("approval:{rev_agent_cmd}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &rev_agent_appr,
            json!({ "command_id": rev_agent_cmd, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &rev_agent_cmd,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": rev_agent_appr },
            }),
        );
        check_one_way_denied_direct_and_exec(&h, &rev_agent_cmd, op, &params, "revoked agent")
            .await;
        h.overlay.clear_node_override("agent:peer");

        // Agent-owned command mutated pre-claim by a third-party agent fails closed.
        let third_agent_cmd = format!("cmd:ow-{op_slug}-3p-agent");
        let third_agent_appr = format!("approval:{third_agent_cmd}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &third_agent_appr,
            json!({ "command_id": third_agent_cmd, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &third_agent_cmd,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": third_agent_appr },
            }),
        );
        h.overlay
            .inner
            .commit_with_meta(
                "agent:other",
                &[],
                &[CommitOp::PatchNode {
                    id: third_agent_cmd.clone(),
                    patch: json!({ "note": "third-party" }),
                    actor: "agent:other".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("third-party agent patch");
        check_one_way_denied_direct_and_exec(
            &h,
            &third_agent_cmd,
            op,
            &params,
            "third-party agent pre-claim",
        )
        .await;

        // cmd.door != OneWay even when ctx.door == OneWay.
        let bad_door_cmd = format!("cmd:ow-{op_slug}-bad-door");
        let bad_door_appr = format!("approval:{bad_door_cmd}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &bad_door_appr,
            json!({ "command_id": bad_door_cmd, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &bad_door_cmd,
            json!({
                "op": op,
                "door": "two_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": bad_door_appr },
            }),
        );
        check_one_way_denied_direct_and_exec(&h, &bad_door_cmd, op, &params, "cmd.door != one_way")
            .await;

        // Missing or mismatched command_id, op, params_sha256.
        for (slug, body_fn) in [
            ("no-cmd", json!({ "op": op, "params_sha256": sha })),
            (
                "bad-cmd",
                json!({ "command_id": "cmd:other", "op": op, "params_sha256": sha }),
            ),
            ("no-op", json!({ "params_sha256": sha })),
            (
                "bad-op",
                json!({ "op": OP_PLUGIN_RESTART, "params_sha256": sha }),
            ),
            ("no-sha", json!({ "op": op })),
            (
                "bad-sha",
                json!({ "op": op, "params_sha256": "0".repeat(64) }),
            ),
        ] {
            let cmd_id = format!("cmd:ow-{op_slug}-pin-{slug}");
            let appr_id = format!("approval:{cmd_id}");
            let mut body = body_fn;
            if slug != "no-cmd" && slug != "bad-cmd" {
                body["command_id"] = json!(cmd_id);
            }
            commit_raw_approval(&h.overlay, "human:alice", &appr_id, body);
            h.raw_queue(
                "agent:peer",
                &cmd_id,
                json!({
                    "op": op,
                    "door": "one_way",
                    "params": params,
                    "approval": { "approved_by": "human:alice", "approval_ref": appr_id },
                }),
            );
            check_one_way_denied_direct_and_exec(&h, &cmd_id, op, &params, slug).await;
        }

        // Agent-owned + active-Owner approval:* with explicit min_approver_role = "owner"
        // and quorum vote also succeeds (plus plain approval:* direct and via CommandExecutor).
        let ok_quorum = format!("cmd:ow-{op_slug}-ok-quorum");
        let ok_quorum_appr = format!("approval:{ok_quorum}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &ok_quorum_appr,
            json!({
                "command_id": ok_quorum,
                "op": op,
                "params_sha256": sha,
                "approval_policy": {
                    "rule": "quorum",
                    "quorum_count": 1,
                    "min_approver_role": "owner",
                    "candidate_approvers": ["human:alice"],
                },
            }),
        );
        commit_raw_vote(&h.overlay, &ok_quorum_appr, "human:alice", op, &sha, now_ms);
        h.raw_queue(
            "agent:peer",
            &ok_quorum,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": ok_quorum_appr },
            }),
        );
        let q_out = h.exec.process_command(&ok_quorum, &h.stop).await.unwrap();
        assert!(
            matches!(q_out, CommandProcessOutcome::Executed { .. }),
            "{ok_quorum}: {q_out:?}"
        );
        if op == OP_PLUGIN_DELETE {
            h.reseed_demo_plugin();
        }

        // Agent-owned + active-Owner approval:* succeeds (direct and via CommandExecutor).
        let ok_direct = format!("cmd:ow-{op_slug}-ok-direct");
        let ok_direct_appr = format!("approval:{ok_direct}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &ok_direct_appr,
            json!({ "command_id": ok_direct, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &ok_direct,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": ok_direct_appr },
            }),
        );
        let handler = h.reg.resolve(op).unwrap();
        handler
            .execute(&h.direct_ctx(&ok_direct, op, DoorClass::OneWay), params.clone())
            .await
            .unwrap_or_else(|e| panic!("{ok_direct} direct failed: {e:?}"));
        if op == OP_PLUGIN_DELETE {
            h.reseed_demo_plugin();
        }

        let ok_exec = format!("cmd:ow-{op_slug}-ok-exec");
        let ok_exec_appr = format!("approval:{ok_exec}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &ok_exec_appr,
            json!({ "command_id": ok_exec, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &ok_exec,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": ok_exec_appr },
            }),
        );
        let out = h.exec.process_command(&ok_exec, &h.stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Executed { .. }),
            "{ok_exec}: {out:?}"
        );
    }

    // SingleUser human:alice direct + executor OneWay parity with agent-owned command.
    let h_solo = SvcHarness::new();
    h_solo.overlay.seed_member("human:alice", "owner", "active");
    let params = json!({ "plugin": "demo", "binary": "demo-cli" });
    let sha = sha256_hex_json(&params);
    commit_raw_approval(
        &h_solo.overlay,
        "human:alice",
        "approval:cmd:solo-ow",
        json!({ "command_id": "cmd:solo-ow", "op": OP_PLUGIN_SETUP_INSTALL, "params_sha256": sha }),
    );
    h_solo.raw_queue(
        "agent:peer",
        "cmd:solo-ow",
        json!({
            "op": OP_PLUGIN_SETUP_INSTALL,
            "door": "one_way",
            "params": params,
            "approval": { "approved_by": "human:alice", "approval_ref": "approval:cmd:solo-ow" },
        }),
    );
    h_solo
        .reg
        .resolve(OP_PLUGIN_SETUP_INSTALL)
        .unwrap()
        .execute(
            &h_solo.direct_ctx("cmd:solo-ow", OP_PLUGIN_SETUP_INSTALL, DoorClass::OneWay),
            params,
        )
        .await
        .expect("solo direct one_way");
    let out = h_solo
        .exec
        .process_command("cmd:solo-ow", &h_solo.stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
}

#[tokio::test]
async fn direct_store_opt_in_setup_list_toggle_sealed_secret_delete_and_idempotency() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Fresh install: config.toml does not exist yet (nor its parent directory).
    let cfg_path = tmp.path().join("cfg").join("impromptu").join("config.toml");
    let builtin_root = tmp.path().join("builtins");
    let opt_dir = builtin_root.join("optprov");
    fs::create_dir_all(&opt_dir).expect("mkdir optprov");
    fs::write(
        opt_dir.join("plugin.toml"),
        r#"
name = "optprov"
version = "0.1.0"
default_enabled = false
description = "Opt-in test provider package"

[contracts]
model_provider = 1

[[groups]]
name = "optprov"
scope = "agent"
kind = "capability"
default_enabled = false
description = "Opt-in test provider"

[setup]
docs_url = "https://example.com/docs"
last_verified = "2026-12-29"

[[setup.steps]]
id = "detect"
kind = "detect"
title = "Detect credentials"
body = "Checks existing key."

[[setup.steps]]
id = "secret"
kind = "secret"
title = "Add API key"
body = "Paste your key."
url = "https://example.com/keys"
url_label = "Get key"
secret_key = "OPTPROV_API_KEY"

[[setup.steps]]
id = "verify"
kind = "verify"
title = "Verify"
body = "Verify access."

[[setup.secrets]]
key = "OPTPROV_API_KEY"
label = "OptProv API Key"
description = "Test API key"
"#,
    )
    .expect("write optprov plugin.toml");

    // Also register a built-in entry with default_enabled = false to verify
    // collect_setup_entries does not hardcode enabled = true for registered built-ins.
    const REG_MANIFEST: &str = r#"
name = "optreg_7515"
version = "0.1.0"
default_enabled = false
description = "Registered opt-in provider"

[contracts]
model_provider = 1

[[groups]]
name = "optreg_7515"
scope = "agent"
kind = "capability"
default_enabled = false

[[setup.secrets]]
key = "OPTREG_API_KEY"
description = "Registered provider key"
"#;
    impromptu_core::plugin::inproc::register_builtin_plugin(
        impromptu_core::plugin::BuiltinEntry::new(
            "optreg_7515",
            "impromptu-optreg-7515",
            Some(REG_MANIFEST),
            |_r, _w, _launch| Box::pin(async { Ok(()) }),
        ),
    );

    let secret_store = Arc::new(SecretStore::vault_only(tmp.path().join("state")));
    let mut rt = PluginCommandRuntime::default()
        .with_config_path(Some(cfg_path.clone()))
        .with_secret_store(Arc::clone(&secret_store))
        .with_probe(Arc::new(FakeProbe::new("linux", false, false)))
        .with_executor(Arc::new(FakeExec));
    rt.builtin_plugin_roots = vec![builtin_root];
    let rt = Arc::new(rt);

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::clone(&rt)).expect("register");

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner("human:owner").unwrap();
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("agent schemas");
    let backend = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "lead",
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            Some("lead".into()),
            "boot-7515",
        ),
        backend,
        Arc::new(reg),
    );
    let stop = CancellationToken::new();
    let owner = Caller::new("human:owner");
    let peer = Caller::new("agent:peer");

    let queue_cmd = |caller: &Caller,
                     id: &str,
                     op: &str,
                     door: &str,
                     params: Value,
                     client_op_id: Option<&str>,
                     approval: Option<Value>| {
        let mut body = json!({
            "op": op,
            "door": door,
            "params": params,
            "created_at_ms": store.now_ms(),
        });
        if let Some(cid) = client_op_id {
            body["client_op_id"] = json!(cid);
        }
        if let Some(ap) = approval {
            body["approval"] = ap;
        }
        store
            .commit_as(
                caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: caller.principal.clone(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: id.into(),
                        dst: Handle::parse(HOST_SEAL_KEY_WRITER_PRINCIPAL).unwrap(),
                        kind: Some("assigned_to".into()),
                    },
                ],
            )
            .expect("queue cmd");
    };
    let cmd_result = |id: &str| -> Value {
        store
            .node_get(id)
            .unwrap()
            .unwrap()
            .body
            .get("result")
            .cloned()
            .unwrap_or(Value::Null)
    };
    let cmd_err_code = |id: &str| -> String {
        store
            .node_get(id)
            .unwrap()
            .unwrap()
            .body
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    // 1. Peer agent cannot invoke setup.list or setup.toggle_plugin.
    queue_cmd(&peer, "cmd:peer-list", OP_SETUP_LIST, "read", json!({}), None, None);
    let out = exec.process_command("cmd:peer-list", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Failed { .. }), "{out:?}");
    assert_eq!(cmd_err_code("cmd:peer-list"), E_APPROVAL_REQUIRED);

    queue_cmd(
        &peer,
        "cmd:peer-toggle",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "optprov", "enabled": true }),
        None,
        None,
    );
    let out = exec.process_command("cmd:peer-toggle", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Failed { .. }), "{out:?}");
    assert_eq!(cmd_err_code("cmd:peer-toggle"), E_APPROVAL_REQUIRED);

    // 2. Owner setup.list projects disabled opt-in packages, preserves secret_key metadata,
    //    and publishes system:host_seal_key.
    queue_cmd(
        &owner,
        "cmd:list-1",
        OP_SETUP_LIST,
        "read",
        json!({ "refresh": true }),
        None,
        None,
    );
    let out = exec.process_command("cmd:list-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let list_res = cmd_result("cmd:list-1");
    let plugins = list_res["plugins"].as_array().expect("plugins array");
    let opt = plugins.iter().find(|p| p["plugin"] == "optprov").expect("optprov");
    assert_eq!(opt["enabled"], false);
    assert_eq!(opt["default_enabled"], false);
    assert_eq!(opt["has_setup"], true);
    assert_eq!(opt["is_harness_provider"], true);
    let secret_step = opt["onboarding"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|s| s["kind"] == "secret")
        .expect("secret step");
    assert_eq!(
        secret_step["secret_key"], "OPTPROV_API_KEY",
        "secret_key identifier metadata must not be redacted"
    );
    let optreg = plugins.iter().find(|p| p["plugin"] == "optreg_7515").expect("optreg_7515");
    assert_eq!(optreg["enabled"], false, "registered built-in must honor default_enabled = false");

    let node_id = plugin_setup_node_id("optprov");
    let proj_v1 = store.node_get(&node_id).unwrap().expect("plugin_setup:optprov");
    assert_eq!(proj_v1.version, 1);
    assert_eq!(proj_v1.tags, vec![PLUGIN_SETUP_NODE_TAG.to_string(), "system".to_string()]);
    assert_eq!(proj_v1.body["enabled"], false);

    let seal_v1 = store
        .node_get(HOST_SEAL_KEY_NODE_ID)
        .unwrap()
        .expect("system:host_seal_key");
    assert_eq!(seal_v1.owner, HOST_SEAL_KEY_WRITER_PRINCIPAL);
    assert!(seal_v1.tags.iter().any(|t| t == "visibility:owner_only"));
    assert_eq!(seal_v1.version, 1);

    // 3. Second setup.list is idempotent (no version bump on unchanged report or seal key).
    queue_cmd(&owner, "cmd:list-2", OP_SETUP_LIST, "read", json!({}), None, None);
    let out = exec.process_command("cmd:list-2", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(store.node_get(&node_id).unwrap().unwrap().version, 1);
    assert_eq!(store.node_get(HOST_SEAL_KEY_NODE_ID).unwrap().unwrap().version, 1);

    // 4. setup.toggle_plugin rejects invalid params and unknown packages.
    for (id, params) in [
        ("cmd:bad-1", json!({ "plugin": "optprov" })),
        ("cmd:bad-2", json!({ "plugin": "optprov", "enabled": true, "extra": 1 })),
        ("cmd:bad-3", json!({ "plugin": "does_not_exist", "enabled": true })),
    ] {
        queue_cmd(&owner, id, OP_SETUP_TOGGLE_PLUGIN, "two_way", params, None, None);
        let out = exec.process_command(id, &stop).await.unwrap();
        assert!(matches!(out, CommandProcessOutcome::Failed { .. }), "{id}: {out:?}");
        assert_eq!(cmd_err_code(id), E_INVALID_COMMAND, "{id}");
    }

    // 5. setup.toggle_plugin enables optprov, creating config.toml and updating projection.
    queue_cmd(
        &owner,
        "cmd:enable-1",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "optprov", "enabled": true }),
        None,
        None,
    );
    let out = exec.process_command("cmd:enable-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let en_res = cmd_result("cmd:enable-1");
    assert_eq!(en_res["ok"], true);
    assert_eq!(en_res["enabled"], true);
    assert_eq!(en_res["hot_reloaded"], false);
    assert_eq!(en_res["activation"], "saved_for_next_run");
    assert_eq!(en_res["setup"]["enabled"], true);
    let cfg_txt = fs::read_to_string(&cfg_path).expect("read created config.toml");
    assert!(cfg_txt.contains("optprov") && cfg_txt.contains("enabled = true"), "{cfg_txt}");
    let proj_v2 = store.node_get(&node_id).unwrap().unwrap();
    assert_eq!(proj_v2.version, 2);
    assert_eq!(proj_v2.body["enabled"], true);

    // 6. setup.auth_status succeeds for owner.
    queue_cmd(
        &owner,
        "cmd:auth-st",
        OP_SETUP_AUTH_STATUS,
        "read",
        json!({ "plugin": "optprov", "refresh": false }),
        None,
        None,
    );
    let out = exec.process_command("cmd:auth-st", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(cmd_result("cmd:auth-st")["ok"], true);
    assert_eq!(cmd_result("cmd:auth-st")["plugin"], "optprov");

    // 7. setup.secret_set_sealed writes to SecretStore via HPKE, syncs plugin_setup:optprov,
    //    and leaks zero plaintext into config.toml or any Store node.
    let pub_key: HostSealPublicKey = serde_json::from_value(seal_v1.body).expect("parse seal key");
    let store_uid = store.sync_meta().expect("sync_meta").store_uid;
    let secret_val = "optprov-secret-value-7515-xyz";
    let client_op_id = "sec-op-7515-1";
    let now_ms = store.now_ms();
    let payload = serde_json::to_vec(&json!({
        "plugin": "optprov",
        "key": "OPTPROV_API_KEY",
        "scope": "plugin",
        "value": secret_val,
        "exp_ms": now_ms + 30_000,
        "nonce": "bm9uY2UtNzUxNS0wMDAx",
    }))
    .unwrap();
    let env = seal_host_envelope(
        &pub_key,
        &store_uid,
        client_op_id,
        OP_SETUP_SECRET_SET_SEALED,
        &payload,
    )
    .expect("seal envelope");
    queue_cmd(
        &owner,
        "cmd:sec-put",
        OP_SETUP_SECRET_SET_SEALED,
        "two_way",
        serde_json::to_value(&env).unwrap(),
        Some(client_op_id),
        None,
    );
    let out = exec.process_command("cmd:sec-put", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let proj_v3 = store.node_get(&node_id).unwrap().unwrap();
    assert_eq!(proj_v3.body["state"], "ready");
    assert_eq!(proj_v3.body["secrets"][0]["present"], true);
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains(secret_val));
    let all_nodes = store
        .node_query(NodeQuery { limit: Some(200), ..Default::default() })
        .expect("query nodes");
    for n in &all_nodes {
        assert!(
            !serde_json::to_string(&n.body).unwrap().contains(secret_val),
            "plaintext secret leaked into node {}",
            n.id
        );
    }

    // 8. setup.secret_delete requires pinned OneWay approval, then removes secret & syncs node.
    let del_params = json!({ "plugin": "optprov", "key": "OPTPROV_API_KEY" });
    queue_cmd(
        &owner,
        "cmd:sec-del-noap",
        OP_SETUP_SECRET_DELETE,
        "one_way",
        del_params.clone(),
        None,
        None,
    );
    let out = exec.process_command("cmd:sec-del-noap", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Failed { .. }), "{out:?}");
    assert_eq!(cmd_err_code("cmd:sec-del-noap"), E_APPROVAL_REQUIRED);

    let del_sha = sha256_hex_json(&del_params);
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:sec-del-ok".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: "human:owner".into(),
                body: json!({
                    "command_id": "cmd:sec-del-ok",
                    "op": OP_SETUP_SECRET_DELETE,
                    "params_sha256": del_sha,
                    "approved_by": "human:owner",
                    "approved_at_ms": store.now_ms(),
                }),
            }],
        )
        .expect("commit approval");
    queue_cmd(
        &owner,
        "cmd:sec-del-ok",
        OP_SETUP_SECRET_DELETE,
        "one_way",
        del_params,
        None,
        Some(json!({
            "approved_by": "human:owner",
            "approval_ref": "approval:sec-del-ok",
        })),
    );
    let out = exec.process_command("cmd:sec-del-ok", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(cmd_result("cmd:sec-del-ok")["deleted"], true);
    let proj_v4 = store.node_get(&node_id).unwrap().unwrap();
    assert_eq!(proj_v4.body["secrets"][0]["present"], false);

    // 9. Disabling persists enabled = false in config.toml and plugin_setup:optprov.
    queue_cmd(
        &owner,
        "cmd:disable-1",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "optprov", "enabled": false }),
        None,
        None,
    );
    let out = exec.process_command("cmd:disable-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert!(fs::read_to_string(&cfg_path).unwrap().contains("enabled = false"));
    assert_eq!(store.node_get(&node_id).unwrap().unwrap().body["enabled"], false);
}

#[tokio::test]
async fn task_7591_per_provider_acp_split_isolation_and_setup_models_e2e() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("cfg").join("impromptu").join("config.toml");
    let builtin_root = tmp.path().join("builtins");
    let write_manifest = |name: &str, toml: &str| {
        let dir = builtin_root.join(name);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("plugin.toml"), toml).expect("write plugin.toml");
    };

    write_manifest(
        "acp",
        r#"
name = "acp"
version = "0.1.0"
default_enabled = false
description = "ACP v1 stdio runtime"

[contracts]
agent_runtime = 1

[[groups]]
name = "acp"
scope = "agent"
kind = "capability"
default_enabled = false
description = "ACP runtime"

[groups.config_schema]
type = "object"
additionalProperties = false

[groups.config_schema.properties]
preset = { type = ["string", "null"], minLength = 1, maxLength = 64, default = "gemini" }
command = { type = ["string", "null"], minLength = 1 }
args = { type = ["array", "null"], items = { type = "string" } }
child_env = { type = "object", additionalProperties = { type = "string" }, default = {} }
credential_mode = { type = "string", enum = ["auto", "cli_login", "api_key", "subscription", "enterprise"], default = "auto" }

[setup]
docs_url = "https://example.com/acp"
last_verified = "2026-12-29"
require_any_binary = true

[[setup.requires_binaries]]
name = "AGY CLI"
binary = "agy"
optional = true

[[setup.requires_binaries]]
name = "OpenCode CLI"
binary = "opencode"
optional = true

[[setup.requires_binaries]]
name = "Muse Code CLI"
binary = "muse"
optional = true

[setup.auth]
label = "ACP CLI account"
login_cmd = ["agy", "login"]

[setup.auth.presets.agy]
label = "AGY CLI OAuth"
login_cmd = ["agy", "login"]
device_login_cmd = ["agy", "login", "--no-browser"]
provider_home = "agy"

[setup.auth.presets.opencode]
label = "OpenCode CLI OAuth"
login_cmd = ["opencode", "auth", "login"]
provider_home = "opencode"

[setup.auth.presets.muse]
label = "Muse Code CLI OAuth"
login_cmd = ["muse", "login"]
provider_home = "muse"

[[setup.secrets]]
key = "GEMINI_API_KEY"
label = "Gemini API Key"
optional = true
shared_with = ["gemini"]

[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
label = "Anthropic API Key"
optional = true

[[setup.secrets]]
key = "OPENAI_API_KEY"
label = "OpenAI API Key"
optional = true

[[setup.secrets]]
key = "META_API_KEY"
label = "Meta API Key"
optional = true
"#,
    );
    for (name, key) in [
        ("claude", "ANTHROPIC_API_KEY"),
        ("codex", "OPENAI_API_KEY"),
        ("gemini", "GEMINI_API_KEY"),
        ("grok", "XAI_API_KEY"),
    ] {
        write_manifest(
            name,
            &format!(
                r#"
name = "{name}"
version = "0.1.0"
default_enabled = false
description = "{name} provider"

[contracts]
model_provider = 1

[[groups]]
name = "{name}"
scope = "agent"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://example.com/{name}"
last_verified = "2026-12-29"

[[setup.secrets]]
key = "{key}"
label = "{key}"
"#
            ),
        );
    }

    write_manifest(
        "helpertool",
        r#"
name = "helpertool"
version = "0.1.0"
default_enabled = false
description = "Non-provider plugin with setup"

[setup]
docs_url = "https://example.com/helper"

[[setup.secrets]]
key = "HELPER_TOKEN"
label = "Helper Token"
"#,
    );

    // Use a per-binary probe: agy binary exists (unauthenticated), opencode missing, muse exists,
    // and custom-acp-bin exists for Generic ACP.
    struct SelectiveProbe;
    impl SetupProbe for SelectiveProbe {
        fn has_binary(&self, name: &str) -> bool {
            matches!(name, "agy" | "muse" | "custom-acp-bin")
        }
        fn probe_binary(
            &self,
            decl: &impromptu_core::plugin::SetupBinaryDecl,
            override_path: Option<&str>,
        ) -> BinaryProbeOutcome {
            let bin = override_path.unwrap_or_else(|| decl.effective_binary());
            if matches!(bin, "agy" | "muse" | "custom-acp-bin") {
                BinaryProbeOutcome::Found {
                    path: format!("/usr/local/bin/{bin}"),
                    version_output: format!("{bin} 1.0.0"),
                }
            } else {
                BinaryProbeOutcome::Missing
            }
        }
        fn probe_auth(
            &self,
            _plugin: &str,
            _decl: &impromptu_core::plugin::SetupAuthDecl,
        ) -> AuthProbeOutcome {
            AuthProbeOutcome::Unauthenticated { detail: None }
        }
    }

    let secret_store = Arc::new(SecretStore::vault_only(tmp.path().join("state")));
    let mut rt = PluginCommandRuntime::default()
        .with_config_path(Some(cfg_path.clone()))
        .with_secret_store(Arc::clone(&secret_store))
        .with_probe(Arc::new(SelectiveProbe))
        .with_executor(Arc::new(FakeExec));
    rt.builtin_plugin_roots = vec![builtin_root];
    let rt = Arc::new(rt);

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::clone(&rt)).expect("register");

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner("human:owner").unwrap();
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("agent schemas");
    let backend = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "lead",
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            Some("lead".into()),
            "boot-7591",
        ),
        backend,
        Arc::new(reg),
    );
    let stop = CancellationToken::new();
    let owner = Caller::new("human:owner");
    let peer = Caller::new("agent:peer");

    let queue = |caller: &Caller,
                 id: &str,
                 op: &str,
                 door: &str,
                 params: Value,
                 client_op_id: Option<&str>| {
        let mut body = json!({
            "op": op,
            "door": door,
            "params": params,
            "created_at_ms": store.now_ms(),
        });
        if let Some(cid) = client_op_id {
            body["client_op_id"] = json!(cid);
        }
        store
            .commit_as(
                caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: caller.principal.clone(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: id.into(),
                        dst: Handle::parse(HOST_SEAL_KEY_WRITER_PRINCIPAL).unwrap(),
                        kind: Some("assigned_to".into()),
                    },
                ],
            )
            .expect("queue");
    };
    let proj = |p: &str| -> Value {
        store
            .node_get(&format!("plugin_setup:{p}"))
            .unwrap()
            .unwrap_or_else(|| panic!("missing plugin_setup:{p}"))
            .body
    };
    let has_stored_secret = |p: &str, key: &str| -> bool {
        proj(p)["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == key)
            .is_some_and(|s| s["present"] == true && s["backend"] == "vault")
    };

    // 1. setup.list projects all 8 independent providers with distinct sort_order & display_name.
    queue(&owner, "cmd:list-1", OP_SETUP_LIST, "read", json!({}), None);
    let out = exec.process_command("cmd:list-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let expected = [
        ("claude", "Claude", 10),
        ("codex", "Codex", 20),
        ("gemini", "Gemini", 30),
        ("grok", "Grok (xAI)", 35),
        ("agy", "AGY", 40),
        ("opencode", "OpenCode", 50),
        ("muse", "Muse", 60),
        ("acp", "Generic ACP", 70),
    ];
    for (id, display, order) in expected {
        let b = proj(id);
        assert_eq!(b["display_name"], display, "{id}");
        assert_eq!(b["sort_order"], order, "{id}");
        assert_eq!(b["enabled"], false, "{id}");
        assert!(!b["models_exposed"].as_bool().unwrap_or(false), "{id}");
    }
    assert_eq!(proj("agy")["transport"], "acp");
    assert_eq!(proj("agy")["backing_plugin"], "acp");
    assert_eq!(proj("agy")["binaries"][0]["binary"], "agy");
    assert_eq!(proj("agy")["binaries"][0]["state"], "ready");
    assert_eq!(proj("opencode")["binaries"][0]["state"], "needs_binary");
    assert_eq!(proj("muse")["secrets"][0]["key"], "META_API_KEY");
    assert_eq!(proj("muse")["secrets"].as_array().unwrap().len(), 1);
    assert!(proj("acp")["custom_command"].is_object());
    assert!(proj("acp")["binaries"].as_array().is_none_or(Vec::is_empty));

    // 2. Enabling agy leaves opencode, muse, gemini, and acp disabled; saving a plugin-scoped
    //    GEMINI_API_KEY on agy does NOT leak into opencode, gemini, or acp.
    queue(
        &owner,
        "cmd:en-agy",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "agy", "enabled": true }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:en-agy", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(proj("agy")["enabled"], true);
    for sib in ["opencode", "muse", "acp", "gemini", "grok"] {
        assert_eq!(proj(sib)["enabled"], false, "sibling {sib} must stay disabled");
    }

    let seal_node = store.node_get("system:host_seal_key").unwrap().unwrap();
    let pub_key: HostSealPublicKey = serde_json::from_value(seal_node.body).unwrap();
    let store_uid = store.sync_meta().unwrap().store_uid;
    let payload = serde_json::to_vec(&json!({
        "plugin": "agy",
        "key": "GEMINI_API_KEY",
        "scope": "plugin",
        "value": "AIzaAgyOnlySecret7591",
        "exp_ms": store.now_ms() + 30_000,
        "nonce": "bm9uY2UtNzU5MS0wMDAx",
    }))
    .unwrap();
    let env = seal_host_envelope(
        &pub_key,
        &store_uid,
        "sec-agy-7591",
        OP_SETUP_SECRET_SET_SEALED,
        &payload,
    )
    .unwrap();
    queue(
        &owner,
        "cmd:sec-agy",
        OP_SETUP_SECRET_SET_SEALED,
        "two_way",
        serde_json::to_value(&env).unwrap(),
        Some("sec-agy-7591"),
    );
    let out = exec.process_command("cmd:sec-agy", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    queue(&owner, "cmd:list-2", OP_SETUP_LIST, "read", json!({ "refresh": true }), None);
    assert!(matches!(
        exec.process_command("cmd:list-2", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert!(has_stored_secret("agy", "GEMINI_API_KEY"));
    assert!(!has_stored_secret("opencode", "GEMINI_API_KEY"));
    assert!(!has_stored_secret("acp", "GEMINI_API_KEY"));
    assert!(!has_stored_secret("gemini", "GEMINI_API_KEY"));
    assert_eq!(proj("agy")["state"], "ready");
    assert_eq!(proj("agy")["models_exposed"], true);

    // 3. Derived provider credential_mode updates independently via plugin.group.config.
    queue(
        &owner,
        "cmd:mode-agy",
        OP_PLUGIN_GROUP_CONFIG,
        "two_way",
        json!({ "group": "agy", "config": { "credential_mode": "api_key" } }),
        None,
    );
    let out = exec.process_command("cmd:mode-agy", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(proj("agy")["credential_mode"], "api_key");
    assert_eq!(proj("acp")["credential_mode"], "auto");

    // 4. setup.models rejects peer agent & non-provider plugins, adds/canonicalizes custom model,
    //    persists, and removes.
    queue(
        &owner,
        "cmd:nonprov-mod",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "helpertool", "action": "add", "model": "orphan-1" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:nonprov-mod", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { .. }
    ));
    assert!(
        !tmp.path().join("state").join("provider_models.json").exists(),
        "non-provider setup.models must not create provider_models.json"
    );
    queue(
        &peer,
        "cmd:peer-mod",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "agy", "action": "add", "model": "custom-1" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:peer-mod", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue(
        &owner,
        "cmd:add-mod",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "agy", "action": "add", "model": "custom-reasoning-1" }),
        None,
    );
    let out = exec.process_command("cmd:add-mod", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let agy_models: Vec<String> = proj("agy")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(agy_models.contains(&"agy/custom-reasoning-1".to_string()), "{agy_models:?}");
    assert!(agy_models.contains(&"agy/gemini-2.5-pro".to_string()), "{agy_models:?}");
    let gem_models: Vec<String> = proj("gemini")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(gem_models.contains(&"gemini/gemini-2.5-flash".to_string()), "{gem_models:?}");
    assert!(gem_models.contains(&"gemini/gemini-2.5-pro".to_string()), "{gem_models:?}");
    assert!(!gem_models.iter().any(|id| agy_models.contains(id)), "zero ID collision");

    queue(
        &owner,
        "cmd:rm-mod",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "agy", "action": "remove", "model": "agy/custom-reasoning-1" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:rm-mod", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert!(!proj("agy")["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "agy/custom-reasoning-1"));

    // 5. Generic ACP rejects shell/env/busybox wrappers & secret child_env, accepts valid
    //    preset='custom' + command/args/child_env, and keeps binaries[0].binary path-free.
    for (cid, bad_cfg) in [
        ("cmd:acp-bad", json!({ "command": "bash", "child_env": { "LD_PRELOAD": "x" } })),
        ("cmd:acp-env", json!({ "command": "/usr/bin/env", "args": ["sh", "-c", "id"] })),
        ("cmd:acp-busy", json!({ "command": "busybox" })),
    ] {
        queue(
            &owner,
            cid,
            OP_PLUGIN_GROUP_CONFIG,
            "two_way",
            json!({ "group": "acp", "config": bad_cfg }),
            None,
        );
        assert!(
            matches!(
                exec.process_command(cid, &stop).await.unwrap(),
                CommandProcessOutcome::Failed { .. }
            ),
            "{cid} must fail closed"
        );
    }
    queue(
        &owner,
        "cmd:acp-en",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "acp", "enabled": true }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:acp-en", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    queue(
        &owner,
        "cmd:acp-ok",
        OP_PLUGIN_GROUP_CONFIG,
        "two_way",
        json!({
            "group": "acp",
            "config": {
                "preset": "custom",
                "command": "custom-acp-bin",
                "args": [],
                "child_env": { "ACP_LOG": "info" }
            }
        }),
        None,
    );
    let out = exec.process_command("cmd:acp-ok", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cfg_toml = fs::read_to_string(&cfg_path).unwrap();
    assert!(cfg_toml.contains("preset = \"custom\""), "{cfg_toml}");
    assert!(cfg_toml.contains("args = []"), "{cfg_toml}");
    let acp_proj = proj("acp");
    assert_eq!(acp_proj["custom_command"]["command"], "custom-acp-bin");
    assert_eq!(acp_proj["custom_command"]["child_env"], json!({ "ACP_LOG": "info" }));
    assert_eq!(acp_proj["binaries"][0]["binary"], "custom-acp");
    assert_eq!(acp_proj["state"], "ready", "{acp_proj}");
    assert_eq!(acp_proj["models_exposed"], true);

    // 6. Disabling agy drops models_exposed to false while leaving Generic ACP enabled & ready.
    queue(
        &owner,
        "cmd:dis-agy",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "agy", "enabled": false }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:dis-agy", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert!(!proj("agy")["models_exposed"].as_bool().unwrap_or(false));
    assert_eq!(proj("acp")["models_exposed"], true);

    // 7. Clearing Generic ACP command removes preset, command, and args together.
    queue(
        &owner,
        "cmd:acp-clear",
        OP_PLUGIN_GROUP_CONFIG,
        "two_way",
        json!({
            "group": "acp",
            "config": {
                "preset": null,
                "command": null,
                "args": null,
                "child_env": {}
            }
        }),
        None,
    );
    let out = exec.process_command("cmd:acp-clear", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cleared_toml = fs::read_to_string(&cfg_path).unwrap();
    assert!(!cleared_toml.contains("preset ="), "{cleared_toml}");
    assert!(!cleared_toml.contains("command ="), "{cleared_toml}");
    assert!(!cleared_toml.contains("args ="), "{cleared_toml}");
    assert!(!proj("acp")["models_exposed"].as_bool().unwrap_or(false));
}

#[tokio::test]
async fn setup_models_auto_default_set_default_toggle_and_reconcile() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::tempdir().expect("tempdir");
    let builtin_root = tmp.path().join("builtins");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").unwrap();
    let write_manifest = |name: &str, content: &str| {
        let dir = builtin_root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.toml"), content).unwrap();
    };
    write_manifest(
        "acp",
        r#"
name = "acp"
version = "0.1.0"
default_enabled = false
description = "ACP provider"

[contracts]
agent_runtime = 1

[[groups]]
name = "acp"
scope = "agent"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://example.com/acp"
require_any_binary = true

[[setup.requires_binaries]]
name = "AGY CLI"
binary = "agy"
optional = true

[setup.auth]
label = "ACP CLI account"
login_cmd = ["agy", "acp", "--login"]

[setup.auth.presets.agy]
label = "AGY CLI OAuth"
login_cmd = ["agy", "acp", "--login"]
provider_home = "agy"

[[setup.secrets]]
key = "GEMINI_API_KEY"
label = "Gemini API Key"
optional = true
"#,
    );
    for (name, key) in [
        ("claude", "ANTHROPIC_API_KEY"),
        ("codex", "OPENAI_API_KEY"),
        ("gemini", "GEMINI_API_KEY"),
    ] {
        let auth_block = if name == "claude" {
            "\n[setup.auth]\nlabel = \"Claude CLI\"\nlogin_cmd = [\"claude\", \"auth\", \"login\"]\nprobe_cmd = [\"claude\", \"auth\", \"status\"]\n"
        } else {
            ""
        };
        let opt = if name == "claude" { "\noptional = true" } else { "" };
        write_manifest(
            name,
            &format!(
                r#"
name = "{name}"
version = "0.1.0"
default_enabled = false
description = "{name} provider"

[contracts]
model_provider = 1

[[groups]]
name = "{name}"
scope = "agent"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://example.com/{name}"
{auth_block}
[[setup.secrets]]
key = "{key}"
label = "{key}"{opt}
"#
            ),
        );
    }

    struct ToggleAuthProbe {
        claude_authed: Arc<AtomicBool>,
    }
    impl SetupProbe for ToggleAuthProbe {
        fn has_binary(&self, name: &str) -> bool {
            matches!(name, "claude" | "codex" | "agy")
        }
        fn probe_binary(
            &self,
            decl: &impromptu_core::plugin::SetupBinaryDecl,
            override_path: Option<&str>,
        ) -> BinaryProbeOutcome {
            let bin = override_path.unwrap_or_else(|| decl.effective_binary());
            if matches!(bin, "claude" | "codex" | "agy") {
                BinaryProbeOutcome::Found {
                    path: format!("/usr/local/bin/{bin}"),
                    version_output: format!("{bin} 1.0.0"),
                }
            } else {
                BinaryProbeOutcome::Missing
            }
        }
        fn probe_auth(
            &self,
            plugin: &str,
            _decl: &impromptu_core::plugin::SetupAuthDecl,
        ) -> AuthProbeOutcome {
            if plugin == "claude" && self.claude_authed.load(Ordering::SeqCst) {
                AuthProbeOutcome::Authenticated {
                    detail: Some("signed in".into()),
                }
            } else {
                AuthProbeOutcome::Unauthenticated { detail: None }
            }
        }
    }

    let claude_authed = Arc::new(AtomicBool::new(false));
    let secret_store = Arc::new(
        SecretStore::vault_only(tmp.path().join("state")).with_env_fallback(false),
    );
    let mut rt = PluginCommandRuntime::default()
        .with_config_path(Some(cfg_path.clone()))
        .with_secret_store(Arc::clone(&secret_store))
        .with_probe(Arc::new(ToggleAuthProbe {
            claude_authed: Arc::clone(&claude_authed),
        }))
        .with_executor(Arc::new(FakeExec));
    rt.builtin_plugin_roots = vec![builtin_root];
    let rt = Arc::new(rt);

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::clone(&rt)).expect("register");
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner("human:owner").unwrap();
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("agent schemas");
    let backend = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "lead",
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            Some("lead".into()),
            "boot-7621",
        ),
        backend,
        Arc::new(reg),
    );
    let stop = CancellationToken::new();
    let owner = Caller::new("human:owner");

    let run = |id: &str, op: &str, door: &str, params: Value| {
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: owner.principal.clone(),
                        body: json!({
                            "op": op,
                            "door": door,
                            "params": params,
                            "created_at_ms": store.now_ms(),
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: id.into(),
                        dst: Handle::parse(HOST_SEAL_KEY_WRITER_PRINCIPAL).unwrap(),
                        kind: Some("assigned_to".into()),
                    },
                ],
            )
            .expect("queue");
    };
    let proj = |p: &str| -> Value {
        store
            .node_get(&format!("plugin_setup:{p}"))
            .unwrap()
            .unwrap_or_else(|| panic!("missing plugin_setup:{p}"))
            .body
    };
    let active_in = |p: &str| -> Vec<String> {
        proj(p)["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["is_active_default"] == true)
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let read_cfg_default = || -> Option<String> {
        let root = impromptu_services::plugin_setup::load_merged_config_root(Some(&cfg_path), None)
            .unwrap()?;
        impromptu_services::plugin_config::read_models_default(&root)
    };

    // 1. Fresh config: setup.list stays strictly read-only.
    run("cmd:7621-list", OP_SETUP_LIST, "read", json!({}));
    assert!(matches!(
        exec.process_command("cmd:7621-list", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), "");

    // 2. set_default on disabled codex stores only per-provider default, never [models].default.
    run(
        "cmd:7621-codex-def-off",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "codex", "action": "set_default", "model": "codex/gpt-5.4" }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-codex-def-off", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default(), None);
    let codex_res = store.node_get("cmd:7621-codex-def-off").unwrap().unwrap().body;
    assert!(codex_res.pointer("/result/note").and_then(Value::as_str).is_some());

    // 3. Enabling unauthenticated claude does not write [models].default; signing in and polling
    //    setup.auth_status auto-configures claude/sonnet and emits plugin.setup_updated.
    run(
        "cmd:7621-en-claude",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "claude", "enabled": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-en-claude", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default(), None);

    claude_authed.store(true, Ordering::SeqCst);
    run(
        "cmd:7621-auth-claude",
        OP_SETUP_AUTH_STATUS,
        "read",
        json!({ "plugin": "claude", "refresh": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-auth-claude", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default().as_deref(), Some("claude/sonnet"));
    assert_eq!(active_in("claude"), vec!["claude/sonnet"]);
    let evs = store.events_since(0, Some(500)).unwrap();
    assert!(evs.iter().any(|e| {
        e.kind == "plugin.setup_updated"
            && e.payload["plugin"] == "claude"
            && e.payload["action"] == "auth_status"
    }));

    // 4. Enabling ready codex, gemini, and agy preserves existing [models].default.
    secret_store
        .set_secret("OPENAI_API_KEY", "test-codex-key", SetSecretOptions::for_plugin("codex"))
        .unwrap();
    secret_store
        .set_secret("GEMINI_API_KEY", "test-gemini-key", SetSecretOptions::for_plugin("gemini"))
        .unwrap();
    secret_store
        .set_secret("GEMINI_API_KEY", "test-agy-key", SetSecretOptions::for_plugin("agy"))
        .unwrap();
    for p in ["codex", "gemini", "agy"] {
        let cid = format!("cmd:7621-en-{p}");
        run(&cid, OP_SETUP_TOGGLE_PLUGIN, "two_way", json!({ "plugin": p, "enabled": true }));
        assert!(matches!(
            exec.process_command(&cid, &stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));
    }
    assert_eq!(read_cfg_default().as_deref(), Some("claude/sonnet"));

    // 5. Explicit set_default on ready gemini switches [models].default & clears claude's badge.
    run(
        "cmd:7621-gem-def",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "gemini", "action": "set_default", "model": "gemini/gemini-2.5-pro" }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-gem-def", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default().as_deref(), Some("gemini/gemini-2.5-pro"));
    assert_eq!(active_in("gemini"), vec!["gemini/gemini-2.5-pro"]);
    assert!(active_in("claude").is_empty());

    // 6. Toggling off the active default reassigns to the next enabled model on gemini.
    run(
        "cmd:7621-gem-off",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "gemini", "action": "toggle", "model": "gemini/gemini-2.5-pro", "enabled": false }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-gem-off", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default().as_deref(), Some("gemini/gemini-2.5-flash"));
    assert!(proj("gemini")["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "gemini/gemini-2.5-pro" && m["enabled"] == false));

    // 7. Adding custom agy model, setting it as default, then removing it reassigns to agy/default.
    for (cid, params) in [
        ("cmd:7621-agy-add", json!({ "plugin": "agy", "action": "add", "model": "custom-x" })),
        ("cmd:7621-agy-def", json!({ "plugin": "agy", "action": "set_default", "model": "agy/custom-x" })),
        ("cmd:7621-agy-rm", json!({ "plugin": "agy", "action": "remove", "model": "agy/custom-x" })),
    ] {
        run(cid, OP_SETUP_MODELS, "two_way", params);
        assert!(matches!(
            exec.process_command(cid, &stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));
    }
    assert_eq!(read_cfg_default().as_deref(), Some("agy/default"));

    // 8. Toggling off all models on agy sets models_exposed=false and falls back to claude/sonnet.
    let agy_ids: Vec<String> = proj("agy")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    for (i, mid) in agy_ids.iter().enumerate() {
        let cid = format!("cmd:7621-agy-tog-{i}");
        run(
            &cid,
            OP_SETUP_MODELS,
            "two_way",
            json!({ "plugin": "agy", "action": "toggle", "model": mid, "enabled": false }),
        );
        assert!(matches!(
            exec.process_command(&cid, &stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));
    }
    assert!(!proj("agy")["models_exposed"].as_bool().unwrap_or(false));
    assert_eq!(read_cfg_default().as_deref(), Some("claude/sonnet"));

    // 9. Disabling all remaining ready providers clears [models].default and never writes
    //    `default_model` into any `[plugins.*]` table.
    for p in ["claude", "codex", "gemini", "agy"] {
        let cid = format!("cmd:7621-dis-{p}");
        run(&cid, OP_SETUP_TOGGLE_PLUGIN, "two_way", json!({ "plugin": p, "enabled": false }));
        assert!(matches!(
            exec.process_command(&cid, &stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));
        let res = store.node_get(&cid).unwrap().unwrap().body["result"].clone();
        assert_eq!(
            res["active_default_model"],
            read_cfg_default().map_or(Value::Null, Value::String),
            "toggle response for disabling {p} must echo reconciled active_default_model: {res}"
        );
    }
    assert_eq!(read_cfg_default(), None);
    let final_toml = fs::read_to_string(&cfg_path).unwrap();
    assert!(!final_toml.contains("default_model"), "{final_toml}");

    // 10. Explicit [agents.lead].model is preserved on auto-assign, and updated on set_default.
    fs::write(&cfg_path, "[agents.lead]\nmodel = \"claude/opus\"\n").unwrap();
    run(
        "cmd:7621-en-claude-2",
        OP_SETUP_TOGGLE_PLUGIN,
        "two_way",
        json!({ "plugin": "claude", "enabled": true }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-en-claude-2", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(read_cfg_default(), None);
    assert_eq!(active_in("claude"), vec!["claude/opus"]);

    run(
        "cmd:7621-claude-def-2",
        OP_SETUP_MODELS,
        "two_way",
        json!({ "plugin": "claude", "action": "set_default", "model": "claude/sonnet" }),
    );
    assert!(matches!(
        exec.process_command("cmd:7621-claude-def-2", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let root = impromptu_services::plugin_setup::load_merged_config_root(Some(&cfg_path), None)
        .unwrap()
        .unwrap();
    assert_eq!(
        impromptu_services::plugin_config::read_explicit_default_model(&root).as_deref(),
        Some("claude/sonnet")
    );
}

#[tokio::test]
async fn shared_provenance_ec1_client_op_id_door_and_strict_actor() {
    let h = SvcHarness::new();
    h.overlay.seed_member("human:alice", "owner", "active");
    let handler = h.reg.resolve(OP_PLUGIN_SETUP_VERIFY).unwrap();
    let params = json!({ "plugin": "demo" });

    // Unchanged client_op_id (present, absent, or null) succeeds after executor claim.
    for (slug, cid) in [
        ("present", Some(json!("op-keep-1"))),
        ("absent", None),
        ("null", Some(Value::Null)),
    ] {
        let cmd_id = format!("cmd:sp-cid-ok-{slug}");
        let mut body = json!({
            "op": OP_PLUGIN_SETUP_VERIFY,
            "door": "two_way",
            "params": params,
        });
        if let Some(v) = cid {
            body["client_op_id"] = v;
        }
        h.raw_queue("human:alice", &cmd_id, body);
        simulate_executor_claim(&h.overlay, &cmd_id);
        let mut ctx = h.direct_ctx(&cmd_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay);
        if slug == "present" {
            ctx.client_op_id = Some("op-keep-1".into());
        }
        handler
            .execute(&ctx, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{cmd_id} should succeed: {e:?}"));
    }

    // Post-claim client_op_id tampering (mutate, inject, or clear) fails closed.
    for (slug, initial, patched) in [
        ("mutate", Some(json!("op-1")), json!("op-2")),
        ("inject", None, json!("op-injected")),
        ("clear", Some(json!("op-1")), Value::Null),
    ] {
        let cmd_id = format!("cmd:sp-cid-tamper-{slug}");
        let mut body = json!({
            "op": OP_PLUGIN_SETUP_VERIFY,
            "door": "two_way",
            "params": params,
        });
        if let Some(v) = initial {
            body["client_op_id"] = v;
        }
        h.raw_queue("human:alice", &cmd_id, body);
        simulate_executor_claim(&h.overlay, &cmd_id);
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PatchNode {
                    id: cmd_id.clone(),
                    patch: json!({ "client_op_id": patched }),
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("patch client_op_id");
        let err = handler
            .execute(
                &h.direct_ctx(&cmd_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                params.clone(),
            )
            .await
            .expect_err(&format!("{cmd_id} must reject client_op_id tamper"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
        assert!(
            err.message.contains("pinned command fields"),
            "{cmd_id}: {err:?}"
        );
    }

    // Live node.body client_op_id divergence without matching event fails closed.
    let drift_id = "cmd:sp-cid-live-drift";
    h.raw_queue(
        "human:alice",
        drift_id,
        json!({
            "op": OP_PLUGIN_SETUP_VERIFY,
            "door": "two_way",
            "params": params,
            "client_op_id": "op-orig",
        }),
    );
    let mut drifted = h.store.node_get(drift_id).unwrap().unwrap();
    drifted.body["client_op_id"] = json!("op-drifted");
    h.overlay
        .set_node_override(drift_id, NodeOverride::Node(drifted));
    let err = handler
        .execute(
            &h.direct_ctx(drift_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
            params.clone(),
        )
        .await
        .expect_err("live client_op_id drift must fail");
    assert_eq!(err.code, E_APPROVAL_REQUIRED, "{err:?}");
    assert!(
        err.message.contains("live body does not match pinned"),
        "{err:?}"
    );
    h.overlay.clear_node_override(drift_id);

    // cmd.door != ctx.door fails closed on Read and TwoWay commands.
    for (slug, op, node_door, ctx_door, op_params) in [
        ("tw-vs-read", OP_PLUGIN_SETUP_VERIFY, "two_way", DoorClass::Read, params.clone()),
        ("read-vs-tw", OP_PLUGIN_SETUP_VERIFY, "read", DoorClass::TwoWay, params.clone()),
        ("tw-vs-ow", OP_PLUGIN_SETUP_VERIFY, "two_way", DoorClass::OneWay, params.clone()),
        ("list-vs-tw", OP_SETUP_LIST, "read", DoorClass::TwoWay, json!({})),
    ] {
        let cmd_id = format!("cmd:sp-door-{slug}");
        h.raw_queue(
            "human:alice",
            &cmd_id,
            json!({ "op": op, "door": node_door, "params": op_params }),
        );
        let err = h
            .reg
            .resolve(op)
            .unwrap()
            .execute(&h.direct_ctx(&cmd_id, op, ctx_door), op_params)
            .await
            .expect_err(&format!("{cmd_id} must reject door mismatch"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
        assert!(
            err.message.contains("does not match context door"),
            "{cmd_id}: {err:?}"
        );
    }

    // Whitespace-padded ev.actor fails closed with non-canonical actor error.
    let pad_id = "cmd:sp-padded-actor";
    h.raw_queue_two_way("human:alice", pad_id, OP_PLUGIN_SETUP_VERIFY, &params);
    for padded in [" human:alice", "human:alice ", "\thuman:alice\t"] {
        h.overlay.set_events_override(
            pad_id,
            EventsOverride::Replace(vec![StoreEvent {
                seq: 1,
                kind: StoreEventKind::NodePut.as_str().into(),
                actor: padded.into(),
                target: pad_id.into(),
                payload: json!({
                    "id": pad_id,
                    "tags": ["agent_command", "status:queued"],
                    "owner": "human:alice",
                    "version": 1,
                    "body": {
                        "op": OP_PLUGIN_SETUP_VERIFY,
                        "door": "two_way",
                        "params": params,
                    },
                }),
                created_at: 1,
                client_op_id: None,
            }]),
        );
        let err = handler
            .execute(
                &h.direct_ctx(pad_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                params.clone(),
            )
            .await
            .expect_err(&format!("padded actor {padded:?} must fail"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{padded:?}: {err:?}");
        assert!(
            err.message.contains("non-canonical actor"),
            "{padded:?}: {err:?}"
        );
    }
}

#[tokio::test]
async fn shared_provenance_ec2_single_read_approval_and_door_classes() {
    let h = SvcHarness::new();
    seed_standard_roster(&h.overlay);
    let now_ms = h.store.now_ms();

    // All 17 registered services handlers preserve their expected door classes.
    let expected_doors = [
        (OP_PLUGIN_SETUP_INSTALL, DoorClass::OneWay),
        (OP_PLUGIN_SETUP_UNINSTALL, DoorClass::OneWay),
        (OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
        (OP_PLUGIN_SETUP_AUTH, DoorClass::TwoWay),
        (OP_PLUGIN_SETUP_AUTH_CANCEL, DoorClass::TwoWay),
        (OP_PLUGIN_TOGGLE, DoorClass::TwoWay),
        (OP_PLUGIN_RESTART, DoorClass::TwoWay),
        (OP_PLUGIN_DELETE, DoorClass::OneWay),
        (OP_PLUGIN_GROUP_TOGGLE, DoorClass::TwoWay),
        (OP_PLUGIN_GROUP_CONFIG, DoorClass::TwoWay),
        (OP_SETUP_LIST, DoorClass::Read),
        (OP_SETUP_AUTH_STATUS, DoorClass::Read),
        (OP_SETUP_TOGGLE_PLUGIN, DoorClass::TwoWay),
        (OP_SETUP_SECRET_SET_SEALED, DoorClass::TwoWay),
        (OP_SETUP_SECRET_DELETE, DoorClass::OneWay),
        (OP_SETUP_AUTH_CALLBACK_SEALED, DoorClass::TwoWay),
        (OP_SETUP_MODELS, DoorClass::TwoWay),
    ];
    for (op, door) in expected_doors {
        let handler = h.reg.resolve(op).unwrap_or_else(|| panic!("missing {op}"));
        assert_eq!(handler.min_door(), door, "{op} door mismatch");
    }

    // All 4 OneWay ops read the approval node exactly once and enforce Owner min_approver_role.
    for (slug, op, params) in [
        (
            "install",
            OP_PLUGIN_SETUP_INSTALL,
            json!({ "plugin": "demo", "binary": "demo-cli" }),
        ),
        (
            "uninstall",
            OP_PLUGIN_SETUP_UNINSTALL,
            json!({ "plugin": "demo", "binary": "demo-cli" }),
        ),
        ("delete", OP_PLUGIN_DELETE, json!({ "plugin": "demo" })),
        (
            "sec-del",
            OP_SETUP_SECRET_DELETE,
            json!({ "plugin": "demo", "key": "DEMO_API_TOKEN" }),
        ),
    ] {
        let handler = h.reg.resolve(op).unwrap();
        let sha = sha256_hex_json(&params);

        let ok_cmd = format!("cmd:sp-ow-ok-{slug}");
        let ok_appr = format!("approval:{ok_cmd}");
        commit_raw_approval(
            &h.overlay,
            "human:alice",
            &ok_appr,
            json!({ "command_id": ok_cmd, "op": op, "params_sha256": sha }),
        );
        h.raw_queue(
            "agent:peer",
            &ok_cmd,
            json!({
                "op": op,
                "door": "one_way",
                "params": params,
                "approval": { "approved_by": "human:alice", "approval_ref": ok_appr },
            }),
        );
        h.overlay.reset_node_get_calls();
        handler
            .execute(&h.direct_ctx(&ok_cmd, op, DoorClass::OneWay), params.clone())
            .await
            .unwrap_or_else(|e| panic!("{ok_cmd} should succeed: {e:?}"));
        assert_eq!(
            h.overlay.node_get_calls(&ok_appr),
            1,
            "{op} must perform exactly one node_get on approval node"
        );
        assert_eq!(
            h.overlay.node_get_calls(POLICY_RBAC),
            0,
            "{op} must not read policy:rbac when store_members is populated"
        );
        if op == OP_PLUGIN_DELETE {
            h.reseed_demo_plugin();
        }

        for (kind, role, nested) in [
            ("top-member", "member", false),
            ("top-admin", "admin", false),
            ("nested-member", "member", true),
            ("nested-admin", "admin", true),
        ] {
            let bad_cmd = format!("cmd:sp-ow-{slug}-{kind}");
            let bad_appr = format!("approval:{bad_cmd}");
            let appr_body = if nested {
                json!({
                    "command_id": bad_cmd,
                    "op": op,
                    "params_sha256": sha,
                    "approval_policy": {
                        "rule": "first",
                        "min_approver_role": role,
                        "candidate_approvers": ["human:alice"],
                    },
                })
            } else {
                json!({
                    "command_id": bad_cmd,
                    "op": op,
                    "params_sha256": sha,
                    "min_approver_role": role,
                })
            };
            commit_raw_approval(&h.overlay, "human:alice", &bad_appr, appr_body);
            if nested {
                commit_raw_vote(&h.overlay, &bad_appr, "human:alice", op, &sha, now_ms);
            }
            h.raw_queue(
                "agent:peer",
                &bad_cmd,
                json!({
                    "op": op,
                    "door": "one_way",
                    "params": params,
                    "approval": { "approved_by": "human:alice", "approval_ref": bad_appr },
                }),
            );
            h.overlay.reset_node_get_calls();
            let err = handler
                .execute(&h.direct_ctx(&bad_cmd, op, DoorClass::OneWay), params.clone())
                .await
                .expect_err(&format!("{bad_cmd} must reject min_approver_role < owner"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{bad_cmd}: {err:?}");
            assert_eq!(
                h.overlay.node_get_calls(&bad_appr),
                1,
                "{bad_cmd} must perform exactly one node_get on approval node"
            );
        }
    }

    // plugin.setup.auth and plugin.setup.auth.cancel stay TwoWay (no OneWay approval) and
    // require an active human Owner.
    for (slug, op, params) in [
        (
            "auth",
            OP_PLUGIN_SETUP_AUTH,
            json!({ "plugin": "demo", "action": "device_login" }),
        ),
        ("cancel", OP_PLUGIN_SETUP_AUTH_CANCEL, json!({ "plugin": "demo" })),
    ] {
        let handler = h.reg.resolve(op).unwrap();
        for (idx, denied) in ["human:admin", "human:member", "agent:peer"]
            .into_iter()
            .enumerate()
        {
            let cmd_id = format!("cmd:sp-{slug}-deny-{idx}");
            h.raw_queue_two_way(denied, &cmd_id, op, &params);
            let err = handler
                .execute(&h.direct_ctx(&cmd_id, op, DoorClass::TwoWay), params.clone())
                .await
                .expect_err(&format!("{cmd_id} must reject {denied}"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
        }
        let ok_id = format!("cmd:sp-{slug}-owner");
        h.raw_queue_two_way("human:alice", &ok_id, op, &params);
        match handler
            .execute(&h.direct_ctx(&ok_id, op, DoorClass::TwoWay), params)
            .await
        {
            Ok(_) => {}
            Err(e) if op == OP_PLUGIN_SETUP_AUTH_CANCEL => {
                assert_eq!(e.code, E_INVALID_COMMAND, "{ok_id}: {e:?}");
            }
            Err(e) => panic!("{ok_id} failed: {e:?}"),
        }
    }
}

#[tokio::test]
async fn shared_provenance_ec3_pre_claim_actor_delta_and_body_omitted() {
    let h = SvcHarness::new();
    seed_standard_roster(&h.overlay);

    // Non-owner human:* mutating a store-owned or agent-owned Read/TwoWay command pre-claim
    // fails on provenance (not merely the non-human owner check).
    for (owner_slug, owner) in [("store", STORE_PRINCIPAL), ("agent", "agent:peer")] {
        for (op_slug, op, door_str, door, params) in [
            ("read", OP_SETUP_LIST, "read", DoorClass::Read, json!({})),
            (
                "tw",
                OP_PLUGIN_SETUP_VERIFY,
                "two_way",
                DoorClass::TwoWay,
                json!({ "plugin": "demo" }),
            ),
        ] {
            let cmd_id = format!("cmd:sp-pre-{owner_slug}-{op_slug}");
            h.raw_queue(
                owner,
                &cmd_id,
                json!({ "op": op, "door": door_str, "params": params }),
            );
            h.overlay
                .inner
                .commit_with_meta(
                    "human:alice",
                    &[],
                    &[CommitOp::PatchNode {
                        id: cmd_id.clone(),
                        patch: json!({ "note": "human-edit" }),
                        actor: "human:alice".into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("human pre-claim patch");
            let err = h
                .reg
                .resolve(op)
                .unwrap()
                .execute(&h.direct_ctx(&cmd_id, op, door), params)
                .await
                .expect_err(&format!("{cmd_id} must fail"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
            assert!(
                err.message.contains("mutated by unauthorized actor before claim"),
                "{cmd_id} must fail on provenance, got: {err:?}"
            );
        }
    }

    // Human attaching approval to an agent-owned OneWay command pre-claim succeeds.
    let ow_params = json!({ "plugin": "demo", "binary": "demo-cli" });
    let ow_sha = sha256_hex_json(&ow_params);
    let ow_cmd = "cmd:sp-pre-agent-ow-ok";
    let ow_appr = "approval:cmd:sp-pre-agent-ow-ok";
    h.raw_queue(
        "agent:peer",
        ow_cmd,
        json!({ "op": OP_PLUGIN_SETUP_INSTALL, "door": "one_way", "params": ow_params }),
    );
    commit_raw_approval(
        &h.overlay,
        "human:alice",
        ow_appr,
        json!({
            "command_id": ow_cmd,
            "op": OP_PLUGIN_SETUP_INSTALL,
            "params_sha256": ow_sha,
        }),
    );
    h.overlay
        .inner
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::PatchNode {
                id: ow_cmd.into(),
                patch: json!({
                    "approval": { "approved_by": "human:alice", "approval_ref": ow_appr }
                }),
                actor: "human:alice".into(),
            }],
            &CommitMeta::default(),
        )
        .expect("human attach approval");
    h.reg
        .resolve(OP_PLUGIN_SETUP_INSTALL)
        .unwrap()
        .execute(
            &h.direct_ctx(ow_cmd, OP_PLUGIN_SETUP_INSTALL, DoorClass::OneWay),
            ow_params,
        )
        .await
        .expect("human-attached approval on agent OneWay command should succeed");

    // Malformed / non-status post-claim tag deltas and body_omitted: true fail closed.
    let vparams = json!({ "plugin": "demo" });
    let verify_handler = h.reg.resolve(OP_PLUGIN_SETUP_VERIFY).unwrap();
    let delta_id = "cmd:sp-bad-delta";
    h.raw_queue_two_way("human:alice", delta_id, OP_PLUGIN_SETUP_VERIFY, &vparams);
    let mut v3 = h.store.node_get(delta_id).unwrap().unwrap();
    v3.version = 3;
    v3.tags = vec!["agent_command".into(), "status:running".into()];
    v3.body["claimed_by"] = json!("agent:worker-svc");
    h.overlay
        .set_node_override(delta_id, NodeOverride::Node(v3));
    for bad_delta in [
        json!([]),
        json!("status:running"),
        json!([123]),
        json!(["note:extra"]),
        json!(["status:running", "role:owner"]),
    ] {
        h.overlay.set_events_override(
            delta_id,
            EventsOverride::Replace(vec![
                StoreEvent {
                    seq: 1,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "human:alice".into(),
                    target: delta_id.into(),
                    payload: json!({
                        "id": delta_id,
                        "tags": ["agent_command", "status:queued"],
                        "owner": "human:alice",
                        "version": 1,
                        "body": {
                            "op": OP_PLUGIN_SETUP_VERIFY,
                            "door": "two_way",
                            "params": vparams,
                        },
                    }),
                    created_at: 1,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 2,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "agent:worker-svc".into(),
                    target: delta_id.into(),
                    payload: json!({
                        "id": delta_id,
                        "tags": ["agent_command", "status:claimed"],
                        "owner": "human:alice",
                        "version": 2,
                        "body": {
                            "op": OP_PLUGIN_SETUP_VERIFY,
                            "door": "two_way",
                            "params": vparams,
                            "claimed_by": "agent:worker-svc",
                        },
                    }),
                    created_at: 2,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 3,
                    kind: StoreEventKind::NodeTagsAdded.as_str().into(),
                    actor: "agent:worker-svc".into(),
                    target: delta_id.into(),
                    payload: json!({
                        "id": delta_id,
                        "tags": ["agent_command", "status:running"],
                        "delta": bad_delta,
                        "version": 3,
                    }),
                    created_at: 3,
                    client_op_id: None,
                },
            ]),
        );
        let err = verify_handler
            .execute(
                &h.direct_ctx(delta_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                vparams.clone(),
            )
            .await
            .expect_err(&format!("bad delta {bad_delta} must fail"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{bad_delta}: {err:?}");
    }
    h.overlay.clear_node_override(delta_id);
    h.overlay
        .set_events_override(delta_id, EventsOverride::OmitBody);
    let omit_err = verify_handler
        .execute(
            &h.direct_ctx(delta_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
            vparams,
        )
        .await
        .expect_err("body_omitted must fail");
    assert_eq!(omit_err.code, E_APPROVAL_REQUIRED, "{omit_err:?}");
    assert!(omit_err.message.contains("body_omitted"), "{omit_err:?}");
}

#[tokio::test]
async fn shared_provenance_ec4_sealed_errors_tombstones_and_uniform_roster() {
    let vparams = json!({ "plugin": "demo" });
    let dummy_sealed = json!({ "invalid": true });

    // Empty roster (S = 0, no role:owner tag, no policy:rbac) fails closed.
    let h_empty = SvcHarness::new();
    let verify_empty = h_empty.reg.resolve(OP_PLUGIN_SETUP_VERIFY).unwrap();
    for (idx, who) in ["human:alice", "human:owner", "human:OWNER"]
        .into_iter()
        .enumerate()
    {
        let cmd_id = format!("cmd:sp-empty-{idx}");
        h_empty.raw_queue_two_way(who, &cmd_id, OP_PLUGIN_SETUP_VERIFY, &vparams);
        let err = verify_empty
            .execute(
                &h_empty.direct_ctx(&cmd_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                vparams.clone(),
            )
            .await
            .expect_err(&format!("empty roster must deny {who}"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{who}: {err:?}");
    }

    // Enabled policy:rbac roster is honored when store_members is empty, and overrides the
    // role:owner actor-node tag fallback (which applies only when both are absent).
    h_empty.overlay.seed_actor_node("human:tagged", &["role:owner"]);
    h_empty.overlay.set_node_override(
        POLICY_RBAC,
        NodeOverride::Node(Node {
            id: POLICY_RBAC.into(),
            tags: vec!["policy".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({
                "enabled": true,
                "roster": {
                    "owners": ["human:alice", "human:owner"],
                    "members": { "human:bob": "admin" },
                },
            }),
            version: 1,
            updated_at: 1,
            deleted: false,
        }),
    );
    for (idx, who, expect_ok) in [
        (0, "human:alice", true),
        (1, "human:owner", true),
        (2, "human:OWNER", false),
        (3, "human:bob", false),
        (4, "human:tagged", false),
    ] {
        let cmd_id = format!("cmd:sp-rbac-{idx}");
        h_empty.raw_queue_two_way(who, &cmd_id, OP_PLUGIN_SETUP_VERIFY, &vparams);
        let res = verify_empty
            .execute(
                &h_empty.direct_ctx(&cmd_id, OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                vparams.clone(),
            )
            .await;
        if expect_ok {
            assert!(res.is_ok(), "rbac roster should allow {who}: {res:?}");
        } else {
            assert_eq!(
                res.unwrap_err().code,
                E_APPROVAL_REQUIRED,
                "rbac roster should deny {who}"
            );
        }
    }

    // Populated store_members performs 0 policy:rbac reads and maps sealed-op denials to
    // E_SEALED_FORBIDDEN (403) vs E_APPROVAL_REQUIRED for tampered provenance / non-human owners.
    let h_pop = SvcHarness::new();
    seed_standard_roster(&h_pop.overlay);
    h_pop
        .overlay
        .set_node_override(POLICY_RBAC, NodeOverride::Err("must not read rbac".into()));
    h_pop.raw_queue_two_way("human:alice", "cmd:sp-pop-verify", OP_PLUGIN_SETUP_VERIFY, &vparams);
    h_pop.overlay.reset_node_get_calls();
    h_pop
        .reg
        .resolve(OP_PLUGIN_SETUP_VERIFY)
        .unwrap()
        .execute(
            &h_pop.direct_ctx("cmd:sp-pop-verify", OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
            vparams.clone(),
        )
        .await
        .expect("populated owner should succeed without reading policy:rbac");
    assert_eq!(h_pop.overlay.node_get_calls(POLICY_RBAC), 0);

    // Lowercase alias deleted tombstone also fails closed for mixed-case principal.
    h_pop.overlay.seed_member("human:AliceMix", "owner", "active");
    h_pop.overlay.set_node_override(
        "human:alicemix",
        NodeOverride::Node(raw_actor_node("human:alicemix", &[], true)),
    );
    h_pop.raw_queue_two_way("human:AliceMix", "cmd:sp-lc-tomb", OP_PLUGIN_SETUP_VERIFY, &vparams);
    assert_eq!(
        h_pop
            .reg
            .resolve(OP_PLUGIN_SETUP_VERIFY)
            .unwrap()
            .execute(
                &h_pop.direct_ctx("cmd:sp-lc-tomb", OP_PLUGIN_SETUP_VERIFY, DoorClass::TwoWay),
                vparams,
            )
            .await
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );

    for (slug, op) in [
        ("sec", OP_SETUP_SECRET_SET_SEALED),
        ("cb", OP_SETUP_AUTH_CALLBACK_SEALED),
    ] {
        let handler = h_pop.reg.resolve(op).unwrap();
        let make_ctx = |cmd_id: &str| {
            let mut ctx = h_pop.direct_ctx(cmd_id, op, DoorClass::TwoWay);
            ctx.client_op_id = Some(format!("op-{cmd_id}"));
            ctx
        };

        for (idx, who) in ["human:admin", "human:revoked", "human:owner", "human:OWNER"]
            .into_iter()
            .enumerate()
        {
            let cmd_id = format!("cmd:sp-sealed-{slug}-deny-{idx}");
            h_pop.raw_queue_two_way(who, &cmd_id, op, &dummy_sealed);
            h_pop.overlay.reset_node_get_calls();
            let err = handler
                .execute(&make_ctx(&cmd_id), dummy_sealed.clone())
                .await
                .unwrap_err();
            assert_eq!(err.code, E_SEALED_FORBIDDEN, "{cmd_id} ({who}): {err:?}");
            assert_eq!(
                err.details.as_ref().and_then(|d| d.get("status")),
                Some(&json!(403)),
                "{cmd_id}: {err:?}"
            );
            assert_eq!(h_pop.overlay.node_get_calls(POLICY_RBAC), 0);
        }

        // Deleted tombstone (even without revocation tags) -> E_SEALED_FORBIDDEN (403).
        let alice_cmd = format!("cmd:sp-sealed-{slug}-alice");
        h_pop.raw_queue_two_way("human:alice", &alice_cmd, op, &dummy_sealed);
        h_pop.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &[], true)),
        );
        let tomb_err = handler
            .execute(&make_ctx(&alice_cmd), dummy_sealed.clone())
            .await
            .unwrap_err();
        assert_eq!(tomb_err.code, E_SEALED_FORBIDDEN, "{alice_cmd}: {tomb_err:?}");
        assert_eq!(
            tomb_err.details.as_ref().and_then(|d| d.get("status")),
            Some(&json!(403))
        );
        h_pop.overlay.clear_node_override("human:alice");

        // Tampered provenance (post-claim client_op_id change) and non-human owner ->
        // E_APPROVAL_REQUIRED.
        let tamper_cmd = format!("cmd:sp-sealed-{slug}-tamper");
        h_pop.raw_queue(
            "human:alice",
            &tamper_cmd,
            json!({
                "op": op,
                "door": "two_way",
                "params": dummy_sealed,
                "client_op_id": "op-a",
            }),
        );
        simulate_executor_claim(&h_pop.overlay, &tamper_cmd);
        h_pop
            .overlay
            .inner
            .commit_with_meta(
                "agent:worker-svc",
                &[],
                &[CommitOp::PatchNode {
                    id: tamper_cmd.clone(),
                    patch: json!({ "client_op_id": "op-b" }),
                    actor: "agent:worker-svc".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("tamper sealed client_op_id");
        assert_eq!(
            handler
                .execute(&make_ctx(&tamper_cmd), dummy_sealed.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        let agent_cmd = format!("cmd:sp-sealed-{slug}-agent");
        h_pop.raw_queue_two_way("agent:peer", &agent_cmd, op, &dummy_sealed);
        assert_eq!(
            handler
                .execute(&make_ctx(&agent_cmd), dummy_sealed.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );
    }

    // Explicitly rostered exact human:owner passes sealed auth (while human:OWNER stays 403).
    h_pop.overlay.seed_member("human:owner", "owner", "active");
    let sec_handler = h_pop.reg.resolve(OP_SETUP_SECRET_SET_SEALED).unwrap();
    h_pop.raw_queue_two_way(
        "human:owner",
        "cmd:sp-sealed-rostered-owner",
        OP_SETUP_SECRET_SET_SEALED,
        &dummy_sealed,
    );
    let mut owner_ctx = h_pop.direct_ctx(
        "cmd:sp-sealed-rostered-owner",
        OP_SETUP_SECRET_SET_SEALED,
        DoorClass::TwoWay,
    );
    owner_ctx.client_op_id = Some("op-owner".into());
    assert_eq!(
        sec_handler
            .execute(&owner_ctx, dummy_sealed.clone())
            .await
            .unwrap_err()
            .code,
        E_SEALED_ENVELOPE_INVALID
    );
    h_pop.raw_queue_two_way(
        "human:OWNER",
        "cmd:sp-sealed-upper-owner",
        OP_SETUP_SECRET_SET_SEALED,
        &dummy_sealed,
    );
    let mut upper_ctx = h_pop.direct_ctx(
        "cmd:sp-sealed-upper-owner",
        OP_SETUP_SECRET_SET_SEALED,
        DoorClass::TwoWay,
    );
    upper_ctx.client_op_id = Some("op-upper".into());
    assert_eq!(
        sec_handler
            .execute(&upper_ctx, dummy_sealed)
            .await
            .unwrap_err()
            .code,
        E_SEALED_FORBIDDEN
    );
}
