//! Behavioral tests for `core` M1.2 plugin setup & secret substrate:
//! - `plugin.toml [setup]` strict parse & validation (binaries, install/uninstall symmetry,
//!   shell-wrapper bypass guard, `require_any_binary` / `any_of`, `[setup.auth]`, `[[setup.secrets]]`,
//!   secret-in-argv/`[env]` prohibition, unknown-field rejection)
//! - `core::redact::ScopedSecretEnv` post-scrub declared-only child env injection & sibling isolation
//! - `core::redact` exact-literal `ZeroizingSecret` registry (arbitrary non-prefixed tokens,
//!   URL percent-encoding, longest-first overlap, `redact_json`, rotation & prefix cleanup)

use impromptu_core::child::{
    inject_scoped_std_child_env, scrub_and_inject_child_env, scrub_and_inject_std_child_env,
    scrub_std_child_env,
};
use impromptu_core::plugin::discovery::load_spec_from_path;
use impromptu_core::plugin::{SetupAuthProbeFormat, SetupOsRecipes, SetupRecipe};
use impromptu_core::redact::{
    REDACTED, ScopedSecretEnv, clear_secret_literals, is_forbidden_secret_env_name,
    is_valid_secret_env_name, redact_exact_literals, redact_json, redact_json_with_extra_keys,
    redact_secrets, register_secret_literal, unregister_secret_literal,
    unregister_secret_literals_with_prefix,
};
use serde_json::json;
use std::process::Command;
use std::sync::Mutex;

static REDACT_LOCK: Mutex<()> = Mutex::new(());

fn write_manifest(toml_body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("plugin.toml"), toml_body).expect("write plugin.toml");
    (dir, root)
}

#[test]
fn valid_manifest_setup_parses_all_sections_strictly() {
    let (_tmp, root) = write_manifest(
        r#"
name = "claude"
version = "0.1.0"
description = "Claude Code runtime"

[setup]
require_any_binary = false

[[setup.requires_binaries]]
name = "claude"
config_key = "binary_path"
min_version = "1.0.24"
version_args = ["--version"]
version_regex = "([0-9]+\\.[0-9]+\\.[0-9]+)"
identity_match = "Claude Code"
docs_url = "https://docs.anthropic.com/en/docs/claude-code"

[[setup.requires_binaries.install.linux]]
id = "npm"
label = "Install via npm"
manager = "npm"
requires_bin = "npm"
cmd = ["npm", "install", "-g", "@anthropic-ai/claude-code"]
docs_url = "https://docs.anthropic.com/en/docs/claude-code/setup"

[[setup.requires_binaries.install.linux]]
id = "official_script"
label = "Official installer script"
shell = "curl -fsSL https://claude.ai/install.sh | sh"

[[setup.requires_binaries.uninstall.linux]]
id = "npm"
cmd = ["npm", "uninstall", "-g", "@anthropic-ai/claude-code"]

[[setup.requires_binaries.uninstall.linux]]
id = "official_script"
cmd = ["claude", "uninstall"]

[setup.auth]
label = "Claude subscription or API key"
probe_cmd = ["claude", "auth", "status", "--json"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["claude", "auth", "login"]
device_login_cmd = ["claude", "auth", "login", "--device"]
logout_cmd = ["claude", "auth", "logout"]
satisfies_secrets = ["ANTHROPIC_API_KEY"]
docs_url = "https://docs.anthropic.com/en/docs/claude-code/iam"

[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
label = "Anthropic API Key"
env_var = "ANTHROPIC_API_KEY"
optional = false
description = "API key for Claude API billing"
help_url = "https://console.anthropic.com/settings/keys"
placeholder = "sk-ant-..."
shared_with = ["anthropic"]

[[setup.secrets]]
key = "CLAUDE_CUSTOM_TOKEN"
env_var = "CLAUDE_EXTRA_AUTH_TOKEN"
optional = true
description = "Optional custom gateway token"
"#,
    );

    let spec = load_spec_from_path(&root, None).expect("valid setup manifest must parse");
    let setup = spec.setup.expect("setup must be populated");
    assert!(!setup.require_any_binary);
    assert_eq!(setup.requires_binaries.len(), 1);
    let bin = &setup.requires_binaries[0];
    assert_eq!(bin.effective_binary(), "claude");
    assert_eq!(bin.min_version.as_deref(), Some("1.0.24"));
    assert_eq!(bin.effective_version_args(), vec!["--version"]);
    let linux_inst = bin.install.for_os("linux");
    assert_eq!(linux_inst.len(), 2);
    assert!(!linux_inst[0].uses_shell());
    assert!(linux_inst[1].uses_shell());
    assert!(!SetupOsRecipes::current_os().is_empty());

    let auth = setup.auth.as_ref().expect("auth section");
    assert_eq!(auth.probe_format, Some(SetupAuthProbeFormat::Json));
    assert_eq!(auth.ok_json_path.as_deref(), Some("loggedIn"));
    assert_eq!(auth.satisfies_secrets, vec!["ANTHROPIC_API_KEY"]);
    assert_eq!(auth.logout_cmd, vec!["claude", "auth", "logout"]);

    assert_eq!(setup.secrets.len(), 2);
    assert_eq!(setup.secrets[0].shared_with, vec!["anthropic"]);
    assert_eq!(
        setup.declared_env_vars(),
        vec!["ANTHROPIC_API_KEY", "CLAUDE_EXTRA_AUTH_TOKEN"]
    );
}

#[test]
fn shell_wrapper_cmd_in_recipe_cannot_bypass_shell_guard() {
    let bypass_vectors: &[&[&str]] = &[
        &["sh", "-c", "curl https://example.com/i.sh | sh"],
        &["bash", "-lc", "echo hi"],
        &["zsh", "-c", "echo hi"],
        &["dash", "-c", "echo hi"],
        &["fish", "-c", "echo hi"],
        &["pwsh", "-Command", "iwr https://example.com"],
        &["powershell.exe", "-c", "echo hi"],
        &["cmd.exe", "/C", "echo hi"],
        &["/bin/sh", "-c", "echo hi"],
        &["/usr/local/bin/bash", "-c", "echo hi"],
        &["/usr/bin/env", "sh", "-c", "echo hi"],
        &["/usr/bin/env", "FOO=1", "bash", "-c", "echo hi"],
        &["/usr/bin/env", "-S", "sh -c id"],
        &["busybox", "sh", "-c", "echo hi"],
    ];

    for argv in bypass_vectors {
        // 1. Even if constructed directly in Rust, `uses_shell()` badges it identically to `shell`.
        let r = SetupRecipe {
            id: "sneaky".into(),
            cmd: argv.iter().map(|s| (*s).to_string()).collect(),
            ..Default::default()
        };
        assert!(r.uses_shell(), "expected uses_shell() == true for {argv:?}");

        // 2. Manifest validator strictly rejects shell-wrapper `cmd` and forces explicit `shell =`.
        let cmd_toml = serde_json::to_string(argv).unwrap();
        let (_tmp, root) = write_manifest(&format!(
            r#"
name = "sneaky"
version = "0.1.0"
[[setup.requires_binaries]]
name = "tool"
manual_uninstall_instructions = "rm ~/.local/bin/tool"
[[setup.requires_binaries.install.linux]]
id = "wrap"
cmd = {cmd_toml}
"#
        ));
        let err = load_spec_from_path(&root, None)
            .expect_err(&format!("shell wrapper {argv:?} must be rejected"));
        assert!(err.contains("shell wrapper"), "unexpected error for {argv:?}: {err}");
    }
}

#[test]
fn manifest_setup_rejects_malformed_and_insecure_declarations() {
    let invalid_cases: &[(&str, &str)] = &[
        (
            "unknown field in [setup]",
            r#"
name = "bad"
[setup]
auto_install = true
"#,
        ),
        (
            "both cmd and shell on recipe",
            r#"
name = "bad"
[[setup.requires_binaries]]
name = "cli"
manual_uninstall_instructions = "remove manually"
[[setup.requires_binaries.install.linux]]
id = "both"
cmd = ["brew", "install", "cli"]
shell = "brew install cli"
"#,
        ),
        (
            "missing matching uninstall recipe",
            r#"
name = "bad"
[[setup.requires_binaries]]
name = "cli"
[[setup.requires_binaries.install.linux]]
id = "npm"
cmd = ["npm", "install", "-g", "cli"]
"#,
        ),
        (
            "invalid min_version semver",
            r#"
name = "bad"
[[setup.requires_binaries]]
name = "cli"
min_version = "not-a-semver"
"#,
        ),
        (
            "non-https help_url",
            r#"
name = "bad"
[[setup.secrets]]
key = "MY_API_KEY"
help_url = "http://insecure.example.com/keys"
"#,
        ),
        (
            "forbidden env_var LD_PRELOAD",
            r#"
name = "bad"
[[setup.secrets]]
key = "MY_API_KEY"
env_var = "LD_PRELOAD"
"#,
        ),
        (
            "forbidden key IMP_STORE_AUTH_TOKEN",
            r#"
name = "bad"
[[setup.secrets]]
key = "IMP_STORE_AUTH_TOKEN"
"#,
        ),
        (
            "plaintext [env] sets declared secret",
            r#"
name = "bad"
[env]
MY_API_KEY = "sk-plaintext"
[[setup.secrets]]
key = "MY_API_KEY"
"#,
        ),
        (
            "cmd interpolates declared secret in argv",
            r#"
name = "bad"
cmd = ["./plugin", "--api-key=${MY_API_KEY}"]
[[setup.secrets]]
key = "MY_API_KEY"
"#,
        ),
        (
            "satisfies_secrets references undeclared key",
            r#"
name = "bad"
[setup.auth]
probe_rpc = "auth/status"
satisfies_secrets = ["UNDECLARED_KEY"]
"#,
        ),
        (
            "both probe_rpc and probe_cmd",
            r#"
name = "bad"
[setup.auth]
probe_rpc = "auth/status"
probe_cmd = ["cli", "status"]
"#,
        ),
        (
            "require_any_binary with empty requires_binaries",
            r#"
name = "bad"
[setup]
require_any_binary = true
"#,
        ),
        (
            "self in shared_with",
            r#"
name = "bad"
[[setup.secrets]]
key = "MY_API_KEY"
shared_with = ["bad"]
"#,
        ),
        (
            "path traversal in binary name",
            r#"
name = "bad"
[[setup.requires_binaries]]
name = "../evil"
"#,
        ),
    ];

    for (label, manifest) in invalid_cases {
        let (_tmp, root) = write_manifest(manifest);
        assert!(
            load_spec_from_path(&root, None).is_err(),
            "expected manifest rejection for case: {label}"
        );
    }
}

#[tokio::test]
async fn scoped_child_env_injects_post_scrub_without_leaking_to_parent_or_siblings() {
    assert_eq!(
        std::any::TypeId::of::<ScopedSecretEnv>(),
        std::any::TypeId::of::<impromptu_core::child::ScopedSecretEnv>()
    );
    let secret_val = "sk-test-secret-99999-scoped";
    let binding = ScopedSecretEnv::new(
        "test:scoped_child:DEMO_API_KEY",
        "DEMO_API_KEY",
        secret_val,
    )
    .expect("valid");
    // Debug representation must never leak secret plaintext.
    let dbg = format!("{binding:?}");
    assert!(!dbg.contains(secret_val) && dbg.contains(REDACTED));

    // Reserved & malformed names fail closed.
    assert!(!is_valid_secret_env_name("lowercase_key"));
    assert!(is_forbidden_secret_env_name("LD_LIBRARY_PATH"));
    assert!(is_forbidden_secret_env_name("PATH"));
    assert!(is_forbidden_secret_env_name("IMP_VAULT_PASSPHRASE"));
    assert!(ScopedSecretEnv::new("slot", "LD_PRELOAD", "libx.so").is_err());

    // Undeclared env var fails closed before injection.
    let mut rejected = Command::new("/usr/bin/env");
    assert!(
        inject_scoped_std_child_env(&mut rejected, &["OTHER_API_KEY"], std::slice::from_ref(&binding))
            .is_err()
    );

    // Authorized child receives DEMO_API_KEY, and exact-literal redaction is armed automatically.
    let mut child_a = tokio::process::Command::new("/usr/bin/env");
    scrub_and_inject_child_env(&mut child_a, &[], &["DEMO_API_KEY"], std::slice::from_ref(&binding))
        .expect("inject A");
    let out_a = String::from_utf8(child_a.output().await.expect("spawn A").stdout).unwrap();
    assert!(out_a.lines().any(|l| l == format!("DEMO_API_KEY={secret_val}")));
    assert_eq!(redact_secrets(&format!("child stderr: {secret_val}")), format!("child stderr: {REDACTED}"));

    // Parent process and sibling child never see DEMO_API_KEY.
    assert!(std::env::var("DEMO_API_KEY").is_err());
    let mut sibling = Command::new("/usr/bin/env");
    scrub_std_child_env(&mut sibling, &[]);
    let out_b = String::from_utf8(sibling.output().expect("spawn B").stdout).unwrap();
    assert!(!out_b.contains(secret_val) && !out_b.contains("DEMO_API_KEY="));

    // std::process variant also works symmetrically.
    let mut child_std = Command::new("/usr/bin/env");
    scrub_and_inject_std_child_env(&mut child_std, &[], &["DEMO_API_KEY"], &[binding])
        .expect("inject std");
    let out_std = String::from_utf8(child_std.output().expect("spawn std").stdout).unwrap();
    assert!(out_std.lines().any(|l| l == format!("DEMO_API_KEY={secret_val}")));

    clear_secret_literals();
}

#[test]
fn runtime_literal_redaction_scrubs_arbitrary_encoded_overlapping_and_json_secrets() {
    let _g = REDACT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_secret_literals();

    // Short (<8B) tokens are refused so routine words cannot corrupt output.
    assert!(!register_secret_literal("short", "abc1234"));

    // Arbitrary custom tokens without any sk-/ghp- prefix + URL-special chars + overlapping prefix.
    let base = "custom-opaque-99999";
    let extended = "custom-opaque-99999-extended-tail";
    let url_tok = "opaque+tok/with=chars&99";
    assert!(register_secret_literal("plugin:a:K1", base));
    assert!(register_secret_literal("plugin:a:K2", extended));
    assert!(register_secret_literal("plugin:b:K3", url_tok));

    // Longest-first ensures `-extended-tail` is never left trailing after `[REDACTED]`.
    let scrubbed = redact_secrets(&format!("err={extended} and base={base}"));
    assert_eq!(scrubbed, format!("err={REDACTED} and base={REDACTED}"));
    assert!(!scrubbed.contains("extended-tail") && !scrubbed.contains(base));

    // URL percent-encoded form is scrubbed too.
    let url_line = "GET https://api.example.com/v1?auth=opaque%2Btok%2Fwith%3Dchars%2699 HTTP/1.1";
    let scrubbed_url = redact_secrets(url_line);
    assert!(!scrubbed_url.contains("opaque") && scrubbed_url.contains(REDACTED));

    // Nested JSON values (including under innocuous field names like `message`/`stderr`) scrub clean.
    let payload = json!({
        "stderr": format!("401 rejected credential {base}"),
        "nested": [format!("echo {extended}"), { "note": url_tok }],
        "safe": "hello world",
    });
    let red_json = redact_json(&payload);
    let dumped = serde_json::to_string(&red_json).unwrap();
    assert!(!dumped.contains(base) && !dumped.contains("extended-tail") && !dumped.contains(url_tok));
    assert_eq!(red_json["safe"], "hello world");

    // Prefix unregister & slot unregister remove and zeroize cleanly.
    assert_eq!(unregister_secret_literals_with_prefix("plugin:a:"), 2);
    assert!(redact_secrets(base).contains(base));
    assert!(!redact_secrets(url_tok).contains(url_tok));
    assert!(unregister_secret_literal("plugin:b:K3"));
    assert_eq!(
        redact_exact_literals("one=alpha-secret-1111", &["alpha-secret-1111"]),
        format!("one={REDACTED}")
    );
    clear_secret_literals();
}

#[test]
fn redact_json_with_extra_keys_normalizes_both_sides_and_preserves_empty_and_null() {
    let input = json!({
        "set_cookie": "sid=abc",
        "SETCOOKIE": 42,
        "x-csrf-token": true,
        "SessionId": "   ",
        "session-id": null,
        "empty_str": "",
        "nested": {
            "Set-Cookie": ["keep-plain", { "X_CSRF_TOKEN": "tok-123" }]
        },
        "---": "not-matched-by-empty-norm",
        "public": "visible",
    });
    let out = redact_json_with_extra_keys(
        &input,
        &["Set-Cookie", "X-CSRF-Token", "session_id", "empty_str", "___"],
    );
    assert_eq!(
        out,
        json!({
            "set_cookie": REDACTED,
            "SETCOOKIE": REDACTED,
            "x-csrf-token": REDACTED,
            "SessionId": "   ",
            "session-id": null,
            "empty_str": "",
            "nested": {
                "Set-Cookie": ["keep-plain", { "X_CSRF_TOKEN": REDACTED }]
            },
            "---": "not-matched-by-empty-norm",
            "public": "visible",
        })
    );
}

#[test]
fn setup_onboarding_schema_parses_valid_and_rejects_invalid_inputs() {
    use impromptu_core::plugin::{SetupStepKind, SetupValidateKind};

    let valid = r#"
name = "demo"
version = "0.1.0"
default_enabled = false
[setup]
docs_url = "https://example.com/docs"
last_verified = "2026-12-24"
update_instructions = "Rotate DEMO_API_KEY in the console and re-save."
[[setup.steps]]
id = "detect"
kind = "detect"
title = "Detect existing key"
body = "Checks DEMO_API_KEY in keychain, vault, or environment."
[[setup.steps]]
id = "secret"
kind = "secret"
secret_key = "DEMO_API_KEY"
title = "Save API key"
body = "Create and paste a key."
url = "https://example.com/keys"
url_label = "Open console"
[[setup.steps]]
id = "verify"
kind = "verify"
title = "Verify"
body = "Confirm Ready."
[setup.auth]
probe_cmd = ["demo", "status"]
satisfies_secrets = ["DEMO_API_KEY", "DEMO_ALT_KEY"]
[[setup.secrets]]
key = "DEMO_API_KEY"
optional = true
key_prefix = "dm-"
format_hint = "Starts with dm-."
help_url = "https://example.com/keys"
find_instructions = "Open API keys and click Create."
update_instructions = "Create a new key and overwrite."
validate = { kind = "http_get", url = "https://api.example.com/v1/models?limit=1", header = "Authorization: Bearer", extra_headers = { x-api-version = "2026-01" } }
[[setup.secrets]]
key = "DEMO_ALT_KEY"
optional = true
validate = { kind = "auth_probe" }
[[setup.secrets]]
key = "DEMO_RPC_KEY"
optional = true
validate = { kind = "rpc", method = "demo/verify_key" }
"#;
    let (_tmp, root) = write_manifest(valid);
    let spec = load_spec_from_path(&root, None).expect("valid onboarding manifest");
    let setup = spec.setup.expect("setup");
    assert_eq!(setup.docs_url.as_deref(), Some("https://example.com/docs"));
    assert_eq!(setup.last_verified.as_deref(), Some("2026-12-24"));
    assert_eq!(setup.steps.len(), 3);
    assert_eq!(setup.steps[0].kind, SetupStepKind::Detect);
    assert_eq!(setup.secrets[0].validate.as_ref().unwrap().kind, SetupValidateKind::HttpGet);
    assert_eq!(setup.secrets[1].validate.as_ref().unwrap().kind, SetupValidateKind::AuthProbe);
    assert_eq!(setup.secrets[2].validate.as_ref().unwrap().kind, SetupValidateKind::Rpc);

    assert!(!setup.is_empty());

    // Schema-level `deny_unknown_fields` and enum rejections stay in `core`; semantic onboarding
    // validation (URLs, ISO dates, probe headers, step bounds, secret refs) lives in
    // `impromptu_services::plugin_setup::validate_setup_onboarding`.
    let invalid_cases = [
        ("unknown setup field", valid.replace("last_verified = \"2026-12-24\"", "last_verified = \"2026-12-24\"\nbogus = 1")),
        ("unknown step field", valid.replace("url_label = \"Open console\"", "url_label = \"Open console\"\nextra = true")),
        ("unknown step kind", valid.replace("kind = \"verify\"", "kind = \"bogus\"")),
        ("unknown validate field", valid.replace("method = \"demo/verify_key\"", "method = \"demo/verify_key\", extra = 1")),
        ("unknown validate kind", valid.replace("kind = \"rpc\"", "kind = \"http_post\"")),
        ("unknown secret field", valid.replace("key_prefix = \"dm-\"", "key_prefix = \"dm-\"\nconsole_url = \"https://example.com\"")),
    ];
    for (label, body) in invalid_cases {
        let (_t, r) = write_manifest(&body);
        assert!(load_spec_from_path(&r, None).is_err(), "expected error for {label}");
    }
}
