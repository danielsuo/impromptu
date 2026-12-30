//! Deterministic same-language property-based tests (`proptest`) and exhaustive finite-state
//! model checks (`stateright`) completing R6b coverage for settled `impromptu_flywheel` surfaces:
//! 1. `TreeDigest` + `proof_receipt::ProofReceipt` (soundness, order invariance, 1-byte/untracked/
//!    delete/mode/suite/env/TTL/skew/tamper/corrupt-JSON invalidation, and exhaustive `stateright`
//!    cache lifecycle model).
//! 2. `UiOverlayStack` + `merge_asset_manifests` (permutation invariance, conflict soundness, and
//!    stateful differential model across `apply_at`, `revert`, `expire_stale`, `reconcile_at`,
//!    failed health-probe rollback to LKG, and `recover`).
//! 3. `PromoteTrain` watermarks and bounded binary-search auto-bisect (monotonic
//!    `last_promoted_rev` and `last_promoted_binary_rev <= last_promoted_rev`, docs/UI never
//!    advancing binary watermark, `failed_revs` strictly `> last_promoted_rev`, exact prefix +
//!    culprit isolation, forward-fix unblock, and mixed-Store non-flywheel isolation via both
//!    `proptest` and exhaustive `stateright` BFS driving the real `PromoteTrain`).

use flate2::{Compression, GzBuilder};
use impromptu_flywheel::promote_train::{
    classify_batch_tier, compute_max_binary_cl, effective_min_binary_rev, BoxFuture,
    MAX_TRACKED_FAILED_REVS,
};
use impromptu_flywheel::proof_receipt::{
    CheckSpec, CheckSuiteSpec, ProofLookup, ProofReceipt, ProofReceiptStore, ProofRejectReason,
    ProofRequirement, ProofRunOutcome, SkippedCheck, TapeSeqRange, ToolEnvSpec,
    MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS,
};
use impromptu_flywheel::tree_digest::{compute_repo_tree_digest, TreeDigest, TREE_DIGEST_VERSION};
use impromptu_flywheel::ui_assets::{RepoChangedFile, ASSET_MANIFEST_REL};
use impromptu_flywheel::ui_overlay::{
    compute_asset_manifest_hash, merge_asset_manifests, ManifestDelta, OverlayAssetManifest,
    OverlayError, OverlayManifestEntry, OverlayPatch, PatchSourceFile, UiOverlayStack,
};
use impromptu_flywheel::{
    BatchTier, DiffRangeResult, FlywheelConfig, PromoteCmdError, PromoteRunner,
    PromoteStepOutcome, PromoteTier, PromoteTrain, PromoteTrainState, SubmitOutcome, SubmitRunner,
};
use impromptu_store::{human_caller, MemoryBackend, Node, NodePutReq, Store};
use impromptu_core::tool::DoorClass;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateright::{Checker, Model, Property};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, UNIX_EPOCH};
use tempfile::TempDir;

const SEED_PROOF_TREE: u64 = 0xF17E_0001_2026_1224;
const SEED_PROOF_VERIFY: u64 = 0xF17E_0002_2026_1224;
const SEED_OVERLAY_MANIFEST: u64 = 0xF17E_0003_2026_1224;
const SEED_OVERLAY_STACK: u64 = 0xF17E_0004_2026_1224;
const SEED_PROMOTE_TRAIN: u64 = 0xF17E_0005_2026_1224;
const SEED_PROMOTE_TIERS: u64 = 0xF17E_0006_2026_1224;

const T0_SECS: u64 = 1_798_000_000;
const BASE_BOOTSTRAP: &str = "/*imp-theme-v1*/";

fn run_seeded<S, F>(name: &str, default_seed: u64, cases: u32, strategy: S, test: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let seed = std::env::var("PROPTEST_RNG_SEED")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default_seed);
    let config = Config {
        cases,
        max_shrink_iters: 128,
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    if let Err(err) = runner.run(&strategy, test) {
        panic!("{name} failed (replay with PROPTEST_RNG_SEED={seed}): {err}");
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn synth_tree(tag: u8, dirty: bool) -> TreeDigest {
    TreeDigest {
        version: TREE_DIGEST_VERSION,
        sha256: sha256_hex(&[b't', tag]),
        file_count: 1 + usize::from(tag),
        total_bytes: 16 + u64::from(tag),
        roots: vec![".".to_string()],
        base_cl: Some(100 + u64::from(tag)),
        workspace_dirty: dirty,
    }
}

fn put_node(store: &Store, id: &str, tags: &[&str], body: Value) {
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
        .unwrap();
}

// ============================================================================
// 1. TreeDigest & ProofReceipt property tests + exhaustive stateright model
// ============================================================================

#[derive(Clone, Debug)]
enum TreeMutation {
    FlipByte { file_idx: usize, byte_idx: usize, xor_mask: u8 },
    AddUntracked { name_idx: usize, content: Vec<u8> },
    DeleteFile { file_idx: usize },
    FlipExec { file_idx: usize },
}

fn tree_files_strategy() -> impl Strategy<Value = BTreeMap<String, (Vec<u8>, bool)>> {
    let path = prop::sample::select(vec![
        "a.rs",
        "b.txt",
        "src/lib.rs",
        "src/sub/mod.rs",
        "docs/note.md",
        "scripts/run.sh",
    ])
    .prop_map(str::to_string);
    prop::collection::btree_map(path, (prop::collection::vec(any::<u8>(), 1..32), any::<bool>()), 1..=6)
}

fn tree_mutation_strategy() -> impl Strategy<Value = TreeMutation> {
    prop_oneof![
        (0usize..16, 0usize..64, 1u8..=255).prop_map(|(file_idx, byte_idx, xor_mask)| {
            TreeMutation::FlipByte { file_idx, byte_idx, xor_mask }
        }),
        (0usize..8, prop::collection::vec(any::<u8>(), 0..16))
            .prop_map(|(name_idx, content)| TreeMutation::AddUntracked { name_idx, content }),
        (0usize..16).prop_map(|file_idx| TreeMutation::DeleteFile { file_idx }),
        (0usize..16).prop_map(|file_idx| TreeMutation::FlipExec { file_idx }),
    ]
}

fn materialize_tree(root: &Path, files: &BTreeMap<String, (Vec<u8>, bool)>, reverse: bool) {
    let mut entries: Vec<_> = files.iter().collect();
    if reverse {
        entries.reverse();
    }
    for (rel, (bytes, exec)) in entries {
        let p = root.join(rel);
        write_bytes(&p, bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if *exec { 0o755 } else { 0o644 };
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = exec;
    }
}

#[test]
fn flywheel_prop_tree_digest_and_proof_receipt_mutations() {
    let strat = (tree_files_strategy(), tree_mutation_strategy());
    run_seeded("flywheel_prop_tree_digest_and_proof_receipt_mutations", SEED_PROOF_TREE, 64, strat, |(files, mutation)| {
        let tmp = TempDir::new().unwrap();
        let ws_a = tmp.path().join("ws_a");
        let ws_b = tmp.path().join("ws_b");
        materialize_tree(&ws_a, &files, false);
        materialize_tree(&ws_b, &files, true);

        let d_a = compute_repo_tree_digest(&ws_a, Some(1), true).unwrap().unwrap();
        let d_b = compute_repo_tree_digest(&ws_b, Some(99), false).unwrap().unwrap();
        prop_assert!(d_a.matches_content(&d_b), "creation order or provenance affected digest");

        let suite = CheckSuiteSpec::new("prop", vec![CheckSpec::new("c1", vec!["cargo".into(), "test".into()])]);
        let env = ToolEnvSpec::new("linux", "x86_64").with_tool("cargo", "v1").digest().unwrap();
        let req_a = ProofRequirement {
            tree_digest: d_a.clone(),
            suite: suite.clone(),
            tool_env: env.clone(),
            patch_sha256: None,
            bundle_sha256: None,
            max_age_secs: 600,
            require_clean_tree: false,
        };
        let store = ProofReceiptStore::new(tmp.path().join("cache"));
        let receipt = ProofReceipt::build(&req_a, ProofRunOutcome::passed_suite(&suite, 7, vec![]), T0_SECS).unwrap();
        store.record(&req_a, &receipt, T0_SECS).unwrap();

        let mut req_b = req_a.clone();
        req_b.tree_digest = d_b;
        prop_assert!(matches!(store.lookup(&req_b, T0_SECS), ProofLookup::Hit(_)));

        let keys: Vec<String> = files.keys().cloned().collect();
        match mutation {
            TreeMutation::FlipByte { file_idx, byte_idx, xor_mask } => {
                let k = &keys[file_idx % keys.len()];
                let mut bytes = files[k].0.clone();
                let pos = byte_idx % bytes.len();
                bytes[pos] ^= xor_mask;
                fs::write(ws_a.join(k), &bytes).unwrap();
            }
            TreeMutation::AddUntracked { name_idx, content } => {
                write_bytes(&ws_a.join(format!("untracked_{name_idx}.rs")), &content);
            }
            TreeMutation::DeleteFile { file_idx } => {
                let k = &keys[file_idx % keys.len()];
                fs::remove_file(ws_a.join(k)).unwrap();
            }
            TreeMutation::FlipExec { file_idx } => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let k = &keys[file_idx % keys.len()];
                    let next_mode = if files[k].1 { 0o644 } else { 0o755 };
                    fs::set_permissions(ws_a.join(k), fs::Permissions::from_mode(next_mode)).unwrap();
                }
                #[cfg(not(unix))]
                {
                    let _ = file_idx;
                    return Ok(());
                }
            }
        }

        match compute_repo_tree_digest(&ws_a, Some(1), false).unwrap() {
            None => prop_assert_eq!(files.len(), 1),
            Some(d_mut) => {
                prop_assert!(!d_a.matches_content(&d_mut));
                let mut req_mut = req_a;
                req_mut.tree_digest = d_mut;
                let verify_res = receipt.verify(&req_mut, T0_SECS);
                prop_assert!(
                    matches!(verify_res, Err(ProofRejectReason::TreeMismatch { .. })),
                    "expected TreeMismatch, got {verify_res:?}"
                );
                prop_assert!(matches!(store.lookup(&req_mut, T0_SECS), ProofLookup::Miss(_)));
            }
        }
        Ok(())
    });
}

#[test]
fn flywheel_prop_proof_receipt_verify_soundness_and_json_fuzz() {
    let check_map = prop::collection::btree_map(
        "[a-z][a-z0-9_]{0,6}",
        prop::collection::vec("[a-z0-9_:/.-]{1,8}", 1..=4),
        1..=5,
    );
    let env_map = prop::collection::btree_map(
        "[A-Z][A-Z0-9_]{0,6}",
        prop::option::of("[a-zA-Z0-9_=-]{0,12}"),
        0..=4,
    );
    let strat = (
        check_map,
        env_map,
        0u64..=7200,
        -600i64..=8000,
        0usize..10,
        0u8..=8,
        0usize..4096,
        1u8..=255,
    );
    run_seeded(
        "flywheel_prop_proof_receipt_verify_soundness_and_json_fuzz",
        SEED_PROOF_VERIFY,
        128,
        strat,
        |(checks, envs, max_age, delta, rot, fault, json_pos, xor_mask)| {
            let mut specs: Vec<CheckSpec> = checks
                .iter()
                .map(|(id, argv)| CheckSpec::new(id.clone(), argv.clone()))
                .collect();
            let suite = CheckSuiteSpec::new("suite", specs.clone());
            let r = rot % specs.len();
            specs.rotate_left(r);
            let rotated = CheckSuiteSpec::new("suite", specs);
            prop_assert_eq!(suite.fingerprint().unwrap(), rotated.fingerprint().unwrap());

            let mut env_spec = ToolEnvSpec::new("linux", "x86_64").with_tool("runner", "r1");
            for (k, v) in &envs {
                env_spec.set_env(k.clone(), v.as_deref().map(str::as_bytes));
            }
            let tool_env = env_spec.digest().unwrap();

            let req = ProofRequirement {
                tree_digest: synth_tree(1, false),
                suite: suite.clone(),
                tool_env: tool_env.clone(),
                patch_sha256: None,
                bundle_sha256: None,
                max_age_secs: max_age,
                require_clean_tree: false,
            };
            let mut outcome = ProofRunOutcome::passed_suite(&suite, 12, vec!["src/a.rs".into()]);
            outcome.door_class = DoorClass::Read;
            outcome.tape_seq_range = Some(TapeSeqRange { start: 1, end: 5 });
            let receipt = ProofReceipt::build(&req, outcome, T0_SECS).unwrap();

            let now = (T0_SECS as i64 + delta) as u64;
            let expected_fresh = max_age > 0
                && T0_SECS <= now.saturating_add(MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS)
                && now.saturating_sub(T0_SECS) <= max_age;
            let mut req_rot = req.clone();
            req_rot.suite = rotated;
            prop_assert_eq!(receipt.verify(&req_rot, now).is_ok(), expected_fresh);

            // Round-trip JSON and verify single-byte corruption never verifies as Ok unless
            // it leaves JSON structurally identical (impossible inside compact JSON).
            let raw = serde_json::to_vec(&receipt).unwrap();
            let mut active_req = req.clone();
            active_req.max_age_secs = max_age.max(1);
            prop_assert!(ProofReceipt::parse_and_verify(&raw, &active_req, T0_SECS).is_ok());

            let mut corrupted = raw.clone();
            let idx = json_pos % corrupted.len();
            corrupted[idx] ^= xor_mask;
            if let Ok(parsed) = ProofReceipt::parse_and_verify(&corrupted, &active_req, T0_SECS) {
                prop_assert_eq!(&parsed, &receipt);
            }

            // Semantic fault injection (even after re-sealing receipt_sha256) must fail closed.
            let mut bad_req = active_req.clone();
            let mut bad_rec = receipt.clone();
            match fault {
                0 => bad_req.tree_digest = synth_tree(2, false),
                1 => bad_req.suite.checks.push(CheckSpec::new("zz_extra", vec!["true".into()])),
                2 => bad_req.suite.checks[0].argv.push("--extra".into()),
                3 => {
                    let mut e2 = env_spec;
                    e2.set_env("ZZ_ENV", Some(b""));
                    bad_req.tool_env = e2.digest().unwrap();
                }
                4 => {
                    bad_rec.checks_run[0].exit_code = 2;
                    let id = bad_rec.checks_run[0].id.clone();
                    bad_rec.exit_codes.insert(id, 2);
                }
                5 => bad_rec.checks_run[0].failed = Some(1),
                6 => {
                    let id = bad_rec.checks_run[0].id.clone();
                    bad_rec.checks_skipped.push(SkippedCheck { id, reason: "skip".into() });
                }
                7 => {
                    let id = bad_rec.checks_run[0].id.clone();
                    bad_rec.exit_codes.remove(&id);
                }
                _ => {
                    bad_rec.checks_run[0].cmd.push("--spoof".into());
                }
            }
            bad_rec.receipt_sha256 = bad_rec.compute_integrity_sha256();
            prop_assert!(bad_rec.verify(&bad_req, T0_SECS).is_err(), "fault {fault} was accepted");
            Ok(())
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CachedProof {
    tree: u8,
    suite: u8,
    env: u8,
    at: u8,
    tampered: bool,
    failed: bool,
    skipped_req: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ProofModelState {
    tree: u8,
    suite: u8,
    env: u8,
    now: u8,
    in_scope: bool,
    cached: Option<CachedProof>,
    saw_hit: bool,
    saw_reject: bool,
    sound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ProofModelAction {
    ToggleTree,
    ToggleSuite,
    ToggleEnv,
    ToggleScope,
    AdvanceClock,
    Record { failed: bool, skipped_req: bool },
    Tamper,
    Check,
}

struct ProofReceiptModel;

impl ProofReceiptModel {
    const TTL: u64 = 100;

    fn ts(tick: u8) -> u64 {
        T0_SECS + u64::from(tick) * 100
    }

    fn req(tree: u8, suite: u8, env: u8) -> ProofRequirement {
        let checks = if suite == 0 {
            vec![CheckSpec::new("c0", vec!["check".into(), "0".into()])]
        } else {
            vec![
                CheckSpec::new("c0", vec!["check".into(), "0".into()]),
                CheckSpec::new("c1", vec!["check".into(), "1".into()]),
            ]
        };
        let tool_env = ToolEnvSpec::new("linux", "x86_64")
            .with_env_str("FLAG", if env == 0 { None } else { Some("") })
            .digest()
            .unwrap();
        ProofRequirement {
            tree_digest: synth_tree(tree, false),
            suite: CheckSuiteSpec::new("m", checks),
            tool_env,
            patch_sha256: None,
            bundle_sha256: None,
            max_age_secs: Self::TTL,
            require_clean_tree: false,
        }
    }
}

impl Model for ProofReceiptModel {
    type State = ProofModelState;
    type Action = ProofModelAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![ProofModelState {
            tree: 0,
            suite: 0,
            env: 0,
            now: 0,
            in_scope: true,
            cached: None,
            saw_hit: false,
            saw_reject: false,
            sound: true,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        actions.push(ProofModelAction::ToggleTree);
        actions.push(ProofModelAction::ToggleSuite);
        actions.push(ProofModelAction::ToggleEnv);
        actions.push(ProofModelAction::ToggleScope);
        if state.now < 2 {
            actions.push(ProofModelAction::AdvanceClock);
        }
        actions.push(ProofModelAction::Record { failed: false, skipped_req: false });
        actions.push(ProofModelAction::Record { failed: true, skipped_req: false });
        actions.push(ProofModelAction::Record { failed: false, skipped_req: true });
        if state.cached.is_some_and(|c| !c.tampered) {
            actions.push(ProofModelAction::Tamper);
        }
        actions.push(ProofModelAction::Check);
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = *state;
        match action {
            ProofModelAction::ToggleTree => next.tree ^= 1,
            ProofModelAction::ToggleSuite => next.suite ^= 1,
            ProofModelAction::ToggleEnv => next.env ^= 1,
            ProofModelAction::ToggleScope => next.in_scope = !next.in_scope,
            ProofModelAction::AdvanceClock => next.now += 1,
            ProofModelAction::Record { failed, skipped_req } => {
                next.cached = Some(CachedProof {
                    tree: state.tree,
                    suite: state.suite,
                    env: state.env,
                    at: state.now,
                    tampered: false,
                    failed,
                    skipped_req,
                });
            }
            ProofModelAction::Tamper => {
                if let Some(ref mut c) = next.cached {
                    c.tampered = true;
                }
            }
            ProofModelAction::Check => {
                let cfg = FlywheelConfig {
                    scope_channels: vec!["imp::flywheel".into()],
                    ..Default::default()
                };
                let task = Node {
                    id: "t".into(),
                    tags: vec![
                        "task".into(),
                        if state.in_scope { "channel:imp::flywheel" } else { "channel:cos" }.into(),
                    ],
                    owner: "human:owner".into(),
                    body: json!({}),
                    version: 1,
                    updated_at: 0,
                    deleted: false,
                };
                let actual_hit = impromptu_flywheel::proof_receipt::tasks_in_proof_scope(&cfg, &[&task])
                    && state.cached.is_some_and(|c| {
                        let c_req = Self::req(c.tree, c.suite, c.env);
                        let mut out = ProofRunOutcome::passed_suite(&c_req.suite, 1, vec![]);
                        if c.failed {
                            out.checks_run[0].exit_code = 1;
                        }
                        if c.skipped_req {
                            out.checks_skipped.push(SkippedCheck {
                                id: "c0".into(),
                                reason: "s".into(),
                            });
                        }
                        let mut rec = ProofReceipt::build(&c_req, out, Self::ts(c.at)).unwrap();
                        if c.tampered {
                            rec.verified_at_epoch_secs += 1;
                        }
                        let q_req = Self::req(state.tree, state.suite, state.env);
                        rec.verify(&q_req, Self::ts(state.now)).is_ok()
                    });
                let expected_hit = state.in_scope
                    && state.cached.is_some_and(|c| {
                        c.tree == state.tree
                            && c.suite == state.suite
                            && c.env == state.env
                            && !c.tampered
                            && !c.failed
                            && !c.skipped_req
                            && state.now.saturating_sub(c.at) <= 1
                    });
                if actual_hit != expected_hit {
                    next.sound = false;
                }
                if actual_hit {
                    next.saw_hit = true;
                } else {
                    next.saw_reject = true;
                }
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("proof receipt verify matches exact oracle", |_, s| s.sound),
            Property::<Self>::sometimes("reaches valid cache hit", |_, s| s.saw_hit),
            Property::<Self>::sometimes("reaches fail-closed reject", |_, s| s.saw_reject),
        ]
    }
}

#[test]
fn flywheel_model_proof_receipt_soundness() {
    let checker = ProofReceiptModel.checker().threads(1).spawn_bfs().join();
    assert!(checker.is_done());
    assert!(checker.unique_state_count() > 100);
    checker.assert_properties();
}

// ============================================================================
// 2. UiOverlayStack + merge_asset_manifests property & differential tests
// ============================================================================

const OVERLAY_SLOTS: [&str; 3] = [
    "clients/web/components/button.css",
    "clients/web/components/badge.css",
    "clients/web/components/card.css",
];

fn manifest_entry(bytes: &[u8], mime: &str) -> OverlayManifestEntry {
    let sha256 = sha256_hex(bytes);
    let sha16 = sha256[..16].to_string();
    let mut enc = GzBuilder::new().mtime(0).write(Vec::new(), Compression::best());
    enc.write_all(bytes).unwrap();
    let gz = enc.finish().unwrap();
    OverlayManifestEntry {
        bytes: bytes.len() as u64,
        gzip_bytes: gz.len() as u64,
        mime: mime.to_string(),
        sha16,
        sha256,
    }
}

fn slot_css(slot: usize, ver: u8) -> String {
    format!(".s{slot}{{padding:{ver}px}}\n")
}

fn write_overlay_tree(root: &Path, versions: [u8; 3]) {
    let mut assets = BTreeMap::new();
    let boot_css = b"body{margin:0}\n";
    let boot_js = b"export const boot=1;\n";
    write_bytes(&root.join("clients/web/dist/boot.css"), boot_css);
    write_bytes(&root.join("clients/web/dist/boot.js"), boot_js);
    assets.insert("ui/boot.css".into(), manifest_entry(boot_css, "text/css; charset=utf-8"));
    assets.insert("ui/boot.js".into(), manifest_entry(boot_js, "text/javascript; charset=utf-8"));
    for (i, rel) in OVERLAY_SLOTS.iter().enumerate() {
        let body = slot_css(i, versions[i]);
        write_bytes(&root.join(rel), body.as_bytes());
        let logical = format!("ui/{}", rel.strip_prefix("clients/web/").unwrap());
        assets.insert(logical, manifest_entry(body.as_bytes(), "text/css; charset=utf-8"));
    }
    let hash = compute_asset_manifest_hash(&assets);
    let manifest = OverlayAssetManifest {
        asset_manifest_hash: hash.clone(),
        assets,
        generated_docs: None,
        schema_version: 1,
        theme_bootstrap: BASE_BOOTSTRAP.to_string(),
        ui_version: hash,
    };
    let mut bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    bytes.push(b'\n');
    write_bytes(&root.join(ASSET_MANIFEST_REL), &bytes);
}

#[test]
fn flywheel_prop_merge_asset_manifests_order_invariant() {
    let delta_strat = (
        prop::collection::btree_map(0usize..4, 0u8..6, 0..=3),
        prop::option::of(0u8..3),
    );
    let strat = (prop::collection::vec(delta_strat, 0..=4), 0usize..8);
    run_seeded("flywheel_prop_merge_asset_manifests_order_invariant", SEED_OVERLAY_MANIFEST, 96, strat, |(raw_deltas, rot)| {
        let mut base_assets = BTreeMap::new();
        for k in 0..4 {
            base_assets.insert(
                format!("ui/components/k{k}.css"),
                manifest_entry(format!("base-{k}").as_bytes(), "text/css; charset=utf-8"),
            );
        }
        let hash = compute_asset_manifest_hash(&base_assets);
        let base = OverlayAssetManifest {
            asset_manifest_hash: hash.clone(),
            assets: base_assets,
            generated_docs: None,
            schema_version: 1,
            theme_bootstrap: BASE_BOOTSTRAP.into(),
            ui_version: hash,
        };
        let owned: Vec<(String, ManifestDelta)> = raw_deltas
            .iter()
            .enumerate()
            .map(|(i, (ks, tb))| {
                let assets = ks
                    .iter()
                    .map(|(k, v)| {
                        (
                            format!("ui/components/k{k}.css"),
                            manifest_entry(format!("p{i}-{v}").as_bytes(), "text/css; charset=utf-8"),
                        )
                    })
                    .collect();
                (
                    format!("patch-{i}"),
                    ManifestDelta {
                        assets,
                        theme_bootstrap: tb.map(|n| format!("/*tb-{n}*/")),
                    },
                )
            })
            .collect();
        let refs: Vec<(&str, &ManifestDelta)> = owned.iter().map(|(id, d)| (id.as_str(), d)).collect();
        let mut perm = refs.clone();
        if !perm.is_empty() {
            let shift = rot % perm.len();
            perm.rotate_left(shift);
            perm.reverse();
        }
        let r1 = merge_asset_manifests(&base, &refs);
        let r2 = merge_asset_manifests(&base, &perm);
        prop_assert_eq!(&r1, &r2);

        let mut seen_keys = BTreeSet::new();
        let mut has_overlap = false;
        let mut tb_count = 0usize;
        for (_, d) in &owned {
            for k in d.assets.keys() {
                if !seen_keys.insert(k.as_str()) {
                    has_overlap = true;
                }
            }
            if d.theme_bootstrap.is_some() {
                tb_count += 1;
            }
        }
        has_overlap |= tb_count > 1;
        prop_assert_eq!(r1.is_err(), has_overlap);
        if let Ok(m) = r1 {
            prop_assert_eq!(&m.asset_manifest_hash, &compute_asset_manifest_hash(&m.assets));
            prop_assert_eq!(&m.ui_version, &m.asset_manifest_hash);
        }
        Ok(())
    });
}

#[derive(Clone, Debug)]
enum OverlayOp {
    Apply {
        pid: u8,
        slot: usize,
        ver: u8,
        ttl_secs: u64,
        probe_ok: bool,
        stale_base: bool,
        verified: bool,
    },
    Revert {
        pid: u8,
        probe_ok: bool,
    },
    Expire {
        advance_secs: u64,
        probe_ok: bool,
    },
    Reconcile {
        next_base: [u8; 3],
        probe_ok: bool,
    },
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RefPatch {
    slot: usize,
    ver: u8,
    expires_at_secs: u64,
}

fn overlay_op_strategy() -> impl Strategy<Value = OverlayOp> {
    prop_oneof![
        5 => (
            0u8..4,
            0usize..3,
            1u8..=4,
            prop::sample::select(vec![60u64, 180, 600]),
            prop::bool::weighted(0.8),
            prop::bool::weighted(0.15),
            prop::bool::weighted(0.85),
        )
            .prop_map(|(pid, slot, ver, ttl_secs, probe_ok, stale_base, verified)| OverlayOp::Apply {
                pid,
                slot,
                ver,
                ttl_secs,
                probe_ok,
                stale_base,
                verified,
            }),
        2 => (0u8..4, prop::bool::weighted(0.8)).prop_map(|(pid, probe_ok)| OverlayOp::Revert { pid, probe_ok }),
        2 => (prop::sample::select(vec![0u64, 60, 200, 700]), prop::bool::weighted(0.8))
            .prop_map(|(advance_secs, probe_ok)| OverlayOp::Expire { advance_secs, probe_ok }),
        2 => (prop::array::uniform3(0u8..=4), prop::bool::weighted(0.8))
            .prop_map(|(next_base, probe_ok)| OverlayOp::Reconcile { next_base, probe_ok }),
        1 => Just(OverlayOp::Recover),
    ]
}

#[test]
fn flywheel_prop_ui_overlay_stack_state_machine() {
    let strat = prop::collection::vec(overlay_op_strategy(), 1..=14);
    run_seeded("flywheel_prop_ui_overlay_stack_state_machine", SEED_OVERLAY_STACK, 24, strat, |ops| {
        let tmp = TempDir::new().unwrap();
        let assets_root = tmp.path().join("live/ui-assets");
        let stack = UiOverlayStack::new(&assets_root).unwrap();

        let mut base_seq = 0u64;
        let mut base_versions = [0u8; 3];
        let mut base_rev = format!("rev-{base_seq}");
        let base0 = tmp.path().join("base-0");
        write_overlay_tree(&base0, base_versions);
        stack.set_base(&base_rev, &base0, |_| Ok(())).unwrap();

        let mut now_secs = T0_SECS;
        let mut model: BTreeMap<String, RefPatch> = BTreeMap::new();
        let mut prev_gen = stack.status_at(UNIX_EPOCH + Duration::from_secs(now_secs)).unwrap().generation;

        for (step, op) in ops.into_iter().enumerate() {
            let now = UNIX_EPOCH + Duration::from_secs(now_secs);
            match op {
                OverlayOp::Apply { pid, slot, ver, ttl_secs, probe_ok, stale_base, verified } => {
                    let id = format!("task-{pid}");
                    let rel = OVERLAY_SLOTS[slot];
                    // Ensure patch differs from current base so manifest delta is non-empty.
                    let eff_ver = if ver == base_versions[slot] { (ver % 4) + 1 } else { ver };
                    let mut p_vers = base_versions;
                    p_vers[slot] = eff_ver;
                    let pdir = tmp.path().join(format!("p-{step}"));
                    write_overlay_tree(&pdir, p_vers);
                    let patch = OverlayPatch {
                        id: id.clone(),
                        base_rev: if stale_base { "rev-stale".into() } else { base_rev.clone() },
                        verified,
                        verification_receipt: format!("rcpt-{id}"),
                        source_files: vec![PatchSourceFile::new(rel, 2, 0)],
                        changed_paths: vec![rel.to_string(), ASSET_MANIFEST_REL.to_string()],
                        assets_dir: pdir,
                        asset_paths: vec![rel.to_string(), ASSET_MANIFEST_REL.to_string()],
                        ttl: Some(Duration::from_secs(ttl_secs)),
                        change_ref: None,
                    };
                    let res = stack.apply_at(patch, now, |_| {
                        if probe_ok { Ok(()) } else { Err("probe fail".into()) }
                    });
                    if !verified {
                        prop_assert!(matches!(res, Err(OverlayError::UnverifiedPatch { .. })), "{res:?}");
                    } else if stale_base {
                        prop_assert!(matches!(res, Err(OverlayError::BaseRevisionMismatch { .. })), "{res:?}");
                    } else if let Some(existing) = model.get(&id) {
                        if existing.slot == slot && existing.ver == eff_ver {
                            let out = res.unwrap();
                            prop_assert!(out.already_active && !out.applied);
                        } else {
                            prop_assert!(matches!(res, Err(OverlayError::Conflict(_))), "{res:?}");
                        }
                    } else if model.values().any(|p| p.slot == slot) {
                        prop_assert!(matches!(res, Err(OverlayError::Conflict(_))), "{res:?}");
                    } else if !probe_ok {
                        prop_assert!(matches!(res, Err(OverlayError::HealthProbeFailed { rollback_error: None, .. })), "{res:?}");
                    } else {
                        let out = res.unwrap();
                        prop_assert!(out.applied && !out.already_active);
                        model.insert(id, RefPatch { slot, ver: eff_ver, expires_at_secs: now_secs + ttl_secs });
                    }
                }
                OverlayOp::Revert { pid, probe_ok } => {
                    let id = format!("task-{pid}");
                    let res = stack.revert(&id, |_| {
                        if probe_ok { Ok(()) } else { Err("probe fail".into()) }
                    });
                    if !model.contains_key(&id) {
                        prop_assert!(!res.unwrap().reverted);
                    } else if !probe_ok {
                        prop_assert!(matches!(res, Err(OverlayError::HealthProbeFailed { rollback_error: None, .. })), "{res:?}");
                    } else {
                        prop_assert!(res.unwrap().reverted);
                        model.remove(&id);
                    }
                }
                OverlayOp::Expire { advance_secs, probe_ok } => {
                    now_secs += advance_secs;
                    let t = UNIX_EPOCH + Duration::from_secs(now_secs);
                    let due: Vec<String> = model
                        .iter()
                        .filter(|(_, p)| p.expires_at_secs <= now_secs)
                        .map(|(id, _)| id.clone())
                        .collect();
                    let res = stack.expire_stale(t, |_| {
                        if probe_ok { Ok(()) } else { Err("probe fail".into()) }
                    });
                    if due.is_empty() {
                        prop_assert!(res.unwrap().expired_patch_ids.is_empty());
                    } else if !probe_ok {
                        prop_assert!(matches!(res, Err(OverlayError::HealthProbeFailed { rollback_error: None, .. })), "{res:?}");
                    } else {
                        let mut got = res.unwrap().expired_patch_ids;
                        got.sort();
                        prop_assert_eq!(&got, &due);
                        for id in due {
                            model.remove(&id);
                        }
                    }
                }
                OverlayOp::Reconcile { next_base, probe_ok } => {
                    base_seq += 1;
                    let next_rev = format!("rev-{base_seq}");
                    let hdir = tmp.path().join(format!("head-{step}"));
                    write_overlay_tree(&hdir, next_base);
                    let res = stack.reconcile_at(&next_rev, &hdir, now, |_| {
                        if probe_ok { Ok(()) } else { Err("probe fail".into()) }
                    });
                    if !probe_ok {
                        prop_assert!(matches!(res, Err(OverlayError::HealthProbeFailed { rollback_error: None, .. })), "{res:?}");
                    } else {
                        let rep = res.unwrap();
                        let mut exp_peeled = Vec::new();
                        let mut exp_retained = Vec::new();
                        let mut exp_yielded = Vec::new();
                        let mut next_model = BTreeMap::new();
                        for (id, p) in &model {
                            if next_base[p.slot] == p.ver {
                                exp_peeled.push(id.clone());
                            } else if next_base[p.slot] == base_versions[p.slot] {
                                exp_retained.push(id.clone());
                                next_model.insert(id.clone(), *p);
                            } else {
                                exp_yielded.push(id.clone());
                            }
                        }
                        let mut got_peeled = rep.peeled;
                        let mut got_retained = rep.retained;
                        let mut got_yielded: Vec<String> = rep.yielded.iter().map(|y| y.patch_id.clone()).collect();
                        got_peeled.sort();
                        got_retained.sort();
                        got_yielded.sort();
                        prop_assert_eq!(got_peeled, exp_peeled);
                        prop_assert_eq!(got_retained, exp_retained);
                        prop_assert_eq!(got_yielded, exp_yielded);
                        for y in &rep.yielded {
                            prop_assert!(y.archive_dir.is_dir());
                        }
                        model = next_model;
                        base_versions = next_base;
                        base_rev = next_rev;
                    }
                }
                OverlayOp::Recover => {
                    let rep = stack.recover().unwrap();
                    prop_assert!(!rep.repaired());
                }
            }

            // Global invariants after every transition.
            let st = stack.status_at(UNIX_EPOCH + Duration::from_secs(now_secs)).unwrap();
            prop_assert!(!st.needs_recovery);
            prop_assert!(st.generation >= prev_gen);
            prev_gen = st.generation;
            prop_assert_eq!(st.base_rev.as_deref(), Some(base_rev.as_str()));
            let active_ids: BTreeSet<String> = st.patches.iter().map(|p| p.id.clone()).collect();
            let model_ids: BTreeSet<String> = model.keys().cloned().collect();
            prop_assert_eq!(active_ids, model_ids);

            let mut owned_sources = BTreeSet::new();
            for p in &st.patches {
                for sf in &p.source_files {
                    prop_assert!(owned_sources.insert(sf.clone()), "overlapping active source {sf}");
                }
            }

            let mut expected_vers = base_versions;
            for p in model.values() {
                expected_vers[p.slot] = p.ver;
            }
            for (i, rel) in OVERLAY_SLOTS.iter().enumerate() {
                let on_disk = fs::read_to_string(assets_root.join(rel)).unwrap();
                prop_assert_eq!(on_disk, slot_css(i, expected_vers[i]));
            }
            let manifest: OverlayAssetManifest =
                serde_json::from_slice(&fs::read(assets_root.join(ASSET_MANIFEST_REL)).unwrap()).unwrap();
            prop_assert_eq!(&manifest.asset_manifest_hash, &compute_asset_manifest_hash(&manifest.assets));
            prop_assert_eq!(&manifest.ui_version, &manifest.asset_manifest_hash);
            prop_assert_eq!(st.active_manifest_hash.as_deref(), Some(manifest.asset_manifest_hash.as_str()));
        }
        Ok(())
    });
}

// ============================================================================
// 3. PromoteTrain watermarks & bisect: proptest + exhaustive stateright model
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RevKind {
    Docs,
    Ui,
    Binary,
}

impl RevKind {
    fn file(self) -> RepoChangedFile {
        match self {
            Self::Docs => RepoChangedFile::new("docs/guide.md", false),
            Self::Ui => RepoChangedFile::new("clients/web/components/button.css", false),
            Self::Binary => RepoChangedFile::new("packages/flywheel/src/lib.rs", false),
        }
    }
}

struct NoopSubmitRunner;

impl SubmitRunner for NoopSubmitRunner {
    fn run_submit<'a>(&'a self, _task: &'a Node, _cfg: &'a FlywheelConfig) -> BoxFuture<'a, SubmitOutcome> {
        Box::pin(async { SubmitOutcome::AlreadyExempt { reason: "noop".into() } })
    }
}

struct OraclePromoteRunner {
    revs: BTreeMap<u64, (RevKind, bool)>,
    promote_fail_revs: BTreeSet<u64>,
    rollbacks: Mutex<usize>,
    probes: Mutex<Vec<u64>>,
}

impl OraclePromoteRunner {
    fn check(&self, rev: u64) -> Result<Value, PromoteCmdError> {
        self.probes.lock().unwrap().push(rev);
        match self.revs.get(&rev) {
            Some((_, true)) => Ok(json!({ "ok": true, "rev": rev })),
            _ => Err(PromoteCmdError::Fatal(format!("rev {rev} failed"))),
        }
    }
}

impl PromoteRunner for OraclePromoteRunner {
    fn diff_range<'a>(
        &'a self,
        from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            let mut files = Vec::new();
            let mut per_rev = BTreeMap::new();
            for (&rev, &(kind, _)) in &self.revs {
                if rev > from_rev && rev <= to_rev {
                    let f = kind.file();
                    files.push(f.clone());
                    per_rev.insert(rev, vec![f]);
                }
            }
            Ok(DiffRangeResult { files, per_rev })
        })
    }

    fn verify_docs<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move { self.check(to_rev) })
    }

    fn promote_ui<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        _min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move { self.check(to_rev) })
    }

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move { self.check(rev) })
    }

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            if self.promote_fail_revs.contains(&rev) {
                Err(PromoteCmdError::Fatal(format!("promote {rev} failed")))
            } else {
                Ok(json!({ "promoted": rev }))
            }
        })
    }

    fn rollback_main<'a>(&'a self, _cfg: &'a FlywheelConfig) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            *self.rollbacks.lock().unwrap() += 1;
            Ok(())
        })
    }
}

fn promote_cfg() -> FlywheelConfig {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        ..Default::default()
    };
    cfg.promotion.docs_verify_cmd = Some(vec!["docs".into()]);
    cfg.promotion.ui_promote_cmd = Some(vec!["ui".into()]);
    cfg.promotion.stage_dev_cmd = Some(vec!["stage".into()]);
    cfg.promotion.promote_main_cmd = Some(vec!["promote".into()]);
    cfg.promotion.rollback_cmd = Some(vec!["rollback".into()]);
    cfg.promotion.auto_bisect = true;
    cfg.promotion.binary_promote_cooldown_secs = 0;
    cfg.promotion.max_canary_failures = 3;
    cfg
}

#[test]
fn flywheel_prop_promote_tier_and_min_binary_rev_laws() {
    let kind_strat = prop::sample::select(vec![RevKind::Docs, RevKind::Ui, RevKind::Binary]);
    let strat = (
        prop::collection::vec(kind_strat, 1..=10),
        0u64..=50,
        prop::option::of(0u64..=200),
        prop::option::of(0u64..=200),
    );
    run_seeded("flywheel_prop_promote_tier_and_min_binary_rev_laws", SEED_PROMOTE_TIERS, 128, strat, |(kinds, base_bin, req, last_bin)| {
        let mut files = Vec::new();
        let mut per_rev = BTreeMap::new();
        let mut expected_max_bin = base_bin;
        for (i, k) in kinds.iter().enumerate() {
            let rev = base_bin + 1 + i as u64;
            let f = k.file();
            files.push(f.clone());
            per_rev.insert(rev, vec![f]);
            if *k == RevKind::Binary {
                expected_max_bin = rev;
            }
        }
        let tier = classify_batch_tier(None, &files, &["packages"]);
        let expected_tier = if kinds.contains(&RevKind::Binary) {
            BatchTier::Binary
        } else if kinds.contains(&RevKind::Ui) {
            BatchTier::UiOnly
        } else {
            BatchTier::DocsOnly
        };
        prop_assert_eq!(tier, expected_tier);
        let got_max = compute_max_binary_cl(&per_rev, base_bin, None, &["packages"]);
        prop_assert_eq!(got_max, expected_max_bin);
        if expected_tier != BatchTier::Binary {
            prop_assert_eq!(got_max, base_bin);
        }

        prop_assert_eq!(
            effective_min_binary_rev(PromoteTier::FullBinary, req, last_bin),
            req.filter(|&r| r > 0)
        );
        for non_bin in [PromoteTier::DocsOnly, PromoteTier::UiAssetsOnly] {
            let eff = effective_min_binary_rev(non_bin, req, last_bin);
            if let Some(lb) = last_bin.filter(|&r| r > 0) {
                prop_assert!(eff.unwrap() <= lb);
            }
        }
        Ok(())
    });
}

#[test]
fn flywheel_prop_promote_train_watermarks_and_bisect() {
    let kind_strat = prop::sample::select(vec![RevKind::Docs, RevKind::Ui, RevKind::Binary]);
    let wave_strat = prop::collection::vec((kind_strat, any::<bool>()), 1..=5);
    let strat = prop::collection::vec(wave_strat, 1..=4);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

    run_seeded("flywheel_prop_promote_train_watermarks_and_bisect", SEED_PROMOTE_TRAIN, 64, strat, |waves| {
        let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
        put_node(
            &store,
            "bystander-cos",
            &["task", "status:approved", "channel:cos"],
            json!({ "status": "approved", "submitted_cl": 1 }),
        );
        let bystander_before = store.node_get("bystander-cos").unwrap().unwrap();

        let mut all_revs: BTreeMap<u64, (RevKind, bool)> = BTreeMap::new();
        let mut next_rev = 10u64;
        let mut wave_revs = Vec::new();
        for wave in &waves {
            let mut cur = Vec::new();
            for &(kind, green) in wave {
                all_revs.insert(next_rev, (kind, green));
                cur.push(next_rev);
                next_rev += 1;
            }
            wave_revs.push(cur);
        }

        let runner = Arc::new(OraclePromoteRunner {
            revs: all_revs.clone(),
            promote_fail_revs: BTreeSet::new(),
            rollbacks: Mutex::new(0),
            probes: Mutex::new(Vec::new()),
        });
        let train = PromoteTrain::with_runners(
            store.clone(),
            human_caller(),
            Arc::new(RwLock::new(promote_cfg())),
            Arc::new(NoopSubmitRunner),
            Arc::clone(&runner) as Arc<dyn PromoteRunner>,
        );

        let mut prev_rev = 0u64;
        let mut prev_bin = 0u64;
        for revs in wave_revs {
            for rev in revs {
                put_node(
                    &store,
                    &format!("fw-{rev}"),
                    &["task", "status:approved", "channel:imp::flywheel"],
                    json!({ "status": "approved", "submitted_cl": rev }),
                );
            }
            let outcome = rt.block_on(train.run_promote_once()).unwrap();
            let (st, _) = train.load_state().unwrap();

            // Monotonic watermarks and binary <= promoted.
            prop_assert!(st.last_promoted_rev >= prev_rev, "{st:?} < {prev_rev}");
            prop_assert!(st.last_promoted_binary_rev >= prev_bin, "{st:?} < {prev_bin}");
            prop_assert!(st.last_promoted_binary_rev <= st.last_promoted_rev, "{st:?}");

            // Binary watermark equals the exact max Binary rev <= last_promoted_rev (never
            // advanced by Docs/Ui revisions).
            let max_bin_seen = all_revs
                .iter()
                .filter(|(&r, &(k, _))| r <= st.last_promoted_rev && k == RevKind::Binary)
                .map(|(&r, _)| r)
                .max()
                .unwrap_or(0);
            prop_assert_eq!(st.last_promoted_binary_rev, max_bin_seen, "outcome={:?} st={:?}", outcome, st);

            // Never promote onto a red revision.
            if st.last_promoted_rev > 0 {
                prop_assert!(all_revs[&st.last_promoted_rev].1, "promoted red rev {}", st.last_promoted_rev);
            }

            // failed_revs strictly above watermark and bounded.
            prop_assert!(st.failed_revs.len() <= MAX_TRACKED_FAILED_REVS);
            for &fr in st.failed_revs.keys() {
                prop_assert!(fr > st.last_promoted_rev);
                prop_assert!(!all_revs[&fr].1, "green rev {fr} cached as failed");
            }

            // Culprit invariants.
            if let Some(c) = st.blocked_culprit_cl {
                prop_assert!(c > st.last_promoted_rev);
                prop_assert!(!all_revs[&c].1, "green rev {c} marked culprit");
                prop_assert!(st.blocked_batch_tip.unwrap_or(0) >= c);
            }
            if let PromoteStepOutcome::Bisected { promoted_rev, culprit_cl, .. } = outcome {
                prop_assert!(!all_revs[&culprit_cl].1);
                if let Some(pr) = promoted_rev {
                    prop_assert!(pr < culprit_cl && all_revs[&pr].1);
                }
            }

            // Non-flywheel bystander stays untouched.
            prop_assert_eq!(store.node_get("bystander-cos").unwrap().unwrap(), bystander_before.clone());

            prev_rev = st.last_promoted_rev;
            prev_bin = st.last_promoted_binary_rev;
        }
        Ok(())
    });
}

#[test]
fn promote_train_docs_culprit_in_mixed_batch_keeps_canary_floor_without_bumping_binary_watermark() {
    // Regression for the minimal counterexample shrunk by
    // `flywheel_prop_promote_train_watermarks_and_bisect`:
    // wave 1 = [(Binary, ok)@10, (Docs, bad)@11, (Docs, bad)@12], wave 2 = [(Docs, ok)@13].
    // Rev 11 failed a Binary probe (because rev 10 was in the same prefix), so wave 2 must still
    // run the Binary canary floor, yet `last_promoted_binary_rev` must stay at 10 (not 11).
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let revs = BTreeMap::from([
        (10, (RevKind::Binary, true)),
        (11, (RevKind::Docs, false)),
        (12, (RevKind::Docs, false)),
        (13, (RevKind::Docs, true)),
    ]);
    let runner = Arc::new(OraclePromoteRunner {
        revs,
        promote_fail_revs: BTreeSet::new(),
        rollbacks: Mutex::new(0),
        probes: Mutex::new(Vec::new()),
    });
    let train = PromoteTrain::with_runners(
        store.clone(),
        human_caller(),
        Arc::new(RwLock::new(promote_cfg())),
        Arc::new(NoopSubmitRunner),
        runner,
    );
    for rev in [10u64, 11, 12] {
        put_node(
            &store,
            &format!("fw-{rev}"),
            &["task", "status:approved", "channel:imp::flywheel"],
            json!({ "status": "approved", "submitted_cl": rev }),
        );
    }
    let step1 = rt.block_on(train.run_promote_once()).unwrap();
    assert!(
        matches!(step1, PromoteStepOutcome::Bisected { promoted_rev: Some(10), culprit_cl: 11, .. }),
        "unexpected step1: {step1:?}"
    );
    let (st1, _) = train.load_state().unwrap();
    assert_eq!(st1.last_promoted_rev, 10);
    assert_eq!(st1.last_promoted_binary_rev, 10);
    assert_eq!(st1.blocked_culprit_tier, Some(BatchTier::Binary));

    put_node(
        &store,
        "fw-13",
        &["task", "status:approved", "channel:imp::flywheel"],
        json!({ "status": "approved", "submitted_cl": 13 }),
    );
    let step2 = rt.block_on(train.run_promote_once()).unwrap();
    assert_eq!(
        step2,
        PromoteStepOutcome::Promoted {
            target_rev: 13,
            max_binary_cl: 10,
            tier: BatchTier::Binary,
            closed_tasks: vec!["fw-12".to_string(), "fw-13".to_string()],
        }
    );
    let (st2, _) = train.load_state().unwrap();
    assert_eq!(st2.last_promoted_rev, 13);
    assert_eq!(st2.last_promoted_binary_rev, 10);
    assert!(st2.blocked_culprit_cl.is_none());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PromoteModelState {
    last_promoted: u8,
    last_binary: u8,
    blocked_culprit: Option<u8>,
    blocked_tip: Option<u8>,
    blocked_tier: Option<u8>,
    consecutive_failures: u8,
    failed_mask: u8,
    /// Bitmask over revs 1..=4 that are currently queued `status:approved`.
    queued_mask: u8,
    /// Bitmask over revs 1..=4 that are currently `status:done`.
    done_mask: u8,
    /// Bitmask over revs 1..=4 that are `Binary` (else `Docs`).
    binary_mask: u8,
    /// Bitmask over revs 1..=4 that pass verification.
    green_mask: u8,
    saw_bisect: bool,
    saw_forward_fix: bool,
    ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PromoteModelAction {
    Enqueue { rev: u8 },
    Step,
}

struct PromoteTrainModel;

impl PromoteTrainModel {
    fn tier_to_u8(t: BatchTier) -> u8 {
        match t {
            BatchTier::DocsOnly => 0,
            BatchTier::UiOnly => 1,
            BatchTier::Binary => 2,
        }
    }

    fn u8_to_tier(v: u8) -> BatchTier {
        match v {
            0 => BatchTier::DocsOnly,
            1 => BatchTier::UiOnly,
            _ => BatchTier::Binary,
        }
    }
}

impl Model for PromoteTrainModel {
    type State = PromoteModelState;
    type Action = PromoteModelAction;

    fn init_states(&self) -> Vec<Self::State> {
        // Explore representative 4-rev worlds covering all-green, monotonic failure,
        // red-then-forward-fix, and mixed docs and binary interleavings.
        let mut out = Vec::new();
        for &binary_mask in &[0b0000u8, 0b0001, 0b0011, 0b0101, 0b1010, 0b1111] {
            for &green_mask in &[0b1111u8, 0b0011, 0b0001, 0b1001, 0b1011, 0b0101] {
                out.push(PromoteModelState {
                    last_promoted: 0,
                    last_binary: 0,
                    blocked_culprit: None,
                    blocked_tip: None,
                    blocked_tier: None,
                    consecutive_failures: 0,
                    failed_mask: 0,
                    queued_mask: 0,
                    done_mask: 0,
                    binary_mask,
                    green_mask,
                    saw_bisect: false,
                    saw_forward_fix: false,
                    ok: true,
                });
            }
        }
        out
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        let seen = state.queued_mask | state.done_mask;
        for rev in 1u8..=4 {
            let bit = 1u8 << (rev - 1);
            if rev > state.last_promoted
                && (seen & bit) == 0
                && (state.failed_mask & bit) == 0
            {
                actions.push(PromoteModelAction::Enqueue { rev });
            }
        }
        if state.queued_mask != 0 {
            actions.push(PromoteModelAction::Step);
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = *state;
        match action {
            PromoteModelAction::Enqueue { rev } => {
                next.queued_mask |= 1u8 << (rev - 1);
            }
            PromoteModelAction::Step => {
                let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
                let mut revs = BTreeMap::new();
                for rev in 1u8..=4 {
                    let bit = 1u8 << (rev - 1);
                    let kind = if (state.binary_mask & bit) != 0 {
                        RevKind::Binary
                    } else {
                        RevKind::Docs
                    };
                    let green = (state.green_mask & bit) != 0;
                    revs.insert(u64::from(rev), (kind, green));
                    if (state.queued_mask & bit) != 0 {
                        put_node(
                            &store,
                            &format!("t-{rev}"),
                            &["task", "status:approved", "channel:imp::flywheel"],
                            json!({ "status": "approved", "submitted_cl": rev }),
                        );
                    }
                }
                let runner = Arc::new(OraclePromoteRunner {
                    revs: revs.clone(),
                    promote_fail_revs: BTreeSet::new(),
                    rollbacks: Mutex::new(0),
                    probes: Mutex::new(Vec::new()),
                });
                let train = PromoteTrain::with_runners(
                    store.clone(),
                    human_caller(),
                    Arc::new(RwLock::new(promote_cfg())),
                    Arc::new(NoopSubmitRunner),
                    runner,
                );
                let mut failed_revs = BTreeMap::new();
                for rev in 1u8..=4 {
                    if (state.failed_mask & (1u8 << (rev - 1))) != 0 {
                        failed_revs.insert(u64::from(rev), format!("rev {rev} failed"));
                    }
                }
                let seed_state = PromoteTrainState {
                    last_promoted_rev: u64::from(state.last_promoted),
                    last_promoted_binary_rev: u64::from(state.last_binary),
                    consecutive_canary_failures: u32::from(state.consecutive_failures),
                    blocked_culprit_cl: state.blocked_culprit.map(u64::from),
                    blocked_batch_tip: state.blocked_tip.map(u64::from),
                    blocked_culprit_tier: state.blocked_tier.map(Self::u8_to_tier),
                    failed_revs,
                    ..PromoteTrainState::default()
                };
                train.save_state(&seed_state, 0).unwrap();

                thread_local! {
                    static MODEL_RT: tokio::runtime::Runtime =
                        tokio::runtime::Builder::new_current_thread().build().unwrap();
                }
                let outcome = MODEL_RT.with(|rt| rt.block_on(train.run_promote_once())).unwrap();
                let (after, _) = train.load_state().unwrap();

                let mut new_queued = 0u8;
                let mut new_done = state.done_mask;
                for rev in 1u8..=4 {
                    let bit = 1u8 << (rev - 1);
                    if (state.queued_mask & bit) != 0 {
                        let node = store.node_get(&format!("t-{rev}")).unwrap().unwrap();
                        if node.tags.iter().any(|t| t == "status:done") {
                            new_done |= bit;
                            if u64::from(rev) > after.last_promoted_rev {
                                next.ok = false;
                            }
                        } else if node.tags.iter().any(|t| t == "status:approved") {
                            new_queued |= bit;
                        }
                    }
                }
                let mut new_failed = 0u8;
                for &fr in after.failed_revs.keys() {
                    if fr <= after.last_promoted_rev || revs[&fr].1 {
                        next.ok = false;
                    }
                    new_failed |= 1u8 << (fr as u8 - 1);
                }
                let exp_bin = (1u8..=4)
                    .filter(|&r| u64::from(r) <= after.last_promoted_rev && (state.binary_mask & (1u8 << (r - 1))) != 0)
                    .max()
                    .unwrap_or(0);
                if after.last_promoted_rev < u64::from(state.last_promoted)
                    || after.last_promoted_binary_rev < u64::from(state.last_binary)
                    || after.last_promoted_binary_rev > after.last_promoted_rev
                    || after.last_promoted_binary_rev != u64::from(exp_bin)
                    || (after.last_promoted_rev > 0 && !revs[&after.last_promoted_rev].1)
                {
                    next.ok = false;
                }
                if let Some(c) = after.blocked_culprit_cl {
                    if c <= after.last_promoted_rev
                        || revs[&c].1
                        || after.blocked_batch_tip.unwrap_or(0) < c
                    {
                        next.ok = false;
                    }
                }
                if matches!(outcome, PromoteStepOutcome::Bisected { .. }) {
                    next.saw_bisect = true;
                }
                if state.blocked_culprit.is_some()
                    && after.blocked_culprit_cl.is_none()
                    && after.last_promoted_rev > u64::from(state.last_promoted)
                {
                    next.saw_forward_fix = true;
                }
                next.last_promoted = after.last_promoted_rev as u8;
                next.last_binary = after.last_promoted_binary_rev as u8;
                next.blocked_culprit = after.blocked_culprit_cl.map(|v| v as u8);
                next.blocked_tip = after.blocked_batch_tip.map(|v| v as u8);
                next.blocked_tier = after.blocked_culprit_tier.map(Self::tier_to_u8);
                next.consecutive_failures = after.consecutive_canary_failures as u8;
                next.failed_mask = new_failed;
                next.queued_mask = new_queued;
                next.done_mask = new_done;
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("watermarks, bisect, and failed_revs invariants hold", |_, s| s.ok),
            Property::<Self>::sometimes("bisects a failing multi-rev batch", |_, s| s.saw_bisect),
            Property::<Self>::sometimes("forward-fix clears a blocked culprit", |_, s| s.saw_forward_fix),
        ]
    }
}

#[test]
fn flywheel_model_promote_train_watermarks_and_bisect() {
    let checker = PromoteTrainModel.checker().threads(1).spawn_bfs().join();
    assert!(checker.is_done());
    assert!(checker.unique_state_count() > 200);
    checker.assert_properties();
}
