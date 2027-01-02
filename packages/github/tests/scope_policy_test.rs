//! Behavioral and end-to-end Store `ScopeToken` tests for `packages/github` per-Scope
//! `policy:scope:<scope_id>:github` fail-closed actuator enforcement.
//!
//! Uses only a loopback `axum` test server and in-memory Store backends (zero live network calls).

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use impromptu_core::plugin::{
    EmitMsg, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    AttachedBackend, BridgeStoreBackend, Caller, CommitError, NodePutReq, StoreBackendExt,
    BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ, E_APPROVAL_REQUIRED,
    PERMISSION_DENIED_PREFIX, REDACTED_URI_PASSWORD,
};
use impromptu_core::tool::{ContextToolExt, DoorClass};
use impromptu_core::{Context, Event, Input};
use impromptu_github::{
    github_scope_policy_node_id, issue_node_id, load_github_scope_policy,
    register_github_graph_schemas, run_plugin_io_with_env, upsert_issue_in_store,
    validate_scope_id, EffectiveGithubPolicy, Github, GithubAction, GithubCommitLookupReq,
    GithubEngine, GithubHostCeiling, GithubIssue, GithubIssueCommentReq, GithubIssueCreateReq,
    GithubIssueGetReq, GithubIssueListReq, GithubIssueUpdateReq, GithubPluginConfig,
    GithubRepoConfig, GithubRepoPreviewReq, GithubScopePolicy, GithubScopePolicyError,
    GithubScopePolicyResolver, GithubSyncReq, DEFAULT_SCOPE_ID, GITHUB_SCOPE_POLICY_KEY,
    KIND_GITHUB_ISSUE, METHOD_GITHUB_ISSUE_COMMENT, METHOD_GITHUB_ISSUE_LIST, PLUGIN_NAME,
    RPC_VERSION, TRUSTED_SCOPE_ID, TRUSTED_WRITE_APPROVED,
};
use impromptu_store::{exec_store_bridge_rpc, scope_policy_node_id, MemoryBackend, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct TestGithubState {
    gets: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
    patches: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
    search_if_none_match: Arc<Mutex<Vec<Option<String>>>>,
}

impl TestGithubState {
    fn total(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
            + self.posts.load(Ordering::SeqCst)
            + self.patches.load(Ordering::SeqCst)
    }

    fn record_path(&self, path: String) {
        self.paths.lock().unwrap().push(path);
    }
}

fn issue_json(owner: &str, repo: &str, number: u64, state: &str, title: &str, body: &str) -> Value {
    json!({
        "id": 1000 + number,
        "number": number,
        "state": state,
        "title": title,
        "body": body,
        "user": { "login": "alice" },
        "author_association": "OWNER",
        "labels": [],
        "comments": 0,
        "html_url": format!("https://github.com/{owner}/{repo}/issues/{number}"),
        "created_at": "2026-12-29T00:00:00Z",
        "updated_at": "2026-12-29T00:01:00Z"
    })
}

async fn start_test_github() -> (String, TestGithubState, tokio::task::JoinHandle<()>) {
    let state = TestGithubState::default();
    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}",
            get(
                |State(st): State<TestGithubState>, Path((owner, repo)): Path<(String, String)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}"));
                    Json(json!({
                        "full_name": format!("{owner}/{repo}"),
                        "html_url": format!("https://github.com/{owner}/{repo}"),
                        "description": "Test repo",
                        "default_branch": "main",
                        "stargazers_count": 7,
                        "created_at": "2026-12-01T00:00:00Z",
                        "pushed_at": "2026-12-29T00:00:00Z"
                    }))
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/readme",
            get(
                |State(st): State<TestGithubState>, Path((owner, repo)): Path<(String, String)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}/readme"));
                    (StatusCode::OK, "# README\n")
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues",
            get(
                |State(st): State<TestGithubState>, Path((owner, repo)): Path<(String, String)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}/issues"));
                    Json(json!([issue_json(&owner, &repo, 1, "open", "Issue 1", "Body 1")]))
                },
            )
            .post(
                |State(st): State<TestGithubState>,
                 Path((owner, repo)): Path<(String, String)>,
                 Json(body): Json<Value>| async move {
                    let n = st.posts.fetch_add(1, Ordering::SeqCst) as u64 + 10;
                    st.record_path(format!("POST /repos/{owner}/{repo}/issues"));
                    Json(issue_json(
                        &owner,
                        &repo,
                        n,
                        "open",
                        body["title"].as_str().unwrap_or("Untitled"),
                        body["body"].as_str().unwrap_or(""),
                    ))
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{num}",
            get(
                |State(st): State<TestGithubState>,
                 Path((owner, repo, num)): Path<(String, String, u64)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}/issues/{num}"));
                    Json(issue_json(&owner, &repo, num, "open", "Issue 1", "Body 1"))
                },
            )
            .patch(
                |State(st): State<TestGithubState>,
                 Path((owner, repo, num)): Path<(String, String, u64)>,
                 Json(body): Json<Value>| async move {
                    st.patches.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("PATCH /repos/{owner}/{repo}/issues/{num}"));
                    Json(issue_json(
                        &owner,
                        &repo,
                        num,
                        body["state"].as_str().unwrap_or("open"),
                        body["title"].as_str().unwrap_or("Issue 1"),
                        body["body"].as_str().unwrap_or("Body 1"),
                    ))
                },
            ),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{num}/comments",
            get(
                |State(st): State<TestGithubState>,
                 Path((owner, repo, num)): Path<(String, String, u64)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}/issues/{num}/comments"));
                    Json(json!([]))
                },
            )
            .merge(post(
                |State(st): State<TestGithubState>,
                 Path((owner, repo, num)): Path<(String, String, u64)>,
                 Json(body): Json<Value>| async move {
                    let cid = st.posts.fetch_add(1, Ordering::SeqCst) as u64 + 500;
                    st.record_path(format!("POST /repos/{owner}/{repo}/issues/{num}/comments"));
                    Json(json!({
                        "id": cid,
                        "body": body["body"],
                        "user": { "login": "impromptu-bot" },
                        "author_association": "NONE",
                        "html_url": format!("https://github.com/{owner}/{repo}/issues/{num}#issuecomment-{cid}"),
                        "created_at": "2026-12-29T00:02:00Z",
                        "updated_at": "2026-12-29T00:02:00Z"
                    }))
                },
            )),
        )
        .route(
            "/repos/{owner}/{repo}/commits/{sha}",
            get(
                |State(st): State<TestGithubState>,
                 Path((owner, repo, sha)): Path<(String, String, String)>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    st.record_path(format!("GET /repos/{owner}/{repo}/commits/{sha}"));
                    Json(json!({
                        "sha": sha,
                        "html_url": format!("https://github.com/{owner}/{repo}/commit/{sha}"),
                        "commit": {
                            "message": "feat: test commit",
                            "author": { "name": "Alice", "date": "2026-12-29T00:00:00Z" }
                        },
                        "author": { "login": "alice" }
                    }))
                },
            ),
        )
        .route(
            "/search/repositories",
            get(|State(st): State<TestGithubState>, headers: HeaderMap| async move {
                st.gets.fetch_add(1, Ordering::SeqCst);
                st.record_path("GET /search/repositories".to_string());
                let inm = headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                st.search_if_none_match.lock().unwrap().push(inm);
                let mut resp = Json(json!({
                    "items": [
                        { "full_name": "org/a", "default_branch": "main" },
                        { "full_name": "Org/Secret", "default_branch": "main" },
                        { "full_name": "not-a-valid-slug", "default_branch": "main" }
                    ]
                }))
                .into_response();
                resp.headers_mut()
                    .insert(header::ETAG, HeaderValue::from_static("\"search-etag-1\""));
                resp
            }),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, handle)
}

fn test_cfg(api_base: &str) -> GithubPluginConfig {
    GithubPluginConfig {
        enabled: true,
        api_base: api_base.to_string(),
        bot_login: Some("impromptu-bot".to_string()),
        ..Default::default()
    }
}

fn test_env() -> BTreeMap<String, String> {
    BTreeMap::from([(
        "GITHUB_TOKEN".to_string(),
        "ghp_testtoken12345678901234567890".to_string(),
    )])
}

fn make_clocked_store(initial_ms: i64) -> (Store, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(initial_ms));
    let clock_c = Arc::clone(&clock);
    let backend =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clock_c.load(Ordering::SeqCst))));
    let store = Store::from_backend(backend);
    store.seed_owner("human:alice").unwrap();
    store
        .register_graph_schemas(register_github_graph_schemas)
        .unwrap();
    (store, clock)
}

async fn invoke_plugin_tool(
    ctx: &Context,
    name: &str,
    args: Value,
    call_ctx: Option<Arc<Context>>,
) -> Result<Value, String> {
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
        .clone();
    let mut inp = Input::new(name, Event::new("tool.call", args), 1);
    if let Some(c) = call_ctx {
        inp = inp.with_ctx(c);
    }
    func.invoke(inp, None).await.map(|o| o.value)
}

#[test]
fn scope_id_validation_matches_store_grammar() {
    let len_112 = "a".repeat(112);
    let len_113 = "a".repeat(113);
    let segs_16 = vec!["a"; 16].join("/");
    let segs_17 = vec!["a"; 17].join("/");
    let cases = [
        "default",
        "proj-a",
        "proj-a/sub_1.2",
        "a/b/c",
        ".hidden",
        "0_9",
        len_112.as_str(),
        segs_16.as_str(),
        "",
        " ",
        " proj-a",
        "proj-a ",
        "proj a",
        "Proj-A",
        "proj:a",
        "proj-a:github",
        "/proj-a",
        "proj-a/",
        "proj//a",
        ".",
        "..",
        "proj-a/..",
        "proj-a/./sub",
        "-proj",
        "proj-",
        "proj/-sub",
        "proj/sub-",
        "proj/*",
        "proj\\a",
        "pröj",
        len_113.as_str(),
        segs_17.as_str(),
    ];
    for raw in cases {
        let ours = validate_scope_id(raw);
        let store = impromptu_store::validate_scope_id(raw);
        assert_eq!(
            ours.is_ok(),
            store.is_ok(),
            "scope_id parity mismatch for {raw:?}: ours={ours:?}, store={store:?}"
        );
        match ours {
            Ok(_) => assert_eq!(
                github_scope_policy_node_id(raw).unwrap(),
                scope_policy_node_id(raw, GITHUB_SCOPE_POLICY_KEY).unwrap()
            ),
            Err(err) => assert!(err.to_string().starts_with(PERMISSION_DENIED_PREFIX)),
        }
    }
    assert_eq!(
        github_scope_policy_node_id("proj-a").unwrap(),
        "policy:scope:proj-a:github"
    );
}

#[tokio::test]
async fn malformed_policy_invalid_rules_and_empty_allowlists_fail_closed() {
    let malformed_values = [
        Value::Null,
        json!([]),
        json!("read_only"),
        json!(42),
        json!(true),
        json!({ "unknown_field": true }),
        json!({ "public_safe": false }),
        json!({ "allow_unauthenticated_read": true }),
        json!({ "require_approval_for_one_way": false }),
        json!({ "__proto__": {} }),
        json!({ "denied_repos": null }),
        json!({ "read_only": null }),
        json!({ "read_only": "true" }),
        json!({ "require_approval_for_writes": null }),
        json!({ "allow_merge": "yes" }),
        json!({ "allowed_repos": "org/a" }),
        json!({ "allowed_repos": [null] }),
        json!({ "allowed_repos": [123] }),
        json!({ "allowed_actions": ["bogus"] }),
        json!({ "allowed_actions": [""] }),
        json!({ "allowed_actions": ["github_issue_list"] }),
        json!({ "allowed_actions": [null] }),
    ];
    for val in &malformed_values {
        let err = GithubScopePolicy::from_value(val)
            .expect_err(&format!("expected MalformedPolicy for {val}"));
        assert!(
            matches!(err, GithubScopePolicyError::MalformedPolicy(_)),
            "unexpected error for {val}: {err:?}"
        );
        assert!(err.to_string().starts_with(PERMISSION_DENIED_PREFIX));
    }

    for raw in [
        "",
        "null",
        "[]",
        "  []",
        "[null]",
        "{not json",
        r#"{"read_only": true, "read_only": false}"#,
        r#"{"extra": 1}"#,
    ] {
        let err = GithubScopePolicy::from_json_str(raw)
            .expect_err(&format!("expected MalformedPolicy for {raw:?}"));
        assert!(matches!(err, GithubScopePolicyError::MalformedPolicy(_)));
    }

    let bad_repos = [
        "",
        "   ",
        "owner",
        "owner/",
        "/repo",
        "../foo",
        "foo/..",
        "./foo",
        "foo/.",
        "owner/repo/extra",
        " owner/repo",
        "owner/repo ",
        "owner /repo",
        "owner/ repo",
        "owner/repo\n",
        "\towner/repo",
        "owner/repo\u{00a0}",
        "owner/*",
        "*/*",
        "owner\\repo",
        "owner/repo?x=1",
        "owner/repo#frag",
        "owner/repo%2fbar",
        "owner/répò",
    ];
    for bad in bad_repos {
        for field in ["allowed_repos", "denied_repos"] {
            let val = json!({ field: [bad] });
            let err = GithubScopePolicy::from_value(&val)
                .expect_err(&format!("expected InvalidRule for {field}={bad:?}"));
            assert!(
                matches!(err, GithubScopePolicyError::InvalidRule(_)),
                "unexpected error for {field}={bad:?}: {err:?}"
            );
        }
    }

    // Host config validation also rejects malformed policy and unknown fields.
    assert!(GithubPluginConfig::from_value(&json!({
        "policy": { "allowed_repos": ["../foo"] }
    }))
    .is_err());
    assert!(GithubPluginConfig::from_value(&json!({
        "policy": { "unknown": true }
    }))
    .is_err());
    assert!(GithubPluginConfig::from_value(&json!({ "policy": [] })).is_err());
    assert!(
        GithubScopePolicy::from_json_str("  {\"read_only\": true}\n")
            .unwrap()
            .read_only
    );
    // Default serialized GithubPluginConfig omits `policy` when None.
    let def_json = serde_json::to_value(GithubPluginConfig::default()).unwrap();
    assert!(!def_json.as_object().unwrap().contains_key("policy"));

    // `Some([])` allowlists deny all BEFORE credential resolution or HTTP.
    let (api_base, gh, gh_task) = start_test_github().await;
    let (store, _clock) = make_clocked_store(1_000_000);
    let owner = Caller::human("alice").unwrap();
    store.create_scope(&owner, "proj-a", "human:alice").unwrap();
    let mut cfg = test_cfg(&api_base);
    cfg.token_env = "NONEXISTENT_GITHUB_SCOPE_TEST_TOKEN".to_string();
    let eng = GithubEngine::new(
        cfg,
        Some(store.as_hooked_backend()),
        Caller::agent("worker").unwrap(),
        BTreeMap::new(),
    )
    .with_scope_id("proj-a");

    for body in [
        json!({ "allowed_repos": [] }),
        json!({ "allowed_actions": [] }),
        json!({ "allowed_repos": [" org/a "] }),
        json!({ "unknown": 1 }),
        Value::Null,
    ] {
        store
            .put_scope_policy(&owner, "proj-a", GITHUB_SCOPE_POLICY_KEY, body.clone())
            .unwrap();
        let err = eng
            .issue_list(GithubIssueListReq {
                repo: Some("org/a".into()),
                ..Default::default()
            })
            .await
            .expect_err(&format!("must fail closed for {body}"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX),
            "expected policy denial before missing-token error for {body}, got: {err}"
        );
        assert!(!err.contains("missing GitHub token"), "{err}");
    }
    assert_eq!(gh.total(), 0);
    gh_task.abort();
}

#[test]
fn strict_no_widening_intersection_and_case_canonicalization() {
    let org_a = impromptu_github::RepoSlug::parse("org/a").unwrap();
    let org_a_upper = impromptu_github::RepoSlug::parse("ORG/A").unwrap();
    let org_b = impromptu_github::RepoSlug::parse("org/b").unwrap();
    let org_b_upper = impromptu_github::RepoSlug::parse("ORG/B").unwrap();

    // Default host ceiling blocks PR create & merge even if Scope sets them to true.
    let wide_scope = GithubScopePolicy {
        allowed_repos: Some(vec!["org/a".into(), "org/b".into()]),
        allow_create_issue: Some(true),
        allow_comment: Some(true),
        allow_update_issue: Some(true),
        allow_close: Some(true),
        allow_create_pr: Some(true),
        allow_merge: Some(true),
        require_approval_for_writes: false,
        ..Default::default()
    };
    let eff_default = wide_scope
        .intersect("proj-a", &GithubHostCeiling::default())
        .unwrap();
    assert!(!eff_default.allow_merge);
    assert!(!eff_default.allow_create_pr);
    assert!(eff_default
        .check_action(GithubAction::Merge, Some(&org_a), true)
        .is_err());
    assert!(eff_default
        .check_action(GithubAction::CreatePr, Some(&org_a), true)
        .is_err());
    assert_eq!(
        eff_default.effective_door(GithubAction::IssueCreate),
        DoorClass::OneWay
    );

    // Explicit host restrictions cannot be widened by Scope policy.
    let strict_host = GithubHostCeiling {
        allowed_repos: Some(vec!["Org/A".into()]),
        allow_merge: false,
        allow_create_pr: false,
        allow_close: false,
        allow_comment: false,
        require_approval_for_one_way: true,
        ..Default::default()
    };
    let eff = wide_scope.intersect("proj-a", &strict_host).unwrap();
    assert!(eff
        .check_action(GithubAction::IssueList, Some(&org_a), false)
        .is_ok());
    assert!(eff
        .check_action(GithubAction::IssueList, Some(&org_a_upper), false)
        .is_ok());
    assert!(matches!(
        eff.check_action(GithubAction::IssueList, Some(&org_b), false),
        Err(GithubScopePolicyError::RepoDenied { .. })
    ));
    assert!(matches!(
        eff.check_action(GithubAction::IssueList, Some(&org_b_upper), false),
        Err(GithubScopePolicyError::RepoDenied { .. })
    ));
    for blocked in [
        GithubAction::Merge,
        GithubAction::CreatePr,
        GithubAction::IssueClose,
        GithubAction::IssueComment,
    ] {
        assert!(
            matches!(
                eff.check_action(blocked, Some(&org_a), true),
                Err(GithubScopePolicyError::ActionDenied { .. })
            ),
            "{blocked} must stay denied even with write_approved=true"
        );
    }
    // One-way approval gate stays enforced even though scope set require_approval_for_writes=false.
    let appr_err = eff
        .check_action(GithubAction::IssueCreate, Some(&org_a), false)
        .unwrap_err();
    assert!(matches!(
        appr_err,
        GithubScopePolicyError::ApprovalRequired { .. }
    ));
    assert!(appr_err.to_string().contains(E_APPROVAL_REQUIRED));
    assert!(eff
        .check_action(GithubAction::IssueCreate, Some(&org_a), true)
        .is_ok());
    assert!(eff
        .check_action(GithubAction::IssueUpdate, Some(&org_a), false)
        .is_ok());

    // Host allowing merge can still be tightened by Scope `allow_merge: Some(false)`.
    let merge_host = GithubHostCeiling {
        allow_merge: true,
        allow_create_pr: true,
        require_approval_for_writes: true,
        ..Default::default()
    };
    let no_merge_scope = GithubScopePolicy {
        allow_merge: Some(false),
        allow_create_issue: Some(false),
        require_approval_for_writes: false,
        ..Default::default()
    };
    let eff_merge = no_merge_scope.intersect("proj-a", &merge_host).unwrap();
    assert!(!eff_merge.allow_merge);
    assert!(!eff_merge.allow_create_issue);
    assert!(matches!(
        eff_merge.check_action(GithubAction::IssueCreate, Some(&org_a), true),
        Err(GithubScopePolicyError::ActionDenied { .. })
    ));
    assert!(eff_merge.allow_create_pr);
    assert!(eff_merge.require_approval_for_writes);
    assert!(eff_merge.require_approval_for_one_way);
    assert_eq!(
        eff_merge.effective_door(GithubAction::IssueComment),
        DoorClass::OneWay
    );
    assert_eq!(
        eff_merge.effective_door(GithubAction::IssueList),
        DoorClass::Read
    );

    // Host allows [org/a, org/b]; Scope narrows to [org/a] + read_only (wins over allow_comment=true).
    let two_repo_host = GithubHostCeiling {
        allowed_repos: Some(vec!["org/a".into(), "org/b".into()]),
        ..Default::default()
    };
    let ro_scope = GithubScopePolicy {
        allowed_repos: Some(vec!["org/a".into()]),
        read_only: true,
        allow_comment: Some(true),
        ..Default::default()
    };
    let eff_ro = ro_scope.intersect("proj-a", &two_repo_host).unwrap();
    assert!(eff_ro
        .check_action(GithubAction::IssueGet, Some(&org_a), false)
        .is_ok());
    assert!(eff_ro
        .check_action(GithubAction::IssueGet, Some(&org_b), false)
        .is_err());
    for write in [
        GithubAction::IssueCreate,
        GithubAction::IssueComment,
        GithubAction::IssueUpdate,
        GithubAction::IssueClose,
    ] {
        assert!(eff_ro.check_action(write, Some(&org_a), true).is_err());
    }

    // Disjoint allowlists yield Some(empty) (deny-all), never None (allow-all).
    let disjoint_host = GithubHostCeiling {
        allowed_repos: Some(vec!["org/a".into()]),
        allowed_actions: Some(vec![GithubAction::IssueList]),
        ..Default::default()
    };
    let disjoint_scope = GithubScopePolicy {
        allowed_repos: Some(vec!["org/b".into()]),
        allowed_actions: Some(vec![GithubAction::IssueGet]),
        ..Default::default()
    };
    let eff_disjoint = disjoint_scope.intersect("proj-a", &disjoint_host).unwrap();
    assert_eq!(eff_disjoint.allowed_repos(), Some(&BTreeSet::new()));
    assert_eq!(eff_disjoint.allowed_actions(), Some(&BTreeSet::new()));
    assert!(eff_disjoint
        .check_action(GithubAction::IssueList, None, false)
        .is_err());

    // Case-insensitive deny-wins (no "Owner/Repo" vs "owner/repo" bypass).
    let mixed = impromptu_github::RepoSlug::parse("Owner/Repo").unwrap();
    let lower = impromptu_github::RepoSlug::parse("owner/repo").unwrap();
    let deny_lower = GithubScopePolicy {
        denied_repos: vec!["owner/repo".into()],
        ..Default::default()
    }
    .intersect("proj-a", &GithubHostCeiling::default())
    .unwrap();
    assert!(!deny_lower.allows_repo(&mixed));
    assert!(!deny_lower.allows_repo(&lower));

    let deny_mixed_overrides_allow = GithubScopePolicy {
        allowed_repos: Some(vec!["owner/repo".into()]),
        denied_repos: vec!["Owner/Repo".into()],
        ..Default::default()
    }
    .intersect("proj-a", &GithubHostCeiling::default())
    .unwrap();
    assert_eq!(
        deny_mixed_overrides_allow.allowed_repos(),
        Some(&BTreeSet::new())
    );
    assert!(!deny_mixed_overrides_allow.allows_repo(&lower));
    assert!(!deny_mixed_overrides_allow.allows_repo(&mixed));

    // Host ceiling intersection is deny-wins.
    let combined = strict_host.intersect(&two_repo_host).unwrap();
    assert_eq!(combined.allowed_repos, Some(vec!["org/a".to_string()]));
    assert!(!combined.allow_close);
    assert!(!combined.allow_comment);
    assert!(combined.require_approval_for_one_way);
    assert_eq!(
        EffectiveGithubPolicy::from_host(DEFAULT_SCOPE_ID, &combined)
            .unwrap()
            .scope_id(),
        DEFAULT_SCOPE_ID
    );
}

#[tokio::test]
async fn unscoped_absent_deleted_default_and_missing_store_behavior() {
    let (api_base, gh, gh_task) = start_test_github().await;
    let cfg = test_cfg(&api_base);
    let env = test_env();

    // 1. Unscoped (no Store, no scope_id) works identically.
    let unscoped = GithubEngine::new(cfg.clone(), None, Caller::agent("w").unwrap(), env.clone());
    let list = unscoped
        .issue_list(GithubIssueListReq {
            repo: Some("org/a".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(list.issues.len(), 1);
    let created = unscoped
        .issue_create(GithubIssueCreateReq {
            repo: Some("org/a".into()),
            title: "Hello".into(),
            body: "World".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(created.created);

    // 2. Explicit scope_id (including "default") without a Store fails closed with MissingStore.
    let before = gh.total();
    for sid in ["proj-a", "default"] {
        let eng = unscoped.clone().with_scope_id(sid);
        assert!(matches!(
            eng.resolve_effective_policy().await,
            Err(GithubScopePolicyError::MissingStore { .. })
        ));
        let err = eng
            .issue_list(GithubIssueListReq {
                repo: Some("org/a".into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
    assert_eq!(gh.total(), before);

    // 3. Resolver & in-proc plugin validate trusted["scope_id"] BEFORE checking Store presence.
    let plugin = Github::new(cfg.clone(), None, Caller::agent("w").unwrap(), env.clone()).unwrap();
    let mut ctx = Context::new();
    ctx.install(&plugin).unwrap();

    for (val, expect_missing) in [
        (json!("proj-a"), true),
        (json!("default"), true),
        (json!(123), false),
        (json!("BAD:ID"), false),
        (json!(""), false),
    ] {
        let mut call_ctx = Context::default();
        call_ctx.set_trusted(TRUSTED_SCOPE_ID, val.clone());
        let res_err = GithubScopePolicyResolver::default()
            .resolve_target(None, Some(&call_ctx))
            .err();
        if expect_missing {
            assert!(
                matches!(res_err, Some(GithubScopePolicyError::MissingStore { .. })),
                "{val}: {res_err:?}"
            );
        } else {
            assert!(
                matches!(res_err, Some(GithubScopePolicyError::InvalidScopeId(_))),
                "{val}: {res_err:?}"
            );
        }
        let err = invoke_plugin_tool(
            &ctx,
            "github_issue_list",
            json!({ "repo": "org/a" }),
            Some(Arc::new(call_ctx)),
        )
        .await
        .expect_err(&format!("must fail closed for trusted scope_id={val}"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
    assert_eq!(gh.total(), before);

    // Invalid configured scope_id still fails closed even when trusted["scope_id"] is valid.
    let mut valid_call_ctx = Context::default();
    valid_call_ctx.set_trusted(TRUSTED_SCOPE_ID, json!("proj-a"));
    assert!(matches!(
        GithubScopePolicyResolver::default()
            .with_scope_id("BAD:ID")
            .resolve_target(None, Some(&valid_call_ctx)),
        Err(GithubScopePolicyError::InvalidScopeId(_))
    ));

    // trusted["scope_id"] = null is treated as unset (unscoped parity).
    let mut null_ctx = Context::default();
    null_ctx.set_trusted(TRUSTED_SCOPE_ID, Value::Null);
    invoke_plugin_tool(
        &ctx,
        "github_issue_list",
        json!({ "repo": "org/a" }),
        Some(Arc::new(null_ctx)),
    )
    .await
    .unwrap();

    // 4. AttachedBackend on ctx enforces policy without turning a storeless plugin into a writer.
    let (store, _clock) = make_clocked_store(1_000_000);
    let owner = Caller::human("alice").unwrap();
    store.create_scope(&owner, "proj-a", "human:alice").unwrap();
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"] }),
        )
        .unwrap();
    let mut att_ctx = Context::default();
    att_ctx.set_trusted(TRUSTED_SCOPE_ID, json!("proj-a"));
    att_ctx.extensions.insert(AttachedBackend::new(
        "primary",
        store.as_hooked_backend(),
        true,
    ));
    let att_ctx = Arc::new(att_ctx);
    let before_deny = gh.total();
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_list",
        json!({ "repo": "org/b" }),
        Some(Arc::clone(&att_ctx)),
    )
    .await
    .unwrap_err()
    .starts_with(PERMISSION_DENIED_PREFIX));
    assert_eq!(gh.total(), before_deny);
    let created_val = invoke_plugin_tool(
        &ctx,
        "github_issue_create",
        json!({ "repo": "org/a", "title": "No persist", "body": "ok" }),
        Some(Arc::clone(&att_ctx)),
    )
    .await
    .unwrap();
    let num = created_val["issue"]["issue_number"].as_u64().unwrap();
    let slug_a = impromptu_github::RepoSlug::parse("org/a").unwrap();
    assert!(store
        .node_get(&issue_node_id(&slug_a, num))
        .unwrap()
        .is_none());
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_list",
        json!({ "repo": "org/a", "from_store": true }),
        Some(att_ctx),
    )
    .await
    .unwrap_err()
    .contains("github store not configured"));

    // 5. Store attached without explicit scope_id defaults to `policy:scope:default:github`.
    let def_eng = GithubEngine::new(
        cfg,
        Some(store.as_hooked_backend()),
        Caller::agent("w").unwrap(),
        env,
    );
    assert!(
        load_github_scope_policy(store.as_hooked_backend().as_ref(), DEFAULT_SCOPE_ID)
            .unwrap()
            .is_none()
    );
    def_eng
        .issue_list(GithubIssueListReq {
            repo: Some("org/b".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .create_scope(&owner, DEFAULT_SCOPE_ID, "human:alice")
        .unwrap();
    store
        .put_scope_policy(
            &owner,
            DEFAULT_SCOPE_ID,
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "denied_repos": ["org/b"] }),
        )
        .unwrap();
    assert!(def_eng
        .issue_list(GithubIssueListReq {
            repo: Some("Org/B".into()),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .starts_with(PERMISSION_DENIED_PREFIX));
    assert!(store
        .delete_scope_policy(&owner, DEFAULT_SCOPE_ID, GITHUB_SCOPE_POLICY_KEY)
        .unwrap());
    def_eng
        .issue_list(GithubIssueListReq {
            repo: Some("org/b".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    // 6. Store read errors fail closed and redact URI passwords.
    let failing = BridgeStoreBackend::new(Arc::new(|_, _| {
        Err(RpcError::new(
            RpcErrorCode::InternalError,
            "dial failed for postgres://alice:s3cr3t@db.example/app",
        ))
    }));
    let err = load_github_scope_policy(&failing, "proj-a").unwrap_err();
    assert!(matches!(err, GithubScopePolicyError::StoreRead { .. }));
    let msg = err.to_string();
    assert!(msg.starts_with(PERMISSION_DENIED_PREFIX), "{msg}");
    assert!(!msg.contains("s3cr3t"), "{msg}");
    assert!(msg.contains(REDACTED_URI_PASSWORD), "{msg}");

    gh_task.abort();
}

#[tokio::test]
async fn all_tools_issue_update_approval_wildcard_search_and_sync_enforced() {
    let (api_base, gh, gh_task) = start_test_github().await;
    let (store, _clock) = make_clocked_store(1_000_000);
    let owner = Caller::human("alice").unwrap();
    store.create_scope(&owner, "proj-a", "human:alice").unwrap();

    let mut cfg = test_cfg(&api_base);
    cfg.allowed_issue_labels = vec!["bug".into()];
    cfg.repos = vec![
        GithubRepoConfig::new("org/a"),
        GithubRepoConfig::new("org/b"),
    ];
    let env = test_env();

    // In-proc Github plugin with preconfigured Store: REST reads (from_store=false, commit_lookup,
    // repo_preview) MUST consult policy:scope:proj-a:github via StoreNeed::OptionalRead.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"], "allow_close": false }),
        )
        .unwrap();
    let plugin = Github::new(
        cfg.clone(),
        Some(store.as_hooked_backend()),
        Caller::agent("worker").unwrap(),
        env.clone(),
    )
    .unwrap()
    .with_scope_id("proj-a");
    let mut ctx = Context::new();
    ctx.install(&plugin).unwrap();

    for (tool, args) in [
        ("github_issue_list", json!({ "repo": "org/b" })),
        (
            "github_issue_get",
            json!({ "repo": "org/b", "issue_number": 1, "include_comments": false }),
        ),
        (
            "github_commit_lookup",
            json!({ "repo": "org/b", "sha": "abc123", "check_landed": false }),
        ),
        ("github_repo_preview", json!({ "repo": "org/b" })),
        ("github_repo_preview", json!({ "search_query": "org/a" })),
        (
            "github_issue_create",
            json!({ "repo": "org/b", "title": "t", "body": "b" }),
        ),
        (
            "github_issue_comment",
            json!({ "repo": "org/b", "issue_number": 1, "body": "b" }),
        ),
        (
            "github_issue_update",
            json!({ "repo": "org/b", "issue_number": 1, "title": "t" }),
        ),
    ] {
        let err = invoke_plugin_tool(&ctx, tool, args, None)
            .await
            .expect_err(&format!("{tool} must be denied on org/b or search"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{tool}: {err}");
    }
    assert_eq!(gh.total(), 0);

    // Allowed reads on org/a succeed across all four read tools.
    invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/a" }), None)
        .await
        .unwrap();
    invoke_plugin_tool(
        &ctx,
        "github_issue_get",
        json!({ "repo": "org/a", "issue_number": 1, "include_comments": false }),
        None,
    )
    .await
    .unwrap();
    invoke_plugin_tool(
        &ctx,
        "github_commit_lookup",
        json!({ "repo": "org/a", "sha": "abc123", "check_landed": false }),
        None,
    )
    .await
    .unwrap();
    invoke_plugin_tool(
        &ctx,
        "github_repo_preview",
        json!({ "repo": "org/a" }),
        None,
    )
    .await
    .unwrap();

    // issue_update close semantics under allow_close: false.
    let eng = plugin.engine().clone();
    eng.issue_update(GithubIssueUpdateReq {
        repo: Some("org/a".into()),
        issue_number: 1,
        title: Some("Renamed".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    let before_close = gh.total();
    for req in [
        GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some("closed".into()),
            ..Default::default()
        },
        GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some(" CLOSED ".into()),
            ..Default::default()
        },
        GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state_reason: Some("completed".into()),
            ..Default::default()
        },
        GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state_reason: Some("not_planned".into()),
            ..Default::default()
        },
        GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some("closed".into()),
            title: Some("Also rename".into()),
            ..Default::default()
        },
    ] {
        let err = eng.issue_update(req).await.unwrap_err();
        assert!(err.contains("allow_close is false"), "{err}");
    }
    assert_eq!(gh.total(), before_close);

    // allow_update_issue: false blocks both title edit and close.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"], "allow_update_issue": false }),
        )
        .unwrap();
    assert!(eng
        .issue_update(GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some("closed".into()),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .contains("allow_update_issue is false"));
    assert_eq!(gh.total(), before_close);

    // allowed_actions: ["issue_close"] allows pure close, blocks close+title.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"], "allowed_actions": ["issue_close"] }),
        )
        .unwrap();
    assert!(eng
        .issue_update(GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some("closed".into()),
            title: Some("sneaky".into()),
            ..Default::default()
        })
        .await
        .is_err());
    assert_eq!(gh.total(), before_close);
    eng.issue_update(GithubIssueUpdateReq {
        repo: Some("org/a".into()),
        issue_number: 1,
        state: Some("closed".into()),
        state_reason: Some("completed".into()),
        ..Default::default()
    })
    .await
    .unwrap();

    // allowed_actions: ["issue_update"] allows reopen, blocks close.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"], "allowed_actions": ["issue_update"] }),
        )
        .unwrap();
    eng.issue_update(GithubIssueUpdateReq {
        repo: Some("org/a".into()),
        issue_number: 1,
        state: Some("open".into()),
        state_reason: Some("reopened".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(eng
        .issue_update(GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            state: Some("closed".into()),
            ..Default::default()
        })
        .await
        .is_err());

    // require_approval_for_writes: hard deny wins over ApprovalRequired; approval is strictly
    // per-call from trusted context (never tool args); public_safe & allowed_issue_labels stay on.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({
                "allowed_repos": ["org/a"],
                "allow_close": false,
                "require_approval_for_writes": true
            }),
        )
        .unwrap();
    let before_appr = gh.total();
    let combined_err = eng
        .issue_update(GithubIssueUpdateReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            title: Some("Edit".into()),
            state: Some("closed".into()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        combined_err.contains("allow_close is false"),
        "{combined_err}"
    );
    assert!(
        !combined_err.contains(E_APPROVAL_REQUIRED),
        "{combined_err}"
    );

    let unapproved_err = invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "hi" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        unapproved_err.contains(E_APPROVAL_REQUIRED),
        "{unapproved_err}"
    );

    // Forged approval in tool args is rejected by deny_unknown_fields.
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "hi", "github_write_approved": true }),
        None,
    )
    .await
    .is_err());
    // Non-boolean trusted approval is rejected fail-closed.
    for bad in [json!("true"), json!(1), json!({})] {
        let mut bad_ctx = Context::default();
        bad_ctx.set_trusted(TRUSTED_WRITE_APPROVED, bad);
        let err = invoke_plugin_tool(
            &ctx,
            "github_issue_comment",
            json!({ "repo": "org/a", "issue_number": 1, "body": "hi" }),
            Some(Arc::new(bad_ctx)),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
    assert_eq!(gh.total(), before_appr);

    let mut approved_ctx = Context::default();
    approved_ctx.set_trusted(TRUSTED_WRITE_APPROVED, json!(true));
    let approved_ctx = Arc::new(approved_ctx);
    // Host allowed_issue_labels and public_safe remain enforced even with approval.
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_create",
        json!({ "repo": "org/a", "title": "Clean", "body": "ok", "labels": ["wontfix"] }),
        Some(Arc::clone(&approved_ctx)),
    )
    .await
    .unwrap_err()
    .contains("allowed_issue_labels"));
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "see host.corp for details" }),
        Some(Arc::clone(&approved_ctx)),
    )
    .await
    .unwrap_err()
    .contains("public_safe"));
    assert_eq!(gh.total(), before_appr);

    // Approved call succeeds once; subsequent call without approval fails closed again.
    invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "approved note" }),
        Some(approved_ctx),
    )
    .await
    .unwrap();
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "second note" }),
        None,
    )
    .await
    .unwrap_err()
    .contains(E_APPROVAL_REQUIRED));

    // Wildcard issue_list(from_store=true, repo=None): tag pushdown prevents limit starvation and
    // post-filtering drops mismatched/malformed full_repo bodies.
    let hooked = store.as_hooked_backend();
    let cfg_b = cfg.resolve_repo(Some("org/b")).unwrap();
    for n in 1..=5 {
        let iss: GithubIssue =
            serde_json::from_value(issue_json("org", "b", n, "open", "Secret B", "nope")).unwrap();
        upsert_issue_in_store(hooked.as_ref(), &owner, &cfg_b, &iss).unwrap();
    }
    let wild_one = eng
        .issue_list(GithubIssueListReq {
            from_store: true,
            limit: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wild_one.issues.len(), 1);
    assert_eq!(wild_one.issues[0].repo, "org/a");
    hooked
        .node_put(
            &owner,
            NodePutReq {
                id: Some("gh:issue:org:a:999".into()),
                tags: vec![
                    KIND_GITHUB_ISSUE.into(),
                    "repo:org/a".into(),
                    "state:open".into(),
                ],
                body: json!({ "full_repo": "org/b", "issue_number": 999, "title": "spoofed" }),
                expected_version: None,
            },
        )
        .unwrap();
    let wild = eng
        .issue_list(GithubIssueListReq {
            from_store: true,
            limit: Some(10),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(wild.issues.len(), 1);
    assert_eq!(wild.issues[0].repo, "org/a");
    assert_eq!(wild.issues[0].issue_number, 1);
    assert!(eng
        .issue_get(GithubIssueGetReq {
            repo: Some("Org/B".into()),
            issue_number: 1,
            from_store: true,
            include_comments: false,
        })
        .await
        .unwrap_err()
        .starts_with(PERMISSION_DENIED_PREFIX));

    // sync_repos: explicit org/b denied; multi-repo syncs org/a and skips org/b with 0 HTTP calls.
    let before_sync = gh.total();
    assert!(eng
        .sync_repos(GithubSyncReq {
            repo: Some("org/b".into()),
            force: true,
        })
        .await
        .unwrap_err()
        .starts_with(PERMISSION_DENIED_PREFIX));
    assert_eq!(gh.total(), before_sync);
    let sync_resp = eng
        .sync_repos(GithubSyncReq {
            repo: None,
            force: true,
        })
        .await
        .unwrap();
    assert_eq!(sync_resp.reports.len(), 2);
    assert_eq!(sync_resp.reports[0].repo, "org/a");
    assert!(sync_resp.reports[0].error.is_none());
    assert_eq!(sync_resp.reports[1].repo, "org/b");
    assert!(sync_resp.reports[1]
        .error
        .as_deref()
        .unwrap()
        .starts_with(PERMISSION_DENIED_PREFIX));
    assert!(
        !gh.paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.to_ascii_lowercase().contains("/repos/org/b")),
        "org/b must never receive an HTTP request"
    );

    // repo_preview(search_query) with denied_repos (no allowed_repos) filters denied & malformed
    // slugs and suppresses both upstream If-None-Match and response ETag.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "denied_repos": ["org/secret"] }),
        )
        .unwrap();
    let preview = eng
        .repo_preview(GithubRepoPreviewReq {
            search_query: Some("agent".into()),
            etag: Some("\"search-etag-1\"".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(preview.etag, None);
    assert_eq!(
        preview
            .repos
            .iter()
            .map(|r| r.repo.as_str())
            .collect::<Vec<_>>(),
        vec!["org/a"]
    );
    assert_eq!(*gh.search_if_none_match.lock().unwrap(), vec![None]);

    // allowed_actions omitting `sync` denies sync_repos.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"], "allowed_actions": ["issue_list"] }),
        )
        .unwrap();
    let before_no_sync = gh.total();
    assert!(eng
        .sync_repos(GithubSyncReq {
            repo: Some("org/a".into()),
            force: true,
        })
        .await
        .unwrap_err()
        .contains("not in allowed_actions"));
    assert_eq!(gh.total(), before_no_sync);

    // allowed_repos: [] denies wildcard from_store list and sync_repos.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": [] }),
        )
        .unwrap();
    assert!(eng
        .issue_list(GithubIssueListReq {
            from_store: true,
            ..Default::default()
        })
        .await
        .is_err());
    assert!(eng
        .sync_repos(GithubSyncReq {
            repo: None,
            force: true,
        })
        .await
        .is_err());

    gh_task.abort();
}

#[tokio::test]
async fn e2e_memory_backend_scope_token_owner_policy_epoch_bump_and_expiry() {
    let (api_base, gh, gh_task) = start_test_github().await;
    let (store, clock) = make_clocked_store(1_000_000);
    let secret = [0x42u8; 32];
    let owner = Caller::human("alice").unwrap();
    let worker = Caller::agent("worker-1").unwrap();

    // (a) Owner creates scope `proj-a` and writes `policy:scope:proj-a:github`.
    let desc = store.create_scope(&owner, "proj-a", "human:alice").unwrap();
    assert_eq!(desc.epoch, 1);
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({
                "allowed_repos": ["org/a"],
                "read_only": true,
                "allow_merge": true
            }),
        )
        .unwrap();

    // (b) Non-owner agent binds a real ScopeToken for `proj-a` (read + write).
    let scopes = BTreeSet::from(["proj-a".to_string()]);
    let token = store
        .mint_scope_token(
            &secret,
            "agent:worker-1",
            scopes.clone(),
            scopes.clone(),
            2_000_000,
        )
        .unwrap();
    let scoped_store = store.clone().with_scope_token(&secret, &token).unwrap();

    // Agent CANNOT overwrite, delete, or bump epoch on `policy:scope:proj-a:github`.
    assert!(matches!(
        scoped_store.put_scope_policy(
            &worker,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "read_only": false }),
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        scoped_store.delete_scope_policy(&worker, "proj-a", GITHUB_SCOPE_POLICY_KEY),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        scoped_store.bump_scope_epoch(&worker, "proj-a"),
        Err(CommitError::PermissionDenied(_))
    ));
    let raw_put_err = scoped_store
        .as_hooked_backend()
        .node_put(
            &worker,
            NodePutReq {
                id: Some("policy:scope:proj-a:github".into()),
                tags: vec!["policy".into(), "scope_id:proj-a".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(
        raw_put_err.starts_with(PERMISSION_DENIED_PREFIX),
        "{raw_put_err}"
    );

    // Host config ceiling restricts repos to ["org/a"] and blocks merge.
    let mut cfg = test_cfg(&api_base);
    cfg.policy = Some(GithubHostCeiling {
        allowed_repos: Some(vec!["org/a".into()]),
        allow_merge: false,
        ..Default::default()
    });
    let plugin = Github::new(
        cfg.clone(),
        Some(scoped_store.as_hooked_backend()),
        worker.clone(),
        test_env(),
    )
    .unwrap()
    .with_scope_id("proj-a");
    let mut ctx = Context::new();
    ctx.install(&plugin).unwrap();
    let eng = plugin.engine().clone();

    // Agent can read org/a, cannot read org/b, and cannot write org/a.
    let listed = invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/a" }), None)
        .await
        .unwrap();
    assert_eq!(listed["issues"].as_array().unwrap().len(), 1);
    let before = gh.total();
    for (tool, args) in [
        ("github_issue_list", json!({ "repo": "org/b" })),
        ("github_issue_list", json!({ "repo": "ORG/B" })),
        (
            "github_issue_create",
            json!({ "repo": "org/a", "title": "t", "body": "b" }),
        ),
        (
            "github_issue_comment",
            json!({ "repo": "org/a", "issue_number": 1, "body": "b" }),
        ),
        (
            "github_issue_update",
            json!({ "repo": "org/a", "issue_number": 1, "title": "t" }),
        ),
    ] {
        let err = invoke_plugin_tool(&ctx, tool, args, None)
            .await
            .unwrap_err();
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{tool}: {err}");
    }
    assert_eq!(gh.total(), before);

    // (d) Live owner update allows commenting on org/a and tries to widen to org/b + merge;
    //     host ceiling still blocks org/b and merge, and scope still blocks close.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({
                "allowed_repos": ["org/a", "org/b"],
                "read_only": false,
                "allow_comment": true,
                "allow_close": false,
                "allow_merge": true
            }),
        )
        .unwrap();
    let eff = eng.resolve_effective_policy().await.unwrap();
    assert!(!eff.allow_merge);
    assert!(eff
        .check_action(
            GithubAction::Merge,
            Some(&impromptu_github::RepoSlug::parse("org/a").unwrap()),
            true,
        )
        .is_err());
    let comment_out = invoke_plugin_tool(
        &ctx,
        "github_issue_comment",
        json!({ "repo": "org/a", "issue_number": 1, "body": "scoped comment" }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(comment_out["repo"], "org/a");
    let before_widen = gh.total();
    assert!(
        invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/b" }), None)
            .await
            .is_err()
    );
    assert!(invoke_plugin_tool(
        &ctx,
        "github_issue_update",
        json!({ "repo": "org/a", "issue_number": 1, "state": "closed" }),
        None,
    )
    .await
    .is_err());
    assert_eq!(gh.total(), before_widen);

    // (c) Malformed policy JSON written to the Store immediately fails closed.
    for bad in [json!({ "bogus": 1 }), Value::Null] {
        store
            .put_scope_policy(&owner, "proj-a", GITHUB_SCOPE_POLICY_KEY, bad)
            .unwrap();
        let err = invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/a" }), None)
            .await
            .unwrap_err();
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
    assert_eq!(gh.total(), before_widen);

    // Restore valid policy, confirm allowed again.
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "allowed_repos": ["org/a"] }),
        )
        .unwrap();
    eng.issue_list(GithubIssueListReq {
        repo: Some("org/a".into()),
        ..Default::default()
    })
    .await
    .unwrap();

    // (e) Bumping `proj-a` epoch immediately blocks every GitHub action fail-closed.
    let bumped = store.bump_scope_epoch(&owner, "proj-a").unwrap();
    assert_eq!(bumped.epoch, 2);
    let before_bump = gh.total();
    assert!(matches!(
        eng.resolve_effective_policy().await,
        Err(GithubScopePolicyError::StoreRead { .. })
    ));
    assert!(
        invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/a" }), None)
            .await
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX)
    );
    assert!(eng
        .issue_list(GithubIssueListReq {
            repo: Some("org/a".into()),
            from_store: true,
            ..Default::default()
        })
        .await
        .is_err());
    assert!(eng
        .commit_lookup(GithubCommitLookupReq {
            repo: Some("org/a".into()),
            sha: "abc123".into(),
            check_landed: false,
            ..Default::default()
        })
        .await
        .is_err());
    assert!(eng
        .repo_preview(GithubRepoPreviewReq {
            repo: Some("org/a".into()),
            ..Default::default()
        })
        .await
        .is_err());
    assert!(eng
        .issue_comment(GithubIssueCommentReq {
            repo: Some("org/a".into()),
            issue_number: 1,
            body: "should fail".into(),
            ..Default::default()
        })
        .await
        .is_err());
    assert!(eng
        .sync_repos(GithubSyncReq {
            repo: Some("org/a".into()),
            force: true,
        })
        .await
        .is_err());
    // Even if the owner deletes the policy node, the revoked-epoch token still fails closed.
    store
        .delete_scope_policy(&owner, "proj-a", GITHUB_SCOPE_POLICY_KEY)
        .unwrap();
    assert!(
        invoke_plugin_tool(&ctx, "github_issue_list", json!({ "repo": "org/a" }), None)
            .await
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX)
    );
    assert_eq!(gh.total(), before_bump);

    // Fresh epoch-2 token works until expiry, then fails closed immediately.
    let token_v2 = store
        .mint_scope_token(&secret, "agent:worker-1", scopes.clone(), scopes, 1_500_000)
        .unwrap();
    let scoped_v2 = store.clone().with_scope_token(&secret, &token_v2).unwrap();
    let eng_v2 = GithubEngine::new(cfg, Some(scoped_v2.as_hooked_backend()), worker, test_env())
        .with_scope_id("proj-a");
    eng_v2
        .issue_list(GithubIssueListReq {
            repo: Some("org/a".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let before_exp = gh.total();
    clock.store(1_500_001, Ordering::SeqCst);
    assert!(eng_v2
        .issue_list(GithubIssueListReq {
            repo: Some("org/a".into()),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .starts_with(PERMISSION_DENIED_PREFIX));
    assert_eq!(gh.total(), before_exp);

    gh_task.abort();
}

#[tokio::test]
async fn rpc_tools_call_enforces_trusted_scope_approval_and_config_reload_ceiling() {
    let (api_base, gh, gh_task) = start_test_github().await;
    let (store, _clock) = make_clocked_store(1_000_000);
    let owner = Caller::human("alice").unwrap();
    store.create_scope(&owner, "proj-a", "human:alice").unwrap();
    store
        .put_scope_policy(
            &owner,
            "proj-a",
            GITHUB_SCOPE_POLICY_KEY,
            json!({
                "allowed_repos": ["org/a"],
                "require_approval_for_writes": true
            }),
        )
        .unwrap();
    store
        .create_scope(&owner, DEFAULT_SCOPE_ID, "human:alice")
        .unwrap();
    store
        .put_scope_policy(
            &owner,
            DEFAULT_SCOPE_ID,
            GITHUB_SCOPE_POLICY_KEY,
            json!({ "require_approval_for_writes": true }),
        )
        .unwrap();

    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let mut reg = RpcRegistry::new();
    for method in [BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_COMMIT] {
        let st = store.clone();
        let calls_c = Arc::clone(&bridge_calls);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let calls_c = Arc::clone(&calls_c);
            async move {
                calls_c.fetch_add(1, Ordering::SeqCst);
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
        .unwrap();
    }
    reg.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async move { Ok(()) })
        .unwrap();

    let (cli_io, srv_io) = tokio::io::duplex(128 * 1024);
    let (sr, sw) = tokio::io::split(srv_io);
    let (cr, cw) = tokio::io::split(cli_io);
    let env = test_env();
    let srv_task = tokio::spawn(async move { run_plugin_io_with_env(sr, sw, &env).await });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, reg);

    let hello = |target: &str, granted: &[&str]| {
        json!({
            "agent_id": "worker1",
            "rpc_version": RPC_VERSION,
            "granted": granted,
            "host": { "principal": "agent:worker1", "store_target": target },
            "config": { "enabled": true, "api_base": api_base, "repos": [] }
        })
    };

    // 1. `tools`-only: unscoped REST read works (0 bridge calls); scoped fails closed (Forbidden).
    peer.call(METHOD_PLUGIN_HELLO, hello("memory", &["tools"]), None, None)
        .await
        .unwrap();
    peer.call(
        METHOD_TOOLS_CALL,
        json!({ "name": "github_issue_list", "args": { "repo": "org/a" }, "turn": 1 }),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);
    let before = gh.total();
    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "github_issue_list",
                "args": { "repo": "org/a" },
                "turn": 2,
                "trusted": { "scope_id": "proj-a" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert_eq!(gh.total(), before);

    // 2. `noop` target: scoped tools/call fails closed (MissingStore -> Forbidden).
    peer.call(METHOD_PLUGIN_HELLO, hello("noop", &["tools"]), None, None)
        .await
        .unwrap();
    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "github_issue_list",
                "args": { "repo": "org/a" },
                "turn": 3,
                "trusted": { "scope_id": "proj-a" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert_eq!(gh.total(), before);

    // 3. Full graph grants: reads policy over bridge, denies org/b, gates writes on trusted approval.
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello(
            "memory",
            &["tools", "events.emit", "graph.read", "graph.write"],
        ),
        None,
        None,
    )
    .await
    .unwrap();
    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "github_issue_list",
                "args": { "repo": "org/b" },
                "turn": 4,
                "trusted": { "scope_id": "proj-a" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert_eq!(gh.total(), before);

    peer.call(
        METHOD_TOOLS_CALL,
        json!({
            "name": "github_issue_list",
            "args": { "repo": "org/a" },
            "turn": 5,
            "trusted": { "scope_id": "proj-a" }
        }),
        None,
        None,
    )
    .await
    .unwrap();

    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "github_issue_comment",
                "args": { "repo": "org/a", "issue_number": 1, "body": "no approval" },
                "turn": 6,
                "trusted": { "scope_id": "proj-a" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert!(err.message.contains(E_APPROVAL_REQUIRED), "{err}");

    // Direct custom RPC has no trusted envelope, so default scope approval gate returns Forbidden.
    let err = peer
        .call(
            METHOD_GITHUB_ISSUE_COMMENT,
            json!({ "repo": "org/a", "issue_number": 1, "body": "direct rpc" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert!(err.message.contains(E_APPROVAL_REQUIRED), "{err}");

    peer.call(
        METHOD_TOOLS_CALL,
        json!({
            "name": "github_issue_comment",
            "args": { "repo": "org/a", "issue_number": 1, "body": "approved via rpc" },
            "turn": 7,
            "trusted": { "scope_id": "proj-a", "github_write_approved": true }
        }),
        None,
        None,
    )
    .await
    .unwrap();

    // Next call without approval is blocked again.
    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "github_issue_comment",
                "args": { "repo": "org/a", "issue_number": 1, "body": "again" },
                "turn": 8,
                "trusted": { "scope_id": "proj-a" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    peer.close();
    srv_task.await.unwrap().unwrap();

    // 4. `config/reload` cannot widen past a programmatic `with_host_ceiling`.
    let pinned = Github::new(
        test_cfg(&api_base),
        None,
        Caller::agent("worker1").unwrap(),
        test_env(),
    )
    .unwrap()
    .with_host_ceiling(GithubHostCeiling {
        allowed_repos: Some(vec!["org/a".into()]),
        ..Default::default()
    });
    let (c2, s2) = tokio::io::duplex(64 * 1024);
    let (sr2, sw2) = tokio::io::split(s2);
    let (cr2, cw2) = tokio::io::split(c2);
    let srv2 = tokio::spawn(async move { pinned.plugin_builder().serve_io(sr2, sw2).await });
    let peer2 = RpcPeer::spawn(tokio::io::BufReader::new(cr2), cw2, RpcRegistry::new());
    peer2
        .call(
            METHOD_PLUGIN_HELLO,
            json!({ "agent_id": "worker1", "rpc_version": RPC_VERSION, "config": {} }),
            None,
            None,
        )
        .await
        .unwrap();
    peer2
        .call(
            METHOD_CONFIG_RELOAD,
            json!({
                "config": {
                    "enabled": true,
                    "api_base": api_base,
                    "policy": { "allowed_repos": ["org/a", "org/b"] }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let err = peer2
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "org/b" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    peer2
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "org/a" }),
            None,
            None,
        )
        .await
        .unwrap();
    peer2
        .notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    peer2.close();
    srv2.await.unwrap().unwrap();

    gh_task.abort();
}
