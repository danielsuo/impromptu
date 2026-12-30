//! Cloud C5 integration tests (`specs/cloud.md` §9, `T-CLOUD-02`, `T-CLOUD-12`,
//! `INV-CLOUD-02`, `INV-CLOUD-03`, `INV-CLOUD-12`).
//!
//! Covers:
//! - `allow_source_build = false` -> `E_SOURCE_BUILD_DISABLED` and cloud `retain_slots <= 3` bounds
//! - Streaming Ed25519 `SHA256SUMS.sig` + SHA-256 verification, two-pass `tar.gz` audit,
//!   and 4 sequential upgrades (`v1 -> v2 -> v3 -> v4`) leaving strictly `["v2", "v3", "v4"]`
//! - Live triad upgrade to `v4`, then poisoned `v5` failing post-swap soak and auto-rolling
//!   back to `v4` (`slots/lkg`) with `.failed` quarantine and `InboxNode` escalation
//! - Additive `N <-> N+1` PostgreSQL migration with verified pre-migrate `pg_dump` backup
//!   before DDL, rollback to binary `N` with zero dropped columns / lost rows, and
//!   `min_reader_schema_version = 99` -> `E_SCHEMA_TOO_NEW` fail-closed
//! - `system:cloud_health` projection, `America/Los_Angeles` monthly egress meter, GCP 1 GiB
//!   egress conserve guard, and 30-day dismissible free-tier expiry notice
//! - Cloud target SSRF IP allowlist, strict `PairExchangeReq` wire shape, `instance_id` mismatch
//!   guard, and `dispatch_cloud_state_op` password-in-URI rejection

use agent_test_common as common;
use agent_test_common::http::{LoopbackServer, Resp};
use async_trait::async_trait;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu::host_commands::dispatch_cloud_state_op;
use impromptu::supervise::{
    apply_pg_migrations_with_backup, complete_update_journal, connect_supervise_http_store,
    detect_postgres_pre_migrate_backup, extract_release_tar_gz_streaming, is_slot_quarantined,
    list_installed_slots, load_layout_upgrade_config, promote_slot_with_wal, prune_retired_slots,
    read_slot_symlink,
    resolve_candidate_source_for_config, run_standalone_self_update, send_supervise_request,
    stage_candidate_into_slot, CandidateSource, CandidateSourceInput, PgMigrateWithBackupRequest,
    SelfUpdateOpts, SuperviseLayout, SuperviseRequest,
};
use impromptu_postgres_store::driver::{
    PgDriver, PgError, PgIsolation, PgListener, PgRow, PgTx, PgValue,
};
use impromptu_postgres_store::schema::{
    apply_additive_migrations, build_migrations, check_min_reader_schema_version,
    read_applied_migration_versions, read_min_reader_schema_version, run_migrations,
    validate_additive_migration, validate_expand_only_statement, E_SCHEMA_TOO_NEW,
    META_MIN_READER_SCHEMA_VERSION, POSTGRES_SCHEMA_VERSION,
};
use impromptu_postgres_store::{
    BackupOptions, Migration, PostgresBackend, PostgresConfig, E_SECRET_IN_ARGV,
};
use impromptu_services::auto_update::{
    collect_cloud_health, connect_cloud_target_with_options, current_release_archive_triple,
    ed25519_public_key_from_seed, ed25519_sign_seed, encode_ed25519_spki_pem,
    evaluate_egress_guard, is_allowed_cloud_target_ip, load_upgrade_config,
    read_cloud_health_from_store, release_archive_filename, sample_egress_meter,
    sync_cloud_health_to_store, update_cloud_prefs, write_egress_meter, CloudHealthCollectOpts,
    CloudTargetConnectRequest, EgressSample, EgressState, EgressTrafficClass,
    CLOUD_EGRESS_WARNING_TAG, CLOUD_FREE_TIER_EXPIRY_TAG, E_EGRESS_CONSERVE_PAUSED,
    E_SOURCE_BUILD_DISABLED, GCP_FREE_TIER_EGRESS_CAP_BYTES, SYSTEM_CLOUD_HEALTH_NODE_ID,
};
use impromptu_store::{Caller, MemoryBackend, NodeQuery, Store};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::TcpListener;

const MIB: u64 = 1024 * 1024;

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    set_mode(path, 0o755);
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn make_layout(root: &Path, cfg_path: Option<PathBuf>) -> SuperviseLayout {
    let cfg_dir = root.join("config");
    let state_dir = root.join("state");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    fs::create_dir_all(&state_dir).expect("mkdir state");
    let store_path = state_dir.join("store.db");
    SuperviseLayout::from_dirs(cfg_dir, cfg_path, state_dir, store_path, "127.0.0.1".into(), 0)
}

struct TarEntry<'a> {
    name: &'a str,
    mode: u32,
    typeflag: u8,
    linkname: &'a str,
    data: &'a [u8],
}

fn write_octal(dst: &mut [u8], val: u64) {
    let width = dst.len() - 1;
    let s = format!("{val:0width$o}");
    dst[..width].copy_from_slice(s.as_bytes());
    dst[width] = 0;
}

fn build_tar_gz(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut tar = Vec::new();
    for entry in entries {
        let mut hdr = [0u8; 512];
        let name_bytes = entry.name.as_bytes();
        assert!(name_bytes.len() <= 100, "tar name too long: {}", entry.name);
        hdr[..name_bytes.len()].copy_from_slice(name_bytes);
        write_octal(&mut hdr[100..108], u64::from(entry.mode));
        write_octal(&mut hdr[108..116], 0);
        write_octal(&mut hdr[116..124], 0);
        let size = if entry.typeflag == b'0' {
            entry.data.len() as u64
        } else {
            0
        };
        write_octal(&mut hdr[124..136], size);
        write_octal(&mut hdr[136..148], 1_798_313_400);
        hdr[148..156].fill(b' ');
        hdr[156] = entry.typeflag;
        let link_bytes = entry.linkname.as_bytes();
        hdr[157..157 + link_bytes.len()].copy_from_slice(link_bytes);
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
        let chk = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk.as_bytes());
        tar.extend_from_slice(&hdr);
        if entry.typeflag == b'0' {
            tar.extend_from_slice(entry.data);
            let rem = entry.data.len() % 512;
            if rem != 0 {
                tar.resize(tar.len() + (512 - rem), 0);
            }
        }
    }
    tar.extend_from_slice(&[0u8; 1024]);
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&tar).expect("gz write");
    enc.finish().expect("gz finish")
}

/// Minimal loopback binary asset server for testing `download_and_verify_release_archive`
/// (`agent_test_common::http::Resp` only carries UTF-8 `String` bodies, whereas `SHA256SUMS.sig`
/// and `.tar.gz` are raw binary bytes).
async fn start_binary_release_server(
    assets: Arc<Mutex<HashMap<String, Vec<u8>>>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let assets = Arc::clone(&assets);
            tokio::spawn(async move {
                let mut reader = TokioBufReader::new(&mut stream);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let found = assets.lock().expect("lock").get(path).cloned();
                match found {
                    Some(body) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                    }
                    None => {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn t_cloud_02_source_build_disabled_hard_rejects_repo_and_config_bounds() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config/config.toml");
    let layout = make_layout(tmp.path(), Some(cfg_path.clone()));
    let pubkey_path = tmp.path().join("config/release-signing-key.pub");
    fs::write(&pubkey_path, "placeholder").expect("write key");

    fs::write(
        &cfg_path,
        format!(
            "[upgrade]\n\
             mode = \"release_artifact\"\n\
             allow_source_build = false\n\
             retain_slots = 3\n\
             max_staging_disk_mb = 300\n\
             pre_migrate_backup = true\n\
             signing_pubkey_path = {:?}\n",
            pubkey_path.to_str().unwrap()
        ),
    )
    .expect("write config");

    let cfg = load_upgrade_config(Some(&cfg_path)).expect("load valid cloud upgrade config");
    assert!(!cfg.allow_source_build);
    assert_eq!(cfg.retain_slots, 3);
    assert!(cfg.pre_migrate_backup);

    // retain_slots > 3 must fail closed in cloud release-binary profile.
    let bad_cfg = tmp.path().join("bad-retain.toml");
    fs::write(
        &bad_cfg,
        "[upgrade]\nallow_source_build = false\nretain_slots = 4\n",
    )
    .expect("write bad cfg");
    let bad_err = load_upgrade_config(Some(&bad_cfg)).expect_err("retain_slots=4 must fail");
    assert!(bad_err.contains("retain_slots"), "unexpected: {bad_err}");

    // resolve_candidate_source_for_config rejects --repo with E_SOURCE_BUILD_DISABLED.
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("mkdir repo");
    let res_err = resolve_candidate_source_for_config(
        &cfg,
        CandidateSourceInput {
            repo_dir: Some(repo_dir.clone()),
            ..Default::default()
        },
    )
    .expect_err("repo must be rejected");
    assert!(res_err.contains(E_SOURCE_BUILD_DISABLED), "got: {res_err}");

    // --repo alongside --bin is still rejected rather than silently ignored.
    let both_err = resolve_candidate_source_for_config(
        &cfg,
        CandidateSourceInput {
            bin_path: Some(tmp.path().join("imp-bin")),
            repo_dir: Some(repo_dir.clone()),
            ..Default::default()
        },
    )
    .expect_err("repo alongside bin must be rejected");
    assert!(both_err.contains(E_SOURCE_BUILD_DISABLED), "got: {both_err}");

    // load_layout_upgrade_config fails closed on broken symlink and directory (not NotFound).
    let broken_link = tmp.path().join("broken-config.toml");
    std::os::unix::fs::symlink(tmp.path().join("does-not-exist.toml"), &broken_link).unwrap();
    let broken_layout = make_layout(tmp.path(), Some(broken_link));
    assert!(load_layout_upgrade_config(&broken_layout).is_err());
    let dir_layout = make_layout(tmp.path(), Some(repo_dir.clone()));
    assert!(load_layout_upgrade_config(&dir_layout).is_err());

    // stage_candidate_into_slot rejects SourceBuild without running build_cmd.
    let marker = tmp.path().join("build-ran");
    let src = CandidateSource::SourceBuild {
        repo_dir: repo_dir.clone(),
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("touch {}", marker.display()),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: None,
    };
    let stage_err = stage_candidate_into_slot(
        &layout,
        "run-src-1",
        "slot-src-1",
        &src,
        Duration::from_secs(10),
        None,
    )
    .await
    .expect_err("stage SourceBuild must fail");
    assert!(stage_err.contains(E_SOURCE_BUILD_DISABLED), "got: {stage_err}");
    assert!(!marker.exists(), "source build command must never execute");

    // run_standalone_self_update rejects SourceBuild before bootstrapping/building.
    let upd_err = run_standalone_self_update(&layout, SelfUpdateOpts::new(src), false, None)
        .await
        .expect_err("standalone SourceBuild must fail");
    assert!(upd_err.contains(E_SOURCE_BUILD_DISABLED), "got: {upd_err}");
    assert!(!marker.exists());

    // CLI `imp --config <cfg> upgrade {stage,apply} --repo <dir>` rejects with E_SOURCE_BUILD_DISABLED.
    let imp_bin = common::find_imp_binary();
    for sub in ["stage", "apply"] {
        let out = Command::new(&imp_bin)
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", tmp.path().join("xdg_cfg"))
            .env("XDG_STATE_HOME", tmp.path().join("xdg_state"))
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "upgrade",
                sub,
                "--data-dir",
                layout.state_dir.to_str().unwrap(),
                "--repo",
                repo_dir.to_str().unwrap(),
                "--json",
            ])
            .output()
            .expect("run imp upgrade");
        assert!(!out.status.success(), "upgrade {sub} --repo must fail");
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains(E_SOURCE_BUILD_DISABLED),
            "upgrade {sub} missing {E_SOURCE_BUILD_DISABLED}: {combined}"
        );
    }
}

#[tokio::test]
async fn t_cloud_12_streaming_ed25519_release_artifact_and_four_sequential_upgrades_retain_3_slots() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = make_layout(tmp.path(), None);
    let seed = [0x42u8; 32];
    let pub_key = ed25519_public_key_from_seed(&seed);
    let pubkey_path = tmp.path().join("config/release-signing-key.pub");
    fs::write(&pubkey_path, encode_ed25519_spki_pem(&pub_key)).expect("write pem");
    set_mode(&pubkey_path, 0o600);

    let triple = current_release_archive_triple().expect("triple");
    let assets: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let (base_url, server_task) = start_binary_release_server(Arc::clone(&assets)).await;

    let publish_release = |tag: &str, body: &[u8], tamper_sig: bool, tamper_tgz: bool| {
        let archive_name = release_archive_filename(tag, triple).expect("archive name");
        let pkg = archive_name.strip_suffix(".tar.gz").unwrap();
        let bin_name = format!("{pkg}/bin/imp");
        let ui_name = format!("{pkg}/ui/index.html");
        let mut tgz = build_tar_gz(&[
            TarEntry {
                name: &bin_name,
                mode: 0o755,
                typeflag: b'0',
                linkname: "",
                data: body,
            },
            TarEntry {
                name: &ui_name,
                mode: 0o644,
                typeflag: b'0',
                linkname: "",
                data: b"<!doctype html><title>imp</title>",
            },
        ]);
        let digest = sha256_hex(&tgz);
        let sums = format!("{digest}  {archive_name}\n").into_bytes();
        let mut sig = ed25519_sign_seed(&seed, &sums);
        if tamper_sig {
            sig[0] ^= 0x01;
        }
        if tamper_tgz {
            let last = tgz.len() - 1;
            tgz[last] ^= 0xff;
        }
        let mut map = assets.lock().expect("lock");
        map.insert(format!("/download/{tag}/SHA256SUMS"), sums);
        map.insert(format!("/download/{tag}/SHA256SUMS.sig"), sig.to_vec());
        map.insert(format!("/download/{tag}/{archive_name}"), tgz);
    };

    // (a) Tampered Ed25519 signature fails closed and cleans up staging dir.
    publish_release("v0.9.0", b"#!/bin/sh\necho bad-sig\n", true, false);
    let sig_err = stage_candidate_into_slot(
        &layout,
        "run-badsig",
        "v0-badsig",
        &CandidateSource::ReleaseArtifact {
            release_base_url: base_url.clone(),
            tag: "v0.9.0".into(),
            target_triple: Some(triple.into()),
            signing_pubkey_path: pubkey_path.clone(),
            max_staging_disk_mb: Some(16),
            allow_loopback_http: true,
        },
        Duration::from_secs(10),
        None,
    )
    .await
    .expect_err("tampered sig must fail");
    assert!(
        sig_err.to_ascii_lowercase().contains("ed25519")
            || sig_err.to_ascii_lowercase().contains("signature"),
        "got: {sig_err}"
    );
    assert!(list_installed_slots(&layout).expect("slots").is_empty());

    // (b) Tampered tarball byte fails streaming SHA-256 verification.
    publish_release("v0.9.1", b"#!/bin/sh\necho bad-sha\n", false, true);
    let sha_err = stage_candidate_into_slot(
        &layout,
        "run-badsha",
        "v0-badsha",
        &CandidateSource::ReleaseArtifact {
            release_base_url: base_url.clone(),
            tag: "v0.9.1".into(),
            target_triple: Some(triple.into()),
            signing_pubkey_path: pubkey_path.clone(),
            max_staging_disk_mb: Some(16),
            allow_loopback_http: true,
        },
        Duration::from_secs(10),
        None,
    )
    .await
    .expect_err("tampered tarball must fail");
    assert!(sha_err.to_ascii_lowercase().contains("sha"), "got: {sha_err}");

    // (c) Plain HTTP refused when allow_loopback_http == false.
    let http_err = stage_candidate_into_slot(
        &layout,
        "run-http",
        "v0-http",
        &CandidateSource::ReleaseArtifact {
            release_base_url: base_url.clone(),
            tag: "v0.9.1".into(),
            target_triple: Some(triple.into()),
            signing_pubkey_path: pubkey_path.clone(),
            max_staging_disk_mb: Some(16),
            allow_loopback_http: false,
        },
        Duration::from_secs(10),
        None,
    )
    .await
    .expect_err("http must be refused without allow_loopback_http");
    assert!(http_err.to_ascii_lowercase().contains("https"), "got: {http_err}");

    // (d) Two-pass tar.gz audit rejects traversal, symlink, setuid, and over-budget with 0 writes.
    let pkg = "imp-v0.9.2-x86_64-unknown-linux-gnu";
    let bad_archives = [
        (
            "traversal",
            build_tar_gz(&[
                TarEntry {
                    name: &format!("{pkg}/bin/imp"),
                    mode: 0o755,
                    typeflag: b'0',
                    linkname: "",
                    data: b"#!/bin/sh\n",
                },
                TarEntry {
                    name: &format!("{pkg}/ui/../../escape"),
                    mode: 0o644,
                    typeflag: b'0',
                    linkname: "",
                    data: b"x",
                },
            ]),
            1024 * 1024,
        ),
        (
            "symlink",
            build_tar_gz(&[
                TarEntry {
                    name: &format!("{pkg}/bin/imp"),
                    mode: 0o755,
                    typeflag: b'0',
                    linkname: "",
                    data: b"#!/bin/sh\n",
                },
                TarEntry {
                    name: &format!("{pkg}/ui/link"),
                    mode: 0o777,
                    typeflag: b'2',
                    linkname: "/etc/passwd",
                    data: b"",
                },
            ]),
            1024 * 1024,
        ),
        (
            "setuid",
            build_tar_gz(&[TarEntry {
                name: &format!("{pkg}/bin/imp"),
                mode: 0o4755,
                typeflag: b'0',
                linkname: "",
                data: b"#!/bin/sh\n",
            }]),
            1024 * 1024,
        ),
        (
            "budget",
            build_tar_gz(&[TarEntry {
                name: &format!("{pkg}/bin/imp"),
                mode: 0o755,
                typeflag: b'0',
                linkname: "",
                data: &[b'a'; 256],
            }]),
            128,
        ),
    ];
    for (label, bytes, max_bytes) in bad_archives {
        let tgz_path = tmp.path().join(format!("{label}.tar.gz"));
        let dst = tmp.path().join(format!("extract-{label}"));
        fs::create_dir_all(&dst).expect("mkdir dst");
        fs::write(&tgz_path, bytes).expect("write tgz");
        assert!(
            extract_release_tar_gz_streaming(&tgz_path, pkg, &dst, max_bytes).is_err(),
            "expected {label} archive to fail"
        );
        assert_eq!(
            fs::read_dir(&dst).expect("readdir").count(),
            0,
            "pass 1 must write zero files for {label}"
        );
    }

    // (e) 4 sequential signed upgrades v1 -> v2 -> v3 -> v4 with retain_slots = 3.
    for (slot, tag) in [
        ("v1", "v1.0.0"),
        ("v2", "v2.0.0"),
        ("v3", "v3.0.0"),
        ("v4", "v4.0.0"),
    ] {
        let script = format!("#!/bin/sh\necho 'imp {tag}'\n");
        publish_release(tag, script.as_bytes(), false, false);
        let (staging_dir, _manifest) = stage_candidate_into_slot(
            &layout,
            &format!("run-{slot}"),
            slot,
            &CandidateSource::ReleaseArtifact {
                release_base_url: base_url.clone(),
                tag: tag.into(),
                target_triple: Some(triple.into()),
                signing_pubkey_path: pubkey_path.clone(),
                max_staging_disk_mb: Some(16),
                allow_loopback_http: true,
            },
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("stage {slot} failed: {e}"));
        promote_slot_with_wal(&layout, &format!("run-{slot}"), &staging_dir, slot)
            .unwrap_or_else(|e| panic!("promote {slot} failed: {e}"));
        complete_update_journal(&layout).expect("complete journal");
        prune_retired_slots(&layout, 3).expect("prune retain_slots=3");
        assert!(
            list_installed_slots(&layout).expect("slots").len() <= 3,
            "retain_slots=3 violated after {slot}"
        );
    }

    let mut installed = list_installed_slots(&layout).expect("installed slots");
    installed.sort();
    assert_eq!(installed, vec!["v2", "v3", "v4"]);
    assert!(!layout.slots_dir.join("v1").exists(), "v1 must be pruned");
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v4"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v3"));
    assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v2"));
    let v4_mode = fs::metadata(layout.slots_dir.join("v4/bin/imp"))
        .expect("v4 bin")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(v4_mode, 0o755);
    assert!(layout.slots_dir.join("v4/ui/index.html").is_file());

    server_task.abort();
}

#[tokio::test]
async fn t_cloud_12_live_triad_v4_to_poisoned_v5_failed_soak_auto_rolls_back_to_v4_lkg() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_home = tmp.path().join("xdg_config");
    let state_home = tmp.path().join("xdg_state");
    let data_dir = tmp.path().join("c5_triad_data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(cfg_home.join("impromptu")).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    fs::write(
        cfg_home.join("impromptu/config.toml"),
        "[upgrade]\nallow_source_build = false\nretain_slots = 3\n",
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let stderr_log = tmp.path().join("c5_triad.stderr.log");
    let stderr_file = fs::File::create(&stderr_log).unwrap();

    let mut cmd = Command::new(&imp_bin);
    cmd.env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "--output-format",
            "jsonl",
            "up",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--port",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file));
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
    ] {
        cmd.env_remove(key);
    }

    let mut child = cmd.spawn().expect("spawn imp up");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                let _ = tx.send(v);
            }
        }
    });

    let ready = loop {
        match rx.recv_timeout(Duration::from_secs(45)) {
            Ok(v) if v["event"] == "triad_ready" => break v,
            Ok(_) => continue,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "imp up failed: {e}; stderr={}",
                    fs::read_to_string(&stderr_log).unwrap_or_else(|_| String::new())
                );
            }
        }
    };
    let sock_path = PathBuf::from(ready["supervise_sock"].as_str().unwrap());

    // Promote healthy `v4` wrapper so `v4` becomes `slots/current` (and `slots/lkg` on `v5` attempt).
    let v4_bin = tmp.path().join("imp-v4");
    write_exec(&v4_bin, &format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", imp_bin.display()));
    let v4_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            v4_bin.to_str().unwrap(),
            "--slot",
            "v4",
            "--soak-secs",
            "1",
            "--json",
        ])
        .output()
        .expect("apply v4");
    assert!(
        v4_out.status.success(),
        "v4 apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&v4_out.stdout),
        String::from_utf8_lossy(&v4_out.stderr)
    );
    assert_eq!(
        read_slot_symlink(&data_dir.join("slots/current")).unwrap().as_deref(),
        Some("v4")
    );

    // Poisoned `v5`: passes `--version` / `store` canary, crashes `ui` during post-swap soak.
    let v5_bin = tmp.path().join("imp-v5-poison");
    write_exec(
        &v5_bin,
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"ui\" ]; then\n    echo 'v5 soak crash' >&2\n    exit 42\n  fi\ndone\nexec \"{}\" \"$@\"\n",
            imp_bin.display()
        ),
    );
    let v5_out = Command::new(&imp_bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            v5_bin.to_str().unwrap(),
            "--slot",
            "v5",
            "--soak-secs",
            "2",
            "--json",
        ])
        .output()
        .expect("apply v5");
    assert!(!v5_out.status.success(), "poisoned v5 must fail & roll back");
    let resp: Value = serde_json::from_slice(&v5_out.stdout).expect("parse rollback json");
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["active_slot"], "v4");
    assert_eq!(resp["update_outcome"]["outcome"], "rolled_back");
    assert_eq!(resp["update_outcome"]["failed_slot"], "v5");
    assert_eq!(resp["update_outcome"]["restored_slot"], "v4");

    let layout = SuperviseLayout::from_dirs(
        cfg_home.join("impromptu"),
        None,
        data_dir.clone(),
        data_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v4"));
    assert!(is_slot_quarantined(&layout, "v5"));
    assert!(
        list_installed_slots(&layout).expect("slots").len() <= 3,
        "retain_slots <= 3 must hold after rollback"
    );

    let post_status = send_supervise_request(&sock_path, &SuperviseRequest::Status)
        .await
        .expect("post status");
    assert_eq!(post_status.ready, Some(true));
    let store_url = post_status.store_url.as_deref().expect("store_url");
    let store = connect_supervise_http_store(&layout, store_url)
        .await
        .expect("connect store");
    let inbox = store
        .node_query(NodeQuery {
            any_tags: vec!["attention:update_rolled_back".to_string()],
            ..Default::default()
        })
        .expect("query inbox");
    assert!(!inbox.is_empty(), "expected rollback InboxNode");

    let _ = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await;
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------------------
// Hermetic in-memory `PgDriver` for additive migration + pre-migrate backup
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MemPgState {
    migrations: BTreeMap<u64, String>,
    meta: BTreeMap<(String, String), String>,
    node_columns: BTreeSet<String>,
    node_rows: BTreeMap<String, String>,
    ddl_log: Vec<String>,
    v2_saw_backup_marker: bool,
}

struct MemSchemaPgDriver {
    state: Arc<Mutex<MemPgState>>,
    backup_marker: PathBuf,
}

impl MemSchemaPgDriver {
    fn new(backup_marker: PathBuf) -> Self {
        let mut st = MemPgState::default();
        st.node_columns.extend(["id".into(), "body".into()]);
        Self {
            state: Arc::new(Mutex::new(st)),
            backup_marker,
        }
    }

    fn exec_query(st: &MemPgState, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        if sql.starts_with("SELECT pg_advisory_xact_lock") {
            return Ok(vec![PgRow::new(vec![PgValue::int64(1)])]);
        }
        if sql.contains("SELECT version FROM") && sql.contains("store_migrations") {
            return Ok(st
                .migrations
                .keys()
                .map(|&v| PgRow::new(vec![PgValue::int64(v as i64)]))
                .collect());
        }
        if sql.contains("SELECT key, value FROM") && sql.contains("store_meta") {
            let scope = match params.first() {
                Some(PgValue::Text(Some(s))) => s.as_str(),
                _ => return Err(PgError::Query("missing scope".into())),
            };
            let keys = match params.get(1) {
                Some(PgValue::TextArray(ks)) => ks,
                _ => return Err(PgError::Query("missing keys".into())),
            };
            let mut rows = Vec::new();
            for k in keys {
                if let Some(v) = st.meta.get(&(scope.to_string(), k.clone())) {
                    rows.push(PgRow::new(vec![PgValue::text(k), PgValue::text(v)]));
                }
            }
            return Ok(rows);
        }
        if sql.contains("SELECT value FROM") && sql.contains("key = 'head_seq'") {
            let scope = match params.first() {
                Some(PgValue::Text(Some(s))) => s.clone(),
                _ => return Err(PgError::Query("missing scope".into())),
            };
            return Ok(st
                .meta
                .get(&(scope, "head_seq".into()))
                .map_or_else(Vec::new, |v| vec![PgRow::new(vec![PgValue::text(v)])]));
        }
        if sql.contains("SELECT value FROM") && sql.contains("store_meta") && sql.contains("key = $2")
        {
            let (Some(PgValue::Text(Some(scope))), Some(PgValue::Text(Some(key)))) =
                (params.first(), params.get(1))
            else {
                return Err(PgError::Query("missing scope/key".into()));
            };
            return Ok(st
                .meta
                .get(&(scope.clone(), key.clone()))
                .map_or_else(Vec::new, |v| vec![PgRow::new(vec![PgValue::text(v)])]));
        }
        Err(PgError::Query(format!("unexpected query in MemSchemaPgDriver: {sql}")))
    }

    fn exec_stmt(st: &mut MemPgState, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        if sql.contains("INSERT INTO") && sql.contains("store_migrations") {
            let (Some(PgValue::Int64(Some(ver))), Some(PgValue::Text(Some(name)))) =
                (params.first(), params.get(1))
            else {
                return Err(PgError::Query("bad migration params".into()));
            };
            st.migrations.entry(*ver as u64).or_insert_with(|| name.clone());
            return Ok(1);
        }
        if sql.contains("INSERT INTO") && sql.contains("store_meta") {
            let (
                Some(PgValue::Text(Some(scope))),
                Some(PgValue::Text(Some(key))),
                Some(PgValue::Text(Some(val))),
            ) = (params.first(), params.get(1), params.get(2))
            else {
                return Err(PgError::Query("bad meta params".into()));
            };
            if sql.contains("DO UPDATE") {
                st.meta.insert((scope.clone(), key.clone()), val.clone());
            } else {
                st.meta
                    .entry((scope.clone(), key.clone()))
                    .or_insert_with(|| val.clone());
            }
            return Ok(1);
        }
        Err(PgError::Query(format!("unexpected execute in MemSchemaPgDriver: {sql}")))
    }
}

struct MemPgTx {
    shared: Arc<Mutex<MemPgState>>,
    draft: MemPgState,
    backup_marker: PathBuf,
}

#[async_trait]
impl PgTx for MemPgTx {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        MemSchemaPgDriver::exec_query(&self.draft, sql, params)
    }
    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        MemSchemaPgDriver::exec_stmt(&mut self.draft, sql, params)
    }
    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        if sql.contains("ADD COLUMN IF NOT EXISTS cloud_note") {
            self.draft.v2_saw_backup_marker = self.backup_marker.is_file();
            self.draft.node_columns.insert("cloud_note".into());
        }
        if sql.contains("ADD COLUMN IF NOT EXISTS cloud_v3") {
            self.draft.node_columns.insert("cloud_v3".into());
        }
        self.draft.ddl_log.push(sql.to_string());
        Ok(())
    }
    async fn commit(self: Box<Self>) -> Result<(), PgError> {
        *self.shared.lock().expect("lock") = self.draft;
        Ok(())
    }
    async fn rollback(self: Box<Self>) -> Result<(), PgError> {
        Ok(())
    }
}

#[async_trait]
impl PgDriver for MemSchemaPgDriver {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        let st = self.state.lock().expect("lock");
        Self::exec_query(&st, sql, params)
    }
    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        let mut st = self.state.lock().expect("lock");
        Self::exec_stmt(&mut st, sql, params)
    }
    async fn begin_tx(&self, _isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
        let draft = self.state.lock().expect("lock").clone();
        Ok(Box::new(MemPgTx {
            shared: Arc::clone(&self.state),
            draft,
            backup_marker: self.backup_marker.clone(),
        }))
    }
    async fn listen(&self, _channel: &str) -> Result<Box<dyn PgListener>, PgError> {
        Err(PgError::ConnectionClosed("no listen in MemSchemaPgDriver".into()))
    }
}

fn write_fake_pg_tools(bin_dir: &Path, marker: &Path, fail_dump: bool) {
    fs::create_dir_all(bin_dir).expect("mkdir pg_bin");
    let body = if fail_dump {
        "echo 'simulated pg_dump failure' >&2\nexit 1\n".to_string()
    } else {
        format!(
            "printf 'PGDMP-FAKE-V1' > \"$OUT\"\nprintf 'done' > '{}'\n",
            marker.display()
        )
    };
    write_exec(
        &bin_dir.join("pg_dump"),
        &format!(
            "#!/bin/sh\nset -eu\n\
             if [ \"${{1:-}}\" = \"--version\" ]; then\n\
               printf 'pg_dump (PostgreSQL) 17.9\\n'\n\
               exit 0\n\
             fi\n\
             OUT=''\n\
             for a in \"$@\"; do case \"$a\" in --file=*) OUT=\"${{a#--file=}}\" ;; esac; done\n\
             {body}"
        ),
    );
    write_exec(
        &bin_dir.join("pg_restore"),
        "#!/bin/sh\nset -eu\n\
         cat <<'EOF'\n\
         ;\n\
         ;     TOC Entries: 3\n\
         ;\n\
         6; 2615 16390 SCHEMA - public owner_role\n\
         220; 1259 16406 TABLE public nodes owner_role\n\
         3400; 0 16406 TABLE DATA public nodes owner_role\n\
         EOF\n",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_cloud_12_additive_pg_migration_pre_migrate_backup_rollback_and_schema_too_new() {
    // Expand-only DDL validator rejects destructive / breaking migrations.
    for bad_sql in [
        "ALTER TABLE \"public\".\"nodes\" DROP COLUMN body",
        "DROP TABLE \"public\".\"nodes\"",
        "ALTER TABLE \"public\".\"nodes\" RENAME COLUMN body TO payload",
        "ALTER TABLE \"public\".\"nodes\" ALTER COLUMN body TYPE TEXT",
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN req_col TEXT NOT NULL",
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS ts TIMESTAMPTZ DEFAULT(now())",
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS dq TEXT DEFAULT $$x$$",
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS esc TEXT DEFAULT E'a\\'",
        "TRUNCATE TABLE \"public\".\"nodes\"",
    ] {
        assert!(
            validate_expand_only_statement(bad_sql).is_err(),
            "must reject non-additive DDL: {bad_sql}"
        );
    }
    assert!(validate_expand_only_statement(
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS cloud_note TEXT"
    )
    .is_ok());
    assert!(validate_expand_only_statement(
        "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS flag BOOLEAN NOT NULL DEFAULT FALSE"
    )
    .is_ok());
    assert!(validate_additive_migration(
        &Migration {
            version: 2,
            name: "too_new_floor",
            min_reader_schema_version: 3,
            statements: vec![
                "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS x TEXT".into()
            ],
        },
        2,
    )
    .is_err());

    let tmp = TempDir::new().expect("tempdir");
    let layout = make_layout(tmp.path(), None);
    let marker = tmp.path().join("pg_dump_ran");
    let pg_bin = tmp.path().join("pg_bin");
    write_fake_pg_tools(&pg_bin, &marker, false);
    let env_file = layout.config_dir.join("postgres.env");
    fs::write(
        &env_file,
        "IMP_POSTGRES_URL=postgres://imp:testpass@127.0.0.1:5432/impromptu?sslmode=disable\n",
    )
    .expect("write env");
    set_mode(&env_file, 0o600);

    // Explicit [store].backend = "sqlite" ignores a leftover postgres.env after rollback.
    let sqlite_cfg = layout.config_dir.join("sqlite.toml");
    fs::write(&sqlite_cfg, "[store]\nbackend = \"sqlite\"\n").unwrap();
    let sqlite_layout = make_layout(tmp.path(), Some(sqlite_cfg));
    assert!(detect_postgres_pre_migrate_backup(&sqlite_layout)
        .expect("detect sqlite")
        .is_none());
    assert!(detect_postgres_pre_migrate_backup(&layout)
        .expect("detect unset with postgres.env")
        .is_some());
    let backup_opts = BackupOptions {
        env_file,
        pg_bin_dir: pg_bin.clone(),
        out_dir: layout.backups_dir.join("postgres"),
        keep: 3,
        dry_run: false,
        expected_schema: Some("public".into()),
        config_path: None,
    };

    let driver = Arc::new(MemSchemaPgDriver::new(marker.clone()));

    // 1. Binary N (v1) initializes schema and seeds min_reader_schema_version = 1.
    let head = run_migrations(driver.as_ref(), "public", "default", 1_000)
        .await
        .expect("v1 run_migrations");
    assert_eq!(head, 0);
    assert_eq!(
        read_min_reader_schema_version(driver.as_ref(), "public", "default")
            .await
            .expect("read floor"),
        Some(1)
    );
    driver
        .state
        .lock()
        .unwrap()
        .node_rows
        .insert("node:before-v2".into(), "hello".into());

    // 2. Re-applying v1 with no pending DDL skips redundant pre-migrate backup.
    let v1_migs = build_migrations("public").expect("build v1");
    let noop = apply_pg_migrations_with_backup(
        driver.as_ref(),
        PgMigrateWithBackupRequest {
            pg_schema: "public",
            scope: "default",
            migrations: &v1_migs,
            binary_schema_version: POSTGRES_SCHEMA_VERSION,
            now_ms: 2_000,
            backup_options: Some(&backup_opts),
        },
    )
    .await
    .expect("noop v1");
    assert!(!noop.had_pending_migrations);
    assert!(noop.backup_report.is_none());
    assert!(!marker.exists());

    // 3. Binary N+1 applies additive migration (min_reader_schema_version = 1): backup runs BEFORE DDL!
    let base_versions: BTreeSet<u64> = v1_migs.iter().map(|m| m.version).collect();
    let next_ver = base_versions.iter().copied().max().unwrap_or(1) + 1;
    let mut v2_migs = v1_migs.clone();
    v2_migs.push(Migration {
        version: next_ver,
        name: "add_cloud_note",
        min_reader_schema_version: 1,
        statements: vec![
            "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS cloud_note TEXT".into(),
        ],
    });
    let upgraded = apply_pg_migrations_with_backup(
        driver.as_ref(),
        PgMigrateWithBackupRequest {
            pg_schema: "public",
            scope: "default",
            migrations: &v2_migs,
            binary_schema_version: 2,
            now_ms: 3_000,
            backup_options: Some(&backup_opts),
        },
    )
    .await
    .expect("v2 migrate with backup");
    assert!(upgraded.had_pending_migrations);
    let report = upgraded.backup_report.expect("backup report");
    assert!(report.dump_path.is_file());
    assert!(report.dump_path.starts_with(&layout.backups_dir));
    assert!(report.manifest_path.is_file());
    assert!(
        driver.state.lock().unwrap().v2_saw_backup_marker,
        "pre-migrate pg_dump must complete strictly before v2 DDL executes"
    );
    let mut expected_versions = base_versions;
    expected_versions.insert(next_ver);
    assert_eq!(
        read_applied_migration_versions(driver.as_ref(), "public")
            .await
            .unwrap(),
        expected_versions
    );
    assert_eq!(
        read_min_reader_schema_version(driver.as_ref(), "public", "default")
            .await
            .unwrap(),
        Some(1)
    );

    // 4. Rollback to binary N (v1 / slots/lkg): reads/writes cleanly, 0 dropped cols, 0 lost rows.
    run_migrations(driver.as_ref(), "public", "default", 4_000)
        .await
        .expect("binary N must reopen cleanly after additive N+1 migration");
    {
        let mut st = driver.state.lock().unwrap();
        assert!(st.node_columns.contains("id"));
        assert!(st.node_columns.contains("body"));
        assert!(st.node_columns.contains("cloud_note"));
        assert_eq!(st.node_rows.get("node:before-v2").map(String::as_str), Some("hello"));
        st.node_rows.insert("node:after-rollback".into(), "ok".into());
    }

    // 5. Failing pg_dump aborts before applying v3 DDL.
    let fail_bin = tmp.path().join("pg_bin_fail");
    write_fake_pg_tools(&fail_bin, &marker, true);
    let mut fail_opts = backup_opts.clone();
    fail_opts.pg_bin_dir = fail_bin;
    let mut v3_migs = v2_migs.clone();
    v3_migs.push(Migration {
        version: next_ver + 1,
        name: "add_cloud_v3",
        min_reader_schema_version: 1,
        statements: vec![
            "ALTER TABLE \"public\".\"nodes\" ADD COLUMN IF NOT EXISTS cloud_v3 TEXT".into(),
        ],
    });
    assert!(apply_pg_migrations_with_backup(
        driver.as_ref(),
        PgMigrateWithBackupRequest {
            pg_schema: "public",
            scope: "default",
            migrations: &v3_migs,
            binary_schema_version: 3,
            now_ms: 5_000,
            backup_options: Some(&fail_opts),
        },
    )
    .await
    .is_err());
    assert!(!driver.state.lock().unwrap().node_columns.contains("cloud_v3"));

    // 6. min_reader_schema_version = 99 -> fail closed with E_SCHEMA_TOO_NEW (0 DDL executed).
    let ddl_before = {
        let mut st = driver.state.lock().unwrap();
        st.meta.insert(
            ("default".into(), META_MIN_READER_SCHEMA_VERSION.into()),
            "99".into(),
        );
        st.ddl_log.len()
    };
    let chk_err = check_min_reader_schema_version(Some("99"), 1, "public", "default")
        .expect_err("99 > 1 must fail");
    assert!(chk_err.starts_with(E_SCHEMA_TOO_NEW), "got: {chk_err}");

    let mig_err = run_migrations(driver.as_ref(), "public", "default", 6_000)
        .await
        .expect_err("run_migrations must fail closed");
    assert!(mig_err.starts_with(E_SCHEMA_TOO_NEW), "got: {mig_err}");
    assert_eq!(driver.state.lock().unwrap().ddl_log.len(), ddl_before);

    let add_err = apply_additive_migrations(driver.as_ref(), "public", "default", &v2_migs, 2, 6_000)
        .await
        .expect_err("apply_additive_migrations must fail closed");
    assert!(add_err.starts_with(E_SCHEMA_TOO_NEW), "got: {add_err}");

    // PostgresBackend::from_driver also surfaces E_SCHEMA_TOO_NEW.
    let drv_clone: Arc<dyn PgDriver> = driver.clone();
    let backend_err = tokio::task::spawn_blocking(move || {
        let mut pg_cfg =
            PostgresConfig::parse("postgres://imp@127.0.0.1:5432/impromptu?sslmode=disable")
                .expect("parse pg config");
        pg_cfg.pg_schema = "public".into();
        pg_cfg.scope = "default".into();
        PostgresBackend::from_driver(drv_clone, pg_cfg).err()
    })
    .await
    .expect("join")
    .expect("PostgresBackend::from_driver must fail");
    assert!(backend_err.contains(E_SCHEMA_TOO_NEW), "got: {backend_err}");
}

#[test]
fn t_cloud_02_egress_meter_conserve_guard_and_system_cloud_health_projection() {
    // 2026-12-31T23:30:00 PST == 2027-01-01T07:30:00Z (still December 2026 in America/Los_Angeles).
    let dec_late_pt = 1_798_788_600_i64;
    // 2027-01-01T00:05:00 PST == 2027-01-01T08:05:00Z (rolls over to January 2027 in PT).
    let jan_early_pt = 1_798_790_700_i64;
    let cap = GCP_FREE_TIER_EGRESS_CAP_BYTES;

    let m0 = sample_egress_meter(
        None,
        EgressSample {
            now_unix_secs: dec_late_pt - 3_600,
            boot_id: "boot-1".into(),
            iface: "ens4".into(),
            tx_bytes: 100 * MIB,
            cap_bytes: cap,
        },
    );
    assert_eq!(m0.month, "2026-12");
    // First sample counts boot-to-first-sample tx_bytes, matching impromptu-health.service.
    assert_eq!(m0.egress_used_bytes, 100 * MIB);
    assert_eq!(m0.egress_state, EgressState::Normal);

    let m1 = sample_egress_meter(
        Some(&m0),
        EgressSample {
            now_unix_secs: dec_late_pt - 1_800,
            boot_id: "boot-1".into(),
            iface: "ens4".into(),
            tx_bytes: 750 * MIB,
            cap_bytes: cap,
        },
    );
    assert_eq!(m1.egress_used_bytes, 750 * MIB);
    assert_eq!(m1.egress_state, EgressState::Warning);

    // Reboot resets NIC tx_bytes to 150 MiB -> total becomes 900 MiB (Conserve), no underflow.
    let m2 = sample_egress_meter(
        Some(&m1),
        EgressSample {
            now_unix_secs: dec_late_pt,
            boot_id: "boot-2".into(),
            iface: "ens4".into(),
            tx_bytes: 150 * MIB,
            cap_bytes: cap,
        },
    );
    assert_eq!(m2.month, "2026-12");
    assert_eq!(m2.egress_used_bytes, 900 * MIB);
    assert_eq!(m2.egress_state, EgressState::Conserve);

    // Guard pauses background traffic, never blocks interactive/auth/tailscale/user migration.
    for blocked in [
        EgressTrafficClass::BackgroundBlobTransfer,
        EgressTrafficClass::VerboseTraceExport,
    ] {
        let d = evaluate_egress_guard(900 * MIB, cap, true, blocked, 10 * MIB);
        assert!(!d.allowed, "{blocked:?} must pause in conserve");
        assert_eq!(d.code.as_deref(), Some(E_EGRESS_CONSERVE_PAUSED));
        let unpaused = evaluate_egress_guard(900 * MIB, cap, false, blocked, 10 * MIB);
        assert!(unpaused.allowed, "{blocked:?} allowed when conserve disabled");
    }
    for allowed in [
        EgressTrafficClass::Interactive,
        EgressTrafficClass::Auth,
        EgressTrafficClass::Tailscale,
        EgressTrafficClass::UserInitiatedMigration,
    ] {
        let d = evaluate_egress_guard(900 * MIB, cap, true, allowed, 200 * MIB);
        assert!(d.allowed, "{allowed:?} must never be blocked");
        if allowed == EgressTrafficClass::UserInitiatedMigration {
            assert!(d.warning.is_some(), "migration exceeding remaining egress must warn");
        }
    }

    // Monthly rollover in America/Los_Angeles resets egress_used_bytes.
    let m3 = sample_egress_meter(
        Some(&m2),
        EgressSample {
            now_unix_secs: jan_early_pt,
            boot_id: "boot-2".into(),
            iface: "ens4".into(),
            tx_bytes: 160 * MIB,
            cap_bytes: cap,
        },
    );
    assert_eq!(m3.month, "2027-01");
    assert_eq!(m3.egress_used_bytes, 0);
    assert_eq!(m3.egress_state, EgressState::Normal);

    // Synthetic OS + backup + free-tier expiry projection into system:cloud_health.
    let tmp = TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let run_dir = state_dir.join("run");
    let proc_root = tmp.path().join("proc");
    let backup_dir = state_dir.join("backups/postgres");
    fs::create_dir_all(&run_dir).unwrap();
    fs::create_dir_all(&proc_root).unwrap();
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(
        proc_root.join("meminfo"),
        "MemTotal:        1048576 kB\nMemAvailable:     524288 kB\nSwapTotal:       2097152 kB\nSwapFree:        1572864 kB\n",
    )
    .unwrap();
    fs::write(
        proc_root.join("swaps"),
        "Filename\tType\tSize\tUsed\tPriority\n/dev/zram0\tpartition\t1048576\t1024\t100\n/var/swap/impromptu.swap\tfile\t1048576\t0\t-2\n",
    )
    .unwrap();
    let reboot_flag = tmp.path().join("reboot-required");
    fs::write(&reboot_flag, "*** System restart required ***\n").unwrap();
    let bk_file_path = backup_dir.join("impromptu-20261227T010000Z.dump");
    fs::write(&bk_file_path, b"PGDMP-FAKE").unwrap();
    fs::File::open(&bk_file_path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_798_333_200))
        .unwrap();
    write_egress_meter(&run_dir, &m2).expect("write egress meter");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        "[store]\nbackend = \"postgres\"\n[store.postgres]\nmax_connections = 8\n",
    )
    .unwrap();

    let mut opts = CloudHealthCollectOpts::for_state_dir(&state_dir, Some(cfg_path));
    opts.proc_root = proc_root;
    opts.reboot_flag = reboot_flag;
    opts.cloud_provider = Some("gcp".into());
    opts.connect_mode = Some("tailscale".into());
    opts.postgres_mode = Some("local".into());
    opts.free_tier_expires_months = Some(12);
    opts.deployed_at_utc = Some("2026-01-15T00:00:00Z".into());
    opts.now_unix_secs = Some(dec_late_pt);
    opts.persist_snapshot = true;

    let snap = collect_cloud_health(&opts).expect("collect_cloud_health");
    assert_eq!(snap.mem_total_bytes, 1024 * MIB);
    assert_eq!(snap.mem_available_bytes, 512 * MIB);
    assert_eq!(snap.swap_total_bytes, 2048 * MIB);
    assert!(snap.zram_active);
    assert!(snap.swapfile_active);
    assert!(snap.reboot_required);
    assert_eq!(snap.backend, "postgres");
    assert_eq!(snap.postgres_mode, "local");
    assert_eq!(snap.ingress_mode, "tailscale");
    assert_eq!(snap.egress_state, EgressState::Conserve);
    assert!(snap.egress_conserve_active);
    assert_eq!(snap.last_backup_utc.as_deref(), Some("2026-12-27T01:00:00Z"));
    assert!(snap.free_tier_expiry.notice_active);
    assert!(!snap.free_tier_expiry.dismissed);

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let caller = Caller::new("human:owner");
    let first = sync_cloud_health_to_store(&store, &caller, &snap).expect("sync 1");
    assert!(first.updated);
    assert!(first.egress_inbox_node_id.is_some());
    assert!(first.expiry_inbox_node_id.is_some());
    assert_eq!(
        read_cloud_health_from_store(&store).unwrap().as_ref(),
        Some(&snap)
    );
    let v1 = store.node_get(SYSTEM_CLOUD_HEALTH_NODE_ID).unwrap().unwrap().version;

    // Second sync is idempotent and does not duplicate InboxNodes.
    let second = sync_cloud_health_to_store(&store, &caller, &snap).expect("sync 2");
    assert!(!second.updated);
    assert_eq!(store.node_get(SYSTEM_CLOUD_HEALTH_NODE_ID).unwrap().unwrap().version, v1);
    assert_eq!(
        store
            .node_query(NodeQuery {
                any_tags: vec![CLOUD_EGRESS_WARNING_TAG.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .node_query(NodeQuery {
                any_tags: vec![CLOUD_FREE_TIER_EXPIRY_TAG.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );

    // Dismissing the free-tier notice persists across re-collection.
    update_cloud_prefs(&run_dir, Some(false), Some(true), Some(dec_late_pt)).expect("prefs");
    let snap2 = collect_cloud_health(&opts).expect("collect 2");
    assert!(!snap2.egress_conserve_enabled);
    assert!(!snap2.egress_conserve_active);
    assert!(snap2.free_tier_expiry.dismissed);
    assert!(!snap2.free_tier_expiry.notice_active);
}

#[tokio::test]
async fn t_cloud_02_cloud_target_ssrf_pair_exchange_and_secret_in_uri_guards() {
    // SSRF IP allowlist: Tailscale CGNAT/ULA allowed; IMDS, Quad100, WireServer, RFC1918 blocked.
    assert!(is_allowed_cloud_target_ip("100.64.0.1".parse::<IpAddr>().unwrap()));
    assert!(is_allowed_cloud_target_ip("fd7a:115c:a1e0::1".parse::<IpAddr>().unwrap()));
    for bad_ip in [
        "127.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "168.63.129.16",
        "100.100.100.100",
        "100.100.100.200",
        "fd00:ec2::254",
        "fd7a:115c:a1e0::53",
        "::1",
    ] {
        assert!(
            !is_allowed_cloud_target_ip(bad_ip.parse::<IpAddr>().unwrap()),
            "must block {bad_ip}"
        );
    }

    let tmp = TempDir::new().expect("tempdir");
    let client_state = tmp.path().join("client_state");
    fs::create_dir_all(&client_state).unwrap();

    // Password-in-URI rejection without echoing the secret.
    let pw_err = dispatch_cloud_state_op(
        "state.mirror_start",
        &client_state,
        None,
        None,
        json!({
            "from": "postgres://imp:s3cr3t-pw-99@db.example.com:5432/imp",
            "to": "sqlite:///tmp/b.db",
        }),
    )
    .await
    .expect_err("password in URI must fail");
    assert_eq!(pw_err.code, E_SECRET_IN_ARGV, "{pw_err:?}");
    assert!(!pw_err.message.contains("s3cr3t-pw-99"), "{pw_err:?}");

    // Strict PairExchangeReq wire check (device_label only, no label) + instance_id mismatch guard.
    let pair_srv = LoopbackServer::start_handler(|req| match req.path.as_str() {
        "/readyz" => Resp::ok(json!({ "store_ok": true })),
        "/.well-known/impromptu" => Resp::ok(json!({ "instance_id": "inst-a" })),
        "/api/auth/pair/exchange" => {
            let keys: BTreeSet<&str> = req
                .body
                .as_object()
                .map(|m| m.keys().map(String::as_str).collect())
                .unwrap_or_default();
            if keys != BTreeSet::from(["code", "device_label"]) {
                return Resp::err(400, "unexpected PairExchangeReq fields");
            }
            Resp::ok(json!({
                "device_id": "dev-1",
                "instance_id": "inst-WRONG",
                "principal": "human:owner",
                "scopes": ["owner"],
                "access_token": "tok-mismatch",
                "access_expires_in": 3600,
                "refresh_token": "ref-1",
                "refresh_expires_in": 86400
            }))
        }
        _ => Resp::err(404, "not found"),
    })
    .await;
    let mismatch_err = connect_cloud_target_with_options(
        &client_state,
        CloudTargetConnectRequest {
            target_url: pair_srv.base_url.clone(),
            pairing_token: Some(zeroize::Zeroizing::new("PAIR-123".into())),
            bearer_token: None,
            expected_instance_id: None,
            expected_store_uid: None,
            label: Some("my-box".into()),
        },
        Duration::from_secs(5),
        true,
    )
    .await
    .expect_err("mismatched instance_id must fail");
    assert!(mismatch_err.contains("instance_id"), "got: {mismatch_err}");
    let exchange_req = pair_srv
        .recorded()
        .into_iter()
        .find(|r| r.path == "/api/auth/pair/exchange")
        .expect("pair exchange recorded");
    assert_eq!(exchange_req.body, json!({ "code": "PAIR-123", "device_label": "my-box" }));
}

#[tokio::test]
async fn release_channel_bare_upgrade_check_download_sha256_and_mismatch() {
    let tmp = tempfile::Builder::new()
        .prefix("imp-rel-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir");
    let home = tmp.path().join("h");
    let xdg_cfg = tmp.path().join("c");
    let cfg_dir = xdg_cfg.join("impromptu");
    let xdg_state = tmp.path().join("s");
    let data_dir = xdg_state.join("impromptu");
    let install_dir = home.join(".local/bin");
    let installed_imp = install_dir.join("imp");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&install_dir).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();

    let src_imp = common::find_imp_binary();
    fs::copy(&src_imp, &installed_imp).unwrap();
    fs::set_permissions(&installed_imp, fs::Permissions::from_mode(0o755)).unwrap();

    let backing = tmp.path().join("imp-rel-backing");
    fs::copy(&src_imp, &backing).unwrap();
    fs::set_permissions(&backing, fs::Permissions::from_mode(0o755)).unwrap();

    let tag = "v9.9.9";
    let triple = current_release_archive_triple().expect("triple");
    let pkg_name = format!("imp-{tag}-{triple}");
    let archive_name = format!("{pkg_name}.tar.gz");
    let wrapper = format!(
        "#!/bin/sh\nset -eu\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n  echo 'imp 9.9.9'\n  exit 0\nfi\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--build-info\" ]; then\n  echo '{{\"name\":\"imp\",\"version\":\"9.9.9\",\"build_rev\":\"{tag}\"}}'\n  exit 0\nfi\nexec '{}' \"$@\"\n",
        backing.display()
    );
    let entry_name = format!("{pkg_name}/bin/imp");
    let tgz = build_tar_gz(&[TarEntry {
        name: &entry_name,
        mode: 0o755,
        typeflag: b'0',
        linkname: "",
        data: wrapper.as_bytes(),
    }]);
    let good_sums = format!("{}  {archive_name}\n", sha256_hex(&tgz));
    let bad_sums = format!("{}  {archive_name}\n", "0".repeat(64));

    let assets = Arc::new(Mutex::new(HashMap::from([
        ("/latest/download/SHA256SUMS".to_string(), good_sums.as_bytes().to_vec()),
        (format!("/download/{tag}/SHA256SUMS"), bad_sums.as_bytes().to_vec()),
        (format!("/download/{tag}/{archive_name}"), tgz),
    ])));
    let (base_url, srv_handle) = start_binary_release_server(Arc::clone(&assets)).await;

    // Default `channel = "release"` install.toml (no explicit [upgrade.updater]) + ephemeral UI port.
    fs::write(
        cfg_dir.join("install.toml"),
        format!(
            "channel = \"release\"\nrepo = \"danielsuo/impromptu\"\ninstall_dir = \"{}\"\n",
            install_dir.display()
        ),
    )
    .unwrap();
    fs::write(cfg_dir.join("config.toml"), "[ui]\nport = 0\n").unwrap();

    let run_imp = |args: Vec<String>| {
        let bin = installed_imp.clone();
        let home = home.clone();
        let xdg_cfg = xdg_cfg.clone();
        let xdg_state = xdg_state.clone();
        let base_url = base_url.clone();
        tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(&bin);
            cmd.env("HOME", &home)
                .env("XDG_CONFIG_HOME", &xdg_cfg)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("IMP_RELEASE_BASE_URL", &base_url)
                .env("NO_COLOR", "1")
                .env_remove("IMP_CONFIG_PATH")
                .env_remove("IMP_STORE_PATH")
                .env_remove("IMP_INSTALL_DIR")
                .env_remove("IMP_AGENT")
                .args(&args);
            cmd.output().expect("run imp")
        })
    };

    // 1. `imp upgrade --check --json` discovers v9.9.9.
    let chk = run_imp(vec!["upgrade".into(), "--check".into(), "--json".into()])
        .await
        .unwrap();
    assert!(chk.status.success(), "stderr={}", String::from_utf8_lossy(&chk.stderr));
    let chk_v: Value = serde_json::from_slice(&chk.stdout).unwrap();
    assert_eq!(chk_v["available"], true);
    assert_eq!(chk_v["candidate"]["target_rev"], tag);

    // 2. `imp upgrade --dry-run --json` uses `github_release` (never `manual_release`).
    let dry = run_imp(vec!["upgrade".into(), "--dry-run".into(), "--json".into()])
        .await
        .unwrap();
    assert!(dry.status.success(), "stderr={}", String::from_utf8_lossy(&dry.stderr));
    let dry_v: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_v["dry_run"], true);
    assert_eq!(dry_v["updater"], "github_release");
    assert_eq!(dry_v["target_tag"], tag);

    // 3. Corrupted SHA256SUMS fails closed and leaves zero `staging-*` dirs.
    let bad = run_imp(vec![
        "upgrade".into(),
        "--version".into(),
        tag.into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--soak-secs".into(),
        "0".into(),
        "--json".into(),
    ])
    .await
    .unwrap();
    assert!(!bad.status.success(), "corrupted SHA256SUMS must fail");
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("SHA-256 mismatch"),
        "stderr={}",
        String::from_utf8_lossy(&bad.stderr)
    );
    let leftover_staging: Vec<_> = fs::read_dir(data_dir.join("slots"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("staging-"))
        .collect();
    assert!(leftover_staging.is_empty(), "leftover staging dirs: {leftover_staging:?}");

    // 4. Valid SHA256SUMS: bare `imp upgrade` downloads, verifies, stages, applies, and syncs CLI.
    assets
        .lock()
        .unwrap()
        .insert(format!("/download/{tag}/SHA256SUMS"), good_sums.as_bytes().to_vec());
    let ok = run_imp(vec![
        "upgrade".into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--soak-secs".into(),
        "0".into(),
        "--json".into(),
    ])
    .await
    .unwrap();
    assert!(
        ok.status.success(),
        "bare upgrade failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    let ok_v: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(ok_v["ok"], true);
    assert_eq!(ok_v["canary_passed"], true);
    assert_eq!(ok_v["new_slot"], "slot-v9.9.9");
    assert_eq!(ok_v["cli_sync"]["status"], "synced");
    assert_eq!(
        fs::canonicalize(&installed_imp).unwrap(),
        fs::canonicalize(data_dir.join("slots/current/bin/imp")).unwrap()
    );
    let ver = run_imp(vec!["--version".into()]).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&ver.stdout).trim(), "imp 9.9.9");

    // 5. `[upgrade] enabled = false` blocks bare release upgrade without `--force`, and
    //    `--version <current> --force` picks a fresh slot instead of colliding with `slot-v9.9.9`.
    fs::write(cfg_dir.join("config.toml"), "[ui]\nport = 0\n[upgrade]\nenabled = false\n").unwrap();
    let disabled = run_imp(vec![
        "upgrade".into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--dry-run".into(),
        "--json".into(),
    ])
    .await
    .unwrap();
    assert!(!disabled.status.success(), "enabled=false must block without --force");
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("enabled = false"));
    let forced = run_imp(vec![
        "upgrade".into(),
        "--version".into(),
        tag.into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--soak-secs".into(),
        "0".into(),
        "--force".into(),
        "--json".into(),
    ])
    .await
    .unwrap();
    assert!(
        forced.status.success(),
        "forced reinstall failed: stdout={} stderr={}",
        String::from_utf8_lossy(&forced.stdout),
        String::from_utf8_lossy(&forced.stderr)
    );
    let forced_v: Value = serde_json::from_slice(&forced.stdout).unwrap();
    let forced_slot = forced_v["new_slot"].as_str().expect("new_slot");
    assert!(forced_slot.starts_with("slot-v9.9.9-"), "expected fresh slot, got {forced_slot}");

    // 6. Custom updater rejects `--version` instead of silently ignoring it.
    fs::write(
        cfg_dir.join("config.toml"),
        "[ui]\nport = 0\n[upgrade]\napply_cmd = [\"/bin/true\"]\n",
    )
    .unwrap();
    let custom_ver = run_imp(vec!["upgrade".into(), "--version".into(), tag.into(), "--json".into()])
        .await
        .unwrap();
    assert!(!custom_ver.status.success());
    assert!(String::from_utf8_lossy(&custom_ver.stderr).contains("--version is not supported"));

    // 7. Cloud `mode = "release_artifact"` still fails closed without signing key / sig (INV-CLOUD-02).
    let missing_key = tmp.path().join("missing-key.pub");
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[ui]\nport = 0\n[upgrade]\nmode = \"release_artifact\"\nallow_source_build = false\nsigning_pubkey_path = \"{}\"\n",
            missing_key.display()
        ),
    )
    .unwrap();
    let cloud_fail = run_imp(vec![
        "upgrade".into(),
        "--version".into(),
        tag.into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--force".into(),
        "--json".into(),
    ])
    .await
    .unwrap();
    assert!(!cloud_fail.status.success(), "release_artifact mode must require signing pubkey");

    srv_handle.abort();
}

