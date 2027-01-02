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
        if sql.contains("SELECT spec_json, version FROM") && sql.contains("store_tables") {
            return Ok(Vec::new());
        }
        if sql.contains("SELECT COUNT(*) FROM") && sql.contains("\"nodes\"") {
            return Ok(vec![PgRow::new(vec![PgValue::int64(st.node_rows.len() as i64)])]);
        }
        if sql.contains("SELECT COUNT(*) FROM") && sql.contains("\"edges\"") {
            return Ok(vec![PgRow::new(vec![PgValue::int64(0)])]);
        }
        if sql.contains("SELECT COUNT(*), MIN(seq), MAX(seq) FROM") && sql.contains("\"events\"") {
            return Ok(vec![PgRow::new(vec![
                PgValue::int64(0),
                PgValue::Int64(None),
                PgValue::Int64(None),
            ])]);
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
    assert!(ok_v["total_elapsed_ms"].is_u64(), "missing total_elapsed_ms: {ok_v}");
    let ok_steps = ok_v["steps"].as_array().expect("release upgrade steps array");
    let ok_step_names: Vec<&str> = ok_steps.iter().filter_map(|s| s["name"].as_str()).collect();
    for expected in ["fetch", "canary", "install/reload"] {
        assert!(ok_step_names.contains(&expected), "missing {expected} in {ok_step_names:?}");
    }
    for s in ok_steps {
        assert!(s["elapsed_ms"].is_u64() && s["status"] == "ok", "bad step: {s}");
    }
    assert!(
        !String::from_utf8_lossy(&ok.stderr).contains('\r'),
        "release --json stderr leaked CR: {:?}",
        String::from_utf8_lossy(&ok.stderr)
    );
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

#[test]
fn fast_cargo_build_resolves_linkers_sccache_profiles_and_fallbacks() {
    use impromptu::supervise::{
        detect_fast_linker, probe_sccache_healthy, resolve_fast_cargo_build_with_probe,
        BuildHostOs, CargoBuildEnv, FastLinker, CARGO_FAST_DEPS_OPT_CONFIG,
    };
    let tmp = TempDir::new().unwrap();
    let empty_bin = tmp.path().join("empty");
    let lld_bin = tmp.path().join("lld_only");
    let mold_bin = tmp.path().join("mold_and_lld");
    let nonexec_bin = tmp.path().join("nonexec");
    for d in [&empty_bin, &lld_bin, &mold_bin, &nonexec_bin] {
        fs::create_dir_all(d).unwrap();
    }
    common::write_executable(&lld_bin.join("ld.lld"), "#!/bin/sh\nexit 0\n");
    common::write_executable(&mold_bin.join("mold"), "#!/bin/sh\nexit 0\n");
    common::write_executable(&mold_bin.join("lld"), "#!/bin/sh\nexit 0\n");
    common::write_executable(&mold_bin.join("sccache"), "#!/bin/sh\nexit 0\n");
    fs::write(nonexec_bin.join("mold"), "not executable").unwrap();
    fs::set_permissions(nonexec_bin.join("mold"), fs::Permissions::from_mode(0o644)).unwrap();

    // Linker precedence & OS safety (never mold/lld on macOS; non-executable ignored).
    assert_eq!(detect_fast_linker(BuildHostOs::Linux, Some(mold_bin.as_os_str())), FastLinker::Mold);
    assert_eq!(detect_fast_linker(BuildHostOs::Linux, Some(lld_bin.as_os_str())), FastLinker::Lld);
    assert_eq!(detect_fast_linker(BuildHostOs::Linux, Some(empty_bin.as_os_str())), FastLinker::Default);
    assert_eq!(
        detect_fast_linker(BuildHostOs::Linux, Some(nonexec_bin.as_os_str())),
        FastLinker::Default
    );
    assert_eq!(
        detect_fast_linker(BuildHostOs::MacOs, Some(mold_bin.as_os_str())),
        FastLinker::Default
    );
    assert_eq!(
        detect_fast_linker(BuildHostOs::MacOs, Some(lld_bin.as_os_str())),
        FastLinker::Default
    );

    let env_map = |envs: &[(String, String)]| -> BTreeMap<String, String> {
        envs.iter().cloned().collect()
    };

    // Linux + mold + healthy sccache + color=true + existing non-linker RUSTFLAGS.
    let linux_fast = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv {
            os: Some(BuildHostOs::Linux),
            path: Some(mold_bin.as_os_str().to_owned()),
            rustflags: Some("-C target-cpu=native".into()),
            color: true,
            ..CargoBuildEnv::default()
        },
        |_| true,
    );
    let m = env_map(&linux_fast.envs);
    assert_eq!(m.get("CARGO_TERM_COLOR").map(String::as_str), Some("always"));
    assert_eq!(m.get("CARGO_PROFILE_RELEASE_OPT_LEVEL").map(String::as_str), Some("1"));
    assert_eq!(m.get("CARGO_PROFILE_RELEASE_LTO").map(String::as_str), Some("off"));
    assert_eq!(m.get("CARGO_PROFILE_RELEASE_CODEGEN_UNITS").map(String::as_str), Some("256"));
    assert!(!m.contains_key("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO"));
    assert_eq!(
        m.get("RUSTC_WRAPPER").map(String::as_str),
        Some(mold_bin.join("sccache").to_str().unwrap())
    );
    assert_eq!(m.get("CARGO_INCREMENTAL").map(String::as_str), Some("0"));
    assert_eq!(
        m.get("RUSTFLAGS").map(String::as_str),
        Some("-C target-cpu=native -C link-arg=-fuse-ld=mold")
    );
    assert_eq!(
        linux_fast.cargo_build_argv("impromptu", "imp"),
        vec![
            "cargo",
            "build",
            "--release",
            "-p",
            "impromptu",
            "--bin",
            "imp",
            "--config",
            CARGO_FAST_DEPS_OPT_CONFIG,
            "--color",
            "always",
        ]
    );

    // Unhealthy sccache falls back cleanly to no RUSTC_WRAPPER + CARGO_INCREMENTAL=1.
    let linux_unhealthy = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv {
            os: Some(BuildHostOs::Linux),
            path: Some(mold_bin.as_os_str().to_owned()),
            color: false,
            ..CargoBuildEnv::default()
        },
        |_| false,
    );
    let mu = env_map(&linux_unhealthy.envs);
    assert!(!mu.contains_key("RUSTC_WRAPPER"));
    assert_eq!(mu.get("CARGO_INCREMENTAL").map(String::as_str), Some("1"));
    assert_eq!(mu.get("CARGO_TERM_COLOR").map(String::as_str), Some("never"));
    assert!(linux_unhealthy.cargo_build_argv("impromptu", "imp").ends_with(&[
        "--color".to_string(),
        "never".to_string(),
    ]));

    // Explicit empty RUSTC_WRAPPER="", explicit linker, and CARGO_ENCODED_RUSTFLAGS are respected.
    let mut probed = false;
    let explicit = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv {
            os: Some(BuildHostOs::Linux),
            path: Some(mold_bin.as_os_str().to_owned()),
            rustc_wrapper: Some(String::new()),
            rustflags: Some("-C link-arg=-fuse-ld=gold".into()),
            opt_level: Some("2".into()),
            cargo_incremental: Some("0".into()),
            ..CargoBuildEnv::default()
        },
        |_| {
            probed = true;
            true
        },
    );
    assert!(!probed, "explicit RUSTC_WRAPPER='' must skip sccache probe");
    let me = env_map(&explicit.envs);
    assert!(!me.contains_key("RUSTC_WRAPPER"));
    assert!(!me.contains_key("RUSTFLAGS"));
    assert!(!me.contains_key("CARGO_PROFILE_RELEASE_OPT_LEVEL"));
    assert!(!me.contains_key("CARGO_INCREMENTAL"));

    let encoded = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv {
            os: Some(BuildHostOs::Linux),
            path: Some(mold_bin.as_os_str().to_owned()),
            cargo_encoded_rustflags: Some("-C\x1ftarget-cpu=native".into()),
            ..CargoBuildEnv::default()
        },
        |_| false,
    );
    assert!(!env_map(&encoded.envs).contains_key("RUSTFLAGS"));

    // macOS sets split-debuginfo=unpacked, enables healthy sccache, and never injects -fuse-ld.
    let mac = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv {
            os: Some(BuildHostOs::MacOs),
            path: Some(mold_bin.as_os_str().to_owned()),
            color: true,
            ..CargoBuildEnv::default()
        },
        |_| true,
    );
    let mm = env_map(&mac.envs);
    assert_eq!(mm.get("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO").map(String::as_str), Some("unpacked"));
    assert!(!mm.contains_key("RUSTFLAGS"));
    assert!(mm.contains_key("RUSTC_WRAPPER"));
    assert_eq!(mm.get("CARGO_INCREMENTAL").map(String::as_str), Some("0"));

    // apply_to_command_argv merges into existing `env KEY=VAL` and augments direct `cargo build`.
    let wrapped_sh = linux_unhealthy.apply_to_command_argv(&[
        "env".into(),
        "IMP_GIT_URL=https://example.com/repo.git".into(),
        "CARGO_TERM_COLOR=always".into(),
        "sh".into(),
        "install.sh".into(),
    ]);
    assert_eq!(wrapped_sh[0], "env");
    assert_eq!(wrapped_sh.iter().filter(|a| a.as_str() == "env").count(), 1);
    assert!(wrapped_sh.contains(&"IMP_GIT_URL=https://example.com/repo.git".to_string()));
    let pos_always = wrapped_sh.iter().position(|a| a == "CARGO_TERM_COLOR=always").unwrap();
    let pos_never = wrapped_sh.iter().position(|a| a == "CARGO_TERM_COLOR=never").unwrap();
    assert!(pos_never > pos_always, "color=false must override CARGO_TERM_COLOR to never");

    let wrapped_cargo = linux_fast.apply_to_command_argv(&[
        "cargo".into(),
        "+1.101.0".into(),
        "build".into(),
        "--release".into(),
        "--bin".into(),
        "imp".into(),
        "--".into(),
        "extra".into(),
    ]);
    let dd = wrapped_cargo.iter().position(|a| a == "--").unwrap();
    assert!(wrapped_cargo[..dd].contains(&CARGO_FAST_DEPS_OPT_CONFIG.to_string()));
    assert!(wrapped_cargo[..dd].windows(2).any(|w| w == ["--color", "always"]));

    // Real bounded sccache health probe: healthy, failing, and hung daemon.
    let ok_sc = tmp.path().join("sc_ok");
    let bad_sc = tmp.path().join("sc_bad");
    let hung_sc = tmp.path().join("sc_hung");
    common::write_executable(&ok_sc, "#!/bin/sh\n[ \"$1\" = \"--show-stats\" ]\n");
    common::write_executable(&bad_sc, "#!/bin/sh\nexit 1\n");
    common::write_executable(&hung_sc, "#!/bin/sh\nsleep 10\n");
    assert!(probe_sccache_healthy(&ok_sc, Duration::from_secs(2)));
    assert!(!probe_sccache_healthy(&bad_sc, Duration::from_secs(2)));
    assert!(!probe_sccache_healthy(&hung_sc, Duration::from_millis(120)));
}

#[test]
fn upgrade_ansi_highlighting_respects_modes_and_scrubs_unsafe_escapes_and_secrets() {
    use impromptu::cli::style::{resolve_output_mode, ModeEnv, OutputMode, Theme};
    use impromptu::cli::upgrade::{
        format_elapsed, format_stage_event, format_upgrade_banner, format_upgrade_log_line,
        highlight_upgrade_line, should_color_upgrade,
    };
    use impromptu::supervise::{
        resolve_fast_cargo_build_with_probe, sanitize_ansi_sgr, scrub_update_log_line,
        scrub_update_log_line_ansi, strip_ansi_sequences, BuildHostOs, CargoBuildEnv,
        UpdateStageEvent, UpdateStageKind,
    };

    // TTY / NO_COLOR / --json / --agent / TERM=dumb / non-TTY precedence matrix.
    let tty_mode = resolve_output_mode(ModeEnv { is_tty: true, ..ModeEnv::default() });
    let tty_theme = Theme::new(tty_mode, true, 100, true);
    assert!(should_color_upgrade(false, tty_theme));
    assert!(!should_color_upgrade(true, tty_theme), "--json must disable ANSI color");
    for env in [
        ModeEnv { is_tty: true, no_color: Some("1"), ..ModeEnv::default() },
        ModeEnv { is_tty: true, agent_flag: true, ..ModeEnv::default() },
        ModeEnv { is_tty: true, imp_agent: Some("1"), ..ModeEnv::default() },
        ModeEnv { is_tty: true, term: Some("dumb"), ..ModeEnv::default() },
        ModeEnv { is_tty: false, ..ModeEnv::default() },
    ] {
        let mode = resolve_output_mode(env);
        assert!(!should_color_upgrade(false, Theme::new(mode, true, 100, env.is_tty)));
    }

    // SGR sanitization preserves color + leading indent, drops OSC-8/cursor CSI, closes open SGR.
    let raw_sgr = "   \x1b[1;32mCompiling\x1b[0m \x1b]8;;https://example.com\x07imp\x1b]8;;\x07\x1b[2K \x1b[33mv0.0.1";
    let clean_sgr = sanitize_ansi_sgr(raw_sgr);
    assert!(clean_sgr.starts_with("   \x1b[1;32mCompiling\x1b[0m imp \x1b[33mv0.0.1"));
    assert!(clean_sgr.ends_with("\x1b[0m"));
    assert!(!clean_sgr.contains("example.com") && !clean_sgr.contains("\x1b[2K"));
    assert_eq!(strip_ansi_sequences(raw_sgr), "   Compiling imp v0.0.1");
    assert_eq!(scrub_update_log_line(raw_sgr), "Compiling imp v0.0.1");

    // ANSI-split secret cannot bypass INV-UPD-07 redaction.
    let split_secret = "token=\x1b[31msk-abc123\x1b[0mdef456 ok";
    let redacted = scrub_update_log_line_ansi(split_secret);
    assert!(!redacted.contains("sk-abc123") && !redacted.contains("def456"), "{redacted}");
    assert!(redacted.contains("[REDACTED]"), "{redacted}");

    // Native Cargo ANSI passes through without a `▸` prefix in Human mode.
    let native = "   \x1b[1;32mCompiling\x1b[0m impromptu v0.0.1";
    assert_eq!(highlight_upgrade_line(tty_theme, native), native);

    // Rich highlighting for banners, Cargo, rustc snippets, diffs, diffstats, paths, and timings.
    let tuning = resolve_fast_cargo_build_with_probe(
        &CargoBuildEnv { os: Some(BuildHostOs::Linux), color: true, ..CargoBuildEnv::default() },
        |_| false,
    );
    let banner = format_upgrade_banner(tty_theme, "git", Some("v0.0.2600"), "v0.0.2606", Some(&tuning));
    assert!(banner.contains('\x1b') && banner.contains("v0.0.2600") && banner.contains("v0.0.2606"));
    assert!(banner.contains("opt=1 (deps 2)"));
    assert_eq!(format_elapsed(Duration::from_millis(420)), "420ms");
    assert_eq!(format_elapsed(Duration::from_millis(12_340)), "12.3s");
    assert_eq!(format_elapsed(Duration::from_secs(125)), "2m 05s");

    let samples = [
        "[imp-install] Building imp from source (/opt/impromptu)...",
        "[imp-install] warning: check /tmp/foo",
        "[imp-install] error: build failed",
        "   Compiling impromptu v0.0.1 (/opt/impromptu/imp)",
        "    Finished `release` profile [optimized] target(s) in 12.34s",
        "warning: unused variable: `x`",
        "error[E0308]: mismatched types",
        "  --> imp/src/cli/upgrade.rs:42:9",
        "  42 |     let mut x = \"hi\"; // note",
        "     |         ^^^ help: prefix with `_`",
        "   = note: `#[warn(unused_variables)]` on by default",
        "Updating 1234567..abcdef0",
        " imp/src/cli/upgrade.rs | 12 ++++++++----",
        " 1 file changed, 8 insertions(+), 4 deletions(-)",
        "@@ -1,2 +1,3 @@",
        "+let fast = true;",
        "-let fast = false;",
        "$ cargo build --release --bin imp",
        "upgrading v0.0.2600 -> v0.0.2606 in 4.2s",
        raw_sgr,
    ];
    for s in samples {
        let styled = highlight_upgrade_line(tty_theme, s);
        assert!(styled.contains('\x1b'), "expected ANSI styling for {s:?}, got {styled:?}");
        for plain_mode in [OutputMode::Plain, OutputMode::Agent] {
            let pt = Theme::new(plain_mode, false, 80, false);
            let out = format_upgrade_log_line(pt, s);
            assert!(!out.contains('\x1b'), "ANSI leaked in {plain_mode:?} for {s:?}: {out:?}");
        }
    }
    let plain_banner = format_upgrade_banner(
        Theme::new(OutputMode::Plain, false, 80, false),
        "git",
        Some("v0.0.2600"),
        "v0.0.2606",
        Some(&tuning),
    );
    assert!(!plain_banner.contains('\x1b'));

    // Stage formatter prints a single `Building` header and omits it on subsequent lines.
    let ev = UpdateStageEvent {
        run_id: "r1".into(),
        stage: UpdateStageKind::Building,
        message: native.into(),
        timestamp_ms: 1,
        slot_id: Some("slot-1".into()),
        step: None,
    };
    let first = format_stage_event(tty_theme, &ev, true, Some(Duration::from_millis(250)));
    assert_eq!(first.len(), 2);
    assert!(first[0].contains("Building") && first[0].contains("+250ms"));
    assert_eq!(first[1], native);
    let second = format_stage_event(tty_theme, &ev, false, None);
    assert_eq!(second, vec![native.to_string()]);
    let plain_ev = format_stage_event(Theme::new(OutputMode::Agent, false, 80, false), &ev, true, None);
    assert_eq!(plain_ev, vec!["[upgrade:Building]    Compiling impromptu v0.0.1"]);
}

#[tokio::test]
async fn upgrade_cli_and_staging_wire_fast_cargo_env_and_ansi_color_end_to_end() {
    use impromptu::supervise::{
        stage_candidate_into_slot_with_color, StepStatus, UpdateStageEvent, UpdateStageKind,
        UpdateStepSignal,
    };

    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let data_dir = tmp.path().join("data");
    let repo_dir = tmp.path().join("repo");
    let fake_bin = tmp.path().join("bin");
    for d in [&cfg_dir, &data_dir, &repo_dir, &fake_bin] {
        fs::create_dir_all(d).unwrap();
    }
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(&cfg_path, "[upgrade]\nenabled = true\nallow_source_build = true\n").unwrap();
    let layout = SuperviseLayout::resolve(Some(&cfg_path), None, Some(&data_dir), None).unwrap();

    // 1. stage_candidate_into_slot_with_color preserves SGR on color=true, keeps error tail plain,
    //    and injects persistent CARGO_TARGET_DIR + fast profile env vars.
    let env_dump = tmp.path().join("stage_env.txt");
    let src = CandidateSource::SourceBuild {
        repo_dir: repo_dir.clone(),
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "printf 'COLOR=%s\\nOPT=%s\\nLTO=%s\\nCGU=%s\\nTARGET=%s\\n' \
                 \"$CARGO_TERM_COLOR\" \"$CARGO_PROFILE_RELEASE_OPT_LEVEL\" \
                 \"$CARGO_PROFILE_RELEASE_LTO\" \"$CARGO_PROFILE_RELEASE_CODEGEN_UNITS\" \
                 \"$CARGO_TARGET_DIR\" > '{}'; \
                 printf '   \\033[1;32mCompiling\\033[0m imp v0.0.1\\n' >&2; exit 2",
                env_dump.display()
            ),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: None,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UpdateStageEvent>();
    let err = stage_candidate_into_slot_with_color(
        &layout,
        "run-color",
        "slot-color",
        &src,
        Duration::from_secs(10),
        true,
        Some(&tx),
    )
    .await
    .expect_err("fake build exits 2");
    drop(tx);
    assert!(!err.contains('\x1b'), "error tail must stay ANSI-free: {err}");
    assert!(err.contains("Compiling imp v0.0.1"), "{err}");
    let mut building = Vec::new();
    let mut step_signals = Vec::new();
    while let Some(ev) = rx.recv().await {
        if let Some(sig) = ev.step {
            step_signals.push(sig);
        }
        if ev.stage == UpdateStageKind::Building {
            building.push(ev.message);
        }
    }
    assert_eq!(building, vec!["   \x1b[1;32mCompiling\x1b[0m imp v0.0.1"]);
    assert!(
        matches!(&step_signals[..], [
            UpdateStepSignal::Started { name: s_name, .. },
            UpdateStepSignal::Finished { timing, .. },
        ] if s_name == "build" && timing.name == "build" && timing.status == StepStatus::Failed),
        "unexpected step signals: {step_signals:?}"
    );
    let dumped = fs::read_to_string(&env_dump).unwrap();
    assert!(dumped.contains("COLOR=always"), "{dumped}");
    assert!(dumped.contains(&format!("TARGET={}", data_dir.join("build-target").display())), "{dumped}");

    // color=false strips ANSI from streamed Building events and sets CARGO_TERM_COLOR=never.
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel::<UpdateStageEvent>();
    let _ = stage_candidate_into_slot_with_color(
        &layout,
        "run-plain",
        "slot-plain",
        &src,
        Duration::from_secs(10),
        false,
        Some(&tx2),
    )
    .await
    .expect_err("fake build exits 2");
    drop(tx2);
    while let Some(ev) = rx2.recv().await {
        assert!(!ev.message.contains('\x1b'), "unexpected ANSI: {:?}", ev.message);
    }
    assert!(fs::read_to_string(&env_dump).unwrap().contains("COLOR=never"));

    // 2. End-to-end `imp upgrade sync` with fake `cargo`, `mold`, and healthy `sccache`.
    for tool in ["sh", "env", "printf"] {
        for dir in ["/usr/bin", "/bin"] {
            let p = Path::new(dir).join(tool);
            if p.is_file() {
                let _ = std::os::unix::fs::symlink(&p, fake_bin.join(tool));
                break;
            }
        }
    }
    let cargo_log = tmp.path().join("cargo_sync.log");
    common::write_executable(
        &fake_bin.join("cargo"),
        &format!(
            "#!/bin/sh\nprintf 'ARGS=%s\\nCOLOR=%s\\nOPT=%s\\nLTO=%s\\nCGU=%s\\nINC=%s\\nWRAP=%s\\nRF=%s\\n' \
             \"$*\" \"$CARGO_TERM_COLOR\" \"$CARGO_PROFILE_RELEASE_OPT_LEVEL\" \
             \"$CARGO_PROFILE_RELEASE_LTO\" \"$CARGO_PROFILE_RELEASE_CODEGEN_UNITS\" \
             \"$CARGO_INCREMENTAL\" \"$RUSTC_WRAPPER\" \"$RUSTFLAGS\" > '{}'\n\
             printf '   \\033[1;32mCompiling\\033[0m impromptu v0.0.2\\n' >&2\n",
            cargo_log.display()
        ),
    );
    common::write_executable(&fake_bin.join("mold"), "#!/bin/sh\nexit 0\n");
    common::write_executable(&fake_bin.join("sccache"), "#!/bin/sh\nexit 0\n");
    let check_sh = tmp.path().join("check.sh");
    common::write_executable(
        &check_sh,
        "#!/bin/sh\nprintf '{\"available\":true,\"current\":\"v0.0.1\",\"latest\":\"v0.0.2\"}\\n'\n",
    );
    let sync_cfg = tmp.path().join("sync.toml");
    fs::write(
        &sync_cfg,
        format!(
            "[upgrade]\nenabled = true\nallow_source_build = true\n\
             [upgrade.detector]\nkind = \"command\"\nargv = [\"/bin/sh\", \"{}\"]\npoll_secs = 60\n\
             [upgrade.updater]\nkind = \"source_build\"\nargv = [\"cargo\", \"build\", \"--release\", \"--bin\", \"imp\"]\n\
             [upgrade.autoreload]\nkind = \"noop\"\n",
            check_sh.display()
        ),
    )
    .unwrap();

    let imp_bin = common::find_imp_binary();
    let run_sync = |extra_args: &[&str], extra_env: &[(&str, &str)]| {
        let mut cmd = Command::new(&imp_bin);
        cmd.env_clear()
            .env("HOME", tmp.path())
            .env("PATH", &fake_bin)
            .env("TERM", "xterm-256color")
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .args(["--config", sync_cfg.to_str().unwrap(), "upgrade", "sync"])
            .args(extra_args);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().expect("spawn imp upgrade sync")
    };

    // Human (forced color): --color always, CARGO_TERM_COLOR=always, fast flags, ANSI preserved.
    let out_color = run_sync(&[], &[("FORCE_COLOR", "1")]);
    assert!(out_color.status.success(), "{}", String::from_utf8_lossy(&out_color.stderr));
    let log = fs::read_to_string(&cargo_log).unwrap();
    assert!(log.contains("COLOR=always") && log.contains("--color always"), "{log}");
    assert!(log.contains(r#"profile.release.package."*".opt-level=2"#), "{log}");
    assert!(log.contains("OPT=1\nLTO=off\nCGU=256\nINC=0\n"), "{log}");
    assert!(log.contains(&format!("WRAP={}\n", fake_bin.join("sccache").display())), "{log}");
    if cfg!(target_os = "linux") {
        assert!(log.contains("RF=-C link-arg=-fuse-ld=mold\n"), "{log}");
    }
    let stderr_c = String::from_utf8_lossy(&out_color.stderr);
    let stdout_c = String::from_utf8_lossy(&out_color.stdout);
    assert!(stderr_c.contains("\x1b[1;32mCompiling\x1b[0m"), "{stderr_c:?}");
    assert!(stderr_c.contains("v0.0.1") && stderr_c.contains("v0.0.2"), "{stderr_c:?}");
    assert!(!stderr_c.contains('\r'), "forced-color pipe must not emit spinner CR: {stderr_c:?}");
    assert!(stderr_c.contains("Compiled imp (release, opt=1, lto=off)"), "{stderr_c:?}");
    assert!(stdout_c.contains('\x1b') && stdout_c.contains("upgrade sync: applied"), "{stdout_c:?}");
    for expected in ["upgrade summary", "v0.0.1", "v0.0.2", "cargo", "Total", "Reload"] {
        assert!(stdout_c.contains(expected), "missing {expected:?} in {stdout_c:?}");
    }

    // NO_COLOR=1, --json, --agent, and plain non-TTY all emit zero ANSI, zero CR, and --color never.
    for (label, args, envs) in [
        ("non-tty", &[][..], &[][..]),
        ("NO_COLOR=1", &[][..], &[("FORCE_COLOR", "1"), ("NO_COLOR", "1")][..]),
        ("--json", &["--json"][..], &[("FORCE_COLOR", "1")][..]),
        ("--agent", &["--agent"][..], &[("FORCE_COLOR", "1")][..]),
    ] {
        let out = run_sync(args, envs);
        let so = String::from_utf8_lossy(&out.stdout);
        let se = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{label} failed: stdout={so} stderr={se}");
        assert!(!so.contains('\x1b'), "{label} stdout leaked ANSI: {so:?}");
        assert!(!se.contains('\x1b'), "{label} stderr leaked ANSI: {se:?}");
        assert!(!so.contains('\r') && !se.contains('\r'), "{label} leaked CR: so={so:?} se={se:?}");
        if matches!(label, "--json" | "--agent") {
            assert!(se.is_empty(), "{label} stderr must stay silent: {se:?}");
            let v: Value = serde_json::from_str(&so).expect("pure JSON stdout");
            assert_eq!(v["changed"], true);
            assert_eq!(v["deferred_busy"], false);
            assert_eq!(v["busy_agents"], serde_json::json!([]));
            assert!(v["candidate"].is_object());
            assert_eq!(v["new_rev"], "v0.0.2");
            assert_eq!(v["reloaded"], true);
            assert!(v["total_elapsed_ms"].is_u64(), "{v}");
            let names: Vec<&str> = v["steps"]
                .as_array()
                .expect("steps array")
                .iter()
                .filter_map(|s| s["name"].as_str())
                .collect();
            assert_eq!(names, vec!["check", "cargo"], "{v}");
        } else {
            assert!(so.contains("upgrade summary:") && so.contains("Total: "), "{label}: {so}");
            assert!(se.contains("[upgrade] Compiled imp (release, opt=1, lto=off) ("), "{se}");
        }
        let l = fs::read_to_string(&cargo_log).unwrap();
        assert!(l.contains("COLOR=never") && l.contains("--color never"), "{label}: {l}");
    }

    // 3. Multi-phase `--head` sync (fetch -> frontend -> cargo -> install) + binary size,
    //    and silent custom command falling back to a single `apply` step.
    let fake_target = tmp.path().join("installed_imp");
    fs::write(&fake_target, vec![b'x'; 2_500]).unwrap();
    let head_sh = tmp.path().join("fake_head.sh");
    common::write_executable(
        &head_sh,
        "#!/bin/sh\n\
         printf '[imp-install] Updating managed Impromptu checkout in /opt/src...\\n'\n\
         printf 'Unpacking objects: 100%% (3/3), done.\\n'\n\
         printf '[imp-install] Fetched source (0.4s)\\n'\n\
         printf '[imp-install] Building frontend...\\n'\n\
         printf '[imp-install] Building imp from source (/opt/src)...\\n'\n\
         printf '   Compiling impromptu v0.0.2 (/opt/src/imp)\\n'\n\
         printf '    Finished `release` profile [optimized] target(s) in 1.2s\\n'\n\
         printf '[imp-install] Compiled imp (1.2s)\\n'\n\
         printf '[imp-install] Installing imp to /opt/bin...\\n'\n\
         printf '[imp-install] Installed binary (0.1s)\\n'\n",
    );
    let head_cfg = tmp.path().join("head_sync.toml");
    fs::write(
        &head_cfg,
        format!(
            "[upgrade]\nenabled = true\nchannel = \"head\"\nallow_source_build = true\n\
             [upgrade.detector]\nkind = \"command\"\nargv = [\"/bin/sh\", \"{}\"]\npoll_secs = 60\n\
             [upgrade.updater]\nkind = \"source_build\"\nargv = [\"/bin/sh\", \"{}\"]\n\
             reload_target = \"{}\"\n\
             [upgrade.autoreload]\nkind = \"noop\"\n",
            check_sh.display(),
            head_sh.display(),
            fake_target.display()
        ),
    )
    .unwrap();
    let head_json = Command::new(&imp_bin)
        .env_clear()
        .env("HOME", tmp.path())
        .env("PATH", &fake_bin)
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .args(["--config", head_cfg.to_str().unwrap(), "upgrade", "--json"])
        .output()
        .unwrap();
    assert!(head_json.status.success(), "{}", String::from_utf8_lossy(&head_json.stderr));
    let hv: Value = serde_json::from_slice(&head_json.stdout).unwrap();
    let h_names: Vec<&str> =
        hv["steps"].as_array().unwrap().iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(h_names, vec!["check", "fetch", "frontend", "cargo", "install"], "{hv}");

    let head_plain = Command::new(&imp_bin)
        .env_clear()
        .env("HOME", tmp.path())
        .env("PATH", &fake_bin)
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .args(["--config", head_cfg.to_str().unwrap(), "upgrade"])
        .output()
        .unwrap();
    assert!(head_plain.status.success(), "{}", String::from_utf8_lossy(&head_plain.stderr));
    let hp_out = String::from_utf8_lossy(&head_plain.stdout);
    assert!(hp_out.contains("Mode: source (--head) (release, "), "{hp_out}");
    assert!(hp_out.contains("Binary: 2.5 KB"), "{hp_out}");
    assert!(hp_out.contains("Reload: Not running"), "{hp_out}");

    let quiet_cfg = tmp.path().join("quiet_sync.toml");
    fs::write(
        &quiet_cfg,
        format!(
            "[upgrade]\nenabled = true\nallow_source_build = true\n\
             [upgrade.detector]\nkind = \"command\"\nargv = [\"/bin/sh\", \"{}\"]\npoll_secs = 60\n\
             [upgrade.updater]\nkind = \"command\"\nargv = [\"/bin/sh\", \"-c\", \"exit 0\"]\n\
             [upgrade.autoreload]\nkind = \"noop\"\n",
            check_sh.display()
        ),
    )
    .unwrap();
    let quiet_json = Command::new(&imp_bin)
        .env_clear()
        .env("HOME", tmp.path())
        .env("PATH", &fake_bin)
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .args(["--config", quiet_cfg.to_str().unwrap(), "upgrade", "sync", "--json"])
        .output()
        .unwrap();
    assert!(quiet_json.status.success(), "{}", String::from_utf8_lossy(&quiet_json.stderr));
    let qv: Value = serde_json::from_slice(&quiet_json.stdout).unwrap();
    let q_names: Vec<&str> =
        qv["steps"].as_array().unwrap().iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(q_names, vec!["check", "apply"], "{qv}");
}

#[tokio::test]
async fn oss_default_update_checker_github_releases_opt_out_and_readiness() {
    use impromptu::supervise::{
        apply_oss_default_release_detector, build_oss_version_update_overlay,
        enrich_runtime_oss_version_json, enrich_version_json_bytes,
        evaluate_release_apply_readiness, is_unstamped_dev_version, load_server_upgrade_config,
        read_cached_update_catalog, release_tag_is_newer, scrub_update_probe_error,
        update_status_cache_path, write_cached_update_catalog,
    };
    use impromptu_services::auto_update::{
        build_catalog_snapshot_from_probe, BuildInfo, CatalogProbeInput, DetectorConfig,
        GitHubReleaseDetector, UpdateDetector, UpdateSourceMode, UpgradeConfig, VersionUpdateState,
        DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_RELEASE_REPO,
    };

    let tmp = tempfile::Builder::new()
        .prefix("imp-oss-upd-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir");
    let cfg_dir = tmp.path().join("cfg");
    let cfg_path = cfg_dir.join("config.toml");
    let state_dir = tmp.path().join("state");
    let bin_dir = tmp.path().join("bin");
    let exe_path = bin_dir.join("imp");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(&cfg_path, "").unwrap();
    write_exec(&exe_path, "#!/bin/sh\nexit 0\n");

    let layout = SuperviseLayout::from_dirs(
        cfg_dir.clone(),
        Some(cfg_path.clone()),
        state_dir.clone(),
        state_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );
    let base_ver_json = br#"{"build_id":"0.0.2690-abc","server_version":"0.0.2690","server_update":null,"ui_version":"abc","asset_manifest_hash":"abc","read_only":false,"plugins":[]}"#;

    // 1. Downstream/library callers default to opt-out (never auto-enable GitHub Releases).
    assert!(!impromptu::oss_default_update_checker_enabled());
    assert!(enrich_runtime_oss_version_json(base_ver_json, Some(&cfg_path)).is_none());
    let lib_cfg = load_server_upgrade_config(Some(&cfg_path), &layout, false).unwrap();
    assert!(lib_cfg.detector.is_none());

    // 2. Empty config.toml (no [upgrade], no install.toml) with OSS default enabled.
    let oss_cfg = load_server_upgrade_config(Some(&cfg_path), &layout, true).unwrap();
    assert!(oss_cfg.enabled);
    assert_eq!(oss_cfg.mode, None, "must keep mode unset for --repo and non-cloud installs");
    assert!(oss_cfg.require_source_build_allowed().is_ok());
    assert_eq!(
        oss_cfg.detector,
        Some(DetectorConfig::GithubRelease {
            repo: DEFAULT_GITHUB_RELEASE_REPO.into(),
            api_base: DEFAULT_GITHUB_API_BASE.into(),
            poll_secs: oss_cfg.poll_secs,
        })
    );

    let (init_summary, init_cat) =
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&exe_path))
            .expect("default overlay");
    assert!(init_cat.is_none(), "cold boot omits catalog until first probe");
    let init_bytes =
        enrich_version_json_bytes(base_ver_json, "0.0.2690", Some((&init_summary, None))).unwrap();
    let init_v: Value = serde_json::from_slice(&init_bytes).unwrap();
    assert_eq!(init_v["server_update"]["configured"], true);
    assert_eq!(init_v["server_update"]["status"], "unknown");
    assert_eq!(init_v["server_update"]["channel"], "github");
    assert_eq!(init_v["server_update"]["can_check"], true);
    assert_eq!(init_v["server_update"]["can_apply"], true);
    assert!(init_v.get("catalog").is_none());

    // 3. Mock GitHub Releases API: v0.0.2690 -> v0.0.2707, up_to_date, 500, 403, malformed, offline.
    let release_url = "https://github.com/danielsuo/impromptu/releases/tag/v0.0.2707";
    let mode = Arc::new(Mutex::new("ok"));
    let mode_c = Arc::clone(&mode);
    let gh_srv = LoopbackServer::start_handler(move |req| {
        if req.path != "/repos/danielsuo/impromptu/releases/latest" {
            return Resp::err(404, "not found");
        }
        match *mode_c.lock().unwrap() {
            "ok" => Resp::ok(json!({
                "tag_name": "v0.0.2707",
                "name": "Fix mobile typing and self-update",
                "html_url": release_url,
                "draft": false,
                "prerelease": false,
            })),
            "500" => Resp::err(500, "upstream failure"),
            "403" => Resp::err(403, "API rate limit exceeded"),
            "malformed" => Resp::raw(200, "application/json", "{not-json"),
            _ => Resp::err(500, "unexpected"),
        }
    })
    .await;

    let det = GitHubReleaseDetector::with_api_base(DEFAULT_GITHUB_RELEASE_REPO, &gh_srv.base_url)
        .unwrap()
        .with_current_version("0.0.2690");
    let cand = det.probe().await.expect("probe ok").expect("update candidate");
    assert_eq!(cand.current_rev.as_deref(), Some("0.0.2690"));
    assert_eq!(cand.target_rev, "0.0.2707");
    assert_eq!(cand.metadata["release_url"], release_url);

    let mut build_info = BuildInfo::current(1, None);
    build_info.version = "0.0.2690".into();
    let snap = build_catalog_snapshot_from_probe(
        &oss_cfg,
        CatalogProbeInput {
            detector_channel: Some(det.channel()),
            probed: true,
            candidate: Some(&cand),
            build_info: build_info.clone(),
            packages: Vec::new(),
            checked_at_ms: 1_700_000_000_000,
            read_only: false,
        },
    );
    write_cached_update_catalog(&layout, &snap).expect("write cache");
    let cache_mode = fs::metadata(update_status_cache_path(&layout)).unwrap().permissions().mode();
    assert_eq!(cache_mode & 0o777, 0o600);

    let (upd_summary, upd_cat) =
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&exe_path))
            .expect("cached overlay");
    let upd_bytes = enrich_version_json_bytes(
        base_ver_json,
        "0.0.2690",
        Some((&upd_summary, upd_cat.as_ref())),
    )
    .unwrap();
    let upd_v: Value = serde_json::from_slice(&upd_bytes).unwrap();
    assert_eq!(upd_v["server_update"]["status"], "update_available");
    assert_eq!(upd_v["server_update"]["available"], true);
    assert_eq!(upd_v["server_update"]["current_version"], "0.0.2690");
    assert_eq!(upd_v["server_update"]["available_version"], "0.0.2707");
    assert_eq!(upd_v["server_update"]["can_check"], true);
    assert_eq!(upd_v["server_update"]["can_apply"], true);
    assert_eq!(upd_v["catalog"]["mode"], "release_artifact");
    assert_eq!(upd_v["catalog"]["server"]["release_url"], release_url);
    assert_eq!(upd_v["catalog"]["server"]["can_apply"], true);
    assert!(upd_v["catalog"]["server"]["disabled_reason"].is_null());
    assert_eq!(upd_v["checked_at_ms"], 1_700_000_000_000_i64);

    // Same version is up_to_date, stale cache is invalidated, and downgrades are ignored.
    let det_same =
        GitHubReleaseDetector::with_api_base(DEFAULT_GITHUB_RELEASE_REPO, &gh_srv.base_url)
            .unwrap()
            .with_current_version("0.0.2707");
    assert!(det_same.probe().await.expect("probe same").is_none());
    assert!(read_cached_update_catalog(&layout, "0.0.2707").is_none());
    assert!(release_tag_is_newer("v0.0.2707", "0.0.2690"));
    assert!(!release_tag_is_newer("v0.0.2690", "0.0.2707"));
    assert!(!release_tag_is_newer("v0.0.2707", "0.0.2707"));

    // 4. Readiness guards: dev builds, non-imp binary, read-only binary dir, read-only slots dir.
    for dev_ver in ["0.0.0", "0.0.1", "v0.0.1", "0.0.1-dev"] {
        assert!(is_unstamped_dev_version(dev_ver));
        let r = evaluate_release_apply_readiness(
            &oss_cfg,
            dev_ver,
            Some(&exe_path),
            None,
            &layout.slots_dir,
        );
        assert!(!r.can_apply, "{dev_ver}");
        assert!(r.disabled_reason.unwrap().contains("Unstamped local dev build"));
    }
    assert!(!is_unstamped_dev_version("0.0.2690"));

    let custom_bin = bin_dir.join("custom-agent");
    write_exec(&custom_bin, "#!/bin/sh\nexit 0\n");
    let custom_r = evaluate_release_apply_readiness(
        &oss_cfg,
        "0.0.2690",
        Some(&custom_bin),
        None,
        &layout.slots_dir,
    );
    assert!(!custom_r.can_apply);
    assert!(custom_r.disabled_reason.unwrap().contains("not a standard imp release binary"));

    let ro_bin_dir = tmp.path().join("ro-bin");
    let ro_exe = ro_bin_dir.join("imp");
    fs::create_dir_all(&ro_bin_dir).unwrap();
    write_exec(&ro_exe, "#!/bin/sh\nexit 0\n");
    set_mode(&ro_bin_dir, 0o555);
    let (ro_summary, ro_cat) =
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&ro_exe))
            .expect("ro overlay");
    set_mode(&ro_bin_dir, 0o755);
    assert!(ro_summary.can_check);
    assert!(!ro_summary.can_apply);
    let ro_reason = ro_cat.unwrap().server.disabled_reason.expect("disabled_reason");
    assert!(ro_reason.contains("not writable"), "{ro_reason}");
    assert!(!ro_reason.contains(&ro_bin_dir.display().to_string()), "must not leak host path");

    let ro_slots_parent = tmp.path().join("ro-state");
    fs::create_dir_all(&ro_slots_parent).unwrap();
    set_mode(&ro_slots_parent, 0o555);
    let ro_slots_r = evaluate_release_apply_readiness(
        &oss_cfg,
        "0.0.2690",
        Some(&exe_path),
        None,
        &ro_slots_parent.join("slots"),
    );
    set_mode(&ro_slots_parent, 0o755);
    assert!(!ro_slots_r.can_apply);
    assert!(ro_slots_r.disabled_reason.unwrap().contains("not writable"));

    // 5. Explicit opt-out and custom overrides stay untouched.
    fs::write(&cfg_path, "[upgrade]\nenabled = false\n").unwrap();
    assert!(
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&exe_path))
            .is_none()
    );
    let off_v: Value =
        serde_json::from_slice(&enrich_version_json_bytes(&upd_bytes, "0.0.2690", None).unwrap())
            .unwrap();
    assert!(off_v["server_update"].is_null());
    assert!(off_v.get("catalog").is_none());
    for mut override_cfg in [
        UpgradeConfig { enabled: false, ..UpgradeConfig::default() },
        UpgradeConfig { mode: Some(UpdateSourceMode::SourceCheckout), ..UpgradeConfig::default() },
        UpgradeConfig { channel: "head".into(), ..UpgradeConfig::default() },
        UpgradeConfig { check_cmd: Some(vec!["true".into()]), ..UpgradeConfig::default() },
        UpgradeConfig { apply_cmd: Some(vec!["true".into()]), ..UpgradeConfig::default() },
        UpgradeConfig {
            release_base_url: Some("https://mirror.example.com/releases".into()),
            ..UpgradeConfig::default()
        },
    ] {
        assert!(!apply_oss_default_release_detector(&mut override_cfg));
        assert!(override_cfg.detector.is_none());
    }
    fs::write(
        &cfg_path,
        "[upgrade]\nrelease_base_url = \"https://mirror.example.com/releases\"\n",
    )
    .unwrap();
    let mirror_cfg = load_server_upgrade_config(Some(&cfg_path), &layout, true).unwrap();
    assert!(mirror_cfg.detector.is_none());
    assert_eq!(
        impromptu::supervise::resolve_release_base_url(&mirror_cfg),
        "https://mirror.example.com/releases"
    );
    let (mirror_sum, _) =
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&exe_path))
            .expect("custom release_base_url mirror stays configured");
    assert_eq!(mirror_sum.channel, "release");
    assert!(mirror_sum.can_check && mirror_sum.can_apply);
    fs::write(&cfg_path, "").unwrap();

    // 6. HTTP 500, 403, malformed JSON, and offline errors fail gracefully without breaking /api/version.
    for bad in ["500", "403", "malformed"] {
        *mode.lock().unwrap() = bad;
        let err = det.probe().await.expect_err(bad);
        let scrubbed = scrub_update_probe_error(&err);
        assert!(!scrubbed.is_empty());
    }
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let offline_det = GitHubReleaseDetector::with_api_base(
        DEFAULT_GITHUB_RELEASE_REPO,
        &format!("http://{closed_addr}"),
    )
    .unwrap()
    .with_current_version("0.0.2690");
    let offline_err = offline_det.probe().await.expect_err("offline probe");
    let mut err_snap = build_catalog_snapshot_from_probe(
        &oss_cfg,
        CatalogProbeInput {
            detector_channel: Some("github"),
            probed: true,
            candidate: None,
            build_info,
            packages: Vec::new(),
            checked_at_ms: 1_700_000_001_000,
            read_only: false,
        },
    );
    err_snap.server.status = VersionUpdateState::Error;
    err_snap.server.summary = Some(scrub_update_probe_error(&offline_err));
    write_cached_update_catalog(&layout, &err_snap).unwrap();
    let (err_sum, err_cat) =
        build_oss_version_update_overlay(Some(&cfg_path), &layout, "0.0.2690", Some(&exe_path))
            .expect("error overlay");
    assert_eq!(err_sum.status, VersionUpdateState::Error);
    assert!(err_sum.can_check);
    assert!(err_cat.is_some());

    // Symlinked cache file is rejected fail-closed.
    let cache_path = update_status_cache_path(&layout);
    let moved = tmp.path().join("moved_cache.json");
    fs::rename(&cache_path, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &cache_path).unwrap();
    assert!(read_cached_update_catalog(&layout, "0.0.2690").is_none());
}

#[tokio::test]
async fn oss_default_release_apply_sha256_mismatch_fail_closed_and_valid_swap() {
    use impromptu::supervise::{
        apply_oss_release_update, load_server_upgrade_config, OssReleaseApplyError,
        OssReleaseApplyRequest,
    };

    let tmp = tempfile::Builder::new()
        .prefix("imp-oss-app-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir");
    let cfg_dir = tmp.path().join("cfg");
    let cfg_path = cfg_dir.join("config.toml");
    let state_dir = tmp.path().join("state");
    let install_dir = tmp.path().join("bin");
    let installed_imp = install_dir.join("imp");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&install_dir).unwrap();
    fs::write(&cfg_path, "").unwrap();

    let src_imp = common::find_imp_binary();
    fs::copy(&src_imp, &installed_imp).unwrap();
    set_mode(&installed_imp, 0o755);
    let orig_sha = sha256_hex(&fs::read(&installed_imp).unwrap());

    let backing = tmp.path().join("imp-backing");
    fs::copy(&src_imp, &backing).unwrap();
    set_mode(&backing, 0o755);

    let layout = SuperviseLayout::from_dirs(
        cfg_dir,
        Some(cfg_path.clone()),
        state_dir.clone(),
        state_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );
    let cfg = load_server_upgrade_config(Some(&cfg_path), &layout, true).unwrap();

    // 1. Unstamped dev build and read-only binary dir fail closed before any network call.
    let dev_err = apply_oss_release_update(OssReleaseApplyRequest {
        cfg: &cfg,
        layout: &layout,
        cfg_path: Some(&cfg_path),
        current_version: "0.0.1",
        exe_path: Some(&installed_imp),
        cli_target: Some(&installed_imp),
        release_base_url_override: Some("http://127.0.0.1:1"),
        target_rev: Some("0.0.2707"),
        soak_secs: Some(0),
        force: false,
    })
    .await
    .expect_err("dev build must refuse apply");
    match dev_err {
        OssReleaseApplyError::Failed(msg) => {
            assert!(msg.contains("pipeline") && msg.contains("Unstamped local dev build"), "{msg}");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    set_mode(&install_dir, 0o555);
    let ro_err = apply_oss_release_update(OssReleaseApplyRequest {
        cfg: &cfg,
        layout: &layout,
        cfg_path: Some(&cfg_path),
        current_version: "0.0.2690",
        exe_path: Some(&installed_imp),
        cli_target: Some(&installed_imp),
        release_base_url_override: Some("http://127.0.0.1:1"),
        target_rev: Some("0.0.2707"),
        soak_secs: Some(0),
        force: false,
    })
    .await
    .expect_err("read-only binary dir must refuse apply");
    set_mode(&install_dir, 0o755);
    assert!(matches!(ro_err, OssReleaseApplyError::Failed(ref m) if m.contains("not writable")), "{ro_err:?}");

    // 2. Mock release archive v0.0.2707 with bad SHA256SUMS first, then good SHA256SUMS.
    let tag = "v0.0.2707";
    let triple = current_release_archive_triple().expect("triple");
    let pkg_name = format!("imp-{tag}-{triple}");
    let archive_name = format!("{pkg_name}.tar.gz");
    let wrapper = format!(
        "#!/bin/sh\nset -eu\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n  echo 'imp 0.0.2707'\n  exit 0\nfi\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--build-info\" ]; then\n  echo '{{\"name\":\"imp\",\"version\":\"0.0.2707\",\"build_rev\":\"{tag}\"}}'\n  exit 0\nfi\nexec '{}' \"$@\"\n",
        backing.display()
    );
    let root_dir = format!("{pkg_name}/");
    let build_info_name = format!("{pkg_name}/BUILD_INFO");
    let license_name = format!("{pkg_name}/LICENSE");
    let readme_name = format!("{pkg_name}/README.md");
    let bin_dir = format!("{pkg_name}/bin/");
    let entry_name = format!("{pkg_name}/bin/imp");
    let build_info = format!("version={tag}\ntarget={triple}\n");
    let tgz = build_tar_gz(&[
        TarEntry { name: &root_dir, mode: 0o755, typeflag: b'5', linkname: "", data: &[] },
        TarEntry { name: &build_info_name, mode: 0o644, typeflag: b'0', linkname: "", data: build_info.as_bytes() },
        TarEntry { name: &license_name, mode: 0o644, typeflag: b'0', linkname: "", data: b"MIT\n" },
        TarEntry { name: &readme_name, mode: 0o644, typeflag: b'0', linkname: "", data: b"# Impromptu\n" },
        TarEntry { name: &bin_dir, mode: 0o755, typeflag: b'5', linkname: "", data: &[] },
        TarEntry { name: &entry_name, mode: 0o755, typeflag: b'0', linkname: "", data: wrapper.as_bytes() },
    ]);
    let format_release_sums = |target_sha: &str| {
        let mut lines = Vec::new();
        for t in [
            "aarch64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
        ] {
            let name = format!("imp-{tag}-{t}.tar.gz");
            let sha = if name == archive_name { target_sha.to_string() } else { "b".repeat(64) };
            lines.push(format!("{sha}  {name}"));
        }
        if !lines.iter().any(|l| l.ends_with(&archive_name)) {
            lines.push(format!("{target_sha}  {archive_name}"));
        }
        for extra in [
            "install.sh",
            "azuredeploy.json",
            "cloud-init.bundle.json",
            "cloudformation.yaml",
            "manifest.json",
        ] {
            lines.push(format!("{}  {extra}", "c".repeat(64)));
        }
        format!("{}\n", lines.join("\n"))
    };
    let good_sums = format_release_sums(&sha256_hex(&tgz));
    let bad_sums = format_release_sums(&"0".repeat(64));
    let assets = Arc::new(Mutex::new(HashMap::from([
        ("/latest/download/SHA256SUMS".to_string(), good_sums.as_bytes().to_vec()),
        (format!("/download/{tag}/SHA256SUMS"), bad_sums.as_bytes().to_vec()),
        (format!("/download/{tag}/{archive_name}"), tgz),
    ])));
    let (base_url, srv_handle) = start_binary_release_server(Arc::clone(&assets)).await;

    // Mismatched target_rev fails with InvalidTarget.
    let wrong_rev = apply_oss_release_update(OssReleaseApplyRequest {
        cfg: &cfg,
        layout: &layout,
        cfg_path: Some(&cfg_path),
        current_version: "0.0.2690",
        exe_path: Some(&installed_imp),
        cli_target: Some(&installed_imp),
        release_base_url_override: Some(&base_url),
        target_rev: Some("0.0.9999"),
        soak_secs: Some(0),
        force: false,
    })
    .await
    .expect_err("wrong target_rev must fail");
    assert!(matches!(wrong_rev, OssReleaseApplyError::InvalidTarget(_)), "{wrong_rev:?}");

    // SHA-256 mismatch aborts fail-closed without touching live binary or leaving staging dirs.
    let bad_err = apply_oss_release_update(OssReleaseApplyRequest {
        cfg: &cfg,
        layout: &layout,
        cfg_path: Some(&cfg_path),
        current_version: "0.0.2690",
        exe_path: Some(&installed_imp),
        cli_target: Some(&installed_imp),
        release_base_url_override: Some(&base_url),
        target_rev: Some("0.0.2707"),
        soak_secs: Some(0),
        force: false,
    })
    .await
    .expect_err("SHA-256 mismatch must fail");
    assert!(
        matches!(bad_err, OssReleaseApplyError::Failed(ref m) if m.contains("SHA-256 mismatch")),
        "{bad_err:?}"
    );
    assert!(!fs::symlink_metadata(&installed_imp).unwrap().file_type().is_symlink());
    assert_eq!(sha256_hex(&fs::read(&installed_imp).unwrap()), orig_sha);
    assert!(!layout.current_slot_link().exists());
    let leftover: Vec<_> = fs::read_dir(&layout.slots_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("staging-"))
        .collect();
    assert!(leftover.is_empty(), "leftover staging dirs: {leftover:?}");
    let fail_tail = impromptu::supervise::read_upgrade_log_tail(&layout, 40);
    assert!(
        fail_tail.iter().any(|l| l.contains("[staging] probing release update")),
        "missing probe log line: {fail_tail:?}"
    );
    assert!(
        fail_tail.iter().any(|l| l.contains(&format!("downloading and verifying {archive_name}"))),
        "missing download log line: {fail_tail:?}"
    );
    assert!(
        fail_tail.iter().any(|l| l.contains("[failed]") && l.contains("SHA-256 mismatch")),
        "missing SHA-256 failure log line: {fail_tail:?}"
    );

    // Valid SHA-256 applies v0.0.2707 and atomically links installed CLI binary.
    assets
        .lock()
        .unwrap()
        .insert(format!("/download/{tag}/SHA256SUMS"), good_sums.as_bytes().to_vec());
    let applied = apply_oss_release_update(OssReleaseApplyRequest {
        cfg: &cfg,
        layout: &layout,
        cfg_path: Some(&cfg_path),
        current_version: "0.0.2690",
        exe_path: Some(&installed_imp),
        cli_target: Some(&installed_imp),
        release_base_url_override: Some(&base_url),
        target_rev: Some("0.0.2707"),
        soak_secs: Some(0),
        force: false,
    })
    .await
    .expect("valid release apply");
    assert!(applied.changed);
    assert_eq!(applied.target_rev.as_deref(), Some("v0.0.2707"));
    assert_eq!(applied.slot_id.as_deref(), Some("slot-v0.0.2707"));
    assert_eq!(
        fs::canonicalize(&installed_imp).unwrap(),
        fs::canonicalize(layout.current_slot_link().join("bin/imp")).unwrap()
    );
    let ver_out = Command::new(&installed_imp).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ver_out.stdout).trim(), "imp 0.0.2707");
    srv_handle.abort();
}

#[tokio::test]
async fn oss_default_imp_up_version_endpoint_and_upgrade_status_e2e() {
    use impromptu_store::{CommitMeta, CommitOp, Handle};

    let tmp = tempfile::Builder::new()
        .prefix("imp-oss-e2e-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir");
    let home = tmp.path().join("h");
    let cfg_home = tmp.path().join("c");
    let cfg_dir = cfg_home.join("impromptu");
    let cfg_path = cfg_dir.join("config.toml");
    let state_home = tmp.path().join("s");
    let data_dir = tmp.path().join("custom-data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    fs::write(&cfg_path, "").unwrap();

    let triple = current_release_archive_triple().expect("triple");
    let mock_tag = "v99.0.0";
    let good_sums = format!("{}  imp-{mock_tag}-{triple}.tar.gz\n", "a".repeat(64));
    let mode = Arc::new(Mutex::new("ok"));
    let mode_c = Arc::clone(&mode);
    let rel_srv = LoopbackServer::start_handler(move |req| {
        if req.path != "/latest/download/SHA256SUMS" {
            return Resp::err(404, "not found");
        }
        match *mode_c.lock().unwrap() {
            "ok" => Resp::raw(200, "text/plain", good_sums.clone()),
            "500" => Resp::err(500, "server error"),
            "malformed" => Resp::raw(200, "text/plain", "not-a-valid-sha256sums\n"),
            _ => Resp::err(500, "unexpected"),
        }
    })
    .await;

    let imp_bin = common::find_imp_binary();
    let stderr_log = tmp.path().join("triad.stderr.log");
    let mut cmd = Command::new(&imp_bin);
    cmd.env("HOME", &home)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .env("XDG_STATE_HOME", &state_home)
        .env("IMP_RELEASE_BASE_URL", &rel_srv.base_url)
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
        .stderr(Stdio::from(fs::File::create(&stderr_log).unwrap()));
    for key in [
        "IMP_CONFIG_PATH",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_SOCKET",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
        "IMP_INSTALL_DIR",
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
    let ui_url = ready["ui_url"].as_str().expect("ui_url").to_string();
    let ui_addr: std::net::SocketAddr = ui_url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .expect("parse ui addr");
    let store_url = ready["store_url"].as_str().expect("store_url").to_string();
    let layout = SuperviseLayout::from_dirs(
        cfg_dir.clone(),
        Some(cfg_path.clone()),
        data_dir.clone(),
        data_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );

    let check_res = tokio::spawn(async move {
        // 1. Fresh GET /api/version exposes a configured checker immediately (no [upgrade] block).
        let ver0 = common::http::raw_http(ui_addr, "GET", "/api/version", &[], None).await;
        assert_eq!(ver0.status, 200, "{}", ver0.body());
        assert!(ver0.headers.to_ascii_lowercase().contains("vary: cookie, authorization"));
        assert!(ver0.headers.to_ascii_lowercase().contains("cache-control: no-store"));
        let v0: Value = serde_json::from_str(ver0.body()).unwrap();
        let server_ver = v0["server_version"].as_str().expect("server_version").to_string();
        assert!(
            impromptu::supervise::release_tag_is_newer(mock_tag, &server_ver),
            "mock tag {mock_tag} must be newer than running server_version {server_ver}"
        );
        let is_unstamped = impromptu::supervise::is_unstamped_dev_version(&server_ver);
        assert_eq!(v0["server_update"]["configured"], true, "{v0}");
        assert_eq!(v0["server_update"]["can_check"], true, "{v0}");
        assert_eq!(v0["server_update"]["channel"], "release", "{v0}");

        // Helper dispatching `upgrade.status { probe: true }` just like versions.ts checkUpdates().
        let store = connect_supervise_http_store(&layout, &store_url).await.expect("connect store");
        let dispatch_probe = |cmd_id: &'static str| {
            let s = store.clone();
            tokio::task::spawn_blocking(move || {
                let now_ms = i64::try_from(impromptu::supervise::now_epoch_ms()).unwrap();
                s.commit_with_meta(
                    &Caller::new("human:owner"),
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(cmd_id.into()),
                            tags: vec!["agent_command".into(), "status:queued".into()],
                            owner: "human:owner".into(),
                            body: json!({
                                "op": "upgrade.status",
                                "door": "read",
                                "params": { "probe": true },
                                "expires_at_ms": now_ms + 60_000,
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "human:owner".into(),
                            src: cmd_id.into(),
                            dst: Handle::Agent("lead".into()),
                            kind: Some("assigned_to".into()),
                        },
                    ],
                    CommitMeta::default(),
                )
                .expect("queue upgrade.status");
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                loop {
                    let node = s.node_get(cmd_id).expect("node_get").expect("cmd node");
                    if node.has_tag("status:succeeded") {
                        return node.body["result"].clone();
                    }
                    if node.has_tag("status:failed") {
                        panic!("upgrade.status failed: {:?}", node.body);
                    }
                    assert!(std::time::Instant::now() < deadline, "timed out waiting for {cmd_id}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };

        // 2. Check Now detects the newer mock tag and updates both Store catalog and GET /api/version.
        let res_ok = dispatch_probe("cmd:oss-upd-ok").await.unwrap();
        assert_eq!(res_ok["ok"], true, "{res_ok}");
        assert_eq!(res_ok["available"], true, "{res_ok}");
        assert_eq!(res_ok["catalog"]["mode"], "release_artifact");
        assert_eq!(res_ok["catalog"]["server"]["status"], "update_available");
        assert_eq!(res_ok["catalog"]["server"]["available_version"], mock_tag);
        assert_eq!(res_ok["catalog"]["server"]["can_check"], true);
        let can_apply = res_ok["catalog"]["server"]["can_apply"].as_bool().expect("can_apply bool");
        if is_unstamped {
            assert!(!can_apply, "{res_ok}");
            assert!(res_ok["catalog"]["server"]["disabled_reason"]
                .as_str()
                .is_some_and(|r| r.contains("Unstamped local dev build")));
        } else if can_apply {
            assert!(res_ok["catalog"]["server"]["disabled_reason"].is_null(), "{res_ok}");
        } else {
            assert!(
                res_ok["catalog"]["server"]["disabled_reason"]
                    .as_str()
                    .is_some_and(|r| !r.contains("Unstamped local dev build")),
                "{res_ok}"
            );
        }

        let ver1 = common::http::raw_http(ui_addr, "GET", "/api/version", &[], None).await;
        assert_eq!(ver1.status, 200);
        let v1: Value = serde_json::from_str(ver1.body()).unwrap();
        assert_eq!(v1["server_update"]["status"], "update_available", "{v1}");
        assert_eq!(v1["server_update"]["available_version"], mock_tag, "{v1}");
        assert_eq!(v1["server_update"]["can_apply"], can_apply, "{v1}");
        assert_eq!(v1["catalog"]["mode"], "release_artifact", "{v1}");
        assert_eq!(
            v1["catalog"]["server"]["disabled_reason"],
            res_ok["catalog"]["server"]["disabled_reason"],
            "{v1}"
        );

        // 3. HTTP 500 and malformed responses fail gracefully without breaking GET /api/version.
        for (bad_mode, cid) in [("500", "cmd:oss-upd-500"), ("malformed", "cmd:oss-upd-bad")] {
            *mode.lock().unwrap() = bad_mode;
            let res_bad = dispatch_probe(cid).await.unwrap();
            assert_eq!(res_bad["ok"], true, "{res_bad}");
            assert_eq!(res_bad["catalog"]["server"]["status"], "error", "{res_bad}");
            assert!(res_bad["probe_error"].as_str().is_some_and(|s| !s.is_empty()));
            let ver_bad = common::http::raw_http(ui_addr, "GET", "/api/version", &[], None).await;
            assert_eq!(ver_bad.status, 200);
            let vb: Value = serde_json::from_str(ver_bad.body()).unwrap();
            assert_eq!(vb["server_update"]["status"], "error", "{vb}");
            assert_eq!(vb["server_update"]["can_check"], true, "{vb}");
        }

        // 3b. Exact browser-shaped `upgrade.apply` (approval node + cmd node with timeout_ms=300_000):
        //     without `assigned_to -> agent:lead` it stays queued; with the edge it passes OneWay
        //     approval (never E_APPROVAL_REQUIRED), fails deterministically (unstamped dev build on
        //     0.0.1, HTTP 404 on /download/v99.0.0/SHA256SUMS when stamped), and returns redacted
        //     `error.details.logs` + `upgrade.status` `logs` (never leaked on GET /api/version).
        *mode.lock().unwrap() = "ok";
        let s_apply = store.clone();
        let (unaddressed_tags, failed_apply_body, status_no_probe) =
            tokio::task::spawn_blocking(move || {
                let now_ms = i64::try_from(impromptu::supervise::now_epoch_ms()).unwrap();
                let params = json!({ "target_rev": "99.0.0", "force": false });
                let params_sha = sha256_hex(br#"{"force":false,"target_rev":"99.0.0"}"#);
                let submit_apply = |suffix: &str, with_edge: bool| {
                    let cmd_id = format!("cmd:{suffix}");
                    let appr_id = format!("approval:{suffix}");
                    let mut ops = vec![
                        CommitOp::PutNode {
                            id: Some(appr_id.clone()),
                            tags: vec!["approval".into(), "status:approved".into()],
                            owner: "human:owner".into(),
                            body: json!({
                                "command_id": cmd_id,
                                "op": "upgrade.apply",
                                "params_sha256": params_sha,
                                "approved_by": "human:owner",
                                "approved_at_ms": now_ms,
                                "expires_at_ms": now_ms + 300_000,
                            }),
                        },
                        CommitOp::PutNode {
                            id: Some(cmd_id.clone()),
                            tags: vec![
                                "agent_command".into(),
                                "status:queued".into(),
                                "op:upgrade.apply".into(),
                            ],
                            owner: "human:owner".into(),
                            body: json!({
                                "op": "upgrade.apply",
                                "door": "one_way",
                                "params": params,
                                "client_op_id": suffix,
                                "expires_at_ms": now_ms + 300_000,
                                "timeout_ms": 300_000,
                                "approval": {
                                    "approval_ref": appr_id,
                                    "approved_by": "human:owner",
                                    "approved_at_ms": now_ms,
                                },
                            }),
                        },
                    ];
                    if with_edge {
                        ops.push(CommitOp::PutEdge {
                            actor: "human:owner".into(),
                            src: cmd_id.clone(),
                            dst: Handle::Agent("lead".into()),
                            kind: Some("assigned_to".into()),
                        });
                    }
                    s_apply
                        .commit_with_meta(
                            &Caller::new("human:owner"),
                            &[],
                            &ops,
                            CommitMeta::default(),
                        )
                        .expect("commit upgrade.apply");
                    cmd_id
                };
                let no_edge_id = submit_apply("oss-apply-no-edge", false);
                let with_edge_id = submit_apply("oss-apply-with-edge", true);
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                let failed_body = loop {
                    let node = s_apply.node_get(&with_edge_id).expect("get").expect("node");
                    if node.has_tag("status:failed") {
                        break node.body;
                    }
                    assert!(
                        !node.has_tag("status:succeeded"),
                        "expected deterministic failure without /download archive: {:?}",
                        node.body
                    );
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for {with_edge_id}"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                };
                let no_edge_node = s_apply.node_get(&no_edge_id).expect("get").expect("node");

                let st_id = "cmd:oss-upd-logs";
                s_apply
                    .commit_with_meta(
                        &Caller::new("human:owner"),
                        &[],
                        &[
                            CommitOp::PutNode {
                                id: Some(st_id.into()),
                                tags: vec!["agent_command".into(), "status:queued".into()],
                                owner: "human:owner".into(),
                                body: json!({
                                    "op": "upgrade.status",
                                    "door": "read",
                                    "params": { "probe": false },
                                    "expires_at_ms": now_ms + 60_000,
                                }),
                            },
                            CommitOp::PutEdge {
                                actor: "human:owner".into(),
                                src: st_id.into(),
                                dst: Handle::Agent("lead".into()),
                                kind: Some("assigned_to".into()),
                            },
                        ],
                        CommitMeta::default(),
                    )
                    .expect("queue upgrade.status probe=false");
                let st_res = loop {
                    let node = s_apply.node_get(st_id).expect("get").expect("node");
                    if node.has_tag("status:succeeded") {
                        break node.body["result"].clone();
                    }
                    assert!(std::time::Instant::now() < deadline, "timed out waiting for {st_id}");
                    std::thread::sleep(Duration::from_millis(50));
                };
                (no_edge_node.tags, failed_body, st_res)
            })
            .await
            .unwrap();
        assert!(
            unaddressed_tags.iter().any(|t| t == "status:queued"),
            "unaddressed upgrade.apply must remain skipped/queued: {unaddressed_tags:?}"
        );
        assert_eq!(
            failed_apply_body["error"]["code"], "E_HANDLER_FAILED",
            "{failed_apply_body}"
        );
        let err_logs = failed_apply_body["error"]["details"]["logs"]
            .as_array()
            .expect("error.details.logs array");
        assert!(
            err_logs.iter().any(|v| v.as_str().is_some_and(|s| s.contains("[failed]"))),
            "expected [failed] line in error.details.logs: {failed_apply_body}"
        );
        let st_logs = status_no_probe["logs"].as_array().expect("upgrade.status logs array");
        assert!(
            st_logs.iter().any(|v| v.as_str().is_some_and(|s| s.contains("[failed]"))),
            "expected [failed] line in upgrade.status logs: {status_no_probe}"
        );
        let ver_after_fail = common::http::raw_http(ui_addr, "GET", "/api/version", &[], None).await;
        let vaf: Value = serde_json::from_str(ver_after_fail.body()).unwrap();
        assert!(vaf.get("logs").is_none(), "GET /api/version must not expose upgrade.log: {vaf}");

        // 4. Explicit `[upgrade] enabled = false` cleanly disables GET /api/version server_update.
        fs::write(&cfg_path, "[upgrade]\nenabled = false\n").unwrap();
        let ver_off = common::http::raw_http(ui_addr, "GET", "/api/version", &[], None).await;
        assert_eq!(ver_off.status, 200);
        let vo: Value = serde_json::from_str(ver_off.body()).unwrap();
        assert!(vo["server_update"].is_null(), "{vo}");
        assert!(vo.get("catalog").is_none(), "{vo}");

        // 5. Standalone `imp ui` with empty config.toml and NO IMP_RELEASE_BASE_URL defaults to
        //    the `github` channel with zero outbound HTTP probes.
        let plain_cfg = cfg_dir.join("plain.toml");
        fs::write(&plain_cfg, "").unwrap();
        let mut ui_child = Command::new(&imp_bin)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .env_remove("IMP_RELEASE_BASE_URL")
            .env_remove("IMP_UPGRADE_SUPERVISOR_SOCK")
            .env_remove("IMP_CONFIG_PATH")
            .args([
                "--config",
                plain_cfg.to_str().unwrap(),
                "--output-format",
                "jsonl",
                "ui",
                "--listen",
                "127.0.0.1:0",
                "--endpoint",
                &format!("primary={store_url}"),
                "--default-state",
                "primary",
                "--same-origin-proxy",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn plain imp ui");
        let ui_out = ui_child.stdout.take().unwrap();
        let plain_addr: std::net::SocketAddr = tokio::task::spawn_blocking(move || {
            for line in BufReader::new(ui_out).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    if v["event"] == "listening" {
                        return v["addr"].as_str().unwrap().parse().unwrap();
                    }
                }
            }
            panic!("plain imp ui exited before listening");
        })
        .await
        .unwrap();
        let plain_ver = common::http::raw_http(plain_addr, "GET", "/api/version", &[], None).await;
        let _ = ui_child.kill();
        let _ = ui_child.wait();
        assert_eq!(plain_ver.status, 200, "{}", plain_ver.body());
        let pv: Value = serde_json::from_str(plain_ver.body()).unwrap();
        assert_eq!(pv["server_update"]["configured"], true, "{pv}");
        assert_eq!(pv["server_update"]["channel"], "github", "{pv}");
        assert_eq!(pv["server_update"]["status"], "unknown", "{pv}");
        assert_eq!(pv["server_update"]["can_check"], true, "{pv}");
        assert!(pv.get("catalog").is_none(), "{pv}");
    })
    .await;

    let _ = send_supervise_request(&sock_path, &SuperviseRequest::Shutdown).await;
    let _ = tokio::task::spawn_blocking(move || {
        let _ = child.wait();
    })
    .await;
    if let Err(err) = check_res {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[tokio::test]
async fn release_yml_tarball_layout_and_upgrade_log_tail_parity() {
    use impromptu::supervise::{
        read_upgrade_log_tail, stage_release_channel_archive, ReleaseChannelDownloadSpec,
        MAX_UPGRADE_LOG_TAIL_LINES,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_dir = tmp.path().join("cfg");
    let data_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    let layout = SuperviseLayout::from_dirs(
        cfg_dir,
        None,
        data_dir.clone(),
        data_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );

    // Exact `release.yml` layouts: macOS omits directory entries (0x30 only); Linux includes
    // root and `bin/` directory entries (0x35) alongside BUILD_INFO, LICENSE, README.md, bin/imp.
    let tag = "v0.0.2716";
    let mac_pkg = format!("imp-{tag}-aarch64-apple-darwin");
    let mac_bi = format!("{mac_pkg}/BUILD_INFO");
    let mac_lic = format!("{mac_pkg}/LICENSE");
    let mac_rd = format!("{mac_pkg}/README.md");
    let mac_bin = format!("{mac_pkg}/bin/imp");
    let mac_tgz = build_tar_gz(&[
        TarEntry { name: &mac_bi, mode: 0o644, typeflag: b'0', linkname: "", data: b"version=v0.0.2716\n" },
        TarEntry { name: &mac_lic, mode: 0o644, typeflag: b'0', linkname: "", data: b"MIT\n" },
        TarEntry { name: &mac_rd, mode: 0o644, typeflag: b'0', linkname: "", data: b"# Impromptu\n" },
        TarEntry { name: &mac_bin, mode: 0o755, typeflag: b'0', linkname: "", data: b"#!/bin/sh\necho mac\n" },
    ]);

    let lin_pkg = format!("imp-{tag}-x86_64-unknown-linux-gnu");
    let lin_root = format!("{lin_pkg}/");
    let lin_bi = format!("{lin_pkg}/BUILD_INFO");
    let lin_lic = format!("{lin_pkg}/LICENSE");
    let lin_rd = format!("{lin_pkg}/README.md");
    let lin_bdir = format!("{lin_pkg}/bin/");
    let lin_bin = format!("{lin_pkg}/bin/imp");
    let lin_tgz = build_tar_gz(&[
        TarEntry { name: &lin_root, mode: 0o755, typeflag: b'5', linkname: "", data: &[] },
        TarEntry { name: &lin_bi, mode: 0o644, typeflag: b'0', linkname: "", data: b"version=v0.0.2716\n" },
        TarEntry { name: &lin_lic, mode: 0o644, typeflag: b'0', linkname: "", data: b"MIT\n" },
        TarEntry { name: &lin_rd, mode: 0o644, typeflag: b'0', linkname: "", data: b"# Impromptu\n" },
        TarEntry { name: &lin_bdir, mode: 0o755, typeflag: b'5', linkname: "", data: &[] },
        TarEntry { name: &lin_bin, mode: 0o755, typeflag: b'0', linkname: "", data: b"#!/bin/sh\necho linux\n" },
    ]);

    let dummy = "d".repeat(64);
    let sums = format!(
        "{}  {mac_pkg}.tar.gz\n\
         {dummy}  imp-{tag}-aarch64-unknown-linux-gnu.tar.gz\n\
         {}  {lin_pkg}.tar.gz\n\
         {dummy}  install.sh\n\
         {dummy}  azuredeploy.json\n\
         {dummy}  cloud-init.bundle.json\n\
         {dummy}  cloudformation.yaml\n\
         {dummy}  manifest.json\n",
        sha256_hex(&mac_tgz),
        sha256_hex(&lin_tgz),
    );
    let assets = Arc::new(Mutex::new(HashMap::from([
        (format!("/download/{tag}/SHA256SUMS"), sums.into_bytes()),
        (format!("/download/{tag}/{mac_pkg}.tar.gz"), mac_tgz),
        (format!("/download/{tag}/{lin_pkg}.tar.gz"), lin_tgz),
    ])));
    let (base_url, srv_handle) = start_binary_release_server(assets).await;

    for (idx, triple) in ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"].into_iter().enumerate() {
        let spec = ReleaseChannelDownloadSpec {
            release_base_url: base_url.clone(),
            tag: tag.to_string(),
            target_triple: triple.to_string(),
            signing_pubkey_path: None,
            max_archive_bytes: 512 * 1024 * 1024,
            allow_loopback_http: true,
            timeout: Duration::from_secs(15),
        };
        let (staged, manifest) = stage_release_channel_archive(
            &layout,
            &format!("parity-{idx}"),
            &format!("slot-{tag}-{idx}"),
            &spec,
        )
        .await
        .unwrap_or_else(|e| panic!("stage {triple} failed: {e}"));
        assert_eq!(manifest.version.as_deref(), Some("0.0.2716"));
        assert!(staged.join("bin/imp").is_file());
        assert!(!staged.join("README.md").exists());
    }
    srv_handle.abort();

    // upgrade.log tail: bounds to 40 lines / 8 KiB, strips ANSI, redacts secrets & URI passwords,
    // and rejects symlinks.
    fs::create_dir_all(&layout.logs_dir).unwrap();
    let log_path = layout.logs_dir.join("upgrade.log");
    let mut content = String::new();
    for i in 0..80 {
        content.push_str(&format!("line-{i:02} {}\n", "p".repeat(120)));
    }
    content.push_str("\x1b[31m[failed]\x1b[0m Bearer secretTok999 https://user:pass123@example.com/r https://u2:pa\x1b[0mss456@example.com/s\n");
    fs::write(&log_path, &content).unwrap();
    let tail = read_upgrade_log_tail(&layout, 100);
    assert_eq!(tail.len(), MAX_UPGRADE_LOG_TAIL_LINES);
    let last = tail.last().expect("last line");
    assert!(last.starts_with("[failed]"), "{last}");
    assert!(!last.contains("\x1b"), "{last}");
    assert!(!last.contains("secretTok999"), "{last}");
    assert!(!last.contains("pass123"), "{last}");
    assert!(!last.contains("pass456"), "ANSI-split URI password leaked: {last}");
    assert!(tail.iter().all(|l| l.starts_with("line-") || l.starts_with("[failed]")), "{tail:?}");

    #[cfg(unix)]
    {
        let secret_target = tmp.path().join("outside.txt");
        fs::write(&secret_target, "must-not-read\n").unwrap();
        fs::remove_file(&log_path).unwrap();
        std::os::unix::fs::symlink(&secret_target, &log_path).unwrap();
        assert!(read_upgrade_log_tail(&layout, 40).is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn upgrade_sync_head_channel_syncs_slots_and_reloads_live_supervisor() {
    use impromptu::supervise::{
        atomic_symlink_replace, ensure_initial_slot_seeded_from, read_slot_symlink, INITIAL_SLOT_ID,
    };
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    let tmp = tempfile::Builder::new()
        .prefix("imp-sync-slot-")
        .tempdir_in("/tmp")
        .expect("short /tmp dir");
    let cfg_dir = tmp.path().join("cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let state_dir = xdg_state.join("impromptu");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let cfg_path = cfg_dir.join("config.toml");
    let installed_bin = bin_dir.join("imp");
    let avail_flag = tmp.path().join("avail.json");
    let next_payload = tmp.path().join("next_bin.txt");
    let check_sh = tmp.path().join("check.sh");
    let build_sh = tmp.path().join("build.sh");

    common::write_executable(&check_sh, &format!("#!/bin/sh\ncat '{}'\n", avail_flag.display()));
    common::write_executable(
        &build_sh,
        &format!(
            "#!/bin/sh\nset -e\ntmp='{}.tmp'\ncp '{}' \"$tmp\"\nchmod 0755 \"$tmp\"\nmv -f \"$tmp\" '{}'\n",
            installed_bin.display(),
            next_payload.display(),
            installed_bin.display(),
        ),
    );
    let write_cfg = |explicit_noop: bool| {
        let reload_block = if explicit_noop {
            "[upgrade.autoreload]\nkind = \"noop\"\n"
        } else {
            ""
        };
        fs::write(
            &cfg_path,
            format!(
                "[upgrade]\nenabled = true\nchannel = \"head\"\nallow_source_build = true\n\
                 [upgrade.detector]\nkind = \"command\"\nargv = [\"/bin/sh\", \"{}\"]\npoll_secs = 60\n\
                 [upgrade.updater]\nkind = \"source_build\"\nargv = [\"/bin/sh\", \"{}\"]\nreload_target = \"{}\"\n\
                 {reload_block}",
                check_sh.display(),
                build_sh.display(),
                installed_bin.display(),
            ),
        )
        .unwrap();
    };
    write_cfg(false);

    let layout = SuperviseLayout::from_dirs(
        cfg_dir.clone(),
        Some(cfg_path.clone()),
        state_dir.clone(),
        state_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );
    fs::create_dir_all(&layout.run_dir).unwrap();

    // Seed slot-initial with v0.0.2713 binary.
    common::write_executable(&installed_bin, "#!/bin/sh\necho 0.0.2713\n");
    assert_eq!(ensure_initial_slot_seeded_from(&layout, &installed_bin).unwrap(), INITIAL_SLOT_ID);

    let spawn_fake_supervisor = |sock_path: PathBuf, slots_dir: PathBuf| {
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind fake supervise.sock");
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let seen_c = Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                if BufReader::new(r).read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(line.trim()).expect("valid request json");
                let op = req["op"].as_str().unwrap_or("").to_string();
                seen_c.lock().unwrap().push(req.clone());
                let resp = match op.as_str() {
                    "status" => json!({ "ok": true, "op": "status", "phase": "running", "ready": true }),
                    "reload" => json!({ "ok": true, "op": "reload", "active_slot": "slot-initial" }),
                    "apply_update" => {
                        let slot = req["slot_id"].as_str().unwrap_or("slot-applied").to_string();
                        let bin_src = PathBuf::from(req["bin_path"].as_str().expect("bin_path"));
                        let dst_dir = slots_dir.join(&slot).join("bin");
                        fs::create_dir_all(&dst_dir).unwrap();
                        fs::copy(&bin_src, dst_dir.join("imp")).unwrap();
                        atomic_symlink_replace(Path::new(&slot), &slots_dir.join("current")).unwrap();
                        json!({ "ok": true, "op": "apply_update", "active_slot": slot })
                    }
                    other => json!({ "ok": false, "error": format!("unexpected op {other}") }),
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                let _ = w.write_all(&out).await;
            }
        });
        (seen, handle)
    };

    let imp_bin = common::find_imp_binary();
    let run_sync = |extra: Vec<&'static str>| {
        let imp = imp_bin.clone();
        let home = tmp.path().to_path_buf();
        let xs = xdg_state.clone();
        let cp = cfg_path.clone();
        let bd = bin_dir.clone();
        tokio::task::spawn_blocking(move || {
            Command::new(&imp)
                .env_clear()
                .env("HOME", &home)
                .env("PATH", "/usr/bin:/bin")
                .env("XDG_STATE_HOME", &xs)
                .env("IMP_INSTALL_DIR", &bd)
                .args(["--config", cp.to_str().unwrap(), "upgrade", "sync"])
                .args(extra)
                .output()
                .expect("run imp upgrade sync")
        })
    };

    // 1. Default head channel (autoreload unset -> NoopAutoreloader) with slot-initial + live
    //    supervisor MUST refresh slot-initial/bin/imp and send SuperviseRequest::Reload.
    let (seen1, sup1) = spawn_fake_supervisor(layout.supervise_sock.clone(), layout.slots_dir.clone());
    fs::write(
        &avail_flag,
        r#"{"available":true,"current":"0010003d","latest":"5e95bb6d23e22fd3304499c1d99887e9366c2723"}"#,
    )
    .unwrap();
    fs::write(&next_payload, "#!/bin/sh\necho 0.0.2743\n").unwrap();
    let out1 = run_sync(vec![]).await.unwrap();
    sup1.abort();
    let _ = fs::remove_file(&layout.supervise_sock);
    assert!(
        out1.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    let slot_init_bin = fs::read_to_string(layout.slots_dir.join("slot-initial/bin/imp")).unwrap();
    assert!(slot_init_bin.contains("0.0.2743"), "slot-initial stayed stale: {slot_init_bin}");
    let ops1: Vec<String> = seen1
        .lock()
        .unwrap()
        .iter()
        .filter_map(|v| v["op"].as_str().map(str::to_string))
        .collect();
    assert!(ops1.iter().any(|o| o == "reload"), "expected reload request, got {ops1:?}");
    assert!(
        String::from_utf8_lossy(&out1.stdout).contains("reloaded=true"),
        "{}",
        String::from_utf8_lossy(&out1.stdout)
    );

    // 2. Explicit `[upgrade.autoreload] kind = "noop"` opts out of reloading and reports reloaded=false.
    write_cfg(true);
    let (seen2, sup2) = spawn_fake_supervisor(layout.supervise_sock.clone(), layout.slots_dir.clone());
    fs::write(&next_payload, "#!/bin/sh\necho 0.0.2744\n").unwrap();
    let out2 = run_sync(vec![]).await.unwrap();
    sup2.abort();
    let _ = fs::remove_file(&layout.supervise_sock);
    assert!(out2.status.success(), "{}", String::from_utf8_lossy(&out2.stderr));
    let ops2: Vec<String> = seen2
        .lock()
        .unwrap()
        .iter()
        .filter_map(|v| v["op"].as_str().map(str::to_string))
        .collect();
    assert!(!ops2.iter().any(|o| o == "reload" || o == "apply_update"), "got {ops2:?}");
    assert!(
        String::from_utf8_lossy(&out2.stdout).contains("reloaded=false"),
        "{}",
        String::from_utf8_lossy(&out2.stdout)
    );

    // 3. Already-pulled drift (detector says available=false, installed_bin is 0.0.2744 while
    //    slot-initial is still 0.0.2743) reconciles slot-initial and reloads live supervisor.
    write_cfg(false);
    fs::write(&avail_flag, r#"{"available":false}"#).unwrap();
    let (seen3, sup3) = spawn_fake_supervisor(layout.supervise_sock.clone(), layout.slots_dir.clone());
    let out3 = run_sync(vec!["--json"]).await.unwrap();
    sup3.abort();
    let _ = fs::remove_file(&layout.supervise_sock);
    assert!(out3.status.success(), "{}", String::from_utf8_lossy(&out3.stderr));
    let v3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(v3["slot_synced"], "slot-initial", "{v3}");
    assert_eq!(v3["reloaded"], true, "{v3}");
    assert!(
        fs::read_to_string(layout.slots_dir.join("slot-initial/bin/imp"))
            .unwrap()
            .contains("0.0.2744")
    );
    assert!(seen3.lock().unwrap().iter().any(|v| v["op"] == "reload"));

    // 4. Promoted slot (`slot-v0.0.2713`) offline promotes a new slot and preserves LKG untouched.
    let promoted_dir = layout.slots_dir.join("slot-v0.0.2713/bin");
    fs::create_dir_all(&promoted_dir).unwrap();
    common::write_executable(&promoted_dir.join("imp"), "#!/bin/sh\necho 0.0.2713-rel\n");
    atomic_symlink_replace(Path::new("slot-v0.0.2713"), &layout.current_slot_link()).unwrap();
    fs::write(
        &avail_flag,
        r#"{"available":true,"current":"5e95bb6d","latest":"56f7fdca09ce583fc01b5bfd1d587523dd5d0d35"}"#,
    )
    .unwrap();
    fs::write(&next_payload, "#!/bin/sh\necho 0.0.2749\n").unwrap();
    let out4 = run_sync(vec!["--json"]).await.unwrap();
    assert!(out4.status.success(), "{}", String::from_utf8_lossy(&out4.stderr));
    let cur4 = read_slot_symlink(&layout.current_slot_link()).unwrap().unwrap();
    assert_eq!(cur4, "slot-sync-56f7fdca09ce");
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("slot-v0.0.2713"));
    assert!(fs::read_to_string(promoted_dir.join("imp")).unwrap().contains("0.0.2713-rel"));
    assert!(
        fs::read_to_string(layout.slots_dir.join(&cur4).join("bin/imp"))
            .unwrap()
            .contains("0.0.2749")
    );

    // 5. Promoted slot with live supervisor delegates to SuperviseRequest::ApplyUpdate { bin_path }.
    let (seen5, sup5) = spawn_fake_supervisor(layout.supervise_sock.clone(), layout.slots_dir.clone());
    fs::write(
        &avail_flag,
        r#"{"available":true,"current":"56f7fdca","latest":"abcdef0123456789abcdef0123456789abcdef01"}"#,
    )
    .unwrap();
    fs::write(&next_payload, "#!/bin/sh\necho 0.0.2750\n").unwrap();
    let out5 = run_sync(vec!["--json"]).await.unwrap();
    sup5.abort();
    let _ = fs::remove_file(&layout.supervise_sock);
    assert!(out5.status.success(), "{}", String::from_utf8_lossy(&out5.stderr));
    let apply_req = seen5
        .lock()
        .unwrap()
        .iter()
        .find(|v| v["op"] == "apply_update")
        .cloned()
        .expect("expected apply_update request on promoted slot");
    assert_eq!(apply_req["bin_path"], installed_bin.to_str().unwrap());
    assert_eq!(apply_req["slot_id"], "slot-sync-abcdef012345");
    assert_eq!(
        read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(),
        Some("slot-sync-abcdef012345")
    );
}


