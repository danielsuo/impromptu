//! Deterministic unit and integration tests for OSS `TreeDigest`-bound `ProofReceipt`
//! deduplication, `[flywheel.verify]` config/schema parity, `imp flywheel proof` CLI,
//! `MergeTrain`/`PromoteTrain` lane wiring, and mixed-Store non-flywheel isolation.

use impromptu_flywheel::cli::run_cli_from_args;
use impromptu_flywheel::proof_receipt::{
    fingerprint_program_in_path, parse_proof_cache_from_env, policy_from_config,
    proof_cache_env_from_config, tasks_in_proof_scope, CheckRunRecord, CheckSpec, CheckSuiteSpec,
    ProofBeginOutcome, ProofLookup, ProofReceipt, ProofReceiptStore, ProofRejectReason,
    ProofRequirement, ProofRunOutcome, SkippedCheck, TapeSeqRange, ToolEnvSpec,
    WorkspaceProofTarget, DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS, ENV_PROOF_CACHE_DIR,
    ENV_PROOF_MAX_AGE_SECS, MAX_PROOF_RECEIPT_BYTES, MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS,
    MAX_PROOF_RECEIPT_MAX_AGE_SECS, PROOF_RECEIPT_SCHEMA_VERSION,
};
use impromptu_flywheel::tree_digest::{
    compute_binary_digests, compute_repo_tree_digest, compute_tree_digest_for_roots,
    validate_tree_digest_root, verify_binary_bundle, DevGateReceipt, TreeDigestOptions,
};
use impromptu_flywheel::{
    BatchTier, CmdPromoteRunner, CmdSubmitRunner, FlywheelConfig, IntegrationPrepReceipt,
    IntegrationWorkspaceOps, PreSubmitCheckScope, PromoteRunner, PromoteStepOutcome, PromoteTrain,
    ProofReceipt as ControlProofReceipt, ShellIntegrationWorkspaceOps, SubmitOutcome,
    SubmitRunner, VerifyProofReceipt, VerifyStackOutcome, FLYWHEEL_PLUGIN_TOML,
};
use impromptu_store::{human_caller, MemoryBackend, Node, NodePutReq, Store};
use impromptu_turn::DoorClass;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tempfile::TempDir;

const NOW: u64 = 1_798_080_000;
const HEX_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEX_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn write_file(path: &Path, bytes: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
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

fn seed_repo(root: &Path) {
    write_file(&root.join("Cargo.toml"), "[package]\nname = \"demo\"\n");
    write_file(&root.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n");
    write_file(&root.join("README.md"), "# demo\n");
    write_file(&root.join(".git/HEAD"), "ref: refs/heads/main\n");
    write_file(&root.join(".jj/repo/op"), "op-1\n");
    write_file(&root.join("target/debug/stamp"), "ignored-build-output\n");
}

fn sample_suite() -> CheckSuiteSpec {
    CheckSuiteSpec::new(
        "ci.fast",
        vec![
            CheckSpec::new("test", vec!["cargo".into(), "test".into(), "--workspace".into()]),
            CheckSpec::new("lint", vec!["cargo".into(), "clippy".into(), "--".into(), "-D".into(), "warnings".into()]),
        ],
    )
}

fn sample_env() -> impromptu_flywheel::ToolEnvDigest {
    ToolEnvSpec::new("linux", "x86_64")
        .with_tool("cargo", "cargo-1.85.0")
        .with_tool("rustc", "rustc-1.85.0")
        .with_env_str("RUSTFLAGS", Some("-Dwarnings"))
        .with_env_str("CARGO_OFFLINE", None)
        .digest()
        .unwrap()
}

fn make_req(ws: &Path, suite: CheckSuiteSpec) -> ProofRequirement {
    let tree_digest = compute_repo_tree_digest(ws, Some(100), false)
        .unwrap()
        .expect("non-empty repo");
    ProofRequirement {
        tree_digest,
        suite,
        tool_env: sample_env(),
        patch_sha256: Some(HEX_A.to_string()),
        bundle_sha256: Some(HEX_B.to_string()),
        max_age_secs: 3600,
        require_clean_tree: false,
    }
}

fn make_task(id: &str, tags: &[&str], body: Value) -> Node {
    Node {
        id: id.to_string(),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: "human:owner".to_string(),
        body,
        version: 1,
        updated_at: 1_000,
        deleted: false,
    }
}

fn put_task(store: &Store, id: &str, tags: &[&str], body: Value) -> Node {
    store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(id.to_string()),
                tags: tags.iter().map(|s| (*s).to_string()).collect(),
                body,
                expected_version: None,
            },
        )
        .unwrap()
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_json_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(p);
        }
    }
}

#[test]
fn proof_receipt_hit_and_invalidation_on_tree_mutations() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    let cache = ProofReceiptStore::new(tmp.path().join("cache"));
    seed_repo(&ws);

    let suite = sample_suite();
    let req = make_req(&ws, suite.clone());
    assert_eq!(cache.lookup(&req, NOW), ProofLookup::Miss(ProofRejectReason::NotFound));

    let outcome = ProofRunOutcome {
        checks_run: vec![
            CheckRunRecord {
                id: "lint".into(),
                cmd: vec!["cargo".into(), "clippy".into(), "--".into(), "-D".into(), "warnings".into()],
                exit_code: 0,
                duration_ms: 120,
                passed: Some(1),
                failed: Some(0),
                skipped: Some(0),
                log_url: Some("https://example.invalid/logs/1".into()),
            },
            CheckRunRecord {
                id: "test".into(),
                cmd: vec!["cargo".into(), "test".into(), "--workspace".into()],
                exit_code: 0,
                duration_ms: 450,
                passed: Some(14),
                failed: Some(0),
                skipped: Some(2),
                log_url: None,
            },
        ],
        checks_skipped: vec![SkippedCheck {
            id: "visual_capture".into(),
            reason: "no UI files touched".into(),
        }],
        door_class: DoorClass::Read,
        touched_paths: vec!["src/lib.rs".into(), "src/lib.rs".into(), "README.md".into()],
        undo_ref: Some("rev:abc123".into()),
        tape_seq_range: Some(TapeSeqRange { start: 10, end: 25 }),
    };
    let receipt: VerifyProofReceipt = ProofReceipt::build(&req, outcome, NOW).unwrap();
    assert_eq!(receipt.schema_version, PROOF_RECEIPT_SCHEMA_VERSION);
    assert_eq!(receipt.touched_paths, vec!["README.md", "src/lib.rs"]);
    assert_eq!(receipt.exit_codes, BTreeMap::from([("lint".into(), 0), ("test".into(), 0)]));
    assert_eq!(receipt.undo_ref.as_deref(), Some("rev:abc123"));
    assert_eq!(receipt.tape_seq_range, Some(TapeSeqRange { start: 10, end: 25 }));
    cache.record(&req, &receipt, NOW).unwrap();

    // Preserves distinct M2.1 control::ProofReceipt at crate root.
    let ctrl = ControlProofReceipt {
        op_id: "op-1".into(),
        store_seq: 1,
        door: DoorClass::TwoWay,
        actor: "human:owner".into(),
        touched_ids: vec![],
        undo: None,
    };
    assert_eq!(ctrl.op_id, "op-1");

    // Reordered checks + changed VCS/target metadata still hit identically.
    write_file(&ws.join(".git/HEAD"), "ref: refs/heads/other\n");
    write_file(&ws.join(".jj/repo/op"), "op-2\n");
    write_file(&ws.join("target/debug/stamp"), "new-build-output\n");
    let mut reversed = suite.clone();
    reversed.checks.reverse();
    let req_rev = make_req(&ws, reversed);
    assert_eq!(cache.lookup(&req_rev, NOW + 60), ProofLookup::Hit(Box::new(receipt.clone())));

    // 1-byte edit invalidates both store lookup and direct verify.
    write_file(&ws.join("src/lib.rs"), "pub fn answer() -> u32 { 43 }\n");
    let req_edit = make_req(&ws, suite.clone());
    assert!(matches!(cache.lookup(&req_edit, NOW + 60), ProofLookup::Miss(ProofRejectReason::NotFound)));
    assert!(matches!(receipt.verify(&req_edit, NOW + 60), Err(ProofRejectReason::TreeMismatch { .. })));

    // Restore -> hits again.
    write_file(&ws.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n");
    assert!(matches!(cache.lookup(&make_req(&ws, suite.clone()), NOW + 60), ProofLookup::Hit(_)));

    // Added untracked file (even empty) invalidates.
    write_file(&ws.join("src/untracked.rs"), "");
    let req_add = make_req(&ws, suite.clone());
    assert!(matches!(cache.lookup(&req_add, NOW + 60), ProofLookup::Miss(_)));
    assert!(matches!(receipt.verify(&req_add, NOW + 60), Err(ProofRejectReason::TreeMismatch { .. })));
    fs::remove_file(ws.join("src/untracked.rs")).unwrap();

    // Deleted file invalidates.
    fs::remove_file(ws.join("README.md")).unwrap();
    let req_del = make_req(&ws, suite.clone());
    assert!(matches!(cache.lookup(&req_del, NOW + 60), ProofLookup::Miss(_)));
    assert!(matches!(receipt.verify(&req_del, NOW + 60), Err(ProofRejectReason::TreeMismatch { .. })));
    write_file(&ws.join("README.md"), "# demo\n");

    // Executable bit flip invalidates on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ws.join("README.md"), fs::Permissions::from_mode(0o755)).unwrap();
        let req_mode = make_req(&ws, suite.clone());
        assert!(matches!(receipt.verify(&req_mode, NOW + 60), Err(ProofRejectReason::TreeMismatch { .. })));
        fs::set_permissions(ws.join("README.md"), fs::Permissions::from_mode(0o644)).unwrap();

        // Symlink target change invalidates.
        std::os::unix::fs::symlink("src/lib.rs", ws.join("link")).unwrap();
        let d1 = compute_repo_tree_digest(&ws, None, false).unwrap().unwrap();
        fs::remove_file(ws.join("link")).unwrap();
        std::os::unix::fs::symlink("README.md", ws.join("link")).unwrap();
        let d2 = compute_repo_tree_digest(&ws, None, false).unwrap().unwrap();
        assert_ne!(d1.sha256, d2.sha256);
        fs::remove_file(ws.join("link")).unwrap();
    }

    // Dirty tree provenance is rejected when require_clean_tree is set.
    let mut dirty_req = make_req(&ws, suite.clone());
    dirty_req.tree_digest.workspace_dirty = true;
    dirty_req.require_clean_tree = true;
    assert_eq!(receipt.verify(&dirty_req, NOW), Err(ProofRejectReason::DirtyTree));
}

#[test]
fn proof_receipt_rejects_suite_env_artifact_ttl_and_false_green_mismatches() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    seed_repo(&ws);
    let suite = sample_suite();
    let req = make_req(&ws, suite.clone());
    let receipt = ProofReceipt::build(
        &req,
        ProofRunOutcome::passed_suite(&suite, 50, vec![]),
        NOW,
    )
    .unwrap();

    // Suite mismatch: extra check, missing check, argv boundary shift, context change.
    let mut subset = req.clone();
    subset.suite.checks.pop();
    assert!(matches!(receipt.verify(&subset, NOW), Err(ProofRejectReason::SuiteMismatch { .. })));

    let mut superset = req.clone();
    superset.suite.checks.push(CheckSpec::new("fmt", vec!["cargo".into(), "fmt".into()]));
    assert!(matches!(receipt.verify(&superset, NOW), Err(ProofRejectReason::SuiteMismatch { .. })));

    let s_split = CheckSuiteSpec::new("s", vec![CheckSpec::new("c", vec!["sh".into(), "a".into(), "b".into()])]);
    let s_join = CheckSuiteSpec::new("s", vec![CheckSpec::new("c", vec!["sh".into(), "a b".into()])]);
    assert_ne!(s_split.fingerprint().unwrap(), s_join.fingerprint().unwrap());

    // Empty suite and duplicate check IDs fail closed.
    assert!(CheckSuiteSpec::new("empty", vec![]).fingerprint().is_err());
    assert!(CheckSuiteSpec::new(
        "dup",
        vec![
            CheckSpec::new("a", vec!["true".into()]),
            CheckSpec::new(" a ", vec!["true".into()]),
        ],
    )
    .fingerprint()
    .is_err());

    // Tool/env: unset vs empty string differ, and secret values never leak into JSON or Debug.
    let sentinel = "super-sensitive-value-987654321";
    let env_unset = ToolEnvSpec::new("linux", "x86_64").with_env_str("CUSTOM_FLAG", None);
    let env_empty = ToolEnvSpec::new("linux", "x86_64").with_env_str("CUSTOM_FLAG", Some(""));
    let env_secret = ToolEnvSpec::new("linux", "x86_64").with_env_str("CUSTOM_FLAG", Some(sentinel));
    assert_ne!(env_unset.digest().unwrap().sha256, env_empty.digest().unwrap().sha256);
    assert!(!format!("{env_secret:?}").contains(sentinel));
    let mut secret_req = req.clone();
    secret_req.tool_env = env_secret.digest().unwrap();
    assert!(matches!(receipt.verify(&secret_req, NOW), Err(ProofRejectReason::ToolEnvMismatch { .. })));
    let secret_receipt = ProofReceipt::build(
        &secret_req,
        ProofRunOutcome::passed_suite(&suite, 10, vec![]),
        NOW,
    )
    .unwrap();
    let encoded = serde_json::to_string(&secret_receipt).unwrap();
    assert!(!encoded.contains(sentinel));
    assert!(encoded.contains("CUSTOM_FLAG"));

    // Executable binary fingerprint changes on same-second edit and matches bare-name vs abs path.
    let bin_dir = tmp.path().join("bin");
    let tool = bin_dir.join("mytool");
    write_exec(&tool, "#!/bin/sh\necho v1\n");
    let fp_abs = fingerprint_program_in_path(&tool, Some(bin_dir.as_os_str())).unwrap();
    let fp_name = fingerprint_program_in_path(Path::new("mytool"), Some(bin_dir.as_os_str())).unwrap();
    assert_eq!(fp_abs, fp_name);
    write_exec(&tool, "#!/bin/sh\necho v2\n");
    let fp_v2 = fingerprint_program_in_path(&tool, Some(bin_dir.as_os_str())).unwrap();
    assert_ne!(fp_abs, fp_v2);

    // Patch & bundle digest mismatches.
    let mut bad_patch = req.clone();
    bad_patch.patch_sha256 = Some(HEX_B.to_string());
    assert_eq!(
        receipt.verify(&bad_patch, NOW),
        Err(ProofRejectReason::ArtifactMismatch { field: "patch_sha256" })
    );
    let mut bad_bundle = req.clone();
    bad_bundle.bundle_sha256 = None;
    assert_eq!(
        receipt.verify(&bad_bundle, NOW),
        Err(ProofRejectReason::ArtifactMismatch { field: "bundle_sha256" })
    );

    // Freshness boundaries: exact TTL ok, TTL+1 expired, max_age=0 expired, skew boundary.
    assert!(receipt.verify(&req, NOW + 3600).is_ok());
    assert!(matches!(receipt.verify(&req, NOW + 3601), Err(ProofRejectReason::Expired { .. })));
    let mut zero_ttl = req.clone();
    zero_ttl.max_age_secs = 0;
    assert!(matches!(receipt.verify(&zero_ttl, NOW), Err(ProofRejectReason::Expired { max_age_secs: 0, .. })));
    assert!(receipt.verify(&req, NOW - MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS).is_ok());
    assert!(matches!(
        receipt.verify(&req, NOW - MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS - 1),
        Err(ProofRejectReason::ClockSkew { .. })
    ));

    // False-green checks: skipped required check, non-zero exit, failed > 0, missing/extra exit_codes.
    let mut skipped_req_out = ProofRunOutcome::passed_suite(&suite, 10, vec![]);
    skipped_req_out.checks_skipped.push(SkippedCheck {
        id: "lint".into(),
        reason: "skipped".into(),
    });
    let r_skip = ProofReceipt::build(&req, skipped_req_out, NOW).unwrap();
    assert_eq!(
        r_skip.verify(&req, NOW),
        Err(ProofRejectReason::RequiredCheckSkipped { check_id: "lint".into() })
    );

    let mut fail_out = ProofRunOutcome::passed_suite(&suite, 10, vec![]);
    fail_out.checks_run[0].exit_code = 1;
    let r_fail = ProofReceipt::build(&req, fail_out, NOW).unwrap();
    assert!(matches!(r_fail.verify(&req, NOW), Err(ProofRejectReason::CheckFailed { exit_code: 1, .. })));

    let mut failed_count_out = ProofRunOutcome::passed_suite(&suite, 10, vec![]);
    failed_count_out.checks_run[0].failed = Some(1);
    let r_fc = ProofReceipt::build(&req, failed_count_out, NOW).unwrap();
    assert!(matches!(r_fc.verify(&req, NOW), Err(ProofRejectReason::CheckFailed { failed: 1, .. })));

    let mut bad_exit_map = receipt.clone();
    bad_exit_map.exit_codes.insert("extra".into(), 0);
    bad_exit_map.receipt_sha256 = bad_exit_map.compute_integrity_sha256();
    assert!(matches!(bad_exit_map.verify(&req, NOW), Err(ProofRejectReason::CheckSetMismatch(_))));

    // Inverted tape_seq_range rejected.
    let mut bad_range = ProofRunOutcome::passed_suite(&suite, 10, vec![]);
    bad_range.tape_seq_range = Some(TapeSeqRange { start: 9, end: 3 });
    assert!(matches!(ProofReceipt::build(&req, bad_range, NOW), Err(ProofRejectReason::InvalidReceipt(_))));

    // Non-ASCII tampered digest never panics in Display.
    let mut bad_utf8 = receipt.clone();
    bad_utf8.tree_sha256 = "é".repeat(20);
    bad_utf8.receipt_sha256 = bad_utf8.compute_integrity_sha256();
    let msg = bad_utf8.verify(&req, NOW).unwrap_err().to_string();
    assert!(msg.contains("mismatch"));
}

#[test]
fn proof_receipt_store_handles_corrupt_tampered_oversized_symlink_drift_and_prune() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    seed_repo(&ws);
    let cache = ProofReceiptStore::new(tmp.path().join("cache"));
    let suite = sample_suite();
    let req = make_req(&ws, suite.clone());
    let receipt = ProofReceipt::build(&req, ProofRunOutcome::passed_suite(&suite, 5, vec![]), NOW).unwrap();
    let path = cache.record(&req, &receipt, NOW).unwrap();

    // Corrupt / truncated JSON.
    fs::write(&path, "{not valid json").unwrap();
    assert!(matches!(cache.lookup(&req, NOW), ProofLookup::Miss(ProofRejectReason::CorruptJson(_))));

    // Unknown field rejected by deny_unknown_fields.
    let mut val = serde_json::to_value(&receipt).unwrap();
    val["unexpected_field"] = json!(true);
    fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
    assert!(matches!(cache.lookup(&req, NOW), ProofLookup::Miss(ProofRejectReason::CorruptJson(_))));

    // Unsupported schema version.
    let mut val = serde_json::to_value(&receipt).unwrap();
    val["schema_version"] = json!(99);
    fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
    assert_eq!(
        cache.lookup(&req, NOW),
        ProofLookup::Miss(ProofRejectReason::UnsupportedSchema { found: 99, expected: 1 })
    );

    // Tampered field without updating receipt_sha256.
    let mut val = serde_json::to_value(&receipt).unwrap();
    val["verified_at_epoch_secs"] = json!(NOW + 1);
    fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
    assert_eq!(cache.lookup(&req, NOW + 1), ProofLookup::Miss(ProofRejectReason::IntegrityMismatch));

    // Oversized file rejected.
    fs::write(&path, vec![b' '; (MAX_PROOF_RECEIPT_BYTES + 1) as usize]).unwrap();
    assert!(matches!(
        cache.lookup(&req, NOW),
        ProofLookup::Miss(ProofRejectReason::ReceiptTooLarge { .. })
    ));

    // Symlinked receipt file and symlinked shard dir refused on Unix.
    #[cfg(unix)]
    {
        let external = tmp.path().join("external.json");
        fs::write(&external, serde_json::to_vec(&receipt).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&external, &path).unwrap();
        assert!(matches!(
            cache.lookup(&req, NOW),
            ProofLookup::Miss(ProofRejectReason::UnsafeReceiptFile(_))
        ));

        let sym_cache = ProofReceiptStore::new(tmp.path().join("sym_cache"));
        let sym_path = sym_cache.receipt_path(&req).unwrap();
        fs::create_dir_all(sym_cache.root().join("v1")).unwrap();
        let real_shard = tmp.path().join("real_shard");
        fs::create_dir_all(&real_shard).unwrap();
        fs::copy(&external, real_shard.join(sym_path.file_name().unwrap())).unwrap();
        std::os::unix::fs::symlink(&real_shard, sym_path.parent().unwrap()).unwrap();
        assert!(matches!(
            sym_cache.lookup(&req, NOW),
            ProofLookup::Miss(ProofRejectReason::UnsafeReceiptFile(_))
        ));
    }

    // Cache nested inside workspace fails closed without creating files.
    let nested = ProofReceiptStore::new(ws.join(".proof-cache"));
    let target = WorkspaceProofTarget {
        workspace: &ws,
        roots: &["."],
        digest_options: TreeDigestOptions::default(),
        base_cl: None,
        workspace_dirty: false,
        require_clean_tree: false,
        suite: suite.clone(),
        tool_env: sample_env(),
        patch_sha256: None,
        bundle_sha256: None,
        max_age_secs: 3600,
    };
    assert!(matches!(
        nested.begin_workspace_proof(&target, NOW),
        ProofBeginOutcome::Miss {
            reason: ProofRejectReason::CacheInsideWorkspace { .. },
            pending: None,
        }
    ));
    assert!(!ws.join(".proof-cache").exists());

    // Mid-run tree drift refuses to mint a receipt.
    let drift_cache = ProofReceiptStore::new(tmp.path().join("drift_cache"));
    let pending = match drift_cache.begin_workspace_proof(&target, NOW) {
        ProofBeginOutcome::Miss { pending: Some(p), .. } => p,
        other => panic!("expected pending miss, got {other:?}"),
    };
    write_file(&ws.join("src/lib.rs"), "pub fn answer() -> u32 { 99 }\n");
    let err = drift_cache
        .commit_workspace_proof(
            &pending,
            &TreeDigestOptions::default(),
            ProofRunOutcome::passed_suite(&suite, 10, vec![]),
            NOW + 1,
        )
        .unwrap_err();
    assert!(matches!(err, ProofRejectReason::MidRunTreeDrift { .. }));
    assert!(!drift_cache.root().exists());

    // Prune removes expired and (when requested) corrupt receipts while keeping fresh ones.
    let prune_cache = ProofReceiptStore::new(tmp.path().join("prune_cache"));
    let fresh_req = make_req(&ws, suite.clone());
    let fresh = ProofReceipt::build(&fresh_req, ProofRunOutcome::passed_suite(&suite, 1, vec![]), NOW).unwrap();
    prune_cache.record(&fresh_req, &fresh, NOW).unwrap();
    let mut old_req = fresh_req.clone();
    old_req.suite.name = "ci.old".into();
    let old = ProofReceipt::build(&old_req, ProofRunOutcome::passed_suite(&old_req.suite, 1, vec![]), NOW - 7200).unwrap();
    prune_cache.record(&old_req, &old, NOW - 7200).unwrap();
    let corrupt_path = prune_cache.root().join("v1/00/dead.json");
    write_file(&corrupt_path, "broken");

    let rep1 = prune_cache.prune(NOW, 3600, false).unwrap();
    assert_eq!((rep1.scanned, rep1.kept, rep1.removed_expired, rep1.removed_corrupt), (3, 2, 1, 0));
    let rep2 = prune_cache.prune(NOW, 3600, true).unwrap();
    assert_eq!((rep2.scanned, rep2.kept, rep2.removed_expired, rep2.removed_corrupt), (2, 1, 0, 1));
    assert!(matches!(prune_cache.lookup(&fresh_req, NOW), ProofLookup::Hit(_)));
}

#[test]
fn proof_receipt_tree_digest_helpers_config_schema_and_boundary() {
    // Root validation rejects traversal and absolute paths.
    assert_eq!(validate_tree_digest_root(".").unwrap(), ".");
    assert_eq!(validate_tree_digest_root("plugins/flywheel/").unwrap(), "plugins/flywheel");
    for bad in ["", "../escape", "a/../b", "/etc", "a\\b", "a\0b"] {
        assert!(validate_tree_digest_root(bad).is_err(), "expected {bad:?} rejected");
    }
    let tmp = TempDir::new().unwrap();
    assert!(compute_tree_digest_for_roots(tmp.path(), &["../outside"], None, false).is_err());

    // verify_binary_bundle + DevGateReceipt::covers_custom_gate_cmd / is_complete_pass_for.
    let bins = tmp.path().join("bins");
    write_exec(&bins.join("imp"), "#!/bin/sh\necho 1\n");
    let (digests, bundle) = compute_binary_digests(&bins, &["imp".to_string()]).unwrap();
    assert!(verify_binary_bundle(&bins, &digests, &bundle).is_ok());
    assert!(verify_binary_bundle(&bins, &BTreeMap::new(), &bundle).is_err());
    assert!(verify_binary_bundle(&bins, &digests, HEX_A).is_err());
    write_exec(&bins.join("imp"), "#!/bin/sh\necho 2\n");
    assert!(verify_binary_bundle(&bins, &digests, &bundle).is_err());

    let gr = DevGateReceipt {
        verified_at_epoch_secs: NOW,
        tree_sha256: HEX_A.into(),
        bundle_sha256: HEX_B.into(),
        cl: Some(10),
        runner: None,
        test_targets: vec![],
        tests_passed: true,
        ui_audit_required: false,
        ui_audit_passed: false,
        readyz_ok: true,
        dev_boot_id: Some("b1".into()),
        custom_gate_cmd: Some("  ./check.sh --fast ".into()),
    };
    assert!(gr.is_complete_pass_for(HEX_A, HEX_B));
    assert!(gr.covers_custom_gate_cmd("./check.sh --fast", HEX_A, HEX_B, NOW, 60).is_ok());
    assert!(gr.covers_custom_gate_cmd("./check.sh --full", HEX_A, HEX_B, NOW, 60).is_err());

    // Env parser fails closed on malformed or out-of-range TTL.
    assert_eq!(parse_proof_cache_from_env(None, None).unwrap(), None);
    assert_eq!(parse_proof_cache_from_env(Some("/var/cache/p"), Some("0")).unwrap(), None);
    assert_eq!(
        parse_proof_cache_from_env(Some("/var/cache/p"), None).unwrap(),
        Some((PathBuf::from("/var/cache/p"), DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS))
    );
    assert!(parse_proof_cache_from_env(Some("/var/cache/p"), Some("abc")).is_err());
    assert!(parse_proof_cache_from_env(
        Some("/var/cache/p"),
        Some(&(MAX_PROOF_RECEIPT_MAX_AGE_SECS + 1).to_string())
    )
    .is_err());

    // FlywheelConfig::validate enforces disjoint cache dir, TTL cap, roots, and env keys.
    let mut cfg = FlywheelConfig::default();
    cfg.workspace.root = Some("/var/tmp/fw-ws".into());
    cfg.verify.receipt_cache_dir = Some("/var/tmp/fw-cache".into());
    cfg.verify.tree_digest_roots = vec!["plugins/flywheel".into()];
    cfg.verify.receipt_env_keys = vec!["MY_FLAG_1".into()];
    assert!(cfg.validate().is_ok());
    assert!(policy_from_config(&cfg).is_some());
    assert_eq!(proof_cache_env_from_config(&cfg).len(), 2);

    cfg.verify.receipt_cache_dir = Some("/var/tmp/fw-ws/cache".into());
    assert!(cfg.validate().is_err());
    cfg.verify.receipt_cache_dir = Some("/var/tmp/fw-cache".into());
    cfg.verify.receipt_max_age_secs = MAX_PROOF_RECEIPT_MAX_AGE_SECS + 1;
    assert!(cfg.validate().is_err());
    cfg.verify.receipt_max_age_secs = 0;
    assert!(cfg.validate().is_ok());
    assert!(policy_from_config(&cfg).is_none());
    cfg.verify.receipt_env_keys = vec!["BAD-KEY".into()];
    assert!(cfg.validate().is_err());

    // plugin.toml `plugins.flywheel.verify` schema parity.
    let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "flywheel",
        Path::new("."),
        FLYWHEEL_PLUGIN_TOML,
        None,
    )
    .unwrap();
    let schema = spec.config_schema.expect("config_schema");
    let verify_sec = schema["x-sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["x-section"] == "plugins.flywheel.verify")
        .expect("plugins.flywheel.verify x-section");
    let props = &verify_sec["properties"];
    assert_eq!(props["receipt_cache_dir"]["type"], json!(["string", "null"]));
    assert_eq!(props["receipt_max_age_secs"]["default"], json!(DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS));
    assert_eq!(props["receipt_max_age_secs"]["maximum"], json!(MAX_PROOF_RECEIPT_MAX_AGE_SECS));
    assert_eq!(props["tree_digest_roots"]["type"], json!("array"));
    assert_eq!(props["receipt_env_keys"]["type"], json!("array"));

    // Strict crate boundary: ZERO plugins/swarm -> impromptu_flywheel dependency.
    let swarm_toml = include_str!("../../swarm/Cargo.toml");
    assert!(!swarm_toml.contains("impromptu_flywheel"));
    let fw_toml = include_str!("../Cargo.toml");
    let prod_section = fw_toml.split("[dev-dependencies]").next().unwrap();
    assert!(!prod_section.contains("proptest"));
    assert!(!prod_section.contains("stateright"));
}

#[tokio::test]
async fn proof_receipt_lanes_dedup_and_isolate_mixed_store_non_flywheel_tasks() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("int_ws");
    let prom_ws = tmp.path().join("prom_ws");
    let cache_dir = tmp.path().join("proof_cache");
    let log_file = tmp.path().join("verify.log");
    let docs_log = tmp.path().join("docs.log");
    let stage_log = tmp.path().join("stage.log");
    let guard_log = tmp.path().join("guard.log");
    seed_repo(&ws);
    seed_repo(&prom_ws);

    let verify_script = tmp.path().join("verify.sh");
    write_exec(
        &verify_script,
        &format!(
            "#!/bin/sh\nprintf 'cache=%s|ttl=%s|scope=%s\\n' \"${{{ENV_PROOF_CACHE_DIR}:-}}\" \"${{{ENV_PROOF_MAX_AGE_SECS}:-}}\" \"${{FLYWHEEL_PRESUBMIT_SCOPE:-}}\" >> '{}'\n",
            log_file.display()
        ),
    );
    let docs_script = tmp.path().join("docs.sh");
    write_exec(
        &docs_script,
        &format!(
            "#!/bin/sh\nprintf 'to=%s|cache=%s\\n' \"${{FLYWHEEL_TO_REV:-}}\" \"${{{ENV_PROOF_CACHE_DIR}:-}}\" >> '{}'\nif [ \"${{FLYWHEEL_TO_REV:-}}\" = \"202\" ]; then printf 'x' >> '{}/README.md'; fi\necho '{{\"ok\":true}}'\n",
            docs_log.display(),
            prom_ws.display()
        ),
    );
    let stage_script = tmp.path().join("stage.sh");
    write_exec(
        &stage_script,
        &format!(
            "#!/bin/sh\nprintf 'task=%s|cache=%s\\n' \"${{FLYWHEEL_TASK_ID:-}}\" \"${{{ENV_PROOF_CACHE_DIR}:-}}\" >> '{}'\necho '{{\"staged\":true}}'\n",
            stage_log.display()
        ),
    );
    let guard_script = tmp.path().join("guard.sh");
    write_exec(
        &guard_script,
        &format!(
            "#!/bin/sh\nprintf 'task=%s|cache=%s\\n' \"${{FLYWHEEL_TASK_ID:-}}\" \"${{{ENV_PROOF_CACHE_DIR}:-}}\" >> '{}'\n",
            guard_log.display()
        ),
    );
    let submit_script = tmp.path().join("submit.sh");
    write_exec(&submit_script, "#!/bin/sh\necho '{\"submitted_cl\":301}'\n");

    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        scope_repos: vec!["impromptu".into()],
        ..Default::default()
    };
    cfg.verify.receipt_cache_dir = Some(cache_dir.display().to_string());
    cfg.verify.receipt_max_age_secs = 600;
    cfg.landing.integration_workspace_root = Some(ws.display().to_string());
    cfg.landing.pre_submit_verify_cmds = vec![vec![verify_script.display().to_string()]];
    cfg.landing.pre_submit_guard_cmd = Some(vec![guard_script.display().to_string()]);
    cfg.landing.submit_cmd = Some(vec![submit_script.display().to_string()]);
    cfg.promotion.workspace_root = Some(prom_ws.display().to_string());
    cfg.promotion.docs_verify_cmd = Some(vec![docs_script.display().to_string()]);
    cfg.promotion.stage_dev_cmd = Some(vec![stage_script.display().to_string()]);
    cfg.validate().unwrap();

    let fw_task = make_task(
        "task-fw",
        &["task", "status:approved", "channel:imp::flywheel", "flywheel"],
        json!({ "status": "approved", "repo": "impromptu", "pending_cl": "101" }),
    );
    let cos_task = make_task(
        "task-cos",
        &["task", "status:approved", "channel:cos"],
        json!({ "status": "approved", "pending_cl": "102" }),
    );
    let other_repo = make_task(
        "task-other",
        &["task", "status:approved", "channel:imp::flywheel"],
        json!({ "status": "approved", "repo": "other-org/widget", "pending_cl": "103" }),
    );
    let research_task = make_task(
        "task-research",
        &["task", "status:approved", "channel:research"],
        json!({ "status": "approved", "submitted_cl": 200 }),
    );
    let opted_out = make_task(
        "task-optout",
        &["task", "status:approved", "channel:imp::flywheel", "non_flywheel"],
        json!({ "status": "approved", "repo": "impromptu", "pending_cl": "104" }),
    );

    // Direct scope-gated store API fails closed on empty, disabled, and every non-flywheel task.
    let pstore = ProofReceiptStore::new(&cache_dir);
    let req = make_req(&ws, sample_suite());
    let rec = ProofReceipt::build(&req, ProofRunOutcome::passed_suite(&sample_suite(), 1, vec![]), NOW).unwrap();
    assert!(!tasks_in_proof_scope(&cfg, &[]));
    assert!(tasks_in_proof_scope(&cfg, &[&fw_task]));
    for non_fw in [&cos_task, &other_repo, &research_task, &opted_out] {
        assert_eq!(pstore.lookup_for_tasks(&cfg, &[non_fw], &req, NOW), ProofLookup::Miss(ProofRejectReason::OutOfScope));
        assert_eq!(pstore.record_for_tasks(&cfg, &[&fw_task, non_fw], &req, &rec, NOW), Err(ProofRejectReason::OutOfScope));
    }
    let mut disabled = cfg.clone();
    disabled.enabled = false;
    assert_eq!(pstore.lookup_for_tasks(&disabled, &[&fw_task], &req, NOW), ProofLookup::Miss(ProofRejectReason::OutOfScope));

    // ShellIntegrationWorkspaceOps: non-flywheel task never writes/reads cache or receives env.
    let ops = ShellIntegrationWorkspaceOps;
    let prep = IntegrationPrepReceipt { workspace_root: ws.clone(), base_rev: Some(100) };
    let scope = PreSubmitCheckScope::default();
    let touched = vec!["src/lib.rs".to_string()];

    let r_cos = ops.verify_merged_stack(&prep, &[&cos_task], &scope, &touched, &cfg).await.unwrap();
    assert!(matches!(r_cos, VerifyStackOutcome::Passed { .. }));
    assert_eq!(count_lines(&log_file), 1);
    assert!(!cache_dir.exists(), "non-flywheel task must not create proof receipts");
    let first_line = fs::read_to_string(&log_file).unwrap();
    assert!(first_line.starts_with("cache=|ttl=|"), "got {first_line:?}");

    // Flywheel task runs once (miss -> record), then skips on identical tree.
    ops.verify_merged_stack(&prep, &[&fw_task], &scope, &touched, &cfg).await.unwrap();
    assert_eq!(count_lines(&log_file), 2);
    let mut files = Vec::new();
    collect_json_files(&cache_dir, &mut files);
    assert_eq!(files.len(), 1);

    ops.verify_merged_stack(&prep, &[&fw_task], &scope, &touched, &cfg).await.unwrap();
    assert_eq!(count_lines(&log_file), 2, "identical tree must skip duplicate verify");

    // Mixed batch containing a non-flywheel task must NOT reuse the cached receipt.
    ops.verify_merged_stack(&prep, &[&fw_task, &other_repo], &scope, &touched, &cfg).await.unwrap();
    assert_eq!(count_lines(&log_file), 3);

    // 1-byte edit invalidates and re-runs for flywheel task.
    write_file(&ws.join("src/lib.rs"), "pub fn answer() -> u32 { 43 }\n");
    ops.verify_merged_stack(&prep, &[&fw_task], &scope, &touched, &cfg).await.unwrap();
    assert_eq!(count_lines(&log_file), 4);

    // CmdPromoteRunner::verify_docs dedups identical (tree, from_rev, to_rev, batch_cls),
    // re-runs on new to_rev, and refuses to cache a mutating sync (to_rev=202).
    let runner = CmdPromoteRunner;
    let d1 = runner.verify_docs(200, 201, &[201], &cfg).await.unwrap();
    assert_eq!(d1["ok"], true);
    assert_eq!(count_lines(&docs_log), 1);
    let d2 = runner.verify_docs(200, 201, &[201], &cfg).await.unwrap();
    assert_eq!(d2["cached"], true);
    assert_eq!(count_lines(&docs_log), 1);
    runner.verify_docs(201, 202, &[202], &cfg).await.unwrap();
    runner.verify_docs(201, 202, &[202], &cfg).await.unwrap();
    assert_eq!(count_lines(&docs_log), 3, "mutating docs_verify must never be cached");

    // verify_canary_rev is never skipped outright and only forwards cache env to scoped tasks.
    runner.verify_canary_rev(201, BatchTier::Binary, 201, &fw_task, &[201], &cfg).await.unwrap();
    runner.verify_canary_rev(201, BatchTier::Binary, 201, &fw_task, &[201], &cfg).await.unwrap();
    runner.verify_canary_rev(201, BatchTier::Binary, 201, &cos_task, &[201], &cfg).await.unwrap();
    let stage_lines: Vec<String> = fs::read_to_string(&stage_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(stage_lines.len(), 3);
    assert_eq!(stage_lines[0], format!("task=task-fw|cache={}", cache_dir.display()));
    assert_eq!(stage_lines[2], "task=task-cos|cache=");

    // CmdSubmitRunner forwards cache env to pre_submit_guard only for scoped tasks.
    assert!(matches!(CmdSubmitRunner.run_submit(&cos_task, &cfg).await, SubmitOutcome::Submitted { .. }));
    assert!(matches!(CmdSubmitRunner.run_submit(&fw_task, &cfg).await, SubmitOutcome::Submitted { .. }));
    let guard_lines: Vec<String> = fs::read_to_string(&guard_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(guard_lines[0], "task=task-cos|cache=");
    assert_eq!(guard_lines[1], format!("task=task-fw|cache={}", cache_dir.display()));

    // Mixed-Store PromoteTrain leaves non-flywheel tasks 100% untouched (version == 1).
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let n_cos = put_task(&store, "s-cos", &["task", "status:approved", "channel:cos"], json!({"status": "approved", "pending_cl": "401", "submitted_cl": 401}));
    let n_other = put_task(&store, "s-other", &["task", "status:approved", "channel:imp::flywheel"], json!({"status": "approved", "repo": "other/repo", "pending_cl": "402"}));
    let n_res = put_task(&store, "s-res", &["task", "status:approved", "channel:research"], json!({"status": "approved", "submitted_cl": 403}));
    let _n_fw = put_task(&store, "s-fw", &["task", "status:approved", "channel:imp::flywheel", "flywheel"], json!({"status": "approved", "repo": "impromptu", "submitted_cl": 404}));

    let train = PromoteTrain::new(store.clone(), human_caller(), Arc::new(RwLock::new(cfg)));
    let step = train.run_promote_once().await.unwrap();
    assert!(matches!(step, PromoteStepOutcome::Promoted { target_rev: 404, .. }), "{step:?}");
    let fw_after = store.node_get("s-fw").unwrap().unwrap();
    assert!(fw_after.tags.iter().any(|t| t == "status:done"));
    for orig in [n_cos, n_other, n_res] {
        let after = store.node_get(&orig.id).unwrap().unwrap();
        assert_eq!(after.version, orig.version, "{} was modified", orig.id);
        assert_eq!(after.tags, orig.tags);
        assert_eq!(after.body, orig.body);
    }
}

#[tokio::test]
async fn proof_receipt_cli_check_run_and_prune_round_trip() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    let cache = tmp.path().join("cache");
    let hits = tmp.path().join("runs.log");
    seed_repo(&ws);

    let script = tmp.path().join("check.sh");
    write_exec(&script, &format!("#!/bin/sh\necho run >> '{}'\n", hits.display()));
    let ws_s = ws.display().to_string();
    let cache_s = cache.display().to_string();
    let script_s = script.display().to_string();

    let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

    // Initial check misses.
    let err = run_cli_from_args(
        &to_args(&["proof", "check", "--root", &ws_s, "--cache-dir", &cache_s, "--suite", "unit", "--", &script_s]),
        true,
    )
    .await
    .unwrap_err();
    assert!(err.contains("proof MISS"), "{err}");

    // Cache inside workspace fails closed before running command.
    let bad_cache = ws.join("inside-cache").display().to_string();
    assert!(run_cli_from_args(
        &to_args(&["proof", "run", "--root", &ws_s, "--cache-dir", &bad_cache, "--suite", "unit", "--", &script_s]),
        true,
    )
    .await
    .is_err());
    assert_eq!(count_lines(&hits), 0);

    // First run executes & records; second run and check hit without re-running.
    run_cli_from_args(
        &to_args(&["proof", "run", "--root", &ws_s, "--cache-dir", &cache_s, "--suite", "unit", "--touched", "src/lib.rs", "--", &script_s]),
        true,
    )
    .await
    .unwrap();
    assert_eq!(count_lines(&hits), 1);

    run_cli_from_args(
        &to_args(&["proof", "check", "--root", &ws_s, "--cache-dir", &cache_s, "--suite", "unit", "--", &script_s]),
        true,
    )
    .await
    .unwrap();
    run_cli_from_args(
        &to_args(&["proof", "run", "--root", &ws_s, "--cache-dir", &cache_s, "--suite", "unit", "--", &script_s]),
        true,
    )
    .await
    .unwrap();
    assert_eq!(count_lines(&hits), 1);

    // Prune with max-age 0 clears the receipt so next check misses.
    run_cli_from_args(
        &to_args(&["proof", "prune", "--cache-dir", &cache_s, "--max-age-secs", "0", "--remove-corrupt"]),
        true,
    )
    .await
    .unwrap();
    assert!(run_cli_from_args(
        &to_args(&["proof", "check", "--root", &ws_s, "--cache-dir", &cache_s, "--suite", "unit", "--", &script_s]),
        true,
    )
    .await
    .is_err());
}

#[derive(Clone, Default)]
struct FakeOkSubmitRunner {
    next_cl: Arc<std::sync::atomic::AtomicU64>,
}

impl SubmitRunner for FakeOkSubmitRunner {
    fn run_submit<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, SubmitOutcome> {
        let cl = self
            .next_cl
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 500;
        Box::pin(async move {
            SubmitOutcome::Submitted {
                submitted_cl: cl,
                receipt: json!({ "submitted_cl": cl }),
            }
        })
    }
}

fn setup_protected_root_train_fixture(
    tmp: &Path,
    task_files: &[(&str, &str, &str)],
    with_proof_cache: bool,
) -> (FlywheelConfig, PathBuf, PathBuf) {
    let live_ws = tmp.join("live_ws");
    let int_ws = tmp.join("int_ws");
    let cache_dir = tmp.join("proof_cache");
    let state_file = tmp.join("stacked_files.txt");
    let verify_log = tmp.join("verify.log");
    let prep_sh = tmp.join("prep.sh");
    let stack_sh = tmp.join("stack.sh");
    let verify_sh = tmp.join("verify.sh");
    fs::create_dir_all(&live_ws).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    write_file(&int_ws.join("README.md"), "# repo\n");

    write_exec(
        &prep_sh,
        &format!(
            "#!/bin/sh\nset -eu\n: > '{}'\nprintf '{{\"workspace_root\":\"%s\",\"base_rev\":1000}}\\n' '{}'\n",
            state_file.display(),
            int_ws.display(),
        ),
    );
    // Each tuple is `(task_id, actual_files_csv, reported_changed_files_json)`.
    let mut cases = String::new();
    for (tid, actual_csv, reported_json) in task_files {
        cases.push_str(&format!(
            "  '{tid}')\n    printf '%s\\n' '{actual_csv}' | tr ',' '\\n' >> '{}'\n    printf '{{\"rev_id\":\"r-{tid}\",\"changed_files\":{reported_json}}}\\n'\n    ;;\n",
            state_file.display(),
        ));
    }
    write_exec(
        &stack_sh,
        &format!(
            "#!/bin/sh\nset -eu\ncase \"${{FLYWHEEL_TASK_ID:-}}\" in\n{cases}  *) echo \"unknown task\" >&2; exit 1 ;;\nesac\n"
        ),
    );
    // Mirrors doctor.sh #4 against actual files stacked in `state_file` (outside `int_ws` so
    // clean-baseline probes see an empty file and proof-cache tests share an identical tree).
    write_exec(
        &verify_sh,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             imp=\"${{IMPROMPTU_OWNER_APPROVED_IMP:-}}\"\n\
             core=\"${{IMPROMPTU_OWNER_APPROVED_CORE:-}}\"\n\
             printf 'tasks=%s|imp=%s|core=%s\\n' \"${{FLYWHEEL_BATCH_TASKS:-}}\" \"$imp\" \"$core\" >> '{}'\n\
             has_core=0\n\
             has_imp=0\n\
             while IFS= read -r f; do\n\
               case \"$f\" in\n\
                 core|core/*) has_core=1 ;;\n\
                 imp|imp/*) has_imp=1 ;;\n\
               esac\n\
             done < '{}'\n\
             if [ \"$core\" = \"1\" ]; then exit 0; fi\n\
             if [ \"$has_core\" = \"1\" ]; then echo 'unapproved core' >&2; exit 1; fi\n\
             if [ \"$has_imp\" = \"1\" ] && [ \"$imp\" != \"1\" ]; then echo 'unapproved imp' >&2; exit 1; fi\n\
             exit 0\n",
            verify_log.display(),
            state_file.display(),
        ),
    );

    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        scope_repos: vec!["impromptu".into()],
        ..Default::default()
    };
    cfg.workspace.root = Some(live_ws.display().to_string());
    cfg.landing.submit_cmd = Some(vec!["/bin/true".into()]);
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.integration_prepare_cmd = Some(vec!["/bin/sh".into(), prep_sh.display().to_string()]);
    cfg.landing.integration_stack_cmd = Some(vec!["/bin/sh".into(), stack_sh.display().to_string()]);
    cfg.landing.pre_submit_verify_cmds =
        vec![vec!["/bin/sh".into(), verify_sh.display().to_string()]];
    if with_proof_cache {
        cfg.verify.receipt_cache_dir = Some(cache_dir.display().to_string());
        cfg.verify.receipt_max_age_secs = 600;
    }
    cfg.validate().unwrap();
    (cfg, verify_log, cache_dir)
}

fn seed_protected_root_store() -> Store {
    use impromptu_store::Caller;
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let owner = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    for (id, tags) in [
        ("agent:lead", &["actor", "agent", "role:lead"][..]),
        ("agent:worker-1", &["actor", "agent", "role:worker"][..]),
        ("agent:reviewer-1", &["actor", "agent", "role:reviewer"][..]),
    ] {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("msg-human".into()),
                tags: vec!["message".into()],
                body: json!({"body": "approved"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-agent".into()),
                tags: vec!["message".into()],
                body: json!({"body": "not human"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
}

fn put_approved_fw_task(store: &Store, id: &str, cl: &str, origin: Option<&str>, scopes: &[&str]) {
    let mut body = json!({
        "title": id,
        "status": "approved",
        "repo": "impromptu",
        "pending_change": cl,
        "file_scopes": scopes,
    });
    if let Some(om) = origin {
        body["origin_message_id"] = json!(om);
    }
    put_task(
        store,
        id,
        &["task", "status:approved", "channel:imp::flywheel", "flywheel"],
        body,
    );
}

fn put_approvals_node(store: &Store, caller: &str, grants: Value) {
    store
        .node_put(
            &impromptu_store::Caller::new(caller),
            NodePutReq {
                id: Some("policy:flywheel.protected_root_approvals".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "schema_version": 1, "grants": grants }),
                expected_version: None,
            },
        )
        .unwrap();
}

async fn run_protected_root_submit(
    store: &Store,
    cfg: FlywheelConfig,
) -> Vec<String> {
    let train = PromoteTrain::with_runners(
        store.clone(),
        human_caller(),
        Arc::new(RwLock::new(cfg)),
        Arc::new(FakeOkSubmitRunner::default()),
        Arc::new(CmdPromoteRunner),
    );
    let rep = train.run_submit_once().await.unwrap();
    let mut ids: Vec<String> = rep.submitted.into_iter().map(|(id, _)| id).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn merge_train_protected_root_grants_peel_unapproved_and_block_piggybacking() {
    // 1. Unapproved imp/ rejected; valid lead-granted imp/ passes alongside a disjoint plugin task.
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[("t-imp", "imp/src/lib.rs", r#"["imp/src/lib.rs"]"#)],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-imp", "101", Some("msg-human"), &["imp/**"]);
        assert!(run_protected_root_submit(&store, cfg).await.is_empty());
        assert!(!fs::read_to_string(&log).unwrap().contains("imp=1"));
    }
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                ("t-imp", "imp/src/lib.rs", r#"["imp/src/lib.rs"]"#),
                ("t-plug", "plugins/foo/src/lib.rs", r#"["plugins/foo/src/lib.rs"]"#),
            ],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-imp", "101", Some("msg-human"), &["imp/**"]);
        put_approved_fw_task(&store, "t-plug", "102", None, &["plugins/foo/**"]);
        put_approvals_node(
            &store,
            "agent:lead",
            json!([{
                "task_id": "t-imp",
                "origin_message_id": "msg-human",
                "roots": ["imp"],
                "granted_by": "agent:lead",
            }]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg).await,
            vec!["t-imp".to_string(), "t-plug".to_string()]
        );
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("imp=1|core="), "got:\n{text}");
        assert!(!text.contains("core=1"), "got:\n{text}");
    }

    // 2. Mixed batch [approved imp, unapproved imp] and [unapproved imp, approved imp] peel ONLY
    //    the unapproved task without ever exporting IMP=1 to the combined batch.
    for (first, second, approved) in [
        ("t-a", "t-b", "t-a"),
        ("t-a", "t-b", "t-b"),
    ] {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                (first, "imp/src/a.rs", r#"["imp/src/a.rs"]"#),
                (second, "imp/src/b.rs", r#"["imp/src/b.rs"]"#),
            ],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, first, "101", Some("msg-human"), &["imp/**"]);
        put_approved_fw_task(&store, second, "102", Some("msg-human"), &["imp/**"]);
        put_approvals_node(
            &store,
            "agent:lead",
            json!([{
                "task_id": approved,
                "origin_message_id": "msg-human",
                "roots": ["imp"],
                "granted_by": "agent:lead",
            }]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg).await,
            vec![approved.to_string()],
            "approved={approved}"
        );
        let text = fs::read_to_string(&log).unwrap();
        for line in text.lines() {
            if line.contains("t-a") && line.contains("t-b") {
                assert!(!line.contains("imp=1"), "piggyback on combined batch: {line}");
                assert!(!line.contains("core=1"), "unexpected core=1: {line}");
            }
        }
    }

    // 3. Inexact sibling (empty reported changed_files sneaking imp/ edit) cannot piggyback.
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                ("t-a", "imp/src/a.rs", r#"["imp/src/a.rs"]"#),
                ("t-sneak", "imp/src/sneak.rs", r#"[]"#),
            ],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-a", "101", Some("msg-human"), &["imp/**"]);
        put_approved_fw_task(&store, "t-sneak", "102", Some("msg-human"), &["plugins/foo/**"]);
        put_approvals_node(
            &store,
            "agent:lead",
            json!([{
                "task_id": "t-a",
                "origin_message_id": "msg-human",
                "roots": ["imp"],
                "granted_by": "agent:lead",
            }]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg).await,
            vec!["t-a".to_string()]
        );
        let text = fs::read_to_string(&log).unwrap();
        assert!(!text.lines().any(|l| l.contains("t-sneak") && l.contains("imp=1")), "{text}");
    }

    // 4. imp-granted task touching core/ is rejected; mixed [imp-granted, core-unapproved] peels
    //    core; and unapproved imp/ cannot piggyback on a human-owner-granted core/ task.
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                ("t-imp", "imp/src/a.rs", r#"["imp/src/a.rs"]"#),
                ("t-core", "core/src/lib.rs", r#"["core/src/lib.rs"]"#),
            ],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-imp", "101", Some("msg-human"), &["imp/**"]);
        put_approved_fw_task(&store, "t-core", "102", Some("msg-human"), &["core/**"]);
        put_approvals_node(
            &store,
            "agent:lead",
            json!([
                {"task_id": "t-imp", "origin_message_id": "msg-human", "roots": ["imp"], "granted_by": "agent:lead"},
                {"task_id": "t-core", "origin_message_id": "msg-human", "roots": ["imp"], "granted_by": "agent:lead"},
            ]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg).await,
            vec!["t-imp".to_string()]
        );
        assert!(!fs::read_to_string(&log).unwrap().contains("core=1"));
    }
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, _) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                ("t-core", "core/src/lib.rs", r#"["core/src/lib.rs"]"#),
                ("t-imp-bad", "imp/src/b.rs", r#"["imp/src/b.rs"]"#),
            ],
            false,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-core", "101", Some("msg-human"), &["core/**"]);
        put_approved_fw_task(&store, "t-imp-bad", "102", Some("msg-human"), &["imp/**"]);
        put_approvals_node(
            &store,
            "human:alice",
            json!([{
                "task_id": "t-core",
                "origin_message_id": "msg-human",
                "roots": ["core"],
                "granted_by": "human:alice",
            }]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg).await,
            vec!["t-core".to_string()]
        );
        let text = fs::read_to_string(&log).unwrap();
        assert!(!text.lines().any(|l| l.contains("t-imp-bad") && l.contains("core=1")), "{text}");
    }

    // 5. Read-side defense in depth: worker-owned, reviewer-granted, agent-origin, missing-origin,
    //    and lead-granted core entries are all ignored fail-closed.
    for (label, writer, granted_by, origin, root, file) in [
        ("worker-owned", "agent:worker-1", "agent:worker-1", "msg-human", "imp", "imp/src/a.rs"),
        ("reviewer-granted", "agent:lead", "agent:reviewer-1", "msg-human", "imp", "imp/src/a.rs"),
        ("agent-origin", "agent:lead", "agent:lead", "msg-agent", "imp", "imp/src/a.rs"),
        ("missing-origin", "agent:lead", "agent:lead", "msg-gone", "imp", "imp/src/a.rs"),
        ("lead-core", "agent:lead", "agent:lead", "msg-human", "core", "core/src/a.rs"),
    ] {
        let tmp = TempDir::new().unwrap();
        let reported = format!(r#"["{file}"]"#);
        let (cfg, log, _) =
            setup_protected_root_train_fixture(tmp.path(), &[("t-1", file, &reported)], false);
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-1", "101", Some(origin), &[file]);
        put_approvals_node(
            &store,
            writer,
            json!([{
                "task_id": "t-1",
                "origin_message_id": origin,
                "roots": [root],
                "granted_by": granted_by,
            }]),
        );
        assert!(
            run_protected_root_submit(&store, cfg).await.is_empty(),
            "{label}: must fail closed"
        );
        let text = fs::read_to_string(&log).unwrap();
        assert!(!text.contains("imp=1") && !text.contains("core=1"), "{label}: {text}");
    }

    // 6. OSS flywheel.pre_submit ProofReceipt isolates IMP=1 from a later unapproved task on the
    //    exact same tree and touched_files.
    {
        let tmp = TempDir::new().unwrap();
        let (cfg, log, cache_dir) = setup_protected_root_train_fixture(
            tmp.path(),
            &[
                ("t-ok", "imp/src/a.rs", r#"["imp/src/a.rs"]"#),
                ("t-no", "imp/src/a.rs", r#"["imp/src/a.rs"]"#),
            ],
            true,
        );
        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-ok", "101", Some("msg-human"), &["imp/src/a.rs"]);
        put_approvals_node(
            &store,
            "agent:lead",
            json!([{
                "task_id": "t-ok",
                "origin_message_id": "msg-human",
                "roots": ["imp"],
                "granted_by": "agent:lead",
            }]),
        );
        assert_eq!(
            run_protected_root_submit(&store, cfg.clone()).await,
            vec!["t-ok".to_string()]
        );
        let mut receipts = Vec::new();
        collect_json_files(&cache_dir, &mut receipts);
        assert_eq!(receipts.len(), 1);
        let rec: Value = serde_json::from_str(&fs::read_to_string(&receipts[0]).unwrap()).unwrap();
        assert!(rec["env_keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("IMPROMPTU_OWNER_APPROVED_IMP")));

        put_approved_fw_task(&store, "t-no", "102", Some("msg-human"), &["imp/src/a.rs"]);
        assert!(
            run_protected_root_submit(&store, cfg).await.is_empty(),
            "unapproved task must not reuse IMP=1 pre_submit proof receipt"
        );
        let log_text = fs::read_to_string(&log).unwrap();
        assert!(log_text.lines().any(|l| l == "tasks=t-ok|imp=1|core="), "{log_text}");
        assert!(log_text.lines().any(|l| l == "tasks=t-no|imp=|core="), "{log_text}");
    }

    // 7. Direct resolver edge cases: union-only, unclaimed union path, `..` traversal,
    //    scope_repos-prefixed path, lead-owned node carrying an Owner-granted core entry,
    //    combined core+imp task requiring both roots, and empty child_env neutralization.
    {
        use impromptu_flywheel::{
            resolve_protected_root_overrides, ProtectedRootOverrides, ENV_OWNER_APPROVED_CORE,
            ENV_OWNER_APPROVED_IMP,
        };
        use std::collections::BTreeMap;

        let store = seed_protected_root_store();
        put_approved_fw_task(&store, "t-imp", "201", Some("msg-human"), &["imp/**"]);
        put_approved_fw_task(&store, "t-other", "202", Some("msg-human"), &["plugins/**"]);
        put_approved_fw_task(&store, "t-core", "203", Some("msg-human"), &["core/**"]);
        put_approved_fw_task(&store, "t-both", "204", Some("msg-human"), &["core/**", "imp/**"]);
        // Created by standing lead, then updated by human owner (owner stays agent:lead).
        put_approvals_node(
            &store,
            "agent:lead",
            json!([
                {"task_id": "t-imp", "origin_message_id": "msg-human", "roots": ["imp"], "granted_by": "agent:lead"},
            ]),
        );
        put_approvals_node(
            &store,
            "human:alice",
            json!([
                {"task_id": "t-imp", "origin_message_id": "msg-human", "roots": ["imp"], "granted_by": "agent:lead"},
                {"task_id": "t-core", "origin_message_id": "msg-human", "roots": ["core"], "granted_by": "human:alice"},
                {"task_id": "t-both", "origin_message_id": "msg-human", "roots": ["core", "imp"], "granted_by": "human:alice"},
            ]),
        );
        let t_imp = store.node_get("t-imp").unwrap().unwrap();
        let t_other = store.node_get("t-other").unwrap().unwrap();
        let t_core = store.node_get("t-core").unwrap().unwrap();
        let t_both = store.node_get("t-both").unwrap().unwrap();
        let repos = vec!["org/impromptu".to_string()];

        // Union-only (no exact map): solo granted imp passes, mixed [t-imp, t-other] fails closed.
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_imp],
                &BTreeMap::new(),
                &["imp/**".into()],
                &repos,
            ),
            ProtectedRootOverrides { imp: true, core: false }
        );
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_imp, &t_other],
                &BTreeMap::new(),
                &["imp/src/a.rs".into(), "plugins/foo.rs".into()],
                &repos,
            ),
            ProtectedRootOverrides::NONE
        );
        // Traversal, scope_repos-prefixed imp/, and unclaimed union imp/ all block piggybacking.
        for bad_other in [
            "plugins/../imp/src/b.rs",
            "org/impromptu/imp/src/b.rs",
            "/abs/imp/src/b.rs",
            "plugins\\foo.rs",
            "**/lib.rs",
        ] {
            let exact = BTreeMap::from([
                ("t-imp".into(), vec!["imp/src/a.rs".into()]),
                ("t-other".into(), vec![bad_other.into()]),
            ]);
            assert_eq!(
                resolve_protected_root_overrides(
                    &store,
                    &[&t_imp, &t_other],
                    &exact,
                    &["imp/src/a.rs".into(), bad_other.into()],
                    &repos,
                ),
                ProtectedRootOverrides::NONE,
                "bad_other={bad_other}"
            );
        }
        let exact_disjoint = BTreeMap::from([
            ("t-imp".into(), vec!["imp/src/a.rs".into()]),
            ("t-other".into(), vec!["plugins/foo.rs".into()]),
        ]);
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_imp, &t_other],
                &exact_disjoint,
                &["imp/src/a.rs".into(), "imp/src/unclaimed.rs".into()],
                &repos,
            ),
            ProtectedRootOverrides::NONE
        );
        // Lead-owned policy node still honors Owner-granted core; core-only cannot unlock imp/.
        let exact_core = BTreeMap::from([("t-core".into(), vec!["core/src/lib.rs".into()])]);
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_core],
                &exact_core,
                &["core/src/lib.rs".into()],
                &repos,
            ),
            ProtectedRootOverrides { imp: false, core: true }
        );
        let exact_core_and_imp = BTreeMap::from([(
            "t-core".into(),
            vec!["core/src/lib.rs".into(), "imp/src/lib.rs".into()],
        )]);
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_core],
                &exact_core_and_imp,
                &["core/src/lib.rs".into(), "imp/src/lib.rs".into()],
                &repos,
            ),
            ProtectedRootOverrides::NONE
        );
        let exact_both = BTreeMap::from([(
            "t-both".into(),
            vec!["core/src/lib.rs".into(), "imp/src/lib.rs".into()],
        )]);
        assert_eq!(
            resolve_protected_root_overrides(
                &store,
                &[&t_both],
                &exact_both,
                &["core/src/lib.rs".into(), "imp/src/lib.rs".into()],
                &repos,
            ),
            ProtectedRootOverrides { imp: true, core: true }
        );
        // Ungranted child_env stamps empty strings to neutralize ambient overrides.
        assert_eq!(
            ProtectedRootOverrides::NONE.child_env(),
            [
                (ENV_OWNER_APPROVED_CORE, String::new()),
                (ENV_OWNER_APPROVED_IMP, String::new()),
            ]
        );
        assert!(ProtectedRootOverrides::NONE.active_env().is_empty());
    }
}
