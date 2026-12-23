//! Behavioral and OOP `config/reload` tests for the `ChannelPolicy` Store-scope group
//! (`channel-kind:human` vs `channel-kind:agent` task veto and channel-scoped `leads` ownership).

use impromptu_core::{BoxFut, Context, Event, Input, Plugin, StateFn};
use impromptu_core::plugin::{HostContext, PluginManifest};
use impromptu_store::{
    in_memory_store, Caller, CommitError, CommitOp, Handle, NodePutReq, Store, StoreRouter,
    EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_tasks::{TaskCreateReq, TaskStatus, TaskUpdateReq};
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct TestTaskOut {
    task: impromptu_store::Node,
    thread_id: Option<String>,
    owner: Option<String>,
    reviewers: Vec<String>,
    origins: Vec<String>,
    origin_message_id: Option<String>,
    origin_thread_id: Option<String>,
    audit_post_id: Option<String>,
}
fn parse_task_err(e: String) -> impromptu_store::CommitError {
    if let Some(rest) = e.strip_prefix("commit vetoed by '") {
        if let Some((plugin, reason)) = rest.split_once("': ") {
            return impromptu_store::CommitError::Vetoed { func: plugin.into(), reason: reason.into() };
        }
    }
    if let Some(m) = e.strip_prefix("PermissionDenied: ") {
        impromptu_store::CommitError::PermissionDenied(m.into())
    } else if let Some(m) = e.strip_prefix("PreconditionFailed: ") {
        impromptu_store::CommitError::PreconditionFailed(m.into())
    } else if let Some(m) = e.strip_prefix("Validation: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if let Some(m) = e.strip_prefix("NotFound: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if e.contains("version mismatch") || e.contains("already exists") || e.contains("already owned") || e.contains("cannot claim") {
        impromptu_store::CommitError::PreconditionFailed(e)
    } else if e.contains("not permitted") || e.contains("permission") || e.contains("ChannelPolicy") || e.contains("ReviewGate") {
        impromptu_store::CommitError::PermissionDenied(e)
    } else {
        impromptu_store::CommitError::Validation(e)
    }
}
fn wrap_task_resp(view: impromptu_tasks::TaskView, node: impromptu_store::Node) -> TestTaskOut {
    let thread_id = view.thread_id.or_else(|| Some(node.id.clone()));
    TestTaskOut {
        thread_id,
        owner: view.owner,
        reviewers: view.reviewers,
        origins: node
            .body
            .get("origins")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        origin_message_id: view.origin_message_id,
        origin_thread_id: view.origin_thread_id,
        audit_post_id: None,
        task: node,
    }
}
fn task_create(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskCreateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::create_task_in_store(store, caller, req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
#[allow(dead_code)]
fn task_update(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskUpdateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::update_task_in_store(store, caller, &impromptu_tasks::TasksConfig::default(), req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_swarm::wake_router::EDGE_LEADS;
use impromptu_swarm::{
    actor_upsert, configure_swarm_store, register_swarm_domain_tools, ActorUpsertReq,
    ChannelPolicy, ChannelPolicyError, Swarm, TaskAction, CHANNEL_POLICY_NAME,
    EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REVIEW_BY, SWARM_DOMAIN_TOOL_NAMES,
    SWARM_STORE_GROUPS, TAG_CHANNEL, TAG_CHANNEL_KIND_AGENT, TAG_CHANNEL_KIND_HUMAN,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    std::fs::read_to_string(&manifest_path).expect("read plugins/swarm/plugin.toml")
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
    st.install_hook_plugin(swarm).expect("install Swarm");
    st
}

fn agent(id: &str) -> Caller {
    Caller::new(format!("agent:{id}"))
}

fn human(id: &str) -> Caller {
    Caller::new(format!("human:{id}"))
}

fn register_actor(st: &Store, caller: &Caller, id: &str, roles: &[&str]) {
    let mut handles = vec![id.to_string()];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    actor_upsert(
        st,
        caller,
        ActorUpsertReq { id: Some(id.to_string()), handles, ..Default::default() },
    )
    .unwrap();
}

fn put_node(
    st: &Store,
    caller: &Caller,
    id: Option<&str>,
    tags: &[&str],
    body: Value,
) -> Result<(), CommitError> {
    st.commit_as(
        caller,
        &[],
        &[CommitOp::PutNode {
            id: id.map(str::to_string),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: caller.principal.clone(),
            body,
        }],
    )
    .map(|_| ())
}

fn put_channel(st: &Store, caller: &Caller, name: &str, kind_tag: &str) {
    put_node(st, caller, Some(&format!("channel:{name}")), &[TAG_CHANNEL, kind_tag], json!({}))
        .unwrap();
}

fn bind_lead(st: &Store, caller: &Caller, lead_actor: &str, channel: &str) {
    st.edge_put_kind(caller, lead_actor, &Handle::Node(format!("channel:{channel}")), EDGE_LEADS)
        .unwrap();
}

fn assert_vetoed_by_channel_policy(err: CommitError, needle: &str) {
    match err {
        CommitError::Vetoed { func, reason } => {
            assert_eq!(func, CHANNEL_POLICY_NAME, "unexpected vetoing func: {func}: {reason}");
            assert!(
                reason.contains(needle),
                "expected veto reason containing {needle:?}, got: {reason}"
            );
        }
        other => panic!("expected CommitError::Vetoed from channel_policy, got: {other:?}"),
    }
}

fn assert_vetoed_contains(err: CommitError, needle: &str) {
    match err {
        CommitError::Vetoed { reason, .. } => {
            assert!(
                reason.contains(needle),
                "expected veto reason containing {needle:?}, got: {reason}"
            );
        }
        other => panic!("expected CommitError::Vetoed containing {needle:?}, got: {other:?}"),
    }
}

fn store_state_fn(st: Store) -> StateFn {
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let st = st.clone();
        Box::pin(async move {
            if let Some(id) = key.strip_prefix("node:") {
                let node = st.node_get(id)?;
                return Ok(node.map(|n| serde_json::to_value(n).unwrap()));
            }
            if let Some(qs) = key.strip_prefix("edges?") {
                let (mut src, mut dst, mut kind) = (None, None, None);
                for pair in qs.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "src" => src = Some(v.to_string()),
                            "dst" => dst = Some(v.to_string()),
                            "kind" => kind = Some(v.to_string()),
                            _ => return Err(format!("unknown query key {k}")),
                        }
                    }
                }
                let edges = st.edge_list_kind(src.as_deref(), dst.as_deref(), kind.as_deref())?;
                return Ok(Some(serde_json::to_value(edges).unwrap()));
            }
            Ok(None)
        })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_channel_vetoes_task_create_and_retag_across_direct_and_workflow_paths() {
    let st = hooked_store(&Swarm::default());
    let owner = human("owner");
    let lead = agent("lead");
    let worker = agent("w1");

    put_channel(&st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_channel(&st, &owner, "work", TAG_CHANNEL_KIND_AGENT);
    put_node(&st, &owner, Some("channel:intake"), &[TAG_CHANNEL], json!({"channel_kind": "human"}))
        .unwrap();

    // Direct PutNode vetoed for agents, primary lead, and human board owners alike.
    for caller in [&owner, &lead, &worker] {
        let err = put_node(
            &st,
            caller,
            Some("t-gen"),
            &["task", "status:todo", "channel:general"],
            json!({"title": "nope"}),
        )
        .unwrap_err();
        assert_vetoed_by_channel_policy(err, "channel-kind:human");
    }

    // Anonymous PutNode, body-only channel, tag/body mismatch, and body.channel_kind are vetoed.
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead, None, &["task", "channel:general"], json!({})).unwrap_err(),
        "channel:general",
    );
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead, Some("t-body"), &["task"], json!({"channel": "#General"}))
            .unwrap_err(),
        "channel:general",
    );
    assert_vetoed_by_channel_policy(
        put_node(
            &st,
            &lead,
            Some("t-smuggle"),
            &["task", "channel:work"],
            json!({"channel": "general"}),
        )
        .unwrap_err(),
        "channel:general",
    );
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead, Some("t-intake"), &["task", "channel:intake"], json!({})).unwrap_err(),
        "channel:intake",
    );

    // Same-batch channel creation as `channel-kind:human` + task on that channel is vetoed.
    let same_batch = st
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:announce".into()),
                    tags: vec![TAG_CHANNEL.into(), TAG_CHANNEL_KIND_HUMAN.into()],
                    owner: owner.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("t-announce".into()),
                    tags: vec!["task".into(), "channel:announce".into()],
                    owner: owner.principal.clone(),
                    body: json!({}),
                },
            ],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(same_batch, "channel:announce");

    // Non-task messages remain allowed on human channels.
    put_node(&st, &owner, Some("msg-gen"), &["message", "channel:general"], json!({"text": "hi"}))
        .unwrap();
    put_node(&st, &lead, Some("msg-gen-2"), &["message", "channel:general"], json!({"text": "ok"}))
        .unwrap();

    // Promoting an existing human-channel message into a `task` via AddTags is vetoed.
    let promote_err = st
        .commit_as(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "msg-gen".into(),
                tags: vec!["task".into()],
                actor: lead.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(promote_err, "cannot create task 'msg-gen'");

    // S0.1 `task_create` (which canonicalizes to `channel:main`, explicit and inherited from
    // `thread_id`) is vetoed when `channel:main` is tagged `channel-kind:human`.
    put_channel(&st, &owner, "main", TAG_CHANNEL_KIND_HUMAN);
    let tc_err = task_create(
        &st,
        &lead,
        TaskCreateReq {
            title: "bad".into(),
            channel: Some("general".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(tc_err, "channel:general");
    let tc_thread_err = task_create(
        &st,
        &lead,
        TaskCreateReq {
            title: "inherited bad".into(),
            channel: Some("main".into()),
            origin_message_id: Some("msg-gen".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(tc_thread_err, "channel:main");

    // Flip `channel:main` to `channel-kind:agent` and verify `task_create` lands on `channel:main`.
    put_channel(&st, &owner, "main", TAG_CHANNEL_KIND_AGENT);
    let created = task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-work".into()),
            title: "good".into(),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(created.task.has_tag("channel:main"));
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-implicit".into()),
            title: "implicit agent channel".into(),
            channel: Some("alpha".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // Re-tagging / moving an existing task onto a human channel is vetoed (AddTags & direct PutNode).
    let retag_err = st
        .commit_as(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "t-work".into(),
                tags: vec!["channel:general".into()],
                actor: lead.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(retag_err, "cannot move task 't-work'");
    let move_err = st
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("t-work".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:general".into()],
                owner: lead.principal.clone(),
                body: json!({"title": "moved", "channel": "general"}),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(move_err, "cannot move task 't-work'");
    assert!(st.node_get("t-work").unwrap().unwrap().has_tag("channel:main"));

    // Non-owner agents cannot downgrade or delete a `channel-kind:human` channel (even one they
    // created themselves, standalone or in the same batch as a task); human board owner can.
    put_channel(&st, &lead, "lobby", TAG_CHANNEL_KIND_HUMAN);
    let strip_err = st
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "channel:lobby".into(),
                    tags: vec![TAG_CHANNEL_KIND_HUMAN.into()],
                    actor: lead.principal.clone(),
                },
                CommitOp::PutNode {
                    id: Some("t-lobby".into()),
                    tags: vec!["task".into(), "channel:lobby".into()],
                    owner: lead.principal.clone(),
                    body: json!({}),
                },
            ],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(strip_err, "cannot remove channel-kind:human");
    let del_err = st
        .commit_as(
            &lead,
            &[],
            &[CommitOp::DeleteNode { id: "channel:lobby".into(), actor: lead.principal.clone() }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(del_err, "cannot remove channel-kind:human");
    put_channel(&st, &owner, "lobby", TAG_CHANNEL_KIND_AGENT);
    put_node(&st, &lead, Some("t-lobby"), &["task", "channel:lobby"], json!({})).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_task_on_human_channel_can_be_closed_or_moved_off_but_not_moved_back() {
    let st = in_memory_store();
    configure_swarm_store(&st);
    let owner = human("owner");
    let lead = agent("lead");
    put_channel(&st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_channel(&st, &owner, "work", TAG_CHANNEL_KIND_AGENT);
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-legacy".into()),
            title: "pre-policy".into(),
            channel: Some("general".into()),
            ..Default::default()
        },
    )
    .unwrap();

    st.install_hook_plugin(&Swarm::default()).unwrap();

    // Closing or updating in place works so legacy tasks are never stranded.
    task_update(
        &st,
        &lead,
        TaskUpdateReq {
            task_id: "t-legacy".into(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap();
    // Moving off `channel:general` onto `channel:main` works; moving back via direct `AddTags` is vetoed.
    task_update(
        &st,
        &lead,
        TaskUpdateReq {
            task_id: "t-legacy".into(),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(st.node_get("t-legacy").unwrap().unwrap().has_tag("channel:main"));
    let back_err = st
        .commit_as(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "t-legacy".into(),
                tags: vec!["channel:general".into()],
                actor: lead.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(back_err, "cannot move task 't-legacy'");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_scoped_leads_ownership_primary_lead_and_human_owner_scope() {
    let st = hooked_store(&Swarm::default());
    let owner = human("owner");
    let alice = human("alice");
    let bob = human("bob");
    let primary = agent("lead");
    let lead_x = agent("lead-x");
    let lead_y = agent("lead-y");
    let lead_unbound = agent("lead-2");
    let w1 = agent("w1");

    register_actor(&st, &alice, "human:alice", &["owner"]);
    register_actor(&st, &bob, "human:bob", &["lead"]);
    register_actor(&st, &owner, "agent:lead", &["lead"]);
    register_actor(&st, &owner, "agent:lead-x", &["lead"]);
    register_actor(&st, &owner, "agent:lead-y", &["lead"]);
    register_actor(&st, &owner, "agent:lead-2", &["lead"]);
    register_actor(&st, &owner, "agent:w1", &["worker"]);
    register_actor(&st, &owner, "agent:r1", &["reviewer"]);

    put_channel(&st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_channel(&st, &owner, "x", TAG_CHANNEL_KIND_AGENT);
    put_channel(&st, &owner, "y", TAG_CHANNEL_KIND_AGENT);
    put_channel(&st, &owner, "z", TAG_CHANNEL_KIND_AGENT);
    // `ProtectedWrites` enforces `src == caller` (or `store`) on actor-subject edges.
    bind_lead(&st, &lead_x, "agent:lead-x", "x");
    bind_lead(&st, &lead_y, "agent:lead-y", "y");
    bind_lead(&st, &alice, "human:alice", "x");
    bind_lead(&st, &Caller::store(), "human:bob", "x");

    // `lead-x` can create, staff, update, and delete tasks in `channel:x` (direct PutNode + task_update).
    put_node(
        &st,
        &lead_x,
        Some("tx-1"),
        &["task", "status:todo", "channel:x"],
        json!({"title": "in x"}),
    )
    .unwrap();
    task_update(
        &st,
        &lead_x,
        TaskUpdateReq {
            task_id: "tx-1".into(),
            owner: Some("agent:w1".into()),
            reviewers: Some(vec!["agent:r1".into()]),
            model: Some("fast-model".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // `lead-y` creates tasks in `channel:y`.
    put_node(
        &st,
        &lead_y,
        Some("ty-1"),
        &["task", "status:todo", "channel:y"],
        json!({"title": "in y"}),
    )
    .unwrap();
    put_node(
        &st,
        &lead_y,
        Some("ty-rev"),
        &["task", "status:in_review", "channel:y"],
        json!({"title": "review in y", "required_approvals": 1}),
    )
    .unwrap();
    st.edge_put_kind(&lead_y, "ty-rev", &Handle::Agent("lead-x".into()), EDGE_KIND_REVIEW_BY)
        .unwrap();

    // `lead-x` is vetoed creating in `channel:y` (owned by `lead-y`) and unowned `channel:z` / `channel:main`.
    let err = put_node(
        &st,
        &lead_x,
        Some("tx-cross-y"),
        &["task", "status:todo", "channel:y"],
        json!({"title": "cross y"}),
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(err, "owned by: [agent:lead-y]");

    let err_z = put_node(
        &st,
        &lead_x,
        Some("tx-cross-z"),
        &["task", "status:todo", "channel:z"],
        json!({"title": "cross z"}),
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(err_z, "unowned");
    let err_main = task_create(
        &st,
        &lead_x,
        TaskCreateReq { title: "cross main".into(), ..Default::default() },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(err_main, "unowned");

    // Multi-channel tag and body.channel mismatch cannot bypass `leads` scope.
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead_x, Some("txy"), &["task", "channel:x", "channel:y"], json!({}))
            .unwrap_err(),
        "channel:y",
    );
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead_x, Some("txy2"), &["task", "channel:x"], json!({"channel": "y"}))
            .unwrap_err(),
        "channel:y",
    );

    // `lead-x` is vetoed staffing, updating, pushing, pulling, clearing channel, or deleting in `y`.
    for req in [
        TaskUpdateReq {
            task_id: "ty-1".into(),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
        TaskUpdateReq {
            task_id: "ty-1".into(),
            reviewers: Some(vec!["agent:r1".into()]),
            ..Default::default()
        },
        TaskUpdateReq { task_id: "ty-1".into(), required_approvals: Some(2), ..Default::default() },
        TaskUpdateReq { task_id: "ty-1".into(), model: Some("m2".into()), ..Default::default() },
        TaskUpdateReq {
            task_id: "ty-1".into(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    ] {
        let err = task_update(&st, &lead_x, req).unwrap_err();
        assert_vetoed_by_channel_policy(err, "channel:y");
    }
    for req in [
        TaskUpdateReq { task_id: "ty-1".into(), channel: Some("x".into()), ..Default::default() },
        TaskUpdateReq { task_id: "ty-1".into(), channel: Some("".into()), ..Default::default() },
    ] {
        let err = task_update(&st, &lead_x, req).unwrap_err();
        assert_vetoed_by_channel_policy(err, "cannot move task 'ty-1'");
    }
    let err_move_y = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::AddTags {
                id: "tx-1".into(),
                tags: vec!["channel:y".into()],
                actor: lead_x.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(err_move_y, "channel:y");

    // Standalone `assigned_to` and `review_by` edges (both directions, put & delete) are vetoed.
    // Reverse edges use `src = agent:lead-x` so they pass `ProtectedWrites` (`src == caller`) and
    // exercise `ChannelPolicy` directly; third-party reverse edges are checked via `check_commit`.
    for (src, dst, kind) in [
        ("ty-1", Handle::Agent("w1".into()), EDGE_KIND_ASSIGNED_TO),
        ("agent:lead-x", Handle::Node("ty-1".into()), EDGE_KIND_ASSIGNED_TO),
        ("ty-1", Handle::Agent("r1".into()), EDGE_KIND_REVIEW_BY),
        ("agent:lead-x", Handle::Node("ty-1".into()), EDGE_KIND_REVIEW_BY),
    ] {
        let put_err = st
            .commit_as(
                &lead_x,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead_x.principal.clone(),
                    src: src.into(),
                    dst: dst.clone(),
                    kind: Some(kind.into()),
                }],
            )
            .unwrap_err();
        assert_vetoed_by_channel_policy(put_err, "cannot staff task 'ty-1'");
        let del_err = st
            .commit_as(
                &lead_x,
                &[],
                &[CommitOp::DeleteEdge {
                    actor: lead_x.principal.clone(),
                    src: src.into(),
                    dst,
                    kind: Some(kind.into()),
                }],
            )
            .unwrap_err();
        assert_vetoed_by_channel_policy(del_err, "cannot staff task 'ty-1'");
    }

    let sf = store_state_fn(st.clone());
    assert!(matches!(
        ChannelPolicy::default()
            .check_commit(
                &lead_x.principal,
                &[CommitOp::PutEdge {
                    actor: lead_x.principal.clone(),
                    src: "agent:w1".into(),
                    dst: Handle::Node("ty-1".into()),
                    kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::CrossChannelLead { action: TaskAction::Staff, .. })
    ));

    // Deleting another lead's task is denied by `ProtectedWrites` on the live Store and also
    // vetoed by `ChannelPolicy::check_commit`; deleting a task still owned by `lead-x` after it
    // was moved into `channel:y` passes `ProtectedWrites` and is vetoed by `ChannelPolicy`.
    let del_ty1 = CommitOp::DeleteNode { id: "ty-1".into(), actor: lead_x.principal.clone() };
    assert!(matches!(
        st.commit_as(&lead_x, &[], std::slice::from_ref(&del_ty1)),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        ChannelPolicy::default().check_commit(&lead_x.principal, &[del_ty1], &sf).await,
        Err(ChannelPolicyError::CrossChannelLead { action: TaskAction::Delete, .. })
    ));
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::PutNode {
            id: Some("ty-owned-by-x".into()),
            tags: vec!["task".into(), "channel:y".into(), "status:todo".into()],
            owner: lead_x.principal.clone(),
            body: json!({"title": "moved to y"}),
        }],
    )
    .unwrap();
    let del_task_err = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::DeleteNode { id: "ty-owned-by-x".into(), actor: lead_x.principal.clone() }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(del_task_err, "cannot delete task 'ty-owned-by-x'");

    // `lead-x` can still post messages and submit a `task_review` in `channel:y` (and `ReviewGate`
    // transitions `ty-rev` to `status:approved` as `store` with zero after-errors).
    put_node(&st, &lead_x, Some("my-1"), &["message", "channel:y"], json!({"text": "fyi"}))
        .unwrap();
    task_review(
        &st,
        &lead_x,
        TaskReviewReq {
            task_id: "ty-rev".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("looks good".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert!(st.node_get("ty-rev").unwrap().unwrap().has_tag("status:approved"));
    assert!(st.hooks().unwrap().after_errors().is_empty());

    // Multi-channel lead: once bound to `x2` too, `lead-x` can move tasks between `x` and `x2` (via PutNode/AddTags).
    bind_lead(&st, &Caller::store(), "agent:lead-x", "x2");
    put_node(
        &st,
        &lead_x,
        Some("tx-1"),
        &["task", "status:todo", "channel:x2"],
        json!({"title": "in x2"}),
    )
    .unwrap();

    // Unbound non-primary `role:lead` is vetoed on owned `channel:y` but allowed on unowned `z` and `main`.
    assert_vetoed_by_channel_policy(
        put_node(&st, &lead_unbound, Some("t-no-y"), &["task", "channel:y"], json!({}))
            .unwrap_err(),
        "owned by: [agent:lead-y]",
    );
    task_create(
        &st,
        &lead_unbound,
        TaskCreateReq { id: Some("tz-1".into()), title: "ok in main".into(), ..Default::default() },
    )
    .unwrap();

    // Non-lead worker can self-claim and update progress on a task in `channel:y`.
    task_update(
        &st,
        &w1,
        TaskUpdateReq {
            task_id: "ty-1".into(),
            claim_if_unassigned: Some(true),
            active_form: Some("Working".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // Primary `agent:lead` retains board-wide scope when unbound AND when bound only to `main`.
    task_create(
        &st,
        &primary,
        TaskCreateReq {
            id: Some("ty-p1".into()),
            title: "unbound primary".into(),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    bind_lead(&st, &primary, "agent:lead", "main");
    put_node(
        &st,
        &primary,
        Some("ty-p2"),
        &["task", "status:todo", "channel:y"],
        json!({"title": "main-bound primary"}),
    )
    .unwrap();
    // Binding `agent:lead` to a feature channel narrows it to its bound channels.
    bind_lead(&st, &primary, "agent:lead", "x");
    put_node(
        &st,
        &primary,
        Some("tx-p3"),
        &["task", "status:todo", "channel:x"],
        json!({"title": "scoped primary in x"}),
    )
    .unwrap();
    assert_vetoed_by_channel_policy(
        put_node(
            &st,
            &primary,
            Some("ty-p3-no"),
            &["task", "status:todo", "channel:y"],
            json!({"title": "scoped primary in y"}),
        )
        .unwrap_err(),
        "channel:y",
    );

    // Human board owners (unregistered `human:owner` and `role:owner` `human:alice` even when
    // also bound to `channel:x`) retain board-wide scope; non-owner `role:lead` `human:bob` is
    // scoped to `channel:x` and cannot self-promote to `role:owner` in the same commit.
    for h in [&owner, &alice] {
        task_create(
            &st,
            h,
            TaskCreateReq {
                title: "owner override".into(),
                channel: Some("y".into()),
                owner: Some("agent:w1".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let bob_err = st
        .commit_as(
            &bob,
            &[],
            &[
                CommitOp::AddTags {
                    id: "human:bob".into(),
                    tags: vec!["role:owner".into()],
                    actor: bob.principal.clone(),
                },
                CommitOp::PutNode {
                    id: Some("ty-bob".into()),
                    tags: vec!["task".into(), "channel:y".into()],
                    owner: bob.principal.clone(),
                    body: json!({}),
                },
            ],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(bob_err, "human:bob");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leads_edge_mutations_block_escalation_unbinding_forgery_and_hijack() {
    let st = hooked_store(&Swarm::default());
    let store_caller = Caller::store();
    let lead_x = agent("lead-x");
    let lead_y = agent("lead-y");
    let rogue = agent("rogue");
    let lead_new = agent("lead-new");

    bind_lead(&st, &lead_x, "agent:lead-x", "x");
    bind_lead(&st, &lead_y, "agent:lead-y", "y");

    // Idempotent re-put of `lead-x`'s own existing binding succeeds.
    bind_lead(&st, &lead_x, "agent:lead-x", "x");

    // `lead-x` cannot claim `y` (owned) or `z` (unowned), even in the same batch as a task,
    // nor drop its own `leads` edge, nor remove `lead-y`'s edge.
    let same_batch = st
        .commit_as(
            &lead_x,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: lead_x.principal.clone(),
                    src: "agent:lead-x".into(),
                    dst: Handle::Node("channel:y".into()),
                    kind: Some(EDGE_LEADS.into()),
                },
                CommitOp::PutNode {
                    id: Some("ty-sneak".into()),
                    tags: vec!["task".into(), "channel:y".into()],
                    owner: lead_x.principal.clone(),
                    body: json!({}),
                },
            ],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(same_batch, "cannot modify 'leads' edge");

    let claim_z = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::PutEdge {
                actor: lead_x.principal.clone(),
                src: "agent:lead-x".into(),
                dst: Handle::Node("channel:z".into()),
                kind: Some(EDGE_LEADS.into()),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(claim_z, "cannot modify 'leads' edge");

    let drop_self = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::DeleteEdge {
                actor: lead_x.principal.clone(),
                src: "agent:lead-x".into(),
                dst: Handle::Node("channel:x".into()),
                kind: Some(EDGE_LEADS.into()),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(drop_self, "cannot modify 'leads' edge");

    // Unbound actor cannot hijack owned `y` (vetoed by `ChannelPolicy`); forging `leads` for
    // another actor or deleting `lead-y`'s edge is denied by `ProtectedWrites` on the live Store
    // and also rejected by `ChannelPolicy::check_commit` in defense-in-depth.
    let hijack_err = st
        .commit_as(
            &rogue,
            &[],
            &[CommitOp::PutEdge {
                actor: rogue.principal.clone(),
                src: "agent:rogue".into(),
                dst: Handle::Node("channel:y".into()),
                kind: Some(EDGE_LEADS.into()),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(hijack_err, "already owned by [agent:lead-y]");

    let sf = store_state_fn(st.clone());
    let policy = ChannelPolicy::default();
    for op in [
        CommitOp::PutEdge {
            actor: rogue.principal.clone(),
            src: "agent:other".into(),
            dst: Handle::Node("channel:z".into()),
            kind: Some(EDGE_LEADS.into()),
        },
        CommitOp::DeleteEdge {
            actor: rogue.principal.clone(),
            src: "agent:lead-y".into(),
            dst: Handle::Node("channel:y".into()),
            kind: Some(EDGE_LEADS.into()),
        },
    ] {
        assert!(matches!(
            st.commit_as(&rogue, &[], std::slice::from_ref(&op)),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            policy.check_commit(&rogue.principal, &[op], &sf).await,
            Err(ChannelPolicyError::LeadsEdgeForbidden { .. })
        ));
    }
    // At the `ChannelPolicy` layer, human board owners and board-wide primary lead may manage
    // `leads` edges for any actor.
    for admin in ["human:owner", "agent:lead"] {
        policy
            .check_commit(
                admin,
                &[CommitOp::PutEdge {
                    actor: admin.into(),
                    src: "agent:lead-x".into(),
                    dst: Handle::Node("channel:z".into()),
                    kind: Some(EDGE_LEADS.into()),
                }],
                &sf,
            )
            .await
            .unwrap();
    }

    // Unbound actor self-binding an unowned channel succeeds; `store` can unbind it.
    bind_lead(&st, &lead_new, "agent:lead-new", "fresh");
    st.commit_as(
        &store_caller,
        &[],
        &[CommitOp::DeleteEdge {
            actor: store_caller.principal.clone(),
            src: "agent:lead-new".into(),
            dst: Handle::Node("channel:fresh".into()),
            kind: Some(EDGE_LEADS.into()),
        }],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_errors_fail_closed_config_custom_primary_and_manifest_contract() {
    assert!(SWARM_STORE_GROUPS.contains(&CHANNEL_POLICY_NAME));

    // Strict config parsing (`deny_unknown_fields` + fail-closed validation even when disabled).
    for bad in [
        json!({"channel_policy": {"unknown_key": true}}),
        json!({"channel_policy": {"primary_lead": ""}}),
        json!({"channel_policy": {"primary_lead": "store"}}),
        json!({"channel_policy": {"primary_lead": "human"}}),
        json!({"channel_policy": {"primary_lead": "role:lead"}}),
        json!({"channel_policy": {"primary_lead": "agent:a&b=1"}}),
        json!({"channel_policy": {"primary_channel": ""}}),
        json!({"channel_policy": {"primary_channel": "gen&x=1"}}),
        json!({"channel_policy": {"primary_channel": "channel:channel:general"}}),
        json!({"channel_policy": {"enabled": false, "primary_lead": ""}}),
    ] {
        assert!(Swarm::from_config_value(&bad).is_err(), "expected config rejection for {bad}");
    }
    let mut ctx = Context::new();
    assert!(ChannelPolicy { enabled: false, primary_channel: "".into(), ..Default::default() }
        .register(&mut ctx)
        .is_err());

    // Missing `StateFn` fails closed on non-empty non-store commits.
    let mut ctx = Context::new();
    ChannelPolicy::default().register(&mut ctx).unwrap();
    let func = ctx.funcs.iter().find(|f| f.name == CHANNEL_POLICY_NAME).unwrap();
    let ev = Event::new(
        EVENT_STORE_COMMIT_BEFORE,
        json!({
            "caller": "agent:lead",
            "ops": [CommitOp::PutNode {
                id: Some("t1".into()),
                tags: vec!["task".into()],
                owner: "agent:lead".into(),
                body: json!({}),
            }]
        }),
    );
    let err = func.invoke(Input::new(CHANNEL_POLICY_NAME, ev, 1), None).await.unwrap_err();
    assert_eq!(err, ChannelPolicyError::MissingState.to_string());

    // Direct `check_commit` returns exact typed `ChannelPolicyError` variants.
    let raw_st = in_memory_store();
    let owner = human("owner");
    put_channel(&raw_st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_node(
        &raw_st,
        &owner,
        Some("channel:broken"),
        &[TAG_CHANNEL, TAG_CHANNEL_KIND_HUMAN, TAG_CHANNEL_KIND_AGENT],
        json!({}),
    )
    .unwrap();
    bind_lead(&raw_st, &agent("lead-x"), "agent:lead-x", "x");
    bind_lead(&raw_st, &agent("lead-y"), "agent:lead-y", "y");
    let sf = store_state_fn(raw_st.clone());
    let policy = ChannelPolicy::default();

    assert_eq!(
        policy
            .check_commit(
                "agent:lead",
                &[CommitOp::PutNode {
                    id: Some("t1".into()),
                    tags: vec!["task".into(), "channel:general".into()],
                    owner: "agent:lead".into(),
                    body: json!({}),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::HumanChannelTask {
            task_id: "t1".into(),
            channel: "channel:general".into(),
            action: TaskAction::Create,
        })
    );
    assert!(matches!(
        policy
            .check_commit(
                "agent:lead",
                &[CommitOp::PutNode {
                    id: Some("t2".into()),
                    tags: vec!["task".into(), "channel:broken".into()],
                    owner: "agent:lead".into(),
                    body: json!({}),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::InvalidChannelKind { .. })
    ));
    for (tags, body) in [
        (vec![TAG_CHANNEL.into(), "channel-kind:bogus".into()], json!({})),
        (vec![TAG_CHANNEL.into(), TAG_CHANNEL_KIND_AGENT.into()], json!({"channel_kind": "human"})),
        (vec![TAG_CHANNEL.into()], json!({"channel_kind": 7})),
    ] {
        assert!(matches!(
            policy
                .check_commit(
                    "human:owner",
                    &[CommitOp::PutNode {
                        id: Some("channel:bad".into()),
                        tags,
                        owner: "human:owner".into(),
                        body,
                    }],
                    &sf,
                )
                .await,
            Err(ChannelPolicyError::InvalidChannelKind { .. })
        ));
    }
    for (tags, body) in [
        (vec!["task".into(), "channel:".into()], json!({})),
        (vec!["task".into(), "channel:a&b=1".into()], json!({})),
        (vec!["task".into()], json!({"channel": 42})),
    ] {
        assert!(matches!(
            policy
                .check_commit(
                    "agent:lead",
                    &[CommitOp::PutNode {
                        id: Some("t-bad-ch".into()),
                        tags,
                        owner: "agent:lead".into(),
                        body,
                    }],
                    &sf,
                )
                .await,
            Err(ChannelPolicyError::InvalidChannelName { .. })
        ));
    }
    assert_eq!(
        policy
            .check_commit(
                "agent:lead-x",
                &[CommitOp::PutNode {
                    id: Some("t3".into()),
                    tags: vec!["task".into(), "channel:y".into()],
                    owner: "agent:lead-x".into(),
                    body: json!({}),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::CrossChannelLead {
            caller: "agent:lead-x".into(),
            task_id: "t3".into(),
            channel: "channel:y".into(),
            action: TaskAction::Create,
            caller_channels: vec!["channel:x".into()],
            channel_leads: vec!["agent:lead-y".into()],
        })
    );
    assert!(matches!(
        policy
            .check_commit(
                "",
                &[CommitOp::PutNode {
                    id: Some("t4".into()),
                    tags: vec!["task".into(), "channel:x".into()],
                    owner: "agent:lead-x".into(),
                    body: json!({}),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::InvalidCaller { .. })
    ));
    let failing_sf: StateFn =
        Arc::new(|_k| Box::pin(async { Err("backend unavailable".to_string()) }));
    assert_eq!(
        policy
            .check_commit(
                "agent:lead",
                &[CommitOp::PutNode {
                    id: Some("t5".into()),
                    tags: vec!["task".into(), "channel:x".into()],
                    owner: "agent:lead".into(),
                    body: json!({}),
                }],
                &failing_sf,
            )
            .await,
        Err(ChannelPolicyError::StateRead("backend unavailable".into()))
    );

    // Custom `primary_lead` and `primary_channel`.
    let custom = Swarm::from_config_value(&json!({
        "channel_policy": {
            "primary_lead": "agent:chief",
            "primary_channel": "#intake"
        }
    }))
    .unwrap();
    let cst = hooked_store(&custom);
    bind_lead(&cst, &agent("chief"), "agent:chief", "intake");
    bind_lead(&cst, &agent("lead"), "agent:lead", "general");
    bind_lead(&cst, &agent("lead-y"), "agent:lead-y", "y");
    put_node(&cst, &agent("chief"), Some("ty-chief"), &["task", "channel:y"], json!({})).unwrap();
    assert_vetoed_by_channel_policy(
        put_node(&cst, &agent("lead"), Some("ty-old"), &["task", "channel:y"], json!({}))
            .unwrap_err(),
        "agent:lead",
    );

    // In-proc disable via `Swarm.disabled` or `ChannelPolicy.enabled = false` restores writes
    // while keeping `review_gate` active.
    for sw in [
        Swarm { disabled: vec![CHANNEL_POLICY_NAME.into()], ..Swarm::default() },
        Swarm {
            channel_policy: ChannelPolicy { enabled: false, ..Default::default() },
            ..Swarm::default()
        },
    ] {
        let dst = hooked_store(&sw);
        put_channel(&dst, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
        task_create(
            &dst,
            &agent("lead"),
            TaskCreateReq {
                id: Some("t-open".into()),
                title: "unopinionated".into(),
                channel: Some("general".into()),
                required_approvals: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dst
            .edge_put_kind(
                &agent("lead"),
                "agent:lead",
                &Handle::Node("t-open".into()),
                EDGE_KIND_APPROVES,
            )
            .is_err());
    }

    // `plugin.toml` declares `channel_policy` cleanly and preserves all 16 tools + `review_gate`.
    let manifest: PluginManifest = toml::from_str(&raw_plugin_toml()).unwrap();
    let mut got_tools: Vec<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    let mut want_tools: Vec<&str> = SWARM_DOMAIN_TOOL_NAMES.to_vec();
    got_tools.sort_unstable();
    want_tools.sort_unstable();
    assert_eq!(got_tools.len(), 13);
    assert_eq!(got_tools, want_tools);
    assert_eq!(
        got_tools,
        vec![
            "channel_subscribe",
            "channel_unsubscribe",
            "goal_upsert",
            "node_merge",
            "node_readiness",
            "set_waiting_on",
            "store_branch_lineage",
            "store_conversation",
            "store_fork",
            "store_react",
            "store_reply",
            "tags_merge",
            "tags_similar",
        ]
    );
    let cp = manifest.groups.iter().find(|g| g.name == CHANNEL_POLICY_NAME).expect("channel_policy");
    assert_eq!(cp.scope.as_deref(), Some("store"));
    let schema = cp.config_schema.as_ref().expect("channel_policy config_schema");
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(schema["properties"].get("primary_lead").is_some());
    assert!(schema["properties"].get("primary_channel").is_some());
    let rg = manifest.groups.iter().find(|g| g.name == "review_gate").expect("review_gate");
    let rg_schema = rg.config_schema.as_ref().expect("review_gate config_schema");
    assert_eq!(rg_schema["additionalProperties"], json!(false));
    for key in ["default_required_approvals", "block_self_approve", "mode", "reviewers"] {
        assert!(rg_schema["properties"].get(key).is_some(), "missing review_gate.{key}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_impromptu_swarm_startup_disable_and_live_config_reload_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = write_oop_plugin_dir(dir.path());
    let cfg_path = dir.path().join("config.toml");

    // 1. Start OOP `impromptu-swarm` with `[plugins.channel_policy] enabled = false`.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = false");
    let st = in_memory_store();
    configure_swarm_store(&st);
    let hooks = st.hooks().expect("StoreHooks");
    assert_eq!(
        hooks.load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default()).await.unwrap(),
        1
    );

    let owner = human("owner");
    let primary = agent("lead");
    let lead_x = agent("lead-x");
    put_channel(&st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_channel(&st, &owner, "x", TAG_CHANNEL_KIND_AGENT);
    put_channel(&st, &owner, "y", TAG_CHANNEL_KIND_AGENT);
    bind_lead(&st, &agent("lead"), "agent:lead", "main");
    bind_lead(&st, &agent("lead-x"), "agent:lead-x", "x");
    bind_lead(&st, &agent("lead-y"), "agent:lead-y", "y");

    // Disabled at startup: unopinionated `Store` and `task_*` writes succeed, while `review_gate`
    // stays active.
    put_node(
        &st,
        &lead_x,
        Some("t-off-gen"),
        &["task", "status:todo", "channel:general"],
        json!({"title": "allowed while off", "required_approvals": 1}),
    )
    .unwrap();
    put_node(
        &st,
        &lead_x,
        Some("t-off-y"),
        &["task", "status:todo", "channel:y"],
        json!({"title": "cross-channel while off"}),
    )
    .unwrap();
    assert!(st
        .edge_put_kind(
            &lead_x,
            "agent:lead-x",
            &Handle::Node("t-off-gen".into()),
            EDGE_KIND_APPROVES,
        )
        .is_err());

    // 2. Live `config/reload` enabling `channel_policy` immediately enforces both rules over OOP.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = true");
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);

    assert_vetoed_contains(
        put_node(
            &st,
            &primary,
            Some("t-veto-gen"),
            &["task", "status:todo", "channel:general"],
            json!({"title": "vetoed on general"}),
        )
        .unwrap_err(),
        "channel-kind:human",
    );
    assert_vetoed_contains(
        put_node(
            &st,
            &lead_x,
            Some("t-veto-y"),
            &["task", "status:todo", "channel:y"],
            json!({"title": "vetoed on y"}),
        )
        .unwrap_err(),
        "owned by: [agent:lead-y]",
    );
    assert_vetoed_contains(
        task_update(
            &st,
            &lead_x,
            TaskUpdateReq {
                task_id: "t-off-y".into(),
                owner: Some("agent:w1".into()),
                ..Default::default()
            },
        )
        .unwrap_err(),
        "cannot staff task 't-off-y'",
    );
    // Allowed paths over OOP: `lead-x` in `x`, `primary` (bound only to `main`) via `task_create` on `main`.
    put_node(
        &st,
        &lead_x,
        Some("t-on-x"),
        &["task", "status:todo", "channel:x"],
        json!({"title": "ok in x"}),
    )
    .unwrap();
    task_create(
        &st,
        &primary,
        TaskCreateReq {
            id: Some("t-on-y".into()),
            title: "primary ok on main".into(),
            ..Default::default()
        },
    )
    .unwrap();

    // 3. Invalid live `config/reload` fails closed and leaves `channel_policy` enforced.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = true\nbogus = 1");
    assert!(hooks.reload_oop_configs(&cfg_path).await.is_err());
    assert_vetoed_contains(
        put_node(&st, &primary, Some("t-still-on"), &["task", "channel:general"], json!({}))
            .unwrap_err(),
        "channel-kind:human",
    );

    // 4. Live `config/reload` disabling `channel_policy` restores unopinionated writes while
    //    leaving `Store` and `task_*` capability tools operational.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.channel_policy]\nenabled = false");
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);

    st.node_put(
        &lead_x,
        NodePutReq {
            id: Some("t-reoff-gen".into()),
            tags: vec!["task".into(), "channel:general".into()],
            body: json!({"title": "restored"}),
            expected_version: None,
        },
    )
    .unwrap();
    task_update(
        &st,
        &lead_x,
        TaskUpdateReq {
            task_id: "t-on-x".into(),
            channel: Some("y".into()),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let mut tool_ctx = Context::new();
    let router = StoreRouter::new(st.clone(), lead_x.clone());
    register_swarm_domain_tools(&mut tool_ctx, &router);
    router.register(&mut tool_ctx);
    let tslot = impromptu_tasks::TaskStoreSlot::with_store(Arc::new(st.clone()), lead_x.clone(), impromptu_tasks::TasksConfig::default());
    for f in impromptu_tasks::build_task_tools(&tslot) { tool_ctx.func(f); }
    let tc = tool_ctx.funcs.iter().find(|f| f.name == "task_create").expect("task_create tool");
    let out = tc
        .invoke(
            Input::new(
                "task_create",
                Event::new(
                    "tool.call",
                    json!({"id": "t-tool-gen", "title": "via tool", "channel": "general"}),
                ),
                1,
            ),
            None,
        )
        .await
        .expect("task_create capability tool remains operational");
    let parsed: Value = out.value.clone();
    assert_eq!(parsed["task"]["id"], json!("t-tool-gen"));
    assert!(st.node_get("t-tool-gen").unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoped_lead_unscoped_tasks_canonical_channel_ids_and_non_lead_self_bind() {
    let st = hooked_store(&Swarm::default());
    let owner = human("owner");
    let store_caller = Caller::store();
    let primary = agent("lead");
    let lead_x = agent("lead-x");
    let lead_y = agent("lead-y");
    let lead_2 = agent("lead-2");
    let w1 = agent("w1");
    let r1 = agent("r1");
    let boot = agent("boot");

    register_actor(&st, &owner, "agent:lead", &["lead"]);
    register_actor(&st, &owner, "agent:lead-x", &["lead"]);
    register_actor(&st, &owner, "agent:lead-y", &["lead"]);
    register_actor(&st, &owner, "agent:lead-2", &["lead"]);
    register_actor(&st, &owner, "agent:w1", &["worker"]);
    register_actor(&st, &owner, "agent:r1", &["reviewer"]);

    put_channel(&st, &owner, "general", TAG_CHANNEL_KIND_HUMAN);
    put_channel(&st, &owner, "x", TAG_CHANNEL_KIND_AGENT);
    bind_lead(&st, &lead_x, "agent:lead-x", "x");

    // 1. Unscoped & main-channel tasks: BoardWide (owner, primary lead), UnboundLead, NonLead, and store succeed.
    put_node(&st, &owner, Some("tu-owner"), &["task", "status:todo"], json!({"title": "tu-owner"}))
        .unwrap();
    for (caller, id) in [(&primary, "tu-primary"), (&lead_2, "tu-unbound"), (&w1, "tu-worker")] {
        task_create(
            &st,
            caller,
            TaskCreateReq { id: Some(id.into()), title: id.into(), ..Default::default() },
        )
        .unwrap();
    }
    st.commit_as(
        &store_caller,
        &[],
        &[CommitOp::PutNode {
            id: Some("tu-owned-by-x".into()),
            tags: vec!["task".into(), "status:todo".into()],
            owner: lead_x.principal.clone(),
            body: json!({"title": "unscoped legacy"}),
        }],
    )
    .unwrap();
    task_update(
        &st,
        &lead_2,
        TaskUpdateReq {
            task_id: "tu-owner".into(),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    st.edge_put_kind(&w1, "tu-owner", &Handle::Agent("r1".into()), EDGE_KIND_REVIEW_BY).unwrap();

    // ScopedLead (`lead-x`) cannot create main-channel or unscoped tasks.
    let esc_create = task_create(
        &st,
        &lead_x,
        TaskCreateReq {
            id: Some("tu-escape".into()),
            title: "escape".into(),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(esc_create, "in 'unscoped'");
    let esc_put = put_node(&st, &lead_x, Some("tu-raw"), &["task"], json!({})).unwrap_err();
    assert_vetoed_by_channel_policy(esc_put, "in 'unscoped'");

    // ScopedLead cannot clear or move `channel:x` off its own task via `task_update` or `RemoveTags`.
    put_node(
        &st,
        &lead_x,
        Some("tx-1"),
        &["task", "status:todo", "channel:x"],
        json!({"title": "in x"}),
    )
    .unwrap();
    let clear_err = task_update(
        &st,
        &lead_x,
        TaskUpdateReq { task_id: "tx-1".into(), channel: Some("".into()), ..Default::default() },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(clear_err, "cannot move task 'tx-1'");
    put_node(&st, &lead_x, Some("tx-tag-only"), &["task", "channel:x"], json!({})).unwrap();
    let strip_err = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::RemoveTags {
                id: "tx-tag-only".into(),
                tags: vec!["channel:x".into()],
                actor: lead_x.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(strip_err, "in 'unscoped'");

    // ScopedLead cannot update, pull into `channel:x`, staff, or delete an unscoped task.
    let upd_err = task_update(
        &st,
        &lead_x,
        TaskUpdateReq {
            task_id: "tu-owner".into(),
            title: Some("hijack".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(upd_err, "in 'unscoped'");
    let pull_err = task_update(
        &st,
        &lead_x,
        TaskUpdateReq {
            task_id: "tu-owner".into(),
            channel: Some("x".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_vetoed_by_channel_policy(pull_err, "cannot move task 'tu-owner'");
    let pull_tag_err = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::AddTags {
                id: "tu-owner".into(),
                tags: vec!["channel:x".into()],
                actor: lead_x.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(pull_tag_err, "in 'unscoped'");
    for (src, dst, kind) in [
        ("tu-owner", Handle::Agent("w1".into()), EDGE_KIND_ASSIGNED_TO),
        ("agent:lead-x", Handle::Node("tu-owner".into()), EDGE_KIND_ASSIGNED_TO),
        ("tu-owner", Handle::Agent("r1".into()), EDGE_KIND_REVIEW_BY),
        ("agent:lead-x", Handle::Node("tu-owner".into()), EDGE_KIND_REVIEW_BY),
    ] {
        let put_err = st
            .commit_as(
                &lead_x,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead_x.principal.clone(),
                    src: src.into(),
                    dst: dst.clone(),
                    kind: Some(kind.into()),
                }],
            )
            .unwrap_err();
        assert_vetoed_by_channel_policy(put_err, "cannot staff task 'tu-owner' in 'unscoped'");
        let del_err = st
            .commit_as(
                &lead_x,
                &[],
                &[CommitOp::DeleteEdge {
                    actor: lead_x.principal.clone(),
                    src: src.into(),
                    dst,
                    kind: Some(kind.into()),
                }],
            )
            .unwrap_err();
        assert_vetoed_by_channel_policy(del_err, "cannot staff task 'tu-owner' in 'unscoped'");
    }
    let del_err = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::DeleteNode {
                id: "tu-owned-by-x".into(),
                actor: lead_x.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(del_err, "cannot delete task 'tu-owned-by-x' in 'unscoped'");

    let sf = store_state_fn(st.clone());
    let policy = ChannelPolicy::default();
    assert_eq!(
        policy
            .check_commit(
                &lead_x.principal,
                &[CommitOp::PutNode {
                    id: Some("tu-typed".into()),
                    tags: vec!["task".into()],
                    owner: lead_x.principal.clone(),
                    body: json!({}),
                }],
                &sf,
            )
            .await,
        Err(ChannelPolicyError::CrossChannelLead {
            caller: "agent:lead-x".into(),
            task_id: "tu-typed".into(),
            channel: "unscoped".into(),
            action: TaskAction::Create,
            caller_channels: vec!["channel:x".into()],
            channel_leads: Vec::new(),
        })
    );

    // 2. Non-canonical `channel:*` node IDs and `leads` edge targets are rejected on write.
    for bad_id in ["channel:General", "CHANNEL:general", "channel:#general", "channel:bad&name"] {
        let op = CommitOp::PutNode {
            id: Some(bad_id.into()),
            tags: vec![TAG_CHANNEL.into(), TAG_CHANNEL_KIND_HUMAN.into()],
            owner: owner.principal.clone(),
            body: json!({}),
        };
        assert_eq!(
            policy.check_commit(&owner.principal, std::slice::from_ref(&op), &sf).await,
            Err(ChannelPolicyError::InvalidChannelName {
                subject: bad_id.into(),
                raw: bad_id.into(),
            })
        );
        let err = st.commit_as(&owner, &[], &[op]).unwrap_err();
        assert_vetoed_by_channel_policy(err, "invalid channel");
    }
    for bad_dst in ["channel:Y", "CHANNEL:y", "channel:#y", "channel:bad&name"] {
        let op = CommitOp::PutEdge {
            actor: lead_y.principal.clone(),
            src: lead_y.principal.clone(),
            dst: Handle::Node(bad_dst.into()),
            kind: Some(EDGE_LEADS.into()),
        };
        assert_eq!(
            policy.check_commit(&lead_y.principal, std::slice::from_ref(&op), &sf).await,
            Err(ChannelPolicyError::InvalidChannelName {
                subject: "leads:agent:lead-y".into(),
                raw: bad_dst.into(),
            })
        );
        assert!(matches!(
            policy.check_commit(&owner.principal, std::slice::from_ref(&op), &sf).await,
            Err(ChannelPolicyError::InvalidChannelName { .. })
        ));
        let err = st.commit_as(&lead_y, &[], &[op]).unwrap_err();
        assert_vetoed_by_channel_policy(err, "invalid channel");
    }

    // Legacy mixed-case `channel:*` nodes and `leads` edges remain deletable for cleanup (while
    // non-owners still cannot delete a legacy `channel-kind:human` node or drop a `leads` edge).
    st.commit_as(
        &store_caller,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("channel:Legacy".into()),
                tags: vec![TAG_CHANNEL.into(), TAG_CHANNEL_KIND_HUMAN.into()],
                owner: owner.principal.clone(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("channel:LegacyOwnedByX".into()),
                tags: vec![TAG_CHANNEL.into(), TAG_CHANNEL_KIND_HUMAN.into()],
                owner: lead_x.principal.clone(),
                body: json!({}),
            },
            CommitOp::PutEdge {
                actor: store_caller.principal.clone(),
                src: lead_y.principal.clone(),
                dst: Handle::Node("channel:Legacy".into()),
                kind: Some(EDGE_LEADS.into()),
            },
        ],
    )
    .unwrap();
    let non_owner_del = st
        .commit_as(
            &lead_x,
            &[],
            &[CommitOp::DeleteNode {
                id: "channel:LegacyOwnedByX".into(),
                actor: lead_x.principal.clone(),
            }],
        )
        .unwrap_err();
    assert_vetoed_by_channel_policy(non_owner_del, "requires human board owner");
    st.commit_as(
        &owner,
        &[],
        &[CommitOp::DeleteNode { id: "channel:Legacy".into(), actor: owner.principal.clone() }],
    )
    .unwrap();
    for legacy_dst in ["channel:Legacy", "channel:bad&name"] {
        let del_edge = CommitOp::DeleteEdge {
            actor: owner.principal.clone(),
            src: lead_y.principal.clone(),
            dst: Handle::Node(legacy_dst.into()),
            kind: Some(EDGE_LEADS.into()),
        };
        policy.check_commit(&owner.principal, std::slice::from_ref(&del_edge), &sf).await.unwrap();
        assert!(matches!(
            policy.check_commit(&lead_y.principal, &[del_edge], &sf).await,
            Err(ChannelPolicyError::LeadsEdgeForbidden { .. })
        ));
    }
    st.commit_as(
        &store_caller,
        &[],
        &[CommitOp::DeleteEdge {
            actor: store_caller.principal.clone(),
            src: lead_y.principal.clone(),
            dst: Handle::Node("channel:Legacy".into()),
            kind: Some(EDGE_LEADS.into()),
        }],
    )
    .unwrap();

    // 3. Registered non-lead actors (`role:worker`, `role:reviewer`) cannot self-bind `leads` on
    //    unowned channels, while `role:lead` and unregistered bootstrap actors still can.
    for non_lead in [&w1, &r1] {
        let err = st
            .commit_as(
                non_lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: non_lead.principal.clone(),
                    src: non_lead.principal.clone(),
                    dst: Handle::Node("channel:free".into()),
                    kind: Some(EDGE_LEADS.into()),
                }],
            )
            .unwrap_err();
        assert_vetoed_by_channel_policy(err, "registered non-lead actor");
    }
    bind_lead(&st, &lead_2, "agent:lead-2", "free");
    bind_lead(&st, &boot, "agent:boot", "bootstrap");
}
