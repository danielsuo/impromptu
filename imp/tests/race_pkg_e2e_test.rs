//! End-to-end package lifecycle suite for the `skills/create-package/fixtures/race/`
//! reference fixture (`Packages W3.7b`, `specs/packages.md` §§7.3, 8.2):
//! - `0 -> 1 -> 0` install/verify/uninstall lifecycle and re-install idempotency
//! - `T-PKG-14`: per-slot toggle and `Ring3a --link` reload path isolation
//! - `T-PKG-15`: reproducible packing and `Ring2` fail-closed tamper rejection

use flate2::read::GzDecoder;
use impromptu::pkg::archive::{write_sealed_archive, PackOpts, PackReport};
use impromptu::pkg::{
    check_package_codegen_freshness, disable_target, enable_target, generate_package_types,
    install_package, list_packages, read_lockfile, read_packages_config, uninstall_package,
    validate_package_dir, verify_installed_package, ImpUiManifestValidator, InstallOpts, PkgPaths,
    StorePolicyAndStoreSeeder, ToggleOpts, UninstallOpts, ValidateOpts, LOCKFILE_SCHEMA_VERSION,
};
use impromptu_core::pkg::{
    parse_package_manifest_str, sha256_hex_bytes, PackageManifest, PkgErrorCode, TrustRing,
    BUNDLE_MANIFEST_FILE, MAX_PROTOCOL_INSTRUCTIONS_BYTES, PACKAGE_MANIFEST_FILE,
};
use impromptu_store::{in_memory_store, Caller};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, UNIX_EPOCH};

const FIXTURE_REL: &str = "skills/create-package/fixtures/race";
const COORD_BIN_REL: &str = "protocol/coordinator/bin/race-coord";
const BENCH_BIN_REL: &str = "tool/bench/bin/race-bench";
const RACE_VIEW_NODE_ID: &str = "view_class:pkg:race.board";

const EXPECTED_FIXTURE_FILES: &[&str] = &[
    "package.toml",
    "protocol/PROTOCOL.md",
    COORD_BIN_REL,
    "protocol/coordinator/plugin.toml",
    "skill/race/SKILL.md",
    "state/schemas/summary.schema.json",
    BENCH_BIN_REL,
    "tool/bench/plugin.toml",
    "ui/board.css",
    "ui/board.ts",
    "ui/dist/board.js",
    "ui/plugin.toml",
    "ui/race.view.json",
    "ui/types.gen.d.ts",
];

const EXPECTED_SLOTS: &[&str] = &[
    "protocol",
    "skill/race",
    "state/schemas",
    "tool/bench",
    "ui",
];

const FORBIDDEN_SANDBOXED_KEYS: &[&str] = &[
    "entryUrl",
    "bootUrl",
    "layoutUrl",
    "styleBundleUrl",
    "layouts",
];

fn find_fixture_in_tree(dir: &Path, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let candidate = dir.join(FIXTURE_REL);
    if candidate.join(PACKAGE_MANIFEST_FILE).is_file() {
        return Some(candidate);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if let Some(found) = find_fixture_in_tree(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_race_fixture_dir() -> PathBuf {
    let manifest_dir = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    for base in manifest_dir.iter().chain(cwd.iter()) {
        for anc in base.ancestors() {
            let candidate = anc.join(FIXTURE_REL);
            if candidate.join(PACKAGE_MANIFEST_FILE).is_file() {
                return candidate;
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_fixture_in_tree(Path::new(&srcdir), 10) {
            return found;
        }
    }
    panic!("could not locate {FIXTURE_REL}/{PACKAGE_MANIFEST_FILE}");
}

fn copy_fixture_tree(src_root: &Path, src_dir: &Path, dst_dir: &Path, in_runfiles: bool) {
    fs::create_dir_all(dst_dir).unwrap();
    let mut entries: Vec<PathBuf> = fs::read_dir(src_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for src in entries {
        let name = src.file_name().and_then(|n| n.to_str()).unwrap();
        if matches!(name, "BUILD" | "BUILD.bazel") {
            continue;
        }
        // Follow runfile symlinks so the materialized fixture contains only regular files.
        let meta = fs::metadata(&src).unwrap();
        if meta.is_dir() {
            copy_fixture_tree(src_root, &src, &dst_dir.join(name), in_runfiles);
            continue;
        }
        assert!(
            meta.is_file(),
            "unexpected non-file fixture entry: {}",
            src.display()
        );
        let out_name = name
            .strip_suffix(".md.tmpl")
            .map_or_else(|| name.to_string(), |stem| format!("{stem}.md"));
        let dst = dst_dir.join(out_name);
        let bytes = fs::read(&src).unwrap();
        fs::write(&dst, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let rel = src
                .strip_prefix(src_root)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let src_exec = (meta.permissions().mode() & 0o111) != 0;
            let is_bin = matches!(rel.as_str(), COORD_BIN_REL | BENCH_BIN_REL);
            // Content-addressed test runfile trees may mount every input file as 0o555;
            // still assert source binaries carry +x and direct checkouts keep non-binaries -x.
            if is_bin {
                assert!(src_exec, "source fixture binary {rel} must be executable");
            } else if !in_runfiles {
                assert!(
                    !src_exec,
                    "source fixture non-binary {rel} must not be executable"
                );
            }
            let mode = if is_bin { 0o755 } else { 0o644 };
            fs::set_permissions(&dst, fs::Permissions::from_mode(mode)).unwrap();
        }
    }
}

fn collect_rel_entries(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd {
            let path = ent.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(rel);
            }
        }
    }
    out.sort();
    out
}

fn materialize_race_fixture(dst: &Path) {
    let src = find_race_fixture_dir();
    let in_runfiles = std::env::var_os("TEST_SRCDIR").is_some();
    copy_fixture_tree(&src, &src, dst, in_runfiles);
    let files = collect_rel_entries(dst);
    assert_eq!(
        files, EXPECTED_FIXTURE_FILES,
        "materialized race fixture inventory mismatch"
    );
    for rel in &files {
        let meta = fs::symlink_metadata(dst.join(rel)).unwrap();
        assert!(
            meta.file_type().is_file(),
            "expected regular file, got symlink/special: {rel}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for bin in [COORD_BIN_REL, BENCH_BIN_REL] {
            let mode = fs::metadata(dst.join(bin)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "{bin} must remain executable");
        }
    }
}

fn parse_manifest(pkg_dir: &Path) -> PackageManifest {
    let raw = fs::read_to_string(pkg_dir.join(PACKAGE_MANIFEST_FILE)).unwrap();
    parse_package_manifest_str(&raw).unwrap()
}

fn pack_reproducible(pkg_dir: &Path, manifest: &PackageManifest, out_path: &Path) -> PackReport {
    let opts = PackOpts {
        out_path: Some(out_path.to_path_buf()),
        reproducible: true,
        ..Default::default()
    };
    let guard = agent_test_common::env_lock();
    if std::env::var_os("SOURCE_DATE_EPOCH").is_none() {
        return write_sealed_archive(pkg_dir, manifest, &opts).unwrap();
    }
    drop(guard);
    agent_test_common::with_env("SOURCE_DATE_EPOCH", None, || {
        write_sealed_archive(pkg_dir, manifest, &opts).unwrap()
    })
}

fn set_tree_mtime(root: &Path, epoch_secs: u64) {
    let target = UNIX_EPOCH + Duration::from_secs(epoch_secs);
    for rel in collect_rel_entries(root) {
        let path = root.join(rel);
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(target).unwrap();
        let actual = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            actual.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            epoch_secs,
            "failed to pin mtime on {}",
            path.display()
        );
    }
}

fn read_and_validate_mvp_plugins(paths: &PkgPaths) -> Value {
    let raw = fs::read(&paths.mvp_plugins_path).unwrap();
    StaticUiHost::builder(StaticUiConfig::default())
        .embedded_asset("mvp_plugins.json", raw.clone())
        .build()
        .unwrap_or_else(|e| panic!("StaticUiHost rejected mvp_plugins.json: {e}"));
    serde_json::from_slice(&raw).unwrap()
}

fn assert_race_mvp_enabled(doc: &Value, expected_sha256: &str, expected_ring: &str) {
    let sha16 = &expected_sha256[..16];
    let enabled = doc["enabled"].as_array().expect("enabled[] array");
    assert_eq!(enabled.len(), 1, "expected only race in enabled[]: {doc}");
    let entry = &enabled[0];
    assert_eq!(entry["name"], "race");
    assert_eq!(entry["sha16"], sha16);
    assert_eq!(entry["trust"], "sandboxed");
    assert_eq!(entry["ring"], expected_ring);
    assert_eq!(entry["styleUrls"], json!([]));
    assert_eq!(
        entry["assetUrls"],
        json!([format!("/plugin-assets/race/{sha16}/ui/race.view.json")])
    );
    for key in FORBIDDEN_SANDBOXED_KEYS {
        assert!(
            entry.get(key).is_none(),
            "sandboxed mvp entry leaked {key}: {entry}"
        );
    }
    assert_eq!(entry["pages"][0]["id"], "race");
    assert_eq!(entry["pages"][0]["mode"], "frame");
    assert_eq!(
        entry["pages"][0]["frameUrl"],
        format!("/plugin-assets/race/{sha16}/ui/dist/board.js")
    );
    assert_eq!(entry["blocks"][0]["kind"], "race.board");
    assert_eq!(doc["disabled"], json!([]));
    let manifest_hash = doc["asset_manifest_hash"]
        .as_str()
        .expect("asset_manifest_hash");
    assert_eq!(manifest_hash.len(), 16);
    let ui_version = doc["ui_version"].as_str().expect("ui_version");
    assert!(
        ui_version.ends_with(&format!("-{manifest_hash}")),
        "ui_version '{ui_version}' must embed asset_manifest_hash '{manifest_hash}'"
    );
}

fn assert_only_host_owned_state(paths: &PkgPaths) {
    assert!(
        fs::symlink_metadata(paths.package_dir("race")).is_err(),
        "packages/race must be removed after uninstall"
    );
    assert!(
        !paths.lock_guard_path.exists(),
        "packages/.lock must not linger"
    );
    if paths.staging_dir.exists() {
        let staging_left: Vec<_> = fs::read_dir(&paths.staging_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            staging_left.is_empty(),
            "packages/.staging must be empty: {staging_left:?}"
        );
    }
    let mut pkg_subdirs: Vec<String> = fs::read_dir(&paths.packages_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    pkg_subdirs.sort();
    assert!(
        pkg_subdirs
            .iter()
            .all(|d| matches!(d.as_str(), ".generated" | ".staging")),
        "unexpected entries under packages/: {pkg_subdirs:?}"
    );
    let mut root_entries: Vec<String> = fs::read_dir(&paths.config_root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    root_entries.sort();
    assert_eq!(
        root_entries,
        vec![
            "config.toml".to_string(),
            "packages".to_string(),
            "packages.lock.toml".to_string(),
        ],
        "unexpected top-level entries or sibling scatter under config_root"
    );
    let mut gen_entries: Vec<String> = fs::read_dir(&paths.generated_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    gen_entries.sort();
    assert_eq!(
        gen_entries,
        vec!["mvp_plugins.json".to_string()],
        "unexpected entries under packages/.generated"
    );
    assert_eq!(
        collect_rel_entries(&paths.config_root),
        vec![
            "config.toml".to_string(),
            "packages.lock.toml".to_string(),
            "packages/.generated/mvp_plugins.json".to_string(),
        ],
        "only host-owned state files may remain after uninstall"
    );
}

fn run_imp(cfg_path: &Path, args: &[&str]) -> Output {
    let imp_bin = agent_test_common::find_imp_binary();
    let cfg_root = cfg_path.parent().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    Command::new(imp_bin)
        .env("XDG_CONFIG_HOME", cfg_root)
        .env("XDG_STATE_HOME", state_dir.path())
        .env_remove("SOURCE_DATE_EPOCH")
        .arg("--config")
        .arg(cfg_path)
        .args(args)
        .output()
        .unwrap()
}

fn run_imp_ok(cfg_path: &Path, args: &[&str]) -> Output {
    let out = run_imp(cfg_path, args);
    assert!(
        out.status.success(),
        "imp {args:?} failed (status={}):\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

struct RpcStub {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl RpcStub {
    fn spawn(bin: &Path, cwd: &Path) -> Self {
        let mut child = agent_test_common::retry_etxtbsy(|| {
            Command::new(bin)
                .current_dir(cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
        })
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn is_alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    fn call(&mut self, req: &Value) -> Value {
        let mut line = serde_json::to_string(req).unwrap();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        let mut resp = String::new();
        let n = self.stdout.read_line(&mut resp).unwrap();
        assert!(n > 0, "unexpected EOF from RPC stub for {req}");
        serde_json::from_str(&resp).unwrap_or_else(|e| panic!("invalid JSON '{resp}': {e}"))
    }

    fn shutdown(mut self, id: u64) {
        let resp = self.call(&json!({ "jsonrpc": "2.0", "id": id, "method": "shutdown" }));
        assert_eq!(resp["id"], id);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "RPC stub exited abnormally: {status}");
    }
}

impl Drop for RpcStub {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn cstr_trim(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap()
}

fn parse_octal(bytes: &[u8]) -> u64 {
    let s = cstr_trim(bytes).trim_matches([' ', '\0']);
    u64::from_str_radix(s, 8).unwrap_or_else(|e| panic!("invalid octal '{s}': {e}"))
}

fn assert_normalized_reproducible_archive(tgz_bytes: &[u8]) -> Vec<u8> {
    assert!(tgz_bytes.len() > 10, "gzip archive too short");
    assert_eq!(&tgz_bytes[0..2], &[0x1f, 0x8b], "gzip magic");
    assert_eq!(
        &tgz_bytes[4..8],
        &[0, 0, 0, 0],
        "gzip mtime must be normalized to 0"
    );
    assert_eq!(tgz_bytes[9], 255, "gzip OS byte must be normalized to 255");

    let mut tar_bytes = Vec::new();
    GzDecoder::new(tgz_bytes)
        .read_to_end(&mut tar_bytes)
        .unwrap();
    let mut offset = 0usize;
    let mut names = Vec::new();
    while offset + 512 <= tar_bytes.len() {
        let hdr = &tar_bytes[offset..offset + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name = cstr_trim(&hdr[0..100]);
        let prefix = cstr_trim(&hdr[345..500]);
        let full = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let mode = parse_octal(&hdr[100..108]);
        let uid = parse_octal(&hdr[108..116]);
        let gid = parse_octal(&hdr[116..124]);
        let size = parse_octal(&hdr[124..136]) as usize;
        let mtime = parse_octal(&hdr[136..148]);
        let uname = cstr_trim(&hdr[265..297]);
        let gname = cstr_trim(&hdr[297..329]);

        assert_eq!(&hdr[257..263], b"ustar\0", "ustar magic for {full}");
        assert_eq!(uid, 0, "uid must be 0 for {full}");
        assert_eq!(gid, 0, "gid must be 0 for {full}");
        assert_eq!(uname, "", "uname must be empty for {full}");
        assert_eq!(gname, "", "gname must be empty for {full}");
        assert_eq!(mtime, 0, "mtime must be 0 for {full}");
        let expected_mode = if matches!(full.as_str(), COORD_BIN_REL | BENCH_BIN_REL) {
            0o755
        } else {
            0o644
        };
        assert_eq!(mode, expected_mode, "normalized mode mismatch for {full}");

        names.push(full);
        offset += 512 + size.next_multiple_of(512);
    }
    assert_eq!(
        names.first().map(String::as_str),
        Some(BUNDLE_MANIFEST_FILE)
    );
    assert_eq!(
        &names[1..],
        EXPECTED_FIXTURE_FILES,
        "tar entries must be sorted 1:1"
    );
    tar_bytes
}

fn assert_tamper_rejected(paths: &PkgPaths, expected_rel: &str) {
    let err = match verify_installed_package(paths, "race") {
        Err(err) => err,
        Ok(sha) => {
            panic!("expected DigestMismatch after tampering {expected_rel}, got Ok({sha})");
        }
    };
    assert_eq!(
        err.code,
        PkgErrorCode::DigestMismatch,
        "unexpected code for {expected_rel}: {err}"
    );
    assert_eq!(err.code.as_str(), "E_PKG_DIGEST_MISMATCH");
    assert_eq!(
        err.path.as_deref(),
        Some(expected_rel),
        "wrong offending path: {err}"
    );

    let out = run_imp(&paths.config_path, &["pkg", "check", "--lock", "race"]);
    assert!(
        !out.status.success(),
        "imp pkg verify must fail after tampering {expected_rel}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("E_PKG_DIGEST_MISMATCH") && stderr.contains(expected_rel),
        "expected E_PKG_DIGEST_MISMATCH naming {expected_rel}, got stderr: {stderr}"
    );
}

#[tokio::test]
async fn race_fixture_zero_to_one_to_zero_lifecycle_and_reinstall_idempotency() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = tmp.path().join("race_src");
    materialize_race_fixture(&src_dir);

    let proto_v1 = fs::read_to_string(src_dir.join("protocol/PROTOCOL.md")).unwrap();
    let expected_snap_id = format!("ac_proto:sha256:{}", sha256_hex_bytes(proto_v1.as_bytes()));

    // Validate the real materialized fixture strictly (including checked-in ui/types.gen.d.ts).
    let validated = validate_package_dir(
        &src_dir,
        &ValidateOpts {
            ring: TrustRing::Ring2,
            strict: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .expect("race fixture must pass strict validation");
    assert_eq!(validated.manifest.name, "race");
    assert_eq!(validated.manifest.version, "1.0.0");
    assert_eq!(validated.manifest.namespace, "race");
    assert_eq!(validated.ring, TrustRing::Ring2);
    assert_eq!(validated.files.len(), EXPECTED_FIXTURE_FILES.len());
    assert_eq!(validated.ui_blocks.len(), 1);
    assert_eq!(validated.ui_blocks[0].kind, "race.board");
    assert_eq!(validated.ui_pages.len(), 1);
    assert_eq!(validated.ui_pages[0].id, "race");
    assert_eq!(validated.view_specs.len(), 1);
    assert_eq!(validated.view_specs[0].0, "race.board");
    assert_eq!(validated.skills.len(), 1);
    assert_eq!(validated.skills[0].name, "race");
    assert!(
        validated.skills[0]
            .description
            .contains("blinded k-way candidate race"),
        "unexpected skill description: {:?}",
        validated.skills[0].description
    );
    assert_eq!(
        validated.skills[0].tags,
        vec!["race", "benchmark", "protocol"]
    );
    assert_eq!(
        validated.skills[0].argument_hint.as_deref(),
        Some("<scope_id>")
    );
    assert_eq!(
        validated.protocol_snapshot_id.as_deref(),
        Some(expected_snap_id.as_str())
    );
    assert!(validated.policy_overlay.is_none());

    // Deterministic ui/types.gen.d.ts codegen: fresh in-place, identical across shuffled JSON keys,
    // and fails closed with E_PKG_CODEGEN_STALE on drift.
    let expected_dts = fs::read_to_string(src_dir.join("ui/types.gen.d.ts")).unwrap();
    check_package_codegen_freshness(&src_dir, &validated.manifest).unwrap();
    let cg_rep = generate_package_types(&src_dir, &validated.manifest, None, false).unwrap();
    assert!(cg_rep.unchanged);
    assert_eq!(cg_rep.schemas_processed, 1);
    assert_eq!(cg_rep.tools_processed, 1);
    assert_eq!(cg_rep.protocols_processed, 1);

    let shuffled_dir = tmp.path().join("race_shuffled");
    materialize_race_fixture(&shuffled_dir);
    let shuffled_schema = r##"{
  "$defs": {
    "CandidateEntry": {
      "properties": {
        "score": { "maximum": 1, "minimum": 0, "type": "number" },
        "passed": { "type": "boolean" },
        "elapsed_ms": { "minimum": 0, "type": "integer" },
        "alias": { "type": "string" }
      },
      "required": ["alias", "passed", "score"],
      "additionalProperties": false,
      "type": "object"
    }
  },
  "properties": {
    "winner_alias": { "type": ["string", "null"] },
    "scope_id": { "type": "string" },
    "protocol_ref": { "type": "string" },
    "candidates": { "items": { "$ref": "#/$defs/CandidateEntry" }, "type": "array" },
    "barrier_open": { "type": "boolean" }
  },
  "required": ["barrier_open", "candidates", "protocol_ref", "scope_id"],
  "additionalProperties": false,
  "type": "object",
  "title": "RaceSummary",
  "$schema": "https://json-schema.org/draft/2020-12/schema"
}
"##;
    let orig_schema =
        fs::read_to_string(src_dir.join("state/schemas/summary.schema.json")).unwrap();
    assert_ne!(shuffled_schema, orig_schema);
    assert_eq!(
        serde_json::from_str::<Value>(shuffled_schema).unwrap(),
        serde_json::from_str::<Value>(&orig_schema).unwrap(),
        "shuffled_schema must stay semantically equal to summary.schema.json"
    );
    fs::write(
        shuffled_dir.join("state/schemas/summary.schema.json"),
        shuffled_schema,
    )
    .unwrap();
    fs::remove_file(shuffled_dir.join("ui/types.gen.d.ts")).unwrap();
    let scratch_cfg = tmp.path().join("scratch_cfg/config.toml");
    run_imp_ok(
        &scratch_cfg,
        &["pkg", "check", src_dir.to_str().unwrap(), "--strict"],
    );
    run_imp_ok(
        &scratch_cfg,
        &["pkg", "codegen", shuffled_dir.to_str().unwrap()],
    );
    assert_eq!(
        fs::read_to_string(shuffled_dir.join("ui/types.gen.d.ts")).unwrap(),
        expected_dts,
        "codegen must be byte-identical across key-reordered schema inputs"
    );
    run_imp_ok(
        &scratch_cfg,
        &["pkg", "codegen", shuffled_dir.to_str().unwrap(), "--check"],
    );
    fs::write(
        shuffled_dir.join("ui/types.gen.d.ts"),
        format!("{expected_dts}// drift\n"),
    )
    .unwrap();
    let stale_err = validate_package_dir(
        &shuffled_dir,
        &ValidateOpts {
            ring: TrustRing::Ring2,
            strict: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .unwrap_err();
    assert_eq!(stale_err.code, PkgErrorCode::CodegenStale);

    // State 0: clean isolated config_dir.
    let cfg_root = tmp.path().join("config_dir");
    fs::create_dir_all(&cfg_root).unwrap();
    let cfg_path = cfg_root.join("config.toml");
    fs::write(&cfg_path, "# keep operator comment\n[ui]\nport = 17700\n").unwrap();
    let paths = PkgPaths::resolve(Some(&cfg_path));
    assert!(read_lockfile(&paths.lockfile_path)
        .unwrap()
        .package
        .is_empty());
    assert_eq!(
        list_packages(&paths)
            .unwrap()
            .packages
            .iter()
            .filter(|p| !p.builtin)
            .count(),
        0
    );
    assert!(!paths.package_dir("race").exists());

    // Pack sealed archive and transition 0 -> 1 via install_package + StorePolicyAndStoreSeeder.
    let tgz = tmp.path().join("race-1.0.0.tar.gz");
    let pack = pack_reproducible(&src_dir, &validated.manifest, &tgz);
    assert_eq!(pack.package_sha256, validated.package_sha256);

    let store = in_memory_store();
    let seeder =
        StorePolicyAndStoreSeeder::for_paths(store.clone(), Caller::new("human:alice"), &paths);
    let rep = install_package(
        &paths,
        &InstallOpts {
            source: tgz.display().to_string(),
            yes: true,
            sha256_pin: Some(pack.package_sha256.clone()),
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(rep.name, "race");
    assert_eq!(rep.ring, TrustRing::Ring2);
    assert!(rep.enabled);
    assert!(!rep.upgraded && !rep.already_installed);
    assert_eq!(rep.package_sha256, pack.package_sha256);
    assert_eq!(
        rep.protocol_snapshot_id.as_deref(),
        Some(expected_snap_id.as_str())
    );
    assert_eq!(rep.view_classes_seeded, 1);
    assert!(!rep.has_policy_overlay);

    // Verify packages.lock.toml.
    let lock = read_lockfile(&paths.lockfile_path).unwrap();
    assert_eq!(lock.schema_version, LOCKFILE_SCHEMA_VERSION);
    assert_eq!(lock.package.len(), 1);
    let locked = &lock.package[0];
    assert_eq!(locked.name, "race");
    assert_eq!(locked.version, "1.0.0");
    assert_eq!(locked.namespace, "race");
    assert_eq!(locked.ring, TrustRing::Ring2);
    assert_eq!(locked.source, "archive:race-1.0.0.tar.gz");
    assert_eq!(locked.package_sha256, pack.package_sha256);
    assert_eq!(
        locked.provides,
        vec!["protocol:race@1", "schema:race.summary@1"]
    );
    assert_eq!(locked.protocol_snapshot_ids, vec![expected_snap_id.clone()]);
    assert!(!locked.has_policy_overlay);
    assert!(locked.linked_source.is_none());
    assert_eq!(
        locked
            .resolved_requires
            .get("contract:agent_runtime@1")
            .map(String::as_str),
        Some("agent")
    );

    // Verify packages/.generated/mvp_plugins.json against StaticUiHost.
    let mvp_doc = read_and_validate_mvp_plugins(&paths);
    assert_race_mvp_enabled(&mvp_doc, &pack.package_sha256, "ring2");
    let first_mvp_bytes = fs::read(&paths.mvp_plugins_path).unwrap();

    // Verify config.toml comment preservation and all slot defaults.
    assert!(fs::read_to_string(&cfg_path)
        .unwrap()
        .contains("# keep operator comment"));
    let pkg_cfg = read_packages_config(&cfg_path).unwrap();
    let race_cfg = pkg_cfg
        .packages
        .get("race")
        .expect("race entry in config.toml");
    assert_eq!(race_cfg.enabled, Some(true));
    let slot_keys: Vec<&str> = race_cfg.slots.keys().map(String::as_str).collect();
    assert_eq!(slot_keys, EXPECTED_SLOTS);
    assert!(race_cfg.slots.values().all(|&v| v));

    // Verify seeded Store nodes (immutable ac.protocol snapshot + active view_class).
    let snap_node = store
        .node_get(&expected_snap_id)
        .unwrap()
        .expect("seeded protocol snapshot");
    assert_eq!(snap_node.version, 1);
    assert!(!snap_node.deleted);
    assert_eq!(snap_node.body["pinned_instructions"], proto_v1);
    let view_node = store
        .node_get(RACE_VIEW_NODE_ID)
        .unwrap()
        .expect("seeded view_class");
    assert_eq!(view_node.version, 1);
    assert_eq!(view_node.body["lifecycle"], "active");

    // Verify installed integrity via API and live `imp pkg verify`.
    assert_eq!(
        verify_installed_package(&paths, "race").unwrap(),
        pack.package_sha256
    );
    let ver_out = run_imp_ok(&cfg_path, &["pkg", "check", "--lock", "race", "--json"]);
    let ver_json: Value = serde_json::from_slice(&ver_out.stdout).unwrap();
    assert_eq!(
        ver_json,
        json!([{ "name": "race", "ok": true, "package_sha256": pack.package_sha256 }])
    );

    // In-place re-install of identical package_sha256 is an idempotent no-op.
    let rep_idem = install_package(
        &paths,
        &InstallOpts {
            source: tgz.display().to_string(),
            yes: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(rep_idem.already_installed && !rep_idem.upgraded);
    assert_eq!(rep_idem.view_classes_seeded, 0);
    assert_eq!(fs::read(&paths.mvp_plugins_path).unwrap(), first_mvp_bytes);

    // Transition 1 -> 0: uninstall cleanly and assert zero leftover files outside host-owned state.
    let un = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "race".into(),
            yes: true,
            ..Default::default()
        },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(!un.already_absent);
    assert_eq!(un.removed_packages, vec!["race"]);
    assert_eq!(
        un.retained_protocol_snapshots,
        vec![expected_snap_id.clone()]
    );
    assert!(un.deprecated_schemas_retained.is_empty());

    assert_only_host_owned_state(&paths);
    assert!(read_lockfile(&paths.lockfile_path)
        .unwrap()
        .package
        .is_empty());
    assert!(!read_packages_config(&cfg_path)
        .unwrap()
        .packages
        .contains_key("race"));
    assert!(fs::read_to_string(&cfg_path)
        .unwrap()
        .contains("# keep operator comment"));
    assert_eq!(
        list_packages(&paths)
            .unwrap()
            .packages
            .iter()
            .filter(|p| !p.builtin)
            .count(),
        0
    );
    let mvp_empty = read_and_validate_mvp_plugins(&paths);
    assert_eq!(mvp_empty["enabled"], json!([]));
    assert_eq!(mvp_empty["disabled"], json!([]));

    // Store keeps immutable ac.protocol snapshot intact and archives the view_class node.
    let snap_after = store
        .node_get(&expected_snap_id)
        .unwrap()
        .expect("retained snapshot");
    assert_eq!(snap_after.version, 1);
    assert!(!snap_after.deleted);
    assert_eq!(snap_after.body, snap_node.body);
    let view_after = store
        .node_get(RACE_VIEW_NODE_ID)
        .unwrap()
        .expect("archived view_class");
    assert_eq!(view_after.body["lifecycle"], "deprecated");
    assert!(view_after.tags.iter().any(|t| t == "archived"));

    let un_again = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "race".into(),
            yes: true,
            if_present: true,
            ..Default::default()
        },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(un_again.already_absent);

    // Clean re-install idempotency (0 -> 1 -> 1 -> 0) via live `imp` CLI.
    let cli_inst = run_imp_ok(
        &cfg_path,
        &[
            "pkg",
            "install",
            tgz.to_str().unwrap(),
            "--yes",
            "--sha256",
            &pack.package_sha256,
            "--json",
        ],
    );
    let cli_inst_json: Value = serde_json::from_slice(&cli_inst.stdout).unwrap();
    assert_eq!(cli_inst_json["name"], "race");
    assert_eq!(cli_inst_json["already_installed"], false);
    assert_eq!(cli_inst_json["package_sha256"], pack.package_sha256);
    assert_eq!(
        fs::read(&paths.mvp_plugins_path).unwrap(),
        first_mvp_bytes,
        "re-install must emit byte-identical mvp_plugins.json"
    );

    let cli_idem = run_imp_ok(
        &cfg_path,
        &["pkg", "install", tgz.to_str().unwrap(), "--yes", "--json"],
    );
    let cli_idem_json: Value = serde_json::from_slice(&cli_idem.stdout).unwrap();
    assert_eq!(cli_idem_json["already_installed"], true);

    let cli_ver = run_imp_ok(&cfg_path, &["pkg", "check", "--lock", "--json"]);
    let cli_ver_json: Value = serde_json::from_slice(&cli_ver.stdout).unwrap();
    assert_eq!(
        cli_ver_json,
        json!([{ "name": "race", "ok": true, "package_sha256": pack.package_sha256 }])
    );

    let cli_un = run_imp_ok(&cfg_path, &["pkg", "uninstall", "race", "--yes", "--json"]);
    let cli_un_json: Value = serde_json::from_slice(&cli_un.stdout).unwrap();
    assert_eq!(cli_un_json["removed_packages"], json!(["race"]));
    assert_only_host_owned_state(&paths);
}

#[tokio::test]
async fn t_pkg_14_per_slot_toggle_and_ring3a_link_reload_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let dev_dir = tmp.path().join("race_dev");
    materialize_race_fixture(&dev_dir);
    let canon_dev = fs::canonicalize(&dev_dir).unwrap();
    let proto_v1 = fs::read_to_string(dev_dir.join("protocol/PROTOCOL.md")).unwrap();

    let cfg_root = tmp.path().join("config_dir");
    fs::create_dir_all(&cfg_root).unwrap();
    let cfg_path = cfg_root.join("config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let store = in_memory_store();
    let seeder =
        StorePolicyAndStoreSeeder::for_paths(store.clone(), Caller::new("human:alice"), &paths);

    let link_opts = InstallOpts {
        source: dev_dir.display().to_string(),
        yes: true,
        link: true,
        ..Default::default()
    };
    let rep_0 = install_package(
        &paths,
        &link_opts,
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(rep_0.ring, TrustRing::Ring3a);
    let sha_0 = rep_0.package_sha256.clone();
    let v1_snap_id = rep_0.protocol_snapshot_id.clone().expect("v1 snapshot id");

    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(paths.package_dir("race")).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "Ring3a --link must create a symlink"
        );
        assert_eq!(fs::read_link(paths.package_dir("race")).unwrap(), canon_dev);
    }
    let lock_0 = read_lockfile(&paths.lockfile_path).unwrap();
    assert_eq!(
        lock_0.package[0].linked_source.as_deref(),
        Some(canon_dev.to_str().unwrap())
    );
    assert!(lock_0.package[0].source.starts_with("link:"));

    let mvp_0 = read_and_validate_mvp_plugins(&paths);
    assert_race_mvp_enabled(&mvp_0, &sha_0, "ring3a");
    let sha16_0 = mvp_0["enabled"][0]["sha16"].as_str().unwrap().to_string();
    let ui_ver_0 = mvp_0["ui_version"].as_str().unwrap().to_string();

    let v1_node = store
        .node_get(&v1_snap_id)
        .unwrap()
        .expect("v1 protocol node");
    assert_eq!(v1_node.version, 1);
    assert_eq!(v1_node.body["pinned_instructions"], proto_v1);
    let view_0 = store
        .node_get(RACE_VIEW_NODE_ID)
        .unwrap()
        .expect("v1 view_class node");
    assert_eq!(view_0.version, 1);

    // Start live coordinator and tool slot subprocesses from the linked package.
    let pkg_dir = paths.package_dir("race");
    let mut coord = RpcStub::spawn(
        &pkg_dir.join(COORD_BIN_REL),
        &pkg_dir.join("protocol/coordinator"),
    );
    let mut bench = RpcStub::spawn(&pkg_dir.join(BENCH_BIN_REL), &pkg_dir.join("tool/bench"));
    let coord_pid = coord.pid();
    let bench_pid = bench.pid();
    let hs_coord = coord.call(&json!({ "jsonrpc": "2.0", "id": 1, "method": "handshake" }));
    assert_eq!(hs_coord["result"]["name"], "race_coord");
    assert_eq!(hs_coord["result"]["version"], "1.0.0");
    let hs_bench = bench.call(&json!({ "jsonrpc": "2.0", "id": 1, "method": "handshake" }));
    assert_eq!(hs_bench["result"]["name"], "race_tool_bench");

    // Disable `race/ui`: moves `race` from enabled[] -> disabled[] while sibling slots stay active.
    let dis_rep = disable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();
    assert!(!dis_rep.enabled);
    assert_eq!(dis_rep.affected, vec!["race/ui"]);

    let listed = list_packages(&paths).unwrap();
    let race_entry = listed.packages.iter().find(|p| p.name == "race").unwrap();
    assert!(race_entry.enabled);
    assert_eq!(race_entry.slots.get("ui"), Some(&false));
    assert_eq!(race_entry.slots.get("protocol"), Some(&true));
    assert_eq!(race_entry.slots.get("tool/bench"), Some(&true));
    assert_eq!(race_entry.slots.get("skill/race"), Some(&true));
    assert_eq!(race_entry.slots.get("state/schemas"), Some(&true));

    let mvp_dis = read_and_validate_mvp_plugins(&paths);
    assert_eq!(mvp_dis["enabled"], json!([]));
    assert_eq!(mvp_dis["disabled"], json!(["race"]));
    assert_ne!(mvp_dis["ui_version"].as_str().unwrap(), ui_ver_0);
    assert_eq!(verify_installed_package(&paths, "race").unwrap(), sha_0);

    // Headless protocol coordinator & tool/bench remain live and responsive while UI is disabled.
    assert!(coord.is_alive() && coord.pid() == coord_pid);
    assert!(bench.is_alive() && bench.pid() == bench_pid);
    let coord_list = coord.call(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert_eq!(coord_list["id"], 2);
    assert_eq!(coord_list["result"]["tools"], json!([]));
    let bench_list = bench.call(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert_eq!(bench_list["result"]["tools"][0]["name"], "race_bench_run");
    assert_eq!(bench_list["result"]["tools"][0]["door"], "read");
    let bench_call = bench.call(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "race_bench_run", "arguments": { "candidate_id": "cand_a", "suite": "smoke" } }
    }));
    assert_eq!(bench_call["id"], 3);
    assert_eq!(
        bench_call["result"],
        json!({ "passed": true, "score": 1.0, "elapsed_ms": 12 })
    );

    // Unknown slot address fails closed.
    let bad_slot = disable_target(&paths, "race/nonexistent", &ToggleOpts::default()).unwrap_err();
    assert_eq!(bad_slot.code, PkgErrorCode::ManifestInvalid);

    // Re-enable restores mvp_plugins.json identically; verify CLI parity too.
    let en_rep = enable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();
    assert!(en_rep.enabled);
    assert_eq!(
        list_packages(&paths)
            .unwrap()
            .packages
            .iter()
            .find(|p| p.name == "race")
            .unwrap()
            .slots
            .get("ui"),
        Some(&true)
    );
    assert_eq!(read_and_validate_mvp_plugins(&paths), mvp_0);

    run_imp_ok(&cfg_path, &["pkg", "disable", "race/ui", "--json"]);
    let mvp_cli_dis = read_and_validate_mvp_plugins(&paths);
    assert_eq!(mvp_cli_dis["enabled"], json!([]));
    assert_eq!(mvp_cli_dis["disabled"], json!(["race"]));
    run_imp_ok(&cfg_path, &["pkg", "enable", "race/ui", "--json"]);
    assert_eq!(read_and_validate_mvp_plugins(&paths), mvp_0);

    // Disabling `race/protocol` keeps `race/tool/bench` enabled and `race` UI in enabled[].
    disable_target(&paths, "race/protocol", &ToggleOpts::default()).unwrap();
    let after_proto_dis = list_packages(&paths).unwrap();
    let race_pd = after_proto_dis
        .packages
        .iter()
        .find(|p| p.name == "race")
        .unwrap();
    assert_eq!(race_pd.slots.get("protocol"), Some(&false));
    assert_eq!(race_pd.slots.get("tool/bench"), Some(&true));
    assert_eq!(read_and_validate_mvp_plugins(&paths), mvp_0);
    enable_target(&paths, "race/protocol", &ToggleOpts::default()).unwrap();

    // (a) Ring3a --link UI asset edit: accepted in-place by verify; re-link bumps sha16 & ui_version
    // without touching protocol snapshots, view_class, or running subprocesses.
    let board_path = dev_dir.join("ui/dist/board.js");
    let mut board_js = fs::read_to_string(&board_path).unwrap();
    board_js.push_str("// dev-reload-v2\n");
    fs::write(&board_path, &board_js).unwrap();

    let sha_a = verify_installed_package(&paths, "race").unwrap();
    assert_ne!(
        sha_a, sha_0,
        "linked UI edit must yield a new live package_sha256"
    );
    let rep_a = install_package(
        &paths,
        &link_opts,
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(rep_a.upgraded && !rep_a.already_installed);
    assert_eq!(rep_a.package_sha256, sha_a);
    let mvp_a = read_and_validate_mvp_plugins(&paths);
    assert_race_mvp_enabled(&mvp_a, &sha_a, "ring3a");
    let sha16_a = mvp_a["enabled"][0]["sha16"].as_str().unwrap().to_string();
    let ui_ver_a = mvp_a["ui_version"].as_str().unwrap().to_string();
    assert_ne!(sha16_a, sha16_0, "UI asset change must bump sha16");
    assert_ne!(ui_ver_a, ui_ver_0, "UI asset change must bump ui_version");
    assert_eq!(
        read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
        vec![v1_snap_id.clone()]
    );
    assert_eq!(store.node_get(&v1_snap_id).unwrap().unwrap().version, 1);
    assert_eq!(
        store.node_get(RACE_VIEW_NODE_ID).unwrap().unwrap().version,
        1
    );
    assert!(coord.is_alive() && coord.pid() == coord_pid);
    assert!(bench.is_alive() && bench.pid() == bench_pid);
    assert_eq!(
        coord.call(&json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }))["id"],
        3
    );

    // (b) `ui/race.view.json` edit: CAS-updates view_class node while v1 protocol stays frozen.
    let view_path = dev_dir.join("ui/race.view.json");
    let mut view_json: Value =
        serde_json::from_str(&fs::read_to_string(&view_path).unwrap()).unwrap();
    view_json["title"] = json!("Race Leaderboard v2");
    fs::write(
        &view_path,
        serde_json::to_string_pretty(&view_json).unwrap() + "\n",
    )
    .unwrap();
    let rep_b = install_package(
        &paths,
        &link_opts,
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(rep_b.upgraded);
    let view_b = store.node_get(RACE_VIEW_NODE_ID).unwrap().unwrap();
    assert_eq!(view_b.version, 2);
    assert_eq!(view_b.body["spec"]["title"], "Race Leaderboard v2");
    assert_eq!(
        store.node_get(&v1_snap_id).unwrap().unwrap().body,
        v1_node.body
    );
    assert!(coord.is_alive() && coord.pid() == coord_pid);
    assert!(bench.is_alive() && bench.pid() == bench_pid);

    // (c) `protocol/PROTOCOL.md` v2 update: publishes new immutable snapshot extending v1 and
    // preserves active v1 snapshot byte-identical at version 1.
    let proto_v2 = format!("{proto_v1}\n## Revision 2\n\nTie-break by lowest `elapsed_ms`.\n");
    assert!(proto_v2.len() <= MAX_PROTOCOL_INSTRUCTIONS_BYTES);
    fs::write(dev_dir.join("protocol/PROTOCOL.md"), &proto_v2).unwrap();
    let expected_v2_id = format!("ac_proto:sha256:{}", sha256_hex_bytes(proto_v2.as_bytes()));
    assert_ne!(expected_v2_id, v1_snap_id);

    let rep_c = install_package(
        &paths,
        &link_opts,
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(rep_c.upgraded);
    assert_eq!(
        rep_c.protocol_snapshot_id.as_deref(),
        Some(expected_v2_id.as_str())
    );

    let v1_after = store
        .node_get(&v1_snap_id)
        .unwrap()
        .expect("v1 snapshot preserved");
    assert_eq!(v1_after.version, 1);
    assert!(!v1_after.deleted);
    assert_eq!(v1_after.body, v1_node.body);
    assert_eq!(
        v1_after.body["pinned_instructions"]
            .as_str()
            .unwrap()
            .as_bytes(),
        proto_v1.as_bytes()
    );

    let v2_node = store
        .node_get(&expected_v2_id)
        .unwrap()
        .expect("v2 snapshot seeded");
    assert_eq!(v2_node.version, 1);
    assert!(!v2_node.deleted);
    assert_eq!(v2_node.body["pinned_instructions"], proto_v2);
    assert_eq!(v2_node.body["extends"], v1_snap_id);

    let expected_snaps = vec![v1_snap_id.clone(), expected_v2_id.clone()];
    assert_eq!(
        read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
        expected_snaps
    );
    assert_eq!(
        store.node_get(RACE_VIEW_NODE_ID).unwrap().unwrap().version,
        2
    );
    assert!(coord.is_alive() && coord.pid() == coord_pid);
    assert!(bench.is_alive() && bench.pid() == bench_pid);

    // (d) `race-coord` binary update: atomic swap + restart leaves `race-bench` PID untouched.
    let coord_src = fs::read_to_string(dev_dir.join(COORD_BIN_REL)).unwrap();
    let coord_v2 = coord_src.replace("\"version\":\"1.0.0\"", "\"version\":\"1.0.1\"");
    assert_ne!(coord_v2, coord_src);
    let coord_tmp = dev_dir.join("protocol/coordinator/bin/.race-coord.tmp");
    agent_test_common::write_executable(&coord_tmp, &coord_v2);
    fs::rename(&coord_tmp, dev_dir.join(COORD_BIN_REL)).unwrap();
    let sha_d = verify_installed_package(&paths, "race").unwrap();
    assert_ne!(sha_d, rep_c.package_sha256);

    coord.shutdown(4);
    let mut coord = RpcStub::spawn(
        &pkg_dir.join(COORD_BIN_REL),
        &pkg_dir.join("protocol/coordinator"),
    );
    let hs_coord_v2 = coord.call(&json!({ "jsonrpc": "2.0", "id": 1, "method": "handshake" }));
    assert_eq!(hs_coord_v2["result"]["version"], "1.0.1");
    assert!(bench.is_alive() && bench.pid() == bench_pid);
    assert_eq!(
        bench.call(&json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call" }))["result"]
            ["passed"],
        true
    );

    // (e) `skill/race/SKILL.md` edit: re-validates updated SkillMeta while snapshots & PIDs hold.
    let skill_path = dev_dir.join("skill/race/SKILL.md");
    let skill_v2 = "---\nname: race\ndescription: \"Updated race v2 skill instructions.\"\ntags: [race, benchmark, protocol]\nargument-hint: \"<scope_id>\"\n---\n\n# Race v2\n\nFollow tie-break rule.\n";
    fs::write(&skill_path, skill_v2).unwrap();
    let val_e = validate_package_dir(
        &dev_dir,
        &ValidateOpts {
            ring: TrustRing::Ring3a,
            strict: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .unwrap();
    assert_eq!(
        val_e.skills[0].description,
        "Updated race v2 skill instructions."
    );
    let sha_e = verify_installed_package(&paths, "race").unwrap();
    assert_ne!(sha_e, sha_d);
    let v1_final = store.node_get(&v1_snap_id).unwrap().unwrap();
    assert_eq!(v1_final.version, 1);
    assert_eq!(v1_final.body, v1_node.body);
    let v2_final = store.node_get(&expected_v2_id).unwrap().unwrap();
    assert_eq!(v2_final.version, 1);
    assert_eq!(v2_final.body, v2_node.body);
    assert_eq!(
        store.node_get(RACE_VIEW_NODE_ID).unwrap().unwrap().version,
        2
    );
    assert!(coord.is_alive() && bench.is_alive() && bench.pid() == bench_pid);

    coord.shutdown(2);
    bench.shutdown(5);

    // Uninstalling a Ring3a --link package removes only the link, never the source dev directory.
    let un = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "race".into(),
            yes: true,
            ..Default::default()
        },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(un.retained_protocol_snapshots, expected_snaps);
    assert_only_host_owned_state(&paths);
    assert_eq!(collect_rel_entries(&dev_dir), EXPECTED_FIXTURE_FILES);
    assert_eq!(
        fs::read_to_string(dev_dir.join("protocol/PROTOCOL.md")).unwrap(),
        proto_v2
    );
}

#[tokio::test]
async fn t_pkg_15_reproducible_pack_and_ring2_tamper_rejection() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let src_a = dir_a.path().join("alpha/race_one");
    let src_b = dir_b.path().join("deep/nested/race_two");
    materialize_race_fixture(&src_a);
    materialize_race_fixture(&src_b);

    set_tree_mtime(&src_a, 1_600_000_000);
    set_tree_mtime(&src_b, 1_750_000_000);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Vary non-exec permission bits to verify ustar normalizes to 0o755 / 0o644.
        fs::set_permissions(src_b.join(BENCH_BIN_REL), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(
            src_b.join(PACKAGE_MANIFEST_FILE),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    let manifest_a = parse_manifest(&src_a);
    let manifest_b = parse_manifest(&src_b);
    let tgz_a = dir_a.path().join("first.tar.gz");
    let tgz_b = dir_b.path().join("second-name.tar.gz");

    let rep_a = pack_reproducible(&src_a, &manifest_a, &tgz_a);
    let rep_b = pack_reproducible(&src_b, &manifest_b, &tgz_b);
    assert_eq!(rep_a.file_count, EXPECTED_FIXTURE_FILES.len());
    assert_eq!(rep_a.created_at_ms, 0);
    assert!(rep_a.reproducible && rep_b.reproducible);
    assert_eq!(rep_a.package_sha256, rep_b.package_sha256);

    let bytes_a = fs::read(&tgz_a).unwrap();
    let bytes_b = fs::read(&tgz_b).unwrap();
    assert_eq!(
        bytes_a, bytes_b,
        "reproducible tarballs must be byte-identical across dirs/mtimes"
    );
    let tar_a = assert_normalized_reproducible_archive(&bytes_a);

    // CLI `imp pkg pack --reproducible` produces the exact same digest, gzip header, and ustar
    // stream (plus identical compressed bytes in release and direct Cargo builds; debug-mode
    // sandboxed zlib backends may randomize deflate level per process).
    let cli_cfg = dir_b.path().join("cli_cfg/config.toml");
    let tgz_cli = dir_b.path().join("cli-packed.tar.gz");
    let pack_out = run_imp_ok(
        &cli_cfg,
        &[
            "pkg",
            "pack",
            src_b.to_str().unwrap(),
            "--reproducible",
            "--out",
            tgz_cli.to_str().unwrap(),
            "--json",
        ],
    );
    let pack_json: Value = serde_json::from_slice(&pack_out.stdout).unwrap();
    assert_eq!(pack_json["package_sha256"], rep_a.package_sha256);
    assert_eq!(pack_json["created_at_ms"], 0);
    assert_eq!(pack_json["reproducible"], true);
    let cli_bytes = fs::read(&tgz_cli).unwrap();
    let tar_cli = assert_normalized_reproducible_archive(&cli_bytes);
    assert_eq!(&cli_bytes[..10], &bytes_a[..10], "gzip header mismatch");
    assert_eq!(
        sha256_hex_bytes(&tar_cli),
        sha256_hex_bytes(&tar_a),
        "CLI ustar payload must match write_sealed_archive byte-for-byte"
    );
    assert!(tar_cli == tar_a);
    if cfg!(not(debug_assertions)) || std::env::var_os("TEST_SRCDIR").is_none() {
        assert_eq!(
            sha256_hex_bytes(&cli_bytes),
            sha256_hex_bytes(&bytes_a),
            "CLI .tar.gz must match write_sealed_archive byte-for-byte"
        );
        assert!(cli_bytes == bytes_a);
    }

    // Flipping one executable bit changes package_sha256 and tarball bytes; restoring recovers both.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bench_b = src_b.join(BENCH_BIN_REL);
        fs::set_permissions(&bench_b, fs::Permissions::from_mode(0o644)).unwrap();
        let tgz_flip = dir_b.path().join("flipped.tar.gz");
        let rep_flip = pack_reproducible(&src_b, &manifest_b, &tgz_flip);
        assert_ne!(
            rep_flip.package_sha256, rep_a.package_sha256,
            "flipping one executable bit must change package_sha256"
        );
        assert_ne!(fs::read(&tgz_flip).unwrap(), bytes_a);

        fs::set_permissions(&bench_b, fs::Permissions::from_mode(0o755)).unwrap();
        let tgz_restored = dir_b.path().join("restored.tar.gz");
        let rep_restored = pack_reproducible(&src_b, &manifest_b, &tgz_restored);
        assert_eq!(rep_restored.package_sha256, rep_a.package_sha256);
        assert_eq!(fs::read(&tgz_restored).unwrap(), bytes_a);
    }

    // Mismatched --sha256 pin fails closed without installing packages/race.
    let bad_pin_paths = PkgPaths::resolve(Some(&dir_a.path().join("bad_pin_cfg/config.toml")));
    let wrong_pin = "0".repeat(64);
    assert_ne!(wrong_pin, rep_a.package_sha256);
    let pin_err = install_package(
        &bad_pin_paths,
        &InstallOpts {
            source: tgz_a.display().to_string(),
            yes: true,
            sha256_pin: Some(wrong_pin),
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(pin_err.code, PkgErrorCode::DigestMismatch);
    assert!(!bad_pin_paths.package_dir("race").exists());

    // Install Ring2 `race` from the sealed reproducible archive.
    let cfg_path = dir_a.path().join("ring2_cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let inst = install_package(
        &paths,
        &InstallOpts {
            source: tgz_a.display().to_string(),
            yes: true,
            sha256_pin: Some(rep_a.package_sha256.clone()),
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert_eq!(inst.ring, TrustRing::Ring2);
    assert_eq!(
        verify_installed_package(&paths, "race").unwrap(),
        rep_a.package_sha256
    );

    // Individually tamper 1 byte (preserving exact byte length and permissions) across UI, tool,
    // coordinator binary, skill, and PROTOCOL.md.
    let installed_dir = paths.package_dir("race");
    for rel in [
        "ui/dist/board.js",
        BENCH_BIN_REL,
        COORD_BIN_REL,
        "skill/race/SKILL.md",
        "protocol/PROTOCOL.md",
    ] {
        let target = installed_dir.join(rel);
        let orig = fs::read(&target).unwrap();
        let orig_perms = fs::metadata(&target).unwrap().permissions();
        assert!(!orig.is_empty(), "{rel} must be non-empty");
        let mut tampered = orig.clone();
        tampered[0] ^= 0x01;
        assert_eq!(tampered.len(), orig.len());
        fs::write(&target, &tampered).unwrap();
        fs::set_permissions(&target, orig_perms.clone()).unwrap();

        assert_tamper_rejected(&paths, rel);

        fs::write(&target, &orig).unwrap();
        fs::set_permissions(&target, orig_perms).unwrap();
        assert_eq!(
            verify_installed_package(&paths, "race").unwrap(),
            rep_a.package_sha256
        );
    }

    // Drop an unexpected extra.txt -> fails closed with E_PKG_DIGEST_MISMATCH.
    let extra = installed_dir.join("extra.txt");
    fs::write(&extra, b"unexpected\n").unwrap();
    assert_tamper_rejected(&paths, "extra.txt");
    fs::remove_file(&extra).unwrap();
    assert_eq!(
        verify_installed_package(&paths, "race").unwrap(),
        rep_a.package_sha256
    );

    // Flipping an installed file's executable bit also fails closed with E_PKG_DIGEST_MISMATCH.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bench_inst = installed_dir.join(BENCH_BIN_REL);
        fs::set_permissions(&bench_inst, fs::Permissions::from_mode(0o644)).unwrap();
        assert_tamper_rejected(&paths, BENCH_BIN_REL);
        fs::set_permissions(&bench_inst, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            verify_installed_package(&paths, "race").unwrap(),
            rep_a.package_sha256
        );
    }

    // Replacing `race-coord` with a sentinel script fails closed and never spawns it during verify.
    let coord_inst = installed_dir.join(COORD_BIN_REL);
    let orig_coord = fs::read(&coord_inst).unwrap();
    let orig_coord_perms = fs::metadata(&coord_inst).unwrap().permissions();
    let sentinel = dir_a.path().join("race_coord_spawned.sentinel");
    let escaped = sentinel.display().to_string().replace('\'', "'\\''");
    agent_test_common::write_executable(&coord_inst, &format!("#!/bin/sh\ntouch '{escaped}'\n"));
    assert_tamper_rejected(&paths, COORD_BIN_REL);
    assert!(
        !sentinel.exists(),
        "tampered race-coord must never be spawned during verify"
    );
    fs::write(&coord_inst, &orig_coord).unwrap();
    fs::set_permissions(&coord_inst, orig_coord_perms).unwrap();
    assert_eq!(
        verify_installed_package(&paths, "race").unwrap(),
        rep_a.package_sha256
    );
}
