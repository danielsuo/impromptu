//! End-to-end behavioral suite for `Self-Update U6a`
//! (`specs/self-update-and-hot-reload.md` §2.3, §8 `T-UPD-01`..`T-UPD-07`,
//! `T-UPD-09`, `T-UPD-11`, §9 `U6`).
//!
//! Note: `T-UPD-08` (browser CDP unified prompt/defer UX) lives in `U5`
//! (`packages/workbench/ui/`).

use agent_test_common as common;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu::pkg::archive::extract_package_archive;
use impromptu::pkg::{
    disable_target, enable_target, install_package, validate_package_dir,
    verify_installed_package, ImpUiManifestValidator, InstallOpts, PkgPaths, ToggleOpts,
    ValidateOpts,
};
use impromptu::resolve_static_bind_addrs;
use impromptu::supervise::{
    authorize_imp_tool, bootstrap_zero_config, canonical_action_params_sha256,
    complete_update_journal, connect_supervise_http_store, emit_rollback_inbox_node,
    exposed_imp_package_tools, is_slot_quarantined, now_epoch_ms, open_sqlite_store_at,
    prepare_self_update, promote_slot_with_wal, read_self_update_lease_status, read_slot_symlink,
    send_supervise_request, CandidateSource, ImpCallerRole, ImpPackageToolHost, ImpToolCaller,
    ImpToolErrorCode, OneWayToolApproval, PreviewBounds, PreviewManager, PreviewStartRequest,
    SelfUpdateLeaseGuard, SelfUpdateOpts, SuperviseLayout, SuperviseRequest, UpdateStageEvent,
    UpdateStageKind, IMP_PACKAGE_NAME, IMP_PACKAGE_TOOLS, IMP_TOOL_SLOT_ADDR,
    UPDATE_ROLLED_BACK_ATTENTION,
};
use impromptu_agents::{
    drain_active_turns_for_maintenance, enqueue_queued_input, ensure_turn_start_allowed,
    list_maintenance_parked_turn_ids, mark_queued_input_placed, read_maintenance_state,
    rehydrate_after_maintenance, set_maintenance_draining, ActiveTurnDrainHandle, AgentCommandNode,
    AgentCommandSpec, AgentCommandStatus, OnAbortPolicy, OneWayApproval, QueuedInputSpec,
    QueuedInputStatus, StoreTurnJournal, E_APPROVAL_REQUIRED,
};
use impromptu_core::pkg::{sha256_hex_bytes, PkgErrorCode, TrustRing};
use impromptu_core::tool::DoorClass as CoreDoorClass;
use impromptu_services::auto_update::{
    build_catalog_snapshot_from_probe, current_release_target_triple,
    read_update_catalog_from_store, sign_release_manifest, sync_update_catalog_to_store,
    verify_release_artifact_bytes, BuildInfo, CatalogProbeInput, ReleaseArtifactTarget,
    ReleaseManifest, UpdateCandidate, UpgradeConfig,
};
use impromptu_store::{
    sha256_hex_json, Caller, CommitOp, Handle, NodeQuery, Store, DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_store_http::{BearerToken, HttpStoreBackend, HttpStoreClientConfig};
use impromptu_turn::{
    canonical_json_sha256, ActiveToolIntent, DoorClass as TurnDoorClass, DurableTurnSession,
    MaintenanceMode, RecoveryPollConfig, ToolReplaySafety, TurnJournal, TurnLeaseError, TurnPhase,
    E_EXECUTION_UNKNOWN, PARK_REASON_SELF_UPDATE_DRAIN,
};
use reqwest::{redirect::Policy, Client, StatusCode, Url};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::mpsc as tokio_mpsc;
use tokio_util::sync::CancellationToken;

const OWNER_PRINCIPAL: &str = "human:owner";
const AGENT_LEAD: &str = "agent:lead";
const WORKER_A: &str = "agent:worker-a";
const WORKER_B: &str = "agent:worker-b";

const STRIPPED_ENV_KEYS: &[&str] = &[
    "IMP_CONFIG_PATH",
    "IMP_STORE_PATH",
    "IMP_STORE_TARGET",
    "IMP_STORE_SOCKET",
    "IMP_UI_TOKEN",
    "IMP_UI_AUTH_TOKEN",
];

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

fn test_layout(root: &Path) -> SuperviseLayout {
    let cfg_dir = root.join("primary_config/impromptu");
    let state_dir = root.join("primary_state/impromptu");
    let store_path = state_dir.join("store.db");
    SuperviseLayout::from_dirs(cfg_dir, None, state_dir, store_path, "127.0.0.1".into(), 0)
}

fn walk_find_suffix(root: &Path, suffix: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.ends_with(suffix) && path.is_file() {
                return Some(path);
            }
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    None
}

fn locate_packages_imp_dir() -> PathBuf {
    let rel = Path::new("packages/imp/package.toml");
    let md = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    for base in md.iter().chain(cwd.iter()) {
        for anc in base.ancestors() {
            let cand = anc.join(rel);
            if cand.is_file() {
                return cand.parent().expect("package.toml parent").to_path_buf();
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = walk_find_suffix(Path::new(&srcdir), rel) {
            return found.parent().expect("package.toml parent").to_path_buf();
        }
    }
    panic!("could not locate packages/imp/package.toml in workspace or runfiles");
}

/// Copies `packages/imp` into `dst` as regular files (dereferencing test-runner
/// runfile symlinks while preserving executable bits and skipping `BUILD`).
fn materialize_packages_imp(dst: &Path) -> PathBuf {
    fn copy_tree(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).expect("create dst dir");
        for entry in fs::read_dir(src).expect("read src dir") {
            let entry = entry.expect("dir entry");
            let name = entry.file_name();
            if name == "BUILD" || name == "BUILD.bazel" {
                continue;
            }
            let sp = entry.path();
            let dp = dst.join(&name);
            let meta = fs::metadata(&sp).expect("stat src (follow runfile symlink)");
            if meta.is_dir() {
                copy_tree(&sp, &dp);
            } else if meta.is_file() {
                fs::copy(&sp, &dp).expect("copy package file");
                let mode = if meta.permissions().mode() & 0o111 != 0 { 0o755 } else { 0o644 };
                fs::set_permissions(&dp, fs::Permissions::from_mode(mode)).expect("chmod copy");
            }
        }
    }
    let src = locate_packages_imp_dir();
    copy_tree(&src, dst);
    dst.to_path_buf()
}

fn staging_dirs(slots_dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(slots_dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("staging-").then_some(n)
        })
        .collect();
    out.sort();
    out
}

fn create_slot_with_exe(layout: &SuperviseLayout, dir_name: &str, tag: &str) -> PathBuf {
    let dir = layout.slots_dir.join(dir_name);
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create slot bin dir");
    let imp_bin = bin_dir.join("imp");
    common::write_executable(&imp_bin, &format!("#!/bin/sh\necho '{tag}'\nexit 0\n"));
    dir
}

fn pid_is_alive(pid: u32) -> bool {
    let stat_path = PathBuf::from(format!("/proc/{pid}/stat"));
    let Ok(stat) = fs::read_to_string(stat_path) else {
        return false;
    };
    // Treat reaped zombies (`Z`) as dead as well.
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z")
}

async fn install_and_enable_imp_pkg(pkg_src: &Path, pkg_paths: &PkgPaths) {
    let opts = InstallOpts {
        source: pkg_src.display().to_string(),
        yes: true,
        local: true,
        replace_builtin: true,
        caller_is_owner: true,
        ..Default::default()
    };
    let rep = install_package(pkg_paths, &opts, Some(&ImpUiManifestValidator), None)
        .await
        .expect("install packages/imp");
    assert_eq!(rep.name, IMP_PACKAGE_NAME);
    assert!(!rep.enabled, "packages/imp must install disabled by default");
    enable_target(pkg_paths, IMP_PACKAGE_NAME, &ToggleOpts::default())
        .expect("enable packages/imp");
}

struct LiveTriad {
    imp_bin: PathBuf,
    home: PathBuf,
    cfg_home: PathBuf,
    state_home: PathBuf,
    data_dir: PathBuf,
    layout: SuperviseLayout,
    sock_path: PathBuf,
    store_url: String,
    ui_url: String,
    stderr_log: PathBuf,
    child: Child,
}

impl LiveTriad {
    fn spawn(root: &Path, data_dir: PathBuf, imp_bin: PathBuf) -> Self {
        let home = root.join("home");
        let cfg_home = root.join("xdg_config");
        let state_home = root.join("xdg_state");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&cfg_home).expect("mkdir cfg_home");
        fs::create_dir_all(&state_home).expect("mkdir state_home");

        let stderr_log = root.join("triad.stderr.log");
        let stderr_file = fs::File::create(&stderr_log).expect("create stderr log");
        let mut cmd = Command::new(&imp_bin);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("XDG_STATE_HOME", &state_home)
            .args([
                "--output-format",
                "jsonl",
                "up",
                "--data-dir",
                data_dir.to_str().expect("utf8 data_dir"),
                "--port",
                "0",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        for key in STRIPPED_ENV_KEYS {
            cmd.env_remove(key);
        }

        let mut child = cmd.spawn().expect("spawn imp up");
        let stdout = child.stdout.take().expect("triad stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    let _ = tx.send(v);
                }
            }
        });

        let deadline = Instant::now() + Duration::from_secs(60);
        let ready = loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(rem) {
                Ok(v) if v["event"] == "triad_ready" => break v,
                Ok(_) => continue,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let err_txt = fs::read_to_string(&stderr_log).unwrap_or_default();
                    panic!("imp up did not reach triad_ready: {e}; stderr={err_txt}");
                }
            }
        };

        let sock_path = PathBuf::from(ready["supervise_sock"].as_str().expect("supervise_sock"));
        let store_url = ready["store_url"].as_str().expect("store_url").to_string();
        let ui_url = ready["ui_url"].as_str().expect("ui_url").to_string();
        let layout = SuperviseLayout::from_dirs(
            cfg_home.join("impromptu"),
            None,
            data_dir.clone(),
            data_dir.join("store.db"),
            "127.0.0.1".into(),
            0,
        );
        Self {
            imp_bin,
            home,
            cfg_home,
            state_home,
            data_dir,
            layout,
            sock_path,
            store_url,
            ui_url,
            stderr_log,
            child,
        }
    }

    fn cli_cmd(&self) -> Command {
        let mut cmd = Command::new(&self.imp_bin);
        cmd.env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.cfg_home)
            .env("XDG_STATE_HOME", &self.state_home);
        for key in STRIPPED_ENV_KEYS {
            cmd.env_remove(key);
        }
        cmd
    }

    async fn pids(&self) -> BTreeMap<String, u32> {
        let resp = send_supervise_request(&self.sock_path, &SuperviseRequest::Ps)
            .await
            .expect("supervise ps");
        assert!(resp.ok, "ps failed: {resp:?}");
        resp.processes
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.pid.map(|pid| (p.name, pid)))
            .collect()
    }

    async fn shutdown(mut self) {
        let _ = send_supervise_request(&self.sock_path, &SuperviseRequest::Shutdown).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for LiveTriad {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn write_single_entry_tgz(path: &Path, entry_name: &[u8], typeflag: u8, linkname: &[u8], data: &[u8]) {
    let f = fs::File::create(path).expect("create tgz");
    let mut gz = GzEncoder::new(f, Compression::default());
    let mut hdr = [0u8; 512];
    hdr[..entry_name.len()].copy_from_slice(entry_name);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{:011o}\0", data.len());
    hdr[124..136].copy_from_slice(size_oct.as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = typeflag;
    hdr[157..157 + linkname.len()].copy_from_slice(linkname);
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let cksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let cksum_oct = format!("{cksum:06o}\0 ");
    hdr[148..156].copy_from_slice(cksum_oct.as_bytes());
    gz.write_all(&hdr).expect("write tar hdr");
    if !data.is_empty() {
        gz.write_all(data).expect("write tar data");
        let pad = (512 - (data.len() % 512)) % 512;
        if pad > 0 {
            gz.write_all(&vec![0u8; pad]).expect("write tar pad");
        }
    }
    gz.write_all(&[0u8; 1024]).expect("write tar eof");
    gz.finish().expect("finish gzip");
}

#[tokio::test]
async fn t_upd_11_package_manifest_verify_rpc_and_disable_lifecycle() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let pkg_src = materialize_packages_imp(&tmp.path().join("pkg_src/imp"));
    let layout = test_layout(tmp.path());
    let cfg_path = layout.config_dir.join("config.toml");
    let pkg_paths = PkgPaths::resolve(Some(&cfg_path));
    let bounds = PreviewBounds::from_layout(&layout, tmp.path().join("sandbox")).expect("bounds");
    let host = ImpPackageToolHost::new(
        layout.clone(),
        pkg_paths.clone(),
        Arc::new(PreviewManager::new(&imp_bin, bounds)),
    );

    // 1. Ring1a strict validation succeeds; third-party Ring2 is blocked (E_PKG_RESERVED_NAME).
    let validated = validate_package_dir(
        &pkg_src,
        &ValidateOpts { ring: TrustRing::Ring1a, strict: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .expect("validate packages/imp as Ring1a");
    assert_eq!(validated.manifest.name, "imp");
    assert_eq!(validated.manifest.namespace, "imp");
    assert_eq!(validated.manifest.default_enabled, Some(false));
    assert_eq!(validated.manifest.slots.tool.len(), 1);
    assert_eq!(validated.skills.len(), 1);
    assert_eq!(validated.skills[0].name, "imp");

    let ring2_err = validate_package_dir(
        &pkg_src,
        &ValidateOpts { ring: TrustRing::Ring2, strict: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .expect_err("Ring2 must not claim reserved Ring1a package name 'imp'");
    assert_eq!(ring2_err.code, PkgErrorCode::ReservedName);

    // Real CLI `imp pkg validate` and package verifier script both exit 0.
    let val_out = Command::new(&imp_bin)
        .args(["pkg", "check", pkg_src.to_str().unwrap(), "--ring", "ring1a", "--strict", "--json"])
        .output()
        .expect("run imp pkg validate");
    assert!(
        val_out.status.success(),
        "imp pkg validate failed: {}",
        String::from_utf8_lossy(&val_out.stderr)
    );
    let verifier_out = Command::new(pkg_src.join("verifiers/verify.sh"))
        .env("IMP_BIN", &imp_bin)
        .output()
        .expect("run packages/imp/verifiers/verify.sh");
    assert!(
        verifier_out.status.success(),
        "verify.sh failed: {}",
        String::from_utf8_lossy(&verifier_out.stderr)
    );

    // 2. Omitted -> 0 exposed tools; unapproved third-party install blocked.
    assert!(exposed_imp_package_tools(&pkg_paths).unwrap().is_empty());
    let unapproved_install = install_package(
        &pkg_paths,
        &InstallOpts {
            source: pkg_src.display().to_string(),
            yes: true,
            local: true,
            replace_builtin: false,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .expect_err("install without replace_builtin must fail");
    assert_eq!(unapproved_install.code, PkgErrorCode::ReservedName);

    // 3. Install (disabled by default) and verify via both API and CLI `imp pkg verify imp`.
    let rep = install_package(
        &pkg_paths,
        &InstallOpts {
            source: pkg_src.display().to_string(),
            yes: true,
            local: true,
            replace_builtin: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .expect("install packages/imp");
    assert!(!rep.enabled);
    let verified_sha = verify_installed_package(&pkg_paths, IMP_PACKAGE_NAME)
        .expect("verify_installed_package");
    assert_eq!(verified_sha, rep.package_sha256);

    let cli_verify = Command::new(&imp_bin)
        .args(["--config", cfg_path.to_str().unwrap(), "pkg", "check", "--lock", "imp", "--json"])
        .output()
        .expect("run imp pkg verify imp");
    assert!(
        cli_verify.status.success(),
        "imp pkg verify failed: {}",
        String::from_utf8_lossy(&cli_verify.stderr)
    );

    let owner = ImpToolCaller::new(OWNER_PRINCIPAL, ImpCallerRole::Owner);
    assert!(host.exposed_tools().unwrap().is_empty());
    assert_eq!(
        host.dispatch(&owner, "imp.status", &json!({})).await.unwrap_err().code,
        ImpToolErrorCode::PackageDisabled
    );

    // 4. Enable -> all 13 tools across exact 3 DoorClass tiers (4 read, 5 two_way, 4 one_way).
    enable_target(&pkg_paths, IMP_PACKAGE_NAME, &ToggleOpts::default()).expect("enable imp");
    let exposed = host.exposed_tools().expect("exposed tools");
    assert_eq!(exposed.len(), 13);
    let expected_map: BTreeMap<&str, &str> =
        IMP_PACKAGE_TOOLS.iter().map(|s| (s.name, s.door.as_str())).collect();
    let actual_map: BTreeMap<&str, &str> =
        exposed.iter().map(|t| (t.name.as_str(), t.door.as_deref().unwrap())).collect();
    assert_eq!(actual_map, expected_map);
    assert_eq!(
        exposed.iter().filter(|t| t.door.as_deref() == Some(CoreDoorClass::Read.as_str())).count(),
        4
    );
    assert_eq!(
        exposed
            .iter()
            .filter(|t| t.door.as_deref() == Some(CoreDoorClass::TwoWay.as_str()))
            .count(),
        5
    );
    assert_eq!(
        exposed
            .iter()
            .filter(|t| t.door.as_deref() == Some(CoreDoorClass::OneWay.as_str()))
            .count(),
        4
    );

    // 5. Exercise core::rpc v1 tool entrypoint (`bin/imp-control`) over stdio.
    let rpc_bin = pkg_paths.package_dir(IMP_PACKAGE_NAME).join("tool/control/bin/imp-control");
    let mut rpc = Command::new(&rpc_bin)
        .env("IMP_BIN", &imp_bin)
        .env("IMP_CONFIG_PATH", &cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn imp-control");
    {
        let stdin = rpc.stdin.as_mut().expect("rpc stdin");
        for req in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "plugin/hello", "params": {"rpc_version": 1}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "plugin/hello", "params": {"rpc_version": 2}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "imp.pkg_list", "args": {}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "imp.start_state", "args": {}}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "imp.update_apply", "args": {}}}),
            json!({"jsonrpc": "2.0", "id": 7, "method": "plugin/shutdown"}),
        ] {
            writeln!(stdin, "{req}").expect("write rpc line");
        }
    }
    let rpc_out = rpc.wait_with_output().expect("wait imp-control");
    assert!(
        rpc_out.status.success(),
        "imp-control failed: {}",
        String::from_utf8_lossy(&rpc_out.stderr)
    );
    let replies = common::parse_jsonl(&rpc_out.stdout);
    assert_eq!(replies.len(), 7, "unexpected rpc replies: {replies:?}");
    assert_eq!(replies[0]["result"]["name"], "imp_tool_control");
    assert_eq!(replies[1]["error"]["code"], -32602);
    let rpc_tools: BTreeMap<&str, &str> = replies[2]["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["door"].as_str().unwrap()))
        .collect();
    assert_eq!(rpc_tools, expected_map);
    let pkg_list_text = replies[3]["result"]["text"].as_str().expect("pkg_list text");
    let pkg_list_json: Value = serde_json::from_str(pkg_list_text).expect("parse pkg_list json");
    assert!(
        pkg_list_json["packages"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|p| p["name"] == "imp" && p["enabled"] == true)),
        "expected enabled imp in {pkg_list_json}"
    );
    assert_eq!(replies[4]["error"]["code"], -32001);
    assert!(replies[4]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("E_HOST_DISPATCH_REQUIRED"));
    assert_eq!(replies[5]["error"]["code"], -32001);
    assert!(replies[5]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("E_APPROVAL_REQUIRED"));
    assert_eq!(replies[6]["result"]["ok"], true);

    // 6. Slot disable -> 0 tools; re-enable -> 13; package disable -> 0 tools.
    let slot_target = format!("{IMP_PACKAGE_NAME}/{IMP_TOOL_SLOT_ADDR}");
    disable_target(&pkg_paths, &slot_target, &ToggleOpts::default()).expect("disable tool slot");
    assert!(host.exposed_tools().unwrap().is_empty());
    assert_eq!(
        host.dispatch(&owner, "imp.ps", &json!({})).await.unwrap_err().code,
        ImpToolErrorCode::PackageDisabled
    );
    enable_target(&pkg_paths, &slot_target, &ToggleOpts::default()).expect("re-enable tool slot");
    assert_eq!(host.exposed_tools().unwrap().len(), 13);

    disable_target(&pkg_paths, IMP_PACKAGE_NAME, &ToggleOpts::default()).expect("disable imp");
    assert!(host.exposed_tools().unwrap().is_empty());
    assert_eq!(
        host.dispatch(&owner, "imp.start_state", &json!({})).await.unwrap_err().code,
        ImpToolErrorCode::PackageDisabled
    );
    enable_target(&pkg_paths, IMP_PACKAGE_NAME, &ToggleOpts::default()).expect("re-enable imp");

    // 7. On-disk door downgrade tampering fails closed.
    let sub_toml = pkg_paths.package_dir(IMP_PACKAGE_NAME).join("tool/control/plugin.toml");
    let orig_toml = fs::read_to_string(&sub_toml).expect("read plugin.toml");
    let tampered = orig_toml.replacen("door = \"one_way\"", "door = \"read\"", 1);
    fs::write(&sub_toml, tampered).expect("write tampered plugin.toml");
    assert_eq!(host.exposed_tools().unwrap_err().code, ImpToolErrorCode::ExecutionFailed);
    fs::write(&sub_toml, orig_toml).expect("restore plugin.toml");

    // 8. Owner-approved `imp.pkg_uninstall` removes `packages/imp` and leaves 0 `imp.*` tools.
    let action_params = json!({ "name": "imp" });
    let digest = canonical_action_params_sha256(&action_params);
    let approved_owner = owner.clone().with_approval(OneWayToolApproval {
        approval_ref: "approval:uninstall-imp-1".into(),
        approved_by: OWNER_PRINCIPAL.into(),
        params_sha256: digest.clone(),
    });
    let uninst_params = json!({
        "name": "imp",
        "approval_ref": "approval:uninstall-imp-1",
        "params_sha256": digest,
    });
    let uninst_res = host
        .dispatch(&approved_owner, "imp.pkg_uninstall", &uninst_params)
        .await
        .expect("uninstall imp");
    assert_eq!(uninst_res["name"], "imp");
    assert!(!pkg_paths.package_dir(IMP_PACKAGE_NAME).exists());
    assert!(host.exposed_tools().unwrap().is_empty());
    assert_eq!(
        host.dispatch(&owner, "imp.status", &json!({})).await.unwrap_err().code,
        ImpToolErrorCode::PackageDisabled
    );
}

#[tokio::test]
async fn t_upd_11_isolated_preview_bounds_spawn_and_ttl_reap() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let primary_data = tmp.path().join("primary_data");
    let triad = LiveTriad::spawn(tmp.path(), primary_data.clone(), imp_bin.clone());
    let primary_pids = triad.pids().await;
    assert_eq!(primary_pids.len(), 3);
    let primary_state_port = Url::parse(&triad.store_url).unwrap().port().unwrap();
    let primary_ui_port = Url::parse(&triad.ui_url).unwrap().port().unwrap();

    let pkg_src = materialize_packages_imp(&tmp.path().join("pkg_src/imp"));
    let pkg_paths = PkgPaths::resolve(Some(&triad.layout.config_dir.join("config.toml")));
    install_and_enable_imp_pkg(&pkg_src, &pkg_paths).await;

    // Sandbox root inside primary state_dir is rejected immediately.
    assert_eq!(
        PreviewBounds::from_layout(&triad.layout, primary_data.join("nested_sandbox"))
            .unwrap_err()
            .code,
        ImpToolErrorCode::PrimaryTargetRejected
    );

    let sandbox_root = tmp.path().join("preview_sandbox");
    let bounds = PreviewBounds::from_layout(&triad.layout, &sandbox_root)
        .expect("isolated bounds")
        .with_max_previews(2)
        .expect("max previews");
    let previews = Arc::new(PreviewManager::new(&imp_bin, bounds));
    let host = ImpPackageToolHost::new(triad.layout.clone(), pkg_paths.clone(), Arc::clone(&previews));

    let worker_a = ImpToolCaller::new(WORKER_A, ImpCallerRole::Agent);
    let worker_b = ImpToolCaller::new(WORKER_B, ImpCallerRole::Agent);
    let guest = ImpToolCaller::new("human:guest", ImpCallerRole::Guest);
    let owner = ImpToolCaller::new(OWNER_PRINCIPAL, ImpCallerRole::Owner);

    // Read-only tools succeed and observe the live primary triad.
    let status = host.dispatch(&guest, "imp.status", &json!({})).await.expect("imp.status");
    assert_eq!(status["upgrade"]["supervisor_live"], true);
    let ps = host.dispatch(&worker_a, "imp.ps", &json!({})).await.expect("imp.ps");
    assert_eq!(ps["primary"].as_array().unwrap().len(), 3);
    assert!(ps["previews"].as_array().unwrap().is_empty());
    let _ = host.dispatch(&worker_a, "imp.update_check", &json!({})).await.expect("update_check");
    let _ = host.dispatch(&worker_a, "imp.pkg_list", &json!({})).await.expect("pkg_list");

    // Primary path evasion attempts must all fail closed before creating dirs or spawning.
    let isolated_state_dir = tmp.path().join("isolated_state");
    fs::create_dir_all(&isolated_state_dir).unwrap();
    let nonexistent_child = primary_data.join("must_not_be_created");
    let sym_to_primary = tmp.path().join("sym_primary");
    symlink(&primary_data, &sym_to_primary).unwrap();
    let dangling_sym = tmp.path().join("sym_dangling");
    symlink(primary_data.join("dangling_target"), &dangling_sym).unwrap();

    for bad_dir in [
        primary_data.clone(),
        triad.layout.config_dir.clone(),
        nonexistent_child.clone(),
        tmp.path().to_path_buf(), // ancestor containing primary_data
        isolated_state_dir.join("../primary_data"),
        sym_to_primary,
        dangling_sym,
    ] {
        let err = host
            .dispatch(&worker_a, "imp.start_state", &json!({ "data_dir": bad_dir }))
            .await
            .expect_err("primary-overlapping data_dir must be rejected");
        assert_eq!(err.code, ImpToolErrorCode::PrimaryTargetRejected, "dir={bad_dir:?} err={err}");
    }
    assert!(!nonexistent_child.exists(), "rejected call must not create dir inside primary");

    // Isolated data_dir paired with primary store.db is still rejected.
    let err = host
        .dispatch(
            &worker_a,
            "imp.start_state",
            &json!({
                "data_dir": isolated_state_dir,
                "store_path": triad.layout.store_path,
            }),
        )
        .await
        .expect_err("primary store_path must be rejected");
    assert_eq!(err.code, ImpToolErrorCode::PrimaryTargetRejected);

    // Primary ports (default 7700 + live triad ports refreshed from supervise.sock) rejected.
    for bad_port in [7700, primary_state_port, primary_ui_port] {
        let err = host
            .dispatch(
                &worker_a,
                "imp.start_state",
                &json!({ "data_dir": isolated_state_dir, "port": bad_port }),
            )
            .await
            .expect_err("primary port must be rejected");
        assert_eq!(err.code, ImpToolErrorCode::PrimaryTargetRejected, "port={bad_port} err={err}");
    }
    // Non-zero fixed port and out-of-range TTLs rejected.
    assert_eq!(
        host.dispatch(&worker_a, "imp.start_state", &json!({ "port": 18999 }))
            .await
            .unwrap_err()
            .code,
        ImpToolErrorCode::InvalidBounds
    );
    for bad_ttl in [0u64, 3601u64] {
        assert_eq!(
            host.dispatch(&worker_a, "imp.start_state", &json!({ "ttl_secs": bad_ttl }))
                .await
                .unwrap_err()
                .code,
            ImpToolErrorCode::InvalidBounds
        );
    }
    // Guest cannot spawn previews.
    assert_eq!(
        host.dispatch(&guest, "imp.start_state", &json!({}))
            .await
            .unwrap_err()
            .code,
        ImpToolErrorCode::Forbidden
    );
    // start_ui / start_agent reject primary store_url and non-loopback / non-http URLs.
    for tool in ["imp.start_ui", "imp.start_agent"] {
        assert_eq!(
            host.dispatch(&worker_a, tool, &json!({ "store_url": triad.store_url }))
                .await
                .unwrap_err()
                .code,
            ImpToolErrorCode::PrimaryTargetRejected
        );
        for bad_url in ["http://example.com:9999", "https://127.0.0.1:9999"] {
            assert_eq!(
                host.dispatch(&worker_a, tool, &json!({ "store_url": bad_url }))
                    .await
                    .unwrap_err()
                    .code,
                ImpToolErrorCode::InvalidBounds
            );
        }
    }
    assert!(previews.list().is_empty(), "zero previews may spawn after rejected calls");

    // Spawn isolated preview state (60s TTL) + verify cross-principal agent attach blocked.
    let state_snap = host
        .dispatch(
            &worker_a,
            "imp.start_state",
            &json!({ "data_dir": isolated_state_dir, "port": 0, "ttl_secs": 60 }),
        )
        .await
        .expect("start isolated preview state");
    let state_id = state_snap["preview_id"].as_str().unwrap().to_string();
    let state_url = state_snap["url"].as_str().unwrap().to_string();
    let state_port = state_snap["port"].as_u64().unwrap() as u16;
    let state_pid = state_snap["pid"].as_u64().unwrap() as u32;
    assert_eq!(state_snap["owner_principal"], WORKER_A);
    assert_eq!(state_snap["ready"], true);
    assert!(!matches!(state_port, 0 | 7700));
    assert_ne!(state_port, primary_state_port);
    assert_ne!(state_port, primary_ui_port);

    assert_eq!(
        host.dispatch(&worker_b, "imp.start_agent", &json!({ "store_url": state_url }))
            .await
            .unwrap_err()
            .code,
        ImpToolErrorCode::Forbidden
    );

    // Spawn isolated preview UI on auto-allocated temp dir with short 2s TTL.
    let ui_snap = host
        .dispatch(
            &worker_a,
            "imp.start_ui",
            &json!({ "store_url": state_url, "ttl_secs": 2 }),
        )
        .await
        .expect("start isolated preview ui");
    let ui_id = ui_snap["preview_id"].as_str().unwrap().to_string();
    let ui_url = ui_snap["url"].as_str().unwrap().to_string();
    let ui_port = ui_snap["port"].as_u64().unwrap() as u16;
    let ui_pid = ui_snap["pid"].as_u64().unwrap() as u32;
    let ui_temp_dir = PathBuf::from(ui_snap["data_dir"].as_str().unwrap());
    assert!(ui_temp_dir.starts_with(previews.bounds().sandbox_root()));
    assert!(!matches!(ui_port, 0 | 7700));
    assert_ne!(ui_port, primary_state_port);
    assert_ne!(ui_port, primary_ui_port);
    assert_ne!(ui_port, state_port);

    let client = http_client();
    assert_eq!(
        client.get(format!("{state_url}/readyz")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client.get(format!("{ui_url}/readyz")).send().await.unwrap().status(),
        StatusCode::OK
    );

    // Capacity cap (max_previews = 2) and cross-principal stop enforcement.
    assert_eq!(
        host.dispatch(&worker_a, "imp.start_state", &json!({}))
            .await
            .unwrap_err()
            .code,
        ImpToolErrorCode::CapacityExceeded
    );
    assert_eq!(
        host.dispatch(&worker_b, "imp.stop", &json!({ "preview_id": state_id }))
            .await
            .unwrap_err()
            .code,
        ImpToolErrorCode::Forbidden
    );

    // Background TTL reaper stops expired UI preview and removes its owned temp dir.
    let reaper_stop = CancellationToken::new();
    let reaper = previews.spawn_ttl_reaper(Duration::from_millis(100), reaper_stop.clone());
    let reap_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let active = previews.list();
        if !active.iter().any(|p| p.preview_id == ui_id) && !pid_is_alive(ui_pid) && !ui_temp_dir.exists() {
            assert!(active.iter().any(|p| p.preview_id == state_id), "60s state must remain alive");
            break;
        }
        assert!(Instant::now() < reap_deadline, "timed out waiting for preview UI TTL reap");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Owner may explicitly stop worker-a's preview state.
    let stopped = host
        .dispatch(&owner, "imp.stop", &json!({ "preview_id": state_id }))
        .await
        .expect("owner stop preview state");
    assert_eq!(stopped["running"], false);
    assert!(!pid_is_alive(state_pid));

    // Also verify short-TTL preview state auto-reaps via PreviewManager.
    let short_state = previews
        .start_state(PreviewStartRequest {
            owner_principal: WORKER_A.into(),
            ttl: Some(Duration::from_millis(400)),
            ..Default::default()
        })
        .await
        .expect("start short-ttl preview state");
    let short_pid = short_state.pid.expect("short state pid");
    let short_deadline = Instant::now() + Duration::from_secs(10);
    while !previews.list().is_empty() || pid_is_alive(short_pid) || short_state.data_dir.exists() {
        assert!(Instant::now() < short_deadline, "timed out waiting for short state TTL reap");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    reaper_stop.cancel();
    let _ = reaper.await;

    // Primary triad PIDs and /readyz remained 100% untouched throughout.
    assert_eq!(triad.pids().await, primary_pids);
    assert_eq!(
        client.get(format!("{}/readyz", triad.store_url)).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client.get(format!("{}/readyz", triad.ui_url)).send().await.unwrap().status(),
        StatusCode::OK
    );
    triad.shutdown().await;
}

#[tokio::test]
async fn t_upd_01_owner_only_rbac_and_approval_binding() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let triad = LiveTriad::spawn(tmp.path(), tmp.path().join("primary"), imp_bin.clone());

    let pkg_src = materialize_packages_imp(&tmp.path().join("pkg_src/imp"));
    let pkg_paths = PkgPaths::resolve(Some(&triad.layout.config_dir.join("config.toml")));
    install_and_enable_imp_pkg(&pkg_src, &pkg_paths).await;
    let bounds =
        PreviewBounds::from_layout(&triad.layout, tmp.path().join("sandbox")).expect("bounds");
    let host = ImpPackageToolHost::new(
        triad.layout.clone(),
        pkg_paths,
        Arc::new(PreviewManager::new(&imp_bin, bounds)),
    );

    let member = ImpToolCaller::new("human:member", ImpCallerRole::Member);
    let guest = ImpToolCaller::new("human:guest", ImpCallerRole::Guest);
    let agent = ImpToolCaller::new(WORKER_A, ImpCallerRole::Agent);
    let spoofed_owner = ImpToolCaller::new(WORKER_A, ImpCallerRole::Owner);
    let trusted_proto =
        ImpToolCaller::new("agent:coord", ImpCallerRole::Agent).with_trusted_local_protocol(true);
    let misflagged_member =
        ImpToolCaller::new("human:member", ImpCallerRole::Member).with_trusted_local_protocol(true);
    let owner = ImpToolCaller::new(OWNER_PRINCIPAL, ImpCallerRole::Owner);

    // 1. `imp.update_stage`: Owner or trusted local protocol only.
    for denied in [&member, &guest, &agent, &spoofed_owner, &misflagged_member] {
        let err = host
            .dispatch(denied, "imp.update_stage", &json!({ "bin_path": imp_bin }))
            .await
            .expect_err("non-owner/untrusted update_stage must fail");
        assert_eq!(err.code, ImpToolErrorCode::Forbidden);
        assert_eq!(err.code.http_status(), 403);
    }
    authorize_imp_tool("imp.update_stage", &owner, &json!({})).expect("owner may stage");
    authorize_imp_tool("imp.update_stage", &trusted_proto, &json!({}))
        .expect("trusted local protocol may stage");

    // 2. All 4 `one_way` tools reject non-Owner, missing approval, wrong approver, and bad digest.
    let one_way_cases = [
        ("imp.restart", json!({ "reason": "test" })),
        ("imp.update_apply", json!({ "bin_path": imp_bin, "target_rev": "rev-b" })),
        ("imp.pkg_install", json!({ "source": "/nonexistent/pkg.tar.gz" })),
        ("imp.pkg_uninstall", json!({ "name": "imp" })),
    ];
    for (tool, params) in &one_way_cases {
        let good_hash = canonical_action_params_sha256(params);
        let stale_hash = canonical_action_params_sha256(&json!({ "target_rev": "rev-a" }));
        let bad_callers = [
            member.clone(),
            guest.clone(),
            agent.clone(),
            trusted_proto.clone(),
            spoofed_owner.clone().with_approval(OneWayToolApproval {
                approval_ref: "approval:1".into(),
                approved_by: WORKER_A.into(),
                params_sha256: good_hash.clone(),
            }),
            owner.clone(), // missing approval_ref
            owner.clone().with_approval(OneWayToolApproval {
                approval_ref: "approval:1".into(),
                approved_by: "human:other".into(),
                params_sha256: good_hash.clone(),
            }),
            owner.clone().with_approval(OneWayToolApproval {
                approval_ref: "approval:1".into(),
                approved_by: OWNER_PRINCIPAL.into(),
                params_sha256: stale_hash.clone(),
            }),
        ];
        for caller in &bad_callers {
            let err = host
                .dispatch(caller, tool, params)
                .await
                .expect_err("unauthorized one_way call must fail");
            assert_eq!(err.code, ImpToolErrorCode::ApprovalRequired, "tool={tool} caller={caller:?}");
            assert_eq!(err.code.http_status(), 403);
        }

        // Inline params_sha256 mismatch also rejected.
        let mut inline_bad = params.clone();
        inline_bad["approval_ref"] = json!("approval:1");
        inline_bad["params_sha256"] = json!(stale_hash);
        let approved_owner = owner.clone().with_approval(OneWayToolApproval {
            approval_ref: "approval:1".into(),
            approved_by: OWNER_PRINCIPAL.into(),
            params_sha256: good_hash,
        });
        assert_eq!(
            host.dispatch(&approved_owner, tool, &inline_bad).await.unwrap_err().code,
            ImpToolErrorCode::ApprovalRequired
        );
    }

    // 3. Real `imp agent` `upgrade.apply` host-command path on the live triad.
    let owner_store = connect_supervise_http_store(&triad.layout, &triad.store_url)
        .await
        .expect("connect owner store");
    let agent_tok = fs::read_to_string(&triad.layout.agent_auth_secret_path)
        .expect("read agent token")
        .trim()
        .to_string();
    let store_url = triad.store_url.clone();
    let now_ms = now_epoch_ms() as i64;
    let owner_store_c = owner_store.clone();
    tokio::task::spawn_blocking(move || {
        let target = Handle::Agent("lead".into());
        // (a) Owner without approval_ref (downgraded door attempt).
        let mut c1 =
            AgentCommandSpec::new("cmd:upg-no-approval", target.clone(), "upgrade.apply", TurnDoorClass::TwoWay);
        c1.params = json!({ "target_rev": "rev-b" });
        c1.expires_at_ms = Some(now_ms + 60_000);

        // (b) Owner with approval node whose params_sha256 is bound to a different target_rev.
        let wrong_hash = sha256_hex_json(&json!({ "target_rev": "rev-a" }));
        let mut c2 =
            AgentCommandSpec::new("cmd:upg-bad-hash", target.clone(), "upgrade.apply", TurnDoorClass::OneWay);
        c2.params = json!({ "target_rev": "rev-b" });
        c2.approval = Some(OneWayApproval {
            approval_ref: "approval:upg-bad-hash".into(),
            approved_by: OWNER_PRINCIPAL.into(),
            approved_at_ms: Some(now_ms),
        });
        c2.expires_at_ms = Some(now_ms + 60_000);

        let mut ops = vec![CommitOp::PutNode {
            id: Some("approval:upg-bad-hash".into()),
            tags: vec!["approval".into(), "status:approved".into()],
            owner: OWNER_PRINCIPAL.into(),
            body: json!({
                "approved_by": OWNER_PRINCIPAL,
                "command_id": "cmd:upg-bad-hash",
                "op": "upgrade.apply",
                "params_sha256": wrong_hash,
                "expires_at_ms": now_ms + 60_000,
            }),
        }];
        ops.extend(c1.to_commit_ops(OWNER_PRINCIPAL).expect("c1 ops"));
        ops.extend(c2.to_commit_ops(OWNER_PRINCIPAL).expect("c2 ops"));
        owner_store_c
            .commit_as(&Caller::new(OWNER_PRINCIPAL), &[], &ops)
            .expect("commit owner commands");

        // (c) Agent-owned upgrade.apply without a live human approval node.
        let agent_cfg = HttpStoreClientConfig::new(
            store_url,
            BearerToken::new(&agent_tok).expect("valid agent token"),
        );
        let agent_backend = Arc::new(HttpStoreBackend::new(agent_cfg).expect("agent backend"));
        let agent_store = Store::from_backend_unhooked(agent_backend);
        let mut c3 =
            AgentCommandSpec::new("cmd:upg-agent", target, "upgrade.apply", TurnDoorClass::TwoWay);
        c3.params = json!({ "target_rev": "rev-b" });
        c3.expires_at_ms = Some(now_ms + 60_000);
        let c3_ops = c3.to_commit_ops(AGENT_LEAD).expect("c3 ops");
        agent_store
            .commit_as(&Caller::new(AGENT_LEAD), &[], &c3_ops)
            .expect("commit agent command");
    })
    .await
    .expect("queue commands");

    for cmd_id in ["cmd:upg-no-approval", "cmd:upg-bad-hash", "cmd:upg-agent"] {
        let deadline = Instant::now() + Duration::from_secs(20);
        let parsed = loop {
            let st = owner_store.clone();
            let id = cmd_id.to_string();
            let node = tokio::task::spawn_blocking(move || st.node_get(&id))
                .await
                .unwrap()
                .expect("read cmd")
                .expect("cmd exists");
            let parsed = AgentCommandNode::from_node_and_edges(&node, &[]).expect("decode cmd");
            if matches!(
                parsed.status,
                AgentCommandStatus::Failed | AgentCommandStatus::Succeeded
            ) {
                break parsed;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {cmd_id}; stderr={}",
                fs::read_to_string(&triad.stderr_log).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(parsed.status, AgentCommandStatus::Failed, "{cmd_id}: {parsed:?}");
        assert_eq!(
            parsed.error.as_ref().map(|e| e.code.as_str()),
            Some(E_APPROVAL_REQUIRED),
            "{cmd_id}: {parsed:?}"
        );
    }

    assert!(
        staging_dirs(&triad.layout.slots_dir).is_empty(),
        "zero staging dirs may be created for rejected upgrade.apply calls"
    );
    triad.shutdown().await;
}

#[tokio::test]
async fn t_upd_02_and_09_live_triad_staging_canary_isolation_and_rollback() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let triad = LiveTriad::spawn(tmp.path(), tmp.path().join("primary"), imp_bin.clone());
    let client = http_client();

    let init_pids = triad.pids().await;
    let init_status = send_supervise_request(&triad.sock_path, &SuperviseRequest::Status)
        .await
        .expect("init status");
    let init_slot = init_status.active_slot.expect("initial slot");
    let init_readyz: Value = client
        .get(format!("{}/readyz", triad.store_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap_or(Value::Null);

    // (a) Failing source build emits Failed stage event, cleans staging, leaves triad untouched.
    let fake_repo = tmp.path().join("fake_repo");
    fs::create_dir_all(&fake_repo).unwrap();
    let (tx, mut rx) = tokio_mpsc::unbounded_channel::<UpdateStageEvent>();
    let mut build_opts = SelfUpdateOpts::new(CandidateSource::SourceBuild {
        repo_dir: fake_repo,
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo 'build boom' >&2; exit 7".into(),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: Some("deadbeef".into()),
    });
    build_opts.slot_id = Some("slot-fail-build".into());
    build_opts.store_url = Some(triad.store_url.clone());
    assert!(prepare_self_update(&triad.layout, &build_opts, Some(&tx)).await.is_err());
    drop(tx);
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(events.iter().any(|e| e.stage == UpdateStageKind::Failed));
    assert!(staging_dirs(&triad.layout.slots_dir).is_empty());

    // (b) Corrupted artifact SHA-256 fails closed before swap.
    let mut sha_opts = SelfUpdateOpts::new(CandidateSource::StagedBinary {
        bin_path: imp_bin.clone(),
        ui_dir: None,
        target_rev: None,
    });
    sha_opts.slot_id = Some("slot-bad-sha".into());
    sha_opts.expected_sha256 = Some("0".repeat(64));
    sha_opts.store_url = Some(triad.store_url.clone());
    assert!(prepare_self_update(&triad.layout, &sha_opts, None).await.is_err());
    assert!(staging_dirs(&triad.layout.slots_dir).is_empty());

    // (c) /readyz canary failure via supervise.sock ApplyUpdate -> zero swap, PIDs & boot_id intact.
    let bad_canary = tmp.path().join("imp-bad-canary");
    common::write_executable(
        &bad_canary,
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"state\" ]; then\n    echo 'canary store crash' >&2\n    exit 1\n  fi\ndone\nexec \"{}\" \"$@\"\n",
            imp_bin.display()
        ),
    );
    let canary_resp = send_supervise_request(
        &triad.sock_path,
        &SuperviseRequest::ApplyUpdate {
            slot_id: Some("slot-bad-canary".into()),
            staging_dir: None,
            bin_path: Some(bad_canary),
            ui_dir: None,
            repo_dir: None,
            target_rev: None,
            expected_version: None,
            soak_secs: Some(1),
            force: false,
        },
    )
    .await
    .expect("canary apply ipc");
    assert!(!canary_resp.ok, "canary failure must reject update");
    assert!(staging_dirs(&triad.layout.slots_dir).is_empty());
    assert_eq!(
        read_slot_symlink(&triad.layout.current_slot_link()).unwrap().as_deref(),
        Some(init_slot.as_str())
    );
    assert_eq!(triad.pids().await, init_pids);
    let lease = read_self_update_lease_status(&triad.layout, Some(&triad.store_url), None)
        .await
        .expect("read lease");
    assert!(!lease.is_some_and(|l| l.held), "lease must be released after failed canary");
    let after_readyz_resp = client.get(format!("{}/readyz", triad.store_url)).send().await.unwrap();
    assert_eq!(after_readyz_resp.status(), StatusCode::OK);
    let after_readyz: Value = after_readyz_resp.json().await.unwrap_or(Value::Null);
    assert_eq!(after_readyz.get("boot_id"), init_readyz.get("boot_id"));
    assert_eq!(
        client.get(format!("{}/readyz", triad.ui_url)).send().await.unwrap().status(),
        StatusCode::OK
    );

    // (d) Post-swap failure (passes store canary, fails ui) -> LKG rollback + .failed + InboxNode.
    let bad_post_swap = tmp.path().join("imp-bad-post-swap");
    common::write_executable(
        &bad_post_swap,
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"ui\" ]; then\n    echo 'post-swap ui failure' >&2\n    exit 42\n  fi\ndone\nexec \"{}\" \"$@\"\n",
            imp_bin.display()
        ),
    );
    let rb_out = triad
        .cli_cmd()
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            triad.data_dir.to_str().unwrap(),
            "--bin",
            bad_post_swap.to_str().unwrap(),
            "--slot",
            "slot-bad-post",
            "--soak-secs",
            "1",
            "--json",
        ])
        .output()
        .expect("run poisoned upgrade apply");
    assert!(!rb_out.status.success());
    let rb_json: Value = serde_json::from_slice(&rb_out.stdout).expect("parse rollback json");
    assert_eq!(rb_json["update_outcome"]["outcome"], "rolled_back");
    assert_eq!(rb_json["update_outcome"]["failed_slot"], "slot-bad-post");
    assert_eq!(rb_json["update_outcome"]["restored_slot"], init_slot);
    assert_eq!(
        read_slot_symlink(&triad.layout.current_slot_link()).unwrap().as_deref(),
        Some(init_slot.as_str())
    );
    assert!(is_slot_quarantined(&triad.layout, "slot-bad-post"));

    let restored_status = send_supervise_request(&triad.sock_path, &SuperviseRequest::Status)
        .await
        .expect("restored status");
    assert_eq!(restored_status.ready, Some(true));
    let restored_store_url = restored_status.store_url.expect("restored store_url");
    let restored_ui_url = restored_status.ui_url.expect("restored ui_url");
    assert_eq!(
        client.get(format!("{restored_store_url}/readyz")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client.get(format!("{restored_ui_url}/readyz")).send().await.unwrap().status(),
        StatusCode::OK
    );

    let store = connect_supervise_http_store(&triad.layout, &restored_store_url)
        .await
        .expect("connect restored store");
    let alerts = tokio::task::spawn_blocking(move || {
        store.node_query(NodeQuery {
            tags: vec![UPDATE_ROLLED_BACK_ATTENTION.to_string()],
            ..Default::default()
        })
    })
    .await
    .unwrap()
    .expect("query rollback inbox");
    assert!(!alerts.is_empty(), "expected attention:update_rolled_back InboxNode");
    assert_eq!(alerts[0].body["attention"], UPDATE_ROLLED_BACK_ATTENTION);
    assert_eq!(alerts[0].body["failed_slot"], "slot-bad-post");
    assert_eq!(alerts[0].body["restored_slot"], init_slot);

    // Unforced retry of the quarantined slot must fail closed.
    let retry_resp = send_supervise_request(
        &triad.sock_path,
        &SuperviseRequest::ApplyUpdate {
            slot_id: Some("slot-bad-post".into()),
            staging_dir: None,
            bin_path: Some(imp_bin),
            ui_dir: None,
            repo_dir: None,
            target_rev: None,
            expected_version: None,
            soak_secs: Some(0),
            force: false,
        },
    )
    .await
    .expect("retry ipc");
    assert!(!retry_resp.ok, "quarantined slot must block unforced retry");

    triad.shutdown().await;
}

#[tokio::test]
async fn t_upd_03_dual_lkg_promotion_and_idempotent_rollback() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    for (run, stage, slot) in [
        ("r1", "staging-r1", "v1"),
        ("r2", "staging-r2", "v2"),
        ("r3", "staging-r3", "v3"),
    ] {
        let dir = create_slot_with_exe(&layout, stage, slot);
        promote_slot_with_wal(&layout, run, &dir, slot).expect("promote slot");
        complete_update_journal(&layout).expect("complete journal");
    }

    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v3"));
    assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v2"));
    assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v1"));

    for attempt in 1..=2 {
        let out = Command::new(&imp_bin)
            .args([
                "upgrade",
                "rollback",
                "--data-dir",
                layout.state_dir.to_str().unwrap(),
                "--json",
            ])
            .output()
            .expect("run imp upgrade rollback");
        assert!(
            out.status.success(),
            "rollback attempt {attempt} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v2"));
        assert_eq!(read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(), Some("v2"));
        assert_eq!(read_slot_symlink(&layout.lkg_prev_slot_link()).unwrap().as_deref(), Some("v1"));
        assert!(layout.slots_dir.join("v1/bin/imp").is_file());
        assert!(layout.slots_dir.join("v2/bin/imp").is_file());
        assert!(is_slot_quarantined(&layout, "v3"));
        assert!(!is_slot_quarantined(&layout, "v2"));
    }
}

#[tokio::test]
async fn t_upd_04_maintenance_drain_fences_one_way_and_rehydrates_across_triad_update() {
    let tmp = TempDir::new().expect("tempdir");
    let imp_bin = common::find_imp_binary();
    let data_dir = tmp.path().join("primary");
    let layout = SuperviseLayout::from_dirs(
        tmp.path().join("xdg_config/impromptu"),
        None,
        data_dir.clone(),
        data_dir.join("store.db"),
        "127.0.0.1".into(),
        0,
    );
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    let turn_id = "turn-u6a-drain-1";
    let mut reg = BTreeMap::new();
    reg.insert("deploy_prod".into(), (TurnDoorClass::OneWay, ToolReplaySafety::Unsafe));
    reg.insert("read_file".into(), (TurnDoorClass::Read, ToolReplaySafety::Safe));

    let (q1_id, q2_id) = {
        let store = open_sqlite_store_at(&layout.store_path, false).await.expect("open sqlite");
        let j1 = Arc::new(StoreTurnJournal::new(store.clone(), WORKER_A, "boot-1"));
        let session = Arc::new(
            DurableTurnSession::start(j1.clone(), turn_id)
                .await
                .expect("start durable turn"),
        );
        let one_way_args = json!({ "client_op_id": "op-u6a-oneway-1" });
        let safe_args = json!({ "path": "README.md" });
        let cancel = CancellationToken::new();
        let guard = session
            .begin_tool_intents(
                4,
                vec![
                    ActiveToolIntent {
                        tool_call_id: "tc-oneway-1".into(),
                        tool_name: "deploy_prod".into(),
                        args: one_way_args.clone(),
                        args_sha256: canonical_json_sha256(&one_way_args),
                        recorded_door: TurnDoorClass::OneWay,
                        recorded_replay: ToolReplaySafety::Unsafe,
                        client_op_id: Some("op-u6a-oneway-1".into()),
                        fencing_token: 1,
                    },
                    ActiveToolIntent {
                        tool_call_id: "tc-safe-1".into(),
                        tool_name: "read_file".into(),
                        args: safe_args.clone(),
                        args_sha256: canonical_json_sha256(&safe_args),
                        recorded_door: TurnDoorClass::Read,
                        recorded_replay: ToolReplaySafety::Safe,
                        client_op_id: None,
                        fencing_token: 1,
                    },
                ],
                cancel.clone(),
            )
            .await
            .expect("begin tool intents");

        // Enter draining with 0s unsafe grace so open OneWay intent stays fenced.
        set_maintenance_draining(&store, OWNER_PRINCIPAL, "run-u6a-1", Some("slot-v2"), Some(5), Some(0))
            .expect("set draining");
        let blocked = ensure_turn_start_allowed(&store).expect_err("new turns must be blocked");
        assert_eq!(blocked.retry_after_secs, 5);
        assert_eq!(blocked.maintenance_header, "draining");

        let q1 = enqueue_queued_input(
            &store,
            OWNER_PRINCIPAL,
            QueuedInputSpec {
                id: None,
                scope_id: "thread:u6a".into(),
                target_agent: WORKER_A.into(),
                sender_principal: None,
                sender_device_id: "dev-1".into(),
                client_op_id: "qop-u6a-1".into(),
                audience: "agent".into(),
                on_abort: Some(OnAbortPolicy::Return),
                text: "first follow-up".into(),
                attachments: vec![],
                created_at_ms: Some(1_700_000_010_000),
            },
        )
        .expect("enqueue q1");
        let q2 = enqueue_queued_input(
            &store,
            OWNER_PRINCIPAL,
            QueuedInputSpec {
                id: None,
                scope_id: "thread:u6a".into(),
                target_agent: WORKER_A.into(),
                sender_principal: None,
                sender_device_id: "dev-2".into(),
                client_op_id: "qop-u6a-2".into(),
                audience: "agent".into(),
                on_abort: Some(OnAbortPolicy::Keep),
                text: "second follow-up".into(),
                attachments: vec![],
                created_at_ms: Some(1_700_000_010_000),
            },
        )
        .expect("enqueue q2");

        // Rehydration fails closed while draining.
        let early = rehydrate_after_maintenance(
            &store,
            WORKER_A,
            "boot-2",
            &reg,
            RecoveryPollConfig::default(),
        )
        .await
        .expect_err("must not rehydrate while draining");
        assert!(matches!(early, TurnLeaseError::Conflict(_)));

        let drain = drain_active_turns_for_maintenance(
            &store,
            &[ActiveTurnDrainHandle {
                session: Arc::clone(&session),
                step: Some(4),
                tool_cancel: cancel.clone(),
            }],
        )
        .await
        .expect("drain active turn");
        guard.stop();
        assert!(cancel.is_cancelled());
        assert_eq!(drain.parked_turn_ids, vec![turn_id.to_string()]);
        assert_eq!(drain.unsafe_tools_timed_out, 1);
        assert_eq!(drain.preserved_queued_input_ids.len(), 2);

        let cp = j1.load_checkpoint(turn_id).await.unwrap().expect("checkpoint");
        assert_eq!(cp.phase, TurnPhase::Parked);
        assert_eq!(cp.park_reason.as_deref(), Some(PARK_REASON_SELF_UPDATE_DRAIN));
        assert!(cp.clean_shutdown);
        assert_eq!(cp.crash_restarts, 0);
        assert_eq!(list_maintenance_parked_turn_ids(&store).unwrap(), vec![turn_id.to_string()]);
        (q1.id, q2.id)
    };

    // Run a real live triad swap (`imp up` -> `imp upgrade apply slot-v2`), which clears
    // `system:maintenance` back to `mode: "live"` on restart.
    let triad = LiveTriad::spawn(tmp.path(), data_dir.clone(), imp_bin.clone());
    let apply_out = triad
        .cli_cmd()
        .args([
            "upgrade",
            "apply",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--bin",
            imp_bin.to_str().unwrap(),
            "--slot",
            "slot-v2",
            "--soak-secs",
            "0",
            "--json",
        ])
        .output()
        .expect("run imp upgrade apply slot-v2");
    assert!(
        apply_out.status.success(),
        "upgrade apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&apply_out.stdout),
        String::from_utf8_lossy(&apply_out.stderr)
    );
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("slot-v2"));
    triad.shutdown().await;

    // Reopen SQLite Store post-restart: supervisor cleared maintenance -> rehydrate cleanly.
    let store2 = open_sqlite_store_at(&layout.store_path, false).await.expect("reopen sqlite");
    assert_eq!(
        read_maintenance_state(&store2).expect("read maintenance").mode,
        MaintenanceMode::Live
    );
    let rehydrated = rehydrate_after_maintenance(
        &store2,
        WORKER_A,
        "boot-2",
        &reg,
        RecoveryPollConfig::default(),
    )
    .await
    .expect("rehydrate after triad update");
    assert_eq!(rehydrated.resumed_turns.len(), 1);
    let resumed = &rehydrated.resumed_turns[0];
    assert_eq!(resumed.turn_id, turn_id);
    assert_eq!(resumed.checkpoint.phase, TurnPhase::Resuming);
    assert_eq!(resumed.checkpoint.step, 4);
    assert_eq!(resumed.checkpoint.crash_restarts, 0);
    // Safe tool replays; OneWay tool is NEVER double-executed (E_EXECUTION_UNKNOWN).
    assert_eq!(resumed.replay_tools.len(), 1);
    assert_eq!(resumed.replay_tools[0].id, "tc-safe-1");
    assert_eq!(resumed.synthesized_results.len(), 1);
    assert_eq!(resumed.synthesized_results[0].id, "tc-oneway-1");
    assert!(resumed.synthesized_results[0]
        .output
        .as_ref()
        .unwrap_err()
        .contains(E_EXECUTION_UNKNOWN));

    let ordered_ids: Vec<&str> = rehydrated.queued_inputs.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ordered_ids, vec![q1_id.as_str(), q2_id.as_str()]);
    for q in &rehydrated.queued_inputs {
        let placed = mark_queued_input_placed(&store2, WORKER_A, &q.id, q.version).expect("place");
        assert_eq!(placed.status, QueuedInputStatus::Placed);
    }
}

#[tokio::test]
async fn t_upd_05_concurrent_self_update_single_flight_409() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    let (r1, r2) = tokio::join!(
        SelfUpdateLeaseGuard::acquire(&layout, "run-a", None, None, 60_000, Duration::from_secs(15)),
        SelfUpdateLeaseGuard::acquire(&layout, "run-b", None, None, 60_000, Duration::from_secs(15)),
    );
    let (winner, loser_err) = match (r1, r2) {
        (Ok(g), Err(e)) | (Err(e), Ok(g)) => (g, e),
        (Ok(_), Ok(_)) => panic!("both concurrent self-update acquires succeeded"),
        (Err(e1), Err(e2)) => panic!("both concurrent acquires failed: {e1} / {e2}"),
    };
    assert!(loser_err.contains("409 Conflict"), "expected 409 Conflict: {loser_err}");
    assert!(
        loser_err.contains("E_UPDATE_IN_PROGRESS"),
        "expected E_UPDATE_IN_PROGRESS: {loser_err}"
    );

    // A concurrent `prepare_self_update` while the lease is held also returns 409 E_UPDATE_IN_PROGRESS.
    let opts = SelfUpdateOpts::new(CandidateSource::StagedBinary {
        bin_path: common::find_imp_binary(),
        ui_dir: None,
        target_rev: None,
    });
    let prep_err = match prepare_self_update(&layout, &opts, None).await {
        Ok(_) => panic!("concurrent prepare_self_update must fail"),
        Err(e) => e,
    };
    assert!(prep_err.contains("409 Conflict") && prep_err.contains("E_UPDATE_IN_PROGRESS"), "{prep_err}");
    assert!(staging_dirs(&layout.slots_dir).is_empty());

    winner.release(&layout, None, None).await.expect("release winner");
    let next =
        SelfUpdateLeaseGuard::acquire(&layout, "run-c", None, None, 60_000, Duration::from_secs(15))
            .await
            .expect("acquire after release");
    next.release(&layout, None, None).await.expect("release next");
}

#[tokio::test]
async fn t_upd_06_release_manifest_ed25519_url_traversal_and_allow_remote() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");
    let v1_stage = create_slot_with_exe(&layout, "staging-v1", "v1");
    promote_slot_with_wal(&layout, "r1", &v1_stage, "v1").expect("promote v1");
    complete_update_journal(&layout).expect("complete v1");

    let artifact = b"fake-signed-release-artifact-bytes";
    let artifact_sha = sha256_hex_bytes(artifact);
    let triple = current_release_target_triple();
    let seed_hex = "11".repeat(32);
    let current_build = BuildInfo {
        version: "0.4.2".into(),
        git_sha: Some("abc1234".into()),
        dirty_sha256: None,
        schema_version: 1,
        ui_bundle_digest: None,
    };

    let mut targets = BTreeMap::new();
    targets.insert(
        triple.clone(),
        ReleaseArtifactTarget {
            url: "https://github.com/danielsuo/impromptu/releases/download/v0.4.3/imp.tar.gz".into(),
            sha256: artifact_sha.clone(),
            bytes: artifact.len() as u64,
        },
    );
    let mut manifest = ReleaseManifest {
        schema_version: 1,
        server_version: "0.4.3".into(),
        min_compatible_schema: 1,
        targets,
        ui_bundle_version: None,
        ui_bundle_digest: None,
        summary: Some("release 0.4.3".into()),
        release_url: Some("https://github.com/danielsuo/impromptu/releases/tag/v0.4.3".into()),
        key_id: String::new(),
        signature: String::new(),
    };
    let pub_hex = sign_release_manifest(&mut manifest, &seed_hex, "release-key-1").expect("sign");
    let mut trusted = BTreeMap::new();
    trusted.insert("release-key-1".into(), pub_hex);

    // Valid manifest + artifact pass.
    let eval = manifest
        .verify_and_evaluate(&trusted, &current_build, &triple, false)
        .expect("valid manifest");
    assert!(eval.update_available);
    verify_release_artifact_bytes(artifact, &artifact_sha, artifact.len() as u64)
        .expect("valid artifact bytes");

    // Tampered Ed25519 signature rejected.
    let mut bad_sig = manifest.clone();
    let flipped = if bad_sig.signature.starts_with('0') { "1" } else { "0" };
    bad_sig.signature.replace_range(0..1, flipped);
    assert!(bad_sig.verify_and_evaluate(&trusted, &current_build, &triple, false).is_err());

    // Tampered payload after signing rejected.
    let mut bad_ver = manifest.clone();
    bad_ver.server_version = "0.4.4".into();
    assert!(bad_ver.verify_and_evaluate(&trusted, &current_build, &triple, false).is_err());

    // Non-loopback http:// URL rejected even when allow_loopback_http == true.
    let mut http_manifest = manifest.clone();
    http_manifest.targets.get_mut(&triple).unwrap().url = "http://example.com/imp.tar.gz".into();
    sign_release_manifest(&mut http_manifest, &seed_hex, "release-key-1").expect("re-sign http");
    assert!(http_manifest.verify_and_evaluate(&trusted, &current_build, &triple, true).is_err());

    // Corrupted artifact bytes rejected.
    assert!(verify_release_artifact_bytes(
        b"corrupted-release-artifact-bytes!!",
        &artifact_sha,
        artifact.len() as u64
    )
    .is_err());

    // Path-traversal (`../`) and symlink tar entries rejected fail-closed.
    let traversal_tgz = tmp.path().join("traversal.tar.gz");
    write_single_entry_tgz(&traversal_tgz, b"../escape.txt", b'0', b"", b"owned");
    let stage_a = tmp.path().join("extract_a");
    assert_eq!(
        extract_package_archive(&traversal_tgz, &stage_a).unwrap_err().code,
        PkgErrorCode::ArchiveUnsafe
    );
    assert!(!tmp.path().join("escape.txt").exists());

    let symlink_tgz = tmp.path().join("symlink.tar.gz");
    write_single_entry_tgz(&symlink_tgz, b"link", b'2', b"/etc/passwd", b"");
    let stage_b = tmp.path().join("extract_b");
    assert_eq!(
        extract_package_archive(&symlink_tgz, &stage_b).unwrap_err().code,
        PkgErrorCode::ArchiveUnsafe
    );

    // Default `[upgrade].allow_remote` is false and non-loopback bind is rejected.
    assert!(!UpgradeConfig::default().allow_remote);
    assert!(resolve_static_bind_addrs("0.0.0.0:0", false).await.is_err());

    // `slots/current` remained untouched.
    assert_eq!(read_slot_symlink(&layout.current_slot_link()).unwrap().as_deref(), Some("v1"));
}

#[tokio::test]
async fn t_upd_07_zero_secret_redaction_in_logs_catalog_and_inbox() {
    let tmp = TempDir::new().expect("tempdir");
    let layout = test_layout(tmp.path());
    bootstrap_zero_config(&layout).await.expect("bootstrap");

    let bearer_secret = "imp_secret_tok_987654";
    let api_key_secret = "sk-abc123def456ghi789";
    let url_pass_secret = "s3cr3tpass99";
    let leaky = format!(
        "Authorization: Bearer {bearer_secret} token={api_key_secret} https://user:{url_pass_secret}@example.com/repo"
    );

    // 1. Streamed build stderr (`UpdateStageEvent`).
    let fake_repo = tmp.path().join("repo");
    fs::create_dir_all(&fake_repo).unwrap();
    let (tx, mut rx) = tokio_mpsc::unbounded_channel::<UpdateStageEvent>();
    let opts = SelfUpdateOpts::new(CandidateSource::SourceBuild {
        repo_dir: fake_repo,
        build_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("printf '%s\\n' '{leaky}' >&2; exit 3"),
        ]),
        cargo_target_dir: None,
        skip_frontend: true,
        target_rev: None,
    });
    let err = match prepare_self_update(&layout, &opts, Some(&tx)).await {
        Ok(_) => panic!("failing build must error"),
        Err(e) => e,
    };
    drop(tx);
    let mut all_msgs = vec![err];
    while let Some(ev) = rx.recv().await {
        all_msgs.push(ev.message);
    }
    let joined = all_msgs.join("\n");
    assert!(joined.contains("[REDACTED]"), "expected redaction marker in logs: {joined}");
    for secret in [bearer_secret, api_key_secret, url_pass_secret] {
        assert!(!joined.contains(secret), "secret '{secret}' leaked in build logs: {joined}");
    }

    // 2. `UpdateCatalogSnapshot` persisted to Store.
    let cand = UpdateCandidate {
        source: "git".into(),
        current_rev: Some("abc1234".into()),
        target_rev: "def5678".into(),
        summary: Some(format!("feat: {leaky}")),
        metadata: Value::Null,
    };
    let snap = build_catalog_snapshot_from_probe(
        &UpgradeConfig::default(),
        CatalogProbeInput {
            detector_channel: Some("git"),
            probed: true,
            candidate: Some(&cand),
            build_info: BuildInfo {
                version: "0.4.2".into(),
                git_sha: Some("abc1234".into()),
                dirty_sha256: None,
                schema_version: 1,
                ui_bundle_digest: None,
            },
            packages: Vec::new(),
            checked_at_ms: 1_700_000_000_000,
            read_only: false,
        },
    );
    let store = open_sqlite_store_at(&layout.store_path, false).await.expect("open store");
    sync_update_catalog_to_store(&store, &Caller::new(DEFAULT_HUMAN_PRINCIPAL), &snap)
        .expect("sync catalog");
    let loaded = read_update_catalog_from_store(&store)
        .expect("read catalog")
        .expect("catalog exists");
    let catalog_json = serde_json::to_string(&loaded).unwrap();
    for secret in [bearer_secret, api_key_secret, url_pass_secret] {
        assert!(
            !catalog_json.contains(secret),
            "secret '{secret}' leaked in UpdateCatalogSnapshot: {catalog_json}"
        );
    }

    // 3. Rollback `InboxNode` (`attention:update_rolled_back`).
    let inbox_id = emit_rollback_inbox_node(
        &layout,
        None,
        None,
        "run-redact",
        "slot-bad",
        "slot-lkg",
        &leaky,
    )
    .await
    .expect("emit rollback inbox");
    let inbox_node = store.node_get(&inbox_id).unwrap().expect("inbox node exists");
    assert!(inbox_node.has_tag(UPDATE_ROLLED_BACK_ATTENTION));
    let inbox_json = serde_json::to_string(&inbox_node.body).unwrap();
    for secret in [bearer_secret, api_key_secret, url_pass_secret] {
        assert!(
            !inbox_json.contains(secret),
            "secret '{secret}' leaked in InboxNode: {inbox_json}"
        );
    }
}
