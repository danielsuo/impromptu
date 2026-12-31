//! Unit and integration tests for OSS-first `diff_stat`, `ui_assets`, and lock-free ephemeral
//! `ui-fast` in `impromptu_flywheel`.

use axum::routing::get;
use axum::Router;
use impromptu_flywheel::diff_stat::{
    build_diff_stat_report_with_plugin_roots, collect_vcs_diff_stat, compute_snapshot_hash,
    format_diff_stat_text, is_generated_frontend_output,
    is_generated_frontend_output_with_plugin_roots, parse_git_diff_stats,
    parse_jj_full_commit_line, summarize_diff_stat, DiffStatOutput, VcsDiffOptions, VcsKind,
    MAX_FAST_TRACK_DIFF_LINE_BYTES, MAX_FAST_TRACK_GENERATED_LINE_BYTES,
};
use impromptu_flywheel::promote_train::{classify_batch_tier, BatchTier};
use impromptu_flywheel::ui_assets::{
    classify_docs_only_diff, classify_ui_only_diff, classify_ui_only_diff_with_plugin_roots,
    clear_ui_assets_overlay, compute_asset_manifest_hash, compute_ui_assets_dir_sha256,
    find_post_build_frontend_defect, find_stale_frontend_output, install_ui_assets_atomic,
    is_non_runtime_doc_rel, is_ui_asset_rel, manifest_key_to_repo_rel, prune_ui_assets_releases,
    rollback_ui_assets_overlay_if_sha, rollback_ui_assets_swap, stage_ui_assets_from_repo,
    verify_asset_manifest, AssetManifestEntry, RepoChangedFile, UiDiffClassification,
    ASSET_MANIFEST_REL, UI_ASSETS_LKG_LINK, UI_ASSETS_RELEASES_DIR,
};
use impromptu_flywheel::ui_fast::{
    evaluate_capture_summary, format_node_test_failure_detail, format_ui_fast_receipt_text,
    parse_ui_fast_paths, parse_ui_fast_viewports, run_cli_from_args, run_ui_fast,
    select_ui_cdp_invariant_tags, select_ui_unit_tests, UiFastCaptureEntry, UiFastCaptureSummary,
    UiFastConfig, UiFastStageStatus, UiViewport,
};
use impromptu_swarm::fast_track::{
    evaluate_fast_track, DiffStatReport as SwarmDiffStatReport, FastTrackDecision,
    ReviewFastTrackConfig,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

fn write_file(path: &Path, body: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

fn write_exec(path: &Path, body: &str) {
    write_file(path, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn make_hunk(rel: &str, removed: &[&str], added: &[&str]) -> String {
    let mut s = format!(
        "diff --git a/{rel} b/{rel}\nindex 1111111..2222222 100644\n--- a/{rel}\n+++ b/{rel}\n@@ -1,{} +1,{} @@\n",
        removed.len(),
        added.len()
    );
    for r in removed {
        s.push('-');
        s.push_str(r);
        s.push('\n');
    }
    for a in added {
        s.push('+');
        s.push_str(a);
        s.push('\n');
    }
    s
}

fn write_valid_manifest_repo(root: &Path, boot_js: &str, theme_css: &str, tokens_css: &str) {
    write_file(&root.join("clients/web/dist/boot.js"), boot_js);
    write_file(&root.join("clients/web/dist/theme.css"), theme_css);
    write_file(&root.join("clients/web/theme/tokens.css"), tokens_css);
    write_file(&root.join("clients/web/core/dist/app.js"), "export const app = 1;\n");
    write_file(&root.join("clients/web/dist/llms.txt"), "# docs\n");

    let mk_entry = |bytes: &[u8], mime: &str| {
        let sha = sha256_hex(bytes);
        AssetManifestEntry {
            bytes: bytes.len() as u64,
            gzip_bytes: bytes.len() as u64,
            mime: mime.to_string(),
            sha16: sha[..16].to_string(),
            sha256: sha,
        }
    };
    let mut assets = BTreeMap::new();
    assets.insert("ui/boot.js".to_string(), mk_entry(boot_js.as_bytes(), "text/javascript"));
    assets.insert("ui/theme.css".to_string(), mk_entry(theme_css.as_bytes(), "text/css"));
    assets.insert("ui/theme/tokens.css".to_string(), mk_entry(tokens_css.as_bytes(), "text/css"));
    assets.insert(
        "ui/core/app.js".to_string(),
        mk_entry(b"export const app = 1;\n", "text/javascript"),
    );
    let mut generated_docs = BTreeMap::new();
    generated_docs.insert("llms.txt".to_string(), mk_entry(b"# docs\n", "text/plain"));
    let hash = compute_asset_manifest_hash(&assets);
    let manifest = json!({
        "schema_version": 1,
        "asset_manifest_hash": hash,
        "ui_version": hash,
        "assets": assets,
        "generated_docs": generated_docs,
    });
    write_file(&root.join(ASSET_MANIFEST_REL), serde_json::to_vec_pretty(&manifest).unwrap());
}

fn tool_available(name: &str) -> bool {
    Command::new(name).arg("--version").output().is_ok_and(|o| o.status.success())
}

#[test]
fn diff_stat_excludes_generated_dist_and_counts_orphan_dist_only() {
    for yes in [
        "clients/web/dist/boot.js",
        "clients/web/dist/boot.css",
        "clients/web/dist/theme.css",
        "clients/web/dist/boot.js.map",
        "clients/web/dist/asset_manifest.json",
        "clients/web/dist/custom-elements.json",
        "clients/web/dist/llms.txt",
        "clients/web/core/dist/app.js",
        "packages/workbench/ui/dist/topbar.js",
        "packages/workbench/ui/dist/sub/panel.css",
        "packages/workbench/ui/asset_manifest.json",
    ] {
        assert!(is_generated_frontend_output(yes), "expected generated: {yes}");
    }
    for no in [
        "clients/web/dist/embedded_assets.in",
        "clients/web/dist/dist/boot.js",
        "clients/web/dist/other.json",
        "clients/web/core/app.js",
        "clients/web/tools/build_ui.mjs",
        "clients/web/scripts/dist/x.js",
        "clients/web/src/dist/x.js",
        "packages/workbench/ui/tests/dist/x.js",
        "vendor/plugins/foo/ui/dist/x.js",
    ] {
        assert!(!is_generated_frontend_output(no), "expected NOT generated: {no}");
    }
    // Custom downstream plugin roots work only when explicitly supplied.
    assert!(is_generated_frontend_output_with_plugin_roots(
        "vendor/plugins/foo/ui/dist/x.js",
        &["packages", "vendor/plugins"]
    ));

    // Normal UI diff with generated dist + manifest + test.
    let big_boot = "b".repeat(16 * 1024);
    let raw = format!(
        "{}{}{}{}{}",
        make_hunk("packages/workbench/ui/topbar.ts", &["a"], &["b", "c"]),
        make_hunk("packages/workbench/ui/tests/topbar.test.ts", &[], &["t1", "t2"]),
        make_hunk("packages/workbench/ui/dist/topbar.js", &[], &["d1", "d2", "d3", "d4"]),
        make_hunk("clients/web/dist/boot.js", &["old"], &[big_boot.as_str()]),
        make_hunk("clients/web/dist/asset_manifest.json", &["{\"a\":1}"], &["{\"a\":2}"]),
    );
    let (files, canon) = parse_git_diff_stats(raw.as_bytes()).unwrap();
    let snap = compute_snapshot_hash("42", &"a".repeat(40), "", &canon, raw.as_bytes());
    let (report, summary) =
        build_diff_stat_report_with_plugin_roots("42".into(), snap, files, &["packages"]);
    assert_eq!(summary.non_test_lines, 3);
    assert_eq!(summary.test_lines, 2);
    assert_eq!(summary.generated_dist_lines, 8);
    assert_eq!(summary.total_lines, 5);
    assert!(summary.ui_only);
    assert!(!summary.orphan_dist_only);
    assert_eq!(report.files.len(), 5, "all paths must stay in files for allowlist checks");

    // Wire JSON stays strictly compatible with impromptu_swarm::fast_track::DiffStatReport
    // (`#[serde(deny_unknown_fields)]`), and a single-scope UI diff with shared asset_manifest.json
    // is eligible for fast-track while multi-scope diffs stay gated by fast_track.
    let wire_json = serde_json::to_string(&report).unwrap();
    let swarm_report: SwarmDiffStatReport = serde_json::from_str(&wire_json).unwrap();
    assert_eq!(swarm_report.files.len(), 5);
    let ft_cfg = ReviewFastTrackConfig {
        enabled: true,
        diff_cmd: Some(vec!["imp".into(), "flywheel".into(), "diff-stat".into(), "--wire".into()]),
        ..ReviewFastTrackConfig::default()
    };
    let multi_decision = evaluate_fast_track(&ft_cfg, "42", &swarm_report, 1_000);
    assert!(
        matches!(&multi_decision, FastTrackDecision::Ineligible(r) if r.contains("multiple logical scopes")),
        "got {multi_decision:?}"
    );
    let single_raw = format!(
        "{}{}{}{}",
        make_hunk("packages/workbench/ui/topbar.ts", &["a"], &["b", "c"]),
        make_hunk("packages/workbench/ui/tests/topbar.test.ts", &[], &["t1", "t2"]),
        make_hunk("packages/workbench/ui/dist/topbar.js", &[], &["d1", "d2", "d3", "d4"]),
        make_hunk("clients/web/dist/asset_manifest.json", &["{\"a\":1}"], &["{\"a\":2}"]),
    );
    let (sg_files, sg_canon) = parse_git_diff_stats(single_raw.as_bytes()).unwrap();
    let sg_snap = compute_snapshot_hash("42", &"a".repeat(40), "", &sg_canon, single_raw.as_bytes());
    let (sg_report, sg_summary) =
        build_diff_stat_report_with_plugin_roots("42".into(), sg_snap, sg_files, &["packages"]);
    assert_eq!(sg_summary.non_test_lines, 3);
    assert_eq!(sg_summary.generated_dist_lines, 6);
    assert_eq!(sg_summary.total_lines, 5);
    let sg_swarm: SwarmDiffStatReport =
        serde_json::from_str(&serde_json::to_string(&sg_report).unwrap()).unwrap();
    let decision = evaluate_fast_track(&ft_cfg, "42", &sg_swarm, 1_000);
    assert!(matches!(decision, FastTrackDecision::Eligible(_)), "got {decision:?}");

    // Expanded output exposes `generated_dist_lines` and `orphan_dist_only`.
    let out = DiffStatOutput::from_parts(report.clone(), summary, Some("git"));
    let out_val = serde_json::to_value(&out).unwrap();
    assert_eq!(out_val["generated_dist_lines"], 8);
    assert_eq!(out_val["non_test_lines"], 3);
    assert_eq!(out_val["total_lines"], 5);
    assert_eq!(out_val["orphan_dist_only"], false);
    assert!(format_diff_stat_text(&report, &summary).contains("generated_dist_lines=8"));

    // Orphan dist/-only diff (0 hand-authored source files) MUST count in non_test_lines and
    // total_lines, remain un-zeroed in `files`, and be rejected by `evaluate_fast_track`.
    let orphan_raw = format!(
        "{}{}",
        make_hunk("clients/web/dist/boot.js", &["x"], &["y", "z"]),
        make_hunk("packages/workbench/ui/dist/topbar.js", &[], &["p1", "p2"]),
    );
    let (ofiles, ocanon) = parse_git_diff_stats(orphan_raw.as_bytes()).unwrap();
    let osnap = compute_snapshot_hash("43", &"b".repeat(40), "", &ocanon, orphan_raw.as_bytes());
    let (oreport, osummary) =
        build_diff_stat_report_with_plugin_roots("43".into(), osnap, ofiles, &["packages"]);
    assert!(osummary.orphan_dist_only);
    assert_eq!(osummary.generated_dist_lines, 5);
    assert_eq!(osummary.non_test_lines, 5);
    assert_eq!(osummary.total_lines, 5);
    assert_eq!(oreport.files.iter().map(|f| f.added + f.deleted).sum::<usize>(), 5);
    let oswarm: SwarmDiffStatReport =
        serde_json::from_str(&serde_json::to_string(&oreport).unwrap()).unwrap();
    let odecision = evaluate_fast_track(&ft_cfg, "43", &oswarm, 1_000);
    assert!(
        matches!(&odecision, FastTrackDecision::Ineligible(r) if r.contains("non-test UI source")),
        "got {odecision:?}"
    );

    // dist/ + test-only (still 0 hand-authored non-test UI source files) is also orphan.
    let dist_plus_test = format!(
        "{}{}",
        make_hunk("clients/web/dist/asset_manifest.json", &["1"], &["2"]),
        make_hunk("clients/web/tests/foo.test.ts", &[], &["t1", "t2", "t3"]),
    );
    let (dt_files, _) = parse_git_diff_stats(dist_plus_test.as_bytes()).unwrap();
    let dt_sum = summarize_diff_stat(&dt_files);
    assert!(dt_sum.orphan_dist_only);
    assert_eq!(dt_sum.generated_dist_lines, 2);
    assert_eq!(dt_sum.non_test_lines, 2);
    assert_eq!(dt_sum.test_lines, 3);
    assert_eq!(dt_sum.total_lines, 5);

    // Line-length caps still reject oversized hand-authored and generated lines.
    let bad_src = make_hunk("clients/web/core/app.ts", &[], &[&"x".repeat(MAX_FAST_TRACK_DIFF_LINE_BYTES + 1)]);
    assert!(parse_git_diff_stats(bad_src.as_bytes()).is_err());
    let bad_gen =
        make_hunk("clients/web/dist/boot.js", &[], &[&"x".repeat(MAX_FAST_TRACK_GENERATED_LINE_BYTES + 1)]);
    assert!(parse_git_diff_stats(bad_gen.as_bytes()).is_err());

    // Payload lines starting with `diff --git` inside a hunk are not misread as headers.
    let spoof = make_hunk("clients/web/core/app.ts", &[], &["diff --git a/evil.rs b/evil.rs", "+++ b/evil.rs"]);
    let (sfiles, _) = parse_git_diff_stats(spoof.as_bytes()).unwrap();
    assert_eq!(sfiles.len(), 1);
    assert_eq!(sfiles[0].added, 2);

    // Strict jj log line parsing.
    let cid = "c".repeat(64);
    assert_eq!(
        parse_jj_full_commit_line(&format!("{cid}\tfalse\ttrue\n"), "@").unwrap(),
        (cid, false, true)
    );
    assert!(parse_jj_full_commit_line("short\tfalse\tfalse\n", "@").is_err());

    // `is_new` is populated accurately from git/jj diff headers and round-trips through
    // `impromptu_swarm::fast_track::DiffStatReport` so pure-insertion edits to existing READMEs
    // stay eligible while newly created, copied, renamed, or headerless `.md` files fail closed.
    let existing_md_diff = make_hunk("README.md", &[], &["extra line"]);
    let (em_files, em_canon) = parse_git_diff_stats(existing_md_diff.as_bytes()).unwrap();
    assert_eq!(em_files[0].is_new, Some(false));
    let em_snap =
        compute_snapshot_hash("44", &"c".repeat(40), "", &em_canon, existing_md_diff.as_bytes());
    let (em_rep, _) =
        build_diff_stat_report_with_plugin_roots("44".into(), em_snap, em_files, &["packages"]);
    let em_swarm: SwarmDiffStatReport =
        serde_json::from_str(&serde_json::to_string(&em_rep).unwrap()).unwrap();
    assert!(matches!(
        evaluate_fast_track(&ft_cfg, "44", &em_swarm, 1_000),
        FastTrackDecision::Eligible(_)
    ));

    let new_md_diff = "diff --git a/NOTES.md b/NOTES.md\n\
new file mode 100644\n\
index 0000000..1111111\n\
--- /dev/null\n\
+++ b/NOTES.md\n\
@@ -0,0 +1 @@\n\
+hello\n";
    let (nm_files, nm_canon) = parse_git_diff_stats(new_md_diff.as_bytes()).unwrap();
    assert_eq!(nm_files[0].is_new, Some(true));
    let nm_snap =
        compute_snapshot_hash("45", &"d".repeat(40), "", &nm_canon, new_md_diff.as_bytes());
    let (nm_rep, _) =
        build_diff_stat_report_with_plugin_roots("45".into(), nm_snap, nm_files, &["packages"]);
    let nm_swarm: SwarmDiffStatReport =
        serde_json::from_str(&serde_json::to_string(&nm_rep).unwrap()).unwrap();
    assert!(matches!(
        evaluate_fast_track(&ft_cfg, "45", &nm_swarm, 1_000),
        FastTrackDecision::Ineligible(r) if r.contains("newly created markdown file")
    ));

    let status_cases = [
        (
            "diff --git a/EMPTY.md b/EMPTY.md\nnew file mode 100644\n",
            Some(true),
        ),
        (
            "diff --git a/NULL_OID.md b/NULL_OID.md\nindex 0000000000..01001956ee\n",
            Some(true),
        ),
        (
            "diff --git a/DEVNULL.md b/DEVNULL.md\n--- /dev/null\n+++ b/DEVNULL.md\n@@ -0,0 +1 @@\n+x\n",
            Some(true),
        ),
        (
            "diff --git a/README.md b/COPY.md\nsimilarity index 100%\ncopy from README.md\ncopy to COPY.md\n",
            Some(true),
        ),
        (
            "diff --git a/OLD.md b/NEW.md\nsimilarity index 100%\nrename from OLD.md\nrename to NEW.md\n",
            Some(false),
        ),
        (
            "diff --git a/GONE.md b/GONE.md\ndeleted file mode 100644\nindex 1111111..0000000\n--- a/GONE.md\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n",
            Some(false),
        ),
        (
            "diff --git a/AMBIG.md b/AMBIG.md\n@@ -0,0 +1 @@\n+x\n",
            None,
        ),
    ];
    for (raw_case, expected_is_new) in status_cases {
        let (parsed, _) = parse_git_diff_stats(raw_case.as_bytes()).unwrap();
        assert_eq!(parsed[0].is_new, expected_is_new, "case: {raw_case}");
    }
}

#[test]
fn collect_vcs_diff_stat_supports_hermetic_jj_and_git_plus_real_git() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let repo = ws.join("sub/repo");
    fs::create_dir_all(ws.join(".jj")).unwrap();
    fs::create_dir_all(&repo).unwrap();

    // Hermetic fake `jj` verifying monorepo prefix stripping, conflict rejection, and outside-repo rejection.
    let cid = "d".repeat(64);
    let diff_file = tmp.path().join("jj.diff");
    let mode_file = tmp.path().join("jj.mode");
    write_file(&mode_file, "ok");
    write_file(
        &diff_file,
        format!(
            "{}{}",
            make_hunk("sub/repo/clients/web/theme/tokens.css", &["a"], &["b"]),
            make_hunk("sub/repo/clients/web/dist/theme.css", &["x"], &["y", "z"]),
        ),
    );
    let fake_jj = tmp.path().join("fake-jj");
    write_exec(
        &fake_jj,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             mode=$(cat '{mode}')\n\
             case \"$*\" in\n\
               *\" root\") printf '%s\\n' '{ws}' ;;\n\
               *\" log \"*)\n\
                 if [ \"$mode\" = \"conflict\" ]; then printf '{cid}\\tfalse\\ttrue\\n';\n\
                 else printf '{cid}\\tfalse\\tfalse\\n'; fi ;;\n\
               *\" diff \"*) cat '{diff}' ;;\n\
               *) echo \"unexpected jj args: $*\" >&2; exit 2 ;;\n\
             esac\n",
            mode = mode_file.display(),
            ws = ws.display(),
            diff = diff_file.display(),
        ),
    );
    let opts = VcsDiffOptions { vcs: VcsKind::Auto, vcs_bin: Some(fake_jj), ..Default::default() };
    let collected = collect_vcs_diff_stat(&repo, &opts).unwrap();
    assert_eq!(collected.vcs, VcsKind::Jj);
    assert_eq!(collected.summary.non_test_lines, 2);
    assert_eq!(collected.summary.generated_dist_lines, 3);
    assert_eq!(collected.summary.total_lines, 2);
    assert!(!collected.summary.orphan_dist_only);
    assert_eq!(collected.report.files.len(), 2);
    assert_eq!(collected.report.files[1].added, 0);

    // Outside-prefix file fails closed.
    write_file(&diff_file, make_hunk("other/file.rs", &[], &["fn x() {}"]));
    assert!(collect_vcs_diff_stat(&repo, &opts).unwrap_err().contains("outside sub/repo/"));

    // Conflict fails closed.
    write_file(&mode_file, "conflict");
    assert!(collect_vcs_diff_stat(&repo, &opts).unwrap_err().contains("merge conflict"));

    // Hermetic fake `git` covering working-tree + untracked + commit revision + merge rejection.
    let grepo = tmp.path().join("fake-git-repo");
    fs::create_dir_all(grepo.join(".git")).unwrap();
    write_file(&grepo.join("clients/web/tests/new.test.ts"), "line1\nline2\n");
    let gcid = "e".repeat(40);
    let gdiff = tmp.path().join("git.diff");
    write_file(
        &gdiff,
        format!(
            "{}{}",
            make_hunk("clients/web/theme/tokens.css", &[], &["--x: 1;"]),
            make_hunk("clients/web/dist/theme.css", &[], &["--x:1;", "--y:2;"]),
        ),
    );
    let gmode = tmp.path().join("git.mode");
    write_file(&gmode, "ok");
    let fake_git = tmp.path().join("fake-git");
    write_exec(
        &fake_git,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             mode=$(cat '{gmode}')\n\
             case \"$*\" in\n\
               *\"--show-toplevel\"*) printf '%s\\n' '{grepo}' ;;\n\
               *\"ls-files -u\"*) [ \"$mode\" = \"conflict\" ] && printf '100644 {gcid} 1\\ta\\n' || true ;;\n\
               *\"rev-parse --verify\"*) printf '{gcid}\\n' ;;\n\
               *\"rev-list --parents\"*)\n\
                 if [ \"$mode\" = \"merge\" ]; then printf '{gcid} {gcid} {gcid}\\n';\n\
                 else printf '{gcid} {gcid}\\n'; fi ;;\n\
               *\"diff-tree\"*) cat '{gdiff}' ;;\n\
               *\" diff -U0\"*) cat '{gdiff}' ;;\n\
               *\"ls-files -z --others\"*) printf 'clients/web/tests/new.test.ts\\0' ;;\n\
               *) echo \"unexpected git args: $*\" >&2; exit 2 ;;\n\
             esac\n",
            gmode = gmode.display(),
            grepo = grepo.display(),
            gdiff = gdiff.display(),
        ),
    );
    let gopts =
        VcsDiffOptions { vcs: VcsKind::Git, vcs_bin: Some(fake_git.clone()), ..Default::default() };
    let gc = collect_vcs_diff_stat(&grepo, &gopts).unwrap();
    assert_eq!(gc.vcs, VcsKind::Git);
    assert_eq!(gc.summary.non_test_lines, 1);
    assert_eq!(gc.summary.test_lines, 2);
    assert_eq!(gc.summary.generated_dist_lines, 2);
    assert_eq!(gc.summary.total_lines, 3);
    assert_eq!(gc.report.files.len(), 3);
    assert!(gc.report.change_id.ends_with("+worktree"));
    assert_eq!(
        gc.report.files.iter().find(|f| f.path.ends_with(".test.ts")).and_then(|f| f.is_new),
        Some(true),
        "untracked git files must report is_new = Some(true)"
    );

    let rev_opts = VcsDiffOptions { revision: Some("HEAD".into()), ..gopts.clone() };
    let rc = collect_vcs_diff_stat(&grepo, &rev_opts).unwrap();
    assert_eq!(rc.report.change_id, gcid);
    assert_eq!(rc.summary.test_lines, 0);

    write_file(&gmode, "merge");
    assert!(collect_vcs_diff_stat(&grepo, &rev_opts).unwrap_err().contains("merge commit"));
    write_file(&gmode, "conflict");
    assert!(collect_vcs_diff_stat(&grepo, &gopts).unwrap_err().contains("merge conflict"));

    // Real `git` integration test whenever `git` is installed in the test environment.
    if tool_available("git") {
        let real = tmp.path().join("real-git");
        fs::create_dir_all(&real).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&real).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        write_file(&real.join("clients/web/theme/tokens.css"), ":root { --a: 1; }\n");
        write_file(&real.join("clients/web/dist/theme.css"), ":root{--a:1}\n");
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);

        // Orphan dist-only edit.
        write_file(&real.join("clients/web/dist/theme.css"), ":root{--a:2}\n:root{--b:3}\n");
        let orphan = collect_vcs_diff_stat(&real, &VcsDiffOptions::default()).unwrap();
        assert!(orphan.summary.orphan_dist_only);
        assert_eq!(orphan.summary.generated_dist_lines, 3);
        assert_eq!(orphan.summary.non_test_lines, 3);

        // Add hand-authored edit + untracked test file -> dist excluded.
        write_file(&real.join("clients/web/theme/tokens.css"), ":root { --a: 2; }\n");
        write_file(&real.join("clients/web/tests/t.test.ts"), "export const ok = true;\n");
        let wt = collect_vcs_diff_stat(&real, &VcsDiffOptions::default()).unwrap();
        assert!(!wt.summary.orphan_dist_only);
        assert_eq!(wt.summary.non_test_lines, 2);
        assert_eq!(wt.summary.test_lines, 1);
        assert_eq!(wt.summary.generated_dist_lines, 3);
        assert_eq!(wt.summary.total_lines, 3);

        // Commit and inspect `--rev HEAD`.
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "ui edit"]);
        let committed = collect_vcs_diff_stat(
            &real,
            &VcsDiffOptions { revision: Some("HEAD".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(committed.summary, wt.summary);
        assert_eq!(committed.report.files.len(), 3);
    }
}

#[test]
fn ui_assets_classifiers_manifest_atomic_swap_and_lkg_rollback() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    write_valid_manifest_repo(
        &repo,
        "export const boot = 1;\n",
        ":root{--v:1}\n",
        ":root { --v: 1; }\n",
    );
    write_file(&repo.join("clients/web/dist/embedded_assets.in"), "MUST_NOT_STAGE");
    write_file(&repo.join("clients/web/core/app.ts"), "export const app = 1;\n");
    write_file(&repo.join("clients/web/core/tsconfig.json"), "{}");
    write_file(&repo.join("packages/workbench/ui/dist/topbar.js"), "export const tb = 1;\n");
    write_file(&repo.join("packages/workbench/ui/tests/tb.test.ts"), "test");
    write_file(&repo.join("docs/impromptu-guide.md"), "# Guide\n");
    write_file(&repo.join("specs/offline.md"), "# Offline\n");
    write_file(&repo.join("README.md"), "# Repo\n");

    // Docs-only classifier allows non-runtime docs (incl. specs/*.md) and rejects
    // skills/prompts/AGENT.md/AGENTS.md.
    assert!(is_non_runtime_doc_rel("README.md"));
    assert!(is_non_runtime_doc_rel("LICENSE-MIT.txt"));
    assert!(is_non_runtime_doc_rel("specs/README.md"));
    assert!(is_non_runtime_doc_rel("specs/offline.md"));
    assert!(is_non_runtime_doc_rel("specs/adr/0001-impromptu-overview.md"));
    assert!(is_non_runtime_doc_rel("docs/impromptu-guide.md"));
    assert!(!is_non_runtime_doc_rel("LICENSE.rs"));
    assert!(!is_non_runtime_doc_rel("AGENT.md"));
    assert!(!is_non_runtime_doc_rel("AGENTS.md"));
    assert!(!is_non_runtime_doc_rel("agent/profiles/cos/AGENT.md"));
    assert!(!is_non_runtime_doc_rel("specs/AGENT.md"));
    assert!(!is_non_runtime_doc_rel("specs/AGENTS.md"));
    assert!(!is_non_runtime_doc_rel("specs/SKILL.md"));
    assert!(!is_non_runtime_doc_rel("specs/skills/foo.md"));
    assert!(!is_non_runtime_doc_rel("specs/system-prompt.md"));
    assert!(!is_non_runtime_doc_rel("specs/my-template.md"));
    assert!(!is_non_runtime_doc_rel("specs/data.json"));
    assert!(!is_non_runtime_doc_rel("docs/AGENT.md"));
    assert!(!is_non_runtime_doc_rel("docs/system-prompt.md"));
    assert!(!is_non_runtime_doc_rel("docs/skills/foo.md"));
    assert!(!is_non_runtime_doc_rel("docs/my-template.md"));
    let docs = classify_docs_only_diff(
        &repo,
        &[
            RepoChangedFile::new("docs/impromptu-guide.md", false),
            RepoChangedFile::new("specs/offline.md", false),
        ],
    )
    .unwrap();
    assert_eq!(docs, vec!["docs/impromptu-guide.md", "specs/offline.md"]);

    // UI-only classifier + freshness + post-build defect detection.
    let stale = [RepoChangedFile::new("clients/web/theme/tokens.css", false)];
    assert!(matches!(
        classify_ui_only_diff(&repo, &stale, false),
        UiDiffClassification::NeedsFrontendBuild { .. }
    ));
    assert!(find_stale_frontend_output(&repo, &stale, false).is_some());
    assert!(find_post_build_frontend_defect(&repo, &stale).is_none());

    let ready = [
        RepoChangedFile::new("clients/web/theme/tokens.css", false),
        RepoChangedFile::new("clients/web/dist/theme.css", false),
        RepoChangedFile::new(ASSET_MANIFEST_REL, false),
        RepoChangedFile::new("README.md", false),
    ];
    assert!(matches!(
        classify_ui_only_diff(&repo, &ready, false),
        UiDiffClassification::Ready { .. }
    ));
    assert!(matches!(
        classify_ui_only_diff(
            &repo,
            &[RepoChangedFile::new("clients/web/dist/embedded_assets.in", false)],
            false
        ),
        UiDiffClassification::RequiresBinaryBuild { .. }
    ));
    assert!(matches!(
        classify_ui_only_diff(&repo, &[RepoChangedFile::new("clients/web/dist/theme.css", true)], false),
        UiDiffClassification::RequiresBinaryBuild { .. }
    ));
    assert!(matches!(
        classify_ui_only_diff_with_plugin_roots(
            &repo,
            &[RepoChangedFile::new("vendor/plugins/x/ui/a.css", false)],
            false,
            &["packages", "vendor/plugins"]
        ),
        UiDiffClassification::Ready { .. }
    ));

    // Manifest verification succeeds on valid repo and rejects tampering.
    let verified = verify_asset_manifest(&repo).unwrap();
    assert_eq!(verified.asset_count, 4);
    assert_eq!(verified.generated_doc_count, 1);
    write_file(&repo.join("clients/web/dist/boot.js"), "export const boot = 999;\n");
    assert!(verify_asset_manifest(&repo).unwrap_err().contains("drifted"));
    write_file(&repo.join("clients/web/dist/boot.js"), "export const boot = 1;\n");

    // Staging excludes embedded_assets.in, .ts, tsconfig.json, and tests.
    let staged_dir = tmp.path().join("staged");
    let staged = stage_ui_assets_from_repo(&repo, &staged_dir).unwrap();
    assert!(!staged_dir.join("clients/web/dist/embedded_assets.in").exists());
    assert!(!staged_dir.join("clients/web/core/app.ts").exists());
    assert!(!staged_dir.join("clients/web/core/tsconfig.json").exists());
    assert!(!staged_dir.join("packages/workbench/ui/tests/tb.test.ts").exists());
    assert_eq!(compute_ui_assets_dir_sha256(&staged_dir).unwrap(), staged.assets_sha256);

    // Atomic symlink swap v1 -> v2 -> v3, idempotent no-op, .lkg rollback, clear, and prune.
    let state = tmp.path().join("state");
    let target = state.join("ui-assets");
    let swap1 = install_ui_assets_atomic(&repo, &target).unwrap();
    assert!(swap1.changed);
    assert!(swap1.previous.is_none());
    let sha1 = swap1.assets_sha256.clone().unwrap();

    let noop = install_ui_assets_atomic(&repo, &target).unwrap();
    assert!(!noop.changed);

    write_valid_manifest_repo(
        &repo,
        "export const boot = 2;\n",
        ":root{--v:2}\n",
        ":root { --v: 2; }\n",
    );
    let swap2 = install_ui_assets_atomic(&repo, &target).unwrap();
    assert!(swap2.changed);
    let sha2 = swap2.assets_sha256.clone().unwrap();
    assert_ne!(sha1, sha2);
    assert_eq!(
        fs::canonicalize(state.join(UI_ASSETS_LKG_LINK)).unwrap(),
        swap1.release_dir.clone().unwrap()
    );

    // Rollback-if-sha ignores mismatched SHA, respects dry_run, and reverts matching SHA to .lkg.
    assert!(!rollback_ui_assets_overlay_if_sha(&target, &sha1, false).unwrap());
    assert!(rollback_ui_assets_overlay_if_sha(&target, &sha2, true).unwrap());
    assert_eq!(compute_ui_assets_dir_sha256(&target).unwrap(), sha2);
    assert!(rollback_ui_assets_overlay_if_sha(&target, &sha2, false).unwrap());
    assert_eq!(compute_ui_assets_dir_sha256(&target).unwrap(), sha1);

    // Install v2 again, then clear + rollback_ui_assets_swap restores v2, then prune.
    let swap2b = install_ui_assets_atomic(&repo, &target).unwrap();
    let cleared = clear_ui_assets_overlay(&target).unwrap().unwrap();
    assert!(!target.exists());
    rollback_ui_assets_swap(&cleared).unwrap();
    assert_eq!(compute_ui_assets_dir_sha256(&target).unwrap(), sha2);
    write_valid_manifest_repo(
        &repo,
        "export const boot = 3;\n",
        ":root{--v:3}\n",
        ":root { --v: 3; }\n",
    );
    let swap3 = install_ui_assets_atomic(&repo, &target).unwrap();
    prune_ui_assets_releases(&target);
    let remaining: BTreeSet<PathBuf> = fs::read_dir(state.join(UI_ASSETS_RELEASES_DIR))
        .unwrap()
        .map(|e| fs::canonicalize(e.unwrap().path()).unwrap())
        .collect();
    assert_eq!(
        remaining,
        BTreeSet::from([swap2b.release_dir.unwrap(), swap3.release_dir.unwrap()])
    );

    // Symlinked asset fails closed.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            repo.join("README.md"),
            repo.join("clients/web/theme/evil.css"),
        )
        .unwrap();
        assert!(stage_ui_assets_from_repo(&repo, &tmp.path().join("bad-stage"))
            .unwrap_err()
            .contains("symlink"));
    }
}

#[test]
fn ui_fast_parsers_selectors_and_capture_evaluation() {
    assert_eq!(parse_ui_fast_paths("/, /settings").unwrap(), vec!["/", "/settings"]);
    assert!(parse_ui_fast_paths("//evil.example").is_err());
    assert!(parse_ui_fast_paths("relative").is_err());
    let vps = parse_ui_fast_viewports("1440x900, 390X844").unwrap();
    assert_eq!(vps.len(), 2);
    assert!(!vps[0].is_mobile() && vps[1].is_mobile());
    assert!(parse_ui_fast_viewports("100x900").is_err());

    let tmp = TempDir::new().unwrap();
    write_file(&tmp.path().join("clients/web/tests/invariants.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/m1a_core.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/m1a_core_cdp.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/core_runtime.test.ts"), "");
    write_file(&tmp.path().join("packages/workbench/ui/tests/topbar.test.ts"), "");
    let selected = select_ui_unit_tests(
        tmp.path(),
        &[RepoChangedFile::new("packages/workbench/ui/topbar.ts", false)],
        &["packages"],
    );
    let rels: Vec<String> = selected
        .iter()
        .map(|p| p.strip_prefix(tmp.path()).unwrap().display().to_string())
        .collect();
    assert_eq!(
        rels,
        vec!["clients/web/tests/invariants.test.ts", "packages/workbench/ui/tests/topbar.test.ts"]
    );
    let tags = select_ui_cdp_invariant_tags(&[RepoChangedFile::new(
        "packages/workbench/ui/omnibox.ts",
        false,
    )]);
    assert_eq!(tags, vec!["INV-COMPOSER-03", "INV-FOCUS-02"]);

    // evaluate_capture_summary overrides a forged `passed: true` when errors or overflow exist.
    let bad = UiFastCaptureSummary {
        captures: vec![UiFastCaptureEntry {
            path: "/".into(),
            url: "http://127.0.0.1:1/".into(),
            viewport: "390x844".into(),
            width: 390,
            height: 844,
            mobile: true,
            screenshot: PathBuf::from("01.png"),
            screenshot_bytes: 12,
            elapsed_ms: 5,
            scroll_width: 420,
            client_width: 390,
            overflow_px: 0,
            console_errors: vec!["boom".into()],
            page_errors: vec!["uncaught".into()],
            http_errors: vec!["HTTP 500 /api/x".into()],
            network_failures: vec!["net::ERR_FAILED /y".into()],
            passed: true,
            failures: vec![],
        }],
        ..Default::default()
    };
    let (evaluated, fails) = evaluate_capture_summary(
        bad,
        &["/".into()],
        &[UiViewport { width: 390, height: 844 }],
    );
    assert!(!evaluated.captures[0].passed);
    assert_eq!(evaluated.captures[0].overflow_px, 30);
    assert_eq!(evaluated.totals.console_errors, 1);
    assert_eq!(evaluated.totals.page_errors, 1);
    assert_eq!(evaluated.totals.http_errors, 1);
    assert_eq!(evaluated.totals.network_failures, 1);
    assert_eq!(evaluated.totals.overflow_violations, 1);
    assert_eq!(fails.len(), 5);
}

#[tokio::test]
async fn ui_fast_end_to_end_receipt_error_detection_and_no_stage_lock() {
    // Serve a real loopback `/readyz` endpoint that our hermetic fake `imp` advertises via
    // `<store>.ui.json` (no python3/node/chrome required in the sandbox).
    let app = Router::new().route("/readyz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ready_port = listener.local_addr().unwrap().port();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".jj")).unwrap();
    write_valid_manifest_repo(
        &repo,
        "export const boot = 1;\n",
        ":root{--v:1}\n",
        ":root { --v: 1; }\n",
    );
    write_file(&repo.join("tsconfig.json"), "{}");
    write_file(&repo.join("clients/web/tools/build_ui.mjs"), "// fake\n");
    write_file(&repo.join("clients/web/scripts/cdp_capture.ts"), "// fake\n");
    write_file(&repo.join("clients/web/tests/invariants.test.ts"), "// fake\n");
    write_file(&repo.join("clients/web/tests/invariants_cdp.test.ts"), "// fake\n");
    write_file(&repo.join("clients/web/dist/embedded_assets.in"), "v1\n");

    let diff_file = tmp.path().join("diff.patch");
    let cid = "f".repeat(64);
    let fake_jj = tmp.path().join("fake-jj");
    write_exec(
        &fake_jj,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             case \"$*\" in\n\
               *\" root\") printf '%s\\n' '{repo}' ;;\n\
               *\" log \"*) printf '{cid}\\tfalse\\tfalse\\n' ;;\n\
               *\" diff \"*) cat '{diff}' ;;\n\
             esac\n",
            repo = repo.display(),
            diff = diff_file.display(),
        ),
    );

    let mode_file = tmp.path().join("mode");
    write_file(&mode_file, "ok");
    let dist_sha_a = "1".repeat(64);
    let dist_sha_b = "2".repeat(64);
    let fake_node = tmp.path().join("fake-node");
    write_exec(
        &fake_node,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             mode=$(cat '{mode}')\n\
             case \"$*\" in\n\
               *\"build_ui.mjs\"*\"--check\"*)\n\
                 if [ \"$mode\" = \"nondet\" ]; then\n\
                   printf '{{\"ok\":true,\"dist_sha256\":\"{b}\",\"file_count\":4}}\\n'\n\
                 else\n\
                   printf '{{\"ok\":true,\"dist_sha256\":\"{a}\",\"file_count\":4}}\\n'\n\
                 fi ;;\n\
               *\"build_ui.mjs\"*)\n\
                 if [ \"$mode\" = \"embedded\" ]; then\n\
                   printf 'v2\\n' > '{repo}/clients/web/dist/embedded_assets.in'\n\
                 fi\n\
                 printf '{{\"ok\":true,\"dist_sha256\":\"{a}\",\"file_count\":4}}\\n' ;;\n\
               *\"cdp_capture.ts\"*)\n\
                 out=''\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = \"--out\" ]; then out=\"$2\"; shift 2; else shift; fi\n\
                 done\n\
                 printf 'PNG' > \"$out/01_root_1440x900.png\"\n\
                 if [ \"$mode\" = \"cdp_err\" ]; then\n\
                   printf '{{\"captures\":[{{\"path\":\"/\",\"url\":\"http://127.0.0.1:{port}/\",\"viewport\":\"1440x900\",\"width\":1440,\"height\":900,\"mobile\":false,\"screenshot\":\"%s/01_root_1440x900.png\",\"screenshot_bytes\":3,\"scroll_width\":1500,\"client_width\":1440,\"console_errors\":[\"bad console\"],\"page_errors\":[\"bad page\"],\"http_errors\":[\"HTTP 404 /x\"],\"network_failures\":[\"net::ERR_FAILED /y\"],\"passed\":false}}],\"chrome_launch_ms\":10}}\\n' \"$out\"\n\
                   exit 1\n\
                 fi\n\
                 printf '{{\"captures\":[{{\"path\":\"/\",\"url\":\"http://127.0.0.1:{port}/\",\"viewport\":\"1440x900\",\"width\":1440,\"height\":900,\"mobile\":false,\"screenshot\":\"%s/01_root_1440x900.png\",\"screenshot_bytes\":3,\"scroll_width\":1440,\"client_width\":1440,\"console_errors\":[],\"page_errors\":[],\"http_errors\":[],\"network_failures\":[],\"passed\":true}}],\"chrome_launch_ms\":10}}\\n' \"$out\" ;;\n\
               *\"--test \"*)\n\
                 [ \"$mode\" = \"unit_fail\" ] && {{ echo 'unit boom' >&2; exit 1; }} || exit 0 ;;\n\
               *\"invariants_cdp.test.ts\"*) exit 0 ;;\n\
               *) echo \"unexpected node args: $*\" >&2; exit 2 ;;\n\
             esac\n",
            mode = mode_file.display(),
            a = dist_sha_a,
            b = dist_sha_b,
            repo = repo.display(),
            port = ready_port,
        ),
    );

    let fake_tsc = tmp.path().join("fake-tsc");
    write_exec(
        &fake_tsc,
        &format!(
            "#!/bin/sh\n\
             [ \"$(cat '{mode}')\" = \"tsc_fail\" ] && {{ echo 'TS2322' >&2; exit 2; }} || exit 0\n",
            mode = mode_file.display()
        ),
    );

    let imp_env_log = tmp.path().join("imp_assets_root.txt");
    let fake_imp = tmp.path().join("fake-imp");
    write_exec(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             store=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = \"--state\" ]; then store=\"$2\"; shift 2; else shift; fi\n\
             done\n\
             printf '%s' \"${{IMP_UI_ASSETS_ROOT:-}}\" > '{env_log}'\n\
             printf '{{\"pid\":%d,\"port\":{port}}}\\n' \"$$\" > \"${{store}}.ui.json\"\n\
             trap 'exit 0' TERM INT\n\
             while :; do sleep 1; done\n",
            env_log = imp_env_log.display(),
            port = ready_port,
        ),
    );

    let mk_cfg = |out: PathBuf| {
        let mut cfg = UiFastConfig::new(&repo);
        cfg.paths = vec!["/".into()];
        cfg.viewports = vec![UiViewport { width: 1440, height: 900 }];
        cfg.out_dir = Some(out);
        cfg.vcs = VcsKind::Jj;
        cfg.vcs_bin = Some(fake_jj.clone());
        cfg.node_bin = Some(fake_node.clone());
        cfg.test_node_bin = Some(fake_node.clone());
        cfg.tsc_bin = Some(fake_tsc.clone());
        cfg.imp_bin = Some(fake_imp.clone());
        cfg.timeout = Duration::from_secs(15);
        cfg
    };

    // 1. Rejects non-UI diff.
    write_file(&diff_file, make_hunk("packages/flywheel/src/lib.rs", &[], &["// rs"]));
    let err = run_ui_fast(mk_cfg(tmp.path().join("o-rs"))).await.unwrap_err();
    assert!(err.contains("pure UI-asset diff"), "got: {err}");

    // 2. Rejects orphan dist/-only diff.
    write_file(&diff_file, make_hunk("clients/web/dist/theme.css", &["a"], &["b"]));
    let err = run_ui_fast(mk_cfg(tmp.path().join("o-orphan"))).await.unwrap_err();
    assert!(err.contains("orphan dist/-only"), "got: {err}");

    // 3. Pure UI diff passes end-to-end, sets IMP_UI_ASSETS_ROOT, uses no stage lock, and runs
    //    invariants.test.ts + path-matched invariants_cdp.test.ts.
    write_file(
        &diff_file,
        format!(
            "{}{}",
            make_hunk("clients/web/theme/tokens.css", &["a"], &["b"]),
            make_hunk("clients/web/dist/theme.css", &["x"], &["y", "z"]),
        ),
    );
    let ok = run_ui_fast(mk_cfg(tmp.path().join("o-ok"))).await.unwrap();
    assert!(ok.passed, "unexpected failures: {:?}", ok.failures);
    assert!(ok.deterministic_dist);
    assert!(!ok.shared_stage_lock_used);
    assert_eq!(ok.ephemeral_port, Some(ready_port));
    assert_eq!(ok.diff.non_test_lines, 2);
    assert_eq!(ok.diff.generated_dist_lines, 3);
    assert_eq!(ok.unit_test_files, vec!["clients/web/tests/invariants.test.ts"]);
    assert_eq!(ok.cdp_invariant_pattern.as_deref(), Some("INV-SCROLL-01|INV-LAYOUT-05"));
    assert_eq!(
        fs::read_to_string(&imp_env_log).unwrap(),
        fs::canonicalize(&repo).unwrap().display().to_string()
    );
    assert!(format_ui_fast_receipt_text(&ok).contains("ui-fast OK:"));

    // 4. Detects non-deterministic dist/.
    write_file(&mode_file, "nondet");
    let nd = run_ui_fast(mk_cfg(tmp.path().join("o-nd"))).await.unwrap();
    assert!(!nd.passed && !nd.deterministic_dist);
    assert_eq!(nd.stages.dist_check.status, UiFastStageStatus::Failed);

    // 5. Detects tsc --noEmit failure.
    write_file(&mode_file, "tsc_fail");
    let tf = run_ui_fast(mk_cfg(tmp.path().join("o-tsc"))).await.unwrap();
    assert!(!tf.passed);
    assert_eq!(tf.stages.typecheck.status, UiFastStageStatus::Failed);

    // 6. Detects console/page/HTTP>=400/network/overflow CDP errors.
    write_file(&mode_file, "cdp_err");
    let ce = run_ui_fast(mk_cfg(tmp.path().join("o-cdp"))).await.unwrap();
    assert!(!ce.passed);
    assert_eq!(ce.stages.capture.status, UiFastStageStatus::Failed);
    let totals = ce.capture.unwrap().totals;
    assert_eq!(
        (
            totals.console_errors,
            totals.page_errors,
            totals.http_errors,
            totals.network_failures,
            totals.overflow_violations
        ),
        (1, 1, 1, 1, 1)
    );

    // 7. Detects build modifying clients/web/dist/embedded_assets.in.
    write_file(&mode_file, "embedded");
    let emb = run_ui_fast(mk_cfg(tmp.path().join("o-emb"))).await.unwrap();
    assert!(!emb.passed);
    assert!(emb.failures.iter().any(|f| f.contains("embedded_assets.in")));

    // 8. CLI help works cleanly.
    run_cli_from_args(&["--help".into()], false).await.unwrap();
    run_cli_from_args(&["ui-fast".into(), "--help".into()], false).await.unwrap();

    server_handle.abort();
}

#[test]
fn shell_html_and_shell_boot_classification_freshness_manifest_and_staging() {
    for yes in [
        "clients/web/dist/shell.html",
        "clients/web/dist/shell_boot.js",
        "clients/web/shell/dist/direct_store_boot.js",
        "clients/web/shell/dist/direct_store_transport.js",
        "clients/web/shell/dist/store_http_client.js",
        "clients/web/shell/dist/webmcp_server.js",
    ] {
        assert!(is_generated_frontend_output(yes), "expected generated: {yes}");
        assert!(
            is_generated_frontend_output_with_plugin_roots(yes, &["packages", "vendor/plugins"]),
            "expected generated with custom plugin roots: {yes}"
        );
        assert!(is_ui_asset_rel(yes), "expected UI asset: {yes}");
    }
    for shell_ui_rel in [
        "clients/web/shell/shell_boot.ts",
        "clients/web/shell/direct_store_boot.ts",
        "clients/web/shell/direct_store_transport.ts",
        "clients/web/shell/store_http_client.ts",
        "clients/web/shell/webmcp_server.ts",
        "clients/web/shell/store_http_client.test.ts",
        "clients/web/shell/tests/foo.test.ts",
        "clients/web/shell/types.d.ts",
    ] {
        assert!(is_ui_asset_rel(shell_ui_rel), "expected UI asset/source/test: {shell_ui_rel}");
    }
    for not_generated in [
        "clients/web/shell/shell_boot.ts",
        "clients/web/shell/direct_store_transport.ts",
        "clients/web/shell/shell_boot.js",
        "clients/web/shell/shell.html",
        "clients/web/shell/tsconfig.json",
        "clients/web/dist/index.html",
        "clients/web/dist/SHELL.HTML",
        "clients/web/dist/sub/shell.html",
        "clients/web/dist/dist/shell.html",
        "clients/web/dist/embedded_assets.in",
        "packages/workbench/ui/dist/shell.html",
        "vendor/plugins/foo/ui/dist/shell.html",
    ] {
        assert!(
            !is_generated_frontend_output_with_plugin_roots(
                not_generated,
                &["packages", "vendor/plugins"]
            ),
            "expected NOT generated: {not_generated}"
        );
    }
    for not_ui_asset in [
        "clients/web/dist/index.html",
        "clients/web/dist/sub/shell.html",
        "clients/web/dist/embedded_assets.in",
        "clients/web/shell/tsconfig.json",
        "clients/web/shell/shell_boot.js",
        "clients/web/shell/shell.css",
        "clients/web/shell/sub/shell.css",
        "clients/web/shell/shell.html",
        "clients/web/shell/dist/shell_boot.js",
        "clients/web/shell/sub/mod.ts",
        "clients/web/shell/sub/dist/mod.js",
        "clients/web/shell/dist/sub/mod.js",
    ] {
        assert!(!is_ui_asset_rel(not_ui_asset), "expected NOT UI asset: {not_ui_asset}");
    }

    // Long minified generated lines in shell_boot.js and shell.html are accepted and excluded from
    // non_test_lines when paired with hand-authored clients/web/shell/shell_boot.ts.
    let long_shell_js = "x".repeat(MAX_FAST_TRACK_DIFF_LINE_BYTES + 1024);
    let long_shell_html = format!("<!doctype html><!--{}-->", "h".repeat(MAX_FAST_TRACK_DIFF_LINE_BYTES + 512));
    let paired_raw = format!(
        "{}{}{}{}",
        make_hunk("clients/web/shell/shell_boot.ts", &["const v = 1;"], &["const v = 2;"]),
        make_hunk("clients/web/dist/shell_boot.js", &["old"], &[long_shell_js.as_str()]),
        make_hunk("clients/web/dist/shell.html", &["<html>1</html>"], &[long_shell_html.as_str()]),
        make_hunk(ASSET_MANIFEST_REL, &["{\"v\":1}"], &["{\"v\":2}"]),
    );
    let (files, canon) = parse_git_diff_stats(paired_raw.as_bytes()).unwrap();
    let snap = compute_snapshot_hash("206", &"b".repeat(40), "", &canon, paired_raw.as_bytes());
    let (report, summary) =
        build_diff_stat_report_with_plugin_roots("206".into(), snap, files, &["packages"]);
    assert_eq!(summary.non_test_lines, 2);
    assert_eq!(summary.generated_dist_lines, 6);
    assert_eq!(summary.total_lines, 2);
    assert!(summary.ui_only);
    assert!(!summary.orphan_dist_only);
    assert_eq!(report.files.len(), 4);
    for f in &report.files {
        if f.path == "clients/web/shell/shell_boot.ts" {
            assert_eq!((f.added, f.deleted), (1, 1));
        } else {
            assert_eq!((f.added, f.deleted), (0, 0), "expected zeroed {}", f.path);
        }
    }

    // Orphan shell.html / shell_boot.js diffs stay flagged and un-zeroed.
    let orphan_raw = format!(
        "{}{}",
        make_hunk("clients/web/dist/shell.html", &["<html>1</html>"], &["<html>2</html>"]),
        make_hunk("clients/web/dist/shell_boot.js", &[], &["console.log(1);"]),
    );
    let (o_files, o_canon) = parse_git_diff_stats(orphan_raw.as_bytes()).unwrap();
    let o_snap = compute_snapshot_hash("207", &"c".repeat(40), "", &o_canon, orphan_raw.as_bytes());
    let (o_report, o_summary) =
        build_diff_stat_report_with_plugin_roots("207".into(), o_snap, o_files, &["packages"]);
    assert!(o_summary.orphan_dist_only);
    assert_eq!(o_summary.generated_dist_lines, 3);
    assert_eq!(o_summary.non_test_lines, 3);
    assert_eq!(o_summary.total_lines, 3);
    assert_eq!(
        o_report.files.iter().map(|f| f.added + f.deleted).sum::<usize>(),
        3
    );

    // Freshness, post-build defect detection, and BatchTier for clients/web/shell/shell_boot.ts ->
    // clients/web/dist/shell_boot.js (never satisfied by clients/web/dist/boot.js, even before shell_boot.js exists).
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let boot_js = b"export const boot = 1;\n";
    let theme_css = b":root{--v:1}\n";
    let shell_boot_js = b"export const shellBoot = 1;\n";
    let shell_html = b"<!doctype html><title>Impromptu</title>\n";
    write_file(&repo.join("clients/web/dist/boot.js"), boot_js);
    write_file(&repo.join("clients/web/dist/theme.css"), theme_css);
    write_file(&repo.join("clients/web/shell/shell_boot.ts"), "export const shellBoot = 1;\n");
    write_file(&repo.join("clients/web/shell/tsconfig.json"), "{}\n");
    write_file(&repo.join("clients/web/dist/index.html"), "<!doctype html>nope\n");
    write_file(&repo.join("clients/web/dist/embedded_assets.in"), "MUST_NOT_STAGE\n");

    let wrong_bundle = [
        RepoChangedFile::new("clients/web/shell/shell_boot.ts", false),
        RepoChangedFile::new("clients/web/dist/boot.js", false),
        RepoChangedFile::new(ASSET_MANIFEST_REL, false),
    ];
    assert!(matches!(
        classify_ui_only_diff(&repo, &wrong_bundle, false),
        UiDiffClassification::NeedsFrontendBuild { ref reason, .. }
            if reason.contains("clients/web/dist/shell_boot.js")
    ));
    assert!(
        find_post_build_frontend_defect(&repo, &[RepoChangedFile::new("clients/web/shell/shell_boot.ts", false)])
            .unwrap()
            .contains("clients/web/dist/shell_boot.js")
    );
    assert_eq!(classify_batch_tier(Some(&repo), &wrong_bundle, &["packages"]), BatchTier::Binary);

    // Write packed shell_boot.js, shell.html, and a manifest containing ui/shell_boot.js (not
    // ui/shell.html).
    write_file(&repo.join("clients/web/dist/shell_boot.js"), shell_boot_js);
    write_file(&repo.join("clients/web/dist/shell.html"), shell_html);
    let mk_entry = |bytes: &[u8], mime: &str| {
        let sha = sha256_hex(bytes);
        AssetManifestEntry {
            bytes: bytes.len() as u64,
            gzip_bytes: bytes.len() as u64,
            mime: mime.to_string(),
            sha16: sha[..16].to_string(),
            sha256: sha,
        }
    };
    let assets = BTreeMap::from([
        ("ui/boot.js".to_string(), mk_entry(boot_js, "text/javascript; charset=utf-8")),
        (
            "ui/shell_boot.js".to_string(),
            mk_entry(shell_boot_js, "text/javascript; charset=utf-8"),
        ),
        ("ui/theme.css".to_string(), mk_entry(theme_css, "text/css; charset=utf-8")),
    ]);
    let hash = compute_asset_manifest_hash(&assets);
    write_file(
        &repo.join(ASSET_MANIFEST_REL),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "asset_manifest_hash": hash,
            "ui_version": hash,
            "assets": assets,
        }))
        .unwrap(),
    );

    assert_eq!(manifest_key_to_repo_rel("ui/shell_boot.js").unwrap(), "clients/web/dist/shell_boot.js");
    assert_eq!(manifest_key_to_repo_rel("ui/shell.html").unwrap(), "clients/web/shell.html");
    assert_eq!(verify_asset_manifest(&repo).unwrap().asset_count, 3);

    // With shell_boot.js on disk, missing it in the diff is still stale; post-build check passes.
    assert!(find_stale_frontend_output(&repo, &wrong_bundle, false)
        .unwrap()
        .contains("clients/web/dist/shell_boot.js"));
    assert!(find_post_build_frontend_defect(
        &repo,
        &[RepoChangedFile::new("clients/web/shell/shell_boot.ts", false)]
    )
    .is_none());
    // Deleting clients/web/shell/shell_boot.ts while clients/web/dist/shell_boot.js remains is flagged as stale.
    assert!(find_post_build_frontend_defect(
        &repo,
        &[RepoChangedFile::new("clients/web/shell/shell_boot.ts", true)]
    )
    .unwrap()
    .contains("clients/web/dist/shell_boot.js"));

    let ready_shell = [
        RepoChangedFile::new("clients/web/shell/shell_boot.ts", false),
        RepoChangedFile::new("clients/web/dist/shell_boot.js", false),
        RepoChangedFile::new("clients/web/dist/shell.html", false),
        RepoChangedFile::new(ASSET_MANIFEST_REL, false),
    ];
    assert_eq!(
        classify_ui_only_diff(&repo, &ready_shell, false),
        UiDiffClassification::Ready {
            servable_files: vec![
                ASSET_MANIFEST_REL.to_string(),
                "clients/web/dist/shell.html".to_string(),
                "clients/web/dist/shell_boot.js".to_string(),
            ],
        }
    );
    assert_eq!(classify_batch_tier(Some(&repo), &ready_shell, &["packages"]), BatchTier::UiOnly);
    assert_eq!(classify_batch_tier(None, &ready_shell, &["packages"]), BatchTier::UiOnly);

    // Deletions and non-allowlisted shell/html files fail closed to binary build.
    for bad in [
        RepoChangedFile::new("clients/web/dist/shell.html", true),
        RepoChangedFile::new("clients/web/dist/shell_boot.js", true),
        RepoChangedFile::new("clients/web/dist/index.html", false),
        RepoChangedFile::new("clients/web/shell/tsconfig.json", false),
        RepoChangedFile::new("clients/web/shell/shell_boot.js", false),
        RepoChangedFile::new("clients/web/shell/shell.css", false),
        RepoChangedFile::new("clients/web/shell/shell.html", false),
        RepoChangedFile::new("clients/web/shell/dist/shell_boot.js", false),
        RepoChangedFile::new("clients/web/shell/sub/mod.ts", false),
        RepoChangedFile::new("clients/web/shell/sub/dist/mod.js", false),
        RepoChangedFile::new("clients/web/shell/dist/sub/mod.js", false),
    ] {
        assert!(
            matches!(
                classify_ui_only_diff(&repo, std::slice::from_ref(&bad), false),
                UiDiffClassification::RequiresBinaryBuild { .. }
            ),
            "expected RequiresBinaryBuild for {bad:?}"
        );
    }

    // Staging copies shell.html and shell_boot.js, passes manifest verification on the staged
    // overlay itself, and excludes shell_boot.ts, tsconfig.json, index.html, and embedded_assets.in.
    let staged_dir = tmp.path().join("staged");
    let staged = stage_ui_assets_from_repo(&repo, &staged_dir).unwrap();
    assert_eq!(fs::read(staged_dir.join("clients/web/dist/shell.html")).unwrap(), shell_html);
    assert_eq!(fs::read(staged_dir.join("clients/web/dist/shell_boot.js")).unwrap(), shell_boot_js);
    assert!(!staged_dir.join("clients/web/shell/shell_boot.ts").exists());
    assert!(!staged_dir.join("clients/web/shell/tsconfig.json").exists());
    assert!(!staged_dir.join("clients/web/dist/index.html").exists());
    assert!(!staged_dir.join("clients/web/dist/embedded_assets.in").exists());
    assert_eq!(verify_asset_manifest(&staged_dir).unwrap().asset_count, 3);
    assert_eq!(compute_ui_assets_dir_sha256(&staged_dir).unwrap(), staged.assets_sha256);

    // Compiled top-level clients/web/shell/*.ts -> clients/web/shell/dist/*.js modules:
    // freshness, post-build defect detection, staging, hashing, manifest verification,
    // non-servable test/.d.ts classification, and strict confinement on unserved/nested/symlinks.
    let direct_boot_js = b"export const directBoot = 1;\n";
    let direct_transport_js = b"export const directTransport = 1;\n";
    let store_http_js = b"export const storeHttp = 1;\n";
    let webmcp_js = b"export const webmcp = 1;\n";
    write_file(&repo.join("clients/web/shell/direct_store_boot.ts"), "export const directBoot = 1;\n");
    write_file(
        &repo.join("clients/web/shell/direct_store_transport.ts"),
        "export const directTransport = 1;\n",
    );
    write_file(&repo.join("clients/web/shell/store_http_client.ts"), "export const storeHttp = 1;\n");
    write_file(&repo.join("clients/web/shell/webmcp_server.ts"), "export const webmcp = 1;\n");
    write_file(&repo.join("clients/web/shell/store_http_client.test.ts"), "export const t = 1;\n");
    write_file(&repo.join("clients/web/shell/tests/foo.test.ts"), "export const t2 = 1;\n");
    write_file(&repo.join("clients/web/shell/types.d.ts"), "export type T = string;\n");
    // Unserved/nested paths that must never be copied into staged overlays.
    write_file(&repo.join("clients/web/shell/dist/shell_boot.js"), b"bad-shell-boot\n");
    write_file(&repo.join("clients/web/shell/shell_boot.js"), b"bad-top-shell-boot\n");
    write_file(&repo.join("clients/web/shell/shell.css"), b".bad{}\n");
    write_file(&repo.join("clients/web/shell/shell.html"), b"<html>bad</html>\n");
    write_file(&repo.join("clients/web/shell/sub/mod.ts"), "export const sub = 1;\n");
    write_file(&repo.join("clients/web/shell/sub/dist/mod.js"), b"export const sub = 1;\n");
    write_file(&repo.join("clients/web/shell/dist/sub/mod.js"), b"export const sub2 = 1;\n");

    // Before clients/web/shell/dist/direct_store_transport.js exists, clients/web/dist/boot.js does not satisfy it
    // and post-build check reports the missing output.
    let missing_shell_mod = [
        RepoChangedFile::new("clients/web/shell/direct_store_transport.ts", false),
        RepoChangedFile::new("clients/web/dist/boot.js", false),
        RepoChangedFile::new(ASSET_MANIFEST_REL, false),
    ];
    assert!(matches!(
        classify_ui_only_diff(&repo, &missing_shell_mod, false),
        UiDiffClassification::NeedsFrontendBuild { ref reason, .. }
            if reason.contains("clients/web/shell/dist/direct_store_transport.js")
    ));
    assert!(find_post_build_frontend_defect(
        &repo,
        &[RepoChangedFile::new("clients/web/shell/direct_store_transport.ts", false)]
    )
    .unwrap()
    .contains("clients/web/shell/dist/direct_store_transport.js"));

    // Write compiled clients/web/shell/dist/*.js outputs and rebuild manifest including all 4 modules.
    write_file(&repo.join("clients/web/shell/dist/direct_store_boot.js"), direct_boot_js);
    write_file(&repo.join("clients/web/shell/dist/direct_store_transport.js"), direct_transport_js);
    write_file(&repo.join("clients/web/shell/dist/store_http_client.js"), store_http_js);
    write_file(&repo.join("clients/web/shell/dist/webmcp_server.js"), webmcp_js);
    let mut full_assets = assets;
    full_assets.insert(
        "ui/shell/direct_store_boot.js".to_string(),
        mk_entry(direct_boot_js, "text/javascript; charset=utf-8"),
    );
    full_assets.insert(
        "ui/shell/direct_store_transport.js".to_string(),
        mk_entry(direct_transport_js, "text/javascript; charset=utf-8"),
    );
    full_assets.insert(
        "ui/shell/store_http_client.js".to_string(),
        mk_entry(store_http_js, "text/javascript; charset=utf-8"),
    );
    full_assets.insert(
        "ui/shell/webmcp_server.js".to_string(),
        mk_entry(webmcp_js, "text/javascript; charset=utf-8"),
    );
    let full_hash = compute_asset_manifest_hash(&full_assets);
    write_file(
        &repo.join(ASSET_MANIFEST_REL),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "asset_manifest_hash": full_hash,
            "ui_version": full_hash,
            "assets": full_assets,
        }))
        .unwrap(),
    );

    assert_eq!(
        manifest_key_to_repo_rel("ui/shell/direct_store_transport.js").unwrap(),
        "clients/web/shell/dist/direct_store_transport.js"
    );
    assert_eq!(verify_asset_manifest(&repo).unwrap().asset_count, 7);

    // Freshness, post-build check, and non-servable test/.d.ts classification.
    assert!(find_stale_frontend_output(&repo, &missing_shell_mod, false)
        .unwrap()
        .contains("clients/web/shell/dist/direct_store_transport.js"));
    assert!(find_post_build_frontend_defect(
        &repo,
        &[RepoChangedFile::new("clients/web/shell/direct_store_transport.ts", false)]
    )
    .is_none());
    assert!(find_post_build_frontend_defect(
        &repo,
        &[RepoChangedFile::new("clients/web/shell/direct_store_transport.ts", true)]
    )
    .unwrap()
    .contains("clients/web/shell/dist/direct_store_transport.js"));

    let ready_shell_mod = [
        RepoChangedFile::new("clients/web/shell/direct_store_transport.ts", false),
        RepoChangedFile::new("clients/web/shell/dist/direct_store_transport.js", false),
        RepoChangedFile::new("clients/web/shell/store_http_client.test.ts", false),
        RepoChangedFile::new("clients/web/shell/tests/foo.test.ts", false),
        RepoChangedFile::new("clients/web/shell/types.d.ts", false),
        RepoChangedFile::new(ASSET_MANIFEST_REL, false),
    ];
    assert_eq!(
        classify_ui_only_diff(&repo, &ready_shell_mod, false),
        UiDiffClassification::Ready {
            servable_files: vec![
                ASSET_MANIFEST_REL.to_string(),
                "clients/web/shell/dist/direct_store_transport.js".to_string(),
            ],
        }
    );

    // Staging copies all 4 compiled clients/web/shell/dist/*.js files, passes verify_asset_manifest,
    // excludes every unserved/test/.d.ts/raw-.ts/nested path, and reflects content mutations in
    // compute_ui_assets_dir_sha256.
    let staged_full = tmp.path().join("staged-full");
    let staged_full_rcpt = stage_ui_assets_from_repo(&repo, &staged_full).unwrap();
    assert_eq!(verify_asset_manifest(&staged_full).unwrap().asset_count, 7);
    assert_eq!(
        compute_ui_assets_dir_sha256(&staged_full).unwrap(),
        staged_full_rcpt.assets_sha256
    );
    for expected in [
        "clients/web/dist/shell_boot.js",
        "clients/web/shell/dist/direct_store_boot.js",
        "clients/web/shell/dist/direct_store_transport.js",
        "clients/web/shell/dist/store_http_client.js",
        "clients/web/shell/dist/webmcp_server.js",
    ] {
        assert!(staged_full.join(expected).is_file(), "expected staged: {expected}");
    }
    for excluded in [
        "clients/web/shell/shell_boot.ts",
        "clients/web/shell/direct_store_boot.ts",
        "clients/web/shell/direct_store_transport.ts",
        "clients/web/shell/store_http_client.ts",
        "clients/web/shell/webmcp_server.ts",
        "clients/web/shell/store_http_client.test.ts",
        "clients/web/shell/tests/foo.test.ts",
        "clients/web/shell/types.d.ts",
        "clients/web/shell/dist/shell_boot.js",
        "clients/web/shell/shell_boot.js",
        "clients/web/shell/shell.css",
        "clients/web/shell/shell.html",
        "clients/web/shell/tsconfig.json",
        "clients/web/shell/sub/mod.ts",
        "clients/web/shell/sub/dist/mod.js",
        "clients/web/shell/dist/sub/mod.js",
    ] {
        assert!(!staged_full.join(excluded).exists(), "must not stage: {excluded}");
    }

    let sha_before = compute_ui_assets_dir_sha256(&staged_full).unwrap();
    write_file(
        &staged_full.join("clients/web/shell/dist/direct_store_transport.js"),
        b"export const directTransport = 2;\n",
    );
    let sha_after = compute_ui_assets_dir_sha256(&staged_full).unwrap();
    assert_ne!(sha_before, sha_after, "mutating clients/web/shell/dist/*.js must change assets sha256");

    // Symlinked clients/web/shell, clients/web/shell/dist, or clients/web/shell/dist/x.js must fail closed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("outside");
        write_file(&outside.join("x.js"), b"export const x = 1;\n");

        let sym_file_repo = tmp.path().join("sym-file-repo");
        write_file(&sym_file_repo.join("clients/web/dist/boot.js"), boot_js);
        fs::create_dir_all(sym_file_repo.join("clients/web/shell/dist")).unwrap();
        symlink(outside.join("x.js"), sym_file_repo.join("clients/web/shell/dist/x.js")).unwrap();
        assert!(stage_ui_assets_from_repo(&sym_file_repo, &tmp.path().join("out-1")).is_err());
        assert!(compute_ui_assets_dir_sha256(&sym_file_repo).is_err());

        let sym_dist_repo = tmp.path().join("sym-dist-repo");
        write_file(&sym_dist_repo.join("clients/web/dist/boot.js"), boot_js);
        fs::create_dir_all(sym_dist_repo.join("clients/web/shell")).unwrap();
        symlink(&outside, sym_dist_repo.join("clients/web/shell/dist")).unwrap();
        assert!(stage_ui_assets_from_repo(&sym_dist_repo, &tmp.path().join("out-2")).is_err());
        assert!(compute_ui_assets_dir_sha256(&sym_dist_repo).is_err());

        let sym_shell_repo = tmp.path().join("sym-shell-repo");
        write_file(&sym_shell_repo.join("clients/web/dist/boot.js"), boot_js);
        fs::create_dir_all(sym_shell_repo.join("clients/web")).unwrap();
        symlink(&outside, sym_shell_repo.join("clients/web/shell")).unwrap();
        assert!(stage_ui_assets_from_repo(&sym_shell_repo, &tmp.path().join("out-3")).is_err());
        assert!(compute_ui_assets_dir_sha256(&sym_shell_repo).is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ui_fast_test_lanes_forward_resolved_imp_bin_chrome_bin_and_scrubbed_extra_env() {
    const GUARD: &str = "IMP_TEST_UI_FAST_LANE_ENV_CHILD";
    const MARKER: &str = "UI_FAST_LANE_ENV_CHILD_OK";

    if std::env::var_os(GUARD).is_none() {
        for ambient_imp_bin in [Some("/ambient/stale/imp"), None] {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "ui_fast_test_lanes_forward_resolved_imp_bin_chrome_bin_and_scrubbed_extra_env",
                "--nocapture",
            ])
            .env(GUARD, "1")
            .env_remove("IMP_CHROME_BIN")
            .env_remove("IMP_REQUIRE_CDP")
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .env("IMP_POSTGRES_URL", "postgres://user:dummy@127.0.0.1:5432/inherited")
            .env("DATABASE_URL", "postgres://user:dummy@127.0.0.1:5432/inherited_db")
            .env("PGPASSWORD", "inherited-pg-pw")
            .env("PGPASSFILE", "/tmp/inherited-pgpass")
            .env("OPENAI_API_KEY", "inherited-openai-key")
            .env("IMP_STORE_ADMIN_TOKEN", "inherited-admin-tok");
            match ambient_imp_bin {
                Some(v) => {
                    cmd.env("IMP_BIN", v);
                }
                None => {
                    cmd.env_remove("IMP_BIN");
                }
            }
            let out = cmd.output().expect("spawn re-exec ui_fast lane env test");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && stdout.contains(MARKER),
                "re-exec failed (ambient_imp_bin={ambient_imp_bin:?}): status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                out.status,
            );
        }
        return;
    }

    let app = Router::new().route("/readyz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ready_port = listener.local_addr().unwrap().port();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".jj")).unwrap();
    write_valid_manifest_repo(
        &repo,
        "export const boot = 1;\n",
        ":root{--v:1}\n",
        ":root { --v: 1; }\n",
    );
    write_file(&repo.join("tsconfig.json"), "{}");
    write_file(&repo.join("clients/web/tools/build_ui.mjs"), "// fake\n");
    write_file(&repo.join("clients/web/scripts/cdp_capture.ts"), "// fake\n");
    write_file(&repo.join("clients/web/tests/invariants.test.ts"), "// fake\n");
    write_file(&repo.join("clients/web/tests/invariants_cdp.test.ts"), "// fake\n");
    write_file(&repo.join("clients/web/dist/embedded_assets.in"), "v1\n");

    let diff_file = tmp.path().join("diff.patch");
    write_file(
        &diff_file,
        format!(
            "{}{}",
            make_hunk("clients/web/theme/tokens.css", &["a"], &["b"]),
            make_hunk("clients/web/dist/theme.css", &["x"], &["y"]),
        ),
    );
    let cid = "e".repeat(64);
    let fake_jj = tmp.path().join("fake-jj");
    write_exec(
        &fake_jj,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             case \"$*\" in\n\
               *\" root\") printf '%s\\n' '{repo}' ;;\n\
               *\" log \"*) printf '{cid}\\tfalse\\tfalse\\n' ;;\n\
               *\" diff \"*) cat '{diff}' ;;\n\
             esac\n",
            repo = repo.display(),
            diff = diff_file.display(),
        ),
    );

    let unit_env_log = tmp.path().join("unit_env.txt");
    let cdp_env_log = tmp.path().join("cdp_env.txt");
    let dist_sha = "3".repeat(64);
    let dump_env_snippet = "\
        printf 'IMP_BIN=%s\\n\
IMP_CHROME_BIN=%s\\n\
IMP_REQUIRE_CDP=%s\\n\
PYTHONDONTWRITEBYTECODE=%s\\n\
IMP_NO_DISCOVER_SYNC=%s\\n\
IMP_POSTGRES_URL=%s\\n\
DATABASE_URL=%s\\n\
PGPASSWORD=%s\\n\
PGPASSFILE=%s\\n\
OPENAI_API_KEY=%s\\n\
IMP_STORE_ADMIN_TOKEN=%s\\n' \
        \"${IMP_BIN-<unset>}\" \
        \"${IMP_CHROME_BIN-<unset>}\" \
        \"${IMP_REQUIRE_CDP-<unset>}\" \
        \"${PYTHONDONTWRITEBYTECODE-<unset>}\" \
        \"${IMP_NO_DISCOVER_SYNC-<unset>}\" \
        \"${IMP_POSTGRES_URL-<unset>}\" \
        \"${DATABASE_URL-<unset>}\" \
        \"${PGPASSWORD-<unset>}\" \
        \"${PGPASSFILE-<unset>}\" \
        \"${OPENAI_API_KEY-<unset>}\" \
        \"${IMP_STORE_ADMIN_TOKEN-<unset>}\"";
    let fake_node = tmp.path().join("fake-node");
    write_exec(
        &fake_node,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             case \"$*\" in\n\
               *\"build_ui.mjs\"*)\n\
                 printf '{{\"ok\":true,\"dist_sha256\":\"{sha}\",\"file_count\":4}}\\n' ;;\n\
               *\"cdp_capture.ts\"*)\n\
                 out=''\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = \"--out\" ]; then out=\"$2\"; shift 2; else shift; fi\n\
                 done\n\
                 printf 'PNG' > \"$out/01_root_1440x900.png\"\n\
                 printf '{{\"captures\":[{{\"path\":\"/\",\"url\":\"http://127.0.0.1:{port}/\",\"viewport\":\"1440x900\",\"width\":1440,\"height\":900,\"mobile\":false,\"screenshot\":\"%s/01_root_1440x900.png\",\"screenshot_bytes\":3,\"scroll_width\":1440,\"client_width\":1440,\"console_errors\":[],\"page_errors\":[],\"http_errors\":[],\"network_failures\":[],\"passed\":true}}],\"chrome_launch_ms\":10}}\\n' \"$out\" ;;\n\
               *\"--test \"*)\n\
                 {dump} > '{unit_log}'\n\
                 exit 0 ;;\n\
               *\"invariants_cdp.test.ts\"*)\n\
                 {dump} > '{cdp_log}'\n\
                 exit 0 ;;\n\
               *) echo \"unexpected node args: $*\" >&2; exit 2 ;;\n\
             esac\n",
            sha = dist_sha,
            port = ready_port,
            dump = dump_env_snippet,
            unit_log = unit_env_log.display(),
            cdp_log = cdp_env_log.display(),
        ),
    );

    let fake_tsc = tmp.path().join("fake-tsc");
    write_exec(&fake_tsc, "#!/bin/sh\nexit 0\n");

    let fake_chrome = tmp.path().join("fake-chrome");
    write_exec(&fake_chrome, "#!/bin/sh\nexit 0\n");

    let fake_imp = tmp.path().join("fake-imp");
    write_exec(
        &fake_imp,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             store=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = \"--state\" ]; then store=\"$2\"; shift 2; else shift; fi\n\
             done\n\
             printf '{{\"pid\":%d,\"port\":{port}}}\\n' \"$$\" > \"${{store}}.ui.json\"\n\
             trap 'exit 0' TERM INT\n\
             while :; do sleep 1; done\n",
            port = ready_port,
        ),
    );

    let parse_kv = |path: &Path| -> BTreeMap<String, String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };

    // Case 1: explicit cfg.imp_bin + cfg.chrome_bin = Some + conflicting/sensitive extra_server_env.
    let mut cfg = UiFastConfig::new(&repo);
    cfg.paths = vec!["/".into()];
    cfg.viewports = vec![UiViewport { width: 1440, height: 900 }];
    cfg.out_dir = Some(tmp.path().join("out-with-chrome"));
    cfg.vcs = VcsKind::Jj;
    cfg.vcs_bin = Some(fake_jj.clone());
    cfg.node_bin = Some(fake_node.clone());
    cfg.test_node_bin = Some(fake_node.clone());
    cfg.tsc_bin = Some(fake_tsc.clone());
    cfg.imp_bin = Some(fake_imp.clone());
    cfg.chrome_bin = Some(fake_chrome.clone());
    cfg.extra_server_env = vec![
        ("IMP_NO_DISCOVER_SYNC".into(), "1".into()),
        ("IMP_BIN".into(), "/clobber/imp".into()),
        ("IMP_CHROME_BIN".into(), "/clobber/chrome".into()),
        ("IMP_REQUIRE_CDP".into(), "0".into()),
        ("PYTHONDONTWRITEBYTECODE".into(), "0".into()),
        ("IMP_POSTGRES_URL".into(), "postgres://user:dummy@127.0.0.1:5432/extra".into()),
        ("DATABASE_URL".into(), "postgres://user:dummy@127.0.0.1:5432/extra_db".into()),
        ("PGPASSWORD".into(), "extra-pg-pw".into()),
        ("PGPASSFILE".into(), "/tmp/extra-pgpass".into()),
        ("OPENAI_API_KEY".into(), "extra-openai-key".into()),
    ];
    cfg.timeout = Duration::from_secs(15);

    let receipt = run_ui_fast(cfg).await.unwrap();
    assert!(receipt.passed, "expected ui-fast pass: {:?}", receipt.failures);
    assert_eq!(receipt.stages.unit_tests.status, UiFastStageStatus::Passed);
    assert_eq!(receipt.stages.cdp_invariants.status, UiFastStageStatus::Passed);

    let unit_env = parse_kv(&unit_env_log);
    let cdp_env = parse_kv(&cdp_env_log);
    for (lane, env) in [("unit_tests", &unit_env), ("cdp_invariants", &cdp_env)] {
        assert_eq!(
            env.get("IMP_BIN").map(String::as_str),
            Some(fake_imp.to_str().unwrap()),
            "{lane}: expected resolved cfg.imp_bin"
        );
        assert_eq!(
            env.get("IMP_CHROME_BIN").map(String::as_str),
            Some(fake_chrome.to_str().unwrap()),
            "{lane}: expected cfg.chrome_bin"
        );
        assert_eq!(
            env.get("IMP_NO_DISCOVER_SYNC").map(String::as_str),
            Some("1"),
            "{lane}: expected safe extra_server_env forwarded"
        );
        assert_eq!(
            env.get("PYTHONDONTWRITEBYTECODE").map(String::as_str),
            Some("1"),
            "{lane}: PYTHONDONTWRITEBYTECODE must not be clobbered"
        );
        for scrubbed in [
            "IMP_POSTGRES_URL",
            "DATABASE_URL",
            "PGPASSWORD",
            "PGPASSFILE",
            "OPENAI_API_KEY",
            "IMP_STORE_ADMIN_TOKEN",
        ] {
            assert_eq!(
                env.get(scrubbed).map(String::as_str),
                Some("<unset>"),
                "{lane}: expected {scrubbed} scrubbed"
            );
        }
    }
    assert_eq!(
        unit_env.get("IMP_REQUIRE_CDP").map(String::as_str),
        Some("<unset>"),
        "unit_tests: extra_server_env must not inject IMP_REQUIRE_CDP"
    );
    assert_eq!(
        cdp_env.get("IMP_REQUIRE_CDP").map(String::as_str),
        Some("1"),
        "cdp_invariants: IMP_REQUIRE_CDP must remain 1"
    );

    // Case 2: cfg.chrome_bin = None -> IMP_CHROME_BIN stays unset even if extra_server_env tries it.
    let mut cfg_no_chrome = UiFastConfig::new(&repo);
    cfg_no_chrome.paths = vec!["/".into()];
    cfg_no_chrome.viewports = vec![UiViewport { width: 1440, height: 900 }];
    cfg_no_chrome.out_dir = Some(tmp.path().join("out-no-chrome"));
    cfg_no_chrome.vcs = VcsKind::Jj;
    cfg_no_chrome.vcs_bin = Some(fake_jj);
    cfg_no_chrome.node_bin = Some(fake_node.clone());
    cfg_no_chrome.test_node_bin = Some(fake_node);
    cfg_no_chrome.tsc_bin = Some(fake_tsc);
    cfg_no_chrome.imp_bin = Some(fake_imp.clone());
    cfg_no_chrome.chrome_bin = None;
    cfg_no_chrome.extra_server_env = vec![
        ("IMP_NO_DISCOVER_SYNC".into(), "1".into()),
        ("IMP_CHROME_BIN".into(), "/clobber/chrome".into()),
    ];
    cfg_no_chrome.timeout = Duration::from_secs(15);

    let receipt_nc = run_ui_fast(cfg_no_chrome).await.unwrap();
    assert!(receipt_nc.passed, "expected ui-fast pass without chrome_bin: {:?}", receipt_nc.failures);
    for (lane, path) in [("unit_tests", &unit_env_log), ("cdp_invariants", &cdp_env_log)] {
        let env = parse_kv(path);
        assert_eq!(
            env.get("IMP_BIN").map(String::as_str),
            Some(fake_imp.to_str().unwrap()),
            "{lane} (no chrome): expected resolved cfg.imp_bin"
        );
        assert_eq!(
            env.get("IMP_CHROME_BIN").map(String::as_str),
            Some("<unset>"),
            "{lane} (no chrome): IMP_CHROME_BIN must remain unset when cfg.chrome_bin is None"
        );
    }

    server_handle.abort();
    println!("{MARKER}");
}

#[test]
fn select_ui_unit_tests_excludes_all_slow_and_perf_suites_case_insensitively() {
    let tmp = TempDir::new().unwrap();
    write_file(&tmp.path().join("clients/web/tests/invariants.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/m1a_core.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/m4b_chat.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/core_runtime.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/m4e_cem_and_gate.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/w6_motion_120hz.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/s2a_state_perf.test.ts"), "");
    write_file(&tmp.path().join("clients/web/tests/S2A_STATE_PERF.TEST.TS"), "");
    write_file(&tmp.path().join("clients/web/tests/W6_Motion_120Hz.test.ts"), "");

    // On a general `clients/web/` diff, all 4 slow/perf suites are excluded (case-insensitively)
    // while `invariants.test.ts` and regular unit suites remain selected.
    let selected_on_ui_diff = select_ui_unit_tests(
        tmp.path(),
        &[RepoChangedFile::new("clients/web/core/state.ts", false)],
        &["packages"],
    );
    let rels_ui: Vec<String> = selected_on_ui_diff
        .iter()
        .map(|p| p.strip_prefix(tmp.path()).unwrap().display().to_string())
        .collect();
    assert_eq!(
        rels_ui,
        vec![
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/m1a_core.test.ts",
            "clients/web/tests/m4b_chat.test.ts",
        ]
    );

    // Even when listed directly in `changed_files` (any case), slow/perf suites stay excluded.
    let selected_direct = select_ui_unit_tests(
        tmp.path(),
        &[
            RepoChangedFile::new("clients/web/tests/s2a_state_perf.test.ts", false),
            RepoChangedFile::new("clients/web/tests/S2A_STATE_PERF.TEST.TS", false),
            RepoChangedFile::new("clients/web/tests/core_runtime.test.ts", false),
            RepoChangedFile::new("clients/web/tests/m4e_cem_and_gate.test.ts", false),
            RepoChangedFile::new("clients/web/tests/w6_motion_120hz.test.ts", false),
        ],
        &["packages"],
    );
    let rels_direct: Vec<String> = selected_direct
        .iter()
        .map(|p| p.strip_prefix(tmp.path()).unwrap().display().to_string())
        .collect();
    assert_eq!(
        rels_direct,
        vec![
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/m1a_core.test.ts",
            "clients/web/tests/m4b_chat.test.ts",
        ]
    );

    // Outside `clients/web/`, a direct-file change to a slow suite selects nothing at all.
    let tmp_direct = TempDir::new().unwrap();
    write_file(&tmp_direct.path().join("other/s2a_state_perf.test.ts"), "");
    write_file(&tmp_direct.path().join("other/S2A_STATE_PERF.TEST.TS"), "");
    let selected_other = select_ui_unit_tests(
        tmp_direct.path(),
        &[
            RepoChangedFile::new("other/s2a_state_perf.test.ts", false),
            RepoChangedFile::new("other/S2A_STATE_PERF.TEST.TS", false),
        ],
        &["packages"],
    );
    assert!(selected_other.is_empty(), "expected slow suite excluded directly: {selected_other:?}");
}

#[test]
fn format_node_test_failure_detail_surfaces_early_spec_failures_strips_ansi_and_filters_directives()
{
    let filler = "    at Test.run (node:internal/test_runner/test:980:25)\n".repeat(60);
    let stdout = format!(
        "▶ chat suite\n\
         \x1b[31m  ✖ renders reply \x1b[90m(2.3ms)\x1b[39m\x1b[39m\n\
         \x1b[31m✖ chat suite \x1b[90m(4.7ms)\x1b[39m\x1b[39m\n\
         \x1b[31m✖ failing tests:\x1b[39m\n\n\
         test at clients/web/tests/m4b_chat.test.ts:12:3\n\
         \x1b[31m✖ renders reply \x1b[90m(2.3ms)\x1b[39m\x1b[39m\n\
         {filler}\n\
         test at clients/web/tests/m2a_sync.test.ts:8:1\n\
         \x1b[31m✖ sync reconnect with # TODO and (5ms) in name \x1b[90m(1.9ms)\x1b[39m\x1b[39m\n\
         {filler}\n\
         test at clients/web/tests/m2a_sync.test.ts:8:1\n\
         ✖ sync reconnect with # TODO and (5ms) in name (1.9ms)\n\n\
         test at clients/web/tests/m2a_sync.test.ts:20:1\n\
         ✖ todo bool (0.2ms) # TODO\n\n\
         test at clients/web/tests/m2a_sync.test.ts:21:1\n\
         ✖ todo custom (0.2ms) # deferred reason\n\n\
         test at clients/web/tests/syntax_bad.test.ts:1:1\n\
         ✖ /tmp/ws/clients/web/tests/syntax_bad.test.ts (105.1ms)\n\
           'test failed'\n\n\
         test at clients/web/tests/offline_sim.test.ts:44:1\n\
         ✖ replay queue (3.1ms)\n\
         {filler}"
    );
    assert!(stdout.len() > 4096, "fixture must exceed 2048-byte tail");

    let detail = format_node_test_failure_detail(stdout.as_bytes(), b"");
    let (summary, tail) = detail.split_once('\n').expect("expected summary line before tail");
    assert!(summary.len() <= 2048, "summary exceeds 2048B: {}", summary.len());
    assert!(!summary.contains('\x1b'), "ANSI escape leaked into summary: {summary}");
    assert!(summary.starts_with("failing tests (4): "), "unexpected summary: {summary}");
    assert!(summary.contains("clients/web/tests/m4b_chat.test.ts:12:3: renders reply"), "{summary}");
    assert!(
        summary.contains("clients/web/tests/m2a_sync.test.ts:8:1: sync reconnect with # TODO and (5ms) in name"),
        "{summary}"
    );
    assert!(summary.contains("clients/web/tests/syntax_bad.test.ts:1:1"), "{summary}");
    assert!(
        !summary.contains("/tmp/ws/clients/web/tests/syntax_bad.test.ts"),
        "file crash entry should not duplicate absolute path: {summary}"
    );
    assert!(summary.contains("clients/web/tests/offline_sim.test.ts:44:1: replay queue"), "{summary}");
    assert!(!summary.contains("todo bool"), "must skip # TODO directive: {summary}");
    assert!(!summary.contains("todo custom"), "must skip trailing # directive: {summary}");
    assert!(!summary.contains("chat suite"), "must not duplicate parent suite: {summary}");
    // Confirm earlier suites were actually clipped out of the raw 2048-byte tail.
    assert!(!tail.contains("m4b_chat.test.ts"), "tail should have clipped early suite");
    assert!(!tail.contains("m2a_sync.test.ts"), "tail should have clipped second early suite");
}

#[test]
fn format_node_test_failure_detail_handles_tap_streaming_spec_bounds_utf8_and_fallback() {
    // 1. TAP reporter: extracts leaf failures with YAML locations, skips subtestsFailed parents
    //    and skip/todo directives, unescapes `\#`, ignores `not okay`.
    let tap_filler_nested =
        "            at Test.run (node:internal/test_runner/test:980:25)\n".repeat(45);
    let tap_filler_root =
        "    at Test.run (node:internal/test_runner/test:980:25)\n".repeat(45);
    let tap = format!(
        concat!(
            "TAP version 13\n",
            "not okay false positive line\n",
            "# Subtest: outer\n",
            "    # Subtest: inner\n",
            "        not ok 1 - leaf fail with \\# TODO in name\n",
            "          ---\n",
            "          location: 'clients/web/tests/m4b_chat.test.ts:4:5'\n",
            "          failureType: 'testCodeFailure'\n",
            "          stack: |-\n",
            "{tap_filler_nested}",
            "          ...\n",
            "        not ok 2 - skipped case # SKIP reason\n",
            "        not ok 3 - todo case # todo later\n",
            "    not ok 1 - inner\n",
            "      ---\n",
            "      location: 'clients/web/tests/m4b_chat.test.ts:3:3'\n",
            "      failureType: 'subtestsFailed'\n",
            "      ...\n",
            "not ok 1 - outer\n",
            "  ---\n",
            "  location: 'clients/web/tests/m4b_chat.test.ts:2:1'\n",
            "  failureType: 'subtestsFailed'\n",
            "  ...\n",
            "not ok 2 - sync tail fail\n",
            "  ---\n",
            "  location: 'clients/web/tests/m2a_sync.test.ts:9:1'\n",
            "  failureType: 'testCodeFailure'\n",
            "  stack: |-\n",
            "{tap_filler_root}",
            "  ...\n",
        ),
        tap_filler_nested = tap_filler_nested,
        tap_filler_root = tap_filler_root,
    );
    let tap_detail = format_node_test_failure_detail(tap.as_bytes(), b"");
    let (tap_summary, tap_tail) = tap_detail.split_once('\n').unwrap();
    assert!(tap_summary.starts_with("failing tests (2): "), "{tap_summary}");
    assert!(
        tap_summary.contains("clients/web/tests/m4b_chat.test.ts:4:5: leaf fail with # TODO in name"),
        "{tap_summary}"
    );
    assert!(tap_summary.contains("clients/web/tests/m2a_sync.test.ts:9:1: sync tail fail"), "{tap_summary}");
    assert!(!tap_summary.contains("skipped case"), "{tap_summary}");
    assert!(!tap_summary.contains("todo case"), "{tap_summary}");
    assert!(!tap_summary.contains("inner"), "{tap_summary}");
    assert!(!tap_summary.contains("outer"), "{tap_summary}");
    assert!(!tap_summary.contains("false positive"), "{tap_summary}");
    assert!(!tap_tail.contains("m4b_chat.test.ts"), "early TAP suite should be clipped from tail");

    // 2. Streaming spec output without `✖ failing tests:` section deduplicates failed parents.
    let streaming = concat!(
        "▶ parent suite\n",
        "  ✖ child leaf (1.2ms)\n",
        "✖ parent suite (2.0ms)\n",
        "▶ solo suite\n",
        "✖ solo suite (3.0ms)\n",
    );
    let stream_detail = format_node_test_failure_detail(streaming.as_bytes(), b"");
    let (stream_summary, _) = stream_detail.split_once('\n').unwrap();
    assert_eq!(stream_summary, "failing tests (2): child leaf; solo suite");

    // 3. Item cap (> 20 items) reports `(+N more)` and stays <= 2048 bytes.
    let mut many = String::from("✖ failing tests:\n\n");
    for i in 1..=25 {
        many.push_str(&format!(
            "test at clients/web/tests/suite_{i:02}.test.ts:1:1\n✖ case {i:02} (1.0ms)\n\n"
        ));
    }
    let many_detail = format_node_test_failure_detail(many.as_bytes(), b"");
    let (many_summary, _) = many_detail.split_once('\n').unwrap();
    assert!(many_summary.len() <= 2048, "len={}", many_summary.len());
    assert!(many_summary.starts_with("failing tests (25): "), "{many_summary}");
    assert!(many_summary.ends_with(" (+5 more)"), "{many_summary}");
    assert!(many_summary.contains("suite_01.test.ts:1:1: case 01"), "{many_summary}");
    assert!(many_summary.contains("suite_20.test.ts:1:1: case 20"), "{many_summary}");
    assert!(!many_summary.contains("suite_21.test.ts"), "{many_summary}");

    // 4. Byte cap + multi-byte UTF-8 + invalid UTF-8 bytes never panic and respect <= 2048B.
    let mut utf8_bytes = Vec::from("✖ failing tests:\n\n".as_bytes());
    let wide_chunk = "日本語🚀—✖".repeat(25);
    for i in 1..=18 {
        utf8_bytes.extend_from_slice(
            format!("test at clients/web/tests/u{i:02}.test.ts:1:1\n✖ {i:02} {wide_chunk} ").as_bytes(),
        );
        utf8_bytes.extend_from_slice(&[0xff, 0xfe, 0x80]);
        utf8_bytes.extend_from_slice(b" (1.0ms)\n\n");
    }
    let utf8_detail = format_node_test_failure_detail(&utf8_bytes, &[0xff, 0xfe]);
    let (utf8_summary, _) = utf8_detail.split_once('\n').unwrap();
    assert!(
        utf8_summary.len() <= 2048,
        "UTF-8 summary exceeded 2048B cap: {}",
        utf8_summary.len()
    );
    assert!(utf8_summary.starts_with("failing tests (18): "), "{utf8_summary}");
    assert!(utf8_summary.contains(" (+") && utf8_summary.ends_with(" more)"), "{utf8_summary}");

    // 5. Zero matching failure markers (e.g., node crash on stderr) falls back to plain tail.
    let crash_stderr = b"SyntaxError: Unexpected token '}'\n    at Module._compile\n";
    let crash_detail = format_node_test_failure_detail(b"", crash_stderr);
    assert_eq!(crash_detail, "SyntaxError: Unexpected token '}'\n    at Module._compile");
    assert!(!crash_detail.contains("failing tests"));

    // 6. Empty output returns empty string cleanly.
    assert_eq!(format_node_test_failure_detail(b"", b""), "");
}
