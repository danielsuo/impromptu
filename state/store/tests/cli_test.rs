//! Tests for standalone `store` CLI parsing, help hygiene, and durable Store operations.

#[path = "../src/bin/cli.rs"]
mod store_bin;

use clap::{CommandFactory, Parser};
use impromptu_store::NodeQuery;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use store_bin::{NodeCommand, StoreCli, StoreCommand};

fn find_bin(d: &std::path::Path) -> Option<PathBuf> {
    fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find_map(|p| match p.is_dir() {
        true => find_bin(&p),
        false => (p.file_name()? == "store_cli").then_some(p),
    })
}

fn cli_bin() -> PathBuf {
    let exe = std::env::current_exe().ok();
    option_env!("CARGO_BIN_EXE_store_cli")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            exe.as_ref().and_then(|e| Some(e.parent()?.join("store_cli"))).filter(|p| p.exists())
        })
        .or_else(|| {
            exe.as_ref()
                .and_then(|e| Some(e.parent()?.parent()?.join("store_cli")))
                .filter(|p| p.exists())
        })
        .or_else(|| std::env::var("TEST_SRCDIR").ok().and_then(|d| find_bin(d.as_ref())))
        .expect("store_cli")
}

fn run_cli(args: &[&str]) -> String {
    let out = Command::new(cli_bin()).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test] // allow_core_test
fn store_cli_parses_subcommands_and_omits_agent_flags() {
    let p = |s: &str| StoreCli::try_parse_from(s.split_whitespace());
    for bad in
        ["store add-worker --role w", "store --fork x status", "store --output-schema {} status"]
    {
        assert!(p(bad).is_err(), "{bad}");
    }
    let st = p("store --store /tmp/s.db status --json").unwrap();
    assert!(st.json && matches!(st.command, StoreCommand::Status { events: 10 }));
    let lf = p("store status --store /tmp/l.db --principal alice").unwrap();
    assert_eq!(lf.store.as_deref(), Some(PathBuf::from("/tmp/l.db").as_path()));
    assert_eq!(lf.principal.as_deref(), Some("alice"));
    let nc = p("store --store /tmp/s.db node put --id i1 --body {\"t\":1}").unwrap();
    assert!(
        matches!(nc.command, StoreCommand::Node { action: NodeCommand::Put { id: Some(id), .. } } if id == "i1")
    );
    let mut root = StoreCli::command();
    root.build();
    assert!(
        root.find_subcommand("add-worker").is_none()
            && root.find_subcommand("task").is_none()
            && root.find_subcommand("post").is_none()
            && root.find_subcommand("steer").is_none()
    );
    let mut np = root.find_subcommand("node").unwrap().find_subcommand("put").unwrap().clone();
    let chk = |mut c: clap::Command, ban: &str| {
        let h = c.render_long_help().to_string();
        assert!(["--store", "--principal", "--config", "--json"].iter().all(|f| h.contains(f)));
        assert!(ban.split_whitespace().all(|f| !h.contains(f)));
    };
    chk(root.clone(), "--fork --resume --output-schema --output-format --model --role --skills --timeout");
    chk(np.clone(), "--fork --output-schema --ttl-ms");
    let np_help = np.render_long_help().to_string();
    let mut nq = root
        .find_subcommand("node")
        .unwrap()
        .find_subcommand("query")
        .unwrap()
        .clone();
    let nq_help = nq.render_long_help().to_string();
    assert!(np_help.contains("--tag") && nq_help.contains("--tag"));
    assert!(!np_help.contains("--kind") && !nq_help.contains("--kind"));
}

#[test] // allow_core_test
fn store_cli_drives_durable_store_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("store.db");
    let ss = store_path.display().to_string();
    let run_j = |args: &[&str]| -> Value {
        let full: Vec<_> =
            ["--store", &ss].into_iter().chain(args.iter().copied()).chain(["--json"]).collect();
        serde_json::from_str(&run_cli(&full)).unwrap()
    };
    for (cmd, ptr, want) in [
        ("node put --id i9 --body {\"title\":\"W\",\"status\":\"open\"}", "/node/id", "i9"),
        ("edge add --src i9 --dst role:worker", "/edge/dst", "role:worker"),
        ("event-emit --kind note --target worker --payload {\"node\":\"i9\",\"text\":\"Check\"}", "/event/target", "worker"),
        ("event-emit --kind signal --target lead --payload {\"node\":\"i9\",\"text\":\"Prio\"}", "/event/kind", "signal"),
    ] {
        let v = run_j(&cmd.split_whitespace().collect::<Vec<_>>());
        assert_eq!(v.pointer(ptr).and_then(Value::as_str), Some(want));
    }
    let st = run_j(&["status", "--events", "10"]);
    assert_eq!(st["nodes"].as_array().unwrap().len(), 1);
    assert!(st["recent_events"].as_array().unwrap().len() >= 3);
    let tail = run_cli(&["--store", &ss, "tail", "--since", "0", "--json"]);
    let evs: Vec<Value> = tail
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        evs.len() >= 3
            && run_cli(&["--store", &ss, "events-since", "--since", "0", "--json"]) == tail
    );
    let store = impromptu_store::open_sqlite_store(&store_path).unwrap();
    assert_eq!(store.node_query(NodeQuery::default()).unwrap().len(), 1);
    assert!(store.edge_list(Some("i9"), None).unwrap().iter().any(|e| e.dst == "role:worker"));
    let last_seq = evs.last().unwrap()["seq"].as_u64().unwrap();
    assert_eq!(store.events_since(0, Some(20)).unwrap().last().unwrap().seq, last_seq);
    let put_task = run_j(&[
        "node",
        "put",
        "--id",
        "custom-t",
        "--tag",
        "task",
        "--body",
        "{\"title\":\"Typed\"}",
    ]);
    assert_eq!(put_task["node"]["tags"], serde_json::json!(["task"]));
    assert!(put_task["node"].get("kind").is_none());
    let q_tasks = run_j(&["node", "query", "--tag", "task"]);
    assert_eq!(
        q_tasks["nodes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["custom-t"]
    );
}

#[test] // allow_core_test
fn store_tail_follow_drains_full_batch_backlog_without_stalling() {
    use impromptu_store::Caller;
    #[cfg(unix)]
    use process_wrap::std::ProcessGroup;
    use process_wrap::std::{ChildWrapper, CommandWrap};
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    struct TestChildGroup {
        child: Box<dyn ChildWrapper>,
        #[cfg(unix)]
        pid: u32,
        kill_on_drop: bool,
    }
    impl TestChildGroup {
        fn spawn(cmd: Command) -> std::io::Result<Self> {
            let mut wrap = CommandWrap::from(cmd);
            #[cfg(unix)]
            wrap.wrap(ProcessGroup::leader());
            let child = wrap.spawn()?;
            #[cfg(unix)]
            let pid = child.id();
            Ok(Self {
                child,
                #[cfg(unix)]
                pid,
                kill_on_drop: true,
            })
        }
        fn kill_group(&mut self) {
            if self.child.kill().is_err() {
                let _ = self.child.try_wait();
            }
            #[cfg(unix)]
            if self.pid > 1 {
                if let Ok(raw) = i32::try_from(self.pid) {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(raw),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
            self.kill_on_drop = false;
        }
    }
    impl Drop for TestChildGroup {
        fn drop(&mut self) {
            if self.kill_on_drop {
                self.kill_group();
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("tail_follow.db");
    let store = impromptu_store::open_sqlite_store(&store_path).unwrap();
    let caller = Caller::new("tester");
    for i in 1..=5 {
        store.emit_event(&caller, "ping", "worker", Some(serde_json::json!({"i": i}))).unwrap();
    }

    let exe = std::env::current_exe().ok();
    let bin = option_env!("CARGO_BIN_EXE_store_cli")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            exe.as_ref().and_then(|e| Some(e.parent()?.join("store_cli"))).filter(|p| p.exists())
        })
        .or_else(|| {
            exe.as_ref()
                .and_then(|e| Some(e.parent()?.parent()?.join("store_cli")))
                .filter(|p| p.exists())
        })
        .or_else(|| std::env::var("TEST_SRCDIR").ok().and_then(|d| find_bin(d.as_ref())))
        .expect("store_cli");

    let ss = store_path.display().to_string();
    let mut cmd = Command::new(bin);
    cmd.args(["--store", &ss, "tail", "--since", "0", "--limit", "2", "--follow", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = TestChildGroup::spawn(cmd).unwrap();
    let stdout = group.child.inner_mut().stdout().take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if !line.trim().is_empty() && tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut seqs = Vec::new();
    for _ in 0..5 {
        let line = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("store tail --follow stalled on full-batch backlog");
        let v: Value = serde_json::from_str(&line).unwrap();
        seqs.push(v["seq"].as_u64().unwrap());
    }
    #[cfg(unix)]
    {
        let _ = group.child.signal(15);
        let status = group.child.wait().unwrap();
        group.kill_on_drop = false;
        assert!(status.success(), "store tail --follow should exit 0 on SIGTERM: {status}");
    }
    #[cfg(not(unix))]
    {
        group.kill_group();
        let _ = group.child.wait();
    }
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
}

#[test]
fn cli_rejects_reserved_store_principal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let out = Command::new(cli_bin())
        .args([
            "--store",
            db.to_str().unwrap(),
            "--principal",
            "store",
            "node",
            "put",
            "--body",
            "{\"msg\":\"attempt privilege escalation\"}",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "expected --principal store to fail: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("permission denied") && stderr.contains("store"),
        "expected permission denied for --principal store, got: {stderr}"
    );
}

#[test] // allow_core_test
fn store_cli_compact_dry_run_apply_and_rejects_agent_principal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("compact_cli.db");
    {
        let st = impromptu_store::Store::from_backend(std::sync::Arc::new(impromptu_store::SqliteBackend::open(&db).unwrap()));
        impromptu_store::seed_store_owner(st.backend().as_ref(), "human:owner").unwrap();
    }
    let ss = db.to_str().unwrap();

    for i in 0..5 {
        run_cli(&[
            "--store",
            ss,
            "node",
            "put",
            "--id",
            "agent:w1",
            "--body",
            &format!("{{\"tick\":{i}}}"),
        ]);
    }
    run_cli(&["--store", ss, "node", "put", "--id", "real-1", "--body", "{\"keep\":true}"]);

    // Non-human principal cannot run compact.
    let denied = Command::new(cli_bin())
        .args(["--store", ss, "--principal", "agent:w1", "compact", "--dry-run"])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("permission denied"));

    // Dry-run predicts 4 pruned events without mutating.
    let dry: Value = serde_json::from_str(&run_cli(&[
        "--store",
        ss,
        "--json",
        "compact",
        "--event-kind",
        "node.put",
        "--target-prefix",
        "agent:",
        "--keep-latest-per-target",
        "1",
        "--dry-run",
    ]))
    .unwrap();
    assert_eq!(dry["compact"]["dry_run"], true);
    assert_eq!(dry["compact"]["events_deleted"], 4);

    // Apply + idempotent second call.
    let apply: Value = serde_json::from_str(&run_cli(&[
        "--store",
        ss,
        "--json",
        "compact",
        "--event-kind",
        "node.put",
        "--target-prefix",
        "agent:",
        "--keep-latest-per-target",
        "1",
        "--purge-deleted-nodes",
    ]))
    .unwrap();
    assert_eq!(apply["compact"]["events_deleted"], 4);
    assert_eq!(apply["compact"]["events_after"], 2);
    assert_eq!(apply["compact"]["vacuumed"], true);

    let real: Value = serde_json::from_str(&run_cli(&["--store", ss, "--json", "node", "get", "--id", "real-1"])).unwrap();
    assert_eq!(real["node"]["body"]["keep"], true);
}
