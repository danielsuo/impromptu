//! End-to-end behavioral tests for Scoped State S2b:
//! 1. `imp scope` CLI clap contract, secret/token redaction, and child-env scrubbing.
//! 2. Local SQLite `imp scope` CLI + real `Agent` Runner `ScopeToken` handoff,
//!    per-Scope policy isolation, secret non-leakage, and live `bump-epoch` revocation.
//! 3. Remote `store_http` `imp scope --url` CLI, `imp agent` `HttpStoreClientConfig::with_scope_token`
//!    handoff, `attenuate_scope_token_http`, and live HTTP `bump-epoch` revocation.
//! 4. Strict sub-agent / disposable-turn attenuation and `ScopedSwarmStoreHost` /
//!    `DefaultSwarmStoreHost` `.backend()`-bypass guards.
//! 5. Seeded-store P2-1 reconciliation: colon-bearing domain `scope_id` fields
//!    (`queued_input`, `widget_state`, `agent_chat_watermarks`) and `policy:scope:*`
//!    ownership for non-owner `store_members` scope owners.

use agent_test_common as common;
use clap::{CommandFactory, Parser};
use impromptu::cli::{ScopeMintArgs, ScopeSubcommand};
use impromptu::runtime::should_scrub_env_var;
use impromptu::store_seed::{
    compose_policy_docs, seed_policy_docs_into_store, SeedApplyOpts, DEFAULT_SEED_PROFILE,
};
use impromptu::{
    attenuate_scope_token_http, redact_scope_error, resolve_agent_pool_config,
    scoped_services_turn_host, wrap_host_swarm_store, Agent, AgentCli, ChildScopeRequest,
    DefaultSwarmStoreHost, EngineCommand, ScopeSecretLookup, ScopeSigningSecret,
    ScopedSwarmStoreHost, TurnScopeInfo, TurnScopeSession, TurnScopeSpec, STORE_SCOPE_TOKEN_ENV,
    TRUSTED_SCOPE_ID,
};
use impromptu_core::state::{
    AttachedBackend, ColSpec, ColType, EventsPageQuery, StoreAccessMode, StoreBackendExt,
    StoreRead, StoreReadResult, TableSpec, TrustedStoreEntry,
};
use impromptu_core::Context;
use impromptu_services::rbac::{
    ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
};
use impromptu_store::{
    generate_store_secret, in_memory_store, mint_store_auth_token, store_caller,
    write_admin_token_file, AttachedStore, Caller, CommitOp, MemoryBackend, NodePutReq,
    ReadAuthContext, RpcStoreBackend, SqlVal, Store, StoreOpenParams, StoreRecord, StoreRouter,
    TableQuery, OMITTED_ACTOR, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
};
use impromptu_store_http::{
    AttenuateScopeTokenRequest, AuthScope, DigestTokenAuthBackend, HttpStoreBackend, Principal,
    ScopeDescriptorResponse, ScopeTokenResponse, StoreHttpServer, TokenGrant,
};
use impromptu_swarm::{
    BindInprocChildStoreReq, InprocChildStoreReq, NodeVisibilityReq, SwarmStoreHost,
};
use impromptu_turn::ContextTurnExt;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const TEST_SECRET: [u8; 32] = [0x42; 32];
const ALICE: &str = "human:alice";
const BOB: &str = "human:bob";
const CAROL: &str = "human:carol";
const ALICE_WORKER: &str = "agent:alice--worker-1";
const BOB_WORKER: &str = "agent:bob--worker-1";

const ALICE_HTTP_TOK: &str = "tok-s2b-alice-owner-1111";
const W1_HTTP_TOK: &str = "tok-s2b-worker1-peer-2222";
const BAD_HTTP_TOK: &str = "tok-s2b-invalid-secret-9999";

fn scopes(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn put_req(id: &str, tags: &[&str], body: Value) -> NodePutReq {
    NodePutReq {
        id: Some(id.to_string()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        body,
        ..Default::default()
    }
}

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
        "IMP_MULTI_USER",
        STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV,
        STORE_SCOPE_TOKEN_ENV,
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn run_imp(home: &Path, state: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = isolated_imp_cmd(home, state);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn imp binary")
}

fn run_imp_ok(home: &Path, state: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    let out = run_imp(home, state, args, envs);
    assert!(
        out.status.success(),
        "imp {:?} failed (status={:?})\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn write_empty_config(dir: &Path) -> std::path::PathBuf {
    let cfg = dir.join("config.toml");
    fs::write(&cfg, "[ui]\nenabled = false\n").expect("write config.toml");
    cfg
}

fn open_sqlite_via_imp_stdio(home: &Path, state: &Path, db_path: &Path, read_only: bool) -> Store {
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
fn cli_clap_contract_and_secret_redaction() {
    AgentCli::command().debug_assert();

    // Verify all 6 subcommands parse cleanly with no --state or --json collision.
    let parsed_set = AgentCli::try_parse_from([
        "imp",
        "state",
        "scope",
        "set-policy",
        "proj-a",
        "shell",
        "--policy",
        r#"{"allowed_commands":["ls"]}"#,
        "--json",
        "--state",
        "/tmp/example-store.db",
    ])
    .expect("parse set-policy");
    assert_eq!(
        parsed_set.opts.store.as_deref(),
        Some(Path::new("/tmp/example-store.db"))
    );
    assert!(parsed_set.opts.json);
    assert!(matches!(
        parsed_set.command,
        Some(EngineCommand::State(ref st))
            if matches!(st.state.command, Some(impromptu::StateSubcommand::Scope(ref a)) if matches!(a.command, ScopeSubcommand::SetPolicy { .. }))
    ));

    let parsed_mint = AgentCli::try_parse_from([
        "imp",
        "state",
        "scope",
        "mint",
        "--actor",
        "agent:w1",
        "--read",
        "proj-a,shared",
        "--write",
        "proj-a",
        "--ttl-secs",
        "120",
        "--json",
        "--url",
        "http://127.0.0.1:7710",
        "--auth-token-env",
        "OWNER_TOK",
    ])
    .expect("parse mint");
    assert!(parsed_mint.opts.json);
    assert!(matches!(
        parsed_mint.command,
        Some(EngineCommand::State(ref st))
            if matches!(st.state.command, Some(impromptu::StateSubcommand::Scope(ref a)) if matches!(a.command, ScopeSubcommand::Mint(ScopeMintArgs { ttl_secs: 120, .. })))
    ));

    // Debug redaction for raw secrets accidentally placed in env-var fields or URLs.
    let raw_tok = "st1.eyJmb28iOiJiYXIifQ.deadbeef01234567";
    let bad_cli = AgentCli::try_parse_from([
        "imp",
        "state",
        "scope",
        "--scope-token-env",
        raw_tok,
        "--url",
        "http://alice:pw_leak_99@127.0.0.1:7710",
        "--auth-token-env",
        "Bearer raw-secret-123",
        "mint",
        "--actor",
        "agent:w1",
        "--secret-env",
        "raw-hex-secret!",
    ])
    .expect("parse for debug check");
    let dbg = format!("{bad_cli:?}");
    assert!(!dbg.contains(raw_tok), "leaked scope token: {dbg}");
    assert!(!dbg.contains("pw_leak_99"), "leaked password: {dbg}");
    assert!(!dbg.contains("raw-secret-123"), "leaked auth token: {dbg}");
    assert!(!dbg.contains("raw-hex-secret!"), "leaked secret env: {dbg}");

    let sec = ScopeSigningSecret::from_bytes(TEST_SECRET);
    let sec_hex = hex::encode(TEST_SECRET);
    assert!(!format!("{sec:?}").contains(&sec_hex));
    let lookup = ScopeSecretLookup {
        secret_env: Some("not-an-env-var!"),
        ..Default::default()
    };
    assert!(!format!("{lookup:?}").contains("not-an-env-var!"));
    let host = ScopedSwarmStoreHost::for_signed_token(
        Zeroizing::new(raw_tok.to_string()),
        Some("proj-a".into()),
        sec.clone(),
    );
    let host_dbg = format!("{host:?}");
    assert!(!host_dbg.contains(raw_tok) && !host_dbg.contains(&sec_hex));

    // Exact secret is redacted before st1.*, URI passwords scrubbed, host1.example preserved.
    let composite = format!("prefix-{raw_tok}-suffix");
    let scrubbed = redact_scope_error(
        &format!("err {composite} http://u:p@host1.example/x {raw_tok} host1.example"),
        &[&composite],
    );
    assert!(!scrubbed.contains("prefix-"));
    assert!(!scrubbed.contains("eyJmb28iOiJiYXIifQ"));
    assert!(!scrubbed.contains("u:p@"));
    assert!(scrubbed.contains("st1.[REDACTED]"));
    assert!(scrubbed.contains("host1.example"));

    // Child-env scrubbing unconditionally removes store signing/auth/scope tokens.
    let wildcard = vec!["*".to_string()];
    assert!(should_scrub_env_var(STORE_ADMIN_TOKEN_ENV, &wildcard));
    assert!(should_scrub_env_var(STORE_AUTH_TOKEN_ENV, &wildcard));
    assert!(should_scrub_env_var(STORE_SCOPE_TOKEN_ENV, &wildcard));

    // CLI boundary rejections & non-creation of missing SQLite DB on show/get-policy.
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let cfg = write_empty_config(tmp.path());
    let cfg_s = cfg.to_str().unwrap();
    let missing_db = tmp.path().join("does-not-exist.db");
    let missing_s = missing_db.to_str().unwrap();

    for args in [
        vec![
            "--config", cfg_s, "state", "scope", "show", "proj-a", "--state", missing_s,
        ],
        vec![
            "--config",
            cfg_s,
            "state",
            "scope",
            "get-policy",
            "proj-a",
            "shell",
            "--state",
            missing_s,
        ],
        vec![
            "--config",
            cfg_s,
            "state",
            "scope",
            "bump-epoch",
            "proj-a",
            "--state",
            missing_s,
        ],
    ] {
        let out = run_imp(&home, &state, &args, &[]);
        assert!(!out.status.success(), "expected failure for {args:?}");
        assert!(!missing_db.exists(), "{args:?} must not create missing DB");
    }

    let raw_secret_out = run_imp(
        &home,
        &state,
        &[
            "state",
            "scope",
            "show",
            "proj-a",
            "--url",
            "http://127.0.0.1:7710",
            "--auth-token-env",
            "tok-raw-leak-777",
        ],
        &[],
    );
    assert!(!raw_secret_out.status.success());
    let err_txt = String::from_utf8_lossy(&raw_secret_out.stderr);
    assert!(!err_txt.contains("tok-raw-leak-777"), "{err_txt}");

    for bad_args in [
        vec![
            "state",
            "scope",
            "show",
            "proj-a",
            "--url",
            "http://alice:pw@127.0.0.1:7710",
            "--auth-token-env",
            "TOK",
        ],
        vec![
            "state",
            "scope",
            "show",
            "proj-a",
            "--url",
            "http://example.com:7710",
            "--auth-token-env",
            "TOK",
        ],
        vec![
            "state",
            "scope",
            "show",
            "proj-a",
            "--url",
            "http://127.0.0.1:7710",
            "--state",
            missing_s,
            "--auth-token-env",
            "TOK",
        ],
        vec![
            "state",
            "scope",
            "mint",
            "--actor",
            "agent:w1",
            "--read",
            "proj-a",
            "--url",
            "http://127.0.0.1:7710",
            "--auth-token-env",
            "TOK",
            "--secret-env",
            "SEC",
        ],
        vec![
            "state",
            "scope",
            "show",
            "proj-a",
            "--state",
            missing_s,
            "--auth-token-env",
            "TOK",
        ],
    ] {
        let out = run_imp(&home, &state, &bad_args, &[("TOK", "abc")]);
        assert!(!out.status.success(), "expected rejection for {bad_args:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_cli_and_runner_live_revocation_e2e() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let cfg = write_empty_config(tmp.path());
    let cfg_s = cfg.to_str().unwrap();
    let db = tmp.path().join("store.db");
    let db_s = db.to_str().unwrap();
    let sec_hex = hex::encode(TEST_SECRET);
    let secret = ScopeSigningSecret::from_bytes(TEST_SECRET);

    // (a) Create scopes + set/get opaque per-package policies (inline JSON and @file).
    let created_a: ScopeDescriptorResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config", cfg_s, "state", "scope", "create", "proj-a", "--state", db_s, "--json",
        ],
        &[],
    ))
    .expect("parse create proj-a");
    assert_eq!(created_a.scope.scope_id, "proj-a");
    assert_eq!(created_a.scope.epoch, 1);
    assert_eq!(created_a.scope.owner, "human:owner");

    run_imp_ok(
        &home,
        &state,
        &[
            "--config", cfg_s, "state", "scope", "create", "proj-b", "--state", db_s,
        ],
        &[],
    );
    let shown_a: ScopeDescriptorResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config", cfg_s, "state", "scope", "show", "proj-a", "--state", db_s, "--json",
        ],
        &[],
    ))
    .expect("parse show proj-a");
    assert_eq!(shown_a.scope, created_a.scope);

    let set_shell: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "set-policy",
            "proj-a",
            "shell",
            "--policy",
            r#"{"allowed_commands":["ls","cat"]}"#,
            "--json",
            "--state",
            db_s,
        ],
        &[],
    ))
    .expect("parse set-policy");
    assert_eq!(set_shell["id"], "policy:scope:proj-a:shell");
    assert_eq!(
        set_shell["policy"],
        json!({"allowed_commands": ["ls", "cat"]})
    );

    let gh_file = tmp.path().join("gh-policy.json");
    fs::write(&gh_file, r#"{"allowed_repos":["org/repo-a"]}"#).unwrap();
    let gh_arg = format!("@{}", gh_file.display());
    run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "set-policy",
            "proj-a",
            "github",
            "--policy",
            &gh_arg,
            "--state",
            db_s,
        ],
        &[],
    );
    let got_gh: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "get-policy",
            "proj-a",
            "github",
            "--state",
            db_s,
            "--json",
        ],
        &[],
    ))
    .expect("parse get-policy github");
    assert_eq!(got_gh["policy"], json!({"allowed_repos": ["org/repo-a"]}));

    run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "set-policy",
            "proj-b",
            "shell",
            "--policy",
            r#"{"allowed_commands":["echo"]}"#,
            "--state",
            db_s,
        ],
        &[],
    );

    // Local mint requires a signing secret (fails closed when absent).
    let no_sec = run_imp(
        &home,
        &state,
        &[
            "--config", cfg_s, "state", "scope", "mint", "--actor", "agent:w1", "--read", "proj-a",
            "--write", "proj-a", "--state", db_s,
        ],
        &[],
    );
    assert!(!no_sec.status.success());

    // Local mint via --secret-env and --secret-file.
    let minted_v1: ScopeTokenResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "mint",
            "--actor",
            "agent:w1",
            "--read",
            "proj-a",
            "--write",
            "proj-a",
            "--ttl-secs",
            "300",
            "--secret-env",
            "TEST_SCOPE_SECRET",
            "--state",
            db_s,
            "--json",
        ],
        &[("TEST_SCOPE_SECRET", &sec_hex)],
    ))
    .expect("parse mint v1");
    assert!(minted_v1.token.starts_with("st1."));
    assert_eq!(minted_v1.epochs.get("proj-a"), Some(&1));

    let sec_file = tmp.path().join("scope.secret");
    write_admin_token_file(&sec_file, &TEST_SECRET).expect("write 0600 secret");
    let minted_file = run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "mint",
            "--actor",
            "agent:w1",
            "--read",
            "proj-a",
            "--secret-file",
            sec_file.to_str().unwrap(),
            "--state",
            db_s,
        ],
        &[],
    );
    assert!(minted_file.trim().starts_with("st1."));

    // Local mint rejects minting for another human principal and never echoes secret.
    let bad_mint = run_imp(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "mint",
            "--actor",
            "human:bob",
            "--read",
            "proj-a",
            "--secret-env",
            "TEST_SCOPE_SECRET",
            "--state",
            db_s,
        ],
        &[("TEST_SCOPE_SECRET", &sec_hex)],
    );
    assert!(!bad_mint.status.success());
    assert!(!String::from_utf8_lossy(&bad_mint.stderr).contains(&sec_hex));

    // Seed a proj-b node directly on the SQLite store.
    {
        let raw_st = open_sqlite_via_imp_stdio(&home, &state, &db, false);
        let b_spec = TurnScopeSpec::for_scope("proj-b").unwrap();
        let b_sec = secret.clone();
        tokio::task::spawn_blocking(move || {
            let sess = TurnScopeSession::bind_store(raw_st, "agent:wb", &b_spec, b_sec).unwrap();
            sess.store()
                .node_put(
                    &Caller::agent("wb").unwrap(),
                    put_req("note-b", &["note"], json!({"secret": "only-b"})),
                )
                .unwrap();
        })
        .await
        .unwrap();
    }

    // (b) Runner launches a real Agent turn bound to proj-a.
    struct CapturedTurn {
        store: Store,
        attached_backend: AttachedBackend,
        router_store: Store,
        info: TurnScopeInfo,
        trusted_json: String,
        system_prompt: String,
        spawn_guard: impromptu_core::Func,
    }
    let captured: Arc<Mutex<Option<CapturedTurn>>> = Arc::new(Mutex::new(None));
    let cap_cb = Arc::clone(&captured);

    let cli = AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg_s,
        "--state",
        db_s,
        "run",
        "--principal",
        "agent:w1",
        "--scope-id",
        "proj-a",
        "-p",
        "verify scoped turn",
    ])
    .expect("parse agent run");

    Agent::new()
        .with_cli(cli)
        .with_scope_secret(secret.clone())
        .with_model_wiring(move |ctx, _, _, _, store_opt, _| {
            let store = store_opt.expect("wired store").clone();
            let att = ctx
                .extensions
                .get::<AttachedStore>()
                .expect("AttachedStore");
            assert!(att.store.scope_token().is_some());
            let attached_backend = (*ctx
                .extensions
                .get::<AttachedBackend>()
                .expect("AttachedBackend"))
            .clone();
            let router = ctx.extensions.get::<StoreRouter>().expect("StoreRouter");
            let router_store = router.slots()[0].store.clone();
            let info = (*ctx
                .extensions
                .get::<TurnScopeInfo>()
                .expect("TurnScopeInfo"))
            .clone();
            let trusted_json = serde_json::to_string(&ctx.trusted()).unwrap();
            let system_prompt = ctx.system_prompt();
            let spawn_guard = ctx
                .funcs
                .iter()
                .find(|f| f.name == "scope_spawn_guard")
                .expect("scope_spawn_guard registered")
                .clone();
            *cap_cb.lock().unwrap() = Some(CapturedTurn {
                store,
                attached_backend,
                router_store,
                info,
                trusted_json,
                system_prompt,
                spawn_guard,
            });
            ctx.set_model(Arc::new(common::MockModel::static_reply("scoped-ok")));
        })
        .run()
        .await
        .expect("scoped agent turn runs cleanly");

    let turn = captured.lock().unwrap().take().expect("captured turn");
    // Secret and raw signed token never leak into trusted context, prompts, or metadata.
    assert!(!turn.trusted_json.contains(&sec_hex));
    assert!(!turn.trusted_json.contains("st1."));
    assert!(!turn.system_prompt.contains(&sec_hex));
    assert!(!turn.system_prompt.contains("st1."));
    let trusted_val: Value = serde_json::from_str(&turn.trusted_json).unwrap();
    assert_eq!(trusted_val[TRUSTED_SCOPE_ID], "proj-a");
    assert_eq!(turn.info.active_scope_id, "proj-a");
    assert_eq!(turn.info.actor, "agent:w1");
    assert_eq!(turn.info.read_scopes, scopes(&["proj-a"]));
    assert_eq!(turn.info.write_scopes, scopes(&["proj-a"]));
    assert!(turn.router_store.scope_token().is_some());

    // Scoped ServicesTurnHost refuses to open raw unscoped store aliases.
    let alias_err = scoped_services_turn_host().open_trusted_alias(
        "other",
        &TrustedStoreEntry {
            path: Some(db_s.to_string()),
            socket: None,
            auth_token: None,
            principal: None,
            role: None,
            store_uid: None,
            scope: None,
            primary: false,
            read_only: false,
        },
        false,
        &Caller::agent("w1").unwrap(),
        None,
    );
    assert!(alias_err.is_err());

    // Scope-bound turns allow inproc:// sub-agents and reject proc:// / remote escapes.
    let inproc_ev = impromptu_core::Event::new(
        impromptu_swarm::EVENT_SPAWN_BEFORE,
        json!({"scheme": "inproc", "target": "inproc://child"}),
    );
    assert!(turn
        .spawn_guard
        .invoke(
            impromptu_core::Input::new("scope_spawn_guard", inproc_ev, 0),
            None
        )
        .await
        .is_ok());
    let proc_ev = impromptu_core::Event::new(
        impromptu_swarm::EVENT_SPAWN_BEFORE,
        json!({"scheme": "proc", "target": "proc://child"}),
    );
    assert!(turn
        .spawn_guard
        .invoke(
            impromptu_core::Input::new("scope_spawn_guard", proc_ev, 0),
            None
        )
        .await
        .is_err());

    // (c) Agent reads policy:scope:proj-a:shell and writes in proj-a; blocked from proj-b & policy writes.
    let live_store = turn.store.clone();
    let live_be = Arc::clone(&turn.attached_backend.backend);
    let router_st = turn.router_store.clone();
    tokio::task::spawn_blocking(move || {
        let w1 = Caller::agent("w1").unwrap();
        let pol = live_store
            .get_scope_policy("proj-a", "shell")
            .expect("read policy")
            .expect("policy present");
        assert_eq!(pol.body, json!({"allowed_commands": ["ls", "cat"]}));
        let pol_via_be = live_be
            .node_get("policy:scope:proj-a:shell")
            .expect("backend read")
            .expect("policy present via AttachedBackend");
        assert_eq!(pol_via_be.body, pol.body);

        live_store
            .node_put(&w1, put_req("note-a", &["note"], json!({"ok": true})))
            .expect("write in proj-a");
        assert!(router_st.node_get("note-a").unwrap().is_some());

        // Out-of-scope reads return None; writes and policy mutations fail.
        assert!(live_store
            .get_scope_policy("proj-b", "shell")
            .unwrap()
            .is_none());
        assert!(live_store.node_get("note-b").unwrap().is_none());
        assert!(live_be.node_get("note-b").unwrap().is_none());
        let esc1 = live_store
            .node_put(
                &w1,
                put_req("escape-1", &["note", "scope_id:proj-b"], json!({})),
            )
            .expect_err("cross-scope tag write must fail");
        assert!(esc1.contains("permission denied"), "{esc1}");
        let esc2 = live_store
            .node_put(
                &w1,
                put_req("escape-2", &["note"], json!({"scope_id": "proj-b"})),
            )
            .expect_err("cross-scope body write must fail");
        assert!(esc2.contains("permission denied"), "{esc2}");
        assert!(live_store
            .put_scope_policy(&w1, "proj-a", "shell", json!({"allowed_commands": ["rm"]}))
            .is_err());
        assert!(live_store
            .delete_scope_policy(&w1, "proj-a", "shell")
            .is_err());
        assert!(live_store.bump_scope_epoch(&w1, "proj-a").is_err());
    })
    .await
    .unwrap();

    // (d) `imp scope bump-epoch proj-a` immediately revokes the live turn's Store access!
    let bumped: ScopeDescriptorResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "bump-epoch",
            "proj-a",
            "--state",
            db_s,
            "--json",
        ],
        &[],
    ))
    .expect("parse bump-epoch");
    assert_eq!(bumped.scope.epoch, 2);

    let live_store_after = turn.store.clone();
    let live_be_after = Arc::clone(&turn.attached_backend.backend);
    tokio::task::spawn_blocking(move || {
        let w1 = Caller::agent("w1").unwrap();
        assert!(live_store_after
            .get_scope_policy("proj-a", "shell")
            .is_err());
        assert!(live_store_after.node_get("note-a").is_err());
        assert!(live_be_after.node_get("policy:scope:proj-a:shell").is_err());
        let rev_err = live_store_after
            .node_put(&w1, put_req("note-a2", &["note"], json!({})))
            .expect_err("revoked write must fail");
        assert!(
            rev_err.contains("permission denied") || rev_err.contains("epoch"),
            "{rev_err}"
        );
    })
    .await
    .unwrap();

    // (e) Pre-minted epoch-1 token fails closed; fresh epoch-2 token binds cleanly.
    let minted_v2: ScopeTokenResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "--config",
            cfg_s,
            "state",
            "scope",
            "mint",
            "--actor",
            "agent:w1",
            "--read",
            "proj-a",
            "--write",
            "proj-a",
            "--ttl-secs",
            "300",
            "--secret-env",
            "TEST_SCOPE_SECRET",
            "--state",
            db_s,
            "--json",
        ],
        &[("TEST_SCOPE_SECRET", &sec_hex)],
    ))
    .expect("parse mint v2");
    assert_eq!(minted_v2.epochs.get("proj-a"), Some(&2));

    let raw_st = open_sqlite_via_imp_stdio(&home, &state, &db, true);
    let v1_tok = minted_v1.token.clone();
    let v2_tok = minted_v2.token.clone();
    tokio::task::spawn_blocking(move || {
        let err = TurnScopeSession::bind_signed_token(
            raw_st.clone(),
            &v1_tok,
            secret.clone(),
            Some("proj-a"),
        )
        .expect_err("revoked v1 token must fail");
        assert!(!err.contains(&v1_tok), "leaked token: {err}");
        let sess_v2 = TurnScopeSession::bind_signed_token(raw_st, &v2_tok, secret, Some("proj-a"))
            .expect("fresh v2 token binds");
        assert!(sess_v2.store().node_get("note-a").unwrap().is_some());
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_http_cli_and_agent_pool_scope_token_e2e() {
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner(ALICE).unwrap();
    let auth = DigestTokenAuthBackend::new("inst_s2b_http_test");
    auth.insert(
        ALICE_HTTP_TOK,
        TokenGrant::bearer(Principal::parse(ALICE).unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        W1_HTTP_TOK,
        TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let server = StoreHttpServer::from_store(store)
        .auth_backend(Arc::new(auth))
        .scope_token_secret(TEST_SECRET)
        .sse_heartbeat_interval(Duration::from_secs(60))
        .sse_revocation_poll_interval(Duration::from_secs(60))
        .build()
        .expect("build http server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let handle = server.spawn(listener).expect("spawn");
    let base_url = format!("http://{addr}");

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let owner_env = [("S2B_OWNER_TOK", ALICE_HTTP_TOK)];

    for sid in ["proj-a", "proj-a/sub", "proj-b"] {
        let out = run_imp_ok(
            &home,
            &state,
            &[
                "state",
                "scope",
                "create",
                sid,
                "--url",
                &base_url,
                "--auth-token-env",
                "S2B_OWNER_TOK",
                "--json",
            ],
            &owner_env,
        );
        let resp: ScopeDescriptorResponse = serde_json::from_str(&out).unwrap();
        assert_eq!(resp.scope.scope_id, sid);
        assert_eq!(resp.scope.owner, ALICE);
        assert_eq!(resp.scope.epoch, 1);
    }

    // Percent-encoded hierarchical scope_id round-trip.
    let sub_show: ScopeDescriptorResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "show",
            "proj-a/sub",
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
            "--json",
        ],
        &owner_env,
    ))
    .unwrap();
    assert_eq!(sub_show.scope.scope_id, "proj-a/sub");

    run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "set-policy",
            "proj-a",
            "shell",
            "--policy",
            r#"{"allowed_commands":["git"]}"#,
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
        ],
        &owner_env,
    );
    run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "set-policy",
            "proj-b",
            "shell",
            "--policy",
            r#"{"allowed_commands":["pwd"]}"#,
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
        ],
        &owner_env,
    );
    let got_pol: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "get-policy",
            "proj-a",
            "shell",
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
            "--json",
        ],
        &owner_env,
    ))
    .unwrap();
    assert_eq!(got_pol["policy"], json!({"allowed_commands": ["git"]}));

    // Invalid bearer token fails and is never echoed.
    let bad_out = run_imp(
        &home,
        &state,
        &[
            "state",
            "scope",
            "show",
            "proj-a",
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_BAD_TOK",
        ],
        &[("S2B_BAD_TOK", BAD_HTTP_TOK)],
    );
    assert!(!bad_out.status.success());
    assert!(!String::from_utf8_lossy(&bad_out.stderr).contains(BAD_HTTP_TOK));

    let minted: ScopeTokenResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "mint",
            "--actor",
            "agent:w1",
            "--read",
            "proj-a,proj-a/sub",
            "--write",
            "proj-a",
            "--ttl-secs",
            "300",
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
            "--json",
        ],
        &owner_env,
    ))
    .unwrap();
    assert!(minted.token.starts_with("st1."));

    // `imp agent` pool config: --scope-id without scope token fails closed; with --scope-token-env attaches it.
    let pool_cfg = {
        let _guard = common::env_lock();
        let _env = common::EnvGuard::set(&[
            ("IMP_TEST_S2B_W1_TOK", Some(W1_HTTP_TOK)),
            ("IMP_TEST_S2B_W1_ST", Some(&minted.token)),
        ]);

        let unscoped_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--scope-id",
            "proj-a",
            "--state-url",
            &base_url,
            "--state-token-env",
            "IMP_TEST_S2B_W1_TOK",
            "--name",
            "w1",
        ])
        .unwrap();
        let u_args = match unscoped_cli.command.as_ref() {
            Some(EngineCommand::Agent(a)) => &a.agent,
            _ => panic!("expected Agent"),
        };
        assert!(resolve_agent_pool_config(&u_args.as_cli_opts(&unscoped_cli.opts, None)).is_err());

        let scoped_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--scope-id",
            "proj-a",
            "--scope-token-env",
            "IMP_TEST_S2B_W1_ST",
            "--state-url",
            &base_url,
            "--state-token-env",
            "IMP_TEST_S2B_W1_TOK",
            "--name",
            "w1",
        ])
        .unwrap();
        let s_args = match scoped_cli.command.as_ref() {
            Some(EngineCommand::Agent(a)) => &a.agent,
            _ => panic!("expected Agent"),
        };
        let resolved =
            resolve_agent_pool_config(&s_args.as_cli_opts(&scoped_cli.opts, None)).unwrap();
        assert!(resolved.primary.http_client().unwrap().scope_token.is_some());
        assert!(!format!("{resolved:?}").contains(&minted.token));

        // Also verify --states-config scope_token_env.
        let sc_path = tmp.path().join("stores.toml");
        fs::write(
            &sc_path,
            format!(
                "[primary]\nurl = \"{base_url}\"\ntoken_env = \"IMP_TEST_S2B_W1_TOK\"\nscope_token_env = \"IMP_TEST_S2B_W1_ST\"\n"
            ),
        )
        .unwrap();
        let file_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--scope-id",
            "proj-a",
            "--states-config",
            sc_path.to_str().unwrap(),
        ])
        .unwrap();
        let f_args = match file_cli.command.as_ref() {
            Some(EngineCommand::Agent(a)) => &a.agent,
            _ => panic!("expected Agent"),
        };
        let file_resolved =
            resolve_agent_pool_config(&f_args.as_cli_opts(&file_cli.opts, None)).unwrap();
        assert!(file_resolved.primary.http_client().unwrap().scope_token.is_some());

        // --scope-id also rejects an unscoped secondary store endpoint.
        let bad_sc_path = tmp.path().join("stores-bad-sec.toml");
        fs::write(
            &bad_sc_path,
            format!(
                "[primary]\nurl = \"{base_url}\"\ntoken_env = \"IMP_TEST_S2B_W1_TOK\"\nscope_token_env = \"IMP_TEST_S2B_W1_ST\"\n[secondary.aux]\nurl = \"{base_url}\"\ntoken_env = \"IMP_TEST_S2B_W1_TOK\"\n"
            ),
        )
        .unwrap();
        let bad_file_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--scope-id",
            "proj-a",
            "--states-config",
            bad_sc_path.to_str().unwrap(),
        ])
        .unwrap();
        let bf_args = match bad_file_cli.command.as_ref() {
            Some(EngineCommand::Agent(a)) => &a.agent,
            _ => panic!("expected Agent"),
        };
        assert!(resolve_agent_pool_config(&bf_args.as_cli_opts(&bad_file_cli.opts, None)).is_err());

        // --scope-token-env without --scope-id also rejects an unscoped --secondary-state.
        let sec_arg = format!("aux={base_url}");
        let bad_sec_cli = AgentCli::try_parse_from([
            "imp",
            "agent",
            "--scope-token-env",
            "IMP_TEST_S2B_W1_ST",
            "--state-url",
            &base_url,
            "--state-token-env",
            "IMP_TEST_S2B_W1_TOK",
            "--secondary-state",
            &sec_arg,
            "--secondary-token-env",
            "aux=IMP_TEST_S2B_W1_TOK",
        ])
        .unwrap();
        let bs_args = match bad_sec_cli.command.as_ref() {
            Some(EngineCommand::Agent(a)) => &a.agent,
            _ => panic!("expected Agent"),
        };
        assert!(resolve_agent_pool_config(&bs_args.as_cli_opts(&bad_sec_cli.opts, None)).is_err());
        resolved
    };

    let client_cfg = pool_cfg.primary.http_client().unwrap().clone();
    let http_store = tokio::task::spawn_blocking(move || {
        let be = HttpStoreBackend::connect(client_cfg).expect("connect scoped http");
        let st = Store::from_backend_unhooked(Arc::new(be));
        let w1 = Caller::agent("w1").unwrap();
        assert_eq!(
            st.get_scope_policy("proj-a", "shell")
                .unwrap()
                .unwrap()
                .body,
            json!({"allowed_commands": ["git"]})
        );
        st.node_put(&w1, put_req("http-a", &["doc"], json!({"v": 1})))
            .unwrap();
        assert!(st.get_scope_policy("proj-b", "shell").unwrap().is_none());
        assert!(st
            .node_put(&w1, put_req("http-b", &["scope_id:proj-b"], json!({})))
            .is_err());
        assert!(st
            .put_scope_policy(&w1, "proj-a", "shell", json!({}))
            .is_err());
        st
    })
    .await
    .unwrap();

    // HTTP attenuation: owner cross-actor OK, bound self-attenuation OK, bound cross-actor denied.
    let child_exp = minted.expires_at_ms - 1_000;
    let owner_child = attenuate_scope_token_http(
        &base_url,
        ALICE_HTTP_TOK,
        None,
        &AttenuateScopeTokenRequest {
            parent_token: Some(minted.token.clone()),
            actor: "agent:w2".into(),
            read_scopes: scopes(&["proj-a"]),
            write_scopes: BTreeSet::new(),
            expires_at_ms: child_exp,
        },
    )
    .await
    .expect("owner cross-actor attenuate");
    assert_eq!(owner_child.actor, "agent:w2");
    assert!(owner_child.write_scopes.is_empty());

    let self_child = attenuate_scope_token_http(
        &base_url,
        W1_HTTP_TOK,
        Some(&minted.token),
        &AttenuateScopeTokenRequest {
            parent_token: None,
            actor: "agent:w1".into(),
            read_scopes: scopes(&["proj-a"]),
            write_scopes: BTreeSet::new(),
            expires_at_ms: child_exp,
        },
    )
    .await
    .expect("bound self-attenuate");
    assert_ne!(self_child.token_id, minted.token_id);

    let cross_err = attenuate_scope_token_http(
        &base_url,
        W1_HTTP_TOK,
        Some(&minted.token),
        &AttenuateScopeTokenRequest {
            parent_token: None,
            actor: "agent:w2".into(),
            read_scopes: scopes(&["proj-a"]),
            write_scopes: BTreeSet::new(),
            expires_at_ms: child_exp,
        },
    )
    .await
    .expect_err("bound caller cannot cross-actor attenuate");
    assert!(!cross_err.contains(&minted.token));

    // HTTP attenuation rejects non-loopback plaintext http://, embedded username, and query strings.
    for bad_url in [
        "http://example.com:7710",
        "http://alice@127.0.0.1:7710",
        "http://127.0.0.1:7710?scope_token=x",
    ] {
        let url_err = attenuate_scope_token_http(
            bad_url,
            W1_HTTP_TOK,
            Some(&minted.token),
            &AttenuateScopeTokenRequest {
                parent_token: None,
                actor: "agent:w1".into(),
                read_scopes: scopes(&["proj-a"]),
                write_scopes: BTreeSet::new(),
                expires_at_ms: child_exp,
            },
        )
        .await
        .expect_err("invalid/insecure attenuate URL must fail");
        assert!(!url_err.contains(&minted.token), "{url_err}");
    }

    // Bump epoch over HTTP -> immediately revokes live HTTP Store handle.
    let bumped: ScopeDescriptorResponse = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &[
            "state",
            "scope",
            "bump-epoch",
            "proj-a",
            "--url",
            &base_url,
            "--auth-token-env",
            "S2B_OWNER_TOK",
            "--json",
        ],
        &owner_env,
    ))
    .unwrap();
    assert_eq!(bumped.scope.epoch, 2);

    tokio::task::spawn_blocking(move || {
        assert!(http_store.node_get("http-a").is_err());
        assert!(http_store.get_scope_policy("proj-a", "shell").is_err());
    })
    .await
    .unwrap();

    handle.shutdown().await.expect("shutdown http server");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subagent_attenuation_and_swarm_store_host_guards() {
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store.seed_owner(ALICE).unwrap();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", ALICE).unwrap();
    store.create_scope(&alice, "proj-a/bob-sub", BOB).unwrap();
    store.create_scope(&alice, "proj-b", ALICE).unwrap();
    store
        .node_put(
            &alice,
            put_req("b-secret", &["doc", "scope_id:proj-b"], json!({"x": 1})),
        )
        .unwrap();
    let b_node = store.node_get("b-secret").unwrap().unwrap();
    store
        .node_put(
            &alice,
            put_req("a-doc", &["doc", "scope_id:proj-a"], json!({"x": 2})),
        )
        .unwrap();
    let a_node = store.node_get("a-doc").unwrap().unwrap();

    let secret = ScopeSigningSecret::from_bytes(TEST_SECRET);
    let spec = TurnScopeSpec::new("proj-a", scopes(&["proj-a"]), scopes(&["proj-a"]), 600).unwrap();
    let parent =
        TurnScopeSession::bind_store(store.clone(), "agent:lead", &spec, secret.clone()).unwrap();
    let sec_hex = hex::encode(TEST_SECRET);
    assert!(!format!("{parent:?}").contains(&sec_hex));
    assert!(!format!("{parent:?}").contains(parent.token().as_str()));

    // Valid attenuations: read-only + clamped TTL, and disposable strict '/'-child write scope.
    let ro_child = parent
        .attenuate_child(&ChildScopeRequest {
            actor: "agent:reader".into(),
            read_only: true,
            ttl_secs: Some(7_200),
            ..Default::default()
        })
        .expect("ro child");
    assert_ne!(ro_child.token().token_id(), parent.token().token_id());
    assert!(ro_child.token().write_scopes().is_empty());
    assert!(ro_child.token().expires_at_ms() <= parent.token().expires_at_ms());

    let disp_child = parent
        .attenuate_child(&ChildScopeRequest {
            actor: "agent:scratch".into(),
            disposable_write_scope: Some("proj-a/turn-1".into()),
            ..Default::default()
        })
        .expect("disposable child");
    assert_eq!(
        disp_child.token().write_scopes(),
        &scopes(&["proj-a/turn-1"])
    );
    assert_eq!(disp_child.token().epoch_for("proj-a"), Some(1));
    disp_child
        .store()
        .node_put(
            &Caller::agent("scratch").unwrap(),
            put_req("tmp-1", &["doc"], json!({})),
        )
        .expect("write in disposable subscope");
    assert!(disp_child
        .store()
        .node_put(
            &Caller::agent("scratch").unwrap(),
            put_req("tmp-2", &["scope_id:proj-a"], json!({}))
        )
        .is_err());

    // Invalid attenuations must all fail closed.
    for bad in [
        ChildScopeRequest {
            actor: "agent:c".into(),
            read_scopes: Some(scopes(&["proj-a", "proj-b"])),
            ..Default::default()
        },
        ChildScopeRequest {
            actor: "agent:c".into(),
            write_scopes: Some(scopes(&["proj-b"])),
            ..Default::default()
        },
        ChildScopeRequest {
            actor: "agent:c".into(),
            expires_at_ms: Some(parent.token().expires_at_ms() + 1),
            ..Default::default()
        },
        ChildScopeRequest {
            actor: BOB.into(),
            ..Default::default()
        },
        ChildScopeRequest {
            actor: "agent:c".into(),
            read_only: true,
            write_scopes: Some(scopes(&["proj-a"])),
            ..Default::default()
        },
        ChildScopeRequest {
            actor: "agent:c".into(),
            disposable_write_scope: Some("proj-a/bob-sub".into()),
            ..Default::default()
        },
    ] {
        assert!(parent.attenuate_child(&bad).is_err(), "must reject {bad:?}");
    }

    // SwarmStoreHost visibility & .backend()-bypass guards.
    let wrapped_parent = wrap_host_swarm_store(parent.store().clone());
    assert!(DefaultSwarmStoreHost
        .is_node_visible_for_principal(NodeVisibilityReq {
            store: wrapped_parent.as_ref(),
            alias: "primary",
            caller: "agent:lead",
            is_human: false,
            node: &a_node,
            fallback_authorizer: None,
        })
        .unwrap());
    assert!(!DefaultSwarmStoreHost
        .is_node_visible_for_principal(NodeVisibilityReq {
            store: wrapped_parent.as_ref(),
            alias: "primary",
            caller: "agent:lead",
            is_human: false,
            node: &b_node,
            fallback_authorizer: None,
        })
        .unwrap());
    assert!(DefaultSwarmStoreHost
        .query_visible_events_page(
            wrapped_parent.as_ref(),
            "agent:other",
            &EventsPageQuery::default(),
            None,
        )
        .is_err());
    let ev_page = DefaultSwarmStoreHost
        .query_visible_events_page(
            wrapped_parent.as_ref(),
            "agent:lead",
            &EventsPageQuery::default(),
            None,
        )
        .unwrap();
    assert!(ev_page
        .events
        .iter()
        .all(|e| !e.target.contains("b-secret")));

    // DefaultSwarmStoreHost refuses to open/bind scope-bound child without authority.
    let rpc_secret = [0x77; 32];
    let rpc_tok = mint_store_auth_token(&rpc_secret, Some("inproc"), "agent:child").unwrap();
    let rpc_req = InprocChildStoreReq {
        target_store: &wrapped_parent,
        secret: rpc_secret,
        scope: "inproc",
        child_token: &rpc_tok,
        canonical_principal: "agent:child",
        read_only: false,
        configure_swarm: false,
        parent_stop: None,
    };
    assert!(DefaultSwarmStoreHost
        .open_inproc_child_store(&rpc_req)
        .is_err());

    let mut cctx = Context::default();
    let mut fctx = Context::default();
    assert!(DefaultSwarmStoreHost
        .bind_inproc_child_store(
            &mut cctx,
            &mut fctx,
            BindInprocChildStoreReq {
                alias: "primary".into(),
                child_store: Arc::clone(&wrapped_parent),
                child_caller: Caller::agent("child").unwrap(),
                bare_principal: "child".into(),
                canonical_principal: "agent:child".into(),
                role: None,
                mode: StoreAccessMode::Rw,
                primary_target: Some(":memory:".into()),
                primary_path: None,
            },
        )
        .is_err());

    // ScopedSwarmStoreHost attenuates SharedInproc (and rejects widening via trusted scope_id).
    let scoped_host = ScopedSwarmStoreHost::for_spec(spec, secret);
    let mut widen_ctx = Context::default();
    widen_ctx.set_trusted(TRUSTED_SCOPE_ID, "proj-b");
    assert!(scoped_host
        .bind_inproc_child_store(
            &mut widen_ctx,
            &mut Context::default(),
            BindInprocChildStoreReq {
                alias: "primary".into(),
                child_store: Arc::clone(&wrapped_parent),
                child_caller: Caller::agent("child").unwrap(),
                bare_principal: "child".into(),
                canonical_principal: "agent:child".into(),
                role: None,
                mode: StoreAccessMode::Rw,
                primary_target: Some(":memory:".into()),
                primary_path: None,
            },
        )
        .is_err());

    let mut child_ctx = Context::default();
    child_ctx.set_trusted(TRUSTED_SCOPE_ID, "proj-a/turn-2");
    scoped_host
        .bind_inproc_child_store(
            &mut child_ctx,
            &mut Context::default(),
            BindInprocChildStoreReq {
                alias: "primary".into(),
                child_store: Arc::clone(&wrapped_parent),
                child_caller: Caller::agent("child").unwrap(),
                bare_principal: "child".into(),
                canonical_principal: "agent:child".into(),
                role: None,
                mode: StoreAccessMode::Rw,
                primary_target: Some(":memory:".into()),
                primary_path: None,
            },
        )
        .expect("bind narrowed SharedInproc child");
    let child_info = child_ctx.extensions.get::<TurnScopeInfo>().unwrap();
    assert_eq!(child_info.actor, "agent:child");
    assert_eq!(child_info.write_scopes, scopes(&["proj-a/turn-2"]));

    // ScopedSwarmStoreHost attenuates Rpc in-process child store and enforces isolation.
    let host_c = Arc::clone(&scoped_host);
    let wp_c = Arc::clone(&wrapped_parent);
    let rpc_child = tokio::task::spawn_blocking(move || {
        let tok = mint_store_auth_token(&rpc_secret, Some("inproc"), "agent:child").unwrap();
        let child_be = host_c
            .open_inproc_child_store(&InprocChildStoreReq {
                target_store: &wp_c,
                secret: rpc_secret,
                scope: "inproc",
                child_token: &tok,
                canonical_principal: "agent:child",
                read_only: false,
                configure_swarm: false,
                parent_stop: None,
            })
            .expect("open scoped rpc child");
        assert!(child_be.node_get("a-doc").unwrap().is_some());
        assert!(child_be.node_get("b-secret").unwrap().is_none());
        child_be
            .node_put(
                &Caller::agent("child").unwrap(),
                put_req("child-a", &["doc"], json!({"ok": 1})),
            )
            .expect("rpc child writes in proj-a");
        assert!(child_be
            .node_put(
                &Caller::agent("child").unwrap(),
                put_req("child-b", &["scope_id:proj-b"], json!({})),
            )
            .is_err());
        child_be
    })
    .await
    .unwrap();

    // Bumping parent epoch revokes parent, disposable child, RPC child, and further attenuation.
    assert_eq!(store.bump_scope_epoch(&alice, "proj-a").unwrap().epoch, 2);
    assert!(disp_child.store().node_get("a-doc").is_err());
    assert!(ro_child.store().node_get("a-doc").is_err());
    assert!(parent
        .attenuate_child(&ChildScopeRequest {
            actor: "agent:late".into(),
            ..Default::default()
        })
        .is_err());
    assert!(DefaultSwarmStoreHost
        .is_node_visible_for_principal(NodeVisibilityReq {
            store: wrapped_parent.as_ref(),
            alias: "primary",
            caller: "agent:lead",
            is_human: false,
            node: &a_node,
            fallback_authorizer: None,
        })
        .is_err());
    tokio::task::spawn_blocking(move || {
        assert!(rpc_child.node_get("a-doc").is_err());
    })
    .await
    .unwrap();
}

#[test]
fn seeded_store_p2_1_reconciliation_e2e() {
    let store = in_memory_store();
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[]).expect("compose oss policy docs");
    seed_policy_docs_into_store(
        &store,
        &store_caller(),
        &docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.into(),
            dry_run: false,
            owner: Some(ALICE.into()),
        },
    )
    .expect("seed multi-user store");

    assert!(
        store.policy_engine().is_some(),
        "seeded store must have active policy engine"
    );
    ensure_store_members_table(&store).unwrap();
    let now_ms = store.now_ms();
    for (principal, role) in [
        (BOB, StoreMemberRole::Member),
        (CAROL, StoreMemberRole::Admin),
    ] {
        store
            .table_put(
                &store_caller(),
                &StoreMember::new(principal, role, StoreMemberStatus::Active, now_ms),
                None,
                false,
            )
            .expect("insert active member");
    }

    let acw_spec = TableSpec {
        name: "agent_chat_watermarks".into(),
        primary_key: "pk".into(),
        columns: vec![
            ColSpec::new("pk", ColType::Text),
            ColSpec::new("agent_principal", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("last_seen_seq", ColType::Int),
            ColSpec::new("last_digest_msg_id", ColType::Text),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    store.ensure_table_spec(&acw_spec).unwrap();

    let alice = Caller::raw(ALICE);
    let bob = Caller::raw(BOB);
    let aw1 = Caller::raw(ALICE_WORKER);
    let secret = ScopeSigningSecret::from_bytes(TEST_SECRET);

    // (a) Seeded `policy:` prefix vs non-owner `store_members` scope owner.
    assert!(
        store.create_scope(&bob, "proj-x", BOB).is_err(),
        "member cannot squat top-level scope"
    );
    assert!(
        store
            .create_scope(&Caller::raw(CAROL), "proj-admin", CAROL)
            .is_err(),
        "admin cannot create top-level scope"
    );
    let custom_err = store
        .node_put(&bob, put_req("policy:custom", &["custom"], json!({"v": 1})))
        .expect_err("member cannot write policy:custom");
    assert!(custom_err.contains("permission denied"), "{custom_err}");

    store
        .create_scope(&alice, "proj-a", ALICE)
        .expect("alice creates proj-a");
    store
        .create_scope(&alice, "proj-b", BOB)
        .expect("alice creates proj-b owned by bob");
    let a_pol = store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["ls"]}),
        )
        .expect("alice sets proj-a policy");

    // Non-owner member bob owns proj-b and is NOT wedged by seeded policy: rules.
    store
        .put_scope_policy(
            &bob,
            "proj-b",
            "shell",
            json!({"allowed_commands": ["pwd"]}),
        )
        .expect("member bob sets own proj-b policy");
    store
        .create_scope(&bob, "proj-b/sub", BOB)
        .expect("member bob creates child scope under proj-b");
    assert!(store
        .put_scope_policy(&alice, "proj-b", "shell", json!({}))
        .is_err());
    assert!(store.bump_scope_epoch(&alice, "proj-b").is_err());
    assert!(store
        .put_scope_policy(&bob, "proj-a", "shell", json!({}))
        .is_err());
    assert!(store.delete_scope_policy(&bob, "proj-b", "shell").unwrap());

    let bob_b_sess = TurnScopeSession::bind_store(
        store.clone(),
        BOB,
        &TurnScopeSpec::for_scope("proj-b").unwrap(),
        secret.clone(),
    )
    .unwrap();
    bob_b_sess
        .store()
        .put_scope_policy(
            &bob,
            "proj-b",
            "shell",
            json!({"allowed_commands": ["cat"]}),
        )
        .expect("scoped bob writes own policy");
    assert_eq!(store.bump_scope_epoch(&bob, "proj-b").unwrap().epoch, 2);
    assert!(bob_b_sess
        .store()
        .get_scope_policy("proj-b", "shell")
        .is_err());

    // Scoped agent can read policy:scope:proj-a:shell (incl. DeclarativePolicyReadAuthorizer), never write.
    let aw1_a = TurnScopeSession::bind_store(
        store.clone(),
        ALICE_WORKER,
        &TurnScopeSpec::for_scope("proj-a").unwrap(),
        secret.clone(),
    )
    .unwrap();
    assert_eq!(
        aw1_a
            .store()
            .get_scope_policy("proj-a", "shell")
            .unwrap()
            .unwrap()
            .body,
        json!({"allowed_commands": ["ls"]})
    );
    let decl_auth = store
        .declarative_policy_read_authorizer()
        .expect("seeded store read authorizer");
    let rctx = ReadAuthContext {
        principal: ALICE_WORKER.into(),
        is_human: false,
    };
    let read_fn = |r| store.backend().read(r);
    assert!(decl_auth
        .can_read_node(&rctx, &a_pol, Some(&read_fn))
        .unwrap());
    assert!(aw1_a
        .store()
        .put_scope_policy(&aw1, "proj-a", "shell", json!({}))
        .is_err());
    assert!(aw1_a
        .store()
        .delete_scope_policy(&aw1, "proj-a", "shell")
        .is_err());

    // (b) Colon-bearing domain scope_id fields on seeded store under ScopeToken.
    let alice_a = TurnScopeSession::bind_store(
        store.clone(),
        ALICE,
        &TurnScopeSpec::for_scope("proj-a").unwrap(),
        secret.clone(),
    )
    .unwrap();
    let aw1_def = TurnScopeSession::bind_store(
        store.clone(),
        ALICE_WORKER,
        &TurnScopeSpec::for_scope("default").unwrap(),
        secret.clone(),
    )
    .unwrap();
    let bw1_b = TurnScopeSession::bind_store(
        store.clone(),
        BOB_WORKER,
        &TurnScopeSpec::for_scope("proj-b").unwrap(),
        secret.clone(),
    )
    .unwrap();

    // Scoped queued_input & widget_state in proj-a keep colon-bearing body.scope_id intact.
    alice_a
        .store()
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("qinput:a-1".into()),
                    tags: vec!["queued_input".into(), "status:queued".into()],
                    owner: ALICE.into(),
                    body: json!({
                        "scope_id": "thread:t1",
                        "target_agent": ALICE_WORKER,
                        "sender_principal": ALICE,
                        "audience": "agent",
                        "on_abort": "return",
                        "text": "scoped draft",
                        "claim_state": "none",
                        "created_at_ms": now_ms,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("widget_state:channel:main:w1".into()),
                    tags: vec!["widget_state".into()],
                    owner: ALICE.into(),
                    body: json!({
                        "scope_id": "channel:main",
                        "widget_id": "w1",
                        "schema_version": 1,
                        "state": { "count": 1 },
                        "updated_by": ALICE,
                        "updated_at_ms": now_ms,
                    }),
                },
            ],
        )
        .expect("write scoped queued_input and widget_state");

    let qi = aw1_a
        .store()
        .node_get("qinput:a-1")
        .unwrap()
        .expect("visible in proj-a");
    assert_eq!(qi.body["scope_id"], "thread:t1");
    assert!(qi.tags.iter().any(|t| t == "scope_id:proj-a"));
    let ws = aw1_a
        .store()
        .node_get("widget_state:channel:main:w1")
        .unwrap()
        .expect("widget_state visible in proj-a");
    assert_eq!(ws.body["scope_id"], "channel:main");
    assert!(aw1_def.store().node_get("qinput:a-1").unwrap().is_none());
    assert!(bw1_b.store().node_get("qinput:a-1").unwrap().is_none());
    assert!(aw1_def
        .store()
        .node_get("widget_state:channel:main:w1")
        .unwrap()
        .is_none());

    let a_events = match aw1_a
        .store()
        .read(StoreRead::EventsSince {
            since_seq: 0,
            limit: Some(200),
        })
        .unwrap()
    {
        StoreReadResult::Events(evs) => evs,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(a_events.iter().any(|e| e.target.contains("qinput:a-1")));
    assert!(a_events
        .iter()
        .any(|e| e.target.contains("widget_state:channel:main:w1")));

    // Unscoped queued_input & widget_state live in implicit "default".
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("widget_state:channel:design:w0".into()),
                tags: vec!["widget_state".into()],
                owner: ALICE.into(),
                body: json!({
                    "scope_id": "channel:design",
                    "widget_id": "w0",
                    "schema_version": 1,
                    "state": { "count": 0 },
                    "updated_by": ALICE,
                    "updated_at_ms": now_ms,
                }),
            }],
        )
        .unwrap();
    assert!(aw1_def
        .store()
        .node_get("widget_state:channel:design:w0")
        .unwrap()
        .is_some());
    assert!(aw1_a
        .store()
        .node_get("widget_state:channel:design:w0")
        .unwrap()
        .is_none());

    // agent_chat_watermarks: colon-bearing scope_id maps to "default"; canonical "proj-a" stays in "proj-a".
    let acw_pk = |p: &str, sc: &str| format!("acw:{}:{p}:{sc}", p.len());
    let mk_acw = |p: &str, sc: &str, seq: i64| -> BTreeMap<String, SqlVal> {
        BTreeMap::from([
            ("pk".into(), SqlVal::Text(acw_pk(p, sc))),
            ("agent_principal".into(), SqlVal::Text(p.into())),
            ("scope_id".into(), SqlVal::Text(sc.into())),
            ("last_seen_seq".into(), SqlVal::Int(seq)),
            ("last_digest_msg_id".into(), SqlVal::Text("msg:1".into())),
            ("updated_at_ms".into(), SqlVal::Int(now_ms)),
        ])
    };
    let def_pk = acw_pk(ALICE_WORKER, "channel:main");
    assert!(aw1_a
        .store()
        .commit_as(
            &aw1,
            &[],
            &[CommitOp::TablePut {
                table: "agent_chat_watermarks".into(),
                pk: SqlVal::Text(def_pk.clone()),
                values: mk_acw(ALICE_WORKER, "channel:main", 10),
                actor: ALICE_WORKER.into(),
                silent: true,
            }],
        )
        .is_err());
    aw1_def
        .store()
        .commit_as(
            &aw1,
            &[],
            &[CommitOp::TablePut {
                table: "agent_chat_watermarks".into(),
                pk: SqlVal::Text(def_pk.clone()),
                values: mk_acw(ALICE_WORKER, "channel:main", 10),
                actor: ALICE_WORKER.into(),
                silent: true,
            }],
        )
        .expect("default-scoped worker writes colon-bearing watermark");
    aw1_def
        .store()
        .commit_as(
            &aw1,
            &[],
            &[CommitOp::TablePatch {
                table: "agent_chat_watermarks".into(),
                pk: SqlVal::Text(def_pk.clone()),
                fields: BTreeMap::from([("last_seen_seq".into(), SqlVal::Int(12))]),
                actor: ALICE_WORKER.into(),
                silent: true,
            }],
        )
        .expect("default-scoped worker advances watermark");
    assert!(aw1_def
        .store()
        .raw_table_get("agent_chat_watermarks", SqlVal::Text(def_pk.clone()))
        .unwrap()
        .is_some());
    assert!(aw1_a
        .store()
        .raw_table_get("agent_chat_watermarks", SqlVal::Text(def_pk))
        .unwrap()
        .is_none());
    assert_eq!(
        aw1_def
            .store()
            .raw_table_query("agent_chat_watermarks", TableQuery::new())
            .unwrap()
            .len(),
        1
    );
    match aw1_def
        .store()
        .try_read_table_spec(
            &acw_spec,
            StoreRead::TableQuery {
                table: "agent_chat_watermarks".into(),
                query: TableQuery::new(),
            },
        )
        .unwrap()
    {
        Some(StoreReadResult::TableRows(rows)) => assert_eq!(rows.len(), 1),
        other => panic!("unexpected try_read_table_spec: {other:?}"),
    }

    // Canonical proj-a table row cannot be downgraded to a colon-namespaced ref.
    let a_pk = acw_pk(ALICE_WORKER, "proj-a");
    aw1_a
        .store()
        .commit_as(
            &aw1,
            &[],
            &[CommitOp::TablePut {
                table: "agent_chat_watermarks".into(),
                pk: SqlVal::Text(a_pk.clone()),
                values: mk_acw(ALICE_WORKER, "proj-a", 3),
                actor: ALICE_WORKER.into(),
                silent: true,
            }],
        )
        .unwrap();
    assert!(aw1_a
        .store()
        .commit_as(
            &aw1,
            &[],
            &[CommitOp::TablePatch {
                table: "agent_chat_watermarks".into(),
                pk: SqlVal::Text(a_pk),
                fields: BTreeMap::from([("scope_id".into(), SqlVal::Text("channel:main".into()))]),
                actor: ALICE_WORKER.into(),
                silent: true,
            }],
        )
        .is_err());

    // Strictness preserved on tags, scope_id:* prefix, policy:* bodies, event payload, and downgrades.
    assert!(aw1_a
        .store()
        .node_put(&aw1, put_req("bad-1", &["scope_id:bad:id"], json!({})))
        .is_err());
    assert!(aw1_a
        .store()
        .node_put(
            &aw1,
            put_req("bad-2", &[], json!({"scope_id": "scope_id:proj-b"}))
        )
        .is_err());
    assert!(aw1_a
        .store()
        .node_put(&aw1, put_req("bad-3", &[], json!({"scope_id": "proj-b"})))
        .is_err());
    assert!(aw1_a
        .store()
        .emit_event(
            &aw1,
            "doc.note",
            "t",
            Some(json!({"scope_id": "thread:t1"}))
        )
        .is_err());
    assert!(store
        .node_put(
            &alice,
            put_req("policy:x", &["policy"], json!({"scope_id": "thread:t1"}))
        )
        .is_err());
    aw1_a
        .store()
        .node_put(
            &aw1,
            put_req("canon-a", &["doc"], json!({"scope_id": "proj-a"})),
        )
        .unwrap();
    assert!(aw1_a
        .store()
        .node_patch(&aw1, "canon-a", json!({"scope_id": "thread:t1"}), None)
        .is_err());
    assert!(aw1_a
        .store()
        .node_put(
            &aw1,
            put_req("canon-a", &["doc"], json!({"scope_id": "thread:t1"}))
        )
        .is_err());
    // Revoking bob in store_members immediately blocks bob's policy:scope:proj-b writes.
    store
        .commit_as(
            &store_caller(),
            &[],
            &[CommitOp::TablePatch {
                table: StoreMember::SCHEMA.name.into(),
                pk: SqlVal::Text(BOB.into()),
                fields: BTreeMap::from([("status".into(), SqlVal::Text("revoked".into()))]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    assert!(store
        .put_scope_policy(&bob, "proj-b", "shell", json!({}))
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seeded_multi_user_events_page_and_rpc_child_rbac_e2e() {
    let store = in_memory_store();
    let docs = compose_policy_docs(DEFAULT_SEED_PROFILE, &[]).expect("compose oss policy docs");
    seed_policy_docs_into_store(
        &store,
        &store_caller(),
        &docs,
        &SeedApplyOpts {
            profile: DEFAULT_SEED_PROFILE.into(),
            dry_run: false,
            owner: Some(ALICE.into()),
        },
    )
    .expect("seed multi-user store");
    ensure_store_members_table(&store).unwrap();
    let now_ms = store.now_ms();
    store
        .table_put(
            &store_caller(),
            &StoreMember::new(
                BOB,
                StoreMemberRole::Member,
                StoreMemberStatus::Active,
                now_ms,
            ),
            None,
            false,
        )
        .expect("insert active member bob");

    let alice = Caller::raw(ALICE);
    let bob = Caller::raw(BOB);
    let decl_auth = store
        .declarative_policy_read_authorizer()
        .expect("read authorizer");
    let secret = ScopeSigningSecret::from_bytes(TEST_SECRET);

    store.create_scope(&alice, "proj-a", ALICE).unwrap();
    store.create_scope(&alice, "proj-b", ALICE).unwrap();
    let a_pub = store
        .node_put(
            &alice,
            put_req("a-pub", &["note", "scope_id:proj-a"], json!({"msg": "hi"})),
        )
        .unwrap();
    let a_oo = store
        .node_put(
            &alice,
            put_req(
                "a-owner-only",
                &["note", "scope_id:proj-a", "visibility:owner_only"],
                json!({"msg": "top-secret"}),
            ),
        )
        .unwrap();
    let b_doc = store
        .node_put(
            &alice,
            put_req("b-doc", &["note", "scope_id:proj-b"], json!({"msg": "b"})),
        )
        .unwrap();

    let spec_a = TurnScopeSpec::for_scope("proj-a").unwrap();
    let alice_a =
        TurnScopeSession::bind_store(store.clone(), ALICE, &spec_a, secret.clone()).unwrap();
    let aw1_a =
        TurnScopeSession::bind_store(store.clone(), ALICE_WORKER, &spec_a, secret.clone()).unwrap();
    let bob_a = TurnScopeSession::bind_store(store.clone(), BOB, &spec_a, secret.clone()).unwrap();
    let bw1_a =
        TurnScopeSession::bind_store(store.clone(), BOB_WORKER, &spec_a, secret.clone()).unwrap();

    // P2-2: multi-user attenuation enforces owned agent namespaces.
    assert!(alice_a
        .attenuate_child(&ChildScopeRequest {
            actor: BOB_WORKER.into(),
            ..Default::default()
        })
        .is_err());
    assert!(aw1_a
        .attenuate_child(&ChildScopeRequest {
            actor: BOB_WORKER.into(),
            ..Default::default()
        })
        .is_err());
    assert!(aw1_a
        .attenuate_child(&ChildScopeRequest {
            actor: "agent:team".into(),
            ..Default::default()
        })
        .is_err());
    assert!(alice_a
        .attenuate_child(&ChildScopeRequest {
            actor: "agent:alice--child".into(),
            ..Default::default()
        })
        .is_ok());

    // P1-1: query_visible_events_page with a cold/invalidated cache and no "default" scope
    // must NOT poison the shared DeclarativePolicyEngine cache or leak owner_only/proj-b events.
    let wrapped_aw1 = wrap_host_swarm_store(aw1_a.store().clone());
    let wrapped_bob = wrap_host_swarm_store(bob_a.store().clone());
    let wrapped_bw1 = wrap_host_swarm_store(bw1_a.store().clone());
    decl_auth.invalidate_all();
    let aw1_page = DefaultSwarmStoreHost
        .query_visible_events_page(
            wrapped_aw1.as_ref(),
            ALICE_WORKER,
            &EventsPageQuery::default(),
            None,
        )
        .expect("aw1 events page");
    assert!(aw1_page.events.iter().any(|e| e.target.contains("a-pub")));
    assert!(aw1_page
        .events
        .iter()
        .all(|e| !e.target.contains("b-doc") && !e.target.contains("a-owner-only")));
    let post_page_err = store
        .node_put(&bob, put_req("policy:custom", &["custom"], json!({"v": 1})))
        .expect_err("shared policy cache must not be poisoned after scoped events page");
    assert!(
        post_page_err.contains("permission denied"),
        "{post_page_err}"
    );

    // Paged query with omit_payload_body + non-owner human bob hides owner_only and strips body.
    decl_auth.invalidate_all();
    let bob_page = DefaultSwarmStoreHost
        .query_visible_events_page(
            wrapped_bob.as_ref(),
            BOB,
            &EventsPageQuery {
                omit_payload_body: true,
                ..Default::default()
            },
            None,
        )
        .expect("bob events page");
    assert!(bob_page.events.iter().any(|e| e.target.contains("a-pub")));
    assert!(bob_page
        .events
        .iter()
        .all(|e| !e.target.contains("a-owner-only") && e.payload.get("body").is_none()));

    // P2-4: store_read_authorizer pins reads to raw backend and composes ScopeReadAuthorizer;
    // ScopedSwarmStoreHost::mint_socket_principal_token returns None.
    let scoped_host = ScopedSwarmStoreHost::for_spec(spec_a, secret.clone());
    assert!(scoped_host
        .mint_socket_principal_token(Some(Path::new("/tmp/nonexistent.sock")), None, "agent:c")
        .is_none());
    let pinned_aw1 = DefaultSwarmStoreHost
        .store_read_authorizer(&wrapped_aw1)
        .expect("pinned authorizer");
    let empty_read = |_: StoreRead| Ok(StoreReadResult::Node(None));
    decl_auth.invalidate_all();
    let aw1_ctx = ReadAuthContext {
        principal: ALICE_WORKER.into(),
        is_human: false,
    };
    assert!(pinned_aw1
        .can_read_node(&aw1_ctx, &a_pub, Some(&empty_read))
        .unwrap());
    assert!(!pinned_aw1
        .can_read_node(&aw1_ctx, &b_doc, Some(&empty_read))
        .unwrap());
    let pinned_bob = DefaultSwarmStoreHost
        .store_read_authorizer(&wrapped_bob)
        .expect("pinned bob authorizer");
    let bob_ctx = ReadAuthContext {
        principal: BOB.into(),
        is_human: true,
    };
    assert!(!pinned_bob
        .can_read_node(&bob_ctx, &a_oo, Some(&empty_read))
        .unwrap());
    assert!(store
        .node_put(
            &bob,
            put_req("policy:custom-2", &["custom"], json!({"v": 2}))
        )
        .is_err());

    // P2-1: write-only scope fails fast in open_inproc_child_store.
    let wo_spec = TurnScopeSpec::new("proj-a", BTreeSet::new(), scopes(&["proj-a"]), 600).unwrap();
    let wo_sess =
        TurnScopeSession::bind_store(store.clone(), ALICE_WORKER, &wo_spec, secret.clone())
            .unwrap();
    let wrapped_wo = wrap_host_swarm_store(wo_sess.store().clone());
    let rpc_secret = [0x55; 32];
    let wo_tok = mint_store_auth_token(&rpc_secret, Some("inproc"), ALICE_WORKER).unwrap();
    let wo_err = scoped_host
        .open_inproc_child_store(&InprocChildStoreReq {
            target_store: &wrapped_wo,
            secret: rpc_secret,
            scope: "inproc",
            child_token: &wo_tok,
            canonical_principal: ALICE_WORKER,
            read_only: false,
            configure_swarm: false,
            parent_stop: None,
        })
        .err()
        .expect("write-only RPC child must fail fast");
    assert!(wo_err.contains("write-only"), "{wo_err}");

    // P1-2: scoped RPC children without "default" keep multi-user RBAC, owner_only, and
    // controller revocation enforced against the raw backend without exposing store:meta/store_members.
    let bob_child_id = "agent:bob--child";
    decl_auth.invalidate_all();
    let host_c = Arc::clone(&scoped_host);
    let wb_c = Arc::clone(&wrapped_bob);
    let (bob_rpc, bob_child_rpc) = tokio::task::spawn_blocking(move || {
        let bob_tok = mint_store_auth_token(&rpc_secret, Some("inproc"), BOB).unwrap();
        let bob_rpc = host_c
            .open_inproc_child_store(&InprocChildStoreReq {
                target_store: &wb_c,
                secret: rpc_secret,
                scope: "inproc",
                child_token: &bob_tok,
                canonical_principal: BOB,
                read_only: false,
                configure_swarm: false,
                parent_stop: None,
            })
            .expect("open bob scoped rpc child");
        assert!(bob_rpc.node_get("a-pub").unwrap().is_some());
        assert!(
            bob_rpc.node_get("a-owner-only").is_err(),
            "non-owner Member RPC child must be denied visibility:owner_only"
        );
        assert!(bob_rpc.node_get("store:meta").unwrap().is_none());
        assert!(
            bob_rpc
                .read(StoreRead::TableQuery {
                    table: StoreMember::SCHEMA.name.into(),
                    query: TableQuery::new(),
                })
                .is_err(),
            "store_members must be inaccessible to non-default scoped RPC child"
        );
        assert!(
            bob_rpc.ensure_table(&StoreMember::SCHEMA).is_err(),
            "non-default scoped RPC child must not ensure store_members"
        );
        let at_err = bob_rpc
            .read(StoreRead::TableQuery {
                table: "access_tokens".into(),
                query: TableQuery::new(),
            })
            .expect_err(
                "default RESTRICTED_AGENT_TABLES must stay restricted on non-default scoped RPC child",
            );
        assert!(at_err.contains("permission denied"), "{at_err}");

        let bc_tok = mint_store_auth_token(&rpc_secret, Some("inproc"), bob_child_id).unwrap();
        let bc_rpc = host_c
            .open_inproc_child_store(&InprocChildStoreReq {
                target_store: &wb_c,
                secret: rpc_secret,
                scope: "inproc",
                child_token: &bc_tok,
                canonical_principal: bob_child_id,
                read_only: false,
                configure_swarm: false,
                parent_stop: None,
            })
            .expect("open active agent:bob--child scoped rpc child");
        assert!(bc_rpc.node_get("a-pub").unwrap().is_some());
        bc_rpc
            .node_put(
                &Caller::raw(bob_child_id),
                put_req("bob-child-a", &["note"], json!({"ok": true})),
            )
            .expect("active agent:bob--child writes in proj-a");

        // P2-1: narrowing an opened RPC child to a strict '/'-child write scope fails fast.
        let mut narrow_ctx = Context::default();
        narrow_ctx.set_trusted(TRUSTED_SCOPE_ID, "proj-a/turn-2");
        let narrow_err = host_c
            .bind_inproc_child_store(
                &mut narrow_ctx,
                &mut Context::default(),
                BindInprocChildStoreReq {
                    alias: "primary".into(),
                    child_store: Arc::clone(&bc_rpc),
                    child_caller: Caller::raw(bob_child_id),
                    bare_principal: "bob--child".into(),
                    canonical_principal: bob_child_id.into(),
                    role: None,
                    mode: StoreAccessMode::Rw,
                    primary_target: Some(":inproc:".into()),
                    primary_path: None,
                },
            )
            .err()
            .expect("RPC child cannot narrow to strict child write scope");
        assert!(
            narrow_err.contains("strict child write scope"),
            "{narrow_err}"
        );
        (bob_rpc, bc_rpc)
    })
    .await
    .unwrap();

    // Shared policy cache still intact after cold RPC child reads.
    assert!(store
        .node_put(
            &bob,
            put_req("policy:custom-3", &["custom"], json!({"v": 3}))
        )
        .is_err());

    // Revoke human:bob in store_members -> both P1-1 events page and P1-2 RPC children fail closed!
    store
        .commit_as(
            &store_caller(),
            &[],
            &[CommitOp::TablePatch {
                table: StoreMember::SCHEMA.name.into(),
                pk: SqlVal::Text(BOB.into()),
                fields: BTreeMap::from([("status".into(), SqlVal::Text("revoked".into()))]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();

    let revoked_bob_page = DefaultSwarmStoreHost
        .query_visible_events_page(wrapped_bob.as_ref(), BOB, &EventsPageQuery::default(), None)
        .expect("revoked bob events page");
    assert!(
        revoked_bob_page.events.is_empty(),
        "revoked member must see 0 events, got {:?}",
        revoked_bob_page.events
    );
    let revoked_bw1_page = DefaultSwarmStoreHost
        .query_visible_events_page(
            wrapped_bw1.as_ref(),
            BOB_WORKER,
            &EventsPageQuery::default(),
            None,
        )
        .expect("revoked bob worker events page");
    assert!(
        revoked_bw1_page.events.is_empty(),
        "agent of revoked controller must see 0 events, got {:?}",
        revoked_bw1_page.events
    );

    tokio::task::spawn_blocking(move || {
        assert!(
            bob_child_rpc.node_get("a-pub").is_err(),
            "revoked controller must block live agent:bob--child RPC read"
        );
        assert!(
            bob_rpc.node_get("a-pub").is_err(),
            "revoked member must block live human:bob RPC read"
        );
        let bc_tok2 = mint_store_auth_token(&rpc_secret, Some("inproc"), bob_child_id).unwrap();
        assert!(
            scoped_host
                .open_inproc_child_store(&InprocChildStoreReq {
                    target_store: &wrapped_bob,
                    secret: rpc_secret,
                    scope: "inproc",
                    child_token: &bc_tok2,
                    canonical_principal: bob_child_id,
                    read_only: false,
                    configure_swarm: false,
                    parent_stop: None,
                })
                .is_err(),
            "opening RPC child for agent of revoked controller must fail closed"
        );
    })
    .await
    .unwrap();
}

/// Runs `imp run` once with a scripted model that makes `calls` on its first step, and returns
/// each tool's output as JSON text.
#[cfg(unix)]
fn run_scripted_tool_calls(dir: &Path, db: &Path, scope: Option<&str>, calls: &Value) -> Vec<String> {
    let run = tempfile::tempdir_in(dir).expect("run dir");
    let at = |name: &str| run.path().join(name);
    let steps: Vec<Value> = calls
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, c)| json!({ "id": format!("c{i}"), "name": c[0], "args": c[1] }))
        .collect();
    fs::write(at("step0"), format!("{}\n", json!({ "calls": steps }))).unwrap();
    fs::write(at("step1"), "{\"text\":\"done\"}\n").unwrap();
    fs::write(
        at("model.sh"),
        "cd \"$(dirname \"$0\")\" || exit 1\n\
         if [ -e request0 ]; then cat >request1; cat step1; else cat >request0; cat step0; fi\n",
    )
    .unwrap();
    let cfg = at("config.toml");
    fs::write(
        &cfg,
        format!("[models]\ncmd = \"/bin/sh {}\"\ntimeout_secs = 30\n", at("model.sh").display()),
    )
    .unwrap();

    let (cfg_s, db_s) = (cfg.to_str().unwrap(), db.to_str().unwrap());
    let sec_hex = hex::encode(TEST_SECRET);
    let mut args = vec!["--config", cfg_s, "run", "-p", "go", "--state", db_s];
    let mut envs = vec![(STORE_ADMIN_TOKEN_ENV, sec_hex.as_str())];
    if let Some(tok) = scope {
        args.extend(["--scope-id", "proj-a", "--scope-token-env", "TURN_SCOPE_TOKEN"]);
        envs.push(("TURN_SCOPE_TOKEN", tok));
    }
    run_imp_ok(&dir.join("home"), &dir.join("state"), &args, &envs);

    let req: Value = serde_json::from_str(&fs::read_to_string(at("request1")).unwrap()).unwrap();
    let outputs: Vec<String> = req["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|m| m["results"].as_array())
        .flatten()
        .map(|r| r["output"].to_string())
        .collect();
    assert_eq!(outputs.len(), steps.len(), "one result per call: {outputs:?}");
    outputs
}

/// A scope-bound `imp run` starts with every default package on, and neither the packages' tools
/// nor telemetry reach anything outside its Scope.
#[cfg(unix)]
#[test]
fn scoped_run_keeps_default_packages_inside_the_scope() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let (home, state) = (dir.join("home"), dir.join("state"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let sec_hex = hex::encode(TEST_SECRET);
    let setup = |db: &Path| -> String {
        let db_s = db.to_str().unwrap();
        run_imp_ok(&home, &state, &["state", "seed", "--state", db_s, "--owner", "human:owner"], &[]);
        run_imp_ok(&home, &state, &["state", "scope", "create", "proj-a", "--state", db_s], &[]);
        let minted = run_imp_ok(
            &home,
            &state,
            &[
                "state", "scope", "mint", "--actor", "agent:agent", "--read", "proj-a", "--write",
                "proj-a", "--state", db_s, "--secret-env", "SIGN", "--json",
            ],
            &[("SIGN", &sec_hex)],
        );
        serde_json::from_str::<ScopeTokenResponse>(&minted).expect("minted token").token
    };
    let create = json!([
        ["task_create", { "title": "OUTSIDE" }],
        ["knowledge_create", { "title": "OUTSIDE", "body": "OUTSIDE" }],
        ["feedback_submit", { "title": "OUTSIDE", "body": "OUTSIDE" }],
        ["automation.create", {
            "title": "OUTSIDE",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "return { fire: true };" },
            "do": { "kind": "program", "code": "return 1;" }
        }],
    ]);

    // An ordinary run fills the unscoped part of the Store through the same tools.
    let db = dir.join("store.db");
    let token = setup(&db);
    for out in run_scripted_tool_calls(dir, &db, None, &create) {
        assert!(out.starts_with("{\"Ok\"") && out.contains("OUTSIDE"), "{out}");
    }
    let snapshot = || -> Vec<(String, u64, String)> {
        let store = open_sqlite_via_imp_stdio(&home, &state, &db, true);
        let mut rows: Vec<_> = store
            .node_query(Default::default())
            .expect("query nodes")
            .into_iter()
            .filter(|n| n.body.to_string().contains("OUTSIDE"))
            .map(|n| (n.id, n.version, n.body.to_string()))
            .collect();
        rows.sort();
        rows
    };
    let before = snapshot();
    assert!(before.len() >= 4, "{before:?}");
    let task_id = before.iter().find(|r| r.0.starts_with("task-")).expect("task node").0.clone();

    // The scoped agent cannot see, change, or add to any of it.
    let reads = json!([
        ["task_list", { "view": "all" }],
        ["task_get", { "task_id": task_id }],
        ["knowledge_search", { "query": "OUTSIDE" }],
        ["feedback_list", {}],
        ["automation.list", {}],
        ["node_get", { "id": task_id }],
        ["node_query", { "tags": ["task"] }],
        ["task_list", { "store": db }],
    ]);
    for (call, out) in
        reads.as_array().unwrap().iter().zip(run_scripted_tool_calls(dir, &db, Some(&token), &reads))
    {
        assert!(!out.contains("OUTSIDE"), "{call} leaked: {out}");
    }
    let mut writes = create.as_array().unwrap().clone();
    writes.push(json!(["task_update", { "task_id": task_id, "title": "CHANGED" }]));
    writes.push(json!(["node_put", { "id": task_id, "tags": ["task"], "body": { "title": "CHANGED" } }]));
    // A run is stopped after three refusals in a row, so try two at a time.
    for batch in writes.chunks(2) {
        let outs = run_scripted_tool_calls(dir, &db, Some(&token), &json!(batch));
        for (call, out) in batch.iter().zip(outs) {
            assert!(out.starts_with("{\"Err\""), "{call} was accepted: {out}");
        }
    }
    assert_eq!(snapshot(), before);

    // Usage telemetry lives in a sibling database with no scopes, so a scoped run never makes one.
    let usage = |db: &Path| db.with_file_name("telemetry.db").exists();
    assert!(usage(&db), "the ordinary run records usage");
    fs::create_dir(dir.join("fresh")).unwrap();
    let fresh = dir.join("fresh/store.db");
    let token = setup(&fresh);
    run_scripted_tool_calls(dir, &fresh, Some(&token), &reads);
    assert!(!usage(&fresh), "a scoped run opened telemetry.db");
}
