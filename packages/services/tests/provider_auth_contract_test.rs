//! Tier 3 pinned provider CLI auth-contract & golden fixture suite
//! (`specs/cloud.md` §7.3, `INV-CLOUD-16`, `T-CLOUD-16`).
//!
//! Validates:
//! - 1:1 `[setup.auth]` metadata parity across `plugins/{claude,codex,gemini,acp}/plugin.toml`
//!   and `tools/deploy/cloud/provider-cli-lock.json` (`claude`, `codex`, `agy`, `gemini`, `opencode`).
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
    api_list_plugins_setup, api_setup_auth_action, api_setup_auth_callback,
    append_builtin_setup_entries, audit_provider_onboarding, evaluate_onboarding_freshness,
    validate_setup_onboarding, AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor,
    HostSetupProbe, HttpSetupAuthBody, HttpSetupAuthCallbackBody, OnboardingFreshnessStatus,
    SetupApiEnv, SetupApiError, SetupAuthAction, SetupAuthCallbackMode, SetupAuthCallbackOptions,
    SetupAuthExecOptions, SetupAuthManager, SetupAuthSessionState, SetupAuthSessionView,
    SetupProbe,
};
use impromptu_services::secrets::SecretStore;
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
        && base.join("tools/deploy/cloud/provider-cli-lock.json").is_file()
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
            && root.join("tools/deploy/cloud/provider-cli-lock.json").is_file()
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
    for plugin in ["claude", "codex", "gemini", "grok", "acp"] {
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

    // `grok` standalone plugin is API-key-only (no CLI binary or CLI auth track).
    let grok_setup = specs["grok"].setup.as_ref().unwrap();
    assert!(grok_setup.auth.is_none());
    assert!(grok_setup.requires_binaries.is_empty());
    assert!(grok_setup.secrets.iter().any(|s| s.key == "XAI_API_KEY"));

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
    assert!(acp_presets["agy"].loopback_callback && acp_presets["agy"].oob_code_stdin);
    assert_eq!(acp_presets["agy"].login_cmd, vec!["agy", "login"]);
    assert_eq!(
        acp_presets["agy"].device_login_cmd,
        vec!["agy", "login", "--no-browser"]
    );
    assert!(acp_presets["gemini"].loopback_callback && acp_presets["gemini"].oob_code_stdin);
    assert!(acp_presets["opencode"].loopback_callback && acp_presets["opencode"].oob_code_stdin);
    assert!(acp_presets["opencode"].device_login_cmd.is_empty());
    assert!(acp_presets["muse"].loopback_callback && acp_presets["muse"].oob_code_stdin);
    for (pid, want_env) in [
        ("agy", "XDG_CONFIG_HOME"),
        ("gemini", "XDG_CONFIG_HOME"),
        ("opencode", "XDG_DATA_HOME"),
        ("muse", "XDG_CONFIG_HOME"),
    ] {
        assert_eq!(acp_presets[pid].provider_home.as_deref(), Some(pid));
        assert_eq!(acp_presets[pid].provider_home_env.as_deref(), Some(want_env));
    }

    let lock: Value = serde_json::from_str(
        &fs::read_to_string(root.join("tools/deploy/cloud/provider-cli-lock.json")).expect("read lock"),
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
    for plugin in ["claude", "codex", "gemini", "grok", "acp"] {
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
                    mgr.cancel_session(&fixture.plugin, Some(&sid))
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
                        let msg = done.message.as_deref().unwrap_or_default();
                        assert!(
                            msg.contains(want),
                            "[{}] failure message must surface stderr `{want}`, got `{msg}`",
                            case.id
                        );
                        assert!(
                            done.guidance.as_deref().is_some_and(|g| !g.trim().is_empty()),
                            "[{}] failure must include actionable guidance",
                            case.id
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
    assert_eq!(total_cases, 17, "expected all 17 golden fixture cases to run");
}

struct StubReadyUnauthedProbe;

impl SetupProbe for StubReadyUnauthedProbe {
    fn has_binary(&self, _: &str) -> bool {
        true
    }
    fn probe_binary(
        &self,
        decl: &impromptu_core::plugin::SetupBinaryDecl,
        _: Option<&str>,
    ) -> BinaryProbeOutcome {
        let bin = decl.binary.as_deref().unwrap_or(&decl.name);
        let ver = decl.min_version.as_deref().unwrap_or("1.0.0");
        BinaryProbeOutcome::Found {
            path: format!("/usr/local/bin/{bin}"),
            version_output: format!("{bin} {ver}"),
        }
    }
    fn probe_auth(
        &self,
        _: &str,
        _: &impromptu_core::plugin::SetupAuthDecl,
    ) -> AuthProbeOutcome {
        AuthProbeOutcome::Unauthenticated { detail: None }
    }
}

fn load_all_seven_provider_entries(root: &Path) -> Vec<(PluginSpec, bool)> {
    let mut entries: Vec<(PluginSpec, bool)> = ["claude", "codex", "gemini", "grok", "acp"]
        .into_iter()
        .map(|name| (load_real_spec(root, name), true))
        .collect();
    append_builtin_setup_entries(&mut entries, &[], None, None, &BTreeSet::new());
    entries
}

#[test]
fn all_seven_providers_setup_list_json_is_two_way_with_exact_auth_commands() {
    let root = repo_root();
    let tmp = make_tempdir("imp-7620-setup-list-");
    let entries = load_all_seven_provider_entries(&root);
    let secrets = SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
    let probe = StubReadyUnauthedProbe;
    let exec = HostRecipeExecutor;
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: &secrets,
        probe: &probe,
        executor: &exec,
        store: None,
    };
    let overview = api_list_plugins_setup(&env).expect("setup.list");
    let val = serde_json::to_value(&overview).expect("serialize setup.list");
    let by_id: BTreeMap<String, &Value> = val["plugins"]
        .as_array()
        .expect("plugins array")
        .iter()
        .map(|p| (p["plugin"].as_str().expect("plugin id").to_string(), p))
        .collect();

    type ExpectedAuth = (&'static [&'static str], &'static [&'static str], &'static [&'static str], bool);
    let expected: [(&str, Option<ExpectedAuth>); 8] = [
        ("claude", Some((&["claude", "auth", "login"], &[], &["claude", "auth", "logout"], false))),
        ("codex", Some((&["codex", "login"], &["codex", "login", "--device-auth"], &["codex", "logout"], false))),
        ("gemini", None),
        ("grok", None),
        ("agy", Some((&["agy", "login"], &["agy", "login", "--no-browser"], &["agy", "logout"], false))),
        ("opencode", Some((&["opencode", "auth", "login"], &[], &[], true))),
        ("muse", Some((&["muse", "login"], &[], &["muse", "logout"], false))),
        ("acp", Some((&[], &[], &[], false))),
    ];
    let as_vec = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    for (id, want_auth) in expected {
        let rep = by_id.get(id).unwrap_or_else(|| panic!("missing provider {id}"));
        match want_auth {
            None => {
                assert!(rep.get("auth").is_none_or(Value::is_null), "{id} must be API-only");
                assert_eq!(rep["cli_access"]["declared"], json!(false), "{id}");
            }
            Some((login, dev, logout, req_term)) => {
                assert_eq!(rep["auth"]["door"], json!("two_way"), "{id} auth.door");
                assert_eq!(rep["cli_access"]["door"], json!("two_way"), "{id} cli_access.door");
                assert_eq!(as_vec(&rep["auth"]["login_cmd"]), login, "{id} login_cmd");
                assert_eq!(as_vec(&rep["auth"]["device_login_cmd"]), dev, "{id} device_login_cmd");
                assert_eq!(as_vec(&rep["auth"]["logout_cmd"]), logout, "{id} logout_cmd");
                assert_eq!(
                    rep["cli_access"]["requires_terminal"].as_bool().unwrap_or(false),
                    req_term,
                    "{id} requires_terminal"
                );
            }
        }
        // Zero one-way / irreversible tags or copy across auth, steps, secrets, and summaries.
        for field in [
            "auth",
            "cli_access",
            "api_access",
            "steps",
            "secrets",
            "summary",
            "next_action",
            "update_instructions",
        ] {
            if let Some(fv) = rep.get(field) {
                let lower = fv.to_string().to_ascii_lowercase();
                for bad in ["one-way", "one_way", "oneway", "one way", "irreversible", "acp --login"] {
                    assert!(
                        !lower.contains(bad),
                        "provider `{id}` field `{field}` contains forbidden `{bad}`: {fv}"
                    );
                }
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn derived_agy_muse_opencode_and_gemini_acp_stub_cli_flows() {
    use std::os::unix::fs::PermissionsExt;

    let root = repo_root();
    let tmp = make_tempdir("imp-7620-stubs-");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let write_stub = |name: &str, body: &str| -> PathBuf {
        let p = bin_dir.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let agy_log = tmp.path().join("agy.log");
    let agy_flag = tmp.path().join("agy.authed");
    let agy_code = tmp.path().join("agy.code");
    let agy_bin = write_stub(
        "agy",
        &format!(
            r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then echo "agy version 1.2.0"; exit 0; fi
printf 'ARGS=%s|BR=%s|NB=%s|KEY=%s\n' "$*" "${{BROWSER-}}" "${{NO_BROWSER-}}" "${{GEMINI_API_KEY-<UNSET>}}" >> '{log}'
if [ "${{1:-}}" = "login" ] && [ "${{2:-}}" = "--status" ]; then
  if [ -f '{flag}' ]; then echo "Signed in as user@example.com (Google OAuth)."; exit 0; fi
  echo "not signed in"; exit 1
fi
if [ "${{1:-}}" = "login" ] && [ "${{2:-}}" = "--no-browser" ]; then
  echo "https://auth.example.com/o/oauth2/v2/auth?client_id=agy&state=AGY_HOSTED_STATE_99"
  printf 'Paste authorization code or callback URL: '
  IFS= read -r code
  printf '%s' "$code" > '{code}'
  touch '{flag}'
  echo "Signed in."
  exit 0
fi
if [ "${{1:-}}" = "logout" ]; then rm -f '{flag}'; echo "Signed out."; exit 0; fi
echo "Error: unexpected args: $*" >&2
exit 1
"#,
            log = agy_log.display(),
            flag = agy_flag.display(),
            code = agy_code.display(),
        ),
    );

    let muse_log = tmp.path().join("muse.log");
    let muse_flag = tmp.path().join("muse.authed");
    let muse_fail = tmp.path().join("muse.fail");
    let muse_bin = write_stub(
        "muse",
        &format!(
            r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = "--version" ]; then echo "muse 0.4.0"; exit 0; fi
printf 'ARGS=%s|NB=%s\n' "$*" "${{NO_BROWSER-}}" >> '{log}'
if [ "${{1:-}}" = "auth" ] && [ "${{2:-}}" = "status" ]; then
  if [ -f '{flag}' ]; then echo '{{"loggedIn":true}}'; exit 0; fi
  echo '{{"loggedIn":false}}'; exit 1
fi
if [ "${{1:-}}" = "login" ]; then
  if [ -f '{fail}' ]; then echo "Error: OAuth consent cancelled by user" >&2; exit 1; fi
  echo "https://auth.example.com/muse/oauth?state=MUSE_STATE_1"
  IFS= read -r code
  [ "$code" = "MUSE_CODE_123456" ]
  touch '{flag}'
  exit 0
fi
if [ "${{1:-}}" = "logout" ]; then rm -f '{flag}'; exit 0; fi
echo "Error: unknown command \"$1\"" >&2
exit 1
"#,
            log = muse_log.display(),
            flag = muse_flag.display(),
            fail = muse_fail.display(),
        ),
    );

    let oc_bin = write_stub(
        "opencode",
        r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then echo "opencode 2.0.0"; exit 0; fi
echo "Error: opencode auth login requires an interactive terminal (not a TTY)" >&2
exit 1
"#,
    );

    let mut entries = load_all_seven_provider_entries(&root);
    for (spec, _) in &mut entries {
        match spec.name.as_str() {
            "agy" => spec.config = json!({ "binary_path": agy_bin.to_string_lossy() }),
            "muse" => spec.config = json!({ "binary_path": muse_bin.to_string_lossy() }),
            "opencode" => spec.config = json!({ "binary_path": oc_bin.to_string_lossy() }),
            _ => {}
        }
    }
    let secrets = SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let exec = HostRecipeExecutor;
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: &secrets,
        probe: probe.as_ref(),
        executor: &exec,
        store: None,
    };
    let mgr = SetupAuthManager::default();

    // 1. Derived `agy` headless login with `confirmed: false` (TwoWay) -> `agy login --no-browser`,
    //    accepts full hosted https:// callback URL, writes extracted code to stdin, verifies via
    //    `agy login --status`, then signs out via `agy logout`.
    let start = api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "agy",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: false,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("agy start");
    let sid = start.session.unwrap().session_id;
    let awaiting = wait_for_session(
        &mgr,
        "agy",
        |v| v.state == SetupAuthSessionState::AwaitingCode,
        Duration::from_secs(5),
        "agy awaiting_code",
    )
    .await;
    assert_eq!(
        awaiting.challenge.as_ref().unwrap().callback_mode,
        Some(SetupAuthCallbackMode::OobCode)
    );
    let cb = api_setup_auth_callback(
        &env,
        Arc::clone(&probe),
        &mgr,
        "agy",
        HttpSetupAuthCallbackBody {
            session_id: sid,
            callback_url: None,
            authorization_code: Some(Zeroizing::new(
                "https://auth.example.com/callback?code=4%2F0AGY_HOSTED_CODE_77&state=AGY_HOSTED_STATE_99".into(),
            )),
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect("agy callback");
    assert!(cb.ok, "agy callback failed: {cb:?}");
    assert_eq!(fs::read_to_string(&agy_code).unwrap(), "4/0AGY_HOSTED_CODE_77");
    let agy_done = wait_for_session(&mgr, "agy", |v| !v.state.is_active(), Duration::from_secs(5), "agy done").await;
    assert_eq!(agy_done.state, SetupAuthSessionState::Completed);
    assert!(cb.setup.as_ref().and_then(|s| s.auth.as_ref()).is_some_and(|a| a.authenticated));

    let out = api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "agy",
        HttpSetupAuthBody {
            action: SetupAuthAction::Logout,
            confirmed: false,
            session_id: None,
            headless: Some(false),
            preset: None,
        },
        &SetupAuthExecOptions::default(),
    )
    .await
    .expect("agy logout");
    assert!(out.ok);
    let agy_log_txt = fs::read_to_string(&agy_log).unwrap();
    assert!(
        agy_log_txt.contains("ARGS=login --no-browser|BR=/bin/false|NB=true|KEY=<UNSET>"),
        "{agy_log_txt}"
    );
    assert!(agy_log_txt.contains("ARGS=logout|"), "{agy_log_txt}");

    // 2. Derived `muse` login (OOB stdin) + logout + exit-1 stderr surfacing.
    let m_start = api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "muse",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: false,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions::default(),
    )
    .await
    .expect("muse start");
    let m_sid = m_start.session.unwrap().session_id;
    wait_for_session(&mgr, "muse", |v| v.state == SetupAuthSessionState::AwaitingCode, Duration::from_secs(5), "muse code").await;
    let m_cb = api_setup_auth_callback(
        &env,
        Arc::clone(&probe),
        &mgr,
        "muse",
        HttpSetupAuthCallbackBody {
            session_id: m_sid,
            callback_url: None,
            authorization_code: Some(Zeroizing::new("MUSE_CODE_123456".into())),
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect("muse cb");
    assert!(m_cb.ok, "muse callback failed: {m_cb:?}");
    wait_for_session(&mgr, "muse", |v| !v.state.is_active(), Duration::from_secs(5), "muse done").await;
    api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "muse",
        HttpSetupAuthBody {
            action: SetupAuthAction::Logout,
            confirmed: false,
            session_id: None,
            headless: Some(false),
            preset: None,
        },
        &SetupAuthExecOptions::default(),
    )
    .await
    .expect("muse logout");
    wait_for_session(&mgr, "muse", |v| !v.state.is_active(), Duration::from_secs(5), "muse logout done").await;
    fs::write(&muse_fail, b"1").unwrap();
    api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "muse",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: false,
            session_id: None,
            headless: Some(false),
            preset: None,
        },
        &SetupAuthExecOptions::default(),
    )
    .await
    .expect("muse fail start");
    let m_failed = wait_for_session(&mgr, "muse", |v| !v.state.is_active(), Duration::from_secs(5), "muse failed").await;
    assert_eq!(m_failed.state, SetupAuthSessionState::Failed);
    assert!(
        m_failed.message.as_deref().is_some_and(|m| m.contains("OAuth consent cancelled by user")),
        "{m_failed:?}"
    );
    assert!(fs::read_to_string(&muse_log).unwrap().contains("ARGS=login|NB=true"));
    assert!(fs::read_to_string(&muse_log).unwrap().contains("ARGS=logout|"));

    // 3. Derived `opencode` exit-1 TTY failure surfaces interactive-terminal diagnostic & fix.
    api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "opencode",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: false,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions::default(),
    )
    .await
    .expect("opencode start");
    let oc_failed = wait_for_session(&mgr, "opencode", |v| !v.state.is_active(), Duration::from_secs(5), "oc failed").await;
    assert_eq!(oc_failed.state, SetupAuthSessionState::Failed);
    assert!(
        oc_failed.message.as_deref().is_some_and(|m| m.contains("requires an interactive terminal")),
        "{oc_failed:?}"
    );
    assert!(
        oc_failed.guidance.as_deref().is_some_and(|g| g.contains("interactive terminal") && g.contains("Verify CLI")),
        "{oc_failed:?}"
    );

    // 4. `gemini` / `grok` (API-only) and generic `acp` (no preset) return Unsupported with clear guidance.
    for (id, want) in [("gemini", "GEMINI_API_KEY"), ("grok", "XAI_API_KEY"), ("acp", "custom ACP CLI")] {
        let err = api_setup_auth_action(
            &env,
            Arc::clone(&probe),
            &mgr,
            id,
            HttpSetupAuthBody {
                action: SetupAuthAction::Login,
                confirmed: false,
                session_id: None,
                headless: Some(false),
                preset: None,
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err(id);
        assert!(matches!(err, SetupApiError::Unsupported { .. }), "{id}: {err:?}");
        let g = err.guidance().unwrap_or_default();
        assert!(g.contains(want) && !g.contains("acp --login"), "{id}: {g}");
    }
}

#[tokio::test]
async fn grok_verify_probe_and_model_catalog_crud_and_offline_fallback() {
    use impromptu_core::BoxFut;
    use impromptu_services::plugin_setup::{
        api_update_provider_models, canonicalize_provider_model_id, execute_setup_verify,
        parse_discovered_models_json, HttpSetupModelsBody, SetupModelsAction, SetupVerifyOptions,
        SetupVerifyRequest, SetupVerifyStatus, VerifyDnsResolver, VerifyHttpError,
        VerifyHttpRequest, VerifyHttpTransport,
    };
    use impromptu_services::secrets::SetSecretOptions;
    use std::net::SocketAddr;
    use std::sync::Mutex;

    struct StaticDns(Result<Vec<SocketAddr>, String>);
    impl VerifyDnsResolver for StaticDns {
        fn resolve(&self, _host: &str, _port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>> {
            let res = self.0.clone();
            Box::pin(async move { res })
        }
    }

    type SeenReq = (String, Option<String>, Option<String>);
    struct StubHttp {
        next: Mutex<Result<u16, VerifyHttpError>>,
        seen: Mutex<Vec<SeenReq>>,
    }
    impl VerifyHttpTransport for StubHttp {
        fn get_status(&self, req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>> {
            let auth = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let accept = req
                .headers
                .get("accept")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            self.seen.lock().unwrap().push((req.url.to_string(), auth, accept));
            let out = self.next.lock().unwrap().clone();
            Box::pin(async move { out })
        }
    }

    let root = repo_root();
    let tmp = make_tempdir("imp-7701-grok-");
    let spec = load_real_spec(&root, "grok");
    let secrets = SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
    let probe: Arc<dyn SetupProbe> = Arc::new(StubReadyUnauthedProbe);
    let key = format!("{}{}", "xai-", "verify-secret-7701-abcdef");
    secrets
        .set_secret("XAI_API_KEY", key.as_str(), SetSecretOptions::for_plugin("grok"))
        .unwrap();

    let http = Arc::new(StubHttp {
        next: Mutex::new(Ok(200)),
        seen: Mutex::new(Vec::new()),
    });
    let mut opts = SetupVerifyOptions::default();
    opts.dns = Arc::new(StaticDns(Ok(vec!["93.184.216.34:443".parse().unwrap()])));
    opts.http = Arc::clone(&http) as Arc<dyn VerifyHttpTransport>;

    for (resp, want) in [
        (Ok(200), SetupVerifyStatus::Verified),
        (Ok(401), SetupVerifyStatus::KeyRejected),
        (Ok(403), SetupVerifyStatus::KeyRejected),
        (Ok(429), SetupVerifyStatus::RateLimited),
        (Ok(302), SetupVerifyStatus::RedirectBlocked),
        (Err(VerifyHttpError::Timeout), SetupVerifyStatus::Timeout),
    ] {
        *http.next.lock().unwrap() = resp;
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("XAI_API_KEY"),
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &opts,
        )
        .await
        .expect("verify");
        assert_eq!(out.status, want, "{out:?}");
        assert!(!serde_json::to_string(&out).unwrap().contains(&key));
    }
    let (url, auth, accept) = http.seen.lock().unwrap()[0].clone();
    assert_eq!(url, "https://api.x.ai/v1/models");
    assert_eq!(auth.as_deref(), Some(format!("Bearer {key}").as_str()));
    assert_eq!(accept.as_deref(), Some("application/json"));

    // OpenAI-compatible `/v1/models` parsing + canonicalization edge cases.
    let parsed = parse_discovered_models_json(
        "grok",
        &json!({
            "object": "list",
            "data": [
                { "id": "grok-4.7" },
                { "id": "grok-4.7" },
                { "id": "grok-4.20-multi-agent", "display_name": "Grok 4.20 Multi-Agent" },
                { "id": "-flag" },
                { "id": ".." }
            ]
        }),
    );
    let parsed_ids: Vec<&str> = parsed.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(parsed_ids, vec!["grok/grok-4.7", "grok/grok-4.20-multi-agent"]);
    for bad in ["-flag", "grok/-flag", ".", "..", "grok/..", "grok/a/../b", "grok/a/./b"] {
        assert!(canonicalize_provider_model_id("grok", bad).is_err(), "{bad}");
    }
    assert_eq!(canonicalize_provider_model_id("grok", "grok:grok-4.7").unwrap(), "grok/grok-4.7");

    // Catalog CRUD: add, reject bad ID, set_default, toggle, offline refresh fallback, remove.
    let entries = vec![(spec, true)];
    let exec = HostRecipeExecutor;
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: &secrets,
        probe: probe.as_ref(),
        executor: &exec,
        store: None,
    };
    let mut offline_opts = SetupVerifyOptions::default();
    offline_opts.dns = Arc::new(StaticDns(Err("offline".into())));

    let added = api_update_provider_models(
        &env,
        Arc::clone(&probe),
        "grok",
        HttpSetupModelsBody {
            action: SetupModelsAction::Add,
            model: Some("grok-4.7-latest".into()),
            label: Some("Grok 4.7 Latest".into()),
            enabled: None,
        },
        &offline_opts,
    )
    .await
    .expect("add custom");
    assert_eq!(added.model.as_deref(), Some("grok/grok-4.7-latest"));

    for bad in ["-bad", ".", "..", "grok/../x"] {
        let err = api_update_provider_models(
            &env,
            Arc::clone(&probe),
            "grok",
            HttpSetupModelsBody {
                action: SetupModelsAction::Add,
                model: Some(bad.into()),
                label: None,
                enabled: None,
            },
            &offline_opts,
        )
        .await
        .expect_err(bad);
        assert!(matches!(err, SetupApiError::BadRequest(_)), "{bad}: {err:?}");
    }

    let mut def = api_update_provider_models(
        &env,
        Arc::clone(&probe),
        "grok",
        HttpSetupModelsBody {
            action: SetupModelsAction::SetDefault,
            model: Some("grok/grok-4.7-latest".into()),
            label: None,
            enabled: None,
        },
        &offline_opts,
    )
    .await
    .expect("set_default");
    assert_eq!(def.model.as_deref(), Some("grok/grok-4.7-latest"));
    assert!(
        def.setup
            .models
            .iter()
            .any(|m| m.id == "grok/grok-4.7-latest" && m.is_default && m.enabled),
        "{:?}",
        def.setup.models
    );
    assert!(impromptu_services::plugin_setup::apply_active_default_model(
        &mut def.setup,
        Some("grok:grok-4.7-latest"),
    ));
    assert!(def.setup.models.iter().any(|m| m.id == "grok/grok-4.7-latest" && m.is_active_default));

    let tog = api_update_provider_models(
        &env,
        Arc::clone(&probe),
        "grok",
        HttpSetupModelsBody {
            action: SetupModelsAction::Toggle,
            model: Some("grok/grok-4.7-latest".into()),
            label: None,
            enabled: Some(false),
        },
        &offline_opts,
    )
    .await
    .expect("toggle off");
    assert!(
        tog.setup.models.iter().any(|m| m.id == "grok/grok-4.7-latest" && !m.enabled),
        "{:?}",
        tog.setup.models
    );
    assert_eq!(
        impromptu_services::plugin_setup::pick_report_default_model(&tog.setup).as_deref(),
        Some("grok/grok-4.7")
    );

    let ref_res = api_update_provider_models(
        &env,
        Arc::clone(&probe),
        "grok",
        HttpSetupModelsBody {
            action: SetupModelsAction::Refresh,
            model: None,
            label: None,
            enabled: None,
        },
        &offline_opts,
    )
    .await
    .expect("offline refresh");
    assert!(
        ref_res.note.as_deref().is_some_and(|n| n.contains("Keeping cached, built-in, and custom models")),
        "{:?}",
        ref_res.note
    );
    let ref_json = serde_json::to_string(&ref_res).unwrap();
    assert!(!ref_json.contains(&key));
    assert!(ref_json.contains("grok/grok-4.7") && ref_json.contains("grok/grok-4.7-latest"));

    let rm = api_update_provider_models(
        &env,
        Arc::clone(&probe),
        "grok",
        HttpSetupModelsBody {
            action: SetupModelsAction::Remove,
            model: Some("grok/grok-4.7-latest".into()),
            label: None,
            enabled: None,
        },
        &offline_opts,
    )
    .await
    .expect("remove");
    assert!(!serde_json::to_string(&rm.setup).unwrap().contains("grok/grok-4.7-latest"));
}
