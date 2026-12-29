use impromptu_core::state::{
    sha256_hex_json, AgentCommandNode, AgentCommandSpec, ColSpec, ColType, CommandHandlerRegistry,
    CommitMeta, CommitOp, DefaultCommandHandlerRegistry, Handle, NodeKind, NodeSchema,
    OneWayApproval, Precondition, SqlVal, TableSpec, E_APPROVAL_REQUIRED, E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_diff::{
    register_diff_command_handlers, register_diff_graph_schemas, DiffCommandRuntime,
    DiffConfig, OP_DIFF_CAPTURE_SNAPSHOT, OP_DIFF_COMMENT, OP_DIFF_REVIEW_SUBMIT,
    OP_DIFF_REVERT, OP_DIFF_SHOW, OP_DIFF_STAGE, OP_DIFF_STATUS,
};
use impromptu_store::{
    in_memory_store, register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, ProtectedWrites, Store, StoreCommandLeaseBackend,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const MALLORY: &str = "human:mallory";
const WORKER_A: &str = "agent:worker-a";

fn setup_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    store
        .register_graph_schemas(register_diff_graph_schemas)
        .expect("register diff schemas");
    for extra in ["blob_ref", "approval", "task", "task_seq"] {
        if store.graph_schema_registry().node_schema(extra).is_none() {
            store
                .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                .expect("register extra schema");
        }
    }
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
    store
}

fn enable_multi_user_owner(store: &Store, owner: &str) {
    store
        .backend()
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: vec![],
            versioned: true,
        })
        .expect("ensure store_members");
    store
        .backend()
        .commit_with_meta(
            owner,
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(owner.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(owner.into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                actor: owner.into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .expect("seed store_members owner");
}

fn make_executor(store: &Store, runtime: Arc<DiffCommandRuntime>) -> CommandExecutor {
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_diff_command_handlers(&mut reg, runtime).expect("register diff handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "worker-a",
        WORKER_A,
        Some("worker".into()),
        "boot-diff-1",
    );
    cfg.max_result_bytes = 256 * 1024;
    CommandExecutor::new(cfg, backend, reg)
}

fn commit_cmd(
    store: &Store,
    caller: &str,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
    approval: Option<OneWayApproval>,
) {
    let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent("worker-a".into()), op, door);
    spec.params = params;
    spec.approval = approval;
    let ops = spec.to_commit_ops(caller).expect("build command ops");
    store
        .backend()
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: cmd_id.to_string(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit command");
}

fn commit_approval_node(
    store: &Store,
    actor: &str,
    approval_id: &str,
    cmd_id: &str,
    op: &str,
    params: &Value,
) {
    let psha = sha256_hex_json(params);
    store
        .backend()
        .commit_with_meta(
            actor,
            &[Precondition::NodeVersion {
                id: approval_id.to_string(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(approval_id.to_string()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: actor.to_string(),
                body: json!({
                    "command_id": cmd_id,
                    "op": op,
                    "params_sha256": psha,
                    "verdict": "approve",
                    "expires_at_ms": store.now_ms() + 60_000,
                }),
            }],
            &CommitMeta::default(),
        )
        .expect("commit approval node");
}

fn read_cmd(store: &Store, cmd_id: &str) -> AgentCommandNode {
    let node = store.node_get(cmd_id).unwrap().expect("cmd exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse AgentCommandNode")
}

fn has_git_binary() -> bool {
    if Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return true;
    }
    let require = std::env::var("IMP_REQUIRE_GIT").ok().as_deref() == Some("1")
        || std::env::var_os("CARGO").is_some();
    assert!(!require, "`git` binary is required in PATH for git diff tests");
    false
}

fn run_git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_sample_repo(dir: &Path) {
    run_git_ok(dir, &["init", "-q"]);
    run_git_ok(dir, &["config", "user.email", "alice@example.com"]);
    run_git_ok(dir, &["config", "user.name", "Alice"]);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn greet() -> i32 { 1 }\n").unwrap();
    run_git_ok(dir, &["add", "src/lib.rs"]);
    run_git_ok(dir, &["commit", "-m", "initial"]);
}

#[tokio::test]
async fn diff_store_capture_show_comment_review_and_security_gates() {
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);

    let ws_parent = TempDir::new().unwrap();
    let repo_dir = ws_parent.path().join("repo");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn greet() -> i32 { 42 }\n").unwrap();

    let outside_dir = TempDir::new().unwrap();
    let outside_file = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_file, "top-secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_file, repo_dir.join("escape_link.txt")).unwrap();

    let runtime = Arc::new(
        DiffCommandRuntime::new(DiffConfig::default())
            .with_allowed_workspace_roots(vec![ws_parent.path().to_path_buf()]),
    );
    let exec = make_executor(&store, runtime);
    let stop = CancellationToken::new();
    let root_str = repo_dir.to_string_lossy().into_owned();

    let sample_patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn greet() -> i32 { 1 }
+pub fn greet() -> i32 { 42 }
";
    let cref = "patch:worktree-store-1";

    // 1. diff.capture_snapshot pins inline patch idempotently.
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-s-cap-1",
        OP_DIFF_CAPTURE_SNAPSHOT,
        DoorClass::TwoWay,
        json!({ "change_ref": cref, "patch": sample_patch, "title": "Greet 42" }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-cap-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cap1 = read_cmd(&store, "cmd:diff-s-cap-1").result.unwrap();
    assert_eq!(cap1["created"], true);
    let snap_hash = cap1["rev"]["snapshot_hash"].as_str().unwrap().to_string();

    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-s-cap-2",
        OP_DIFF_CAPTURE_SNAPSHOT,
        DoorClass::TwoWay,
        json!({ "change_ref": cref, "patch": sample_patch }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-cap-2", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cap2 = read_cmd(&store, "cmd:diff-s-cap-2").result.unwrap();
    assert_eq!(cap2["created"], false);

    // 2. diff.status lists captured Store change; diff.show reads FileDiff for src/lib.rs.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-status",
        OP_DIFF_STATUS,
        DoorClass::Read,
        json!({}),
        None,
    );
    let out = exec.process_command("cmd:diff-s-status", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let st_res = read_cmd(&store, "cmd:diff-s-status").result.unwrap();
    assert!(!st_res["page"]["items"].as_array().unwrap().is_empty());

    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-show",
        OP_DIFF_SHOW,
        DoorClass::Read,
        json!({ "change_ref": cref, "path": "src/lib.rs" }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-show", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let show_res = read_cmd(&store, "cmd:diff-s-show").result.unwrap();
    assert_eq!(show_res["file"]["path"], "src/lib.rs");
    assert_eq!(show_res["hunks"].as_array().unwrap().len(), 1);

    // 3. diff.comment create -> reply -> resolve + diff.review.submit idempotency.
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-s-cmt",
        OP_DIFF_COMMENT,
        DoorClass::TwoWay,
        json!({
            "action": "create",
            "change_ref": cref,
            "kind": "action",
            "body": "Please add doc comment.",
            "anchor": {
                "kind": "line",
                "path": "src/lib.rs",
                "side": "new",
                "line": 1,
                "rev_id": "r1",
                "snapshot_hash": snap_hash
            }
        }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-cmt", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cid = read_cmd(&store, "cmd:diff-s-cmt").result.unwrap()["created_comment_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-reply",
        OP_DIFF_COMMENT,
        DoorClass::TwoWay,
        json!({ "action": "reply", "comment_id": cid, "body": "On it" }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-reply", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Human resolves action thread cleanly.
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-s-resolve",
        OP_DIFF_COMMENT,
        DoorClass::TwoWay,
        json!({ "action": "resolve", "comment_id": cid, "resolved": true }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-resolve", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // diff.review.submit spawns task for human owner and deduplicates on client_op_id.
    for cmd_id in ["cmd:diff-s-rev-1", "cmd:diff-s-rev-2"] {
        commit_cmd(
            &store,
            ALICE,
            cmd_id,
            OP_DIFF_REVIEW_SUBMIT,
            DoorClass::TwoWay,
            json!({
                "change_ref": cref,
                "client_op_id": "rev-store-op-1",
                "drafts": [{
                    "anchor": {
                        "kind": "file",
                        "path": "src/lib.rs",
                        "rev_id": "r1",
                        "snapshot_hash": snap_hash
                    },
                    "body": "Add unit test",
                    "kind": "action",
                    "spawn_task": true
                }]
            }),
            None,
        );
        let out = exec.process_command(cmd_id, &stop).await.unwrap();
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    }
    let rev1 = read_cmd(&store, "cmd:diff-s-rev-1").result.unwrap();
    let rev2 = read_cmd(&store, "cmd:diff-s-rev-2").result.unwrap();
    assert_eq!(rev1["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(rev1["deduplicated"], false);
    assert_eq!(rev2["deduplicated"], true);

    // 4. Security gates (unconditional, pre-git): disallowed workspace root, traversal, symlink escape, OneWay approval pinning.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-out-root",
        OP_DIFF_STATUS,
        DoorClass::Read,
        json!({ "repo_root": outside_dir.path().to_string_lossy() }),
        None,
    );
    let out = exec.process_command("cmd:diff-s-out-root", &stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // Empty allowed_workspace_roots also fails closed by default.
    let empty_exec = make_executor(&store, Arc::new(DiffCommandRuntime::default()));
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-empty-roots",
        OP_DIFF_STATUS,
        DoorClass::Read,
        json!({ "repo_root": root_str }),
        None,
    );
    let out = empty_exec
        .process_command("cmd:diff-s-empty-roots", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    for (idx, bad) in ["../secret.txt", "/etc/passwd", "-rf", ".git/config", "escape_link.txt"]
        .iter()
        .enumerate()
    {
        let stage_id = format!("cmd:diff-s-bad-stage-{idx}");
        commit_cmd(
            &store,
            WORKER_A,
            &stage_id,
            OP_DIFF_STAGE,
            DoorClass::TwoWay,
            json!({ "repo_root": root_str, "paths": [bad] }),
            None,
        );
        let out = exec.process_command(&stage_id, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "stage {bad}: {out:?}"
        );

        let rev_id = format!("cmd:diff-s-bad-rev-{idx}");
        commit_cmd(
            &store,
            ALICE,
            &rev_id,
            OP_DIFF_REVERT,
            DoorClass::OneWay,
            json!({ "repo_root": root_str, "paths": [bad], "remove_untracked": true }),
            Some(OneWayApproval {
                approval_ref: format!("inline:s-rev-{idx}"),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let out = exec.process_command(&rev_id, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "revert {bad}: {out:?}"
        );
    }

    // diff.revert OneWay pinning gates.
    let revert_params = json!({ "repo_root": root_str, "paths": ["src/lib.rs"] });
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-rev-unapproved",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params.clone(),
        None,
    );
    let out = exec
        .process_command("cmd:diff-s-rev-unapproved", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    commit_approval_node(
        &store,
        ALICE,
        "approval:diff-s-bad-hash",
        "cmd:diff-s-rev-bad-hash",
        OP_DIFF_REVERT,
        &json!({ "repo_root": root_str, "paths": ["other.rs"] }),
    );
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-s-rev-bad-hash",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:diff-s-bad-hash".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:diff-s-rev-bad-hash", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    commit_cmd(
        &store,
        MALLORY,
        "cmd:diff-s-rev-mallory",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params,
        Some(OneWayApproval {
            approval_ref: "inline:s-mallory".into(),
            approved_by: MALLORY.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:diff-s-rev-mallory", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "top-secret\n");
}

#[tokio::test]
async fn diff_snapshot_comment_review_stage_and_revert_lifecycle() {
    if !has_git_binary() {
        return;
    }
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);

    let ws_parent = TempDir::new().unwrap();
    let repo_dir = ws_parent.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_sample_repo(&repo_dir);

    let outside_dir = TempDir::new().unwrap();
    std::fs::write(outside_dir.path().join("secret.txt"), "top-secret\n").unwrap();

    // Modify tracked file inside repo_dir.
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn greet() -> i32 { 42 }\n").unwrap();

    let runtime = Arc::new(
        DiffCommandRuntime::new(DiffConfig::default())
            .with_allowed_workspace_roots(vec![ws_parent.path().to_path_buf()]),
    );
    let exec = make_executor(&store, runtime);
    let stop = CancellationToken::new();
    let root_str = repo_dir.to_string_lossy().into_owned();

    // 1. diff.status lists live git working-tree modification.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-status-1",
        OP_DIFF_STATUS,
        DoorClass::Read,
        json!({ "repo_root": root_str }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-status-1", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let status_res = read_cmd(&store, "cmd:diff-status-1").result.unwrap();
    assert_eq!(status_res["clean"], false);
    assert_eq!(status_res["files"][0]["path"], "src/lib.rs");

    // 2. diff.show returns live git diff parsed into snapshot & file_diffs.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-show-1",
        OP_DIFF_SHOW,
        DoorClass::Read,
        json!({ "repo_root": root_str, "path": "src/lib.rs" }),
        None,
    );
    let out = exec.process_command("cmd:diff-show-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let show_res = read_cmd(&store, "cmd:diff-show-1").result.unwrap();
    assert!(show_res["patch"].as_str().unwrap().contains("+pub fn greet() -> i32 { 42 }"));
    assert_eq!(show_res["snapshot"]["files"][0]["path"], "src/lib.rs");

    // 3. diff.capture_snapshot pins live git diff into Store and is idempotent.
    let cref = "patch:worktree-demo-1";
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-cap-1",
        OP_DIFF_CAPTURE_SNAPSHOT,
        DoorClass::TwoWay,
        json!({ "change_ref": cref, "repo_root": root_str, "title": "Greet 42" }),
        None,
    );
    let out = exec.process_command("cmd:diff-cap-1", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cap1 = read_cmd(&store, "cmd:diff-cap-1").result.unwrap();
    assert_eq!(cap1["created"], true);
    let snap_hash = cap1["rev"]["snapshot_hash"].as_str().unwrap().to_string();

    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-cap-2",
        OP_DIFF_CAPTURE_SNAPSHOT,
        DoorClass::TwoWay,
        json!({ "change_ref": cref, "repo_root": root_str }),
        None,
    );
    let out = exec.process_command("cmd:diff-cap-2", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cap2 = read_cmd(&store, "cmd:diff-cap-2").result.unwrap();
    assert_eq!(cap2["created"], false);

    // 4. diff.comment creates a comment + diff.review.submit spawns task for human owner.
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-comment-1",
        OP_DIFF_COMMENT,
        DoorClass::TwoWay,
        json!({
            "action": "create",
            "change_ref": cref,
            "kind": "note",
            "body": "Looks cleaner with 42.",
            "anchor": {
                "kind": "line",
                "path": "src/lib.rs",
                "side": "new",
                "line": 1,
                "rev_id": "r1",
                "snapshot_hash": snap_hash
            }
        }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-comment-1", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let cmt_res = read_cmd(&store, "cmd:diff-comment-1").result.unwrap();
    let comment_id = cmt_res["created_comment_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    // Reply & resolve via diff.comment.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-comment-reply",
        OP_DIFF_COMMENT,
        DoorClass::TwoWay,
        json!({ "action": "reply", "comment_id": comment_id, "body": "Ack!" }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-comment-reply", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Human owner submits review spawning a task via diff.review.submit.
    commit_cmd(
        &store,
        ALICE,
        "cmd:diff-rev-submit",
        OP_DIFF_REVIEW_SUBMIT,
        DoorClass::TwoWay,
        json!({
            "change_ref": cref,
            "client_op_id": "rev-op-1",
            "drafts": [{
                "anchor": {
                    "kind": "file",
                    "path": "src/lib.rs",
                    "rev_id": "r1",
                    "snapshot_hash": snap_hash
                },
                "body": "Add unit test for greet()",
                "kind": "action",
                "spawn_task": true
            }]
        }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-rev-submit", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let rev_res = read_cmd(&store, "cmd:diff-rev-submit").result.unwrap();
    assert_eq!(rev_res["tasks"].as_array().unwrap().len(), 1);

    // 5. diff.stage stages and unstages src/lib.rs.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-stage-1",
        OP_DIFF_STAGE,
        DoorClass::TwoWay,
        json!({ "repo_root": root_str, "paths": ["src/lib.rs"] }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-stage-1", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let stg = read_cmd(&store, "cmd:diff-stage-1").result.unwrap();
    assert_eq!(stg["files"][0]["staged"], true);

    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-unstage-1",
        OP_DIFF_STAGE,
        DoorClass::TwoWay,
        json!({ "repo_root": root_str, "paths": ["src/lib.rs"], "unstage": true }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-unstage-1", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let ustg = read_cmd(&store, "cmd:diff-unstage-1").result.unwrap();
    assert_eq!(ustg["files"][0]["staged"], false);

    // 6. diff.revert enforces OneWay + op + params_sha256 pinning & active Store Owner.
    let revert_params = json!({ "repo_root": root_str, "paths": ["src/lib.rs"] });

    // Unapproved fails closed.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-rev-unapproved",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params.clone(),
        None,
    );
    let out = exec
        .process_command("cmd:diff-rev-unapproved", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert!(std::fs::read_to_string(repo_dir.join("src/lib.rs"))
        .unwrap()
        .contains("42"));

    // Mismatched params_sha256 fails closed.
    commit_approval_node(
        &store,
        ALICE,
        "approval:diff-bad-hash",
        "cmd:diff-rev-bad-hash",
        OP_DIFF_REVERT,
        &json!({ "repo_root": root_str, "paths": ["other.rs"] }),
    );
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-rev-bad-hash",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:diff-bad-hash".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:diff-rev-bad-hash", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // Non-owner human fails closed.
    commit_cmd(
        &store,
        MALLORY,
        "cmd:diff-rev-mallory",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:mallory".into(),
            approved_by: MALLORY.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:diff-rev-mallory", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // Verified human approval pinning exact op + params_sha256 reverts file cleanly!
    commit_approval_node(
        &store,
        ALICE,
        "approval:diff-ok",
        "cmd:diff-rev-ok",
        OP_DIFF_REVERT,
        &revert_params,
    );
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-rev-ok",
        OP_DIFF_REVERT,
        DoorClass::OneWay,
        revert_params,
        Some(OneWayApproval {
            approval_ref: "approval:diff-ok".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:diff-rev-ok", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert!(std::fs::read_to_string(repo_dir.join("src/lib.rs"))
        .unwrap()
        .contains("{ 1 }"));
}

#[tokio::test]
async fn diff_rejects_path_traversal_symlink_escape_and_disallowed_workspace_roots() {
    if !has_git_binary() {
        return;
    }
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);

    let ws_parent = TempDir::new().unwrap();
    let repo_dir = ws_parent.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_sample_repo(&repo_dir);

    let outside_dir = TempDir::new().unwrap();
    let outside_file = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_file, "secret\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_file, repo_dir.join("escape_link.txt")).unwrap();

    let runtime = Arc::new(
        DiffCommandRuntime::new(DiffConfig::default())
            .with_allowed_workspace_roots(vec![ws_parent.path().to_path_buf()]),
    );
    let exec = make_executor(&store, runtime);
    let stop = CancellationToken::new();
    let root_str = repo_dir.to_string_lossy().into_owned();

    // 1. Disallowed workspace root outside allowed_workspace_roots fails closed.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:diff-outside-root",
        OP_DIFF_STATUS,
        DoorClass::Read,
        json!({ "repo_root": outside_dir.path().to_string_lossy() }),
        None,
    );
    let out = exec
        .process_command("cmd:diff-outside-root", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 2. Traversal, option-injection, .git metadata, and symlink escapes fail closed on stage & revert.
    let bad_paths = [
        "../secret.txt",
        "/etc/passwd",
        "-rf",
        ".git/config",
        "escape_link.txt",
    ];
    for (idx, bad) in bad_paths.iter().enumerate() {
        let stage_id = format!("cmd:diff-bad-stage-{idx}");
        commit_cmd(
            &store,
            WORKER_A,
            &stage_id,
            OP_DIFF_STAGE,
            DoorClass::TwoWay,
            json!({ "repo_root": root_str, "paths": [bad] }),
            None,
        );
        let out = exec.process_command(&stage_id, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "stage {bad}: {out:?}"
        );

        let rev_id = format!("cmd:diff-bad-rev-{idx}");
        let rev_params = json!({ "repo_root": root_str, "paths": [bad], "remove_untracked": true });
        commit_cmd(
            &store,
            ALICE,
            &rev_id,
            OP_DIFF_REVERT,
            DoorClass::OneWay,
            rev_params,
            Some(OneWayApproval {
                approval_ref: format!("inline:rev-{idx}"),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let out = exec.process_command(&rev_id, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "revert {bad}: {out:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "secret\n");
}
