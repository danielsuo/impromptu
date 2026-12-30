//! Integration tests for `--resume` / `--fork` and tape trace/replay CLI.

use super::common::{agent_cmd, find_tapes, has_all_msgs, read_tape_summary, run_agent_ok};
use clap::Parser;
use impromptu::{AgentCli, EngineCommand};
use std::fs;
use std::path::Path;

fn assert_branch(tape: &Path, turns: usize, has: &[&str], lacks: &[&str]) {
    let summary = read_tape_summary(tape);
    assert!(
        summary.turn_done_count == turns
            && has_all_msgs(&summary.messages, has)
            && lacks.iter().all(|s| !has_all_msgs(&summary.messages, &[s])),
        "turns={} (want {turns}) msgs={:?}",
        summary.turn_done_count,
        summary.messages.iter().map(|m| (&m.role, &m.content)).collect::<Vec<_>>()
    );
}

#[test] // allow_core_test
fn cli_parses_resume_fork_and_subprocess_end_to_end() {
    let r = AgentCli::try_parse_from(["agent", "run", "--resume", "s-1", "-p", "next"]).unwrap();
    assert_eq!((r.resume.as_deref(), r.opts.fork.as_deref()), (Some("s-1"), None));
    assert!(
        matches!(r.command, Some(EngineCommand::Run { prompt: Some(ref p), .. }) if p == "next")
    );
    let f = AgentCli::try_parse_from(["agent", "run", "--fork", "s-1:turn-1", "-p", "alt"]).unwrap();
    assert_eq!((f.opts.fork.as_deref(), f.resume.as_deref()), (Some("s-1:turn-1"), None));
    assert!(matches!(f.command, Some(EngineCommand::Run { prompt: Some(ref p), .. }) if p == "alt"));

    let tmp = tempfile::tempdir().unwrap();
    let (h, sh, si) = (tmp.path(), tmp.path().join("st"), tmp.path().join("st/impromptu"));
    fs::create_dir_all(&sh).unwrap();
    let bad = agent_cmd(h, &sh)
        .args(["run", "--resume", "a", "--fork", "b", "-p", "hi"])
        .output()
        .unwrap();
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(
        !bad.status.success()
            && (bad_err.contains("cannot be used with") || bad_err.contains("mutually exclusive")),
        "unexpected stderr: {bad_err}"
    );

    run_agent_ok(h, &sh, &["run", "-p", "first prompt"]);
    let tape1 = find_tapes(&si).into_iter().next().unwrap();
    let sess1 = read_tape_summary(&tape1).header.session_id.unwrap();
    let turn1 = format!("{sess1}:turn-1");
    for p in ["second prompt", "resumed third"] {
        run_agent_ok(h, &sh, &["run", "--resume", &sess1, "-p", p]);
    }
    assert_eq!(find_tapes(&si).len(), 1);
    assert_branch(&tape1, 3, &["first prompt", "second prompt", "resumed third"], &[]);

    run_agent_ok(h, &sh, &["run", "--fork", &turn1, "-p", "forked branch"]);
    let tapes2 = find_tapes(&si);
    let child = tapes2.iter().find(|p| *p != &tape1).unwrap();
    let clog = read_tape_summary(child);
    let hdr = (clog.header.parent_tape.as_deref(), clog.header.parent_node_id.as_deref());
    assert_eq!((tapes2.len(), hdr), (2, (Some(tape1.as_path()), Some(turn1.as_str()))));
    assert_branch(
        child,
        2,
        &["first prompt", "forked branch"],
        &["second prompt", "resumed third"],
    );
}
