//! Unit and end-to-end integration tests for `safe_shell` `[safe_shell:network_blocked]` hints,
//! live read-only `net:<domain>` `tool_grants` lookup and scoped `network_namespace` lift,
//! single-use `allow_once` consumption, `LoopBreaker` anti-stall handling, and restricted
//! no-`CLONE_NEWNET` container fallback.

#[path = "../../../imp/src/net_authorizer.rs"]
mod net_authorizer;

use async_trait::async_trait;
use impromptu_core::plugin::{GroupConfigEntry, HelloParams, HostContext, CORE_PLUGIN_RPC_VERSION};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer};
use impromptu_core::tool::ToolAuthorizer as CoreToolAuthorizer;
use net_authorizer::StoreNetAuthorizer;
use impromptu_core::{CancellationToken, Context, Event, EventQueue, Input};
use impromptu_services::input_bridge::store_get_input_handler;
use impromptu_services::tool_access::{
    ensure_tool_grant_table, grant_tool_access, new_session_grant_cache,
    register_request_tool_access, resolve_tool_access_inbox_node, revoke_tool_grant,
    store_runtime_allow, AoDDecision, GrantToolAccessReq, ToolAccessPolicy, ToolAccessRuntime,
    ToolGrant, ToolGrantEffect, ToolProjectionSpec,
};
use impromptu_services::{ToolPolicy, INBOX_KIND_TOOL_ACCESS_REQUEST};
use impromptu_shell::net_access::{
    net_deny_matches_target, net_grant_covers_target, normalize_net_grant_target,
};
use impromptu_shell::{
    builtin_plugin_spec, extract_command_net_targets, format_network_blocked_hint,
    network_namespace_active, probe_sandbox_capabilities, scrub_command_preview,
    wrap_command_in_sandbox, BashExecOutput, BashExecRequest, BashOperations, LoopBreaker,
    LoopBreakerState, NetGrantDecision, NetGrantResolver, NetworkBlockedHintInput, SafeShell,
    SandboxCapabilities, SandboxConfig, Shell, ShellRuntime, ShellSandbox, MAX_TOOL_OUTPUT_BYTES,
    SAFE_SHELL_NETWORK_BLOCKED_PREFIX,
};
use impromptu_store::{
    build_store_registry_with_auth, human_caller, mint_store_auth_token,
    resolve_shared_store_socket_path, socket_admin_token_path, write_admin_token_file,
    AttachedStore, CommitError, CommitOp, CommitResult, Handle, MemoryBackend, NodeQuery,
    OpenedStore, Precondition, Store, StoreBackend, StoreOpenParams, StoreRead, StoreReadResult,
    StoreServerAuth, StoreServerOpener, StoreSubscription, TableSchema, TableSpec,
    DEFAULT_STORE_ALIAS, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ToolCall, ToolResult};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

struct RecordingShellBackend {
    enforces_netns: bool,
    calls: Arc<Mutex<Vec<BashExecRequest>>>,
    next_isolated_output: Mutex<Option<BashExecOutput>>,
    next_lifted_output: Mutex<Option<BashExecOutput>>,
}

impl RecordingShellBackend {
    fn new(enforces_netns: bool) -> Self {
        Self {
            enforces_netns,
            calls: Arc::default(),
            next_isolated_output: Mutex::new(None),
            next_lifted_output: Mutex::new(None),
        }
    }

    fn set_next_isolated(&self, out: BashExecOutput) {
        *self.next_isolated_output.lock().unwrap() = Some(out);
    }

    fn set_next_lifted(&self, out: BashExecOutput) {
        *self.next_lifted_output.lock().unwrap() = Some(out);
    }

    fn last_sandbox(&self) -> SandboxConfig {
        self.calls.lock().unwrap().last().expect("recorded call").sandbox.clone()
    }
}

#[async_trait]
impl BashOperations for RecordingShellBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        let isolated = req.sandbox.network_namespace;
        let cmd = req.command.clone();
        self.calls.lock().unwrap().push(req);
        if isolated {
            if let Some(custom) = self.next_isolated_output.lock().unwrap().take() {
                return Ok(custom);
            }
            let first_host = extract_command_net_targets(&cmd)
                .hosts
                .into_iter()
                .next()
                .unwrap_or_else(|| "unknown.invalid".into());
            Ok(BashExecOutput {
                exit_code: 6,
                stdout: String::new(),
                stderr: format!("curl: (6) Could not resolve host: {first_host}\n"),
            })
        } else {
            if let Some(custom) = self.next_lifted_output.lock().unwrap().take() {
                return Ok(custom);
            }
            Ok(BashExecOutput {
                exit_code: 0,
                stdout: "network-ok\n".into(),
                stderr: String::new(),
            })
        }
    }

    fn applies_network_namespace(&self, sandbox: &SandboxConfig) -> bool {
        self.enforces_netns && sandbox.network_namespace
    }
}

struct InstrumentedBackend {
    inner: Arc<MemoryBackend>,
    fail_grant_reads: AtomicBool,
    grant_reads: AtomicUsize,
    commits: AtomicUsize,
}

impl InstrumentedBackend {
    fn new(inner: Arc<MemoryBackend>) -> Self {
        Self {
            inner,
            fail_grant_reads: AtomicBool::new(false),
            grant_reads: AtomicUsize::new(0),
            commits: AtomicUsize::new(0),
        }
    }
}

impl StoreBackend for InstrumentedBackend {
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
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit(preconditions, ops)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if matches!(&req, StoreRead::TableQuery { table, .. } if table == "tool_grants") {
            self.grant_reads.fetch_add(1, Ordering::SeqCst);
            if self.fail_grant_reads.load(Ordering::SeqCst) {
                return Err("injected tool_grants read failure".into());
            }
        }
        self.inner.read(req)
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

struct SharedMemoryOpener {
    backend: Arc<dyn StoreBackend>,
    opens: Arc<Mutex<Vec<StoreOpenParams>>>,
}

impl StoreServerOpener for SharedMemoryOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        if params.target.trim().is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "store target must be non-empty",
            ));
        }
        self.opens.lock().unwrap().push(params.clone());
        Ok(OpenedStore {
            backend: Arc::clone(&self.backend),
            backend_name: "memory".into(),
            path: None,
            shared_hooks: None,
        })
    }
}

async fn invoke_checked(
    ctx: &mut Context,
    id: &str,
    name: &str,
    args: Value,
) -> Result<String, String> {
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.invoke_tools_checked(
        vec![ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            signature: None,
        }],
        1,
        1,
        &q,
        &stop,
    )
    .await
    .expect("not preempted")
    .remove(0)
    .output
}

async fn wait_pending_aod(store: &Store) -> String {
    for _ in 0..300 {
        let nodes = store
            .node_query(NodeQuery {
                tags: vec!["inbox".into()],
                ..Default::default()
            })
            .unwrap();
        if let Some(n) = nodes.into_iter().find(|n| {
            n.body["kind"] == INBOX_KIND_TOOL_ACCESS_REQUEST && n.body["status"] == "pending"
        }) {
            return n.id;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for pending tool_access_request inbox node");
}

async fn request_and_resolve_net(
    ctx: &mut Context,
    store: &Store,
    call_id: &str,
    args: Value,
    decision: AoDDecision,
    amended_target: Option<&str>,
    ttl_secs: Option<u64>,
) -> Result<String, String> {
    let st = store.clone();
    let amended = amended_target.map(str::to_string);
    let resolver = tokio::spawn(async move {
        let inbox_id = wait_pending_aod(&st).await;
        resolve_tool_access_inbox_node(
            &st,
            &human_caller(),
            &inbox_id,
            decision,
            amended.as_deref(),
            ttl_secs,
        )
        .unwrap();
    });
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        invoke_checked(ctx, call_id, "request_tool_access", args),
    )
    .await
    .expect("request_tool_access did not unblock");
    resolver.await.unwrap();
    res
}

fn done_payload(id: &str, name: &str, out: Result<&str, &str>) -> Value {
    let ok = out.is_ok();
    let tr = ToolResult {
        id: id.into(),
        name: name.into(),
        output: out.map(str::to_owned).map_err(str::to_owned),
        parts: vec![],
    };
    json!({ "ok": ok, "result": tr })
}

#[cfg(unix)]
async fn spawn_unix_store_server(
    sock_path: &Path,
    opener: Arc<dyn StoreServerOpener>,
    auth: StoreServerAuth,
) -> (tokio_util::sync::CancellationToken, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::UnixListener::bind(sock_path).expect("bind unix store socket");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let sd = shutdown.clone();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sd.cancelled() => break,
                acc = listener.accept() => {
                    let Ok((stream, _)) = acc else { break };
                    let conn_sd = sd.child_token();
                    let reg = build_store_registry_with_auth(
                        "store",
                        Some("0.1.0"),
                        Arc::clone(&opener),
                        auth.clone(),
                        conn_sd.clone(),
                    )
                    .expect("build store registry");
                    tokio::spawn(async move {
                        let (r, w) = stream.into_split();
                        RpcPeer::serve(BufReader::new(r), w, reg, Some(conn_sd)).await;
                    });
                }
            }
        }
    });
    (shutdown, task)
}

#[test]
fn shell_net_normalization_matches_services_contract() {
    let long_label = format!("{}.example.com", "a".repeat(64));
    let long_host = format!(
        "{}.{}.{}.{}.example.com",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60),
        "d".repeat(60)
    );
    let long_wildcard = format!(
        "*.{}.{}.{}.{}.com",
        "a".repeat(62),
        "b".repeat(62),
        "c".repeat(62),
        "d".repeat(62)
    );
    for input in [
        "api.example.com",
        "  API.Example.COM. ",
        "https://api.example.com/repos",
        "HTTP://Api.Example.com:8443/v1/items?token=abc#top",
        "*.example.com",
        "*.Sub.Example.COM.",
        "localhost",
        "93.184.216.34",
        "2001:0DB8::1",
        "https://[2001:0db8::1]:443/health",
        "bücher.example",
        "",
        "*",
        "*.com",
        "foo*bar.com",
        "a.*.example.com",
        "*.*.example.com",
        "*.168.1.1",
        "api?.example.com",
        "api[0].example.com",
        "[2001:db8::1]",
        "https://user:pass@example.com",
        "ftp://user:pass@example.com/file",
        "user@example.com",
        "api.example.com/repos",
        "api.example.com:443",
        "file:///etc/passwd",
        "https://evil.example\\@good.example/",
        "https://ex%61mple.com/",
        "https://0x7f000001/",
        "127.1",
        "example.123",
        "example..com",
        "-bad.example.com",
        "bad_host.example.com",
        "api.example.com\n",
        long_label.as_str(),
        long_host.as_str(),
        long_wildcard.as_str(),
    ] {
        let shell_res = normalize_net_grant_target(input);
        let svc_res = impromptu_services::normalize_net_grant_target(input);
        assert_eq!(shell_res.as_ref().ok(), svc_res.as_ref().ok(), "input={input:?}");
        if let Err(err) = shell_res {
            assert!(!err.contains("user:pass"), "userinfo leaked for {input:?}: {err}");
        }
    }

    for (pat, tgt) in [
        ("*.example.com", "a.example.com"),
        ("*.example.com", "a.b.example.com"),
        ("*.example.com", "example.com"),
        ("*.example.com", "badexample.com"),
        ("*.example.com", "*.sub.example.com"),
        ("example.com", "example.com"),
        ("example.com", "a.example.com"),
        ("*", "example.com"),
        ("*.com", "api.example.com"),
        ("foo*bar.com", "fooxbar.com"),
        ("*.evil*.com", "a.evil1.com"),
        ("blocked.example", "https://u:p@blocked.example/x"),
        ("blocked.example", "bad host with spaces"),
        ("secret.example.com", "*.example.com"),
        ("2001:0db8::1", "2001:db8::1"),
        ("xn--bcher-kva.example", "bücher.example"),
    ] {
        assert_eq!(
            net_grant_covers_target(pat, tgt),
            impromptu_services::net_grant_covers_target(pat, tgt),
            "allow parity ({pat}, {tgt})"
        );
        assert_eq!(
            net_deny_matches_target(pat, tgt),
            impromptu_services::net_deny_matches_target(pat, tgt),
            "deny parity ({pat}, {tgt})"
        );
    }
}

#[test]
fn shell_net_host_extraction_and_command_scrubbing() {
    let hosts_of = |items: &[&str]| -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    };

    for (cmd, want) in [
        (
            "curl -fsSL -o out.json -H \"Authorization: Bearer $TOK\" https://api.example.com/v1 > log.txt 2>&1",
            vec!["api.example.com"],
        ),
        (
            "curl -fsSLo archive.tar.gz --url 'https://dl.example.com/a?x=1,2&y=3'",
            vec!["dl.example.com"],
        ),
        (
            "curl https://a.example && (curl https://b.example | curl -d @- https://c.example)",
            vec!["a.example", "b.example", "c.example"],
        ),
        (
            "out=$(curl -fsSL https://a.example) && diff <(curl https://b.example) <(echo `curl https://c.example`)",
            vec!["a.example", "b.example", "c.example"],
        ),
        (
            "{ curl https://a.example; bash -c 'wget -O page.html https://b.example/p'; }",
            vec!["a.example", "b.example"],
        ),
        (
            "curl -x http://proxy.example:8080 --connect-to a.example:443:b.example:443 https://a.example",
            vec!["a.example", "b.example", "proxy.example"],
        ),
        (
            "HTTPS_PROXY=http://proxy.example:3128 curl https://a.example",
            vec!["a.example", "proxy.example"],
        ),
        (
            "git clone --depth 1 git@repo.example:org/proj.git local.dir",
            vec!["repo.example"],
        ),
        (
            "ssh -p 2222 -J jump1.example,jump2.example -oHostName=real.example user@alias.example 'ls -la'",
            vec!["alias.example", "jump1.example", "jump2.example", "real.example"],
        ),
        (
            "scp -P 22 local.txt user@files.example:/srv/out.txt",
            vec!["files.example"],
        ),
        (
            "nc -zw2 [2001:0db8::1] 443 && exec 3<>/dev/tcp/raw.example/80",
            vec!["2001:db8::1", "raw.example"],
        ),
        (
            "curl -fsSL https://bücher.example/index",
            vec!["xn--bcher-kva.example"],
        ),
        (
            "python3 -c \"import urllib.request; urllib.request.urlopen('https://py.example/v1')\"",
            vec!["py.example"],
        ),
        (
            "pip install --index-url https://pypi.example/simple demo",
            vec!["pypi.example"],
        ),
        (
            "gh api --hostname gh.example /repos/o/r",
            vec!["gh.example"],
        ),
        ("curl evil.example/https://a.example", vec!["evil.example"]),
        ("scp local.txt evil.example:foo@a.example", vec!["evil.example"]),
        ("sudo -n curl https://a.example && time -p ssh -s b.example sftp", vec!["a.example", "b.example"]),
        ("cat file:///etc/hosts && echo sqlite:///var/db", vec![]),
        ("curl --version && cargo test && git status", vec![]),
    ] {
        let got = extract_command_net_targets(cmd);
        assert!(!got.ambiguous, "unexpected ambiguous for {cmd:?}: {got:?}");
        assert_eq!(got.hosts, hosts_of(&want), "cmd={cmd:?}");
    }

    // Dynamic, expanded, brace-globbed, malformed, or implicit-remote targets MUST fail closed.
    for bad in [
        "curl \"$URL\"",
        "curl https://a.example && curl https://$OTHER/x",
        "curl \"https://a.example/items/$ID\"",
        "curl https://a.example{,.evil.example}/x",
        "curl \"https://a.example{,.evil.example}/x\"",
        "curl \"https://a[1-2].example/x\"",
        "curl \"$(echo https://a.example)\"",
        "curl `echo https://a.example`",
        "curl -K cfg.txt https://a.example",
        "curl https://0x7f000001/",
        "curl 'https://evil.example\\@a.example/'",
        "curl \"https://evil.example\\@a.example/\"",
        "curl https://evil.example\\\\@a.example/",
        "curl 'https://a@b@c.example/'",
        "curl --expand-url '{{u}}' https://a.example",
        "env -S 'curl https://b.example' https://a.example",
        "git -ccore.sshCommand='ssh b.example' clone https://a.example/r.git",
        "git fetch --multiple https://a.example origin",
        "git fetch origin https://a.example",
        "rsync -e 'ssh -J b.example' a.example:/x .",
        "curl https://a.example && git fetch origin",
        "curl https://a.example && cargo fetch",
        "curl https://a.example && npm install pkg",
        "curl https://a.example && pip install pkg",
        "curl https://a.example && gh pr list",
        "curl https://a.example && socat - TCP:b.example:80",
        "echo https://a.example | xargs curl",
        "ssh -o ProxyCommand='nc b.example 22' a.example",
        "ssh -F custom_cfg a.example",
        "wget -e https_proxy=http://b.example https://a.example",
        "GIT_SSH_COMMAND='ssh b.example' git clone https://a.example/r.git",
        "export HTTPS_PROXY=$P; curl https://a.example",
        "c=curl; $c https://a.example",
        "curl 'https://a.example",
        "curl https://a.example && (curl https://b.example",
    ] {
        let got = extract_command_net_targets(bad);
        assert!(got.ambiguous, "expected ambiguous=true for {bad:?}, got {got:?}");
    }

    // Command preview strips userinfo, query strings, fragments, control chars, and inline secrets.
    let scrubbed = scrub_command_preview(
        "  curl -fsSL\n'https://alice:s3cr3t@api.example.com/v1/data?a=1,2&token=topsecret#frag' && curl https://bob:pw@b.example/p?k=v\\&sig=xyz&&echo ok  ",
    );
    assert_eq!(
        scrubbed,
        "curl -fsSL 'https://api.example.com/v1/data' && curl https://b.example/p&&echo ok"
    );
    assert_eq!(
        scrub_command_preview("curl https://alice:p\\@ss@api.example.com/v1"),
        "curl https://api.example.com/v1"
    );
    let bearer = scrub_command_preview(
        "curl -H 'Authorization: Bearer supersecret_token_12345' https://api.example.com/v1",
    );
    assert!(!bearer.contains("supersecret_token_12345"), "got: {bearer}");
    assert!(bearer.contains("[REDACTED]"), "got: {bearer}");
    let huge = format!("curl https://u:p@api.example.com/{}?secret=1", "a".repeat(800));
    let capped = scrub_command_preview(&huge);
    assert_eq!(capped.chars().count(), 512);
    assert!(capped.ends_with('…'));
    assert!(!capped.contains("u:p") && !capped.contains("secret"));
}

#[test]
fn shell_net_hint_signatures_variants_and_no_false_positives() {
    let hint_for = |cmd: &str, code: i32, stdout: &str, stderr: &str, netns: bool| {
        let targets = extract_command_net_targets(cmd);
        let decision = NetGrantDecision {
            unapproved_hosts: targets.hosts,
            ambiguous: targets.ambiguous,
            ..Default::default()
        };
        format_network_blocked_hint(NetworkBlockedHintInput {
            command: cmd,
            exit_code: code,
            stdout,
            stderr,
            netns_applied: netns,
            decision: &decision,
        })
    };

    // Network-isolation signatures across curl/wget/git/gh/cargo/npm/pip/python/ssh/fetch.
    for (cmd, code, stderr, want_host) in [
        ("curl -s https://u:p@api.example.com/v1?key=sec#h", 6, "", "api.example.com"),
        ("curl -s https://api.example.com/v1", 7, "", "api.example.com"),
        (
            "wget https://dl.example.com/f",
            4,
            "wget: unable to resolve host address 'dl.example.com'",
            "dl.example.com",
        ),
        (
            "git fetch origin",
            128,
            "fatal: unable to access 'https://tok:pw@git.example.com/o/r.git/?sig=9': Could not resolve host: git.example.com",
            "git.example.com",
        ),
        (
            "gh api /user",
            1,
            "error connecting to api.gh.example\nGet \"https://api.gh.example/user\": dial tcp: lookup api.gh.example: no such host",
            "api.gh.example",
        ),
        (
            "cargo fetch",
            101,
            "error: failed to download from https://index.crates.example/config.json\nCaused by: [6] Could not resolve hostname",
            "index.crates.example",
        ),
        (
            "npm install demo",
            1,
            "npm ERR! code ENOTFOUND\nnpm ERR! request to https://registry.npm.example/demo failed, reason: getaddrinfo ENOTFOUND registry.npm.example",
            "registry.npm.example",
        ),
        (
            "pip install demo",
            1,
            "WARNING: Retrying after connection broken by 'NewConnectionError(<HTTPSConnection(host='pypi.example', port=443)>: Failed to establish a new connection: [Errno 101] Network is unreachable)'",
            "pypi.example",
        ),
        (
            "python3 -c 'import socket; socket.getaddrinfo(\"py.example\", 443)'",
            1,
            "socket.gaierror: [Errno -3] Temporary failure in name resolution",
            "",
        ),
        (
            "ssh git@ssh.example",
            255,
            "ssh: Could not resolve hostname ssh.example: Name or service not known",
            "ssh.example",
        ),
        (
            "node -e 'fetch(\"https://js.example\")'",
            1,
            "TypeError: fetch failed\n  cause: Error: connect ENETUNREACH",
            "js.example",
        ),
    ] {
        let h = hint_for(cmd, code, "", stderr, true)
            .unwrap_or_else(|| panic!("expected hint for {cmd:?} (code={code})"));
        assert!(h.starts_with(SAFE_SHELL_NETWORK_BLOCKED_PREFIX), "got: {h}");
        assert!(!h.contains("u:p") && !h.contains("key=sec") && !h.contains("tok:pw") && !h.contains("sig=9"), "secret leaked: {h}");
        if want_host.is_empty() {
            assert!(h.contains("no literal target host could be verified"), "got: {h}");
        } else {
            assert!(
                h.contains(&format!(
                    "request_tool_access(tool=\"run_shell_command\", action=\"net\", target=\"{want_host}\", command=\""
                )),
                "missing exact escalation hint for {want_host} in: {h}"
            );
            assert!(h.contains("reason=\"<why>\")"), "got: {h}");
        }
        // Suppressed whenever network isolation was not actually applied.
        assert!(hint_for(cmd, code, "", stderr, false).is_none());
    }

    // Explicit-deny and mandatory variants.
    let deny_hint = format_network_blocked_hint(NetworkBlockedHintInput {
        command: "curl https://blocked.example",
        exit_code: 6,
        stdout: "",
        stderr: "curl: (6) Could not resolve host: blocked.example",
        netns_applied: true,
        decision: &NetGrantDecision {
            denied_hosts: BTreeSet::from(["blocked.example".into()]),
            ..Default::default()
        },
    })
    .unwrap();
    assert!(deny_hint.contains("explicit deny grant for host(s): blocked.example"));
    assert!(!deny_hint.contains("request_tool_access("));

    let mandatory_hint = format_network_blocked_hint(NetworkBlockedHintInput {
        command: "curl https://api.example.com",
        exit_code: 6,
        stdout: "",
        stderr: "curl: (6) Could not resolve host: api.example.com",
        netns_applied: true,
        decision: &NetGrantDecision {
            mandatory: true,
            ..Default::default()
        },
    })
    .unwrap();
    assert!(mandatory_hint.contains("require_network_namespace=true"));
    assert!(mandatory_hint.contains("Do not call request_tool_access"));
    assert!(!mandatory_hint.contains("request_tool_access("));

    // Suppressed on lifted invocation, exit 0, ordinary failures, and loopback-only refusals.
    assert!(format_network_blocked_hint(NetworkBlockedHintInput {
        command: "curl https://api.example.com",
        exit_code: 6,
        stdout: "",
        stderr: "curl: (6) Could not resolve host: api.example.com",
        netns_applied: true,
        decision: &NetGrantDecision {
            lifted: true,
            ..Default::default()
        },
    })
    .is_none());

    for (cmd, code, stdout, stderr) in [
        ("curl https://api.example.com", 0, "ok", "Network is unreachable"),
        ("exit 6", 6, "", ""),
        ("exit 7", 7, "", "bad"),
        ("bash -c 'if'", 2, "", "bash: -c: line 1: syntax error: unexpected end of file"),
        ("cat missing.txt", 1, "", "cat: missing.txt: No such file or directory"),
        ("python3 app.py", 1, "", "FileNotFoundError: [Errno 2] No such file or directory: 'x'"),
        ("python3 app.py", 1, "", "ModuleNotFoundError: No module named 'foo'"),
        ("cargo test", 101, "test math::adds ... FAILED\n", "error: test failed, to rerun pass `--lib`"),
        ("cargo test", 101, "assertion failed: Network is unreachable\n", "error: test failed"),
        ("tool", 1, "", "custom errno 1010 and os error 1112"),
        ("curl http://127.0.0.1:9999/health", 7, "", "curl: (7) Failed to connect to 127.0.0.1 port 9999: Connection refused"),
        ("curl http://localhost:8080/", 7, "", "curl: (7) Failed to connect to localhost port 8080: Connection refused"),
        ("curl http://[::1]:8080/", 7, "", "curl: (7) Failed to connect to ::1 port 8080: Connection refused"),
        ("mycli", 1, "", "connect /run/app.sock: connection refused"),
    ] {
        assert!(
            hint_for(cmd, code, stdout, stderr, true).is_none(),
            "false-positive hint for {cmd:?} (code={code}, stderr={stderr:?})"
        );
    }
}

#[tokio::test]
async fn shell_net_e2e_request_resolve_retry_all_decisions_and_edge_cases() {
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clock_fn = Arc::clone(&clock);
    let mem = Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || clock_fn.load(Ordering::SeqCst))),
    );
    let instrumented = Arc::new(InstrumentedBackend::new(mem));
    let store = Store::from_backend(Arc::clone(&instrumented) as Arc<dyn StoreBackend>);
    store.seed_owner("human:owner").unwrap();
    ensure_tool_grant_table(&store).unwrap();

    // SandboxConfig::default() stays unchanged.
    let def_sb = SandboxConfig::default();
    assert!(def_sb.network_namespace && !def_sb.require_network_namespace);

    let tmp = tempfile::tempdir().unwrap();
    let spill_dir = tmp.path().join("spills");
    let backend = Arc::new(RecordingShellBackend::new(true));
    let principal = "agent:worker-net";
    let session_grants = new_session_grant_cache();
    let gi = store_get_input_handler(store.clone(), principal, None);

    let mut ctx = Context::new();
    ctx.enable_memory_state();
    ctx.set_trusted("principal", json!(principal));
    ctx.extensions.insert(AttachedStore {
        alias: DEFAULT_STORE_ALIAS.into(),
        store: store.clone(),
        principal: Some(principal.into()),
        role: None,
        primary: true,
        watcher: None,
    });
    let net_auth: Arc<dyn CoreToolAuthorizer> = Arc::new(StoreNetAuthorizer::default());
    ctx.extensions.insert(net_auth);
    Shell::in_dir(tmp.path())
        .with_spill_dir(&spill_dir)
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .register(&mut ctx);
    SafeShell::in_dir(tmp.path())
        .with_sandbox(SandboxConfig {
            pid_namespace: true,
            mount_namespace: true,
            max_open_files: Some(256),
            max_cpu_secs: Some(30),
            ..SandboxConfig::default()
        })
        .register(&mut ctx)
        .unwrap();
    register_request_tool_access(
        &mut ctx,
        store.clone(),
        session_grants.clone(),
        principal,
        gi,
        BTreeSet::new(),
    );
    let policy = ToolPolicy::default()
        .allow_one_way(["run_shell_command"])
        .with_runtime_allow(store_runtime_allow(
            store.clone(),
            Some(session_grants.clone()),
            principal,
        ));
    let specs: Vec<ToolProjectionSpec> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool())
        .map(|f| ToolProjectionSpec::from_func(f, None))
        .collect();
    ctx.extensions.insert(ToolAccessPolicy::new(
        policy,
        ToolAccessRuntime::with_store(store.clone(), principal)
            .with_session_grants(session_grants)
            .with_tool_specs(specs),
    ));

    // Non-net `tool:run_shell_command` grant must NOT lift network_namespace.
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: principal.into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(600_000),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Blocked run with huge stdout -> truncated within MAX_TOOL_OUTPUT_BYTES, hint intact at tail.
    backend.set_next_isolated(BashExecOutput {
        exit_code: 6,
        stdout: "x".repeat(MAX_TOOL_OUTPUT_BYTES * 2),
        stderr: "curl: (6) Could not resolve host: once.example\n".into(),
    });
    let commits_before = instrumented.commits.load(Ordering::SeqCst);
    let blocked = invoke_checked(
        &mut ctx,
        "s1",
        "run_shell_command",
        json!({"command": "curl -fsSL 'https://u:pw@once.example/v1?token=secret#frag'"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(blocked.len() <= MAX_TOOL_OUTPUT_BYTES, "len={}", blocked.len());
    assert!(blocked.contains(
        "request_tool_access(tool=\"run_shell_command\", action=\"net\", target=\"once.example\", command=\"curl -fsSL 'https://once.example/v1'\", reason=\"<why>\")"
    ), "got: {blocked}");
    assert!(!blocked.contains("u:pw") && !blocked.contains("secret"));
    assert_eq!(instrumented.commits.load(Ordering::SeqCst), commits_before);

    // 2. allow_once: lifts exactly once (preserving pid/mount/rlimits), second call stays isolated,
    //    and zero writes occur to `tool_grants` during shell execution.
    let g_once_raw = request_and_resolve_net(
        &mut ctx,
        &store,
        "a1",
        json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "once.example",
            "command": "curl -fsSL https://once.example/v1",
            "reason": "fetch once"
        }),
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .await
    .unwrap();
    let g_once: Value = serde_json::from_str(&g_once_raw).unwrap();
    assert_eq!(g_once["status"], "granted");
    assert_eq!(g_once["one_shot"], true);
    let g_once_id = g_once["grant_id"].as_str().unwrap().to_string();

    // Mixed-domain call before spending MUST stay isolated, hint ONLY `other.example`,
    // and NOT consume `g_once` (even though stderr reports `once.example`).
    let commits_after_grant = instrumented.commits.load(Ordering::SeqCst);
    let mixed = invoke_checked(
        &mut ctx,
        "s2",
        "run_shell_command",
        json!({"command": "curl https://once.example && curl https://other.example"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(mixed.contains("Unapproved host(s): other.example."), "got: {mixed}");
    assert!(mixed.contains("target=\"other.example\""), "got: {mixed}");

    // Immediate retry for `once.example` lifts ONLY `network_namespace`.
    let retry1 = invoke_checked(
        &mut ctx,
        "s3",
        "run_shell_command",
        json!({"command": "curl -fsSL https://once.example/v1"}),
    )
    .await
    .unwrap();
    assert!(retry1.contains("exit_code: 0") && retry1.contains("network-ok"));
    let lifted_sb = backend.last_sandbox();
    assert!(!lifted_sb.network_namespace);
    assert!(lifted_sb.pid_namespace && lifted_sb.mount_namespace);
    assert_eq!(lifted_sb.max_open_files, Some(256));
    assert_eq!(lifted_sb.max_cpu_secs, Some(30));

    // Second invocation with the same `allow_once` grant stays isolated.
    let retry2 = invoke_checked(
        &mut ctx,
        "s4",
        "run_shell_command",
        json!({"command": "curl -fsSL https://once.example/v1"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(retry2.contains("Unapproved host(s): once.example."), "got: {retry2}");
    assert_eq!(instrumented.commits.load(Ordering::SeqCst), commits_after_grant);
    assert!(!store.table_get::<ToolGrant>(g_once_id.as_str()).unwrap().unwrap().revoked);

    // Re-requesting `once.example` after spending prompts cleanly (no false `already_allowed` deadlock).
    clock.fetch_add(10, Ordering::SeqCst);
    let g_once2_raw = request_and_resolve_net(
        &mut ctx,
        &store,
        "a1b",
        json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "once.example",
            "reason": "second fetch"
        }),
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .await
    .unwrap();
    let g_once2: Value = serde_json::from_str(&g_once2_raw).unwrap();
    assert_eq!(g_once2["status"], "granted");
    assert_ne!(g_once2["grant_id"], g_once["grant_id"]);

    // 3. allow_session: works across retries until expiry or revocation; lifted failure emits no hint.
    let g_sess_raw = request_and_resolve_net(
        &mut ctx,
        &store,
        "a2",
        json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "https://sess.example/api",
            "ttl_secs": 60,
            "reason": "session access"
        }),
        AoDDecision::AllowSession,
        None,
        Some(60),
    )
    .await
    .unwrap();
    let g_sess: Value = serde_json::from_str(&g_sess_raw).unwrap();
    let g_sess_id = g_sess["grant_id"].as_str().unwrap().to_string();
    for id in ["s5", "s6"] {
        let out = invoke_checked(
            &mut ctx,
            id,
            "run_shell_command",
            json!({"command": "curl https://sess.example/api"}),
        )
        .await
        .unwrap();
        assert!(!backend.last_sandbox().network_namespace);
        assert!(out.contains("exit_code: 0"));
    }
    backend.set_next_lifted(BashExecOutput {
        exit_code: 6,
        stdout: String::new(),
        stderr: "curl: (6) Could not resolve host: sess.example\n".into(),
    });
    let lifted_fail = invoke_checked(
        &mut ctx,
        "s6b",
        "run_shell_command",
        json!({"command": "curl https://sess.example/api"}),
    )
    .await
    .unwrap();
    assert!(!backend.last_sandbox().network_namespace);
    assert!(!lifted_fail.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX));

    // Store read error fails closed even with an active `allow_session` grant.
    instrumented.fail_grant_reads.store(true, Ordering::SeqCst);
    let err_out = invoke_checked(
        &mut ctx,
        "s6c",
        "run_shell_command",
        json!({"command": "curl https://sess.example/api"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(err_out.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX));
    instrumented.fail_grant_reads.store(false, Ordering::SeqCst);

    // Explicit `Deny` (even stored under bare principal `worker-net`) overrides `Allow`.
    let deny_row = grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker-net".into(),
            scope: "net:sess.example".into(),
            effect: Some(ToolGrantEffect::Deny),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    let denied_out = invoke_checked(
        &mut ctx,
        "s7",
        "run_shell_command",
        json!({"command": "curl https://once.example && (curl https://sess.example)"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(denied_out.contains("explicit deny grant for host(s): sess.example."), "got: {denied_out}");
    assert!(revoke_tool_grant(&store, &human_caller(), &deny_row.id).unwrap());

    // Revoking `allow_session` immediately restores isolation.
    assert!(revoke_tool_grant(&store, &human_caller(), &g_sess_id).unwrap());
    let revoked_out = invoke_checked(
        &mut ctx,
        "s8",
        "run_shell_command",
        json!({"command": "curl https://sess.example/api"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(revoked_out.contains("Unapproved host(s): sess.example."));

    // 4. amend: requested `*.wild.example` amended to `api.wild.example` (TTL 10s); verify expiry.
    let g_amend_raw = request_and_resolve_net(
        &mut ctx,
        &store,
        "a3",
        json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "*.wild.example",
            "reason": "fetch api"
        }),
        AoDDecision::Amend,
        Some("api.wild.example"),
        Some(10),
    )
    .await
    .unwrap();
    let g_amend: Value = serde_json::from_str(&g_amend_raw).unwrap();
    assert_eq!(g_amend["scope"], "net:api.wild.example");
    invoke_checked(&mut ctx, "s9", "run_shell_command", json!({"command": "curl https://api.wild.example"}))
        .await
        .unwrap();
    assert!(!backend.last_sandbox().network_namespace);
    let sibling = invoke_checked(
        &mut ctx,
        "s10",
        "run_shell_command",
        json!({"command": "curl https://other.wild.example"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(sibling.contains("Unapproved host(s): other.wild.example."));
    clock.fetch_add(10_000, Ordering::SeqCst);
    let expired = invoke_checked(
        &mut ctx,
        "s11",
        "run_shell_command",
        json!({"command": "curl https://api.wild.example"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(expired.contains("Unapproved host(s): api.wild.example."));

    // 5. deny: one-tap deny returns hard refusal, writes no grant, and retry stays isolated.
    let deny_err = request_and_resolve_net(
        &mut ctx,
        &store,
        "a4",
        json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "nope.example",
            "reason": "try nope"
        }),
        AoDDecision::Deny,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(deny_err.contains("[tool_policy]"), "got: {deny_err}");
    let after_deny = invoke_checked(
        &mut ctx,
        "s12",
        "run_shell_command",
        json!({"command": "curl https://nope.example"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(after_deny.contains("Unapproved host(s): nope.example."));

    // 6. Implicit-remote CLI whose stderr reveals an already-approved host asks for a literal host.
    backend.set_next_isolated(BashExecOutput {
        exit_code: 128,
        stdout: String::new(),
        stderr: "fatal: unable to access 'https://once.example/r.git/': Could not resolve host: once.example\n".into(),
    });
    let implicit_ok = invoke_checked(
        &mut ctx,
        "s13",
        "run_shell_command",
        json!({"command": "git fetch origin"}),
    )
    .await
    .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(implicit_ok.contains("no literal target host could be verified"), "got: {implicit_ok}");

    // 7. Wildcard grant covers strict subdomain, never apex; spoofed `principal` arg is rejected.
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker-net".into(),
            scope: "net:*.sub.example".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    invoke_checked(&mut ctx, "s14", "run_shell_command", json!({"command": "curl https://a.sub.example"}))
        .await
        .unwrap();
    assert!(!backend.last_sandbox().network_namespace);
    invoke_checked(&mut ctx, "s15", "run_shell_command", json!({"command": "curl https://sub.example"}))
        .await
        .unwrap();
    assert!(backend.last_sandbox().network_namespace);
    assert!(invoke_checked(
        &mut ctx,
        "s16",
        "run_shell_command",
        json!({"command": "curl https://a.sub.example", "principal": "agent:worker-net"}),
    )
    .await
    .is_err());

    // Different trusted principal on a forked context cannot use `worker-net`'s grant.
    let mut other_ctx = ctx.fork();
    other_ctx.set_trusted("principal", json!("agent:worker-other"));
    invoke_checked(&mut other_ctx, "s17", "run_shell_command", json!({"command": "curl https://a.sub.example"}))
        .await
        .unwrap();
    assert!(backend.last_sandbox().network_namespace);
}

#[tokio::test]
async fn shell_net_guards_mandatory_concurrency_opaque_hook_and_no_netns_fallback() {
    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    ensure_tool_grant_table(&store).unwrap();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:w1".into(),
            scope: "net:ok.example".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            one_shot: true,
            ..Default::default()
        },
    )
    .unwrap();

    // 1. All SafeShell guards stay enforced and never spend the `allow_once` grant.
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
    let backend = Arc::new(RecordingShellBackend::new(true));
    let resolver =
        NetGrantResolver::with_authorizer(Arc::new(StoreNetAuthorizer::with_store(store.clone())));

    let mut ctx = Context::new();
    ctx.set_trusted("principal", json!("agent:w1"));
    Shell::in_dir(&ws)
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_net_grant_resolver(resolver.clone())
        .register(&mut ctx);
    SafeShell::in_dir(&ws)
        .with_workspace_jail(true)
        .with_allow_prefixes(["curl", "cat", "kill", "rm"])
        .with_deny_prefixes(["rm"])
        .register(&mut ctx)
        .unwrap();
    for bad_cmd in [
        "curl https://ok.example && cat .env",
        "curl https://ok.example && cat ../outside.txt",
        "curl https://ok.example && kill -9 1",
        "curl https://ok.example && rm -f x",
        "curl https://ok.example && echo disallowed",
    ] {
        assert!(
            invoke_checked(&mut ctx, "g", "run_shell_command", json!({"command": bad_cmd}))
                .await
                .is_err(),
            "guard must refuse {bad_cmd:?}"
        );
    }
    assert!(backend.calls.lock().unwrap().is_empty());

    // 2. `require_network_namespace = true` NEVER lifts and NEVER spends `allow_once`.
    let req_sb = SandboxConfig {
        require_network_namespace: true,
        ..SandboxConfig::default()
    };
    let req_shell = Shell::default()
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_shell_sandbox(Arc::new(req_sb.clone()))
        .with_net_grant_resolver(resolver.clone());
    let req_fn = req_shell.tools().into_iter().find(|f| f.name == "run_shell_command").unwrap();
    let mut req_ctx = Context::new();
    req_ctx.set_trusted("principal", json!("agent:w1"));
    let req_out = req_fn
        .invoke(
            Input::new("run_shell_command", Event::new("tool", json!({"command": "curl https://ok.example"})), 1)
                .with_ctx(Arc::new(req_ctx)),
            None,
        )
        .await
        .unwrap()
        .as_text()
        .unwrap()
        .to_string();
    assert!(backend.last_sandbox().network_namespace);
    assert!(req_out.contains("require_network_namespace=true"), "got: {req_out}");
    assert!(!req_out.contains("request_tool_access("), "got: {req_out}");

    // Also verify `SafeShell` with `require_network_namespace = true` against live host caps.
    let mut ss_req_ctx = Context::new();
    ss_req_ctx.set_trusted("principal", json!("agent:w1"));
    Shell::default()
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_net_grant_resolver(resolver.clone())
        .register(&mut ss_req_ctx);
    SafeShell::default().with_sandbox(req_sb.clone()).register(&mut ss_req_ctx).unwrap();
    let ss_req_res = invoke_checked(
        &mut ss_req_ctx,
        "req",
        "run_shell_command",
        json!({"command": "curl https://ok.example"}),
    )
    .await;
    if probe_sandbox_capabilities().network_namespace_ok {
        let out = ss_req_res.unwrap();
        assert!(backend.last_sandbox().network_namespace);
        assert!(out.contains("require_network_namespace=true"));
    } else {
        assert!(ss_req_res.unwrap_err().contains("network_namespace"));
    }

    // 3. Concurrent invocations racing one `allow_once` grant lift EXACTLY once.
    let conc_shell = Shell::default()
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_shell_sandbox(Arc::new(SandboxConfig::default()))
        .with_net_grant_resolver(resolver);
    let conc_fn = conc_shell.tools().into_iter().find(|f| f.name == "run_shell_command").unwrap();
    let mut conc_ctx = Context::new();
    conc_ctx.set_trusted("principal", json!("agent:w1"));
    let conc_ctx = Arc::new(conc_ctx);
    let mut handles = Vec::new();
    for _ in 0..6 {
        let f = conc_fn.clone();
        let c = Arc::clone(&conc_ctx);
        handles.push(tokio::spawn(async move {
            let inp = Input::new(
                "run_shell_command",
                Event::new("tool", json!({"command": "curl https://ok.example"})),
                1,
            )
            .with_ctx(c);
            f.invoke(inp, None).await.unwrap().as_text().unwrap().to_string()
        }));
    }
    let mut lifted_count = 0usize;
    for h in handles {
        let out = h.await.unwrap();
        if out.contains("exit_code: 0") {
            lifted_count += 1;
        } else {
            assert!(out.contains("Unapproved host(s): ok.example."));
        }
    }
    assert_eq!(lifted_count, 1, "allow_once must authorize strictly one concurrent call");

    // 4. Custom `ShellSandbox` returning `sandbox_config() == None` is never overridden.
    struct OpaqueSandbox(Arc<AtomicUsize>);
    impl ShellSandbox for OpaqueSandbox {
        fn wrap(&self, program: &str, args: &[&str]) -> Result<(String, Vec<String>, Vec<String>), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok((program.into(), args.iter().map(|s| (*s).into()).collect(), Vec::new()))
        }
    }
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:w1".into(),
            scope: "net:ok.example".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    let wraps = Arc::new(AtomicUsize::new(0));
    let opaque_fn = Shell::default()
        .with_shell_sandbox(Arc::new(OpaqueSandbox(Arc::clone(&wraps))))
        .with_net_authorizer(Arc::new(StoreNetAuthorizer::with_store(store)))
        .tools()
        .into_iter()
        .find(|f| f.name == "run_shell_command")
        .unwrap();
    let op_out = opaque_fn
        .invoke(
            Input::new("run_shell_command", Event::new("tool", json!({"command": "true https://ok.example"})), 1)
                .with_ctx(conc_ctx),
            None,
        )
        .await
        .unwrap();
    assert!(op_out.as_text().unwrap().contains("exit_code: 0"));
    assert_eq!(wraps.load(Ordering::SeqCst), 1);

    // 5. Restricted container without `CLONE_NEWNET` + no Store attached: degrades gracefully,
    //    no panic/error, and suppresses false `[safe_shell:network_blocked]` hints.
    let no_netns_caps = SandboxCapabilities {
        unshare_bin: Some("/usr/bin/unshare".into()),
        network_namespace_ok: false,
        unshare_detail: Some("Operation not permitted".into()),
        ..Default::default()
    };
    assert!(!network_namespace_active(&SandboxConfig::default(), &no_netns_caps));
    assert!(wrap_command_in_sandbox("bash", &["-c", "true"], &SandboxConfig::default(), &no_netns_caps).is_ok());
    assert!(wrap_command_in_sandbox("bash", &["-c", "true"], &req_sb, &no_netns_caps).is_err());

    let no_netns_backend = Arc::new(RecordingShellBackend::new(false));
    let mut bare_ctx = Context::new();
    Shell::default()
        .with_backend(Arc::clone(&no_netns_backend) as Arc<dyn BashOperations>)
        .register(&mut bare_ctx);
    SafeShell::default().register(&mut bare_ctx).unwrap();
    let fb_out = invoke_checked(
        &mut bare_ctx,
        "fb",
        "run_shell_command",
        json!({"command": "curl https://ok.example"}),
    )
    .await
    .unwrap();
    assert!(no_netns_backend.last_sandbox().network_namespace);
    assert!(!fb_out.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX), "got: {fb_out}");
}

#[cfg(unix)]
#[tokio::test]
async fn shell_net_unix_socket_resolver_and_oop_runtime_lift_and_reload() {
    use std::os::unix::fs::PermissionsExt;

    let mem = Arc::new(MemoryBackend::new());
    let instrumented = Arc::new(InstrumentedBackend::new(mem));
    let store = Store::from_backend(Arc::clone(&instrumented) as Arc<dyn StoreBackend>);
    store.seed_owner("human:owner").unwrap();
    ensure_tool_grant_table(&store).unwrap();

    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:worker-oop".into(),
            scope: "net:once.example".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(300_000),
            one_shot: true,
            ..Default::default()
        },
    )
    .unwrap();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:worker-oop".into(),
            scope: "net:sess.example".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(300_000),
            one_shot: false,
            ..Default::default()
        },
    )
    .unwrap();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:worker-oop".into(),
            scope: "net:deny.example".into(),
            effect: Some(ToolGrantEffect::Deny),
            ttl_ms: Some(300_000),
            ..Default::default()
        },
    )
    .unwrap();
    let commits_after_seed = instrumented.commits.load(Ordering::SeqCst);

    let tmp = tempfile::tempdir().unwrap();
    let opens = Arc::new(Mutex::new(Vec::new()));
    let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedMemoryOpener {
        backend: Arc::clone(&instrumented) as Arc<dyn StoreBackend>,
        opens: Arc::clone(&opens),
    });

    // 1. In-process `ShellRuntime` + `NetGrantResolver` over Unix socket discovered from
    //    `hello.host.store_target` (when `IMP_STORE_SOCKET` is empty), verifying `config/reload`
    //    preserves consumed `allow_once` IDs and `read_only = true, config_path = None`.
    let db_path = tmp.path().join("s.db");
    let disc_sock = resolve_shared_store_socket_path(&db_path);
    let (sd_disc, srv_disc) =
        spawn_unix_store_server(&disc_sock, Arc::clone(&opener), StoreServerAuth::unarmed()).await;
    let mut env_disc = BTreeMap::new();
    env_disc.insert(STORE_SOCKET_ENV.into(), String::new());
    let disc_resolver = NetGrantResolver::with_authorizer(Arc::new(
        StoreNetAuthorizer::from_host_and_env(Some(&db_path.to_string_lossy()), &env_disc),
    ))
    .with_host_principal("agent:worker-oop");
    let once_set = BTreeSet::from(["once.example".to_string()]);
    let d1 = disc_resolver
        .evaluate_hosts(&once_set, disc_resolver.host_principal(), None, true, false)
        .await;
    assert!(d1.lifted, "expected lift over store_target-discovered socket: {d1:?}");
    let d2 = disc_resolver
        .evaluate_hosts(&once_set, disc_resolver.host_principal(), None, true, false)
        .await;
    assert!(!d2.lifted, "allow_once must not replay");

    let hello = HelloParams {
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        host: HostContext {
            principal: Some("agent:worker-oop".into()),
            store_target: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg_path = tmp.path().join("cfg.toml");
    std::fs::write(&cfg_path, "").unwrap();
    let mut rt = ShellRuntime::from_hello(&hello, Some(&cfg_path)).unwrap();
    rt.shell_base.net_grants = disc_resolver;
    let mut groups = BTreeMap::new();
    groups.insert("safe_shell".into(), GroupConfigEntry { enabled: true, config: json!({}) });
    rt.apply_reload(&groups).unwrap();
    let d3 = rt
        .shell_base
        .net_grants
        .evaluate_hosts(&once_set, Some("agent:worker-oop"), None, true, false)
        .await;
    assert!(!d3.lifted, "apply_reload must retain consumed allow_once grant IDs");
    {
        let recorded = opens.lock().unwrap();
        assert!(!recorded.is_empty());
        assert!(recorded.iter().all(|p| p.read_only && p.config_path.is_none()), "{recorded:?}");
    }
    sd_disc.cancel();
    let _ = srv_disc.await;
    let _ = std::fs::remove_file(&disc_sock);

    // 2. Armed Unix-socket server + real OOP `impromptu-shell` binary:
    //    (a) non-admin principal-scoped `IMP_STORE_AUTH_TOKEN` (no sidecar; proves `config_path: None`),
    //    (b) `0600 <socket>.token` sidecar fallback,
    //    (c) unauthenticated (no token, no sidecar) fails closed.
    let secret = [0x42u8; 32];
    let armed_sock = tmp.path().join("a.sock");
    let armed_auth = StoreServerAuth::with_secret(secret, None).with_primary_target("memory");
    let (sd_armed, srv_armed) =
        spawn_unix_store_server(&armed_sock, Arc::clone(&opener), armed_auth).await;

    let caps = probe_sandbox_capabilities();
    let host_netns = std::fs::read_link("/proc/self/ns/net")
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_curl = bin_dir.join("curl");
    let host_ns_str = host_netns.clone().unwrap_or_default();
    std::fs::write(
        &fake_curl,
        format!(
            "#!/bin/sh\ncur=$(readlink /proc/self/ns/net 2>/dev/null || echo unknown)\nif [ \"$cur\" = \"{host_ns_str}\" ] && [ -n \"{host_ns_str}\" ]; then\n  echo \"LIFTED ns=$cur ulim=$(ulimit -n) tok=${{IMP_STORE_AUTH_TOKEN:-}}\"\n  exit 0\nfi\necho \"curl: (6) Could not resolve host: $1\" >&2\nexit 6\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child_path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let mut shell_cfg = Shell::default();
    if caps.prlimit_ok {
        shell_cfg = shell_cfg.with_sandbox(SandboxConfig {
            max_open_files: Some(128),
            ..SandboxConfig::default()
        });
    }

    // (a) Non-admin principal-scoped token in OOP child env (no sidecar file yet).
    let agent_tok = mint_store_auth_token(&secret, None, "agent:worker-oop").unwrap();
    let mut spec_a = builtin_plugin_spec(&shell_cfg, &LoopBreaker::default(), Some(&cfg_path), None)
        .expect("impromptu-shell spec");
    spec_a.host.principal = Some("agent:worker-oop".into());
    spec_a.host.store_target = Some("memory".into());
    spec_a.env.insert(STORE_SOCKET_ENV.into(), armed_sock.to_string_lossy().into_owned());
    spec_a.env.insert(STORE_AUTH_TOKEN_ENV.into(), agent_tok);
    let mut oop_a = ExecPlugins::from_specs(vec![spec_a]);
    oop_a.prepare().await.expect("prepare OOP shell");
    let reload_a = oop_a.reload_handle();
    let mut ctx_a = Context::new();
    ctx_a.enable_memory_state();
    ctx_a.set_trusted("spawn_env", json!({ "PATH": child_path }));
    oop_a.register(&mut ctx_a);

    opens.lock().unwrap().clear();
    let reads_before = instrumented.grant_reads.load(Ordering::SeqCst);
    // Uses `hello.host.principal` because `ctx_a` does not set `trusted["principal"]`.
    let out_once_1 = invoke_checked(
        &mut ctx_a,
        "o1",
        "run_shell_command",
        json!({"command": "curl https://once.example"}),
    )
    .await
    .unwrap();
    assert!(
        instrumented.grant_reads.load(Ordering::SeqCst) > reads_before,
        "OOP shell with non-admin token must read tool_grants (config_path=None)"
    );
    assert!(opens.lock().unwrap().iter().all(|p| p.read_only && p.config_path.is_none()));
    if caps.network_namespace_ok && host_netns.is_some() {
        assert!(out_once_1.contains("LIFTED"), "expected live CLONE_NEWNET lift: {out_once_1}");
        assert!(out_once_1.contains("tok=\n"), "auth token must never leak to bash: {out_once_1}");
        if caps.prlimit_ok {
            assert!(out_once_1.contains("ulim=128"), "prlimit must stay enforced: {out_once_1}");
        }

        // Second call + post-`config/reload` call must both stay isolated.
        let out_once_2 = invoke_checked(
            &mut ctx_a,
            "o2",
            "run_shell_command",
            json!({"command": "curl https://once.example"}),
        )
        .await
        .unwrap();
        assert!(out_once_2.contains("exit_code: 6"), "got: {out_once_2}");
        assert!(out_once_2.contains("Unapproved host(s): once.example."), "got: {out_once_2}");

        let empty = BTreeMap::new();
        reload_a
            .reload_from_config(Some(&cfg_path), &empty, &BTreeMap::new(), Duration::from_secs(5))
            .await
            .unwrap();
        let out_once_3 = invoke_checked(
            &mut ctx_a,
            "o3",
            "run_shell_command",
            json!({"command": "curl https://once.example"}),
        )
        .await
        .unwrap();
        assert!(out_once_3.contains("exit_code: 6"), "reload must not reset allow_once: {out_once_3}");

        // `allow_session` lifts for `worker-oop`, fails closed for forked `worker-other` and mixed/denied.
        let out_sess = invoke_checked(
            &mut ctx_a,
            "o4",
            "run_shell_command",
            json!({"command": "curl https://sess.example"}),
        )
        .await
        .unwrap();
        assert!(out_sess.contains("LIFTED"), "got: {out_sess}");

        let mut ctx_other = ctx_a.fork();
        ctx_other.set_trusted("principal", json!("agent:worker-other"));
        let out_other = invoke_checked(
            &mut ctx_other,
            "o5",
            "run_shell_command",
            json!({"command": "curl https://sess.example"}),
        )
        .await
        .unwrap();
        assert!(out_other.contains("exit_code: 6") && out_other.contains("Unapproved host(s): sess.example."));

        let out_mixed = invoke_checked(
            &mut ctx_a,
            "o6",
            "run_shell_command",
            json!({"command": "curl https://sess.example && curl https://missing.example"}),
        )
        .await
        .unwrap();
        assert!(out_mixed.contains("Unapproved host(s): missing.example."), "got: {out_mixed}");

        let out_denied = invoke_checked(
            &mut ctx_a,
            "o7",
            "run_shell_command",
            json!({"command": "curl https://deny.example"}),
        )
        .await
        .unwrap();
        assert!(out_denied.contains("explicit deny grant for host(s): deny.example."), "got: {out_denied}");
    } else {
        // Restricted container without CLONE_NEWNET: graceful fallback, zero false hints.
        let out_fb = invoke_checked(
            &mut ctx_a,
            "ofb",
            "run_shell_command",
            json!({"command": "echo 'Network is unreachable' >&2; exit 1"}),
        )
        .await
        .unwrap();
        assert!(!out_fb.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX), "got: {out_fb}");
    }
    // Standalone OOP `impromptu-shell` fails closed without reading the primary socket when
    // `trusted` carries a `turn_store` scope (even a valid primary-personal scope that passes
    // host proxy validation and reaches the child).
    let mut ctx_scoped = ctx_a.fork();
    ctx_scoped.set_trusted(
        impromptu_store::adapter::TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "default",
            "origin_profile": "personal",
            "origin_remote": false,
            "allowed_read": ["default"],
            "allowed_write": ["default"],
        }),
    );
    let reads_scoped = instrumented.grant_reads.load(Ordering::SeqCst);
    let out_scoped = invoke_checked(
        &mut ctx_scoped,
        "osc",
        "run_shell_command",
        json!({"command": "curl https://sess.example"}),
    )
    .await
    .expect("valid personal turn_store reaches OOP shell");
    assert_eq!(
        instrumented.grant_reads.load(Ordering::SeqCst),
        reads_scoped,
        "standalone OOP shell must not read primary tool_grants on turn_store-scoped turns"
    );
    if caps.network_namespace_ok && host_netns.is_some() {
        assert!(out_scoped.contains("exit_code: 6"), "got: {out_scoped}");
    }
    reload_a.shutdown_all().await;

    // (b) Unauthenticated OOP child (no token, no sidecar) fails closed cleanly.
    let mut spec_unauth =
        builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), Some(&cfg_path), None)
            .expect("impromptu-shell spec");
    spec_unauth.host.principal = Some("agent:worker-oop".into());
    spec_unauth.host.store_target = Some("memory".into());
    spec_unauth.env.insert(STORE_SOCKET_ENV.into(), armed_sock.to_string_lossy().into_owned());
    let mut oop_u = ExecPlugins::from_specs(vec![spec_unauth]);
    oop_u.prepare().await.unwrap();
    let reload_u = oop_u.reload_handle();
    let mut ctx_u = Context::new();
    ctx_u.set_trusted("spawn_env", json!({ "PATH": child_path }));
    oop_u.register(&mut ctx_u);
    let reads_u = instrumented.grant_reads.load(Ordering::SeqCst);
    let out_u = invoke_checked(
        &mut ctx_u,
        "u1",
        "run_shell_command",
        json!({"command": "curl https://sess.example"}),
    )
    .await
    .unwrap();
    assert_eq!(instrumented.grant_reads.load(Ordering::SeqCst), reads_u);
    if caps.network_namespace_ok && host_netns.is_some() {
        assert!(out_u.contains("exit_code: 6") && out_u.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX));
    }
    reload_u.shutdown_all().await;

    // (c) With `0600 <socket>.token` sidecar, OOP child authenticates after env scrubbing.
    let tok_path = socket_admin_token_path(&armed_sock);
    write_admin_token_file(&tok_path, &secret).unwrap();
    let mut spec_sc =
        builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), Some(&cfg_path), None)
            .expect("impromptu-shell spec");
    spec_sc.host.principal = Some("agent:worker-oop".into());
    spec_sc.host.store_target = Some("memory".into());
    spec_sc.env.insert(STORE_SOCKET_ENV.into(), armed_sock.to_string_lossy().into_owned());
    let mut oop_sc = ExecPlugins::from_specs(vec![spec_sc]);
    oop_sc.prepare().await.unwrap();
    let reload_sc = oop_sc.reload_handle();
    let mut ctx_sc = Context::new();
    ctx_sc.set_trusted("spawn_env", json!({ "PATH": child_path }));
    oop_sc.register(&mut ctx_sc);
    let reads_sc = instrumented.grant_reads.load(Ordering::SeqCst);
    let out_sc = invoke_checked(
        &mut ctx_sc,
        "sc1",
        "run_shell_command",
        json!({"command": "curl https://sess.example"}),
    )
    .await
    .unwrap();
    assert!(instrumented.grant_reads.load(Ordering::SeqCst) > reads_sc);
    if caps.network_namespace_ok && host_netns.is_some() {
        assert!(out_sc.contains("LIFTED"), "got: {out_sc}");
    }
    reload_sc.shutdown_all().await;

    assert_eq!(
        instrumented.commits.load(Ordering::SeqCst),
        commits_after_seed,
        "shell must never write to the Store"
    );
    sd_armed.cancel();
    let _ = srv_armed.await;
}

#[test]
fn shell_net_loop_breaker_tail_sampling_variants_and_grant_reset() {
    let cfg = LoopBreaker::default().max_streak(2).emit_target("agent://lead");
    let esc_hint = format_network_blocked_hint(NetworkBlockedHintInput {
        command: "curl https://api.example.com",
        exit_code: 6,
        stdout: "",
        stderr: "curl: (6) Could not resolve host: api.example.com",
        netns_applied: true,
        decision: &NetGrantDecision {
            unapproved_hosts: BTreeSet::from(["api.example.com".into()]),
            ..Default::default()
        },
    })
    .unwrap();
    let padding = "p".repeat(5_000);
    let padded_out = format!("exit_code: 1\nstdout:\n{padding}\nstderr:\n{esc_hint}\n");

    // 1. Detects `[safe_shell:network_blocked]` past 2,048 chars even on a `| grep` probe pipeline
    //    and across distinct non-`net_cli` commands, emitting a direct escalation message.
    let mut st = LoopBreakerState::default();
    let mut last_emit = None;
    for (id, cmd) in [
        ("n1", "curl -s https://api.example.com | grep ok"),
        ("n2", "./custom_fetcher --run"),
    ] {
        st.on_tool_call(
            &cfg,
            &ToolCall {
                id: id.into(),
                name: "run_shell_command".into(),
                args: json!({"command": cmd}),
                signature: None,
            },
        );
        last_emit = st.on_tool_done(&cfg, &done_payload(id, "run_shell_command", Ok(&padded_out)), None);
    }
    let reason = st.on_step_start().unwrap_err();
    assert!(reason.contains("blocked by safe_shell network isolation"), "got: {reason}");
    assert!(reason.contains("request_tool_access(tool=\"run_shell_command\", action=\"net\""), "got: {reason}");
    assert!(last_emit.is_some());

    // 2. `pending_human_approval` does NOT clear `net_blocked_streak`; `granted` DOES reset and
    //    refunds escalatable `turn_denials` + matching `denial_targets` (never non-net denials).
    let mut st_pend = LoopBreakerState::default();
    st_pend.on_tool_call(
        &cfg,
        &ToolCall { id: "p1".into(), name: "run_shell_command".into(), args: json!({"command": "curl https://api.example.com"}), signature: None },
    );
    st_pend.on_tool_done(&cfg, &done_payload("p1", "run_shell_command", Ok(&padded_out)), None);
    st_pend.on_tool_done(
        &cfg,
        &done_payload("pa", "request_tool_access", Ok(r#"{"status":"pending_human_approval","scope":"net:api.example.com"}"#)),
        None,
    );
    st_pend.on_tool_call(
        &cfg,
        &ToolCall { id: "p2".into(), name: "run_shell_command".into(), args: json!({"command": "curl https://api.example.com"}), signature: None },
    );
    st_pend.on_tool_done(&cfg, &done_payload("p2", "run_shell_command", Ok(&padded_out)), None);
    assert!(st_pend.on_step_start().is_err(), "retrying while pending must still trip");

    let mut st_grant = LoopBreakerState::default();
    st_grant.on_tool_done(&cfg, &done_payload("fs", "read_file", Err("safe_fs: permission denied")), None);
    st_grant.on_tool_done(&cfg, &done_payload("ok", "read_file", Ok("ok")), None);
    st_grant.on_tool_call(
        &cfg,
        &ToolCall { id: "g1".into(), name: "run_shell_command".into(), args: json!({"command": "curl https://api.example.com/v1"}), signature: None },
    );
    st_grant.on_tool_done(&cfg, &done_payload("g1", "run_shell_command", Ok(&padded_out)), None);
    assert_eq!(st_grant.turn_denials, 2);
    st_grant.on_tool_done(
        &cfg,
        &done_payload("ga", "request_tool_access", Ok(r#"{"status":"granted","scope":"net:api.example.com","target":"api.example.com"}"#)),
        None,
    );
    assert_eq!(st_grant.net_blocked_streak, 0);
    assert_eq!(st_grant.turn_denials, 1, "only escalatable net denials are refunded");
    assert!(!st_grant.denial_targets.contains_key("https://api.example.com/v1"));
    // A single post-grant retry that still fails does not immediately trip.
    st_grant.on_tool_call(
        &cfg,
        &ToolCall { id: "g2".into(), name: "run_shell_command".into(), args: json!({"command": "curl https://api.example.com/v1"}), signature: None },
    );
    st_grant.on_tool_done(&cfg, &done_payload("g2", "run_shell_command", Ok(&padded_out)), None);
    assert!(st_grant.on_step_start().is_ok());

    // 3. Mandatory and explicit-deny variants emit stop-without-escalating messages.
    for (decision, want) in [
        (
            NetGrantDecision { mandatory: true, ..Default::default() },
            "mandatory safe_shell network isolation",
        ),
        (
            NetGrantDecision { denied_hosts: BTreeSet::from(["api.example.com".into()]), ..Default::default() },
            "explicit network deny grant",
        ),
        (
            NetGrantDecision { ambiguous: true, ..Default::default() },
            "no literal target host",
        ),
    ] {
        let hint = format_network_blocked_hint(NetworkBlockedHintInput {
            command: "curl https://api.example.com",
            exit_code: 6,
            stdout: "",
            stderr: "curl: (6) Could not resolve host: api.example.com",
            netns_applied: true,
            decision: &decision,
        })
        .unwrap();
        let out = format!("exit_code: 6\nstdout:\n\nstderr:\n{hint}\n");
        let mut s = LoopBreakerState::default();
        for i in 0..2 {
            let id = format!("v{i}");
            s.on_tool_call(
                &cfg,
                &ToolCall { id: id.clone(), name: "run_shell_command".into(), args: json!({"command": "curl https://api.example.com"}), signature: None },
            );
            s.on_tool_done(&cfg, &done_payload(&id, "run_shell_command", Ok(&out)), None);
        }
        let err = s.on_step_start().unwrap_err();
        assert!(err.contains(want), "expected {want:?} in {err}");
        if decision.mandatory || !decision.denied_hosts.is_empty() {
            assert!(err.contains("do not call request_tool_access"), "got: {err}");
        }
    }

    // 4. Expanded `net_cli` catches networked `git`/`gh`/`cargo` hopping, while local `cargo test`
    //    and `git status` after a prior denial do NOT false-trip as network evasion.
    let cfg3 = LoopBreaker::default().max_streak(3);
    let mut st_hop = LoopBreakerState::default();
    for (id, cmd) in [
        ("h1", "git -C repo fetch origin"),
        ("h2", "gh pr list"),
        ("h3", "cargo fetch"),
    ] {
        st_hop.on_tool_call(
            &cfg3,
            &ToolCall { id: id.into(), name: "run_shell_command".into(), args: json!({"command": cmd}), signature: None },
        );
        let out = format!("exit_code: 1\nstdout:\n{padding}\nstderr:\nNetwork is unreachable\n");
        st_hop.on_tool_done(&cfg3, &done_payload(id, "run_shell_command", Ok(&out)), None);
    }
    assert!(st_hop.on_step_start().unwrap_err().contains("package-proxy/evasion failure loop"));

    let mut st_local = LoopBreakerState::default();
    st_local.on_tool_done(&cfg3, &done_payload("d0", "read_file", Err("safe_fs: permission denied")), None);
    for (id, cmd) in [("l1", "cargo test a"), ("l2", "cargo test b"), ("l3", "git status")] {
        st_local.on_tool_call(
            &cfg3,
            &ToolCall { id: id.into(), name: "run_shell_command".into(), args: json!({"command": cmd}), signature: None },
        );
        st_local.on_tool_done(&cfg3, &done_payload(id, "run_shell_command", Ok("exit_code: 1\nstderr:\nfailed\n")), None);
    }
    assert!(st_local.on_step_start().is_ok());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_net_grants_scope_strictly_to_turn_store_origin_alias() {
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::tools::{StoreRouter, StoreSlot, TurnStoreScope};
    use impromptu_store::{Caller, STORE_ADMIN_TOKEN_ENV};

    let make_store = || {
        let inst = Arc::new(InstrumentedBackend::new(Arc::new(MemoryBackend::new())));
        let st = Store::from_backend_unhooked(Arc::clone(&inst) as Arc<dyn StoreBackend>);
        ensure_tool_grant_table(&st).unwrap();
        (inst, st)
    };
    let seed = |st: &Store, principal: &str, scope: &str, effect: ToolGrantEffect, one_shot: bool| {
        grant_tool_access(
            st,
            &human_caller(),
            GrantToolAccessReq {
                principal: principal.into(),
                scope: scope.into(),
                effect: Some(effect),
                ttl_ms: Some(300_000),
                one_shot,
                ..Default::default()
            },
        )
        .unwrap()
        .record
        .id
    };

    let (p_inst, p_store) = make_store();
    let (_a_inst, a_store) = make_store();
    let (b_inst, b_store) = make_store();
    // First grant in both personal and team-a gets the same ID ("grant1") to prove per-alias
    // consumed_one_shot_grants isolation.
    let p_once_id = seed(&p_store, "agent:alice", "net:shared-once.example", ToolGrantEffect::Allow, true);
    let a_once_id = seed(&a_store, "agent:alice--lead", "net:shared-once.example", ToolGrantEffect::Allow, true);
    assert_eq!(p_once_id, a_once_id, "fixture expects colliding one-shot grant IDs");
    seed(&p_store, "agent:alice", "net:personal.example", ToolGrantEffect::Allow, false);
    seed(&p_store, "agent:alice", "net:p-deny.example", ToolGrantEffect::Deny, false);
    seed(&a_store, "agent:alice--lead", "net:team-a.example", ToolGrantEffect::Allow, false);
    seed(&b_store, "agent:alice--lead", "net:team-b.example", ToolGrantEffect::Allow, false);
    let b_commits_before = b_inst.commits.load(Ordering::SeqCst);

    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: p_store.clone(),
            default_caller: Caller::new("agent:alice"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: a_store.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
        StoreSlot {
            alias: "team-b".into(),
            store: b_store.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);

    let run_with = |shell_fn: &impromptu_core::Func, ctx: Context, cmd: &str| {
        let f = shell_fn.clone();
        let cmd = cmd.to_string();
        async move {
            f.invoke(
                Input::new("run_shell_command", Event::new("tool", json!({ "command": cmd })), 1)
                    .with_ctx(Arc::new(ctx)),
                None,
            )
            .await
            .unwrap()
            .as_text()
            .unwrap()
            .to_string()
        }
    };
    let mk_scope = |alias: &str, profile: &str, remote: bool, read: &[&str], write: &[&str]| {
        serde_json::to_value(TurnStoreScope {
            origin_alias: alias.into(),
            origin_profile: profile.into(),
            origin_remote: remote,
            allowed_read: read.iter().map(|s| (*s).to_string()).collect(),
            allowed_write: write.iter().map(|s| (*s).to_string()).collect(),
            ..Default::default()
        })
        .unwrap()
    };

    // Warm a resolver with personal's cached_rpc_store over Unix socket.
    let tmp = tempfile::tempdir().unwrap();
    let p_sock = tmp.path().join("p.sock");
    let p_opens = Arc::new(Mutex::new(Vec::new()));
    let (p_sd, p_srv) = spawn_unix_store_server(
        &p_sock,
        Arc::new(SharedMemoryOpener {
            backend: Arc::clone(&p_inst) as Arc<dyn StoreBackend>,
            opens: Arc::clone(&p_opens),
        }),
        StoreServerAuth::unarmed(),
    )
    .await;
    let b_sock = tmp.path().join("b.sock");
    let b_opens = Arc::new(Mutex::new(Vec::new()));
    let b_sec = [0x44u8; 32];
    let b_tok = mint_store_auth_token(&b_sec, None, "agent:alice--lead").unwrap();
    let (b_sd, b_srv) = spawn_unix_store_server(
        &b_sock,
        Arc::new(SharedMemoryOpener {
            backend: Arc::clone(&b_inst) as Arc<dyn StoreBackend>,
            opens: Arc::clone(&b_opens),
        }),
        StoreServerAuth::with_secret(b_sec, None).with_primary_target("memory"),
    )
    .await;
    let env = BTreeMap::from([
        (STORE_SOCKET_ENV.into(), p_sock.to_string_lossy().into_owned()),
        (STORE_AUTH_TOKEN_ENV.into(), String::new()),
        (STORE_ADMIN_TOKEN_ENV.into(), String::new()),
    ]);
    let resolver = NetGrantResolver::with_authorizer(Arc::new(
        StoreNetAuthorizer::from_host_and_env(Some("memory"), &env),
    ))
    .with_host_principal("agent:alice");
    let warm = resolver
        .evaluate_hosts(&BTreeSet::from(["personal.example".into()]), Some("agent:alice"), None, true, false)
        .await;
    assert!(warm.lifted, "warmed personal cached_rpc_store");

    let backend = Arc::new(RecordingShellBackend::new(true));
    let shell_fn = Shell::default()
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_shell_sandbox(Arc::new(SandboxConfig::default()))
        .with_net_grant_resolver(resolver.clone())
        .tools()
        .into_iter()
        .find(|f| f.name == "run_shell_command")
        .unwrap();

    // 1. StoreRouter on team-a (shared_execution=true) ignores personal's Store extension &
    //    cached_rpc_store, uses team-a's grant + alias principal, and isolates extra-host deny hints.
    let stores_map = json!({
        "personal": { "primary": true, "profile": "personal", "mode": "rw", "principal": "agent:alice" },
        "team-a": { "primary": false, "profile": "shared", "mode": "rw", "principal": "agent:alice--lead", "shared_execution": true },
        "team-b": { "primary": false, "profile": "shared", "mode": "ro", "principal": "agent:alice--lead", "shared_execution": true },
    });
    let mk_router_ctx = |scope: Value| {
        let mut ctx = Context::new();
        ctx.set_trusted("principal", json!("agent:alice"));
        ctx.set_trusted("stores", stores_map.clone());
        ctx.set_trusted(TRUSTED_TURN_STORE, scope);
        ctx.extensions.insert(p_store.clone());
        ctx.extensions.insert(router.clone());
        ctx
    };
    let p_reads_before = p_inst.grant_reads.load(Ordering::SeqCst);
    backend.set_next_isolated(BashExecOutput {
        exit_code: 6,
        stdout: String::new(),
        stderr: "curl: (6) Could not resolve host: p-deny.example\n".into(),
    });
    let out = run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("team-a", "shared", true, &["team-a"], &["team-a"])),
        "curl https://personal.example",
    )
    .await;
    assert!(backend.last_sandbox().network_namespace, "team-a must not lift from personal grant");
    assert!(!out.contains("explicit deny grant"), "must not leak personal deny grant: {out}");
    assert_eq!(p_inst.grant_reads.load(Ordering::SeqCst), p_reads_before);

    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("team-a", "shared", true, &["team-a"], &["team-a"])),
        "curl https://team-a.example",
    )
    .await;
    assert!(!backend.last_sandbox().network_namespace, "team-a lifts from team-a grant");
    assert_eq!(p_inst.grant_reads.load(Ordering::SeqCst), p_reads_before);

    // 2. Colliding one-shot grant ID ("grant1") is consumed independently per alias.
    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("team-a", "shared", true, &["team-a"], &["team-a"])),
        "curl https://shared-once.example",
    )
    .await;
    assert!(!backend.last_sandbox().network_namespace, "team-a grant1 first use lifts");
    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("team-a", "shared", true, &["team-a"], &["team-a"])),
        "curl https://shared-once.example",
    )
    .await;
    assert!(backend.last_sandbox().network_namespace, "team-a grant1 replay blocked");
    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("personal", "personal", false, &["personal", "team-a"], &["personal"])),
        "curl https://shared-once.example",
    )
    .await;
    assert!(!backend.last_sandbox().network_namespace, "personal grant1 remains unspent");
    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("personal", "personal", false, &["personal", "team-a"], &["personal"])),
        "curl https://shared-once.example",
    )
    .await;
    assert!(backend.last_sandbox().network_namespace, "personal grant1 replay blocked");

    // 3. mode = "ro" team-b (via StoreRouter and via trusted["stores"] UDS without router) performs
    //    zero writes and opens UDS with read_only = true.
    run_with(
        &shell_fn,
        mk_router_ctx(mk_scope("team-b", "shared", true, &["team-b"], &[])),
        "curl https://team-b.example",
    )
    .await;
    assert!(!backend.last_sandbox().network_namespace, "team-b ro grant lifts");
    let mut uds_ctx = Context::new();
    uds_ctx.set_trusted("principal", json!("agent:alice"));
    uds_ctx.set_trusted(
        "stores",
        json!({
            "team-b": {
                "path": "memory",
                "socket": b_sock.to_string_lossy(),
                "auth_token": b_tok,
                "principal": "agent:alice--lead",
                "primary": false,
                "profile": "shared",
                "mode": "ro",
                "shared_execution": true,
            }
        }),
    );
    uds_ctx.set_trusted(TRUSTED_TURN_STORE, mk_scope("team-b", "shared", true, &["team-b"], &[]));
    run_with(&shell_fn, uds_ctx, "curl https://team-b.example").await;
    assert!(!backend.last_sandbox().network_namespace, "team-b UDS ro grant lifts");
    assert!(b_opens.lock().unwrap().iter().all(|p| p.read_only && p.config_path.is_none()));
    assert_eq!(b_inst.commits.load(Ordering::SeqCst), b_commits_before);

    // 4. Malformed turn_store, unknown/unresolvable origin_alias, and personal AttachedStore
    //    mismatch all fail closed (lifted = false) without reading personal's AttachedStore,
    //    Store, injected_store, or cached_rpc_store.
    let p_reads_guard = p_inst.grant_reads.load(Ordering::SeqCst);
    for bad_scope in [
        json!("bad"),
        json!({}),
        json!({ "origin_alias": "team-a", "allowed_read": 7 }),
        mk_scope("team-a", "shared", true, &["team-a"], &["team-a"]),
        mk_scope("ghost", "shared", true, &["ghost"], &[]),
    ] {
        let mut ctx = Context::new();
        ctx.set_trusted("principal", json!("agent:alice"));
        ctx.set_trusted(TRUSTED_TURN_STORE, bad_scope.clone());
        ctx.extensions.insert(AttachedStore {
            alias: "personal".into(),
            store: p_store.clone(),
            principal: Some("agent:alice".into()),
            role: None,
            primary: true,
            watcher: None,
        });
        ctx.extensions.insert(p_store.clone());
        run_with(&shell_fn, ctx, "curl https://personal.example").await;
        assert!(backend.last_sandbox().network_namespace, "must fail closed for {bad_scope}");

        // Also without AttachedStore/Store (only warmed cached_rpc_store on exec_cfg.net_grants).
        let mut bare_ctx = Context::new();
        bare_ctx.set_trusted("principal", json!("agent:alice"));
        bare_ctx.set_trusted(TRUSTED_TURN_STORE, bad_scope.clone());
        run_with(&shell_fn, bare_ctx, "curl https://personal.example").await;
        assert!(backend.last_sandbox().network_namespace, "cached_rpc_store must not leak for {bad_scope}");
    }
    // Also when AttachedStore is "personal" and StoreRouter has "team-a", mismatched AttachedStore
    // never reads personal's grant (and fails closed like services::resolve_turn_store), and an
    // injected_store never leaks on an unresolvable origin_alias.
    let mut mismatch_ctx = mk_router_ctx(mk_scope("team-a", "shared", true, &["team-a"], &["team-a"]));
    mismatch_ctx.extensions.insert(AttachedStore {
        alias: "personal".into(),
        store: p_store.clone(),
        principal: Some("agent:alice".into()),
        role: None,
        primary: true,
        watcher: None,
    });
    run_with(&shell_fn, mismatch_ctx, "curl https://team-a.example").await;
    assert!(backend.last_sandbox().network_namespace, "mismatched AttachedStore must fail closed");
    let mut inj_shell_ctx = Context::new();
    inj_shell_ctx.set_trusted("principal", json!("agent:alice"));
    inj_shell_ctx.set_trusted(TRUSTED_TURN_STORE, mk_scope("team-a", "shared", true, &["team-a"], &["team-a"]));
    let inj_fn = Shell::default()
        .with_backend(Arc::clone(&backend) as Arc<dyn BashOperations>)
        .with_shell_sandbox(Arc::new(SandboxConfig::default()))
        .with_net_authorizer(Arc::new(StoreNetAuthorizer::with_store(p_store.clone())))
        .tools()
        .into_iter()
        .find(|f| f.name == "run_shell_command")
        .unwrap();
    run_with(&inj_fn, inj_shell_ctx, "curl https://personal.example").await;
    assert!(backend.last_sandbox().network_namespace, "injected_store must not leak");
    assert_eq!(p_inst.grant_reads.load(Ordering::SeqCst), p_reads_guard);

    // 5. SingleUser primary personal (incl. origin_remote = true) and absent turn_store keep lifting.
    let mut pg_ctx = Context::new();
    pg_ctx.set_trusted("principal", json!("agent:alice"));
    pg_ctx.set_trusted(TRUSTED_TURN_STORE, mk_scope("default", "personal", true, &["default"], &["default"]));
    run_with(&shell_fn, pg_ctx, "curl https://personal.example").await;
    assert!(!backend.last_sandbox().network_namespace, "SingleUser personal remote primary lifts");

    let mut absent_ctx = Context::new();
    absent_ctx.set_trusted("principal", json!("agent:alice"));
    run_with(&shell_fn, absent_ctx, "curl https://personal.example").await;
    assert!(!backend.last_sandbox().network_namespace, "absent turn_store lifts");

    p_sd.cancel();
    b_sd.cancel();
    let _ = p_srv.await;
    let _ = b_srv.await;
}
