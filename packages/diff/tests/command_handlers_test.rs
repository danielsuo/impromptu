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

mod provenance_regressions {
    use super::*;
    use impromptu_core::state::{
        CommandContext, CommandHandler, CommitError, CommitResult, Node, OpCompletion,
        OpReserveResult, OpStatusRecord, StoreBackend, StoreEvent, StoreEventKind, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, DEFAULT_HUMAN_PRINCIPAL, POLICY_RBAC,
    };
    use std::sync::Mutex;

    type NodeMutator = Arc<dyn Fn(&mut Node) + Send + Sync>;
    type EventMutator = Arc<dyn Fn(&mut Vec<StoreEvent>) + Send + Sync>;
    type NodeReadCounts = Arc<Mutex<BTreeMap<String, usize>>>;

    struct OverlayBackend {
        inner: Arc<dyn StoreBackend>,
        node_reads: NodeReadCounts,
        node_mutator: Option<NodeMutator>,
        event_mutator: Option<EventMutator>,
    }

    impl OverlayBackend {
        fn wrap(
            inner: Arc<dyn StoreBackend>,
            node_mutator: Option<NodeMutator>,
            event_mutator: Option<EventMutator>,
        ) -> (Arc<dyn StoreBackend>, NodeReadCounts) {
            let node_reads = Arc::new(Mutex::new(BTreeMap::new()));
            let backend: Arc<dyn StoreBackend> = Arc::new(Self {
                inner,
                node_reads: Arc::clone(&node_reads),
                node_mutator,
                event_mutator,
            });
            (backend, node_reads)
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
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }
        fn lookup_commit_dedupe(
            &self,
            caller: &str,
            client_op_id: &str,
            request_hash: &str,
        ) -> Result<Option<CommitResult>, CommitError> {
            self.inner.lookup_commit_dedupe(caller, client_op_id, request_hash)
        }
        fn reserve_op(
            &self,
            caller: &str,
            client_op_id: &str,
            boot_id: &str,
            request_hash: &str,
        ) -> Result<OpReserveResult, CommitError> {
            self.inner.reserve_op(caller, client_op_id, boot_id, request_hash)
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
            self.inner.complete_op(caller, client_op_id, boot_id, completion)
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
                *self.node_reads.lock().unwrap().entry(id.clone()).or_insert(0) += 1;
            }
            let mut res = self.inner.read(req)?;
            match &mut res {
                StoreReadResult::Node(Some(node)) => {
                    if let Some(ref f) = self.node_mutator {
                        f(node);
                    }
                }
                StoreReadResult::Events(events) => {
                    if let Some(ref f) = self.event_mutator {
                        f(events);
                    }
                }
                _ => {}
            }
            Ok(res)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    fn resolve_handler(runtime: Arc<DiffCommandRuntime>, op: &str) -> Arc<dyn CommandHandler> {
        let mut reg = DefaultCommandHandlerRegistry::new();
        register_diff_command_handlers(&mut reg, runtime).expect("register diff handlers");
        reg.resolve(op).expect("resolve handler")
    }

    fn make_ctx(
        backend: Arc<dyn StoreBackend>,
        cmd_id: &str,
        op: &str,
        door: DoorClass,
    ) -> CommandContext {
        let now_ms = backend.now_ms();
        CommandContext {
            store_id: "primary".into(),
            store: backend,
            agent_id: None,
            agent_name: "worker-a".into(),
            agent_principal: WORKER_A.into(),
            role: Some("worker".into()),
            boot_id: "boot-diff-prov".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms,
        }
    }

    fn put_store_member(store: &Store, principal: &str, role: &str, status: &str) {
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
                "store",
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                    ]),
                    actor: "store".into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .expect("seed store_members row");
    }

    fn put_actor_node(store: &Store, principal: &str, tags: &[&str]) {
        store
            .backend()
            .commit_with_meta(
                "store",
                &[],
                &[CommitOp::PutNode {
                    id: Some(principal.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: "store".into(),
                    body: json!({}),
                }],
                &CommitMeta::default(),
            )
            .expect("seed actor node");
    }

    fn claim_cmd(store: &Store, cmd_id: &str) {
        store
            .backend()
            .commit_with_meta(
                WORKER_A,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: cmd_id.into(),
                        tags: vec!["status:queued".into()],
                        actor: WORKER_A.into(),
                    },
                    CommitOp::AddTags {
                        id: cmd_id.into(),
                        tags: vec!["status:claimed".into()],
                        actor: WORKER_A.into(),
                    },
                    CommitOp::PatchNode {
                        id: cmd_id.into(),
                        patch: json!({ "claimed_by": WORKER_A, "fencing_token": 1 }),
                        actor: WORKER_A.into(),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("claim command");
    }

    fn commit_approval_with_extra(
        store: &Store,
        approval_id: &str,
        cmd_id: &str,
        op: &str,
        params: &Value,
        extra: Value,
    ) {
        let mut body = json!({
            "command_id": cmd_id,
            "op": op,
            "params_sha256": sha256_hex_json(params),
            "verdict": "approve",
            "expires_at_ms": store.now_ms() + 60_000,
        });
        if let Some(map) = extra.as_object() {
            for (k, v) in map {
                body.as_object_mut().unwrap().insert(k.clone(), v.clone());
            }
        }
        store
            .backend()
            .commit_with_meta(
                ALICE,
                &[Precondition::NodeVersion {
                    id: approval_id.into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(approval_id.into()),
                    tags: vec!["approval".into(), "status:approved".into()],
                    owner: ALICE.into(),
                    body,
                }],
                &CommitMeta::default(),
            )
            .expect("commit approval node");
    }

    #[tokio::test]
    async fn diff_rejects_post_claim_non_status_and_malformed_tag_deltas() {
        let store = setup_store();
        enable_multi_user_owner(&store, ALICE);
        let status = resolve_handler(Arc::new(DiffCommandRuntime::default()), OP_DIFF_STATUS);
        let mut failures = Vec::new();

        // Valid post-claim status:* tag transitions succeed.
        commit_cmd(&store, ALICE, "cmd:diff-delta-ok", OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
        claim_cmd(&store, "cmd:diff-delta-ok");
        store
            .backend()
            .commit_with_meta(
                WORKER_A,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "cmd:diff-delta-ok".into(),
                        tags: vec!["status:claimed".into()],
                        actor: WORKER_A.into(),
                    },
                    CommitOp::AddTags {
                        id: "cmd:diff-delta-ok".into(),
                        tags: vec!["status:running".into()],
                        actor: WORKER_A.into(),
                    },
                ],
                &CommitMeta::default(),
            )
            .unwrap();
        let ok_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-delta-ok", OP_DIFF_STATUS, DoorClass::Read),
                json!({}),
            )
            .await;
        if ok_res.is_err() {
            failures.push(format!("valid status transition failed: {ok_res:?}"));
        }

        // Real executor AddTags adding a non-status:* tag after claim fails closed.
        commit_cmd(&store, ALICE, "cmd:diff-delta-add", OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
        claim_cmd(&store, "cmd:diff-delta-add");
        store
            .backend()
            .commit_with_meta(
                WORKER_A,
                &[],
                &[CommitOp::AddTags {
                    id: "cmd:diff-delta-add".into(),
                    tags: vec!["scope:elevated".into()],
                    actor: WORKER_A.into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let add_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-delta-add", OP_DIFF_STATUS, DoorClass::Read),
                json!({}),
            )
            .await;
        if !matches!(&add_res, Err(e) if e.code == E_APPROVAL_REQUIRED) {
            failures.push(format!("real post-claim AddTags allowed: {add_res:?}"));
        }

        // Real executor RemoveTags removing a non-status:* tag after claim fails closed.
        let rm_spec = AgentCommandSpec::new(
            "cmd:diff-delta-rm",
            Handle::Agent("worker-a".into()),
            OP_DIFF_STATUS,
            DoorClass::Read,
        );
        let mut rm_ops = rm_spec.to_commit_ops(ALICE).unwrap();
        if let CommitOp::PutNode { ref mut tags, .. } = rm_ops[0] {
            tags.push("label:keep".into());
        }
        store
            .backend()
            .commit_with_meta(ALICE, &[], &rm_ops, &CommitMeta::default())
            .unwrap();
        claim_cmd(&store, "cmd:diff-delta-rm");
        store
            .backend()
            .commit_with_meta(
                WORKER_A,
                &[],
                &[CommitOp::RemoveTags {
                    id: "cmd:diff-delta-rm".into(),
                    tags: vec!["label:keep".into()],
                    actor: WORKER_A.into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let rm_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-delta-rm", OP_DIFF_STATUS, DoorClass::Read),
                json!({}),
            )
            .await;
        if !matches!(&rm_res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("non-status tags")) {
            failures.push(format!("real post-claim RemoveTags allowed: {rm_res:?}"));
        }

        // Synthetic NodeTagsAdded / NodeTagsRemoved with missing, non-string, or legacy-only
        // "added"/"removed" payloads fail closed.
        let added_kind = StoreEventKind::NodeTagsAdded.as_str();
        let removed_kind = StoreEventKind::NodeTagsRemoved.as_str();
        for (label, target_kind, mode) in [
            ("added-missing", added_kind, "missing"),
            ("removed-missing", removed_kind, "missing"),
            ("added-non-string", added_kind, "non-string"),
            ("removed-non-string", removed_kind, "non-string"),
            ("added-legacy-only", added_kind, "legacy"),
            ("removed-legacy-only", removed_kind, "legacy"),
        ] {
            let (backend, _) = OverlayBackend::wrap(
                Arc::clone(store.backend()),
                None,
                Some(Arc::new(move |events| {
                    if let Some(ev) = events
                        .iter_mut()
                        .rev()
                        .find(|e| e.target == "cmd:diff-delta-ok" && e.kind == target_kind)
                    {
                        let obj = ev.payload.as_object_mut().unwrap();
                        obj.remove("delta");
                        match mode {
                            "missing" => {}
                            "non-string" => {
                                obj.insert("delta".into(), json!([123]));
                            }
                            "legacy" => {
                                let key = if target_kind == added_kind { "added" } else { "removed" };
                                obj.insert(key.into(), json!(["status:running"]));
                            }
                            _ => unreachable!(),
                        }
                    }
                })),
            );
            let res = status
                .execute(
                    &make_ctx(backend, "cmd:diff-delta-ok", OP_DIFF_STATUS, DoorClass::Read),
                    json!({}),
                )
                .await;
            if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED) {
                failures.push(format!("synthetic {label} allowed: {res:?}"));
            }
        }

        assert!(failures.is_empty(), "EC1 failures:\n{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn diff_enforces_owner_min_approver_role_and_single_approval_node_read() {
        let store = setup_store();
        enable_multi_user_owner(&store, ALICE);
        let rt = Arc::new(DiffCommandRuntime::default());
        let revert = resolve_handler(Arc::clone(&rt), OP_DIFF_REVERT);
        let status = resolve_handler(rt, OP_DIFF_STATUS);
        // Empty params reach E_INVALID_COMMAND immediately after approval verification (no git needed).
        let revert_params = json!({});
        let mut failures = Vec::new();

        for (label, extra) in [
            ("top-admin", json!({ "min_approver_role": "admin" })),
            ("top-member", json!({ "min_approver_role": "member" })),
            ("policy-admin", json!({ "approval_policy": { "min_approver_role": "admin" } })),
            ("policy-member", json!({ "approval_policy": { "min_approver_role": "member" } })),
            (
                "shadowed-top-admin",
                json!({
                    "min_approver_role": "admin",
                    "approval_policy": { "min_approver_role": "owner" }
                }),
            ),
        ] {
            let cmd_id = format!("cmd:diff-role-{label}");
            let appr_id = format!("approval:diff-role-{label}");
            commit_approval_with_extra(&store, &appr_id, &cmd_id, OP_DIFF_REVERT, &revert_params, extra);
            commit_cmd(
                &store,
                WORKER_A,
                &cmd_id,
                OP_DIFF_REVERT,
                DoorClass::OneWay,
                revert_params.clone(),
                Some(OneWayApproval {
                    approval_ref: appr_id.clone(),
                    approved_by: ALICE.into(),
                    approved_at_ms: Some(store.now_ms()),
                }),
            );
            let (backend, reads) = OverlayBackend::wrap(Arc::clone(store.backend()), None, None);
            let res = revert
                .execute(&make_ctx(backend, &cmd_id, OP_DIFF_REVERT, DoorClass::OneWay), revert_params.clone())
                .await;
            let count = reads.lock().unwrap().get(&appr_id).copied().unwrap_or(0);
            if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("min_approver_role")) {
                failures.push(format!("{label}: expected min_approver_role rejection, got {res:?}"));
            }
            if count != 1 {
                failures.push(format!("{label}: expected 1 node_get for {appr_id}, got {count}"));
            }
        }

        // Valid Owner-pinned approval reads lookup_id exactly once inside the handler.
        let ok_cmd = "cmd:diff-single-read";
        let ok_appr = "approval:diff-single-read";
        commit_approval_with_extra(&store, ok_appr, ok_cmd, OP_DIFF_REVERT, &revert_params, json!({}));
        commit_cmd(
            &store,
            WORKER_A,
            ok_cmd,
            OP_DIFF_REVERT,
            DoorClass::OneWay,
            revert_params.clone(),
            Some(OneWayApproval {
                approval_ref: ok_appr.into(),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let (backend, reads) = OverlayBackend::wrap(Arc::clone(store.backend()), None, None);
        let res = revert
            .execute(&make_ctx(backend, ok_cmd, OP_DIFF_REVERT, DoorClass::OneWay), revert_params)
            .await;
        let count = reads.lock().unwrap().get(ok_appr).copied().unwrap_or(0);
        if !matches!(&res, Err(e) if e.code == E_INVALID_COMMAND && e.message.contains("repo_root")) {
            failures.push(format!("valid revert approval did not reach param check: {res:?}"));
        }
        if count != 1 {
            failures.push(format!("valid revert approval expected 1 node_get, got {count}"));
        }

        // Agent-owned non-revert command elevated to OneWay cannot bypass Owner approval pinning.
        let elev_cmd = "cmd:diff-status-oneway-downgrade";
        let elev_appr = "approval:diff-status-oneway-downgrade";
        commit_approval_with_extra(
            &store,
            elev_appr,
            elev_cmd,
            OP_DIFF_STATUS,
            &json!({}),
            json!({ "min_approver_role": "member" }),
        );
        commit_cmd(
            &store,
            WORKER_A,
            elev_cmd,
            OP_DIFF_STATUS,
            DoorClass::OneWay,
            json!({}),
            Some(OneWayApproval {
                approval_ref: elev_appr.into(),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let elev_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), elev_cmd, OP_DIFF_STATUS, DoorClass::OneWay),
                json!({}),
            )
            .await;
        if !matches!(&elev_res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("min_approver_role")) {
            failures.push(format!("elevated OneWay diff.status bypassed Owner floor: {elev_res:?}"));
        }

        assert!(failures.is_empty(), "EC2 failures:\n{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn diff_rejects_raw_revocation_tombstone_alias_and_provenance_tampering() {
        let store = setup_store();
        enable_multi_user_owner(&store, ALICE);
        put_actor_node(&store, ALICE, &["actor", "human"]);
        put_actor_node(&store, WORKER_A, &["actor", "agent"]);
        let status = resolve_handler(Arc::new(DiffCommandRuntime::default()), OP_DIFF_STATUS);
        let mut failures = Vec::new();

        commit_cmd(&store, ALICE, "cmd:diff-rev-alice", OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
        commit_cmd(&store, WORKER_A, "cmd:diff-rev-agent", OP_DIFF_STATUS, DoorClass::Read, json!({}), None);

        for (owner, cmd_id) in [(ALICE, "cmd:diff-rev-alice"), (WORKER_A, "cmd:diff-rev-agent")] {
            for raw_tag in [" DISABLED ", " ROLE:REVOKED ", "status:revoked", "revoked", "status:disabled"] {
                let target = owner.to_string();
                let tag = raw_tag.to_string();
                let (backend, _) = OverlayBackend::wrap(
                    Arc::clone(store.backend()),
                    Some(Arc::new(move |node| {
                        if node.id == target {
                            node.tags.push(tag.clone());
                        }
                    })),
                    None,
                );
                let res = status
                    .execute(&make_ctx(backend, cmd_id, OP_DIFF_STATUS, DoorClass::Read), json!({}))
                    .await;
                if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("disabled/revoked")) {
                    failures.push(format!("{owner} tag={raw_tag:?} allowed: {res:?}"));
                }
            }

            // Deleted actor-node tombstone (deleted: true) fails closed.
            let target = owner.to_string();
            let (backend, _) = OverlayBackend::wrap(
                Arc::clone(store.backend()),
                Some(Arc::new(move |node| {
                    if node.id == target {
                        node.deleted = true;
                    }
                })),
                None,
            );
            let res = status
                .execute(&make_ctx(backend, cmd_id, OP_DIFF_STATUS, DoorClass::Read), json!({}))
                .await;
            if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("disabled/revoked")) {
                failures.push(format!("{owner} deleted tombstone allowed: {res:?}"));
            }
        }

        // Revoked lowercase alias node fails closed for mixed-case human and agent owners.
        put_store_member(&store, "human:Dana", "owner", "active");
        put_actor_node(&store, "human:dana", &["actor", "status:revoked"]);
        put_actor_node(&store, "agent:worker-mixed", &["actor", "disabled"]);
        for (owner, cmd_id) in [
            ("human:Dana", "cmd:diff-alias-human"),
            ("agent:Worker-Mixed", "cmd:diff-alias-agent"),
        ] {
            commit_cmd(&store, owner, cmd_id, OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
            let res = status
                .execute(
                    &make_ctx(Arc::clone(store.backend()), cmd_id, OP_DIFF_STATUS, DoorClass::Read),
                    json!({}),
                )
                .await;
            if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("disabled/revoked")) {
                failures.push(format!("{owner} revoked lowercase alias allowed: {res:?}"));
            }
        }

        // Post-claim client_op_id tampering fails closed.
        let mut spec = AgentCommandSpec::new(
            "cmd:diff-cid-tamper",
            Handle::Agent("worker-a".into()),
            OP_DIFF_STATUS,
            DoorClass::Read,
        );
        spec.client_op_id = Some("op-orig".into());
        store
            .backend()
            .commit_with_meta(ALICE, &[], &spec.to_commit_ops(ALICE).unwrap(), &CommitMeta::default())
            .unwrap();
        claim_cmd(&store, "cmd:diff-cid-tamper");
        store
            .backend()
            .commit_with_meta(
                WORKER_A,
                &[],
                &[CommitOp::PatchNode {
                    id: "cmd:diff-cid-tamper".into(),
                    patch: json!({ "client_op_id": "op-tampered" }),
                    actor: WORKER_A.into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let cid_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-cid-tamper", OP_DIFF_STATUS, DoorClass::Read),
                json!({}),
            )
            .await;
        if !matches!(&cid_res, Err(e) if e.code == E_APPROVAL_REQUIRED) {
            failures.push(format!("client_op_id tamper allowed: {cid_res:?}"));
        }

        // cmd.door != ctx.door fails closed.
        let door_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-rev-alice", OP_DIFF_STATUS, DoorClass::TwoWay),
                json!({}),
            )
            .await;
        if !matches!(&door_res, Err(e) if e.code == E_APPROVAL_REQUIRED) {
            failures.push(format!("cmd.door != ctx.door allowed: {door_res:?}"));
        }

        // body_omitted: true on NodePut event fails closed.
        let (omitted_backend, _) = OverlayBackend::wrap(
            Arc::clone(store.backend()),
            None,
            Some(Arc::new(|events| {
                for ev in events.iter_mut() {
                    if ev.target == "cmd:diff-rev-alice" && ev.kind == StoreEventKind::NodePut.as_str() {
                        let obj = ev.payload.as_object_mut().unwrap();
                        obj.remove("body");
                        obj.insert("body_omitted".into(), json!(true));
                    }
                }
            })),
        );
        let omitted_res = status
            .execute(
                &make_ctx(omitted_backend, "cmd:diff-rev-alice", OP_DIFF_STATUS, DoorClass::Read),
                json!({}),
            )
            .await;
        if !matches!(&omitted_res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("body_omitted")) {
            failures.push(format!("body_omitted=true allowed: {omitted_res:?}"));
        }

        // Executed params diverging from stored cmd.params fail closed.
        let params_res = status
            .execute(
                &make_ctx(Arc::clone(store.backend()), "cmd:diff-rev-alice", OP_DIFF_STATUS, DoorClass::Read),
                json!({ "include_changes": false }),
            )
            .await;
        if !matches!(&params_res, Err(e) if e.code == E_APPROVAL_REQUIRED) {
            failures.push(format!("diverged params allowed: {params_res:?}"));
        }

        assert!(failures.is_empty(), "EC3 failures:\n{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn diff_enforces_uniform_store_roster_and_preserves_owner_caller() {
        let rt = Arc::new(DiffCommandRuntime::default());
        let status = resolve_handler(Arc::clone(&rt), OP_DIFF_STATUS);
        let mut failures = Vec::new();

        // Empty roster (S = 0): unrostered human:owner, human:OWNER, and untagged human fail closed;
        // non-default role:owner actor-node tag fallback succeeds.
        let empty = setup_store();
        put_actor_node(&empty, "human:tagged", &["actor", "role:owner"]);
        put_actor_node(&empty, DEFAULT_HUMAN_PRINCIPAL, &["actor", "role:owner"]);
        for (owner, cmd_id, want_ok) in [
            (DEFAULT_HUMAN_PRINCIPAL, "cmd:diff-empty-owner", false),
            ("human:OWNER", "cmd:diff-empty-upper", false),
            (ALICE, "cmd:diff-empty-alice", false),
            ("human:tagged", "cmd:diff-empty-tagged", true),
        ] {
            commit_cmd(&empty, owner, cmd_id, OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
            let res = status
                .execute(
                    &make_ctx(Arc::clone(empty.backend()), cmd_id, OP_DIFF_STATUS, DoorClass::Read),
                    json!({}),
                )
                .await;
            let ok = if want_ok {
                res.is_ok()
            } else {
                matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED)
            };
            if !ok {
                failures.push(format!("empty roster {owner} want_ok={want_ok}: {res:?}"));
            }
        }

        // Enabled policy:rbac roster is honored when store_members is empty.
        let rbac_store = setup_store();
        rbac_store
            .backend()
            .commit_with_meta(
                "store",
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: "store".into(),
                    body: json!({
                        "enabled": true,
                        "roster": {
                            "owners": ["human:carol"],
                            "members": { "human:bob": "member" }
                        }
                    }),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        for (owner, cmd_id, want_ok) in [
            ("human:carol", "cmd:diff-rbac-carol", true),
            ("human:bob", "cmd:diff-rbac-bob", false),
            (ALICE, "cmd:diff-rbac-alice", false),
        ] {
            commit_cmd(&rbac_store, owner, cmd_id, OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
            let res = status
                .execute(
                    &make_ctx(Arc::clone(rbac_store.backend()), cmd_id, OP_DIFF_STATUS, DoorClass::Read),
                    json!({}),
                )
                .await;
            let ok = if want_ok {
                res.is_ok()
            } else {
                matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED)
            };
            if !ok {
                failures.push(format!("policy:rbac {owner} want_ok={want_ok}: {res:?}"));
            }
        }

        // Populated store_members: exact rostered human:owner succeeds (0 policy:rbac reads);
        // human:OWNER fails closed; revoked row without actor-node tag reports
        // "not an active Store Owner".
        let rostered = setup_store();
        put_store_member(&rostered, DEFAULT_HUMAN_PRINCIPAL, "owner", "active");
        put_store_member(&rostered, "human:OWNER", "owner", "active");
        put_store_member(&rostered, MALLORY, "owner", "revoked");
        commit_cmd(&rostered, DEFAULT_HUMAN_PRINCIPAL, "cmd:diff-sm-owner", OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
        let (backend, reads) = OverlayBackend::wrap(Arc::clone(rostered.backend()), None, None);
        let owner_res = status
            .execute(&make_ctx(backend, "cmd:diff-sm-owner", OP_DIFF_STATUS, DoorClass::Read), json!({}))
            .await;
        if owner_res.is_err() {
            failures.push(format!("rostered human:owner failed: {owner_res:?}"));
        }
        if reads.lock().unwrap().get(POLICY_RBAC).copied().unwrap_or(0) != 0 {
            failures.push("rostered human:owner unexpectedly read policy:rbac".into());
        }
        for (owner, cmd_id) in [
            ("human:OWNER", "cmd:diff-sm-upper"),
            (MALLORY, "cmd:diff-sm-revoked"),
        ] {
            commit_cmd(&rostered, owner, cmd_id, OP_DIFF_STATUS, DoorClass::Read, json!({}), None);
            let res = status
                .execute(
                    &make_ctx(Arc::clone(rostered.backend()), cmd_id, OP_DIFF_STATUS, DoorClass::Read),
                    json!({}),
                )
                .await;
            if !matches!(&res, Err(e) if e.code == E_APPROVAL_REQUIRED && e.message.contains("not an active Store Owner")) {
                failures.push(format!("rostered {owner}: expected not an active Store Owner, got {res:?}"));
            }
        }

        // Caller::new(&owner) attribution is preserved (comment owned by ALICE, not WORKER_A).
        put_store_member(&rostered, ALICE, "owner", "active");
        let exec = make_executor(&rostered, rt);
        let stop = CancellationToken::new();
        let cref = "patch:prov-caller";
        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        commit_cmd(
            &rostered,
            ALICE,
            "cmd:diff-caller-cap",
            OP_DIFF_CAPTURE_SNAPSHOT,
            DoorClass::TwoWay,
            json!({ "change_ref": cref, "patch": patch }),
            None,
        );
        let cap_out = exec.process_command("cmd:diff-caller-cap", &stop).await.unwrap();
        assert!(matches!(cap_out, CommandProcessOutcome::Executed { .. }), "{cap_out:?}");
        let snap_hash = read_cmd(&rostered, "cmd:diff-caller-cap").result.unwrap()["rev"]["snapshot_hash"]
            .as_str()
            .unwrap()
            .to_string();
        commit_cmd(
            &rostered,
            ALICE,
            "cmd:diff-caller-cmt",
            OP_DIFF_COMMENT,
            DoorClass::TwoWay,
            json!({
                "action": "create",
                "change_ref": cref,
                "kind": "note",
                "body": "caller check",
                "anchor": {
                    "kind": "line",
                    "path": "a.txt",
                    "side": "new",
                    "line": 1,
                    "rev_id": "r1",
                    "snapshot_hash": snap_hash
                }
            }),
            None,
        );
        let cmt_out = exec.process_command("cmd:diff-caller-cmt", &stop).await.unwrap();
        assert!(matches!(cmt_out, CommandProcessOutcome::Executed { .. }), "{cmt_out:?}");
        let cid = read_cmd(&rostered, "cmd:diff-caller-cmt").result.unwrap()["created_comment_ids"][0]
            .as_str()
            .unwrap()
            .to_string();
        let cmt_node = rostered.node_get(&cid).unwrap().expect("comment node");
        if cmt_node.owner != ALICE {
            failures.push(format!("expected comment owner {ALICE}, got {}", cmt_node.owner));
        }

        assert!(failures.is_empty(), "EC4 failures:\n{}", failures.join("\n"));
    }
}

/// Minimal `diff_provider/*` stand-in: the real Git provider lives in a sibling package, so its
/// wiring is covered by `imp`'s registry test.
fn fake_git_provider(files: usize, line: &'static str) -> Vec<impromptu_core::Func> {
    use impromptu_core::{Func, Output};
    let key = impromptu_diff::compute_change_key("git", "git:@worktree");
    let meta = move |i: usize| {
        json!({
            "path": format!("src/f{i}.rs"), "status": "modified", "category": "source",
            "added": 1, "deleted": 0, "hunk_ids": [format!("h{i}")], "file_hash": format!("fh{i}"),
            "size_bytes": 10, "is_file_only": false
        })
    };
    let snapshot = json!({
        "schema_version": 1, "change_ref": "git:@worktree", "change_key": key, "provider": "git",
        "title": "Working tree changes", "description": "", "state": "pending", "mutable": true,
        "rev": { "rev_id": "r1", "ordinal": 1, "snapshot_hash": "snap1" },
        "stats": { "files": files, "added": files, "deleted": 0, "generated_lines": 0,
                   "orphan_dist_only": false, "hunks": files, "file_only": 0 },
        "files": (0..files).map(meta).collect::<Vec<_>>(),
    });
    let describe = json!({ "id": "git", "schemes": ["git"], "display_name": "Git", "schema_version": 1, "caps": {} });
    let func = |name: &str, f: Arc<dyn Fn(Value) -> Value + Send + Sync>| {
        Func::on(format!("diff_provider/{name}"), Vec::<String>::new(), move |inp, _| {
            let f = Arc::clone(&f);
            async move { Ok(Output { value: f(inp.event.payload.clone()), ..Output::default() }) }
        })
    };
    vec![
        func("describe", Arc::new(move |_| describe.clone())),
        func("resolve", Arc::new(move |_| snapshot.clone())),
        func(
            "file_diff",
            Arc::new(move |p| {
                let path = p["path"].as_str().unwrap().to_string();
                let i: usize = path["src/f".len()..path.len() - 3].parse().unwrap();
                json!({
                    "schema_version": 1, "change_ref": "git:@worktree", "snapshot_hash": "snap1",
                    "file": meta(i), "has_more": false,
                    "hunks": [{
                        "hunk_id": format!("h{i}"), "old_start": 1, "old_count": 0,
                        "new_start": 1, "new_count": 1, "content_hash": format!("c{i}"),
                        "context_before_hash": "", "context_after_hash": "",
                        "changed_lines": 1, "whitespace_only": false,
                        "lines": [{ "kind": "add", "new_line": 1, "text": line }]
                    }]
                })
            }),
        ),
        func("blob", Arc::new(|p| {
            json!({
                "schema_version": 1, "path": p["path"], "side": p["side"], "mime_type": "image/png",
                "size_bytes": 3, "blob_ref": "blob:not-in-this-store", "safe_inline_image": true,
                "data_base64": "AQID"
            })
        })),
    ]
}

#[tokio::test]
async fn diff_page_commands_browse_and_review_a_provider_change() {
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);
    let exec_for = |files, line| {
        let rt = DiffCommandRuntime::new(DiffConfig::default())
            .with_provider_funcs(fake_git_provider(files, line));
        make_executor(&store, Arc::new(rt))
    };
    let exec = exec_for(2, "fn a() {}");
    let stop = CancellationToken::new();
    let n = std::cell::Cell::new(0);
    let run = async |exec: &CommandExecutor, op: &str, door, params: Value| {
        n.set(n.get() + 1);
        let id = format!("cmd:diff-page-{}", n.get());
        commit_cmd(&store, ALICE, &id, op, door, params, None);
        exec.process_command(&id, &stop).await.unwrap();
        let cmd = read_cmd(&store, &id);
        cmd.result.ok_or_else(|| format!("{op}: {:?}", cmd.error))
    };
    let (read, write) = (DoorClass::Read, DoorClass::TwoWay);
    let cref = "git:@worktree";
    let pinned = json!({ "change_ref": cref, "snapshot_hash": "snap1" });

    // Uncommitted work is listed without anyone opening it first; `remote` is the page's own flag.
    let list = run(&exec, "diff.changes", read, json!({ "scope": "recent", "limit": 20, "remote": true }))
        .await
        .unwrap();
    assert_eq!(list["page"]["items"][0]["change_ref"], cref, "{list}");
    assert!(list["providers"].as_array().unwrap().iter().any(|p| p["id"] == "git"), "{list}");

    let snap = run(&exec, "diff.snapshot", read, json!({ "change_ref": cref })).await.unwrap();
    assert_eq!(snap["files"].as_array().unwrap().len(), 2);
    let mut file = pinned.clone();
    file["path"] = json!("src/f1.rs");
    let fd = run(&exec, "diff.file", read, file.clone()).await.unwrap();
    assert_eq!(fd["hunks"][0]["lines"][0]["text"], "fn a() {}");
    let tour = run(&exec, "diff.tour", read, pinned.clone()).await.unwrap();
    assert!(!tour["slices"].as_array().unwrap().is_empty(), "{tour}");
    let mut stale = pinned.clone();
    stale["snapshot_hash"] = json!("older");
    let err = run(&exec, "diff.tour", read, stale).await.unwrap_err();
    assert!(err.contains("Refresh"), "{err}");

    // Image bytes travel inline: an agent's Store session cannot write blobs for the page to fetch.
    file["kind"] = json!("blob");
    file["side"] = json!("new");
    let blob = run(&exec, "diff.file", read, file).await.unwrap();
    assert_eq!(blob["data_base64"], "AQID");
    assert!(blob.get("blob_ref").is_none(), "{blob}");

    // Comment, reply, resolve and progress, with the extra `client_op_id` the page sends.
    let submitted = run(&exec, "diff.reviews", write, json!({
        "change_ref": cref, "client_op_id": "op-1", "grouping": "smart", "mode": "amend",
        "selected_comments": [],
        "drafts": [{
            "anchor": { "kind": "line", "path": "src/f0.rs", "side": "new", "line": 1,
                        "snapshot_hash": "snap1", "rev_id": "r1" },
            "body": "Why?", "kind": "question", "publish_state": "local_only", "spawn_task": false
        }]
    }))
    .await
    .unwrap();
    assert!(submitted.is_object());
    let review = run(&exec, "diff.review", read, pinned).await.unwrap();
    let comment = review["comments"][0].clone();
    let cid = comment["id"].as_str().unwrap_or_else(|| panic!("{review}"));
    assert_eq!(comment["body"], "Why?", "{review}");
    run(&exec, "diff.comment.reply", write, json!({
        "comment_id": cid, "body": "Because.", "publish_state": "local_only", "client_op_id": "op-2"
    }))
    .await
    .unwrap();
    let done = run(&exec, "diff.comment.resolve", write, json!({
        "comment_id": cid, "resolved": true, "client_op_id": "op-3"
    }))
    .await
    .unwrap();
    assert_eq!(done["comment"]["status"], "resolved", "{done}");
    let progress = run(&exec, "diff.progress", write, json!({
        "change_ref": cref, "client_op_id": "op-4", "add_reviewed_hashes": ["h0"],
        "remove_reviewed_hashes": []
    }))
    .await
    .unwrap();
    assert_eq!(progress["reviewed_hashes"], json!(["h0"]));

    let err = run(&exec, "diff.sync", write, json!({ "change_ref": cref })).await.unwrap_err();
    assert!(err.contains("No review service"), "{err}");

    // A manifest over the command-result ceiling arrives in parts that join back to the same JSON.
    let big = exec_for(3000, "x");
    let head = run(&big, "diff.snapshot", read, json!({ "change_ref": cref })).await.unwrap();
    let parts = head["result_parts"].as_u64().unwrap_or_else(|| panic!("{head}"));
    assert!(parts >= 2);
    let mut joined = Vec::new();
    for index in 0..parts {
        let params = json!({ "result_id": head["result_id"], "index": index });
        let part = run(&big, "diff.result_part", read, params).await.unwrap();
        joined.extend(decode_base64(part["data"].as_str().unwrap()));
    }
    let snap: Value = serde_json::from_slice(&joined).unwrap();
    assert_eq!(snap["files"].as_array().unwrap().len(), 3000);
    let params = json!({ "result_id": head["result_id"], "index": parts });
    assert!(run(&big, "diff.result_part", read, params).await.unwrap_err().contains("expired"));
}

fn decode_base64(s: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}

/// The lead's Store session commits only as `agent:lead`; a person's comment must still be theirs.
#[test]
fn engine_committer_writes_as_the_agent_and_keeps_the_person_as_author() {
    use impromptu_diff::{DiffCaptureReq, DiffEngine, DiffResolveReq, DiffSubmitReviewReq};
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);
    let engine = DiffEngine::new(Arc::clone(store.backend()))
        .with_committer(impromptu_store::Caller::new(WORKER_A));
    let (alice, worker) = (impromptu_store::Caller::new(ALICE), impromptu_store::Caller::new(WORKER_A));
    let cref = "patch:committer";
    let cap: DiffCaptureReq = serde_json::from_value(json!({
        "change_ref": cref,
        "patch": "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n"
    }))
    .unwrap();
    let hash = engine.capture(&alice, &cap).unwrap().rev.snapshot_hash;
    let submit = |op: &str| -> DiffSubmitReviewReq {
        serde_json::from_value(json!({
            "change_ref": cref, "client_op_id": op,
            "drafts": [{
                "anchor": { "kind": "line", "path": "a.txt", "side": "new", "line": 1,
                            "rev_id": "r1", "snapshot_hash": hash },
                "body": "Fix this.", "kind": "action", "spawn_task": false
            }]
        }))
        .unwrap()
    };
    let resp = engine.submit_review(&alice, &DiffConfig::default(), &submit("op-a")).unwrap();
    let cid = serde_json::to_value(&resp).unwrap()["created_comment_ids"][0].as_str().unwrap().to_string();
    let node = store.node_get(&cid).unwrap().unwrap();
    assert_eq!(node.owner, WORKER_A);
    assert_eq!(node.body["author"]["principal"], ALICE);
    // The committer lends its session, not its rights, and gains none from the person.
    let resolve: DiffResolveReq =
        serde_json::from_value(json!({ "comment_id": cid, "resolved": true })).unwrap();
    assert!(engine.resolve(&worker, &resolve).is_err(), "an agent must not resolve a person's action");
    engine.resolve(&alice, &resolve).unwrap();
}
