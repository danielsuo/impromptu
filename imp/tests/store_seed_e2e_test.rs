//! Real end-to-end behavioral tests for:
//! 1. `imp store seed`: `--dry-run`, idempotent double-seed, `--extra-policy-file`
//!    composition, fail-closed unknown fields/profiles, and `CompiledPolicyBundle`
//!    compilation of all 8 `policy:*` nodes.
//! 2. `imp store --http` live policy enforcement (`DeclarativePolicyEngine` +
//!    `DeclarativePolicyReadAuthorizer`): `Guest` default-deny, `last_owner_guard`,
//!    `PathLocks` glob overlap reject, `ReviewGate` missing-approval + anti-self-review
//!    reject, `--extra-policy-file` `forbid_regex_fields` veto + `require_field_if_tag`
//!    prerequisite, and `views` protected tags + ring escalation reject.
//! 3. `imp agent` `W3f` host `agent_command` handlers: `inspect.status`,
//!    `attachments.list` / `attachments.read` (including traversal rejection), and
//!    fail-closed unapproved `DoorClass::OneWay` `upgrade.apply` rejection.

use agent_test_common as common;
use impromptu::store_seed::{
    compose_policy_docs, seed_policy_docs_into_store, SeedApplyOpts, DEFAULT_SEED_PROFILE,
};
use impromptu_agents::wire::DoorClass;
use impromptu_agents::{
    AgentCommandNode, AgentCommandSpec, AgentCommandStatus, E_APPROVAL_REQUIRED, E_INVALID_COMMAND,
};
use impromptu_services::rbac::{
    ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
};
use impromptu_store::adapter::{try_resolve_store_profile, StoreProfile};
use impromptu_store::policy::{
    CompiledPolicyBundle, PolicyRole, ALL_POLICY_NODE_IDS, STORE_META_NODE_ID,
};
use impromptu_store::{
    generate_store_secret, in_memory_store, store_caller, Caller, CommitError, CommitMeta,
    CommitOp, Handle, Precondition, ReadAuthContext, ReadAuthorizer, RpcStoreBackend, SqlVal,
    Store, StoreBackend, StoreOpenParams, StoreRead, StoreReadResult, StoreRecord, TableQuery,
    DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, STORE_ADMIN_TOKEN_ENV,
};
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpStoreBackend, HttpStoreClientConfig, ReconnectBackoff,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const GUEST: &str = "human:guest";
const WORKER_1: &str = "agent:alice--worker-1";
const REVIEWER_1: &str = "agent:alice--reviewer-1";
const ROGUE_AGENT: &str = "agent:rogue-unowned";

const ALICE_TOKEN: &str = "tok-seed-alice-owner-9911";
const GUEST_TOKEN: &str = "tok-seed-guest-peer-2244";
const WORKER_1_TOKEN: &str = "tok-seed-worker-1-3355";
const REVIEWER_1_TOKEN: &str = "tok-seed-reviewer-1-7788";
const ROGUE_TOKEN: &str = "tok-seed-rogue-agent-5566";

fn isolated_imp_cmd(home: &Path, state_home: &Path) -> Command {
    let mut cmd = common::agent_cmd(home, state_home);
    for key in [
        "DATABASE_URL",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "IMP_STORE_SOCKET",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_CONFIG_PATH",
        "IMP_ATTACHMENTS_DIR",
        "IMP_MULTI_USER",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn free_loopback_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").to_string()
}

struct SpawnedProc {
    child: Child,
    lines_rx: mpsc::Receiver<String>,
    stderr_path: PathBuf,
}

impl SpawnedProc {
    fn spawn(
        home: &Path,
        state_home: &Path,
        stderr_path: PathBuf,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
        let stderr_file =
            fs::File::create(&stderr_path).map_err(|e| format!("create stderr log: {e}"))?;
        let mut cmd = isolated_imp_cmd(home, state_home);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn imp: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "missing stdout".to_string())?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self { child, lines_rx: rx, stderr_path })
    }

    fn next_json_line(&mut self, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!("timed out waiting for JSON line; stderr={}", self.stderr_text()));
            }
            let line = self.lines_rx.recv_timeout(rem).map_err(|e| {
                format!(
                    "stdout recv failed ({e}); status={:?}; stderr={}",
                    self.child.try_wait(),
                    self.stderr_text()
                )
            })?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            return serde_json::from_str(trimmed).map_err(|e| {
                format!("invalid JSON line '{trimmed}': {e}; stderr={}", self.stderr_text())
            });
        }
    }

    fn drain_stdout(&self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(line) = self.lines_rx.try_recv() {
            let t = line.trim().to_string();
            if !t.is_empty() {
                out.push(t);
            }
        }
        out
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }
}

impl Drop for SpawnedProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_auth_config(path: &Path) {
    let entries = [
        (ALICE, "owner", ALICE_TOKEN),
        (GUEST, "peer", GUEST_TOKEN),
        (WORKER_1, "peer", WORKER_1_TOKEN),
        (REVIEWER_1, "peer", REVIEWER_1_TOKEN),
        (ROGUE_AGENT, "peer", ROGUE_TOKEN),
    ];
    let mut toml = String::from("instance_id = \"seed_e2e_store\"\n\n");
    for (principal, scope, tok) in entries {
        let digest = hex::encode(digest_bearer_token(tok).expect("digest"));
        toml.push_str(&format!(
            "[[tokens]]\nprincipal = \"{principal}\"\nscope = \"{scope}\"\ndigest_sha256 = \"{digest}\"\n\n"
        ));
    }
    fs::write(path, toml).expect("write auth.toml");
}

fn connect_http(base_url: &str, token: &str) -> HttpStoreBackend {
    let mut cfg = HttpStoreClientConfig::new(
        base_url.to_string(),
        BearerToken::new(token).expect("valid token"),
    );
    cfg.connect_timeout = Duration::from_secs(3);
    cfg.request_timeout = Duration::from_secs(8);
    cfg.max_retries = 1;
    cfg.backoff = ReconnectBackoff {
        initial_ms: 20,
        max_ms: 100,
        jitter_ratio: 0.0,
    };
    HttpStoreBackend::connect(cfg).expect("connect HttpStoreBackend")
}

fn write_overlay_file(path: &Path) {
    let overlay = json!({
        "policy:node_rules": {
            "rules": [
                {
                    "selector": { "kinds": ["task"] },
                    "forbid_regex_fields": {
                        "fields": ["description", "summary"],
                        "patterns": ["\\bNO_BYPASS_TOKEN\\b", "(?i)forbidden_override\\s*="],
                        "forbid_bool_true_fields": ["skip_checks"],
                        "case_insensitive": true
                    }
                }
            ]
        },
        "policy:state_machine": {
            "machines": [
                {
                    "kind": "task",
                    "tag_prefix": "status:",
                    "require_field_if_tag": [
                        {
                            "tag": "status:done",
                            "required_fields_any": ["release_ref"],
                            "positive_int_fields": ["release_ref"]
                        }
                    ]
                }
            ]
        }
    });
    fs::write(path, serde_json::to_string_pretty(&overlay).unwrap()).expect("write overlay.json");
}

fn poll_terminal_command(
    backend: &HttpStoreBackend,
    cmd_id: &str,
    timeout: Duration,
    agent_proc: &SpawnedProc,
    store_proc: &SpawnedProc,
) -> AgentCommandNode {
    let deadline = Instant::now() + timeout;
    loop {
        let res = backend
            .read(StoreRead::Node { id: cmd_id.to_string() })
            .expect("read command node");
        if let StoreReadResult::Node(Some(node)) = res {
            let parsed = AgentCommandNode::from_node_and_edges(&node, &[])
                .expect("decode AgentCommandNode");
            if matches!(
                parsed.status,
                AgentCommandStatus::Succeeded
                    | AgentCommandStatus::Failed
                    | AgentCommandStatus::Expired
                    | AgentCommandStatus::Cancelled
            ) {
                return parsed;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for '{cmd_id}'; agent.stdout={:?}\nagent.stderr={}\nstore.stderr={}",
            agent_proc.drain_stdout(),
            agent_proc.stderr_text(),
            store_proc.stderr_text()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn commit_as(
    client: &HttpStoreBackend,
    caller: &str,
    pre: &[Precondition],
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    client
        .commit_with_meta(caller, pre, ops, &CommitMeta::default())
        .map(|_| ())
}

#[test]
fn seed_idempotency_dry_run_and_overlay_validation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let db_path = tmp.path().join("seed_test.db");
    let overlay_path = tmp.path().join("overlay.json");
    write_overlay_file(&overlay_path);

    // 0. Composed docs compile cleanly via CompiledPolicyBundle::from_raw_docs.
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, std::slice::from_ref(&overlay_path))
        .expect("compose OSS + overlay");
    assert_eq!(docs.len(), ALL_POLICY_NODE_IDS.len());
    CompiledPolicyBundle::from_raw_docs(&docs).expect("compile all 8 policy:* docs");

    // 1. --dry-run succeeds without creating/mutating policy nodes.
    let dry_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "seed",
            "--extra-policy-file",
            overlay_path.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .expect("run imp store seed --dry-run");
    assert!(
        dry_out.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry_out.stdout).expect("parse dry-run json");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["created"], 8);
    assert_eq!(dry_json["updated"], 0);
    assert_eq!(dry_json["unchanged"], 0);

    // 2. First real seed creates all 8 policy:* nodes + active owner.
    let seed1 = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "seed",
            "--multi-user",
            "--owner",
            ALICE,
            "--extra-policy-file",
            overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run imp store seed #1");
    assert!(
        seed1.status.success(),
        "seed #1 failed: {}",
        String::from_utf8_lossy(&seed1.stderr)
    );
    let j1: Value = serde_json::from_slice(&seed1.stdout).expect("parse seed #1 json");
    assert_eq!(j1["dry_run"], false);
    assert_eq!(j1["created"], 8);
    assert_eq!(j1["updated"], 0);
    assert_eq!(j1["unchanged"], 0);
    assert_eq!(j1["owner_seeded"], ALICE);

    // 3. Second real seed is 100% idempotent (0 created, 0 updated, 8 unchanged).
    let seed2 = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "seed",
            "--multi-user",
            "--owner",
            ALICE,
            "--extra-policy-file",
            overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run imp store seed #2");
    assert!(
        seed2.status.success(),
        "seed #2 failed: {}",
        String::from_utf8_lossy(&seed2.stderr)
    );
    let j2: Value = serde_json::from_slice(&seed2.stdout).expect("parse seed #2 json");
    assert_eq!(j2["created"], 0);
    assert_eq!(j2["updated"], 0);
    assert_eq!(j2["unchanged"], 8);

    // 4. Unknown field in --extra-policy-file fails closed.
    let bad_overlay = tmp.path().join("bad_overlay.json");
    fs::write(
        &bad_overlay,
        r#"{ "policy:node_rules": { "unknown_key_123": true } }"#,
    )
    .unwrap();
    let bad_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "seed",
            "--extra-policy-file",
            bad_overlay.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .expect("run imp store seed bad overlay");
    assert!(!bad_out.status.success(), "unknown overlay field must fail closed");

    // 5. Unknown profile fails closed.
    let bad_prof = isolated_imp_cmd(&home, &state)
        .args(["state", "seed", "--profile", "nonexistent", "--dry-run"])
        .output()
        .expect("run imp store seed bad profile");
    assert!(!bad_prof.status.success(), "unknown profile must fail closed");
}

#[test]
fn http_store_enforces_seeded_policy_live() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let db_path = tmp.path().join("policy_live.db");
    let overlay_path = tmp.path().join("overlay.json");
    let auth_path = tmp.path().join("auth.toml");
    write_overlay_file(&overlay_path);
    write_auth_config(&auth_path);

    // Seed Store before launching imp store --http.
    let seed_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "seed",
            "--multi-user",
            "--owner",
            ALICE,
            "--extra-policy-file",
            overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("seed db");
    assert!(
        seed_out.status.success(),
        "seed failed: {}",
        String::from_utf8_lossy(&seed_out.stderr)
    );

    let bind = free_loopback_addr();
    let mut store_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("store.stderr"),
        &[
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "--http",
            &bind,
            "--auth-config",
            auth_path.to_str().unwrap(),
            "--output-format",
            "json",
        ],
        &[],
    )
    .expect("spawn imp store --http");
    let banner = store_proc.next_json_line(Duration::from_secs(20)).expect("listening banner");
    let base_url = banner["url"].as_str().expect("url").to_string();

    let alice = connect_http(&base_url, ALICE_TOKEN);
    let guest = connect_http(&base_url, GUEST_TOKEN);
    let worker = connect_http(&base_url, WORKER_1_TOKEN);
    let reviewer = connect_http(&base_url, REVIEWER_1_TOKEN);
    let rogue = connect_http(&base_url, ROGUE_TOKEN);

    // 0. Un-namespaced agent without a wake_token is clamped to UntrustedData on multi-user Store.
    let rogue_write = commit_as(
        &rogue,
        ROGUE_AGENT,
        &[],
        &[CommitOp::PutNode {
            id: Some("task-rogue".into()),
            tags: vec!["task".into(), "status:todo".into()],
            owner: ROGUE_AGENT.into(),
            body: json!({ "title": "rogue task" }),
        }],
    )
    .unwrap_err();
    assert!(matches!(rogue_write, CommitError::PermissionDenied(_)), "{rogue_write:?}");

    // 1. Guest default-deny: cannot read policy:* or store_members, cannot write task/policy.
    let guest_policy = guest
        .read(StoreRead::Node {
            id: "policy:rbac".into(),
        })
        .unwrap_err();
    assert!(
        guest_policy.to_string().contains("403")
            || guest_policy.to_string().to_ascii_lowercase().contains("denied")
            || guest_policy.to_string().to_ascii_lowercase().contains("forbidden"),
        "expected guest policy read deny, got: {guest_policy}"
    );
    let guest_members = guest
        .read(StoreRead::TableQuery {
            table: "store_members".into(),
            query: TableQuery::new().limit(10),
        })
        .unwrap_err();
    assert!(
        guest_members.to_string().contains("403")
            || guest_members.to_string().to_ascii_lowercase().contains("denied")
            || guest_members.to_string().to_ascii_lowercase().contains("forbidden"),
        "expected guest store_members read deny, got: {guest_members}"
    );
    let worker_members = worker
        .read(StoreRead::TableQuery {
            table: "store_members".into(),
            query: TableQuery::new().limit(10),
        })
        .expect("active multi-user agent must read store_members over HTTP");
    assert!(
        matches!(worker_members, StoreReadResult::TableRows(ref rows) if !rows.is_empty()),
        "expected non-empty store_members rows for worker, got: {worker_members:?}"
    );
    for restricted in ["elevations", "tool_grants", "audit_log"] {
        let err = worker
            .read(StoreRead::TableQuery {
                table: restricted.into(),
                query: TableQuery::new().limit(10),
            })
            .expect_err("non-owner agent must be denied restricted table over HTTP");
        assert!(
            is_forbidden_err(&err),
            "expected worker {restricted} read deny, got: {err}"
        );
    }
    // Remote --url re-seed with --multi-user --owner succeeds idempotently when already multi_user.
    let remote_seed = isolated_imp_cmd(&home, &state)
        .env("IMP_TEST_SEED_TOKEN", ALICE_TOKEN)
        .args([
            "state",
            "seed",
            "--url",
            &base_url,
            "--auth-token-env",
            "IMP_TEST_SEED_TOKEN",
            "--multi-user",
            "--owner",
            ALICE,
            "--extra-policy-file",
            overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run remote imp store seed --url");
    assert!(
        remote_seed.status.success(),
        "remote --url re-seed failed: {}",
        String::from_utf8_lossy(&remote_seed.stderr)
    );
    let remote_json: Value =
        serde_json::from_slice(&remote_seed.stdout).expect("parse remote seed json");
    assert_eq!(remote_json["created"], 0);
    assert_eq!(remote_json["updated"], 0);
    assert_eq!(remote_json["unchanged"], 8);
    assert_eq!(remote_json["owner_seeded"], ALICE);
    let guest_write = commit_as(
        &guest,
        GUEST,
        &[],
        &[CommitOp::PutNode {
            id: Some("task-guest".into()),
            tags: vec!["task".into(), "status:todo".into()],
            owner: GUEST.into(),
            body: json!({ "title": "guest task" }),
        }],
    )
    .unwrap_err();
    assert!(matches!(guest_write, CommitError::PermissionDenied(_)), "{guest_write:?}");

    // 2. last_owner_guard: Alice (sole active owner) cannot delete or demote herself.
    let err_del_owner = commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::TableDelete {
            table: "store_members".into(),
            pk: SqlVal::Text(ALICE.into()),
            actor: ALICE.into(),
            silent: false,
        }],
    )
    .unwrap_err();
    assert!(
        matches!(err_del_owner, CommitError::PreconditionFailed(_) | CommitError::PermissionDenied(_)),
        "expected last_owner_guard reject, got: {err_del_owner:?}"
    );

    // 3. PathLocks glob overlap reject over HTTP.
    let exp = alice.now_ms() + 120_000;
    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("pl:w1".into()),
            tags: vec!["path_lock".into(), "status:active".into()],
            owner: WORKER_1.into(),
            body: json!({
                "paths": ["imp/src/**"],
                "mode": "exclusive",
                "expires_at_ms": exp,
            }),
        }],
    )
    .expect("worker acquires path_lock");
    let overlap_err = commit_as(
        &reviewer,
        REVIEWER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("pl:r1".into()),
            tags: vec!["path_lock".into(), "status:active".into()],
            owner: REVIEWER_1.into(),
            body: json!({
                "paths": ["imp/src/lib.rs"],
                "mode": "exclusive",
                "expires_at_ms": exp,
            }),
        }],
    )
    .unwrap_err();
    assert!(
        matches!(overlap_err, CommitError::PreconditionFailed(_)),
        "expected PathLocks overlap reject, got: {overlap_err:?}"
    );

    // 4. --extra-policy-file forbid_regex_fields veto.
    let regex_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("task-bad".into()),
            tags: vec!["task".into(), "status:todo".into()],
            owner: WORKER_1.into(),
            body: json!({
                "title": "bad task",
                "description": "contains NO_BYPASS_TOKEN here",
            }),
        }],
    )
    .unwrap_err();
    assert!(matches!(regex_err, CommitError::Validation(_)), "{regex_err:?}");

    // 5. ReviewGate missing-approval + anti-self-review + --extra-policy-file release_ref gate.
    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("task-1".into()),
            tags: vec!["task".into(), "status:in_review".into()],
            owner: WORKER_1.into(),
            body: json!({
                "title": "policy check task",
                "required_approvals": 1,
            }),
        }],
    )
    .expect("create task-1");

    // Cannot approve without incoming `approves` edge.
    let no_appr_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "task-1".into(),
                tags: vec!["status:in_review".into()],
                actor: WORKER_1.into(),
            },
            CommitOp::AddTags {
                id: "task-1".into(),
                tags: vec!["status:approved".into()],
                actor: WORKER_1.into(),
            },
        ],
    )
    .unwrap_err();
    assert!(
        matches!(no_appr_err, CommitError::PreconditionFailed(_)),
        "expected ReviewGate reject without approval, got: {no_appr_err:?}"
    );

    // Anti-self-review: worker cannot approve own task-1.
    let self_appr_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutEdge {
            src: WORKER_1.into(),
            dst: Handle::Node("task-1".into()),
            kind: Some("approves".into()),
            actor: WORKER_1.into(),
        }],
    )
    .unwrap_err();
    assert!(
        matches!(self_appr_err, CommitError::PermissionDenied(_)),
        "expected anti-self-review reject, got: {self_appr_err:?}"
    );

    // Reviewer approves task-1, then worker moves to status:approved.
    commit_as(
        &reviewer,
        REVIEWER_1,
        &[],
        &[CommitOp::PutEdge {
            src: REVIEWER_1.into(),
            dst: Handle::Node("task-1".into()),
            kind: Some("approves".into()),
            actor: REVIEWER_1.into(),
        }],
    )
    .expect("reviewer approves task-1");

    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "task-1".into(),
                tags: vec!["status:in_review".into()],
                actor: WORKER_1.into(),
            },
            CommitOp::AddTags {
                id: "task-1".into(),
                tags: vec!["status:approved".into()],
                actor: WORKER_1.into(),
            },
        ],
    )
    .expect("task-1 moves to status:approved");

    // --extra-policy-file require_field_if_tag: cannot move to status:done without positive release_ref.
    let missing_rel_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "task-1".into(),
                tags: vec!["status:approved".into()],
                actor: WORKER_1.into(),
            },
            CommitOp::AddTags {
                id: "task-1".into(),
                tags: vec!["status:done".into()],
                actor: WORKER_1.into(),
            },
        ],
    )
    .unwrap_err();
    assert!(
        matches!(missing_rel_err, CommitError::Validation(_)),
        "expected missing release_ref reject, got: {missing_rel_err:?}"
    );

    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[
            CommitOp::PatchNode {
                id: "task-1".into(),
                patch: json!({ "release_ref": 42 }),
                actor: WORKER_1.into(),
            },
            CommitOp::RemoveTags {
                id: "task-1".into(),
                tags: vec!["status:approved".into()],
                actor: WORKER_1.into(),
            },
            CommitOp::AddTags {
                id: "task-1".into(),
                tags: vec!["status:done".into()],
                actor: WORKER_1.into(),
            },
        ],
    )
    .expect("task-1 transitions to status:done with release_ref");

    // 6. Views protected tags & ring escalation reject.
    let view_tag_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("vc:custom".into()),
            tags: vec!["view_class".into(), "view:builtin".into()],
            owner: WORKER_1.into(),
            body: json!({ "ring": "ring3a", "enforce_ring": false }),
        }],
    )
    .unwrap_err();
    assert!(matches!(view_tag_err, CommitError::PermissionDenied(_)), "{view_tag_err:?}");

    commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::PutNode {
            id: Some("vc:esc".into()),
            tags: vec!["view_class".into()],
            owner: ALICE.into(),
            body: json!({ "ring": "ring3a", "enforce_ring": false }),
        }],
    )
    .expect("alice creates vc:esc");

    let esc_err = commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::PatchNode {
            id: "vc:esc".into(),
            patch: json!({ "ring": "ring1a" }),
            actor: ALICE.into(),
        }],
    )
    .unwrap_err();
    assert!(matches!(esc_err, CommitError::Validation(_)), "{esc_err:?}");

    let _ = std::mem::size_of::<StoreMember>();
}

#[test]
fn agent_executes_host_commands_and_rejects_unapproved_one_way_upgrade() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    let attachments_dir = tmp.path().join("attachments");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(attachments_dir.join("docs")).unwrap();
    fs::write(attachments_dir.join("docs/note.txt"), b"hello host attachments").unwrap();
    fs::write(tmp.path().join("outside_secret.txt"), b"top-secret").unwrap();

    let db_path = tmp.path().join("agent_host.db");
    let auth_path = tmp.path().join("auth.toml");
    write_auth_config(&auth_path);

    let seed_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "seed",
            "--multi-user",
            "--owner",
            ALICE,
            "--json",
        ])
        .output()
        .expect("seed host db");
    assert!(seed_out.status.success(), "{}", String::from_utf8_lossy(&seed_out.stderr));

    let bind = free_loopback_addr();
    let mut store_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("store.stderr"),
        &[
            "state",
            "--state",
            db_path.to_str().unwrap(),
            "--http",
            &bind,
            "--auth-config",
            auth_path.to_str().unwrap(),
            "--output-format",
            "json",
        ],
        &[("IMP_MULTI_USER", "1")],
    )
    .expect("spawn store");
    let banner = store_proc.next_json_line(Duration::from_secs(20)).expect("store banner");
    let base_url = banner["url"].as_str().expect("url").to_string();

    let alice = connect_http(&base_url, ALICE_TOKEN);
    let now_ms = alice.now_ms();

    // Queue inspect.status, attachments.list, attachments.read (valid + traversal), and unapproved upgrade.apply.
    let role_worker = Handle::Role("worker".into());
    let mut s1 = AgentCommandSpec::new("cmd:inspect", role_worker.clone(), "inspect.status", DoorClass::Read);
    s1.params = json!({ "include_policy": true });
    s1.expires_at_ms = Some(now_ms + 60_000);

    let mut s2 = AgentCommandSpec::new("cmd:att-list", role_worker.clone(), "attachments.list", DoorClass::Read);
    s2.expires_at_ms = Some(now_ms + 60_000);

    let mut s3 = AgentCommandSpec::new("cmd:att-read-bad", role_worker.clone(), "attachments.read", DoorClass::Read);
    s3.params = json!({ "path": "../outside_secret.txt" });
    s3.expires_at_ms = Some(now_ms + 60_000);

    let mut s4 = AgentCommandSpec::new("cmd:att-read-ok", role_worker.clone(), "attachments.read", DoorClass::Read);
    s4.params = json!({ "path": "docs/note.txt" });
    s4.expires_at_ms = Some(now_ms + 60_000);

    // Attempt to downgrade door in command node; handler.min_door() == OneWay must still reject!
    let mut s5 = AgentCommandSpec::new("cmd:upgrade-unapproved", role_worker.clone(), "upgrade.apply", DoorClass::TwoWay);
    s5.params = json!({ "force": true });
    s5.expires_at_ms = Some(now_ms + 60_000);

    // Valid human-approved OneWay upgrade.apply: must pass post-claim approval verification
    // (hitting unconfigured-pipeline E_HANDLER_FAILED, NOT E_APPROVAL_REQUIRED!).
    let valid_upgrade_params = json!({ "force": false, "target_rev": "v999" });
    let valid_upgrade_hash = impromptu_store::sha256_hex_json(&valid_upgrade_params);
    let mut s6 = AgentCommandSpec::new("cmd:upgrade-approved-valid", role_worker.clone(), "upgrade.apply", DoorClass::OneWay);
    s6.params = valid_upgrade_params;
    s6.approval = Some(impromptu_agents::OneWayApproval {
        approval_ref: "approval:e2e-upg-1".to_string(),
        approved_by: ALICE.to_string(),
        approved_at_ms: Some(now_ms),
    });
    s6.expires_at_ms = Some(now_ms + 60_000);

    let mut ops = vec![CommitOp::PutNode {
        id: Some("approval:e2e-upg-1".into()),
        tags: vec!["approval".into(), "status:approved".into()],
        owner: ALICE.into(),
        body: json!({
            "approved_by": ALICE,
            "command_id": "cmd:upgrade-approved-valid",
            "op": "upgrade.apply",
            "params_sha256": valid_upgrade_hash,
            "expires_at_ms": now_ms + 60_000,
        }),
    }];
    for spec in [s1, s2, s3, s4, s5, s6] {
        ops.extend(spec.to_commit_ops(ALICE).expect("to_commit_ops"));
    }
    commit_as(&alice, ALICE, &[], &ops).expect("queue host commands");

    // Agent-owned attachments.delete must be rejected with E_APPROVAL_REQUIRED.
    let worker_client = connect_http(&base_url, WORKER_1_TOKEN);
    let mut s7 = AgentCommandSpec::new("cmd:att-del-agent", role_worker, "attachments.delete", DoorClass::TwoWay);
    s7.params = json!({ "path": "docs/note.txt" });
    s7.expires_at_ms = Some(now_ms + 60_000);
    let s7_ops = s7.to_commit_ops(WORKER_1).expect("s7 ops");
    commit_as(&worker_client, WORKER_1, &[], &s7_ops).expect("queue agent delete cmd");

    // Opt out of the default OSS release detector so the approved upgrade.apply hits the
    // disabled-pipeline path offline on both unstamped (0.0.1) and version-stamped OSS builds.
    let agent_cfg_dir = home.join(".config/impromptu");
    fs::create_dir_all(&agent_cfg_dir).unwrap();
    fs::write(agent_cfg_dir.join("config.toml"), "[upgrade]\nenabled = false\n").unwrap();

    let mut agent_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("agent.stderr"),
        &[
            "agent",
            "--state-url",
            &base_url,
            "--state-token-env",
            "IMP_AGENT_TOKEN",
            "--name",
            "alice--worker-1",
            "--role",
            "worker",
            "--output-format",
            "jsonl",
        ],
        &[
            ("IMP_AGENT_TOKEN", WORKER_1_TOKEN),
            ("IMP_ATTACHMENTS_DIR", attachments_dir.to_str().unwrap()),
        ],
    )
    .expect("spawn imp agent");
    let ready = agent_proc.next_json_line(Duration::from_secs(20)).expect("agent ready banner");
    assert_eq!(ready["event"], "ready", "{ready}");

    let inspect_res =
        poll_terminal_command(&alice, "cmd:inspect", Duration::from_secs(20), &agent_proc, &store_proc);
    assert_eq!(inspect_res.status, AgentCommandStatus::Succeeded, "{inspect_res:?}");
    let inspect_body = inspect_res.result.expect("inspect result");
    assert_eq!(inspect_body["ok"], true);
    assert_eq!(inspect_body["store"]["present_policies"].as_array().unwrap().len(), 8);

    let list_res =
        poll_terminal_command(&alice, "cmd:att-list", Duration::from_secs(20), &agent_proc, &store_proc);
    assert_eq!(list_res.status, AgentCommandStatus::Succeeded, "{list_res:?}");
    let list_items = list_res.result.unwrap()["items"].as_array().unwrap().clone();
    assert!(
        list_items.iter().any(|it| it["path"] == "docs/note.txt"),
        "expected docs/note.txt in {list_items:?}"
    );

    let bad_read_res = poll_terminal_command(
        &alice,
        "cmd:att-read-bad",
        Duration::from_secs(20),
        &agent_proc,
        &store_proc,
    );
    assert_eq!(bad_read_res.status, AgentCommandStatus::Failed, "{bad_read_res:?}");
    assert_eq!(
        bad_read_res.error.as_ref().map(|e| e.code.as_str()),
        Some(E_INVALID_COMMAND)
    );

    let ok_read_res = poll_terminal_command(
        &alice,
        "cmd:att-read-ok",
        Duration::from_secs(20),
        &agent_proc,
        &store_proc,
    );
    assert_eq!(ok_read_res.status, AgentCommandStatus::Succeeded, "{ok_read_res:?}");
    let ok_body = ok_read_res.result.unwrap();
    assert_eq!(ok_body["encoding"], "utf8");
    assert_eq!(ok_body["data"], "hello host attachments");

    let upgrade_res = poll_terminal_command(
        &alice,
        "cmd:upgrade-unapproved",
        Duration::from_secs(20),
        &agent_proc,
        &store_proc,
    );
    assert_eq!(upgrade_res.status, AgentCommandStatus::Failed, "{upgrade_res:?}");
    assert_eq!(
        upgrade_res.error.as_ref().map(|e| e.code.as_str()),
        Some(E_APPROVAL_REQUIRED)
    );

    let valid_upg_res = poll_terminal_command(
        &alice,
        "cmd:upgrade-approved-valid",
        Duration::from_secs(20),
        &agent_proc,
        &store_proc,
    );
    assert_eq!(valid_upg_res.status, AgentCommandStatus::Failed, "{valid_upg_res:?}");
    assert_ne!(
        valid_upg_res.error.as_ref().map(|e| e.code.as_str()),
        Some(E_APPROVAL_REQUIRED),
        "valid post-claim approval must pass approval gate: {valid_upg_res:?}"
    );
    assert!(
        valid_upg_res
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("pipeline")),
        "expected unconfigured-pipeline error after passing approval gate: {valid_upg_res:?}"
    );

    let agent_del_res = poll_terminal_command(
        &alice,
        "cmd:att-del-agent",
        Duration::from_secs(20),
        &agent_proc,
        &store_proc,
    );
    assert_eq!(agent_del_res.status, AgentCommandStatus::Failed, "{agent_del_res:?}");
    assert_eq!(
        agent_del_res.error.as_ref().map(|e| e.code.as_str()),
        Some(E_APPROVAL_REQUIRED),
        "{agent_del_res:?}"
    );
}

fn is_forbidden_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    err.contains("403") || low.contains("denied") || low.contains("forbidden")
}

fn can_read_table(
    authz: &dyn ReadAuthorizer,
    store: &Store,
    principal: &str,
    is_human: bool,
    multi_user: bool,
    table: &str,
) -> bool {
    let ctx = ReadAuthContext {
        principal: principal.to_string(),
        is_human,
        multi_user,
    };
    let read_fn = |req| store.backend().read(req);
    authz
        .can_read_table(&ctx, table, Some(&read_fn))
        .unwrap_or_else(|e| panic!("can_read_table({principal}, {table}) errored: {e}"))
}

fn put_tagged_principal_node(store: &Store, principal: &str, tag: &str) {
    store
        .commit_as(
            &store_caller(),
            &[],
            &[CommitOp::PutNode {
                id: Some(principal.to_string()),
                tags: vec!["actor".to_string(), tag.to_string()],
                owner: OMITTED_ACTOR.to_string(),
                body: json!({}),
            }],
        )
        .unwrap_or_else(|e| panic!("put principal node {principal} ({tag}) failed: {e}"));
}

fn store_members_table_absent(backend: &dyn StoreBackend) -> bool {
    backend
        .try_read_table(
            &StoreMember::SCHEMA,
            StoreRead::TableQuery {
                table: StoreMember::SCHEMA.name.to_string(),
                query: TableQuery::new().limit(1),
            },
        )
        .expect("try_read_table store_members")
        .is_none()
}

fn assert_store_untouched(store: &Store) {
    assert!(
        store.node_get(STORE_META_NODE_ID).expect("read store:meta").is_none(),
        "store:meta must not be written on rejected seed"
    );
    assert!(!store.is_multi_user().expect("is_multi_user"));
    for id in ALL_POLICY_NODE_IDS {
        assert!(
            store.node_get(id).expect("read policy node").is_none(),
            "policy node {id} must not be written on rejected seed"
        );
    }
    assert!(
        store_members_table_absent(store.backend().as_ref()),
        "store_members must not be created on rejected seed"
    );
}

fn assert_single_user_seeded_without_members(store: &Store) {
    assert!(
        store.node_get(STORE_META_NODE_ID).expect("read store:meta").is_none(),
        "SingleUser seed must not write store:meta"
    );
    assert!(!store.is_multi_user().expect("is_multi_user"));
    for id in ALL_POLICY_NODE_IDS {
        let node = store
            .node_get(id)
            .expect("read policy node")
            .unwrap_or_else(|| panic!("missing seeded policy node {id}"));
        assert_eq!(node.version, 1, "expected version 1 for {id}");
    }
    assert!(
        store_members_table_absent(store.backend().as_ref()),
        "SingleUser seed must not create or populate store_members"
    );
}

fn open_sqlite_via_imp_stdio(
    home: &Path,
    state: &Path,
    db_path: &Path,
    read_only: bool,
) -> Store {
    let admin_tok = hex::encode(generate_store_secret().expect("generate admin secret"));
    let cfg = home.join(".config");
    let data = home.join(".local/share");
    let cache = home.join(".cache");
    let env = [
        ("HOME", home.to_str().unwrap()),
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        ("XDG_CONFIG_HOME", cfg.to_str().unwrap()),
        ("XDG_DATA_HOME", data.to_str().unwrap()),
        ("XDG_CACHE_HOME", cache.to_str().unwrap()),
        (STORE_ADMIN_TOKEN_ENV, admin_tok.as_str()),
        ("IMP_MULTI_USER", ""),
        ("IMP_CONFIG_PATH", ""),
        ("IMP_STORE_PATH", ""),
        ("IMP_STORE_TARGET", ""),
        ("IMP_STORE_SOCKET", ""),
    ];
    let backend = RpcStoreBackend::connect_stdio_with_token(
        &common::find_imp_binary(),
        &["state"],
        &env,
        Some(admin_tok.clone()),
        StoreOpenParams {
            target: db_path.to_string_lossy().into_owned(),
            read_only,
            ..Default::default()
        },
    )
    .expect("connect imp store stdio");
    Store::from_backend_unhooked(Arc::new(backend))
}

#[test]
fn seeded_oss_policy_revoked_tags_and_isolated_edge_kinds_parity() {
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[]).expect("compose oss policy docs");
    assert_eq!(docs.len(), 8);
    assert_eq!(docs.len(), ALL_POLICY_NODE_IDS.len());
    let bundle = CompiledPolicyBundle::from_raw_docs(&docs).expect("compile all 8 policy docs");

    let rbac = bundle.rbac.as_ref().expect("policy:rbac present");
    assert_eq!(
        rbac.revoked_tags,
        vec!["status:suspended", "rbac:denied", "disabled", "role:revoked"]
    );
    assert_eq!(
        rbac.restricted_read_tables,
        BTreeSet::from([
            "elevations".to_string(),
            "tool_grants".to_string(),
            "audit_log".to_string(),
        ])
    );
    let members_rule = rbac.table_rules.get("store_members").expect("store_members rule");
    assert_eq!(members_rule.read_min_role, Some(PolicyRole::Agent));
    assert_eq!(members_rule.write_min_role, Some(PolicyRole::Admin));
    assert!(members_rule.last_owner_guard);

    let pw = bundle.protected_writes.as_ref().expect("policy:protected_writes present");
    assert_eq!(
        pw.isolated_edge_kinds,
        BTreeSet::from([
            "forked_from".to_string(),
            "claims".to_string(),
            "derived_from".to_string(),
            "awaits".to_string(),
        ])
    );
    let gs = bundle.graph_schema_doc.as_ref().expect("policy:graph_schema present");
    assert_eq!(
        gs.isolated_edge_kinds,
        vec!["forked_from", "claims", "derived_from", "awaits"]
    );

    // Even an otherwise-active Owner or Member tagged disabled/role:revoked is denied.
    let store = in_memory_store();
    seed_policy_docs_into_store(
        &store,
        &store_caller(),
        &docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.to_string(),
            dry_run: false,
            multi_user: Some(true),
            owner: Some(ALICE.to_string()),
        },
    )
    .expect("seed multi-user store");
    let engine = store.policy_engine().expect("policy engine");
    assert!(
        engine.isolated_edge_kinds(store.backend().as_ref()).iter().any(|k| k == "awaits"),
        "seeded policy engine must expose 'awaits' as an isolated edge kind"
    );
    let now_ms = store.now_ms();
    let authz = store.declarative_policy_read_authorizer().expect("read authorizer");
    for (principal, role, tag) in [
        ("human:owner-disabled", StoreMemberRole::Owner, "disabled"),
        ("human:owner-revoked", StoreMemberRole::Owner, "role:revoked"),
        ("human:member-disabled", StoreMemberRole::Member, "disabled"),
        ("human:member-revoked", StoreMemberRole::Member, "role:revoked"),
    ] {
        store
            .table_put(
                &store_caller(),
                &StoreMember::new(principal, role, StoreMemberStatus::Active, now_ms),
                None,
                false,
            )
            .expect("insert active member");
        assert!(
            can_read_table(authz.as_ref(), &store, principal, true, true, "store_members"),
            "{principal} should read store_members before tagging {tag}"
        );
        put_tagged_principal_node(&store, principal, tag);
        assert!(
            !can_read_table(authz.as_ref(), &store, principal, true, true, "store_members"),
            "{principal} tagged {tag} must be denied reading store_members"
        );
    }
}

#[test]
fn seeded_store_members_read_matrix_and_guards() {
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[]).expect("compose oss policy docs");
    let restricted_siblings = ["elevations", "tool_grants", "audit_log"];

    // SingleUser: empty store_members allows agent:* and human:owner to read store_members,
    // keeps restricted sibling tables owner-only, and denies revoked agents.
    let su = in_memory_store();
    let su_report = seed_policy_docs_into_store(
        &su,
        &store_caller(),
        &docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.to_string(),
            dry_run: false,
            multi_user: None,
            owner: None,
        },
    )
    .expect("seed single-user store");
    assert_eq!(su_report.created, 8);
    assert_eq!(su_report.owner_seeded, None);
    assert_single_user_seeded_without_members(&su);

    ensure_store_members_table(&su).expect("ensure empty store_members");
    let su_authz = su.declarative_policy_read_authorizer().expect("single-user read authorizer");
    assert!(can_read_table(
        su_authz.as_ref(),
        &su,
        "agent:local-worker",
        false,
        false,
        "store_members"
    ));
    assert!(can_read_table(
        su_authz.as_ref(),
        &su,
        DEFAULT_HUMAN_PRINCIPAL,
        true,
        false,
        "store_members"
    ));
    for tbl in restricted_siblings {
        assert!(
            !can_read_table(su_authz.as_ref(), &su, "agent:local-worker", false, false, tbl),
            "SingleUser agent must be denied {tbl}"
        );
        assert!(
            can_read_table(su_authz.as_ref(), &su, DEFAULT_HUMAN_PRINCIPAL, true, false, tbl),
            "SingleUser owner must read {tbl}"
        );
    }
    for (agent, tag) in [
        ("agent:su-suspended", "status:suspended"),
        ("agent:su-denied", "rbac:denied"),
        ("agent:su-disabled", "disabled"),
        ("agent:su-revoked", "role:revoked"),
    ] {
        put_tagged_principal_node(&su, agent, tag);
        assert!(
            !can_read_table(su_authz.as_ref(), &su, agent, false, false, "store_members"),
            "SingleUser {agent} tagged {tag} must be denied store_members"
        );
    }

    // MultiUser: active Agent/Member/Admin/Owner read store_members; Guest and revoked are denied.
    let mu = in_memory_store();
    seed_policy_docs_into_store(
        &mu,
        &store_caller(),
        &docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.to_string(),
            dry_run: false,
            multi_user: Some(true),
            owner: Some(ALICE.to_string()),
        },
    )
    .expect("seed multi-user store");
    let now_ms = mu.now_ms();
    for (principal, role, status) in [
        ("human:admin", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:guest-listed", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:revoked-row", StoreMemberRole::Member, StoreMemberStatus::Revoked),
        ("human:suspended-row", StoreMemberRole::Admin, StoreMemberStatus::Suspended),
        ("human:tag-suspended", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:tag-denied", StoreMemberRole::Member, StoreMemberStatus::Active),
    ] {
        mu.table_put(
            &store_caller(),
            &StoreMember::new(principal, role, status, now_ms),
            None,
            false,
        )
        .expect("insert store_members row");
    }
    for (principal, tag) in [
        ("human:tag-suspended", "status:suspended"),
        ("human:tag-denied", "rbac:denied"),
        ("agent:disabled-bot", "disabled"),
        ("agent:revoked-bot", "role:revoked"),
    ] {
        put_tagged_principal_node(&mu, principal, tag);
    }

    let mu_authz = mu.declarative_policy_read_authorizer().expect("multi-user read authorizer");
    for (principal, is_human, expected) in [
        (ALICE, true, true),
        ("human:admin", true, true),
        ("human:bob", true, true),
        (WORKER_1, false, true),
        ("agent:team-worker", false, true),
        ("human:guest-listed", true, false),
        (GUEST, true, false),
        ("human:revoked-row", true, false),
        ("human:suspended-row", true, false),
        ("human:tag-suspended", true, false),
        ("human:tag-denied", true, false),
        ("agent:disabled-bot", false, false),
        ("agent:revoked-bot", false, false),
    ] {
        assert_eq!(
            can_read_table(mu_authz.as_ref(), &mu, principal, is_human, true, "store_members"),
            expected,
            "unexpected store_members read result for {principal}"
        );
    }
    for tbl in restricted_siblings {
        assert!(
            can_read_table(mu_authz.as_ref(), &mu, ALICE, true, true, tbl),
            "Owner must read {tbl}"
        );
        for (principal, is_human) in [
            ("human:admin", true),
            ("human:bob", true),
            (WORKER_1, false),
            ("agent:team-worker", false),
            ("human:guest-listed", true),
            (GUEST, true),
        ] {
            assert!(
                !can_read_table(mu_authz.as_ref(), &mu, principal, is_human, true, tbl),
                "non-Owner {principal} must be denied {tbl}"
            );
        }
    }

    // write_min_role: Admin and last_owner_guard stay enforced on store_members.
    let carol = StoreMember::new(
        "human:carol",
        StoreMemberRole::Member,
        StoreMemberStatus::Active,
        now_ms,
    );
    assert!(
        mu.table_put(&Caller::new("human:bob"), &carol, None, false).is_err(),
        "Member must not write store_members"
    );
    assert!(
        mu.table_put(&Caller::new("agent:team-worker"), &carol, None, false).is_err(),
        "Agent must not write store_members"
    );
    mu.table_put(&Caller::new("human:admin"), &carol, None, false)
        .expect("Admin must be able to add Member to store_members");
    let del_last_owner = mu
        .commit_as(
            &Caller::new(ALICE),
            &[],
            &[CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text(ALICE.into()),
                actor: ALICE.into(),
                silent: false,
            }],
        )
        .expect_err("sole active owner must not delete self");
    assert!(
        matches!(
            del_last_owner,
            CommitError::PreconditionFailed(_) | CommitError::PermissionDenied(_)
        ),
        "expected last_owner_guard reject, got: {del_last_owner:?}"
    );
}

#[test]
fn seed_owner_guard_and_single_user_http_profile() {
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[]).expect("compose oss policy docs");
    let bad_owners = [
        ("human:owner", DEFAULT_HUMAN_PRINCIPAL),
        (" HUMAN:OWNER ", DEFAULT_HUMAN_PRINCIPAL),
        ("human:Owner", DEFAULT_HUMAN_PRINCIPAL),
        ("agent:alice", "human:*"),
        ("human: owner", "human:*"),
    ];

    // 1. Direct API: --owner requires multi_user == Some(true), including dry_run.
    for multi_user in [None, Some(false)] {
        for dry_run in [false, true] {
            let store = in_memory_store();
            let err = seed_policy_docs_into_store(
                &store,
                &store_caller(),
                &docs,
                &SeedApplyOpts {
                    profile: DEFAULT_SEED_PROFILE.to_string(),
                    dry_run,
                    multi_user,
                    owner: Some(ALICE.to_string()),
                },
            )
            .expect_err("owner without multi_user=Some(true) must fail closed");
            assert!(
                err.contains("--multi-user"),
                "expected --multi-user error for ({multi_user:?}, dry_run={dry_run}), got: {err}"
            );
            assert_store_untouched(&store);
        }
    }

    // 2. Direct API: reject DEFAULT_HUMAN_PRINCIPAL (case-insensitively) and non-human owners.
    for (bad_owner, needle) in bad_owners {
        for dry_run in [false, true] {
            let store = in_memory_store();
            let err = seed_policy_docs_into_store(
                &store,
                &store_caller(),
                &docs,
                &SeedApplyOpts {
                    profile: DEFAULT_SEED_PROFILE.to_string(),
                    dry_run,
                    multi_user: Some(true),
                    owner: Some(bad_owner.to_string()),
                },
            )
            .expect_err("invalid --owner must fail closed");
            assert!(
                err.contains(needle),
                "expected '{needle}' in error for owner '{bad_owner}' (dry_run={dry_run}), got: {err}"
            );
            assert_store_untouched(&store);
        }
    }

    // 3. Direct API: valid non-default human owners succeed idempotently (including already multi_user).
    for (raw_owner, expected_owner) in [
        ("human:owner-2", "human:owner-2"),
        (" human:alice ", ALICE),
    ] {
        let store = in_memory_store();
        let r1 = seed_policy_docs_into_store(
            &store,
            &store_caller(),
            &docs,
            &SeedApplyOpts {
                profile: DEFAULT_SEED_PROFILE.to_string(),
                dry_run: false,
                multi_user: Some(true),
                owner: Some(raw_owner.to_string()),
            },
        )
        .unwrap_or_else(|e| panic!("valid owner '{raw_owner}' failed: {e}"));
        assert_eq!(r1.created, 8);
        assert_eq!(r1.owner_seeded.as_deref(), Some(expected_owner));
        assert!(store.is_multi_user().expect("is_multi_user"));

        let r2 = seed_policy_docs_into_store(
            &store,
            &store_caller(),
            &docs,
            &SeedApplyOpts {
                profile: DEFAULT_SEED_PROFILE.to_string(),
                dry_run: false,
                multi_user: Some(true),
                owner: Some(expected_owner.to_string()),
            },
        )
        .expect("idempotent re-seed when already multi_user");
        assert_eq!((r2.created, r2.updated, r2.unchanged), (0, 0, 8));
        assert_eq!(r2.owner_seeded.as_deref(), Some(expected_owner));
        let row = store
            .try_table_get_versioned::<StoreMember>(expected_owner)
            .expect("read owner row")
            .expect("owner row present");
        assert_eq!(row.version, 1);
        assert_eq!(row.record.role, StoreMemberRole::Owner.as_str());
        assert_eq!(row.record.status, StoreMemberStatus::Active.as_str());
    }

    // 4. CLI (validate_seed_flags): rejects before creating/mutating DB or connecting to --url.
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let missing_db = tmp.path().join("must_not_exist.db");
    let missing_str = missing_db.to_str().unwrap();

    for dry_run in [false, true] {
        let mut args = vec!["state", "--state", missing_str, "seed", "--owner", ALICE];
        if dry_run {
            args.push("--dry-run");
        }
        let out = isolated_imp_cmd(&home, &state).args(&args).output().expect("run cli");
        assert!(!out.status.success(), "CLI {args:?} must fail closed");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("--multi-user"), "unexpected stderr for {args:?}: {stderr}");
        assert!(!missing_db.exists(), "CLI {args:?} must not create DB");
    }

    for (bad_owner, needle) in bad_owners {
        for dry_run in [false, true] {
            let mut args = vec![
                "state",
                "--state",
                missing_str,
                "seed",
                "--multi-user",
                "--owner",
                bad_owner,
            ];
            if dry_run {
                args.push("--dry-run");
            }
            let out = isolated_imp_cmd(&home, &state).args(&args).output().expect("run cli");
            assert!(!out.status.success(), "CLI {args:?} must fail closed");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "expected '{needle}' in stderr for {args:?}, got: {stderr}"
            );
            assert!(!missing_db.exists(), "CLI {args:?} must not create DB");
        }
    }

    let url_no_mu = isolated_imp_cmd(&home, &state)
        .args(["state", "seed", "--url", "http://127.0.0.1:1", "--owner", ALICE])
        .output()
        .expect("run cli --url without --multi-user");
    assert!(!url_no_mu.status.success());
    assert!(
        String::from_utf8_lossy(&url_no_mu.stderr).contains("--multi-user"),
        "validate_seed_flags must reject --owner without --multi-user before --url auth: {}",
        String::from_utf8_lossy(&url_no_mu.stderr)
    );

    let owner2_db = tmp.path().join("owner2.db");
    let owner2_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            owner2_db.to_str().unwrap(),
            "seed",
            "--multi-user",
            "--owner",
            "human:owner-2",
            "--json",
        ])
        .output()
        .expect("run cli --owner human:owner-2");
    assert!(
        owner2_out.status.success(),
        "human:owner-2 failed: {}",
        String::from_utf8_lossy(&owner2_out.stderr)
    );
    let owner2_json: Value = serde_json::from_slice(&owner2_out.stdout).expect("owner2 json");
    assert_eq!(owner2_json["owner_seeded"], "human:owner-2");

    // 5. CLI SingleUser seed (neither flag) creates no store_members; rejected --owner leaves it clean.
    let su_db = tmp.path().join("single_user.db");
    let su_str = su_db.to_str().unwrap();
    let su_out = isolated_imp_cmd(&home, &state)
        .args(["state", "--state", su_str, "seed", "--json"])
        .output()
        .expect("run SingleUser imp store seed");
    assert!(
        su_out.status.success(),
        "SingleUser seed failed: {}",
        String::from_utf8_lossy(&su_out.stderr)
    );
    let su_json: Value = serde_json::from_slice(&su_out.stdout).expect("parse su json");
    assert_eq!(su_json["created"], 8);
    assert!(su_json.get("owner_seeded").is_none_or(Value::is_null));
    {
        let ro = open_sqlite_via_imp_stdio(&home, &state, &su_db, true);
        assert_single_user_seeded_without_members(&ro);
    }

    for extra in [
        vec!["--owner", ALICE],
        vec!["--multi-user", "--owner", DEFAULT_HUMAN_PRINCIPAL],
    ] {
        let mut args = vec!["state", "--state", su_str, "seed"];
        args.extend(extra);
        let out = isolated_imp_cmd(&home, &state).args(&args).output().expect("run rejected cli");
        assert!(!out.status.success(), "CLI {args:?} must fail closed");
    }
    {
        let rw = open_sqlite_via_imp_stdio(&home, &state, &su_db, false);
        assert_single_user_seeded_without_members(&rw);
        // Ensure an empty store_members table before probing SingleUser HTTP read auth.
        ensure_store_members_table(&rw).expect("ensure empty store_members on SingleUser db");
    }

    // 6. SingleUser agent:* over loopback imp store --http resolves StoreProfile::Personal.
    let auth_path = tmp.path().join("su_auth.toml");
    let local_worker_token = "tok-seed-local-worker-4411";
    let digest = hex::encode(digest_bearer_token(local_worker_token).expect("digest"));
    fs::write(
        &auth_path,
        format!(
            "instance_id = \"seed_su_store\"\n\n[[tokens]]\nprincipal = \"agent:local-worker\"\nscope = \"peer\"\ndigest_sha256 = \"{digest}\"\n"
        ),
    )
    .expect("write su_auth.toml");
    let bind = free_loopback_addr();
    let mut store_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("su_store.stderr"),
        &[
            "state",
            "--state",
            su_str,
            "--http",
            &bind,
            "--auth-config",
            auth_path.to_str().unwrap(),
            "--output-format",
            "json",
        ],
        &[],
    )
    .expect("spawn SingleUser imp store --http");
    let banner = store_proc.next_json_line(Duration::from_secs(20)).expect("listening banner");
    let base_url = banner["url"].as_str().expect("url").to_string();
    let agent_store = Store::from_backend_unhooked(Arc::new(connect_http(&base_url, local_worker_token)));
    let profile = try_resolve_store_profile(
        &agent_store,
        true,
        true,
        Some(&base_url),
        Some(StoreProfile::Personal),
    )
    .expect("SingleUser agent must probe empty store_members without lockout");
    assert_eq!(profile, StoreProfile::Personal);
}

#[test]
fn seeded_oss_enforces_all_multiplayer_durability_and_settings_invariants_without_overlays() {
    use impromptu_store::{ColSpec, ColType, TableSpec};

    const CAROL: &str = "human:carol";
    const BOB: &str = "human:bob";
    const BOB_WORKER: &str = "agent:bob--worker-1";
    const CAROL_TOKEN: &str = "tok-seed-carol-admin-4422";
    const BOB_TOKEN: &str = "tok-seed-bob-member-8833";
    const BOB_WORKER_TOKEN: &str = "tok-seed-bob-worker-6644";

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let db_path = tmp.path().join("oss_all_invariants.db");
    let db_str = db_path.to_str().unwrap();

    // Seed purely with default OSS profile (`--profile oss`, ZERO `--extra-policy-file` flags!).
    let seed_out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            db_str,
            "seed",
            "--profile",
            DEFAULT_SEED_PROFILE,
            "--multi-user",
            "--owner",
            ALICE,
            "--json",
        ])
        .output()
        .expect("seed default oss profile");
    assert!(
        seed_out.status.success(),
        "seed failed: {}",
        String::from_utf8_lossy(&seed_out.stderr)
    );
    let seed_json: Value = serde_json::from_slice(&seed_out.stdout).expect("parse seed json");
    assert_eq!(seed_json["created"], 8);
    assert_eq!(seed_json["owner_seeded"], ALICE);

    // Ensure `agent_chat_watermarks` table exists on the seeded SQLite DB before launching HTTP.
    {
        let rw = open_sqlite_via_imp_stdio(&home, &state, &db_path, false);
        rw.ensure_table_spec(
            &TableSpec::new(
                "agent_chat_watermarks",
                "pk",
                vec![
                    ColSpec::new("pk", ColType::Text),
                    ColSpec::new("agent_principal", ColType::Text),
                    ColSpec::new("scope_id", ColType::Text),
                    ColSpec::new("last_seen_seq", ColType::Int),
                    ColSpec::new("last_digest_msg_id", ColType::Text),
                    ColSpec::new("updated_at_ms", ColType::Int),
                ],
            )
            .with_versioned(true),
        )
        .expect("ensure agent_chat_watermarks");
    }

    let auth_path = tmp.path().join("all_auth.toml");
    let mut toml = String::from("instance_id = \"seed_all_invariants\"\n\n");
    for (principal, scope, tok) in [
        (ALICE, "owner", ALICE_TOKEN),
        (CAROL, "peer", CAROL_TOKEN),
        (BOB, "peer", BOB_TOKEN),
        (GUEST, "peer", GUEST_TOKEN),
        (WORKER_1, "peer", WORKER_1_TOKEN),
        (BOB_WORKER, "peer", BOB_WORKER_TOKEN),
    ] {
        let digest = hex::encode(digest_bearer_token(tok).expect("digest"));
        toml.push_str(&format!(
            "[[tokens]]\nprincipal = \"{principal}\"\nscope = \"{scope}\"\ndigest_sha256 = \"{digest}\"\n\n"
        ));
    }
    fs::write(&auth_path, toml).expect("write all_auth.toml");

    let bind = free_loopback_addr();
    let mut store_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("all_store.stderr"),
        &[
            "state",
            "--state",
            db_str,
            "--http",
            &bind,
            "--auth-config",
            auth_path.to_str().unwrap(),
            "--output-format",
            "json",
        ],
        &[],
    )
    .expect("spawn imp store --http");
    let banner = store_proc.next_json_line(Duration::from_secs(20)).expect("listening banner");
    let base_url = banner["url"].as_str().expect("url").to_string();

    let alice = connect_http(&base_url, ALICE_TOKEN);
    let now_ms = alice.now_ms();
    let alice_store = Store::from_backend_unhooked(Arc::new(connect_http(&base_url, ALICE_TOKEN)));
    for (p, role) in [
        (CAROL, StoreMemberRole::Admin),
        (BOB, StoreMemberRole::Member),
        (GUEST, StoreMemberRole::Guest),
    ] {
        alice_store
            .table_put(
                &Caller::new(ALICE),
                &StoreMember::new(p, role, StoreMemberStatus::Active, now_ms),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("add member {p}: {e}"));
    }

    let carol = connect_http(&base_url, CAROL_TOKEN);
    let bob = connect_http(&base_url, BOB_TOKEN);
    let guest = connect_http(&base_url, GUEST_TOKEN);
    let worker = connect_http(&base_url, WORKER_1_TOKEN);
    let bob_worker = connect_http(&base_url, BOB_WORKER_TOKEN);

    // (1) Side-chat: `audience:people` forbids `mentions -> agent:*` / `role:*`,
    //     forbids non-human `audience:people` tagging, and enforces `agent_chat_watermarks`.
    commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::PutNode {
            id: Some("msg:people-1".into()),
            tags: vec!["message".into(), "audience:people".into(), "channel:main".into()],
            owner: ALICE.into(),
            body: json!({ "channel": "main", "audience": "people", "text": "humans only" }),
        }],
    )
    .expect("alice creates audience:people message");

    for bad_dst in [
        Handle::Node(WORKER_1.into()),
        Handle::Agent("worker-1".into()),
        Handle::Role("lead".into()),
    ] {
        let err = commit_as(
            &alice,
            ALICE,
            &[],
            &[CommitOp::PutEdge {
                src: "msg:people-1".into(),
                dst: bad_dst.clone(),
                kind: Some("mentions".into()),
                actor: ALICE.into(),
            }],
        )
        .expect_err("audience:people must forbid mentions -> agent:/role:");
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied for {bad_dst:?}, got {err:?}"
        );
    }

    let agent_people_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("msg:agent-people".into()),
            tags: vec!["message".into(), "audience:people".into()],
            owner: WORKER_1.into(),
            body: json!({ "channel": "main", "audience": "people" }),
        }],
    )
    .expect_err("agent must not author audience:people");
    assert!(matches!(agent_people_err, CommitError::PermissionDenied(_)));

    let people_proto_err = commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::PutNode {
            id: Some("msg:people-proto".into()),
            tags: vec!["message".into(), "audience:people".into()],
            owner: ALICE.into(),
            body: json!({ "channel": "main", "audience": "people", "__proto__": { "x": 1 } }),
        }],
    )
    .expect_err("NodeSelector.require_tags audience:people must reject proto keys");
    assert!(matches!(people_proto_err, CommitError::Validation(_)));

    let acw_pk = |principal: &str, scope: &str| {
        format!("acw:{}:{principal}:{scope}", principal.len())
    };
    let w1_pk = acw_pk(WORKER_1, "channel:main");
    let mut w1_vals = std::collections::BTreeMap::new();
    w1_vals.insert("pk".into(), SqlVal::Text(w1_pk.clone()));
    w1_vals.insert("agent_principal".into(), SqlVal::Text(WORKER_1.into()));
    w1_vals.insert("scope_id".into(), SqlVal::Text("channel:main".into()));
    w1_vals.insert("last_seen_seq".into(), SqlVal::Int(10));
    w1_vals.insert("last_digest_msg_id".into(), SqlVal::Text("msg:people-1".into()));
    w1_vals.insert("updated_at_ms".into(), SqlVal::Int(now_ms));
    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::TablePut {
            table: "agent_chat_watermarks".into(),
            pk: SqlVal::Text(w1_pk.clone()),
            values: w1_vals.clone(),
            actor: WORKER_1.into(),
            silent: true,
        }],
    )
    .expect("worker writes own watermark");
    let mut w1_regress = w1_vals;
    w1_regress.insert("last_seen_seq".into(), SqlVal::Int(5));
    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::TablePut {
            table: "agent_chat_watermarks".into(),
            pk: SqlVal::Text(w1_pk.clone()),
            values: w1_regress,
            actor: WORKER_1.into(),
            silent: true,
        }],
    )
    .expect("clamped monotonic watermark put");
    let row_after = worker
        .read(StoreRead::TableGet {
            table: "agent_chat_watermarks".into(),
            pk: SqlVal::Text(w1_pk),
        })
        .expect("read watermark");
    match row_after {
        StoreReadResult::TableRow(Some(row)) => {
            assert_eq!(
                row.get::<i64>("last_seen_seq"),
                Ok(10),
                "monotonic_max_cols must clamp upward and never regress"
            );
        }
        other => panic!("unexpected watermark row: {other:?}"),
    }

    let bob_w_pk = acw_pk(BOB_WORKER, "channel:main");
    let mut bob_w_vals = std::collections::BTreeMap::new();
    bob_w_vals.insert("pk".into(), SqlVal::Text(bob_w_pk.clone()));
    bob_w_vals.insert("agent_principal".into(), SqlVal::Text(BOB_WORKER.into()));
    bob_w_vals.insert("scope_id".into(), SqlVal::Text("channel:main".into()));
    bob_w_vals.insert("last_seen_seq".into(), SqlVal::Int(1));
    bob_w_vals.insert("last_digest_msg_id".into(), SqlVal::Text(String::new()));
    bob_w_vals.insert("updated_at_ms".into(), SqlVal::Int(now_ms));
    let cross_acw = commit_as(
        &worker, WORKER_1, &[],
        &[CommitOp::TablePut {
            table: "agent_chat_watermarks".into(), pk: SqlVal::Text(bob_w_pk),
            values: bob_w_vals, actor: WORKER_1.into(), silent: true,
        }],
    ).expect_err("cross-agent watermark write must fail");
    assert!(matches!(cross_acw, CommitError::PermissionDenied(_)));

    // (2) `qinput:`: `visibility:private` + `sender_and_assignee_only` + `status` transitions.
    commit_as(
        &bob, BOB, &[],
        &[CommitOp::PutNode {
            id: Some("qinput:bob-1".into()),
            tags: vec!["queued_input".into(), "status:queued".into()],
            owner: BOB.into(),
            body: json!({
                "scope_id": "thread:t1", "target_agent": BOB_WORKER, "sender_principal": BOB,
                "audience": "agent", "on_abort": "return", "text": "bob queued draft",
                "claim_state": "none", "created_at_ms": now_ms,
            }),
        }],
    ).expect("member bob creates queued_input");

    assert!(bob.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_ok());
    assert!(bob_worker.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_ok());
    assert!(alice.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_err());
    assert!(worker.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_err());

    commit_as(
        &bob_worker, BOB_WORKER, &[],
        &[
            CommitOp::RemoveTags { id: "qinput:bob-1".into(), tags: vec!["status:queued".into()], actor: BOB_WORKER.into() },
            CommitOp::AddTags { id: "qinput:bob-1".into(), tags: vec!["status:returned".into(), "visibility:private".into()], actor: BOB_WORKER.into() },
        ],
    ).expect("assignee transitions qinput to status:returned + visibility:private");
    assert!(bob.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_ok());
    assert!(bob_worker.read(StoreRead::Node { id: "qinput:bob-1".into() }).is_err());

    let bad_qinput_status = commit_as(
        &bob, BOB, &[],
        &[CommitOp::AddTags { id: "qinput:bob-1".into(), tags: vec!["status:bogus".into()], actor: BOB.into() }],
    ).expect_err("invalid queued_input status must fail");
    assert!(matches!(bad_qinput_status, CommitError::Validation(_)));

    let guest_return = commit_as(
        &guest, GUEST, &[],
        &[CommitOp::PutNode {
            id: Some("qinput:guest-ret".into()),
            tags: vec!["queued_input".into(), "status:queued".into()],
            owner: GUEST.into(),
            body: json!({
                "scope_id": "thread:t1", "target_agent": BOB_WORKER, "sender_principal": GUEST,
                "audience": "agent", "on_abort": "return", "text": "denied",
                "claim_state": "none", "created_at_ms": now_ms,
            }),
        }],
    ).expect_err("guest must be denied on_abort=return");
    assert!(matches!(guest_return, CommitError::PermissionDenied(_)));

    // (3) `turn_checkpoint` / `lease:turn:` / `sig:` schema & `monotonic_max_fields`.
    let bad_cp = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("turn_checkpoint:t-1".into()),
            tags: vec!["turn_checkpoint".into(), "status:running".into()],
            owner: WORKER_1.into(),
            body: json!({ "turn_id": "wrong-id" }),
        }],
    )
    .expect_err("malformed turn_checkpoint must fail");
    assert!(matches!(bad_cp, CommitError::Validation(_)));

    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("turn_checkpoint:t-1".into()),
            tags: vec!["turn_checkpoint".into(), "status:running".into()],
            owner: WORKER_1.into(),
            body: json!({
                "turn_id": "t-1",
                "phase": "model_calling",
                "step": 1,
                "last_fencing_token": 2,
                "crash_restarts": 1,
                "max_crash_restarts": 3,
                "clean_shutdown": false,
                "updated_at_ms": now_ms,
            }),
        }],
    )
    .expect("valid turn_checkpoint");

    let cp_regress = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PatchNode {
            id: "turn_checkpoint:t-1".into(),
            patch: json!({ "last_fencing_token": 1 }),
            actor: WORKER_1.into(),
        }],
    )
    .expect_err("monotonic_max_fields must reject last_fencing_token regression");
    assert!(matches!(cp_regress, CommitError::Validation(_)));

    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("lease:turn:t-1".into()),
            tags: vec!["lease".into()],
            owner: WORKER_1.into(),
            body: json!({
                "holder_principal": WORKER_1,
                "holder_boot_id": "boot-1",
                "fencing_token": 1,
                "acquired_at_ms": now_ms,
                "expires_at_ms": now_ms + 30_000,
                "ttl_ms": 30_000,
            }),
        }],
    )
    .expect("acquire lease:turn:t-1");
    commit_as(
        &worker, WORKER_1, &[],
        &[CommitOp::PatchNode {
            id: "lease:turn:t-1".into(),
            patch: json!({ "holder_boot_id": "", "expires_at_ms": 0 }),
            actor: WORKER_1.into(),
        }],
    )
    .expect("release lease:turn:t-1 in place");
    commit_as(
        &worker, WORKER_1, &[],
        &[CommitOp::PatchNode {
            id: "lease:turn:t-1".into(),
            patch: json!({
                "holder_principal": WORKER_1, "holder_boot_id": "boot-2", "fencing_token": 2,
                "acquired_at_ms": now_ms, "expires_at_ms": now_ms + 30_000, "ttl_ms": 30_000,
            }),
            actor: WORKER_1.into(),
        }],
    )
    .expect("advance lease fencing_token 1 -> 2");
    let lease_regress = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PatchNode {
            id: "lease:turn:t-1".into(),
            patch: json!({ "fencing_token": 1 }),
            actor: WORKER_1.into(),
        }],
    )
    .expect_err("lease:turn: fencing_token regression must fail");
    assert!(matches!(
        lease_regress,
        CommitError::Validation(_) | CommitError::PreconditionFailed(_)
    ));

    let bad_sig = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("sig:t-1:k1".into()),
            tags: vec!["turn_signal".into(), "status:bogus".into()],
            owner: WORKER_1.into(),
            body: json!({
                "turn_id": "t-1",
                "signal_key": "k1",
                "signal_kind": "timer",
                "created_at_ms": now_ms,
            }),
        }],
    )
    .expect_err("invalid turn_signal status must fail");
    assert!(matches!(bad_sig, CommitError::Validation(_)));
    commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some("sig:t-1:k1".into()),
            tags: vec!["turn_signal".into(), "status:pending".into()],
            owner: WORKER_1.into(),
            body: json!({
                "turn_id": "t-1",
                "signal_key": "k1",
                "signal_kind": "timer",
                "created_at_ms": now_ms,
            }),
        }],
    )
    .expect("valid turn_signal");

    // (4) `vote:<approval_id>:<human>`: `src_must_equal_caller` + `mutually_exclusive_with` +
    //     `check_controller_conflict` + `PartyThresholds`.
    commit_as(
        &alice,
        ALICE,
        &[],
        &[CommitOp::PutNode {
            id: Some("inbox:appr-1".into()),
            tags: vec!["inbox".into(), "approval".into(), "status:pending".into()],
            owner: ALICE.into(),
            body: json!({
                "kind": "approval",
                "proposed_by": ALICE,
                "proposed_controller": ALICE,
            }),
        }],
    )
    .expect("alice creates approval inbox node");

    let agent_vote_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutNode {
            id: Some(format!("vote:inbox:appr-1:{WORKER_1}")),
            tags: vec!["approval_vote".into(), "verdict:approve".into()],
            owner: WORKER_1.into(),
            body: json!({
                "approval_id": "inbox:appr-1",
                "voter": WORKER_1,
                "verdict": "approve",
                "op": "decision.resolve",
                "params_sha256": "deadbeef",
                "voted_at_ms": now_ms,
            }),
        }],
    )
    .expect_err("non-human agent cannot create ApprovalVoteNode");
    assert!(matches!(agent_vote_err, CommitError::PermissionDenied(_)));

    let spoof_src_err = commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PutEdge {
            src: ALICE.into(),
            dst: Handle::Node("inbox:appr-1".into()),
            kind: Some("approves".into()),
            actor: BOB.into(),
        }],
    )
    .expect_err("src_must_equal_caller must reject spoofed src");
    assert!(matches!(spoof_src_err, CommitError::PermissionDenied(_)));

    let ctrl_conflict_err = commit_as(
        &worker,
        WORKER_1,
        &[],
        &[CommitOp::PutEdge {
            src: WORKER_1.into(),
            dst: Handle::Node("inbox:appr-1".into()),
            kind: Some("approves".into()),
            actor: WORKER_1.into(),
        }],
    )
    .expect_err("check_controller_conflict must reject alice's agent approving alice's proposal");
    assert!(matches!(ctrl_conflict_err, CommitError::PermissionDenied(_)));

    commit_as(
        &bob,
        BOB,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(format!("vote:inbox:appr-1:{BOB}")),
                tags: vec!["approval_vote".into(), "verdict:approve".into()],
                owner: BOB.into(),
                body: json!({
                    "approval_id": "inbox:appr-1",
                    "voter": BOB,
                    "verdict": "approve",
                    "op": "decision.resolve",
                    "params_sha256": "deadbeef",
                    "voted_at_ms": now_ms,
                }),
            },
            CommitOp::PutEdge {
                src: BOB.into(),
                dst: Handle::Node("inbox:appr-1".into()),
                kind: Some("approves".into()),
                actor: BOB.into(),
            },
        ],
    )
    .expect("independent member bob casts approval vote + approves edge");

    let mutex_err = commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PutEdge {
            src: BOB.into(),
            dst: Handle::Node("inbox:appr-1".into()),
            kind: Some("rejects".into()),
            actor: BOB.into(),
        }],
    )
    .expect_err("mutually_exclusive_with must reject rejects after approves");
    assert!(matches!(mutex_err, CommitError::PreconditionFailed(_)));

    // (5) `widget_state:`: `max_body_bytes` (`256 KiB`) + `forbid_proto_keys`.
    commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PutNode {
            id: Some("widget_state:channel:main:w1".into()),
            tags: vec!["widget_state".into()],
            owner: BOB.into(),
            body: json!({
                "scope_id": "channel:main",
                "widget_id": "w1",
                "schema_version": 1,
                "state": { "count": 1 },
                "updated_by": BOB,
                "updated_at_ms": now_ms,
            }),
        }],
    )
    .expect("valid widget_state node");

    let oversize_ws = commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PatchNode {
            id: "widget_state:channel:main:w1".into(),
            patch: json!({ "state": { "blob": "a".repeat(256 * 1024 + 64) } }),
            actor: BOB.into(),
        }],
    )
    .expect_err("oversize widget_state (> 256 KiB) must fail");
    assert!(matches!(oversize_ws, CommitError::Validation(_)));

    let proto_ws = commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PatchNode {
            id: "widget_state:channel:main:w1".into(),
            patch: json!({ "state": { "__proto__": { "admin": true } } }),
            actor: BOB.into(),
        }],
    )
    .expect_err("widget_state proto key must fail");
    assert!(matches!(proto_ws, CommitError::Validation(_)));

    // (6) `state:human:<id>:ui.prefs` & `policy:store.settings` / `state:store.settings` role gates.
    commit_as(
        &bob,
        BOB,
        &[],
        &[CommitOp::PutNode {
            id: Some("state:human:bob:ui.prefs".into()),
            tags: vec!["state".into(), "visibility:self".into()],
            owner: BOB.into(),
            body: json!({ "theme": "terminal" }),
        }],
    )
    .expect("member bob writes own state:human:bob:ui.prefs");

    for (caller_client, caller_id, target_id) in [
        (&bob, BOB, "state:human:alice:ui.prefs"),
        (&carol, CAROL, "state:human:bob:ui.prefs"),
        (&guest, GUEST, "state:human:guest:ui.prefs"),
        (&worker, WORKER_1, "state:human:bob:ui.prefs"),
    ] {
        let err = commit_as(
            caller_client,
            caller_id,
            &[],
            &[CommitOp::PutNode {
                id: Some(target_id.into()),
                tags: vec!["state".into()],
                owner: caller_id.into(),
                body: json!({ "theme": "dark" }),
            }],
        )
        .expect_err("cross-user/guest/agent state:human write must fail");
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied for {caller_id} -> {target_id}, got {err:?}"
        );
    }

    commit_as(
        &carol,
        CAROL,
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()),
            tags: vec!["kind:policy".into()],
            owner: CAROL.into(),
            body: json!({ "display_name": "Team Space" }),
        }],
    )
    .expect("admin carol updates policy:store.settings");

    let carol_owner_only = commit_as(
        &carol,
        CAROL,
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()),
            tags: vec!["kind:policy".into(), "visibility:owner_only".into()],
            owner: CAROL.into(),
            body: json!({ "display_name": "Locked" }),
        }],
    )
    .expect_err("admin cannot set visibility:owner_only on policy:store.settings");
    assert!(matches!(carol_owner_only, CommitError::PermissionDenied(_)));

    let carol_bad_field = commit_as(
        &carol,
        CAROL,
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()),
            tags: vec!["kind:policy".into()],
            owner: CAROL.into(),
            body: json!({ "ui.port": 9000 }),
        }],
    )
    .expect_err("unknown field on policy:store.settings must fail schema");
    assert!(matches!(carol_bad_field, CommitError::Validation(_)));

    let carol_core_policy = commit_as(
        &carol,
        CAROL,
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:rbac".into()),
            tags: vec!["policy".into()],
            owner: CAROL.into(),
            body: json!({ "enabled": false }),
        }],
    )
    .expect_err("admin must remain denied from mutating core policy:rbac");
    assert!(matches!(carol_core_policy, CommitError::PermissionDenied(_)));

    for (client, caller_id, target_id, tag) in [
        (&bob, BOB, "policy:elevations", "policy"),
        (&bob, BOB, "policy:custom", "custom"),
        (&worker, WORKER_1, "policy:elevations", "policy"),
        (&worker, WORKER_1, "policy:custom", "custom"),
        (&carol, CAROL, "policy:elevations", "policy"),
        (&carol, CAROL, "policy:trusted_owners:alice", "policy"),
        (&carol, CAROL, "policy:flywheel.protected_root_approvals", "policy"),
        (&carol, CAROL, "policy:store.settings.extra", "kind:policy"),
        (&carol, CAROL, "policy:custom", "kind:policy"),
    ] {
        let err = commit_as(
            client, caller_id, &[],
            &[CommitOp::PutNode {
                id: Some(target_id.into()), tags: vec![tag.into()], owner: caller_id.into(),
                body: json!({ "enabled": false }),
            }],
        ).expect_err("non-owner must be denied non-settings policy:* writes");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{caller_id} -> {target_id}: {err:?}");
    }

    for (denied_client, denied_id) in [(&bob, BOB), (&guest, GUEST), (&worker, WORKER_1)] {
        for target in ["policy:store.settings", "state:store.settings"] {
            let err = commit_as(
                denied_client,
                denied_id,
                &[],
                &[CommitOp::PutNode {
                    id: Some(target.into()),
                    tags: vec![if target.starts_with("policy:") { "kind:policy" } else { "state" }.into()],
                    owner: denied_id.into(),
                    body: json!({ "display_name": "Nope" }),
                }],
            )
            .expect_err("member/guest/agent must be denied store settings writes");
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "expected PermissionDenied for {denied_id} -> {target}, got {err:?}"
            );
        }
    }
}

fn read_marker_put_op(principal: &str, scope_key: &str, last_read_seq: i64) -> CommitOp {
    let pk = impromptu_swarm::read_marker_row_pk(principal, scope_key);
    CommitOp::TablePut {
        table: impromptu_swarm::TABLE_UI_READ_MARKERS.into(),
        pk: SqlVal::Text(pk.clone()),
        values: std::collections::BTreeMap::from([
            ("id".into(), SqlVal::Text(pk)),
            ("principal".into(), SqlVal::Text(principal.into())),
            ("scope_key".into(), SqlVal::Text(scope_key.into())),
            ("last_read_seq".into(), SqlVal::Int(last_read_seq)),
        ]),
        actor: principal.into(),
        silent: true,
    }
}

fn assert_table_rule_columns_in_schema(
    rule: &impromptu_store::policy::TablePolicyRule,
    schema: &impromptu_store::TableSchema,
) {
    use impromptu_store::policy::TablePkFormat;
    let cols: BTreeSet<&str> = schema.columns.iter().map(|c| c.name).collect();
    let check = |col: &str, field: &str| {
        assert!(
            cols.contains(col),
            "policy:table_rules.{} references unknown column '{col}' in {field} (schema: {cols:?})",
            schema.name
        );
    };
    if let Some(ref c) = rule.caller_col {
        check(c, "caller_col");
    }
    if let Some(ref allowed) = rule.allowed_columns {
        for c in allowed {
            check(c, "allowed_columns");
        }
    }
    for c in &rule.monotonic_max_cols {
        check(c, "monotonic_max_cols");
    }
    for c in &rule.non_negative_cols {
        check(c, "non_negative_cols");
    }
    for c in &rule.stamp_now_cols {
        check(c, "stamp_now_cols");
    }
    for t in &rule.target_node_checks {
        check(&t.col, "target_node_checks");
    }
    if let Some(ref acl) = rule.acl_scope_col {
        check(&acl.col, "acl_scope_col");
    }
    match &rule.pk_format {
        Some(TablePkFormat::SelfLengthPrefixed { principal_col, scope_col, id_col, .. }) => {
            if let Some(c) = principal_col {
                check(c, "pk_format.principal_col");
            }
            if let Some(c) = scope_col {
                check(c, "pk_format.scope_col");
            }
            if let Some(c) = id_col {
                check(c, "pk_format.id_col");
            }
        }
        Some(TablePkFormat::CompositeDelimited { parts, .. }) => {
            for p in parts {
                check(&p.col, "pk_format.parts");
            }
        }
        Some(TablePkFormat::CallerSelf) | None => {}
    }
}

#[tokio::test]
async fn seeded_ui_read_markers_and_watcher_cursors_match_schema_and_migrate_legacy_sqlite() {
    use impromptu::store_seed::{
        build_oss_policy_bundle, migrate_legacy_seeded_table_rules,
        migrate_legacy_table_rules_body,
    };
    use impromptu::supervise::open_sqlite_store_at;
    use impromptu_store::policy::POLICY_TABLE_RULES;
    use impromptu_swarm::{
        ensure_read_marker_table, read_marker_row_pk, watcher_cursor_get, watcher_cursor_set,
        UiReadMarker, WatcherCursor,
    };

    // 1. Structural schema parity for seeded ui_read_markers and watcher_cursors rules.
    let bundle = build_oss_policy_bundle();
    let rm_rule = bundle.table_rules.tables.get("ui_read_markers").expect("ui_read_markers rule");
    assert_table_rule_columns_in_schema(rm_rule, &UiReadMarker::SCHEMA);
    assert!(rm_rule.stamp_now_cols.is_empty(), "ui_read_markers has no timestamp column");
    let wc_rule = bundle.table_rules.tables.get("watcher_cursors").expect("watcher_cursors rule");
    assert_table_rule_columns_in_schema(wc_rule, &WatcherCursor::SCHEMA);

    // Unseeded store is a zero-commit no-op.
    let unseeded = in_memory_store();
    assert!(!migrate_legacy_seeded_table_rules(&unseeded).unwrap());
    assert!(unseeded.node_get(POLICY_TABLE_RULES).unwrap().is_none());

    // Customized ui_read_markers rule is never overwritten.
    let custom_body = json!({
        "tables": {
            "ui_read_markers": {
                "allowed_columns": ["id", "principal", "scope_key", "last_read_seq", "custom_col"],
                "stamp_now_cols": ["custom_col"]
            }
        }
    });
    assert!(migrate_legacy_table_rules_body(&custom_body).is_none());

    // 2. Fresh seeded SQLite store accepts exact UI ui_read_markers TablePut, clamps monotonically,
    //    and persists watcher_cursors cleanly.
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let fresh_db = tmp.path().join("fresh.db");
    let seed_fresh = isolated_imp_cmd(&home, &state)
        .args(["state", "--state", fresh_db.to_str().unwrap(), "seed", "--json"])
        .output()
        .expect("seed fresh sqlite db");
    assert!(seed_fresh.status.success(), "{}", String::from_utf8_lossy(&seed_fresh.stderr));
    let fresh = open_sqlite_store_at(&fresh_db, false).await.unwrap();
    let owner = Caller::human("owner").unwrap();
    let scope = "thread:msg-01a2c810-b312-7eff-93e4-997f2706ff77";
    let pk = read_marker_row_pk(DEFAULT_HUMAN_PRINCIPAL, scope);
    tokio::task::spawn_blocking({
        let fresh = fresh.clone();
        let owner = owner.clone();
        let pk = pk.clone();
        move || {
            ensure_read_marker_table(&fresh).unwrap();
            for seq in [10, 5, 25] {
                fresh
                    .commit_as(&owner, &[], &[read_marker_put_op(DEFAULT_HUMAN_PRINCIPAL, scope, seq)])
                    .expect("fresh ui_read_markers TablePut must succeed");
                let got = fresh.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap();
                let expected = if seq == 5 { 10 } else { seq };
                assert_eq!(got.last_read_seq, expected, "monotonic clamp after seq={seq}");
            }
            watcher_cursor_set(&fresh, "lead", 42).expect("fresh watcher_cursor_set must succeed");
            assert_eq!(watcher_cursor_get(&fresh, "lead").unwrap(), Some(42));
        }
    })
    .await
    .unwrap();
    drop(fresh);

    // 3. Pre-existing legacy policy:table_rules reproduces `unknown column 'updated_at_ms'` before
    //    upgrade, stays untouched on read-only SQLite open, then migrates in place on read-write
    //    SQLite reopen WITHOUT re-running `imp state seed`, preserving unrelated overlay rules.
    let legacy_overlay_path = tmp.path().join("legacy_overlay.json");
    let legacy_overlay = json!({
        "policy:table_rules": {
            "tables": {
                "ui_read_markers": {
                    "pk_format": {
                        "kind": "self_length_prefixed",
                        "prefix": "rm:",
                        "principal_col": "principal",
                        "scope_col": "scope",
                        "id_col": "target_id",
                        "max_scope_bytes": 256
                    },
                    "caller_col": "principal",
                    "target_node_checks": [{
                        "col": "target_id",
                        "must_exist": true,
                        "check_scope_acl_read": true,
                        "check_scope_acl_write": false,
                        "required_tags": []
                    }],
                    "non_negative_cols": ["last_seq"],
                    "monotonic_max_cols": ["last_seq"],
                    "stamp_now_cols": ["updated_at_ms"]
                },
                "watcher_cursors": {
                    "pk_format": {
                        "kind": "composite_delimited",
                        "delimiter": ":",
                        "parts": [
                            { "col": "agent", "kind": "caller" },
                            { "col": "channel", "kind": "non_empty" }
                        ]
                    },
                    "caller_col": "agent",
                    "acl_scope_col": {
                        "col": "channel",
                        "strip_prefix": "channel:",
                        "require_read": true,
                        "require_write": false
                    },
                    "non_negative_cols": ["last_seq"],
                    "monotonic_max_cols": ["last_seq"],
                    "stamp_now_cols": ["updated_at_ms"]
                },
                "alpha_custom": { "reject_untrusted_provenance": true }
            }
        }
    });
    fs::write(&legacy_overlay_path, serde_json::to_vec(&legacy_overlay).unwrap()).unwrap();
    let legacy_docs =
        compose_policy_docs(DEFAULT_SEED_PROFILE, std::slice::from_ref(&legacy_overlay_path))
            .unwrap();
    let legacy_mem = in_memory_store();
    seed_policy_docs_into_store(
        &legacy_mem,
        &store_caller(),
        &legacy_docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.into(),
            dry_run: false,
            multi_user: None,
            owner: None,
        },
    )
    .unwrap();
    ensure_read_marker_table(&legacy_mem).unwrap();
    let err = legacy_mem
        .commit_as(&owner, &[], &[read_marker_put_op(DEFAULT_HUMAN_PRINCIPAL, scope, 7)])
        .expect_err("legacy policy must reproduce updated_at_ms failure");
    assert!(
        err.to_string().contains("unknown column 'updated_at_ms' for table 'ui_read_markers'"),
        "unexpected legacy error: {err}"
    );
    let wc_err = watcher_cursor_set(&legacy_mem, "lead", 11)
        .expect_err("legacy watcher_cursors policy must fail");
    assert!(
        wc_err.contains("updated_at_ms") || wc_err.contains("cannot modify row"),
        "unexpected legacy watcher_cursors error: {wc_err}"
    );
    assert!(migrate_legacy_seeded_table_rules(&legacy_mem).unwrap());
    assert!(!migrate_legacy_seeded_table_rules(&legacy_mem).unwrap());

    let legacy_db = tmp.path().join("legacy.db");
    let seed_legacy = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--state",
            legacy_db.to_str().unwrap(),
            "seed",
            "--extra-policy-file",
            legacy_overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("seed legacy sqlite db");
    assert!(seed_legacy.status.success(), "{}", String::from_utf8_lossy(&seed_legacy.stderr));

    let legacy_ro = open_sqlite_store_at(&legacy_db, true).await.unwrap();
    let ver_before = tokio::task::spawn_blocking(move || {
        let node = legacy_ro.node_get(POLICY_TABLE_RULES).unwrap().unwrap();
        assert_eq!(
            node.body["tables"]["ui_read_markers"]["stamp_now_cols"],
            json!(["updated_at_ms"]),
            "read-only open must not mutate legacy policy:table_rules"
        );
        node.version
    })
    .await
    .unwrap();

    let upgraded = open_sqlite_store_at(&legacy_db, false).await.unwrap();
    let ver_after = tokio::task::spawn_blocking(move || {
        let policy_node = upgraded.node_get(POLICY_TABLE_RULES).unwrap().unwrap();
        assert_eq!(policy_node.version, ver_before + 1, "expected single migration commit");
        assert_eq!(
            policy_node.body["tables"]["alpha_custom"]["reject_untrusted_provenance"],
            json!(true),
            "unrelated overlay rule must be preserved"
        );
        assert!(
            policy_node.body["tables"]["ui_read_markers"]["stamp_now_cols"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "migrated ui_read_markers must drop updated_at_ms: {}",
            policy_node.body["tables"]["ui_read_markers"]
        );
        ensure_read_marker_table(&upgraded).unwrap();
        for (seq, expected) in [(15, 15), (3, 15), (30, 30)] {
            upgraded
                .commit_as(&owner, &[], &[read_marker_put_op(DEFAULT_HUMAN_PRINCIPAL, scope, seq)])
                .expect("migrated ui_read_markers TablePut must succeed");
            let got = upgraded.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap();
            assert_eq!(got.last_read_seq, expected);
        }
        watcher_cursor_set(&upgraded, "lead", 77).expect("migrated watcher_cursor_set must succeed");
        assert_eq!(watcher_cursor_get(&upgraded, "lead").unwrap(), Some(77));
        policy_node.version
    })
    .await
    .unwrap();

    // Second read-write reopen is a zero-commit no-op.
    let reopened = open_sqlite_store_at(&legacy_db, false).await.unwrap();
    tokio::task::spawn_blocking(move || {
        assert_eq!(reopened.node_get(POLICY_TABLE_RULES).unwrap().unwrap().version, ver_after);
    })
    .await
    .unwrap();
}
