use impromptu_services::auto_update::{
    ed25519_public_key_from_seed, ed25519_sign_seed, ed25519_verify, read_update_catalog_from_store,
    sign_release_manifest, sync_update_catalog_to_store, verify_ed25519_hex,
    verify_release_artifact_bytes, BuildInfo, PackageUpdateCatalogEntry, ReleaseArtifactDetector,
    ReleaseArtifactTarget, ReleaseManifest, ServerUpdateCatalogEntry, SourceCheckoutDetector,
    SourceUpdateKind, UiUpdateCatalogEntry, UpdateCatalogSnapshot, UpdateDetector,
    UpdateInvasivenessTier, UpdateSourceMode, VersionUpdateState, RELEASE_MANIFEST_SCHEMA_VERSION,
    SYSTEM_UPDATE_STATUS_NODE_ID, SYSTEM_UPDATE_STATUS_TAG, UPDATE_CATALOG_SCHEMA_VERSION,
};
use impromptu_store::{Caller, MemoryBackend, Store};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn write_file(path: &Path, contents: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).expect("mkdir");
    }
    fs::write(path, contents).expect("write");
}

#[test]
fn ed25519_rfc8032_and_cross_language_vectors_pass_and_reject_malleability() {
    // RFC 8032 TEST 1 (empty message)
    let sk1 = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    let pk1 = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let sig1 = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";
    let seed1: [u8; 32] = hex::decode(sk1).unwrap().try_into().unwrap();
    assert_eq!(hex::encode(ed25519_public_key_from_seed(&seed1)), pk1);
    assert_eq!(hex::encode(ed25519_sign_seed(&seed1, b"")), sig1);
    verify_ed25519_hex(pk1, b"", sig1).expect("RFC 8032 TEST 1 verify");

    // RFC 8032 TEST 2 ("r" -> 0x72)
    let sk2 = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
    let pk2 = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    let sig2 = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";
    let seed2: [u8; 32] = hex::decode(sk2).unwrap().try_into().unwrap();
    assert_eq!(hex::encode(ed25519_public_key_from_seed(&seed2)), pk2);
    assert_eq!(hex::encode(ed25519_sign_seed(&seed2, b"\x72")), sig2);
    verify_ed25519_hex(pk2, b"\x72", sig2).expect("RFC 8032 TEST 2 verify");

    // Cross-language vector shared with `clients/mobile/rust/tests/mobile_demo_test.rs` & Swift.
    let cross_seed = "4242424242424242424242424242424242424242424242424242424242424242";
    let cross_pk = "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
    let cross_payload = "{\"asset_manifest_hash\":\"68583ca3ff839fd3\",\"files\":{\"plugins/chat/ui/dist/index.js\":{\"bytes\":23,\"sha256\":\"9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a\"},\"ui/dist/asset_manifest.json\":{\"bytes\":154,\"sha256\":\"6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca\"},\"ui/dist/theme.css\":{\"bytes\":21,\"sha256\":\"1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3\"}},\"key_id\":\"release-2026\",\"min_app_version\":\"0.0.1\",\"plugins\":{\"chat\":{\"files\":1,\"hash\":\"0079527c632f9dc1\"}},\"schema_version\":1,\"ui_version\":\"crosslang-v1\"}";
    let cross_sig = "c07bf7c15becd1e509381999abc0145c1de4d3e4718299cc0e85aa96484291fca83d2b1e1b734f24a7c641bfcf943ef224e95aee00257fca2c6986bd78792608";
    let seed3: [u8; 32] = hex::decode(cross_seed).unwrap().try_into().unwrap();
    assert_eq!(hex::encode(ed25519_public_key_from_seed(&seed3)), cross_pk);
    verify_ed25519_hex(cross_pk, cross_payload.as_bytes(), cross_sig)
        .expect("cross-language Ed25519 vector");

    // Tampered message & wrong public key fail closed.
    assert!(verify_ed25519_hex(pk1, b"x", sig1).is_err());
    assert!(verify_ed25519_hex(pk2, b"", sig1).is_err());

    // Non-canonical S >= L (set S = L) fails closed.
    let pk1_bytes: [u8; 32] = hex::decode(pk1).unwrap().try_into().unwrap();
    let mut non_canon_sig: [u8; 64] = hex::decode(sig1).unwrap().try_into().unwrap();
    // L in little-endian: ed d3 f5 5c 1a 63 12 58 d6 9c f7 a2 de f9 de 14 00..00 10
    let l_le = hex::decode("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010").unwrap();
    non_canon_sig[32..].copy_from_slice(&l_le);
    assert!(ed25519_verify(&pk1_bytes, b"", &non_canon_sig).is_err());
}

#[tokio::test]
async fn source_checkout_detector_distinguishes_clean_commit_dirty_and_ui_only() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping source_checkout_detector test: git unavailable");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    write_file(&repo.join("imp/src/main.rs"), "fn main() {}\n");
    write_file(&repo.join("clients/web/theme.css"), ":root { --a: 1; }\n");
    write_file(
        &repo.join("clients/web/dist/asset_manifest.json"),
        r#"{"asset_manifest_hash":"aaaa1111bbbb2222"}"#,
    );
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    let sha1 = git(&repo, &["rev-parse", "HEAD"]);

    // (1) Clean same-SHA + matching UI digest -> No update.
    let build_clean = BuildInfo {
        version: "0.4.2".into(),
        git_sha: Some(sha1.clone()),
        dirty_sha256: None,
        schema_version: 1,
        ui_bundle_digest: Some("aaaa1111bbbb2222".into()),
    };
    let det = SourceCheckoutDetector::new(repo.clone(), build_clean.clone());
    let snap_clean = det.probe_catalog_sync(1_700_000_000_000).unwrap();
    assert_eq!(snap_clean.mode, UpdateSourceMode::SourceCheckout);
    assert_eq!(snap_clean.server.status, VersionUpdateState::UpToDate);
    assert_eq!(snap_clean.ui.status, VersionUpdateState::UpToDate);
    assert_eq!(snap_clean.highest_tier, None);
    assert!(!snap_clean.has_updates());
    assert!(det.probe().await.unwrap().is_none());

    // (1b) Compiled Rust under clients/web/ (`clients/web/src/lib.rs`) MUST be classified as InvasiveServerRestart
    // ONLY (ui stays UpToDate, P1-1 guard).
    write_file(&repo.join("clients/web/src/lib.rs"), "pub fn ui() {}\n");
    let snap_ui_rs = det.probe_catalog_sync(1_700_000_000_500).unwrap();
    assert_eq!(snap_ui_rs.ui.status, VersionUpdateState::UpToDate);
    assert_eq!(snap_ui_rs.server.status, VersionUpdateState::UpdateAvailable);
    assert_eq!(
        snap_ui_rs.server.source_kind,
        Some(SourceUpdateKind::LocalDirty)
    );
    assert_eq!(
        snap_ui_rs.highest_tier,
        Some(UpdateInvasivenessTier::InvasiveServerRestart)
    );
    fs::remove_file(repo.join("clients/web/src/lib.rs")).unwrap();

    // (2) UI-only dirty CSS edit -> SeamlessUiReload ONLY (server stays UpToDate).
    write_file(&repo.join("clients/web/theme.css"), ":root { --a: 2; }\n");
    let snap_ui_css = det.probe_catalog_sync(1_700_000_001_000).unwrap();
    assert_eq!(snap_ui_css.server.status, VersionUpdateState::UpToDate);
    assert_eq!(snap_ui_css.ui.status, VersionUpdateState::UpdateAvailable);
    assert!(snap_ui_css.ui.css_only);
    assert_eq!(
        snap_ui_css.highest_tier,
        Some(UpdateInvasivenessTier::SeamlessUiReload)
    );
    assert!(det.probe().await.unwrap().is_none());

    // Non-CSS UI edit -> SeamlessUiReload with css_only == false, and probe_catalog preserves it
    // even when probe() returns None (no server update).
    write_file(&repo.join("clients/web/app.js"), "console.log(1);\n");
    let snap_ui_js = det.probe_catalog_sync(1_700_000_002_000).unwrap();
    assert_eq!(snap_ui_js.server.status, VersionUpdateState::UpToDate);
    assert_eq!(snap_ui_js.ui.status, VersionUpdateState::UpdateAvailable);
    assert!(!snap_ui_js.ui.css_only);
    assert_eq!(
        snap_ui_js.highest_tier,
        Some(UpdateInvasivenessTier::SeamlessUiReload)
    );
    assert!(det.probe().await.unwrap().is_none());
    let via_trait = det.probe_catalog(1_700_000_002_500).await.unwrap().unwrap();
    assert_eq!(
        via_trait.highest_tier,
        Some(UpdateInvasivenessTier::SeamlessUiReload)
    );

    // Option injection in remote/branch must fail closed before spawning git (P1-2 guard).
    let bad_remote = det.clone().with_remote("--upload-pack=evil", None);
    assert!(bad_remote.probe_catalog_sync(1_700_000_002_800).is_err());
    let bad_branch = det.clone().with_remote("origin", Some("--all".into()));
    assert!(bad_branch.probe_catalog_sync(1_700_000_002_900).is_err());

    // (3) Server Rust dirty edit -> InvasiveServerRestart (`LocalDirty`).
    write_file(&repo.join("imp/src/main.rs"), "fn main() { println!(\"hi\"); }\n");
    let snap_dirty_srv = det.probe_catalog_sync(1_700_000_003_000).unwrap();
    assert_eq!(snap_dirty_srv.server.status, VersionUpdateState::UpdateAvailable);
    assert_eq!(
        snap_dirty_srv.server.source_kind,
        Some(SourceUpdateKind::LocalDirty)
    );
    assert_eq!(
        snap_dirty_srv.highest_tier,
        Some(UpdateInvasivenessTier::InvasiveServerRestart)
    );
    assert!(det.probe().await.unwrap().is_some());

    // (4) New commit (`LocalAhead`) -> InvasiveServerRestart.
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "feat: next server commit"]);
    let sha2 = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(sha1, sha2);
    let snap_ahead = det.probe_catalog_sync(1_700_000_004_000).unwrap();
    assert_eq!(snap_ahead.server.status, VersionUpdateState::UpdateAvailable);
    assert_eq!(
        snap_ahead.server.source_kind,
        Some(SourceUpdateKind::LocalAhead)
    );
    assert_eq!(
        snap_ahead.server.invasiveness,
        UpdateInvasivenessTier::InvasiveServerRestart
    );
    assert_eq!(
        snap_ahead.highest_tier,
        Some(UpdateInvasivenessTier::InvasiveServerRestart)
    );
    assert!(snap_ahead
        .server
        .summary
        .as_deref()
        .unwrap_or("")
        .contains("feat: next server commit"));
    assert_eq!(snap_ahead.server.total_pending_count, Some(1));
    assert_eq!(snap_ahead.server.pending_changes.len(), 1);
    assert_eq!(
        snap_ahead.server.pending_changes[0].summary,
        "feat: next server commit"
    );

    // (5) Multi-commit delta (> 20 commits) caps pending_changes at 20 while keeping full count
    //     and grouped area_counts across all 25 commits, and unknown running SHA degrades cleanly.
    for i in 2..=25 {
        let (rel, msg) = match i % 4 {
            0 => ("packages/tasks/ui/index.ts", format!("tasks/ui: refine stage row {i}")),
            1 => ("packages/store/src/lib.rs", format!("store: tighten index check {i}")),
            2 => ("packages/flywheel/src/lib.rs", format!("flywheel: guard bridge {i}")),
            _ => ("packages/workbench/ui/app.ts", format!("ui: polish toolbar {i}")),
        };
        write_file(&repo.join(rel), &format!("// commit {i}\n"));
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", &msg]);
    }
    let snap_many = det.probe_catalog_sync(1_700_000_005_000).unwrap();
    assert_eq!(snap_many.server.total_pending_count, Some(25));
    assert_eq!(snap_many.server.pending_changes.len(), 20);
    assert_eq!(
        snap_many.server.pending_changes[0].summary,
        "store: tighten index check 25"
    );
    assert_eq!(snap_many.server.pending_changes[0].area, "Store");
    let area_sum: u32 = snap_many.server.area_counts.iter().map(|a| a.count).sum();
    assert_eq!(area_sum, 25);
    assert!(snap_many.validate().is_ok());

    let mut unknown_build = det.build_info.clone();
    unknown_build.git_sha = Some("deadbeefdeadbeef".into());
    let snap_unknown = SourceCheckoutDetector::new(repo.clone(), unknown_build)
        .probe_catalog_sync(1_700_000_006_000)
        .unwrap();
    assert_eq!(snap_unknown.server.status, VersionUpdateState::UpdateAvailable);
    assert!(snap_unknown.server.pending_changes.is_empty());
    assert_eq!(snap_unknown.server.total_pending_count, None);
    assert!(snap_unknown.server.area_counts.is_empty());
}

fn make_signed_manifest(
    seed_hex: &str,
    key_id: &str,
    server_version: &str,
    triple: &str,
    artifact_bytes: &[u8],
) -> (ReleaseManifest, String) {
    let mut targets = BTreeMap::new();
    targets.insert(
        triple.to_string(),
        ReleaseArtifactTarget {
            url: format!("https://releases.example.com/impromptu/v{server_version}/{triple}.tar.gz"),
            sha256: sha256_hex(artifact_bytes),
            bytes: artifact_bytes.len() as u64,
        },
    );
    let mut manifest = ReleaseManifest {
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        server_version: server_version.to_string(),
        min_compatible_schema: 1,
        targets,
        ui_bundle_version: Some(server_version.to_string()),
        ui_bundle_digest: Some("1122334455667788".into()),
        summary: Some("Security & hot-reload release".into()),
        release_url: Some(format!(
            "https://github.com/danielsuo/impromptu/releases/tag/v{server_version}"
        )),
        key_id: key_id.to_string(),
        signature: String::new(),
    };
    let pub_hex = sign_release_manifest(&mut manifest, seed_hex, key_id).expect("sign manifest");
    (manifest, pub_hex)
}

#[test]
fn release_artifact_detector_verifies_ed25519_and_fails_closed_on_attacks() {
    let seed_hex = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    let key_id = "release-key-2026";
    let triple = "x86_64-linux";
    let artifact_bytes = b"fake-tarball-payload-for-u2";
    let (manifest, pub_hex) =
        make_signed_manifest(seed_hex, key_id, "0.5.0", triple, artifact_bytes);

    let mut trusted_keys = BTreeMap::new();
    trusted_keys.insert(key_id.to_string(), pub_hex.clone());

    let running = BuildInfo {
        version: "0.4.2".into(),
        git_sha: None,
        dirty_sha256: None,
        schema_version: 1,
        ui_bundle_digest: Some("0000000000000000".into()),
    };

    let det = ReleaseArtifactDetector::with_options(
        "https://releases.example.com/impromptu/release-manifest.json",
        trusted_keys.clone(),
        running.clone(),
        triple,
        false,
    )
    .expect("construct detector");

    // 1. Valid signed manifest accepted + artifact SHA-256 verified.
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let snap = det
        .evaluate_manifest_bytes(&manifest_bytes, 1_700_000_010_000)
        .expect("valid signed manifest must pass");
    assert_eq!(snap.mode, UpdateSourceMode::ReleaseArtifact);
    assert_eq!(snap.server.status, VersionUpdateState::UpdateAvailable);
    assert_eq!(snap.server.available_version.as_deref(), Some("0.5.0"));
    assert_eq!(
        snap.server.source_kind,
        Some(SourceUpdateKind::ReleaseManifest)
    );
    assert_eq!(
        snap.highest_tier,
        Some(UpdateInvasivenessTier::InvasiveServerRestart)
    );
    assert_eq!(snap.ui.status, VersionUpdateState::UpdateAvailable);

    let tgt = &manifest.targets[triple];
    verify_release_artifact_bytes(artifact_bytes, &tgt.sha256, tgt.bytes)
        .expect("artifact sha256 matches");
    assert!(verify_release_artifact_bytes(b"corrupted", &tgt.sha256, tgt.bytes).is_err());

    // 2. Tampered payload rejected fail-closed.
    let mut tampered = manifest.clone();
    tampered.summary = Some("Injected evil summary".into());
    assert!(det.evaluate_manifest(&tampered, 1).is_err());

    // 3. Wrong signature rejected fail-closed.
    let mut bad_sig = manifest.clone();
    bad_sig.signature = "00".repeat(64);
    assert!(det.evaluate_manifest(&bad_sig, 1).is_err());

    // 4. Unsigned / empty signature rejected.
    let mut unsigned = manifest.clone();
    unsigned.signature.clear();
    assert!(det.evaluate_manifest(&unsigned, 1).is_err());

    // 5. Unknown key_id rejected.
    let (other_key_manifest, _) =
        make_signed_manifest(seed_hex, "untrusted-key", "0.5.0", triple, artifact_bytes);
    assert!(det.evaluate_manifest(&other_key_manifest, 1).is_err());

    // 6. Missing / invalid checksum rejected even if signed with trusted key.
    let mut missing_sha_manifest = manifest.clone();
    missing_sha_manifest.targets.get_mut(triple).unwrap().sha256 = "abc".into();
    sign_release_manifest(&mut missing_sha_manifest, seed_hex, key_id).unwrap();
    assert!(det.evaluate_manifest(&missing_sha_manifest, 1).is_err());

    // 7. Downgrade version rejected fail-closed even if validly signed!
    let (downgrade_manifest, _) =
        make_signed_manifest(seed_hex, key_id, "0.4.1", triple, artifact_bytes);
    let downgrade_err = det
        .evaluate_manifest(&downgrade_manifest, 1)
        .expect_err("downgrade must fail closed");
    assert!(downgrade_err.contains("downgrade"), "{downgrade_err}");

    // 8. Incompatible min_compatible_schema rejected fail-closed.
    let mut future_schema = manifest.clone();
    future_schema.min_compatible_schema = 99;
    sign_release_manifest(&mut future_schema, seed_hex, key_id).unwrap();
    assert!(det.evaluate_manifest(&future_schema, 1).is_err());

    // 9. Insecure http:// URL rejected in non-loopback mode.
    assert!(ReleaseArtifactDetector::new(
        "http://releases.example.com/manifest.json",
        trusted_keys,
        running,
    )
    .is_err());
}

#[test]
fn update_catalog_snapshot_is_deterministic_and_denies_unknown_fields() {
    let build = BuildInfo {
        version: "0.4.2".into(),
        git_sha: Some("abcdef123456".into()),
        dirty_sha256: None,
        schema_version: 2,
        ui_bundle_digest: Some("1111222233334444".into()),
    };
    let pkg_b = PackageUpdateCatalogEntry {
        name: "zeta".into(),
        enabled: true,
        version: Some("1.0.0".into()),
        available_version: Some("1.1.0".into()),
        status: VersionUpdateState::UpdateAvailable,
        reload_tier: UpdateInvasivenessTier::PackageSlotReload,
        summary: Some("Update zeta".into()),
    };
    let pkg_a = PackageUpdateCatalogEntry {
        name: "alpha".into(),
        enabled: true,
        version: Some("2.0.0".into()),
        available_version: None,
        status: VersionUpdateState::UpToDate,
        reload_tier: UpdateInvasivenessTier::PackageSlotReload,
        summary: None,
    };

    let make_snap = |pkgs: Vec<PackageUpdateCatalogEntry>| {
        let mut s = UpdateCatalogSnapshot {
            schema_version: UPDATE_CATALOG_SCHEMA_VERSION,
            checked_at_ms: 1_798_386_720_000,
            mode: UpdateSourceMode::SourceCheckout,
            read_only: false,
            build_info: build.clone(),
            highest_tier: None,
            active_run: None,
            ui: UiUpdateCatalogEntry::default(),
            server: ServerUpdateCatalogEntry {
                configured: true,
                status: VersionUpdateState::UpToDate,
                current_version: Some("0.4.2".into()),
                current_rev: Some("abcdef123456".into()),
                available_version: None,
                available_rev: None,
                source_kind: None,
                channel: "git".into(),
                summary: Some(format!(
                    "Token {}-1234567890abcdef in /opt/private/repo",
                    "sk-test"
                )),
                release_url: None,
                invasiveness: UpdateInvasivenessTier::InvasiveServerRestart,
                active_turns: 0,
                can_check: true,
                can_apply: true,
                disabled_reason: None,
                ..Default::default()
            },
            packages: pkgs,
        };
        s.normalize();
        s
    };

    let s1 = make_snap(vec![pkg_b.clone(), pkg_a.clone()]);
    let s2 = make_snap(vec![pkg_a, pkg_b]);
    assert_eq!(s1, s2);
    assert_eq!(
        s1.highest_tier,
        Some(UpdateInvasivenessTier::PackageSlotReload)
    );
    let sum = s1.server.summary.as_deref().unwrap();
    assert!(!sum.contains("1234567890abcdef") && !sum.contains("/opt/private"), "{sum}");

    let j1 = serde_json::to_string(&s1).unwrap();
    let j2 = serde_json::to_string(&s2).unwrap();
    assert_eq!(j1, j2);
    let round: UpdateCatalogSnapshot = serde_json::from_str(&j1).unwrap();
    assert_eq!(round, s1);

    // `deny_unknown_fields` rejects unexpected fields on snapshot and nested structs.
    let mut top_unknown: serde_json::Value = serde_json::from_str(&j1).unwrap();
    top_unknown["surprise"] = json!(true);
    assert!(serde_json::from_value::<UpdateCatalogSnapshot>(top_unknown).is_err());

    let mut ui_unknown: serde_json::Value = serde_json::from_str(&j1).unwrap();
    ui_unknown["ui"]["extra"] = json!(1);
    assert!(serde_json::from_value::<UpdateCatalogSnapshot>(ui_unknown).is_err());

    let mut srv_unknown: serde_json::Value = serde_json::from_str(&j1).unwrap();
    srv_unknown["server"]["extra"] = json!(1);
    assert!(serde_json::from_value::<UpdateCatalogSnapshot>(srv_unknown).is_err());

    let mut build_unknown: serde_json::Value = serde_json::from_str(&j1).unwrap();
    build_unknown["build_info"]["extra"] = json!(1);
    assert!(serde_json::from_value::<UpdateCatalogSnapshot>(build_unknown).is_err());
}

#[test]
fn store_node_sync_writes_system_update_status_idempotently() {
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let caller = Caller::new("agent:alice--worker-1");

    let mut snap = UpdateCatalogSnapshot {
        schema_version: UPDATE_CATALOG_SCHEMA_VERSION,
        checked_at_ms: 1_798_386_720_000,
        mode: UpdateSourceMode::SourceCheckout,
        read_only: false,
        build_info: BuildInfo {
            version: "0.4.2".into(),
            git_sha: Some("abcdef12".into()),
            dirty_sha256: None,
            schema_version: 1,
            ui_bundle_digest: None,
        },
        highest_tier: None,
        active_run: None,
        ui: UiUpdateCatalogEntry::default(),
        server: ServerUpdateCatalogEntry {
            configured: true,
            status: VersionUpdateState::UpToDate,
            current_version: Some("0.4.2".into()),
            current_rev: Some("abcdef12".into()),
            channel: "git".into(),
            can_check: true,
            can_apply: true,
            ..Default::default()
        },
        packages: Vec::new(),
    };

    assert!(read_update_catalog_from_store(&store).unwrap().is_none());

    // First write commits node version 1.
    let wrote1 = sync_update_catalog_to_store(&store, &caller, &snap).unwrap();
    assert!(wrote1);
    let seq1 = store.sync_meta().unwrap().head_seq;
    let node1 = store
        .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
        .unwrap()
        .expect("node exists");
    assert_eq!(node1.version, 1);
    assert_eq!(
        node1.tags,
        vec!["system".to_string(), SYSTEM_UPDATE_STATUS_TAG.to_string()]
    );

    // Identical second sync is a pure idempotent no-op (no commit, same seq and version).
    let wrote2 = sync_update_catalog_to_store(&store, &caller, &snap).unwrap();
    assert!(!wrote2);
    assert_eq!(store.sync_meta().unwrap().head_seq, seq1);
    assert_eq!(
        store
            .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
            .unwrap()
            .unwrap()
            .version,
        1
    );

    // Changing status writes version 2 cleanly and preserves existing node owner even when updated by another caller.
    let other_caller = Caller::new("agent:alice--worker-2");
    snap.server.status = VersionUpdateState::UpdateAvailable;
    snap.server.available_version = Some("0.4.3".into());
    snap.server.available_rev = Some("deadbeef".into());
    snap.server.source_kind = Some(SourceUpdateKind::RemoteBehind);
    let wrote3 = sync_update_catalog_to_store(&store, &other_caller, &snap).unwrap();
    assert!(wrote3);
    let round = read_update_catalog_from_store(&store).unwrap().unwrap();
    assert_eq!(
        round.highest_tier,
        Some(UpdateInvasivenessTier::InvasiveServerRestart)
    );
    let node2 = store
        .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
        .unwrap()
        .unwrap();
    assert_eq!(node2.version, 2);
    assert_eq!(node2.owner, "agent:alice--worker-1");
}

#[test]
fn detector_config_wires_and_validates_source_checkout_and_release_manifest() {
    use impromptu_services::auto_update::{build_detector, load_upgrade_config, DetectorConfig};

    let tmp = tempfile::tempdir().unwrap();
    let sc_cfg = tmp.path().join("source.toml");
    fs::write(
        &sc_cfg,
        "[upgrade]\nenabled = true\n[upgrade.detector]\nkind = \"source_checkout\"\nrepo = \"/tmp/repo\"\nremote = \"origin\"\nbranch = \"main\"\npoll_secs = 60\n",
    )
    .unwrap();
    let parsed_sc = load_upgrade_config(Some(&sc_cfg)).unwrap();
    assert!(matches!(
        parsed_sc.detector,
        Some(DetectorConfig::SourceCheckout { .. })
    ));
    let built_sc = build_detector(&parsed_sc).unwrap();
    assert_eq!(built_sc.channel(), "git");

    let bad_sc_cfg = tmp.path().join("bad_source.toml");
    fs::write(
        &bad_sc_cfg,
        "[upgrade]\nenabled = true\n[upgrade.detector]\nkind = \"source_checkout\"\nrepo = \"/tmp/repo\"\nremote = \"--upload-pack=evil\"\n",
    )
    .unwrap();
    assert!(load_upgrade_config(Some(&bad_sc_cfg)).is_err());

    let rm_cfg = tmp.path().join("release.toml");
    let pk = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    fs::write(
        &rm_cfg,
        format!(
            "[upgrade]\nenabled = true\n[upgrade.detector]\nkind = \"release_manifest\"\nmanifest_url = \"https://releases.example.com/manifest.json\"\npoll_secs = 120\n[upgrade.detector.trusted_keys]\nrelease-2026 = \"{pk}\"\n"
        ),
    )
    .unwrap();
    let parsed_rm = load_upgrade_config(Some(&rm_cfg)).unwrap();
    assert!(matches!(
        parsed_rm.detector,
        Some(DetectorConfig::ReleaseManifest { .. })
    ));
    let built_rm = build_detector(&parsed_rm).unwrap();
    assert_eq!(built_rm.channel(), "release");

    // Insecure http:// or missing trusted_keys fails closed in config validation.
    let bad_rm_cfg = tmp.path().join("bad_release.toml");
    fs::write(
        &bad_rm_cfg,
        "[upgrade]\nenabled = true\n[upgrade.detector]\nkind = \"release_manifest\"\nmanifest_url = \"http://releases.example.com/manifest.json\"\n",
    )
    .unwrap();
    assert!(load_upgrade_config(Some(&bad_rm_cfg)).is_err());
}

#[test]
fn pending_change_delta_normalizes_scrubs_classifies_and_projects_through_probe() {
    use impromptu_services::auto_update::{
        build_catalog_snapshot_from_probe, build_pending_change_delta,
        candidate_metadata_from_status, classify_change_area, parse_git_change_log,
        summarize_server_update, CatalogProbeInput, PendingChangeAreaCount, PendingUpdateChange,
        UpdateCandidate, UpdateStatus, UpgradeConfig, MAX_PENDING_CHANGES,
    };

    // Path classification ignores generated dist/ when non-dist paths exist.
    assert_eq!(
        classify_change_area(
            &["packages/tasks/ui/index.ts", "clients/web/dist/a.js", "clients/web/dist/b.js"],
            "misc tweak"
        ),
        "Tasks"
    );
    assert_eq!(
        classify_change_area(&["packages/swarm/ui/brief.ts"], "refresh card"),
        "Brief"
    );
    assert_eq!(
        classify_change_area(&["packages/cos/src/lib.rs"], "add guard"),
        "CoS"
    );
    assert_eq!(
        classify_change_area(&["clients/mobile/ios/App.swift"], "bump icon"),
        "Mobile"
    );
    assert_eq!(
        classify_change_area(&["clients/mobile/push-relay/src/apns.rs"], "rotate jwt"),
        "Server"
    );
    assert_eq!(
        classify_change_area(&["specs/overview.md", "README.md"], "document flow"),
        "Docs"
    );
    assert_eq!(
        classify_change_area(&[], "flywheel: forward scope policy"),
        "Flywheel"
    );
    assert_eq!(
        classify_change_area(&[], "impromptu(ui): tighten spacing"),
        "UI"
    );
    assert_eq!(classify_change_area(&[], "completely opaque change"), "Other");

    // 25 unique entries + 1 duplicate + 1 invalid path ID + secret/path scrubbing.
    let mut raw = Vec::new();
    for i in (1..=25).rev() {
        let area = if i > 15 {
            "UI"
        } else if i > 8 {
            "Store"
        } else if i > 3 {
            "Brief"
        } else {
            "Flywheel"
        };
        let summary = if i == 25 {
            format!("ui: fix {}-1234567890abcdef in /opt/private/repo", "sk-test")
        } else {
            format!("change {i}")
        };
        raw.push(PendingUpdateChange {
            id: format!("rev/{i}"),
            summary,
            area: area.into(),
        });
    }
    raw.push(PendingUpdateChange {
        id: "rev/25".into(),
        summary: "duplicate ignored".into(),
        area: "UI".into(),
    });
    raw.push(PendingUpdateChange {
        id: "/etc/passwd".into(),
        summary: "bad id dropped".into(),
        area: "UI".into(),
    });

    let delta = build_pending_change_delta(raw, None);
    assert_eq!(delta.pending_changes.len(), MAX_PENDING_CHANGES);
    assert_eq!(delta.total_pending_count, Some(25));
    assert_eq!(delta.pending_changes[0].id, "rev/25");
    assert!(!delta.pending_changes[0].summary.contains("1234567890abcdef"));
    assert!(!delta.pending_changes[0].summary.contains("/opt/private"));
    assert_eq!(
        delta.area_counts,
        vec![
            PendingChangeAreaCount { area: "UI".into(), count: 10 },
            PendingChangeAreaCount { area: "Store".into(), count: 7 },
            PendingChangeAreaCount { area: "Brief".into(), count: 5 },
            PendingChangeAreaCount { area: "Flywheel".into(), count: 3 },
        ]
    );

    // Zero count without entries collapses to None (never "0 changes").
    let empty = build_pending_change_delta(Vec::new(), Some(0));
    assert_eq!(empty.total_pending_count, None);
    assert!(empty.area_counts.is_empty());

    // UpdateStatus -> summarize_server_update & UpdateCandidate -> UpdateCatalogSnapshot.
    let st = UpdateStatus {
        available: true,
        status: "available".into(),
        current: Some("0.4.2".into()),
        latest: Some("0.4.27".into()),
        current_rev: Some("rev/0".into()),
        available_rev: Some("rev/25".into()),
        summary: Some("rev/25: latest".into()),
        pending_changes: delta.pending_changes.clone(),
        total_pending_count: delta.total_pending_count,
        area_counts: delta.area_counts.clone(),
        channel: "head".into(),
        can_apply: true,
        ..Default::default()
    };
    let projected = summarize_server_update(&st, true);
    assert_eq!(projected.current_rev.as_deref(), Some("rev/0"));
    assert_eq!(projected.available_rev.as_deref(), Some("rev/25"));
    assert_eq!(projected.total_pending_count, Some(25));
    assert_eq!(projected.pending_changes.len(), 20);
    assert_eq!(projected.area_counts, delta.area_counts);

    let mut up_to_date = st.clone();
    up_to_date.available = false;
    up_to_date.status = "up_to_date".into();
    let cleared = summarize_server_update(&up_to_date, true);
    assert!(cleared.pending_changes.is_empty());
    assert_eq!(cleared.total_pending_count, None);
    assert!(cleared.area_counts.is_empty());

    let cand = UpdateCandidate {
        source: "head".into(),
        current_rev: st.current.clone(),
        target_rev: "0.4.27".into(),
        summary: st.summary.clone(),
        metadata: candidate_metadata_from_status(&st),
    };
    let cfg = UpgradeConfig { enabled: true, ..Default::default() };
    let mut snap = build_catalog_snapshot_from_probe(
        &cfg,
        CatalogProbeInput {
            detector_channel: Some("head"),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo::current(1, None),
            packages: Vec::new(),
            checked_at_ms: 1_700_000_000_000,
            read_only: false,
        },
    );
    assert_eq!(snap.server.current_version.as_deref(), Some("0.4.2"));
    assert_eq!(snap.server.available_version.as_deref(), Some("0.4.27"));
    assert_eq!(snap.server.current_rev.as_deref(), Some("rev/0"));
    assert_eq!(snap.server.available_rev.as_deref(), Some("rev/25"));
    assert_eq!(snap.server.total_pending_count, Some(25));
    assert_eq!(snap.server.pending_changes.len(), 20);
    assert_eq!(snap.server.area_counts, delta.area_counts);
    assert!(snap.validate().is_ok());

    // deny_unknown_fields and validation bounds on nested delta structs.
    let mut wire = serde_json::to_value(&snap).unwrap();
    wire["server"]["pending_changes"][0]["extra"] = json!(1);
    assert!(serde_json::from_value::<UpdateCatalogSnapshot>(wire).is_err());

    snap.server.total_pending_count = Some(5);
    assert!(snap.validate().is_err());
    snap.server.status = VersionUpdateState::UpToDate;
    snap.normalize();
    assert!(snap.server.pending_changes.is_empty());
    assert_eq!(snap.server.total_pending_count, None);

    // Git log parser handles record/unit separators and empty-file commits.
    let parsed_git = parse_git_change_log(
        "\x1eabc1234\x1fPolish header\n\nclients/web/components/button.ts\n\x1edef5678\x1fstore: empty commit\n",
    );
    assert_eq!(parsed_git.len(), 2);
    assert_eq!(parsed_git[0].id, "abc1234");
    assert_eq!(parsed_git[0].area, "UI");
    assert_eq!(parsed_git[1].id, "def5678");
    assert_eq!(parsed_git[1].area, "Store");
}

#[tokio::test]
async fn command_detector_forwards_normalized_pending_delta_metadata() {
    use impromptu_services::auto_update::{
        build_catalog_snapshot_from_probe, CatalogProbeInput, CommandDetector, UpgradeConfig,
    };

    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("check.sh");
    let secret = format!("{}-9999999999abcdef", "sk-test");
    let payload = json!({
        "available": true,
        "current": "0.5.0",
        "latest": "0.5.3",
        "current_rev": "rev/100",
        "available_rev": "rev/103",
        "summary": "rev/103: latest",
        "channel": "head",
        "total_pending_count": 3,
        "pending_changes": [
            { "id": "rev/103", "summary": format!("ui: hide {secret}"), "area": "UI" },
            { "id": "rev/102", "summary": "store: compact log", "area": "Store" },
            { "id": "rev/101", "summary": "brief: tighten row", "area": "Brief" }
        ]
    });
    fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{payload}'\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let det = CommandDetector { argv: vec![script.display().to_string()] };
    let cand = det.probe().await.unwrap().expect("candidate");
    let cfg = UpgradeConfig { enabled: true, ..Default::default() };
    let snap = build_catalog_snapshot_from_probe(
        &cfg,
        CatalogProbeInput {
            detector_channel: Some("head"),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo::current(1, None),
            packages: Vec::new(),
            checked_at_ms: 1_700_000_000_000,
            read_only: false,
        },
    );
    assert_eq!(snap.server.current_rev.as_deref(), Some("rev/100"));
    assert_eq!(snap.server.available_rev.as_deref(), Some("rev/103"));
    assert_eq!(snap.server.total_pending_count, Some(3));
    assert_eq!(snap.server.pending_changes.len(), 3);
    assert!(!snap.server.pending_changes[0].summary.contains("9999999999abcdef"));
    assert_eq!(snap.server.area_counts.len(), 3);
}
