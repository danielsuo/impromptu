//! Tier 3 pinned provider CLI auth-contract & golden fixture suite
//! (`specs/cloud.md` §7.3, `INV-CLOUD-16`, `T-CLOUD-16`).
//!
//! Validates:
//! - 1:1 `[setup.auth]` metadata parity across `plugins/{claude,codex,gemini,acp}/plugin.toml`
//!   and `deploy/cloud/provider-cli-lock.json` (`claude`, `codex`, `agy`, `gemini`, `opencode`).
//! - `last_verified` manifest freshness via `evaluate_onboarding_freshness` and
//!   `audit_provider_onboarding` (plus injected stale/future/missing failures).
//! - Replay of version-tagged, redacted stdout/stderr golden fixtures under
//!   `packages/services/tests/fixtures/provider_auth/` through the real
//!   `SetupAuthManager` + `api_setup_auth_action` + `api_setup_auth_callback`
//!   (ANSI CSI/OSC-8, bracket/paren/quote/backtick-wrapped URLs, device codes,
//!   Path C loopback `redirect_uri` + PKCE `state` with child-PGID socket,
//!   spawn-piped OOB stdin, `0600` provider-home credential normalization,
//!   sensitive-line scrubbing, error banners, and PGID reap on cancel).
//! - `T-CLOUD-16(b)` injected renamed-flag and stale `last_verified` failures
//!   with actionable provider diagnostics.

#![forbid(unsafe_code)]

#[path = "support/spec.rs"]
mod spec_support;

use impromptu_core::plugin::{validate_manifest_setup, PluginSpec};
use impromptu_core::state::epoch_now_ms;
use impromptu_services::plugin_setup::{
    api_setup_auth_action, api_setup_auth_callback, audit_provider_onboarding,
    evaluate_onboarding_freshness, validate_setup_onboarding, HostRecipeExecutor, HostSetupProbe,
    HttpSetupAuthBody, HttpSetupAuthCallbackBody, OnboardingFreshnessStatus, SetupApiEnv,
    SetupAuthAction, SetupAuthCallbackMode, SetupAuthCallbackOptions, SetupAuthExecOptions,
    SetupAuthManager, SetupAuthSessionState, SetupAuthSessionView, SetupProbe,
};
use impromptu_services::secrets::{OneWayGate, SecretStore};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const FIXTURE_CLI_CFG_ENV: &str = "IMP_C7_FIXTURE_CLI_CFG";
const CALLBACK_CODE_SENTINEL: &str = "C7_CALLBACK_CODE_FIXTURE_99";
const FIXTURE_FILES: &[&str] = &[
    "claude_v2.1.0.json",
    "codex_v0.110.0.json",
    "agy_v1.0.0.json",
    "gemini_v0.20.0.json",
    "opencode_v1.0.0.json",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderFixture {
    schema_version: u32,
    provider: String,
    plugin: String,
    preset: Option<String>,
    binary: String,
    config_key: String,
    cli_version: String,
    version_output: String,
    provider_home: String,
    provider_home_env: String,
    cases: Vec<FixtureCase>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureCase {
    id: String,
    mode: String,
    action: String,
    headless: bool,
    expected_args: Vec<String>,
    #[serde(default)]
    redirect_host: Option<String>,
    #[serde(default)]
    redirect_path: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    stdout_lines: Vec<String>,
    stderr_lines: Vec<String>,
    #[serde(default)]
    expected_url: Option<String>,
    #[serde(default)]
    expected_user_code: Option<String>,
    #[serde(default)]
    oob_code: Option<String>,
    #[serde(default)]
    expected_output_contains: Option<String>,
    must_scrub: Vec<String>,
}

fn make_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(
            std::env::var_os("TEST_TMPDIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .unwrap_or_else(|| "/tmp".into()),
        )
        .expect("tempdir")
}

fn find_repo_root(base: &Path, depth: usize) -> Option<PathBuf> {
    if base.join("packages/claude/plugin.toml").is_file()
        && base.join("deploy/cloud/provider-cli-lock.json").is_file()
    {
        return Some(base.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(base).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_repo_root(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.parent().and_then(Path::parent) {
        if root.join("packages/claude/plugin.toml").is_file()
            && root.join("deploy/cloud/provider-cli-lock.json").is_file()
        {
            return root.to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_repo_root(Path::new(&srcdir), 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_repo_root(&cwd, 6) {
            return found;
        }
    }
    panic!("could not locate workspace root with packages/*/plugin.toml and provider-cli-lock.json");
}

fn load_real_spec(root: &Path, plugin: &str) -> PluginSpec {
    let dir = root.join("packages").join(plugin);
    spec_support::load_spec_with_grant(&dir, None, true)
        .unwrap_or_else(|e| panic!("load packages/{plugin}/plugin.toml: {e}"))
}

fn load_spec_from_toml(tmp: &Path, name: &str, toml_src: &str) -> PluginSpec {
    let dir = tmp.join(name);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("plugin.toml"), toml_src).expect("write plugin.toml");
    spec_support::load_spec_with_grant(&dir, None, true).expect("load mutated spec")
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path).expect("stat").permissions().mode() & 0o777
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_ok()
}

fn opt_cmd(v: &[String]) -> Value {
    if v.is_empty() {
        Value::Null
    } else {
        json!(v)
    }
}

fn validate_lock_against_manifests(
    lock: &Value,
    specs: &BTreeMap<String, PluginSpec>,
) -> Result<(), String> {
    if lock.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err("provider-cli-lock.json: schema_version must be 1".into());
    }
    let providers = lock
        .get("providers")
        .and_then(Value::as_object)
        .ok_or("provider-cli-lock.json: missing providers object")?;
    let expected: BTreeSet<&str> = ["claude", "codex", "agy", "gemini", "opencode"]
        .into_iter()
        .collect();
    let got: BTreeSet<&str> = providers.keys().map(String::as_str).collect();
    if got != expected {
        return Err(format!(
            "provider-cli-lock.json: provider set {got:?} != expected {expected:?}"
        ));
    }

    for (name, entry) in providers {
        let plugin = entry["plugin"]
            .as_str()
            .ok_or_else(|| format!("provider '{name}': missing plugin"))?;
        let spec = specs
            .get(plugin)
            .ok_or_else(|| format!("provider '{name}': unknown plugin '{plugin}'"))?;
        let setup = spec
            .setup
            .as_ref()
            .ok_or_else(|| format!("provider '{name}': plugin '{plugin}' missing [setup]"))?;
        let binary = entry["binary"]
            .as_str()
            .ok_or_else(|| format!("provider '{name}': missing binary"))?;
        let bin_decl = setup
            .requires_binaries
            .iter()
            .find(|b| b.binary.as_deref() == Some(binary))
            .ok_or_else(|| {
                format!("provider '{name}': binary '{binary}' missing from packages/{plugin}/plugin.toml")
            })?;
        if entry["min_version"] != json!(bin_decl.min_version) {
            return Err(format!(
                "provider '{name}': min_version {} != manifest {:?}",
                entry["min_version"], bin_decl.min_version
            ));
        }
        if entry["version_regex"] != json!(bin_decl.version_regex) {
            return Err(format!(
                "provider '{name}': version_regex {} != manifest {:?}",
                entry["version_regex"], bin_decl.version_regex
            ));
        }

        let auth = setup
            .auth
            .as_ref()
            .ok_or_else(|| format!("provider '{name}': plugin '{plugin}' missing [setup.auth]"))?;
        let (login, device_login, logout, status) = if plugin == "acp" {
            let preset = auth.presets.get(name).ok_or_else(|| {
                format!("provider '{name}': missing [setup.auth.presets.{name}] in acp/plugin.toml")
            })?;
            (
                opt_cmd(&preset.login_cmd),
                opt_cmd(&preset.device_login_cmd),
                Value::Null,
                Value::Null,
            )
        } else {
            (
                opt_cmd(&auth.login_cmd),
                opt_cmd(&auth.device_login_cmd),
                opt_cmd(&auth.logout_cmd),
                opt_cmd(&auth.probe_cmd),
            )
        };
        for (field, want) in [
            ("login_cmd", login),
            ("device_login_cmd", device_login),
            ("logout_cmd", logout),
            ("status_cmd", status),
        ] {
            if entry[field] != want {
                return Err(format!(
                    "provider '{name}': {field} drift: lock={} != packages/{plugin}/plugin.toml={want}",
                    entry[field]
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn t_cloud_16_manifest_metadata_lock_parity_and_freshness() {
    let root = repo_root();
    let tmp = make_tempdir("imp-c7-auth-meta-");
    let now_ms = epoch_now_ms();

    let mut specs = BTreeMap::new();
    for plugin in ["claude", "codex", "gemini", "acp"] {
        let spec = load_real_spec(&root, plugin);
        let setup = spec.setup.as_ref().expect("setup");
        validate_manifest_setup(&spec.name, setup, &spec.cmd, &spec.env)
            .unwrap_or_else(|e| panic!("{plugin} validate_manifest_setup: {e}"));
        validate_setup_onboarding(&spec.name, setup)
            .unwrap_or_else(|e| panic!("{plugin} validate_setup_onboarding: {e}"));

        let fresh = evaluate_onboarding_freshness(setup.last_verified.as_deref(), now_ms);
        assert_eq!(
            fresh.status,
            OnboardingFreshnessStatus::Fresh,
            "packages/{plugin}/plugin.toml last_verified is not fresh: {fresh:?}"
        );
        let audit_errs = audit_provider_onboarding(&spec, now_ms);
        assert!(
            audit_errs.is_empty(),
            "packages/{plugin}/plugin.toml onboarding audit errors: {audit_errs:?}"
        );
        specs.insert(plugin.to_string(), spec);
    }

    // `gemini` standalone plugin is API-key-only (CLI OAuth lives under acp.presets.gemini).
    let gem_setup = specs["gemini"].setup.as_ref().unwrap();
    assert!(gem_setup.auth.is_none());
    assert!(gem_setup.secrets.iter().any(|s| s.key == "GEMINI_API_KEY"));

    // Verify Path C / OOB / provider_home metadata on claude, codex, and acp presets.
    let claude_auth = specs["claude"].setup.as_ref().unwrap().auth.as_ref().unwrap();
    assert!(claude_auth.loopback_callback && claude_auth.oob_code_stdin);
    assert_eq!(claude_auth.provider_home.as_deref(), Some("claude"));
    assert_eq!(claude_auth.provider_home_env.as_deref(), Some("CLAUDE_CONFIG_DIR"));

    let codex_auth = specs["codex"].setup.as_ref().unwrap().auth.as_ref().unwrap();
    assert!(codex_auth.loopback_callback && !codex_auth.oob_code_stdin);
    assert_eq!(codex_auth.provider_home.as_deref(), Some("codex"));
    assert_eq!(codex_auth.provider_home_env.as_deref(), Some("CODEX_HOME"));

    let acp_presets = &specs["acp"].setup.as_ref().unwrap().auth.as_ref().unwrap().presets;
    assert!(acp_presets["agy"].loopback_callback && !acp_presets["agy"].oob_code_stdin);
    assert!(acp_presets["gemini"].loopback_callback && acp_presets["gemini"].oob_code_stdin);
    assert!(acp_presets["opencode"].loopback_callback && acp_presets["opencode"].oob_code_stdin);
    for pid in ["agy", "gemini", "opencode"] {
        assert_eq!(acp_presets[pid].provider_home.as_deref(), Some(pid));
        assert_eq!(acp_presets[pid].provider_home_env.as_deref(), Some("XDG_CONFIG_HOME"));
    }

    let lock: Value = serde_json::from_str(
        &fs::read_to_string(root.join("deploy/cloud/provider-cli-lock.json")).expect("read lock"),
    )
    .expect("parse lock");
    validate_lock_against_manifests(&lock, &specs)
        .expect("provider-cli-lock.json must match plugin.toml manifests 1:1");

    // T-CLOUD-16(b) mutation 1: injected renamed flag in codex device_login_cmd.
    let mut bad_codex = lock.clone();
    bad_codex["providers"]["codex"]["device_login_cmd"] = json!(["codex", "login", "--device-flow-v2"]);
    let err = validate_lock_against_manifests(&bad_codex, &specs)
        .expect_err("renamed codex flag must fail");
    assert!(
        err.contains("provider 'codex'")
            && err.contains("device_login_cmd")
            && err.contains("--device-flow-v2"),
        "unexpected diagnostic: {err}"
    );

    // T-CLOUD-16(b) mutation 2: injected renamed subcommand in claude login_cmd.
    let mut bad_claude = lock.clone();
    bad_claude["providers"]["claude"]["login_cmd"] = json!(["claude", "auth", "signin"]);
    let err = validate_lock_against_manifests(&bad_claude, &specs)
        .expect_err("renamed claude subcommand must fail");
    assert!(
        err.contains("provider 'claude'") && err.contains("login_cmd") && err.contains("signin"),
        "unexpected diagnostic: {err}"
    );

    // T-CLOUD-16(b) mutation 3: stale / future / missing last_verified.
    for plugin in ["claude", "codex", "gemini", "acp"] {
        let raw = fs::read_to_string(root.join(format!("packages/{plugin}/plugin.toml"))).unwrap();
        let cur_lv = specs[plugin].setup.as_ref().unwrap().last_verified.as_deref().unwrap();
        let stale_toml = raw.replace(
            &format!("last_verified = \"{cur_lv}\""),
            "last_verified = \"2025-01-01\"",
        );
        assert_ne!(stale_toml, raw);
        let stale_spec = load_spec_from_toml(tmp.path(), &format!("stale-{plugin}"), &stale_toml);
        let errs = audit_provider_onboarding(&stale_spec, now_ms);
        assert!(
            errs.iter().any(|e| e.contains(plugin) && e.contains("last_verified")),
            "expected stale last_verified diagnostic for {plugin}, got {errs:?}"
        );
    }
    assert_eq!(
        evaluate_onboarding_freshness(Some("2099-01-01"), now_ms).status,
        OnboardingFreshnessStatus::Future
    );
    assert_eq!(
        evaluate_onboarding_freshness(None, now_ms).status,
        OnboardingFreshnessStatus::Missing
    );
}

/// Hermetic self-re-exec fixture CLI entrypoint (no-op during normal test runs).
///
/// Mirrors `loopback_oauth_bridge_test.rs` so the loopback socket is genuinely
/// owned by a PID inside the `SetupAuthManager` child PGID (no `axum` in
/// `packages/services` deps; minimal single-request loopback stub).
#[test]
fn fixture_cli_helper_entrypoint() {
    let Ok(cfg_path) = std::env::var(FIXTURE_CLI_CFG_ENV) else {
        return;
    };
    let cfg: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read cfg")).expect("json");
    if let Some(pf) = cfg["pid_file"].as_str() {
        fs::write(pf, std::process::id().to_string()).expect("write pid");
    }
    let mode = cfg["mode"].as_str().expect("mode");
    let emit_lines = |port_str: &str| {
        for ln in cfg["stdout_lines"].as_array().expect("stdout_lines") {
            println!("{}", ln.as_str().unwrap().replace("{PORT}", port_str));
        }
        let _ = std::io::stdout().flush();
        for ln in cfg["stderr_lines"].as_array().expect("stderr_lines") {
            eprintln!("{}", ln.as_str().unwrap().replace("{PORT}", port_str));
        }
        let _ = std::io::stderr().flush();
    };

    match mode {
        "loopback" => {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let port = listener.local_addr().expect("local_addr").port();
            let port_str = port.to_string();
            if let Some(pf) = cfg["port_file"].as_str() {
                fs::write(pf, &port_str).expect("write port");
            }
            emit_lines(&port_str);

            let (mut stream, _) = listener.accept().expect("accept callback");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            if let Some(rf) = cfg["req_file"].as_str() {
                fs::write(rf, &buf[..n]).expect("write req");
            }
            let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = stream.write_all(resp);
            let _ = stream.flush();
            drop(stream);

            if let Some(home_env) = cfg["provider_home_env"].as_str() {
                if let Ok(home) = std::env::var(home_env) {
                    let cred = PathBuf::from(home).join("credentials.json");
                    fs::write(&cred, r#"{"fixture":true}"#).expect("write cred");
                    #[cfg(unix)]
                    set_mode(&cred, 0o644);
                }
            }
            if let Some(flag) = cfg["auth_flag"].as_str() {
                fs::write(flag, "1").expect("write auth flag");
            }
            std::process::exit(0);
        }
        "oob" => {
            emit_lines("");
            let mut input = String::new();
            let _ = std::io::stdin().read_to_string(&mut input);
            if let Some(sf) = cfg["stdin_file"].as_str() {
                fs::write(sf, &input).expect("write stdin");
            }
            if !input.trim().is_empty() {
                // Intentionally echo the code to verify SetupAuthManager scrubs it.
                println!("accepted {}", input.trim());
                let _ = std::io::stdout().flush();
                if let Some(flag) = cfg["auth_flag"].as_str() {
                    fs::write(flag, "1").expect("write auth flag");
                }
            }
            std::process::exit(0);
        }
        "device_code" => {
            emit_lines("");
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(0);
        }
        "error" => {
            emit_lines("");
            let rc = cfg["exit_code"].as_i64().unwrap_or(2) as i32;
            std::process::exit(rc);
        }
        other => panic!("unknown fixture mode: {other}"),
    }
}

#[cfg(unix)]
fn write_fixture_wrapper(
    dir: &Path,
    fixture: &ProviderFixture,
    expected_args: &[String],
    cfg_path: &Path,
    auth_flag: &Path,
    args_file: &Path,
) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let script = dir.join(&fixture.binary);
    let expected_joined = expected_args.join(" ");
    let body = format!(
        "#!/bin/sh\nset -eu\nif [ \"$*\" = \"--version\" ]; then\n  printf '%s\\n' '{ver}'\n  exit 0\nfi\nif [ \"$*\" = \"auth status\" ]; then\n  if [ -f '{flag}' ]; then echo '{{\"loggedIn\":true}}'; else echo '{{\"loggedIn\":false}}'; fi\n  exit 0\nfi\nif [ \"$*\" = \"login status\" ]; then\n  [ -f '{flag}' ]\n  exit $?\nfi\nprintf '%s' \"$*\" > '{args_file}'\nif [ \"$*\" != '{expected}' ]; then\n  printf 'error: unexpected argv: %s (expected: %s)\\n' \"$*\" '{expected}' >&2\n  exit 2\nfi\nexport {env}='{cfg}'\nexec '{exe}' --exact --nocapture fixture_cli_helper_entrypoint\n",
        ver = fixture.version_output,
        flag = auth_flag.display(),
        args_file = args_file.display(),
        expected = expected_joined,
        env = FIXTURE_CLI_CFG_ENV,
        cfg = cfg_path.display(),
        exe = exe.display(),
    );
    fs::write(&script, body).expect("write wrapper");
    set_mode(&script, 0o755);
    script
}

async fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(s) = fs::read_to_string(path) {
            if !s.trim().is_empty() {
                return s;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_for_session(
    mgr: &SetupAuthManager,
    plugin: &str,
    pred: impl Fn(&SetupAuthSessionView) -> bool,
    timeout: Duration,
    ctx: &str,
) -> SetupAuthSessionView {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(v) = mgr.get_session(plugin) {
            if pred(&v) {
                return v;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "[{ctx}] timed out waiting for session state on '{plugin}'; last={:?}",
            mgr.get_session(plugin)
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn assert_scrubbed(view: &SetupAuthSessionView, needles: &[&str], ctx: &str) {
    let joined = view.output_lines.join("\n");
    for n in needles {
        assert!(
            !joined.contains(n),
            "[{ctx}] output_lines leaked sensitive sentinel `{n}`: {joined:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn t_cloud_16_replay_all_provider_auth_golden_fixtures() {
    let root = repo_root();
    let fix_dir = root.join("packages/services/tests/fixtures/provider_auth");
    let mut on_disk: BTreeSet<String> = BTreeSet::new();
    for entry in fs::read_dir(&fix_dir).expect("readdir fixtures") {
        let name = entry.expect("entry").file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            on_disk.insert(name);
        }
    }
    let expected_files: BTreeSet<String> = FIXTURE_FILES.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(on_disk, expected_files, "unregistered or missing provider_auth fixture file");

    let mut total_cases = 0usize;
    let mut seen_providers = BTreeSet::new();
    for fname in FIXTURE_FILES {
        let raw = fs::read_to_string(fix_dir.join(fname)).expect("read fixture");
        let fixture: ProviderFixture =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {fname}: {e}"));
        assert_eq!(fixture.schema_version, 1, "{fname}");
        assert!(
            seen_providers.insert(fixture.provider.clone()),
            "duplicate fixture provider {}",
            fixture.provider
        );
        assert!(
            fixture.version_output.contains(&fixture.cli_version),
            "{fname} version_output must contain cli_version"
        );

        for case in &fixture.cases {
            total_cases += 1;
            let tmp = make_tempdir(&format!("imp-c7-{}-", case.id));
            let bin_dir = tmp.path().join("bin");
            let homes = tmp.path().join("provider-homes");
            fs::create_dir_all(&bin_dir).expect("mkdir bin");
            fs::create_dir_all(&homes).expect("mkdir homes");

            let cfg_path = tmp.path().join("case.json");
            let pid_file = tmp.path().join("cli.pid");
            let port_file = tmp.path().join("cli.port");
            let req_file = tmp.path().join("cli.req");
            let stdin_file = tmp.path().join("cli.stdin");
            let auth_flag = tmp.path().join("auth.ok");
            let args_file = tmp.path().join("cli.args");

            fs::write(
                &cfg_path,
                serde_json::to_string(&json!({
                    "mode": case.mode,
                    "stdout_lines": case.stdout_lines,
                    "stderr_lines": case.stderr_lines,
                    "exit_code": case.exit_code,
                    "pid_file": pid_file,
                    "port_file": port_file,
                    "req_file": req_file,
                    "stdin_file": stdin_file,
                    "auth_flag": auth_flag,
                    "provider_home_env": fixture.provider_home_env,
                }))
                .unwrap(),
            )
            .expect("write cfg");

            let cli = write_fixture_wrapper(
                &bin_dir,
                &fixture,
                &case.expected_args,
                &cfg_path,
                &auth_flag,
                &args_file,
            );

            let mut spec = load_real_spec(&root, &fixture.plugin);
            spec.config = json!({ &fixture.config_key: cli.to_string_lossy() });

            let secrets =
                SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
            let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
            let exec = HostRecipeExecutor;
            let entries = vec![(spec, true)];
            let env = SetupApiEnv {
                is_untrusted: false,
                plugins: &entries,
                secret_store: &secrets,
                probe: probe.as_ref(),
                executor: &exec,
                store: None,
            };
            let mgr = SetupAuthManager::default().with_provider_homes_dir(homes.clone());

            let action = match case.action.as_str() {
                "login" => SetupAuthAction::Login,
                "device_login" => SetupAuthAction::DeviceLogin,
                other => panic!("[{}] unknown action {other}", case.id),
            };
            let start = api_setup_auth_action(
                &env,
                Arc::clone(&probe),
                &mgr,
                &fixture.plugin,
                HttpSetupAuthBody {
                    action,
                    confirmed: true,
                    session_id: None,
                    headless: Some(case.headless),
                    preset: fixture.preset.clone(),
                },
                &SetupAuthExecOptions {
                    headless_or_remote: case.headless,
                    on_complete: None,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("[{}] start failed: {e:?}", case.id));
            let sid = start.session.expect("session").session_id;
            let scrub_refs: Vec<&str> = case.must_scrub.iter().map(String::as_str).collect();

            match case.mode.as_str() {
                "loopback" => {
                    let port = wait_for_file(&port_file, Duration::from_secs(5))
                        .await
                        .trim()
                        .to_string();
                    let view = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| v.state == SetupAuthSessionState::AwaitingCallback,
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    let ch = view.challenge.as_ref().expect("challenge");
                    let host = case.redirect_host.as_deref().expect("redirect_host");
                    let path = case.redirect_path.as_deref().expect("redirect_path");
                    let state = case.state.as_deref().expect("state");
                    let want_url = case.expected_url.as_deref().unwrap().replace("{PORT}", &port);
                    assert_eq!(ch.callback_mode, Some(SetupAuthCallbackMode::LoopbackUrl), "{}", case.id);
                    assert_eq!(ch.verification_url.as_deref(), Some(want_url.as_str()), "{}", case.id);
                    assert_eq!(
                        ch.expected_callback_origin.as_deref(),
                        Some(format!("http://{host}:{port}").as_str()),
                        "{}",
                        case.id
                    );
                    assert_eq!(ch.expected_callback_path.as_deref(), Some(path), "{}", case.id);
                    assert_eq!(ch.remaining_attempts, Some(3), "{}", case.id);
                    assert_scrubbed(&view, &scrub_refs, &case.id);

                    let cb_url = format!(
                        "http://{host}:{port}{path}?code={CALLBACK_CODE_SENTINEL}&state={state}"
                    );
                    let cb_resp = api_setup_auth_callback(
                        &env,
                        Arc::clone(&probe),
                        &mgr,
                        &fixture.plugin,
                        HttpSetupAuthCallbackBody {
                            session_id: sid,
                            callback_url: Some(Zeroizing::new(cb_url)),
                            authorization_code: None,
                            confirmed: true,
                        },
                        &SetupAuthCallbackOptions::default(),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("[{}] callback failed: {e:?}", case.id));
                    let resp_json = serde_json::to_string(&cb_resp).expect("serialize resp");
                    assert!(
                        !resp_json.contains(CALLBACK_CODE_SENTINEL),
                        "[{}] callback response leaked code",
                        case.id
                    );

                    let req_raw = wait_for_file(&req_file, Duration::from_secs(5)).await;
                    assert!(
                        req_raw.contains(&format!("code={CALLBACK_CODE_SENTINEL}")),
                        "[{}] child did not receive callback code",
                        case.id
                    );
                    let done = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| !v.state.is_active(),
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    assert_eq!(done.state, SetupAuthSessionState::Completed, "[{}] {done:?}", case.id);
                    assert_scrubbed(&done, &scrub_refs, &case.id);
                    assert_scrubbed(&done, &[CALLBACK_CODE_SENTINEL], &case.id);

                    let cred = homes.join(&fixture.provider_home).join("credentials.json");
                    assert_eq!(file_mode(&cred), 0o600, "[{}] cred must be 0600", case.id);
                }
                "oob" => {
                    let view = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| v.state == SetupAuthSessionState::AwaitingCode,
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    let ch = view.challenge.as_ref().expect("challenge");
                    assert_eq!(ch.callback_mode, Some(SetupAuthCallbackMode::OobCode), "{}", case.id);
                    assert_eq!(
                        ch.verification_url.as_deref(),
                        case.expected_url.as_deref(),
                        "{}",
                        case.id
                    );
                    assert_eq!(ch.user_code, None, "{}", case.id);
                    let oob_code = case.oob_code.as_deref().expect("oob_code");
                    let cb_resp = api_setup_auth_callback(
                        &env,
                        Arc::clone(&probe),
                        &mgr,
                        &fixture.plugin,
                        HttpSetupAuthCallbackBody {
                            session_id: sid,
                            callback_url: None,
                            authorization_code: Some(Zeroizing::new(oob_code.to_string())),
                            confirmed: true,
                        },
                        &SetupAuthCallbackOptions::default(),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("[{}] oob submit failed: {e:?}", case.id));
                    let resp_json = serde_json::to_string(&cb_resp).expect("serialize resp");
                    assert!(!resp_json.contains(oob_code), "[{}] response leaked oob_code", case.id);

                    let got_stdin = wait_for_file(&stdin_file, Duration::from_secs(5)).await;
                    assert_eq!(got_stdin.trim(), oob_code, "[{}]", case.id);
                    let done = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| !v.state.is_active(),
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    assert_eq!(done.state, SetupAuthSessionState::Completed, "[{}] {done:?}", case.id);
                    assert_scrubbed(&done, &scrub_refs, &case.id);
                }
                "device_code" => {
                    let view = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| {
                            v.state == SetupAuthSessionState::AwaitingUser
                                && v.challenge
                                    .as_ref()
                                    .is_some_and(|c| c.verification_url.is_some() && c.user_code.is_some())
                        },
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    let ch = view.challenge.as_ref().expect("challenge");
                    assert_eq!(ch.callback_mode, Some(SetupAuthCallbackMode::DeviceCode), "{}", case.id);
                    assert_eq!(
                        ch.verification_url.as_deref(),
                        case.expected_url.as_deref(),
                        "{}",
                        case.id
                    );
                    assert_eq!(
                        ch.user_code.as_deref(),
                        case.expected_user_code.as_deref(),
                        "{}",
                        case.id
                    );
                    assert_scrubbed(&view, &scrub_refs, &case.id);

                    let pid: u32 = wait_for_file(&pid_file, Duration::from_secs(2))
                        .await
                        .trim()
                        .parse()
                        .expect("pid");
                    mgr.cancel_session(
                        &fixture.plugin,
                        Some(&sid),
                        &OneWayGate::confirmed(Some("human:owner".into())),
                    )
                    .await
                    .expect("cancel");
                    let reap_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                    while pid_is_alive(pid) && tokio::time::Instant::now() < reap_deadline {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    assert!(!pid_is_alive(pid), "[{}] child PID {pid} not reaped within 2 s", case.id);
                }
                "error" => {
                    let done = wait_for_session(
                        &mgr,
                        &fixture.plugin,
                        |v| !v.state.is_active(),
                        Duration::from_secs(5),
                        &case.id,
                    )
                    .await;
                    assert_eq!(done.state, SetupAuthSessionState::Failed, "[{}] {done:?}", case.id);
                    assert_eq!(done.exit_code, case.exit_code, "[{}]", case.id);
                    if let Some(ref want) = case.expected_output_contains {
                        assert!(
                            done.output_lines.iter().any(|l| l.contains(want)),
                            "[{}] missing `{want}` in {:?}",
                            case.id,
                            done.output_lines
                        );
                    }
                    assert_scrubbed(&done, &scrub_refs, &case.id);
                }
                other => panic!("[{}] unknown mode {other}", case.id),
            }

            let got_args = fs::read_to_string(&args_file)
                .unwrap_or_else(|e| panic!("[{}] missing recorded argv: {e}", case.id));
            assert_eq!(
                got_args,
                case.expected_args.join(" "),
                "[{}] invoked CLI argv mismatch",
                case.id
            );
        }
    }
    let want_providers: BTreeSet<String> = ["claude", "codex", "agy", "gemini", "opencode"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(seen_providers, want_providers);
    assert_eq!(total_cases, 16, "expected all 16 golden fixture cases to run");
}
