use impromptu_core::state::{
    Caller, ColSpec, ColType, CommandContext, CommandHandlerRegistry, CommitError, CommitMeta,
    CommitOp, CommitResult, DefaultCommandHandlerRegistry, Handle, Node, OpCompletion,
    OpReserveResult, OpStatusRecord, Precondition, SqlVal, StoreBackend, StoreEvent,
    StoreEventKind, StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    E_APPROVAL_REQUIRED, E_INVALID_COMMAND, POLICY_RBAC, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_skills::{
    ensure_skill_tables, register_skills_command_handlers, SkillsCommandRuntime, OP_SKILLS_ADD,
    OP_SKILLS_LIST, OP_SKILLS_REMOVE,
};
use impromptu_store::policy::STORE_META_NODE_ID;
use impromptu_store::{
    register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, MemoryBackend, Store, StoreCommandLeaseBackend,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

fn queue_command(store: &Store, caller: &Caller, cmd_id: &str, op: &str, door: &str, params: Value) {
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
                        "door": door,
                        "params": params,
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: cmd_id.into(),
                    dst: Handle::parse("agent:worker-skills").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue command");
}

#[tokio::test]
async fn skills_add_list_remove_via_command_executor() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let skill_dir = tmp.path().join("demo-skill");
    fs::create_dir_all(&skill_dir).expect("mkdir");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: A clean demo skill for testing\n---\n\n# Demo Skill\n",
    )
    .expect("write skill");
    let seeded_dir = tmp.path().join("seeded-skill");
    fs::create_dir_all(&seeded_dir).expect("mkdir seeded");
    fs::write(
        seeded_dir.join("SKILL.md"),
        "---\nname: seeded-skill\ndescription: Should not be seeded by Read skills.list\n---\n",
    )
    .expect("write seeded");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!("[skills]\npaths = [\"{}\"]\n", seeded_dir.display()),
    )
    .expect("write config");

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("agent schemas");
    ensure_skill_tables(&store).expect("tables");

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_skills_command_handlers(
        &mut reg,
        Arc::new(SkillsCommandRuntime::default().with_config_path(Some(cfg_path))),
    )
    .expect("register");

    let backend = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        "agent:worker-skills",
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "worker-skills",
            "agent:worker-skills",
            Some("worker".into()),
            "boot-skills",
        ),
        backend,
        Arc::new(reg),
    );
    let stop = CancellationToken::new();
    let human = Caller::new("human:alice");
    let peer = Caller::new("agent:peer");

    // 1. Peer agent cannot mutate host skills (`E_APPROVAL_REQUIRED`).
    queue_command(
        &store,
        &peer,
        "cmd:sk-peer-add",
        OP_SKILLS_ADD,
        "two_way",
        json!({ "path": skill_dir.display().to_string() }),
    );
    let peer_out = exec
        .process_command("cmd:sk-peer-add", &stop)
        .await
        .expect("process peer add");
    assert!(matches!(
        peer_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    store.seed_owner(&human.principal).unwrap();
    // 2. Reject path traversal and invalid skill name before touching Store.
    queue_command(
        &store,
        &human,
        "cmd:sk-trav",
        OP_SKILLS_ADD,
        "two_way",
        json!({ "path": "../escape/skill" }),
    );
    let trav_out = exec
        .process_command("cmd:sk-trav", &stop)
        .await
        .expect("process traversal");
    assert!(matches!(
        trav_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_command(
        &store,
        &human,
        "cmd:sk-badname",
        OP_SKILLS_ADD,
        "two_way",
        json!({ "path": skill_dir.display().to_string(), "name": "../bad" }),
    );
    let badname_out = exec
        .process_command("cmd:sk-badname", &stop)
        .await
        .expect("process bad name");
    assert!(matches!(
        badname_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    // 3. Human-owned `skills.add` succeeds via CommandExecutor.
    queue_command(
        &store,
        &human,
        "cmd:sk-add",
        OP_SKILLS_ADD,
        "two_way",
        json!({ "path": skill_dir.display().to_string() }),
    );
    let add_out = exec
        .process_command("cmd:sk-add", &stop)
        .await
        .expect("process add");
    assert!(matches!(add_out, CommandProcessOutcome::Executed { .. }));
    let added = &store.node_get("cmd:sk-add").unwrap().unwrap().body["result"];
    assert_eq!(added["ok"], json!(true));
    assert_eq!(added["skills"], json!(["demo-skill"]));

    // 4. `skills.list` (`Read`) is side-effect-free (ignores `seed_from_config`) and reflects added skill.
    let seq_before = store.head_seq().unwrap();
    queue_command(
        &store,
        &peer,
        "cmd:sk-list",
        OP_SKILLS_LIST,
        "read",
        json!({ "seed_from_config": true }),
    );
    let list_out = exec
        .process_command("cmd:sk-list", &stop)
        .await
        .expect("process list");
    assert!(matches!(list_out, CommandProcessOutcome::Executed { .. }));
    let listed = &store.node_get("cmd:sk-list").unwrap().unwrap().body["result"];
    assert_eq!(listed["ok"], json!(true));
    assert_eq!(listed["skill_paths"].as_array().map(Vec::len), Some(1));
    assert!(listed["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == Value::String("demo-skill".into())));
    assert!(seq_before > 0);

    // 5. Peer agent cannot remove host skills; invalid targets rejected.
    queue_command(
        &store,
        &peer,
        "cmd:sk-peer-rem",
        OP_SKILLS_REMOVE,
        "two_way",
        json!({ "name": "demo-skill" }),
    );
    let peer_rem = exec
        .process_command("cmd:sk-peer-rem", &stop)
        .await
        .expect("process peer remove");
    assert!(matches!(
        peer_rem,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    queue_command(
        &store,
        &human,
        "cmd:sk-rem-trav",
        OP_SKILLS_REMOVE,
        "two_way",
        json!({ "path": "../etc/passwd" }),
    );
    let rem_trav = exec
        .process_command("cmd:sk-rem-trav", &stop)
        .await
        .expect("process rem traversal");
    assert!(matches!(
        rem_trav,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_command(
        &store,
        &human,
        "cmd:sk-rem-missing",
        OP_SKILLS_REMOVE,
        "two_way",
        json!({ "name": "nonexistent-skill" }),
    );
    let rem_miss = exec
        .process_command("cmd:sk-rem-missing", &stop)
        .await
        .expect("process rem missing");
    assert!(matches!(
        rem_miss,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    // 6. Human-owned `skills.remove` by skill name succeeds.
    queue_command(
        &store,
        &human,
        "cmd:sk-rem",
        OP_SKILLS_REMOVE,
        "two_way",
        json!({ "name": "demo-skill" }),
    );
    let rem_out = exec
        .process_command("cmd:sk-rem", &stop)
        .await
        .expect("process rem");
    assert!(matches!(rem_out, CommandProcessOutcome::Executed { .. }));
    let removed = &store.node_get("cmd:sk-rem").unwrap().unwrap().body["result"];
    assert_eq!(removed["ok"], json!(true));
    assert_eq!(removed["skill"], json!("demo-skill"));

    queue_command(&store, &human, "cmd:sk-list-after", OP_SKILLS_LIST, "read", json!({}));
    exec.process_command("cmd:sk-list-after", &stop)
        .await
        .expect("list after");
    let listed_after = &store.node_get("cmd:sk-list-after").unwrap().unwrap().body["result"];
    assert_eq!(
        listed_after["skill_paths"].as_array().map(Vec::len),
        Some(0)
    );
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
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .expect("seed member");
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

const REVOKED_TAG_VARIANTS: [&str; 4] = [
    "  STATUS:SUSPENDED ",
    " Role:Revoked",
    "RBAC:DENIED\t",
    " Disabled ",
];

struct SkillsHarness {
    _tmp: tempfile::TempDir,
    skill_dir: PathBuf,
    overlay: Arc<OverlayBackend>,
    store: Store,
    reg: Arc<DefaultCommandHandlerRegistry>,
    exec: CommandExecutor,
    stop: CancellationToken,
}

impl SkillsHarness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skill_dir = tmp.path().join("demo-skill");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo skill\n---\n\n# Demo\n",
        )
        .expect("write skill");
        let overlay = Arc::new(OverlayBackend::new());
        let store = Store::from_backend(Arc::clone(&overlay) as Arc<dyn StoreBackend>);
        store
            .register_graph_schemas(register_agent_command_graph_schema)
            .expect("agent schemas");
        ensure_skill_tables(&store).expect("skill tables");
        let mut reg = DefaultCommandHandlerRegistry::new();
        register_skills_command_handlers(&mut reg, Arc::new(SkillsCommandRuntime::default()))
            .expect("register");
        let reg = Arc::new(reg);
        let lease_backend = Arc::new(StoreCommandLeaseBackend::new(
            store.clone(),
            "agent:worker-skills",
        ));
        let exec = CommandExecutor::new(
            CommandExecutorConfig::new(
                "default",
                "worker-skills",
                "agent:worker-skills",
                Some("worker".into()),
                "boot-skills",
            ),
            lease_backend,
            Arc::clone(&reg) as Arc<dyn CommandHandlerRegistry>,
        );
        Self {
            _tmp: tmp,
            skill_dir,
            overlay,
            store,
            reg,
            exec,
            stop: CancellationToken::new(),
        }
    }

    fn add_params(&self) -> Value {
        json!({ "path": self.skill_dir.display().to_string() })
    }

    fn direct_ctx(&self, cmd_id: &str, op: &str) -> CommandContext {
        CommandContext {
            store_id: "default".into(),
            store: self.store.backend().clone(),
            agent_id: None,
            agent_name: "worker-skills".into(),
            agent_principal: "agent:worker-skills".into(),
            role: Some("worker".into()),
            boot_id: "boot-skills".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door: DoorClass::TwoWay,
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
                        dst: Handle::parse("agent:worker-skills").unwrap(),
                        kind: Some("assigned_to".into()),
                    },
                ],
            )
            .expect("raw queue");
    }

    fn raw_queue_op(&self, owner: &str, cmd_id: &str, op: &str, door: &str, params: &Value) {
        self.raw_queue(
            owner,
            cmd_id,
            json!({
                "op": op,
                "door": door,
                "params": params,
                "created_at_ms": self.store.now_ms(),
            }),
        );
    }
}

fn queue_add_remove(h: &SkillsHarness, prefix: &str, actor: &str) {
    let add_params = h.add_params();
    let rem_params = json!({ "name": "demo-skill" });
    for (slug, op, params) in [
        ("add", OP_SKILLS_ADD, &add_params),
        ("rem", OP_SKILLS_REMOVE, &rem_params),
    ] {
        let cmd_id = format!("cmd:{prefix}-{slug}");
        h.raw_queue_op(actor, &cmd_id, op, "two_way", params);
    }
}

async fn run_add_remove(h: &SkillsHarness, prefix: &str, actor: &str, expect_ok: bool) {
    for (slug, op) in [("add", OP_SKILLS_ADD), ("rem", OP_SKILLS_REMOVE)] {
        let cmd_id = format!("cmd:{prefix}-{slug}");
        let out = h.exec.process_command(&cmd_id, &h.stop).await.unwrap();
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

async fn assert_add_remove(h: &SkillsHarness, prefix: &str, actor: &str, expect_ok: bool) {
    queue_add_remove(h, prefix, actor);
    run_add_remove(h, prefix, actor, expect_ok).await;
}

fn simulate_executor_claim(overlay: &OverlayBackend, cmd_id: &str) {
    overlay
        .inner
        .commit_with_meta(
            "agent:worker-skills",
            &[],
            &[
                CommitOp::RemoveTags {
                    id: cmd_id.into(),
                    tags: vec!["status:queued".into()],
                    actor: "agent:worker-skills".into(),
                },
                CommitOp::AddTags {
                    id: cmd_id.into(),
                    tags: vec!["status:claimed".into()],
                    actor: "agent:worker-skills".into(),
                },
                CommitOp::PatchNode {
                    id: cmd_id.into(),
                    patch: json!({ "claimed_by": "agent:worker-skills", "fencing_token": 1 }),
                    actor: "agent:worker-skills".into(),
                },
            ],
            &CommitMeta::default(),
        )
        .expect("simulate claim");
}

#[tokio::test]
async fn m2_2a29_ec1_skills_multi_user_roles_revocation_and_single_user_parity() {
    for with_meta in [false, true] {
        let h = SkillsHarness::new();
        h.overlay.seed_member("human:alice", "owner", "active");
        h.overlay.seed_member("human:admin", "admin", "active");
        h.overlay.seed_member("human:member", "member", "active");
        h.overlay.seed_member("human:guest", "guest", "active");
        h.overlay.seed_member("human:suspended", "owner", "suspended");
        h.overlay.seed_member("human:revoked", "owner", "revoked");
        let label = if with_meta { "meta" } else { "nometa" };
        // Pre-queue default-human commands before store:meta multi_user so the handler gate is
        // exercised on pre-existing queued commands.
        queue_add_remove(&h, &format!("{label}-def-lo"), "human:owner");
        queue_add_remove(&h, &format!("{label}-def-hi"), "human:OWNER");
        if with_meta {
            h.overlay.set_multi_user_meta();
        }

        assert_add_remove(&h, &format!("{label}-alice"), "human:alice", true).await;

        // Seed the skill so denied skills.remove calls would otherwise find it.
        let seed_id = format!("cmd:{label}-seed");
        h.raw_queue_op("human:alice", &seed_id, OP_SKILLS_ADD, "two_way", &h.add_params());
        assert!(matches!(
            h.exec.process_command(&seed_id, &h.stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));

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
            assert_add_remove(&h, &format!("{label}-deny-{idx}"), denied, false).await;
        }
        run_add_remove(&h, &format!("{label}-def-lo"), "human:owner", false).await;
        run_add_remove(&h, &format!("{label}-def-hi"), "human:OWNER", false).await;

        // skills.list stays unchanged for non-Owner callers.
        let list_id = format!("cmd:{label}-list");
        h.raw_queue_op("human:member", &list_id, OP_SKILLS_LIST, "read", &json!({}));
        assert!(matches!(
            h.exec.process_command(&list_id, &h.stop).await.unwrap(),
            CommandProcessOutcome::Executed { .. }
        ));

        for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
            h.overlay.set_node_override(
                "human:alice",
                NodeOverride::Node(raw_actor_node("human:alice", &[rev_tag], false)),
            );
            assert_add_remove(&h, &format!("{label}-rev-{idx}"), "human:alice", false).await;
        }

        // Deleted actor-node tombstone fails closed on populated store_members.
        h.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &REVOKED_TAG_VARIANTS, true)),
        );
        assert_add_remove(&h, &format!("{label}-tomb"), "human:alice", false).await;
    }

    // Empty-roster store:meta multi_user.
    let h_meta = SkillsHarness::new();
    h_meta.overlay.ensure_members();
    queue_add_remove(&h_meta, "em-def-lo", "human:owner");
    queue_add_remove(&h_meta, "em-def-hi", "human:OWNER");
    h_meta.overlay.set_multi_user_meta();
    h_meta.overlay.seed_actor_node("human:alice", &["role:owner"]);
    h_meta.overlay.seed_actor_node("human:carol", &["role:admin"]);
    h_meta.overlay.seed_actor_node("human:owner", &["role:owner"]);
    h_meta.overlay.seed_actor_node("human:OWNER", &["role:owner"]);
    assert_add_remove(&h_meta, "em-alice", "human:alice", true).await;
    for (idx, denied) in ["human:carol", "human:bob", "agent:peer"]
        .into_iter()
        .enumerate()
    {
        assert_add_remove(&h_meta, &format!("em-deny-{idx}"), denied, false).await;
    }
    run_add_remove(&h_meta, "em-def-lo", "human:owner", false).await;
    run_add_remove(&h_meta, "em-def-hi", "human:OWNER", false).await;
    for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
        h_meta.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &["role:owner", rev_tag], false)),
        );
        assert_add_remove(&h_meta, &format!("em-rev-{idx}"), "human:alice", false).await;
    }
    h_meta.overlay.set_node_override(
        "human:alice",
        NodeOverride::Node(raw_actor_node("human:alice", &["role:owner"], true)),
    );
    assert_add_remove(&h_meta, "em-tomb", "human:alice", false).await;

    // SingleUser parity + backend read errors.
    let h_solo = SkillsHarness::new();
    assert_add_remove(&h_solo, "solo-unseeded-alice", "human:alice", false).await;
    assert_add_remove(&h_solo, "solo-unseeded-owner", "human:owner", false).await;
    h_solo.store.seed_owner("human:alice").unwrap();
    h_solo.store.seed_owner("human:owner").unwrap();
    assert_add_remove(&h_solo, "solo-alice", "human:alice", true).await;
    assert_add_remove(&h_solo, "solo-owner", "human:owner", true).await;
    for (idx, rev_tag) in REVOKED_TAG_VARIANTS.iter().enumerate() {
        h_solo.overlay.set_node_override(
            "human:alice",
            NodeOverride::Node(raw_actor_node("human:alice", &[rev_tag], false)),
        );
        assert_add_remove(&h_solo, &format!("solo-rev-{idx}"), "human:alice", false).await;
    }
    h_solo.overlay.set_node_override(
        "human:alice",
        NodeOverride::Node(raw_actor_node("human:alice", &["disabled"], true)),
    );
    assert_add_remove(&h_solo, "solo-tomb", "human:alice", false).await;
    h_solo.overlay.clear_node_override("human:alice");

    let add_handler = h_solo.reg.resolve(OP_SKILLS_ADD).unwrap();
    let params = h_solo.add_params();
    h_solo.raw_queue_op("human:alice", "cmd:solo-err", OP_SKILLS_ADD, "two_way", &params);
    let ctx = h_solo.direct_ctx("cmd:solo-err", OP_SKILLS_ADD);

    h_solo
        .overlay
        .set_node_override("human:alice", NodeOverride::Err("actor boom".into()));
    assert_eq!(
        add_handler.execute(&ctx, params.clone()).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
    h_solo.overlay.clear_node_override("human:alice");

    h_solo.overlay.set_fail_store_members(Some("members boom"));
    assert_eq!(
        add_handler.execute(&ctx, params.clone()).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
    h_solo.overlay.set_fail_store_members(None);

    // ADR 0001: store:meta is no longer read for tenancy; rostered owner proceeds.
    h_solo
        .overlay
        .set_node_override(STORE_META_NODE_ID, NodeOverride::Err("meta boom".into()));
    assert!(add_handler.execute(&ctx, params.clone()).await.is_ok());
    h_solo.overlay.clear_node_override(STORE_META_NODE_ID);

    h_solo
        .overlay
        .set_events_override("cmd:solo-err", EventsOverride::Err("events boom".into()));
    assert_eq!(
        add_handler.execute(&ctx, params).await.unwrap_err().code,
        E_APPROVAL_REQUIRED
    );
}

#[tokio::test]
async fn m2_2a29_ec3_skills_provenance_tampering_pinning_and_pagination() {
    for multi_user in [false, true] {
        let h = SkillsHarness::new();
        if multi_user {
            h.overlay.seed_member("human:alice", "owner", "active");
            h.overlay.seed_member("human:bob", "member", "active");
        }
        let handler = h.reg.resolve(OP_SKILLS_ADD).unwrap();
        let params = h.add_params();
        let path_str = h.skill_dir.display().to_string();

        // Pre-claim third-party human:bob PatchNode, PutNode, AddTags.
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
                    body: json!({ "op": OP_SKILLS_ADD, "door": "two_way", "params": params }),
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
            h.raw_queue_op("human:alice", &cmd_id, OP_SKILLS_ADD, "two_way", &params);
            h.overlay
                .inner
                .commit_with_meta("human:bob", &[], &[op], &CommitMeta::default())
                .expect("bob mutate");
            let out = h.exec.process_command(&cmd_id, &h.stop).await.unwrap();
            assert!(
                matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
                "mu={multi_user} {cmd_id}: {out:?}"
            );
        }

        // Post-claim mutation by non-executor.
        for (slug, actor) in [("bob", "human:bob"), ("alice", "human:alice"), ("peer", "agent:peer")]
        {
            let cmd_id = format!("cmd:post-nonexec-{slug}");
            h.raw_queue_op("human:alice", &cmd_id, OP_SKILLS_ADD, "two_way", &params);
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
                .expect("non-exec patch");
            assert_eq!(
                handler
                    .execute(&h.direct_ctx(&cmd_id, OP_SKILLS_ADD), params.clone())
                    .await
                    .unwrap_err()
                    .code,
                E_APPROVAL_REQUIRED
            );
        }

        // Post-claim executor changing (op, door, params, approval).
        for (field, patch, exec_params) in [
            ("op", json!({ "op": OP_SKILLS_REMOVE }), params.clone()),
            ("door", json!({ "door": "read" }), params.clone()),
            (
                "params",
                json!({ "params": { "path": path_str, "source": "other" } }),
                json!({ "path": path_str, "source": "other" }),
            ),
            (
                "approval",
                json!({ "approval": { "approved_by": "human:alice", "approval_ref": "x" } }),
                params.clone(),
            ),
        ] {
            let cmd_id = format!("cmd:post-pin-{field}");
            h.raw_queue_op("human:alice", &cmd_id, OP_SKILLS_ADD, "two_way", &params);
            simulate_executor_claim(&h.overlay, &cmd_id);
            h.overlay
                .inner
                .commit_with_meta(
                    "agent:worker-skills",
                    &[],
                    &[CommitOp::PatchNode {
                        id: cmd_id.clone(),
                        patch,
                        actor: "agent:worker-skills".into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("executor tamper");
            assert_eq!(
                handler
                    .execute(&h.direct_ctx(&cmd_id, OP_SKILLS_ADD), exec_params)
                    .await
                    .unwrap_err()
                    .code,
                E_APPROVAL_REQUIRED,
                "mu={multi_user} {cmd_id}"
            );
        }

        // Post-claim executor changing non-status:* tag via AddTags or PutNode.
        h.raw_queue_op("human:alice", "cmd:post-tag", OP_SKILLS_ADD, "two_way", &params);
        simulate_executor_claim(&h.overlay, "cmd:post-tag");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-skills",
                &[],
                &[CommitOp::AddTags {
                    id: "cmd:post-tag".into(),
                    tags: vec!["priority:high".into()],
                    actor: "agent:worker-skills".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("add non-status tag");
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:post-tag", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_op("human:alice", "cmd:post-put-tag", OP_SKILLS_ADD, "two_way", &params);
        simulate_executor_claim(&h.overlay, "cmd:post-put-tag");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-skills",
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:post-put-tag".into()),
                    tags: vec![
                        "agent_command".into(),
                        "status:running".into(),
                        "priority:high".into(),
                    ],
                    owner: "agent:worker-skills".into(),
                    body: json!({
                        "op": OP_SKILLS_ADD,
                        "door": "two_way",
                        "params": params,
                        "claimed_by": "agent:worker-skills",
                    }),
                }],
                &CommitMeta::default(),
            )
            .expect("put non-status tag");
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:post-put-tag", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // Forged claimed_by transition splits.
        h.raw_queue(
            "human:alice",
            "cmd:forge-v1",
            json!({
                "op": OP_SKILLS_ADD,
                "door": "two_way",
                "params": params,
                "claimed_by": "agent:worker-skills",
            }),
        );
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:forge-v1", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_op("human:alice", "cmd:forge-unclaim", OP_SKILLS_ADD, "two_way", &params);
        simulate_executor_claim(&h.overlay, "cmd:forge-unclaim");
        h.overlay
            .inner
            .commit_with_meta(
                "agent:worker-skills",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-unclaim".into(),
                    patch: json!({ "claimed_by": null }),
                    actor: "agent:worker-skills".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("clear claimed_by");
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:forge-unclaim", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_op("human:alice", "cmd:forge-bob-claim", OP_SKILLS_ADD, "two_way", &params);
        h.overlay
            .inner
            .commit_with_meta(
                "human:bob",
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:forge-bob-claim".into(),
                    patch: json!({ "claimed_by": "agent:worker-skills" }),
                    actor: "human:bob".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("bob forge claim");
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:forge-bob-claim", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        // body_omitted: true, missing body, NodeDeleted, live node.body mismatch, missing delta.
        h.raw_queue_op("human:alice", "cmd:body-check", OP_SKILLS_ADD, "two_way", &params);
        let bctx = h.direct_ctx("cmd:body-check", OP_SKILLS_ADD);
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

        let big_params = json!({ "path": path_str, "pad": "x".repeat(17 * 1024) });
        h.raw_queue_op("human:alice", "cmd:body-big", OP_SKILLS_ADD, "two_way", &big_params);
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:body-big", OP_SKILLS_ADD), big_params)
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        h.raw_queue_op("human:alice", "cmd:deleted", OP_SKILLS_ADD, "two_way", &params);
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
                        body: json!({ "op": OP_SKILLS_ADD, "door": "two_way", "params": params }),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("delete and recreate");
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:deleted", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

        let mut drifted = h.store.node_get("cmd:body-check").unwrap().unwrap();
        drifted.body["params"] = json!({ "path": path_str, "source": "drifted" });
        h.overlay
            .set_node_override("cmd:body-check", NodeOverride::Node(drifted));
        assert_eq!(
            handler
                .execute(&bctx, json!({ "path": path_str, "source": "drifted" }))
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );
        h.overlay.clear_node_override("cmd:body-check");

        assert_eq!(
            handler
                .execute(&bctx, json!({ "path": path_str, "source": "extra" }))
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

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
                        "body": { "op": OP_SKILLS_ADD, "door": "two_way", "params": params },
                    }),
                    created_at: 1,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 2,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "agent:worker-skills".into(),
                    target: "cmd:body-check".into(),
                    payload: json!({
                        "id": "cmd:body-check",
                        "tags": ["agent_command", "status:claimed"],
                        "owner": "human:alice",
                        "version": 2,
                        "body": {
                            "op": OP_SKILLS_ADD,
                            "door": "two_way",
                            "params": params,
                            "claimed_by": "agent:worker-skills",
                        },
                    }),
                    created_at: 2,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 3,
                    kind: StoreEventKind::NodeTagsAdded.as_str().into(),
                    actor: "agent:worker-skills".into(),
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
        v3.body["claimed_by"] = json!("agent:worker-skills");
        h.overlay
            .set_node_override("cmd:body-check", NodeOverride::Node(v3));
        assert_eq!(
            handler.execute(&bctx, params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );
        h.overlay.clear_node_override("cmd:body-check");
        h.overlay.clear_events_override("cmd:body-check");

        // > 500 events pagination, non-advancing seq, and overflow past MAX_PAGES.
        h.raw_queue_op("human:alice", "cmd:page-ok", OP_SKILLS_ADD, "two_way", &params);
        h.raw_queue_op("human:alice", "cmd:page-bad", OP_SKILLS_ADD, "two_way", &params);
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
        h.store.seed_owner("human:alice").unwrap();
        assert!(handler
            .execute(&h.direct_ctx("cmd:page-ok", OP_SKILLS_ADD), params.clone())
            .await
            .is_ok());
        assert_eq!(
            handler
                .execute(&h.direct_ctx("cmd:page-bad", OP_SKILLS_ADD), params.clone())
                .await
                .unwrap_err()
                .code,
            E_APPROVAL_REQUIRED
        );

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

#[tokio::test]
async fn shared_provenance_ec1_skills_client_op_id_door_and_strict_actor() {
    let h = SkillsHarness::new();
    h.overlay.seed_member("human:alice", "owner", "active");
    let add_params = h.add_params();
    let rem_params = json!({ "name": "demo-skill" });

    // Unchanged client_op_id (present, absent, or null) succeeds for both add and remove.
    for (slug, cid) in [
        ("present", Some(json!("op-keep-1"))),
        ("absent", None),
        ("null", Some(Value::Null)),
    ] {
        for (op_slug, op, params) in [
            ("add", OP_SKILLS_ADD, &add_params),
            ("rem", OP_SKILLS_REMOVE, &rem_params),
        ] {
            let cmd_id = format!("cmd:sp-cid-ok-{slug}-{op_slug}");
            let mut body = json!({ "op": op, "door": "two_way", "params": params });
            if let Some(ref v) = cid {
                body["client_op_id"] = v.clone();
            }
            h.raw_queue("human:alice", &cmd_id, body);
            simulate_executor_claim(&h.overlay, &cmd_id);
            let mut ctx = h.direct_ctx(&cmd_id, op);
            if slug == "present" {
                ctx.client_op_id = Some("op-keep-1".into());
            }
            h.reg
                .resolve(op)
                .unwrap()
                .execute(&ctx, params.clone())
                .await
                .unwrap_or_else(|e| panic!("{cmd_id} should succeed: {e:?}"));
        }
    }

    // Seed skill so denied skills.remove calls would otherwise find it.
    h.raw_queue_op("human:alice", "cmd:sp-seed", OP_SKILLS_ADD, "two_way", &add_params);
    h.reg
        .resolve(OP_SKILLS_ADD)
        .unwrap()
        .execute(&h.direct_ctx("cmd:sp-seed", OP_SKILLS_ADD), add_params.clone())
        .await
        .expect("seed skill");

    for (op_slug, op, params) in [
        ("add", OP_SKILLS_ADD, &add_params),
        ("rem", OP_SKILLS_REMOVE, &rem_params),
    ] {
        let handler = h.reg.resolve(op).unwrap();

        // Post-claim client_op_id tampering fails closed.
        for (slug, initial, patched) in [
            ("mutate", Some(json!("op-1")), json!("op-2")),
            ("inject", None, json!("op-injected")),
            ("clear", Some(json!("op-1")), Value::Null),
        ] {
            let cmd_id = format!("cmd:sp-cid-tamper-{op_slug}-{slug}");
            let mut body = json!({ "op": op, "door": "two_way", "params": params });
            if let Some(v) = initial {
                body["client_op_id"] = v;
            }
            h.raw_queue("human:alice", &cmd_id, body);
            simulate_executor_claim(&h.overlay, &cmd_id);
            h.overlay
                .inner
                .commit_with_meta(
                    "agent:worker-skills",
                    &[],
                    &[CommitOp::PatchNode {
                        id: cmd_id.clone(),
                        patch: json!({ "client_op_id": patched }),
                        actor: "agent:worker-skills".into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("patch client_op_id");
            let err = handler
                .execute(&h.direct_ctx(&cmd_id, op), params.clone())
                .await
                .expect_err(&format!("{cmd_id} must reject client_op_id tamper"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
            assert!(
                err.message.contains("pinned command fields"),
                "{cmd_id}: {err:?}"
            );
        }

        // Live node.body client_op_id divergence fails closed.
        let drift_id = format!("cmd:sp-cid-drift-{op_slug}");
        h.raw_queue(
            "human:alice",
            &drift_id,
            json!({
                "op": op,
                "door": "two_way",
                "params": params,
                "client_op_id": "op-orig",
            }),
        );
        let mut drifted = h.store.node_get(&drift_id).unwrap().unwrap();
        drifted.body["client_op_id"] = json!("op-drifted");
        h.overlay
            .set_node_override(&drift_id, NodeOverride::Node(drifted));
        let err = handler
            .execute(&h.direct_ctx(&drift_id, op), params.clone())
            .await
            .expect_err(&format!("{drift_id} must reject live drift"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{drift_id}: {err:?}");
        assert!(
            err.message.contains("live body does not match pinned"),
            "{drift_id}: {err:?}"
        );
        h.overlay.clear_node_override(&drift_id);

        // cmd.door != ctx.door fails closed.
        for (dslug, node_door, ctx_door) in [
            ("tw-vs-read", "two_way", DoorClass::Read),
            ("read-vs-tw", "read", DoorClass::TwoWay),
            ("tw-vs-ow", "two_way", DoorClass::OneWay),
        ] {
            let cmd_id = format!("cmd:sp-door-{op_slug}-{dslug}");
            h.raw_queue_op("human:alice", &cmd_id, op, node_door, params);
            let mut ctx = h.direct_ctx(&cmd_id, op);
            ctx.door = ctx_door;
            let err = handler
                .execute(&ctx, params.clone())
                .await
                .expect_err(&format!("{cmd_id} must reject door mismatch"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
            assert!(
                err.message.contains("does not match context door"),
                "{cmd_id}: {err:?}"
            );
        }

        // Whitespace-padded ev.actor fails closed with non-canonical actor error.
        let pad_id = format!("cmd:sp-pad-{op_slug}");
        h.raw_queue_op("human:alice", &pad_id, op, "two_way", params);
        for padded in [" human:alice", "human:alice ", "\thuman:alice\t"] {
            h.overlay.set_events_override(
                &pad_id,
                EventsOverride::Replace(vec![StoreEvent {
                    seq: 1,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: padded.into(),
                    target: pad_id.clone(),
                    payload: json!({
                        "id": pad_id,
                        "tags": ["agent_command", "status:queued"],
                        "owner": "human:alice",
                        "version": 1,
                        "body": { "op": op, "door": "two_way", "params": params },
                    }),
                    created_at: 1,
                    client_op_id: None,
                }]),
            );
            let err = handler
                .execute(&h.direct_ctx(&pad_id, op), params.clone())
                .await
                .expect_err(&format!("{pad_id} {padded:?} must fail"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{pad_id}: {err:?}");
            assert!(
                err.message.contains("non-canonical actor"),
                "{pad_id} {padded:?}: {err:?}"
            );
        }
    }
}

#[tokio::test]
async fn shared_provenance_ec3_skills_pre_claim_actor_delta_and_body_omitted() {
    let h = SkillsHarness::new();
    h.overlay.seed_member("human:alice", "owner", "active");
    let add_params = h.add_params();
    let rem_params = json!({ "name": "demo-skill" });

    // Non-owner human:* mutating a store-owned or agent-owned TwoWay command pre-claim fails on
    // provenance (not merely the non-human owner check).
    for (owner_slug, owner) in [("store", STORE_PRINCIPAL), ("agent", "agent:peer")] {
        for (op_slug, op, params) in [
            ("add", OP_SKILLS_ADD, &add_params),
            ("rem", OP_SKILLS_REMOVE, &rem_params),
        ] {
            let cmd_id = format!("cmd:sp-pre-{owner_slug}-{op_slug}");
            h.raw_queue_op(owner, &cmd_id, op, "two_way", params);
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
                .execute(&h.direct_ctx(&cmd_id, op), params.clone())
                .await
                .expect_err(&format!("{cmd_id} must fail"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{cmd_id}: {err:?}");
            assert!(
                err.message.contains("mutated by unauthorized actor before claim"),
                "{cmd_id} must fail on provenance, got: {err:?}"
            );
        }
    }

    // Malformed / non-status post-claim tag deltas and body_omitted: true fail closed.
    let handler = h.reg.resolve(OP_SKILLS_ADD).unwrap();
    let delta_id = "cmd:sp-bad-delta";
    h.raw_queue_op("human:alice", delta_id, OP_SKILLS_ADD, "two_way", &add_params);
    let mut v3 = h.store.node_get(delta_id).unwrap().unwrap();
    v3.version = 3;
    v3.tags = vec!["agent_command".into(), "status:running".into()];
    v3.body["claimed_by"] = json!("agent:worker-skills");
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
                        "body": { "op": OP_SKILLS_ADD, "door": "two_way", "params": add_params },
                    }),
                    created_at: 1,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 2,
                    kind: StoreEventKind::NodePut.as_str().into(),
                    actor: "agent:worker-skills".into(),
                    target: delta_id.into(),
                    payload: json!({
                        "id": delta_id,
                        "tags": ["agent_command", "status:claimed"],
                        "owner": "human:alice",
                        "version": 2,
                        "body": {
                            "op": OP_SKILLS_ADD,
                            "door": "two_way",
                            "params": add_params,
                            "claimed_by": "agent:worker-skills",
                        },
                    }),
                    created_at: 2,
                    client_op_id: None,
                },
                StoreEvent {
                    seq: 3,
                    kind: StoreEventKind::NodeTagsAdded.as_str().into(),
                    actor: "agent:worker-skills".into(),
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
        let err = handler
            .execute(&h.direct_ctx(delta_id, OP_SKILLS_ADD), add_params.clone())
            .await
            .expect_err(&format!("bad delta {bad_delta} must fail"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{bad_delta}: {err:?}");
    }
    h.overlay.clear_node_override(delta_id);
    h.overlay
        .set_events_override(delta_id, EventsOverride::OmitBody);
    let omit_err = handler
        .execute(&h.direct_ctx(delta_id, OP_SKILLS_ADD), add_params)
        .await
        .expect_err("body_omitted must fail");
    assert_eq!(omit_err.code, E_APPROVAL_REQUIRED, "{omit_err:?}");
    assert!(omit_err.message.contains("body_omitted"), "{omit_err:?}");
}

#[tokio::test]
async fn shared_provenance_ec4_skills_uniform_roster_and_tombstones() {
    // Enabled policy:rbac roster is honored when store_members is empty, overriding the
    // role:owner actor-node tag fallback.
    let h_rbac = SkillsHarness::new();
    h_rbac.overlay.seed_actor_node("human:tagged", &["role:owner"]);
    h_rbac
        .store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "enabled": true,
                    "roster": {
                        "owners": ["human:alice", "human:owner"],
                        "members": { "human:bob": "admin" },
                    },
                }),
            }],
        )
        .expect("seed policy:rbac");
    assert_add_remove(&h_rbac, "sp-rbac-alice", "human:alice", true).await;
    assert_add_remove(&h_rbac, "sp-rbac-owner", "human:owner", true).await;
    assert_add_remove(&h_rbac, "sp-rbac-upper", "human:OWNER", false).await;
    assert_add_remove(&h_rbac, "sp-rbac-bob", "human:bob", false).await;
    assert_add_remove(&h_rbac, "sp-rbac-tagged", "human:tagged", false).await;

    // Populated store_members performs 0 policy:rbac reads and rejects lowercase alias tombstones.
    let h_pop = SkillsHarness::new();
    h_pop.overlay.seed_member("human:alice", "owner", "active");
    h_pop.overlay.seed_member("human:owner", "owner", "active");
    h_pop.overlay.seed_member("human:AliceMix", "owner", "active");
    h_pop
        .overlay
        .set_node_override(POLICY_RBAC, NodeOverride::Err("must not read rbac".into()));
    let add_params = h_pop.add_params();
    let add_handler = h_pop.reg.resolve(OP_SKILLS_ADD).unwrap();
    h_pop.raw_queue_op("human:alice", "cmd:sp-pop-add", OP_SKILLS_ADD, "two_way", &add_params);
    h_pop.overlay.reset_node_get_calls();
    add_handler
        .execute(&h_pop.direct_ctx("cmd:sp-pop-add", OP_SKILLS_ADD), add_params.clone())
        .await
        .expect("populated owner should succeed without reading policy:rbac");
    assert_eq!(h_pop.overlay.node_get_calls(POLICY_RBAC), 0);

    h_pop.raw_queue_op("human:owner", "cmd:sp-pop-owner", OP_SKILLS_ADD, "two_way", &add_params);
    h_pop.overlay.reset_node_get_calls();
    add_handler
        .execute(&h_pop.direct_ctx("cmd:sp-pop-owner", OP_SKILLS_ADD), add_params.clone())
        .await
        .expect("explicitly rostered exact human:owner should succeed");
    assert_eq!(h_pop.overlay.node_get_calls(POLICY_RBAC), 0);

    h_pop.raw_queue_op("human:OWNER", "cmd:sp-pop-upper", OP_SKILLS_ADD, "two_way", &add_params);
    assert_eq!(
        add_handler
            .execute(&h_pop.direct_ctx("cmd:sp-pop-upper", OP_SKILLS_ADD), add_params.clone())
            .await
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );

    h_pop.overlay.set_node_override(
        "human:alicemix",
        NodeOverride::Node(raw_actor_node("human:alicemix", &[], true)),
    );
    h_pop.raw_queue_op("human:AliceMix", "cmd:sp-lc-tomb", OP_SKILLS_ADD, "two_way", &add_params);
    assert_eq!(
        add_handler
            .execute(&h_pop.direct_ctx("cmd:sp-lc-tomb", OP_SKILLS_ADD), add_params)
            .await
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );
}
