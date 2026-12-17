use crate::common::*;
use impromptu_tape::{
    prune_tapes, prune_tapes_on_startup, PruneReport, TapeRetentionConfig as Cfg,
};
use std::fs;

async fn rec_rep(root: &Path, sess: &str, text: &str, reply: &str) -> PathBuf {
    let mut ctx = send_exts(ctx_m(vec![ok_text(reply)]).0, &[text], true);
    Tape::session(root, sess).run(&mut ctx).await.unwrap()
}
fn cfg(a: u64, t: u64, b: u64) -> Cfg {
    Cfg { max_age_secs: a, max_trajectories_bytes: t, max_blobs_bytes: b, prune_on_start: true }
}

#[tokio::test] // allow_core_test
async fn tape_retention_prunes_old_tapes_and_orphans_while_preserving_shared_blobs() {
    let (tmp, sys) = (td(), "S".repeat(3000));
    let p = |s: &str| tmp.path().join(s);
    let old_tape = rec_rep(tmp.path(), "old-session", &sys, &"O".repeat(3000)).await;
    let (old_dir, old_m) =
        (p("trajectories/2020-01-01"), p("trajectories/2020-01-01/old-session.jsonl"));
    fs::create_dir_all(&old_dir).unwrap();
    fs::rename(&old_tape, &old_m).unwrap();
    write_aged(&old_dir.join("old-session.segments.jsonl"), "{\"segment\":1}\n", 0);
    write_aged(&old_dir.join("ghost.segments.jsonl.gz"), b"ghost", 600);
    fs::read_dir(p("blobs")).unwrap().for_each(|e| backdate_file(&e.unwrap().path(), 864_000));
    backdate_file(&old_m, 864_000);
    let (dead_b, fresh_b) = (p("blobs/dead.json"), p("blobs/fresh.json"));
    write_aged(&dead_b, b"\"orphan\"", 864_000);
    write_aged(&fresh_b, b"\"fresh\"", 0);

    let new_tape = rec_rep(tmp.path(), "new-session", &sys, &"N".repeat(3000)).await;
    let rep: PruneReport = prune_tapes(tmp.path(), &cfg(7 * 86_400, 0, 0)).unwrap();
    assert!(rep.summary_line().contains("pruned 1 trajectory"));
    assert_eq!((rep.trajectories_deleted, rep.sidecars_deleted), (1, 2));
    assert!([&old_m, &old_dir, &dead_b].iter().all(|q| !q.exists()));
    assert!(fresh_b.exists() && new_tape.exists() && rep.blobs_deleted >= 2);
    assert!(!nodes(&new_tape).is_empty());
    replay_ok(&new_tape).await;
}

#[tokio::test] // allow_core_test
async fn tape_retention_enforces_byte_caps_oldest_first_and_protects_newest() {
    let (tmp, mut tapes) = (td(), Vec::new());
    for (i, ch) in [(1usize, 'A'), (2, 'B'), (3, 'C')] {
        let rep = ch.to_string().repeat(4096);
        let p = rec_rep(tmp.path(), &format!("s-{i}"), &format!("m-{i}"), &rep).await;
        backdate_file(&p, ((4 - i) * 400) as u64);
        tapes.push(p);
    }
    fs::read_dir(tmp.path().join("blobs"))
        .unwrap()
        .for_each(|e| backdate_file(&e.unwrap().path(), 400));
    let sz = fs::metadata(&tapes[2]).unwrap().len();
    let r1 = prune_tapes(tmp.path(), &cfg(0, sz * 2 + 10, 0)).unwrap();
    let b_cap = r1.blobs_bytes_retained / 2 + 10;
    let r2 = prune_tapes(tmp.path(), &cfg(0, 0, b_cap)).unwrap();
    let r3 = prune_tapes(tmp.path(), &cfg(0, 64, 64)).unwrap();
    assert!(r1.trajectories_deleted == 1 && r1.trajectories_retained == 2 && !tapes[0].exists());
    assert!(r2.blobs_deleted >= 1 && r2.blobs_bytes_retained <= b_cap);
    assert!(r3.trajectories_deleted == 1 && r3.trajectories_retained == 1);
    assert!(!tapes[1].exists() && tapes[2].exists());
}

#[test] // allow_core_test
fn tape_retention_config_fail_closed_skips_startup_prune() {
    let tmp = td();
    let orphan_b = tmp.path().join("blobs/aged_orphan.json");
    let expired_t = tmp.path().join("trajectories/2020-01-01/expired-startup.jsonl");
    write_aged(&orphan_b, b"\"keep\"", 864_000);
    write_aged(&expired_t, "{\"header\":{}}\n", 8 * 86_400);
    for (file, body) in [
        ("bad.toml", "[tape]\nprune_on_start = false\nmax_age_secs = \"7d\"\n"),
        ("unknown.toml", "[tape]\nmax_age_seconds = 60\n"),
    ] {
        let p = tmp.path().join(file);
        fs::write(&p, body).unwrap();
        assert!(Cfg::load(Some(&p)).is_err());
        prune_tapes_on_startup("imp", tmp.path(), Some(&p));
    }
    assert!(orphan_b.exists() && expired_t.exists());
}

#[test] // allow_core_test
fn prune_tapes_does_not_double_count_active_sidecars() {
    let tmp = td();
    let dir = tmp.path().join("trajectories/2026-11-29");
    let main_t = dir.join("sess.jsonl");
    let seg_t = dir.join("sess.segments.jsonl");
    let main_body = "{\"header\":{}}\n".repeat(4);
    let seg_body = "{\"segment\":1}\n".repeat(20);
    write_aged(&main_t, &main_body, 0);
    write_aged(&seg_t, &seg_body, 0);
    let rep = prune_tapes(tmp.path(), &cfg(0, 0, 0)).unwrap();
    let expected_bytes = main_body.len() as u64 + seg_body.len() as u64;
    assert_eq!(rep.trajectories_retained, 1, "sidecar counted as separate trajectory: {rep:?}");
    assert_eq!(rep.trajectories_bytes_retained, expected_bytes, "{rep:?}");
    assert!(main_t.exists() && seg_t.exists());
}

#[test] // allow_core_test
fn tape_runtime_fresh_start_prunes_aged_blobs_in_background() {
    use impromptu_tape::{TapeEnvConfig, TapePluginRuntime};
    use std::time::{Duration, Instant};

    let tmp = td();
    let dead_b = tmp.path().join("blobs/expired.json");
    let fresh_b = tmp.path().join("blobs/fresh.json");
    write_aged(&dead_b, b"\"old\"", 864_000);
    write_aged(&fresh_b, b"\"new\"", 0);

    let env_cfg = TapeEnvConfig {
        state_dir: Some(tmp.path().to_path_buf()),
        session: Some("bg-prune-sess".into()),
        prune: true,
        ..Default::default()
    };
    let _rt = TapePluginRuntime::from_config(env_cfg, "lead");

    let deadline = Instant::now() + Duration::from_secs(5);
    while dead_b.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!dead_b.exists(), "background startup prune should remove expired blob");
    assert!(fresh_b.exists(), "background startup prune must keep fresh blob");
}
