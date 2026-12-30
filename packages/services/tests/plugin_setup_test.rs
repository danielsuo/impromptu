//! Behavioral and adversarial security tests for platform-wide `plugin.toml [setup]`,
//! `SecretStore` (OS keychain primary + `0600` ChaCha20-Poly1305 / HKDF-SHA256 AEAD vault),
//! irreversible HMAC-SHA256 `fingerprint` (`key_fp8:`), `DoorClass::OneWay` cross-plugin grants,
//! 6-state `PluginSetupState`, `DoorClass::OneWay` install/uninstall receipts, 1:1 deduped
//! auto-clearing `INBOX_KIND_SETUP_REQUIRED` Inbox cards, `PluginHost` scoped post-scrub child-env
//! injection (zero auto-exec on enable), `settings_patch` config.toml secret blocking, and doctor.

#[path = "support/spec.rs"]
mod test_spec;

use impromptu_core::plugin::manifest::{SetupAuthDecl, SetupBinaryDecl, SetupRecipe};
use impromptu_core::plugin::PluginSpec;

fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<PluginSpec, String> {
    test_spec::load_spec_with_grant(path, cfg_path, false)
}
use impromptu_core::redact::redact_secrets;
use impromptu_core::Event;
use impromptu_services::inbox::{INBOX_KIND_SETUP_REQUIRED, INBOX_NODE_KIND};
use impromptu_services::plugin_host::{
    DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
    PluginHostSetup,
};
use impromptu_services::plugin_setup::{
    api_delete_plugin_secret, api_install_plugin_binary, api_list_plugins_setup,
    api_put_plugin_secret, api_uninstall_plugin_binary, evaluate_plugin_setup,
    execute_setup_install, execute_setup_uninstall, load_receipts, receipts_path,
    run_doctor_setup_checks, setup_inbox_dedupe_key, setup_inbox_node_id, sync_plugin_setup_inbox,
    AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor, HostSetupProbe,
    HttpDeleteSecretQuery, HttpPutSecretBody, HttpSetupInstallBody, HttpSetupUninstallBody,
    PluginSetupState, RawRecipeOutput, RecipeExecutor, SetupApiEnv, SetupApiError,
    SetupInboxSyncOutcome, SetupInstallRequest, SetupProbe, SetupUninstallRequest,
};
use impromptu_services::secrets::{
    KeychainBackend, OneWayGate, SecretBackend, SecretScope, SecretStore, SetSecretOptions,
    VaultKeySource, SECRET_META_FILENAME, VAULT_FILENAME, VAULT_KEY_FILENAME,
};
use impromptu_services::settings::{build_config_provenance, SettingsCatalog};
use impromptu_services::settings_patch::{
    patch_user_config_toml, PatchOptions, SettingsErrorCode, SettingsPatchOp, SettingsPatchRequest,
    EMPTY_CONFIG_SHA256,
};
use impromptu_store::{in_memory_store, Caller, NodeQuery, Store};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

fn load_fixture_spec(root: &Path, name: &str, body: &str) -> PluginSpec {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir plugin");
    fs::write(dir.join("plugin.toml"), body).expect("write plugin.toml");
    load_spec_from_path(&dir, None).expect("parse plugin.toml")
}

fn assert_zero_secret_leak(haystack: &str, secret: &str, label: &str) {
    assert!(!haystack.contains(secret), "secret leaked in {label}: {haystack}");
}

fn is_healthy(store: &SecretStore) -> bool {
    let h = store.check_health();
    h.vault_mode_ok && h.vault_decrypt_ok && h.issues.is_empty()
}

struct FakeKeychain {
    available: bool,
    items: Mutex<BTreeMap<(String, String), Zeroizing<String>>>,
}

impl FakeKeychain {
    fn online() -> Self {
        Self { available: true, items: Mutex::new(BTreeMap::new()) }
    }
}

impl KeychainBackend for FakeKeychain {
    fn is_available(&self) -> bool {
        self.available
    }
    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), String> {
        if !self.available {
            return Err("keychain offline".into());
        }
        self.items
            .lock()
            .unwrap()
            .insert((service.into(), account.into()), Zeroizing::new(secret.to_string()));
        Ok(())
    }
    fn get(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        if !self.available {
            return Err("keychain offline".into());
        }
        Ok(self.items.lock().unwrap().get(&(service.into(), account.into())).cloned())
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, String> {
        if !self.available {
            return Err("keychain offline".into());
        }
        Ok(self.items.lock().unwrap().remove(&(service.into(), account.into())).is_some())
    }
}

struct FakeProbe {
    os: &'static str,
    bins: Mutex<BTreeMap<String, BinaryProbeOutcome>>,
    auth: Mutex<AuthProbeOutcome>,
    auth_calls: AtomicUsize,
    host_tools: BTreeSet<String>,
}

impl FakeProbe {
    fn new(os: &'static str) -> Self {
        Self {
            os,
            bins: Mutex::new(BTreeMap::new()),
            auth: Mutex::new(AuthProbeOutcome::Unauthenticated { detail: None }),
            auth_calls: AtomicUsize::new(0),
            host_tools: ["npm", "brew", "curl"].into_iter().map(str::to_string).collect(),
        }
    }
    fn set_bin(&self, name: &str, out: BinaryProbeOutcome) {
        self.bins.lock().unwrap().insert(name.to_string(), out);
    }
    fn set_auth(&self, out: AuthProbeOutcome) {
        *self.auth.lock().unwrap() = out;
    }
    fn auth_call_count(&self) -> usize {
        self.auth_calls.load(Ordering::SeqCst)
    }
}

impl SetupProbe for FakeProbe {
    fn target_os(&self) -> &'static str {
        self.os
    }
    fn has_binary(&self, binary: &str) -> bool {
        self.host_tools.contains(binary)
    }
    fn probe_binary(
        &self,
        decl: &SetupBinaryDecl,
        _override_path: Option<&str>,
    ) -> BinaryProbeOutcome {
        self.bins
            .lock()
            .unwrap()
            .get(decl.effective_binary())
            .cloned()
            .unwrap_or(BinaryProbeOutcome::Missing)
    }
    fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
        self.auth_calls.fetch_add(1, Ordering::SeqCst);
        self.auth.lock().unwrap().clone()
    }
}

type RecipeHook = dyn Fn(&SetupRecipe) -> Result<RawRecipeOutput, String> + Send + Sync;

struct FakeExecutor {
    calls: AtomicUsize,
    recorded: Mutex<Vec<String>>,
    on_exec: Arc<RecipeHook>,
}

impl FakeExecutor {
    fn new(
        f: impl Fn(&SetupRecipe) -> Result<RawRecipeOutput, String> + Send + Sync + 'static,
    ) -> Self {
        Self { calls: AtomicUsize::new(0), recorded: Mutex::new(Vec::new()), on_exec: Arc::new(f) }
    }
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl RecipeExecutor for FakeExecutor {
    fn execute(
        &self,
        recipe: &SetupRecipe,
        _timeout: Duration,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<RawRecipeOutput, String>> + Send + '_>>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.recorded.lock().unwrap().push(recipe.display_command());
        let res = (self.on_exec)(recipe);
        Box::pin(async move { res })
    }
}

#[test]
fn vault_fallback_0600_aead_roundtrip_tamper_permissions_and_fingerprint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("secrets_state");
    let store = SecretStore::vault_only(state.clone()).with_env_fallback(false);

    let secret_a = "sk-test-secret-99999-vault-alpha";
    let secret_opaque = "opaque-nonregex-credential-7f8a9b0c1d2e3f44";
    let meta_a = store
        .set_secret("TEST_ALPHA_KEY", secret_a, SetSecretOptions::for_plugin("alpha"))
        .expect("store alpha secret");
    let meta_b = store
        .set_secret("TEST_OPAQUE_KEY", secret_opaque, SetSecretOptions::for_plugin("alpha"))
        .expect("store opaque secret");

    assert_eq!(meta_a.backend, SecretBackend::Vault);
    assert!(
        meta_a.fingerprint.len() == 16
            && meta_a
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "bad 8-byte HMAC-SHA256 fingerprint: {}",
        meta_a.fingerprint
    );
    assert_ne!(meta_a.fingerprint, meta_b.fingerprint);

    // Same secret value on same host produces identical fingerprint; different host salt differs.
    let meta_dup = store
        .set_secret("TEST_DUP_KEY", secret_a, SetSecretOptions::for_plugin("beta"))
        .expect("store dup");
    assert_eq!(meta_a.fingerprint, meta_dup.fingerprint);

    let other_host =
        SecretStore::vault_only(dir.path().join("other_host")).with_env_fallback(false);
    let meta_other = other_host
        .set_secret("TEST_ALPHA_KEY", secret_a, SetSecretOptions::for_plugin("alpha"))
        .expect("store other host");
    assert_ne!(
        meta_a.fingerprint, meta_other.fingerprint,
        "per-host HMAC salt must isolate hosts"
    );

    // Verify strict POSIX modes: dir 0700, vault/key/meta all 0600, and zero plaintext on disk.
    assert_eq!(fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o700);
    for fname in [VAULT_FILENAME, VAULT_KEY_FILENAME, SECRET_META_FILENAME] {
        let p = state.join(fname);
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{fname} must be 0600, got {mode:o}");
        let raw = fs::read(&p).unwrap();
        let lossy = String::from_utf8_lossy(&raw);
        assert_zero_secret_leak(&lossy, secret_a, fname);
        assert_zero_secret_leak(&lossy, secret_opaque, fname);
    }
    assert_eq!(fs::read(state.join(VAULT_KEY_FILENAME)).unwrap().len(), 32);

    // Exact-literal runtime redaction scrubs even opaque non-regex secrets.
    let noisy = format!("log a={secret_a} b={secret_opaque} end");
    let scrubbed = redact_secrets(&noisy);
    assert_zero_secret_leak(&scrubbed, secret_a, "redact_secrets");
    assert_zero_secret_leak(&scrubbed, secret_opaque, "redact_secrets");

    // Reopen from disk (fresh restart) and verify full AEAD decrypt roundtrip + metadata purity.
    let spec = load_fixture_spec(
        dir.path(),
        "alpha",
        r#"
[plugin]
name = "alpha"
[setup]
[[setup.secrets]]
key = "TEST_ALPHA_KEY"
description = "Alpha API key"
[[setup.secrets]]
key = "TEST_OPAQUE_KEY"
env_var = "ALPHA_OPAQUE_ENV"
description = "Alpha opaque credential"
"#,
    );
    let reopened = SecretStore::vault_only(state.clone()).with_env_fallback(false);
    assert!(is_healthy(&reopened));
    let list_json = serde_json::to_string(&reopened.list_secrets().unwrap()).unwrap();
    assert_zero_secret_leak(&list_json, secret_a, "list_secrets");
    assert_zero_secret_leak(&list_json, secret_opaque, "list_secrets");

    let scoped = reopened
        .resolve_scoped_env_for_plugin("alpha", spec.setup.as_ref().unwrap())
        .expect("resolve scoped env");
    assert_eq!(scoped.len(), 2);
    let debug_repr = format!("{scoped:?}");
    assert_zero_secret_leak(&debug_repr, secret_a, "ScopedSecretEnv Debug");
    assert_zero_secret_leak(&debug_repr, secret_opaque, "ScopedSecretEnv Debug");

    // Verify 1-step rotate changes fingerprint and keeps overlapping key intact, then delete.
    let secret_rot = "sk-test-secret-rotated-11111";
    let meta_rot = reopened
        .set_secret("TEST_ALPHA_KEY", secret_rot, SetSecretOptions::for_plugin("alpha"))
        .expect("rotate");
    assert_ne!(meta_rot.fingerprint, meta_a.fingerprint);
    // `secret_a` is still held by beta's TEST_DUP_KEY so it MUST still be redacted!
    assert_zero_secret_leak(&redact_secrets(secret_a), secret_a, "shared literal retained");
    assert_zero_secret_leak(&redact_secrets(secret_rot), secret_rot, "rotated literal scrubbed");
    assert!(reopened
        .delete_secret("TEST_OPAQUE_KEY", &SecretScope::Plugin("alpha".into()))
        .unwrap());

    // Tamper detection: flipping 1 ciphertext byte fails AEAD open cleanly.
    let vault_path = state.join(VAULT_FILENAME);
    let saved_vault = fs::read(&vault_path).unwrap();
    let mut env: Value = serde_json::from_slice(&saved_vault).unwrap();
    let ct = env["ciphertext_b64"].as_str().unwrap().to_string();
    let mut raw_ct =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &ct).unwrap();
    raw_ct[0] ^= 0xff;
    env["ciphertext_b64"] =
        Value::String(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw_ct));
    fs::write(&vault_path, serde_json::to_vec(&env).unwrap()).unwrap();
    fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(reopened
        .resolve_scoped_env_for_plugin("alpha", spec.setup.as_ref().unwrap())
        .is_err());
    assert!(!reopened.check_health().vault_decrypt_ok);

    // Restore vault and verify insecure file mode (0644) is rejected.
    fs::write(&vault_path, &saved_vault).unwrap();
    fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!reopened.check_health().vault_mode_ok);
    assert!(reopened
        .resolve_scoped_env_for_plugin("alpha", spec.setup.as_ref().unwrap())
        .is_err());
    fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(is_healthy(&reopened));

    // Explicit VaultKeySource::KeyFile roundtrip and wrong-key rejection.
    let key_file = dir.path().join("explicit.key");
    fs::write(&key_file, [0x42u8; 32]).unwrap();
    fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
    let kf_store = SecretStore::vault_only(dir.path().join("kf_state"))
        .with_key_source(VaultKeySource::KeyFile(key_file.clone()))
        .with_env_fallback(false);
    kf_store
        .set_secret("KF_SECRET", "kf-top-secret-value-8888", SetSecretOptions::for_plugin("alpha"))
        .expect("kf save");
    fs::write(&key_file, [0x99u8; 32]).unwrap();
    fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!kf_store.check_health().vault_decrypt_ok);
}

#[test]
fn keychain_primary_and_one_way_cross_plugin_grant_acl_and_revoke() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kc = Arc::new(FakeKeychain::online());
    let store =
        SecretStore::new(dir.path().join("kc_state"), kc.clone()).with_env_fallback(false);

    // Global secret owned by `models`; `claude` cannot read it until a `DoorClass::OneWay` grant!
    let shared_val = "sk-ant-shared-primary-key-55555";
    let meta = store
        .set_secret(
            "ANTHROPIC_API_KEY",
            shared_val,
            SetSecretOptions::global(
                Some("models".into()),
                ["claude".to_string()].into_iter().collect(),
            ),
        )
        .expect("save to keychain");
    assert_eq!(meta.backend, SecretBackend::Keychain);
    assert!(!store.vault_path().exists(), "keychain primary must not spill ciphertext to vault");

    // Plugin-scoped secret in `models` is strictly invisible to `claude` and `codex`.
    store
        .set_secret(
            "MODELS_PRIVATE_TOKEN",
            "models-only-token-22222",
            SetSecretOptions::for_plugin("models"),
        )
        .expect("save plugin secret");

    let claude_spec = load_fixture_spec(
        dir.path(),
        "claude",
        r#"
[plugin]
name = "claude"
[setup]
[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
description = "Anthropic API key"
shared_with = ["models"]
[[setup.secrets]]
key = "MODELS_PRIVATE_TOKEN"
optional = true
description = "Should never resolve from models plugin scope"
"#,
    );
    let models_spec = load_fixture_spec(
        dir.path(),
        "models",
        r#"
[plugin]
name = "models"
[setup]
[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
description = "Anthropic API key"
[[setup.secrets]]
key = "MODELS_PRIVATE_TOKEN"
description = "Models private"
"#,
    );

    assert_eq!(
        store
            .resolve_scoped_env_for_plugin("models", models_spec.setup.as_ref().unwrap())
            .unwrap()
            .len(),
        2
    );
    assert!(store
        .resolve_scoped_env_for_plugin("claude", claude_spec.setup.as_ref().unwrap())
        .unwrap()
        .is_empty());
    let inspected =
        store.inspect_plugin_secrets("claude", claude_spec.setup.as_ref().unwrap()).unwrap();
    assert!(!inspected[0].present);
    assert!(inspected[0].grant_required);

    // Unconfirmed cross-plugin grant is rejected (`DoorClass::OneWay`).
    assert!(store
        .grant_secret_to_plugin("ANTHROPIC_API_KEY", "claude", &OneWayGate::unconfirmed())
        .is_err());

    // Confirmed grant gives `claude` ONLY `ANTHROPIC_API_KEY` (with identical fingerprint), never
    // `MODELS_PRIVATE_TOKEN` and never grants `codex`.
    let granted = store
        .grant_secret_to_plugin(
            "ANTHROPIC_API_KEY",
            "claude",
            &OneWayGate::confirmed(Some("human:owner".into())),
        )
        .expect("confirmed grant");
    assert_eq!(granted.fingerprint, meta.fingerprint);
    assert!(granted.granted_plugins.contains("claude"));
    // Peer not listed in owner's `allowed_peers` cannot be granted even WITH OneWayGate!
    assert!(store
        .grant_secret_to_plugin(
            "ANTHROPIC_API_KEY",
            "codex",
            &OneWayGate::confirmed(Some("human:owner".into())),
        )
        .is_err());

    let claude_env = store
        .resolve_scoped_env_for_plugin("claude", claude_spec.setup.as_ref().unwrap())
        .unwrap();
    assert_eq!(claude_env.len(), 1);
    assert_eq!(claude_env[0].env_var(), "ANTHROPIC_API_KEY");

    let codex_spec = load_fixture_spec(
        dir.path(),
        "codex",
        "[plugin]\nname = \"codex\"\n[setup]\n[[setup.secrets]]\nkey = \"ANTHROPIC_API_KEY\"\n",
    );
    assert!(store
        .resolve_scoped_env_for_plugin("codex", codex_spec.setup.as_ref().unwrap())
        .unwrap()
        .is_empty());

    // 1-step revoke immediately removes `claude`'s access while keeping `models` intact.
    assert!(store.revoke_plugin_grant("ANTHROPIC_API_KEY", "claude").unwrap());
    assert!(store
        .resolve_scoped_env_for_plugin("claude", claude_spec.setup.as_ref().unwrap())
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .resolve_scoped_env_for_plugin("models", models_spec.setup.as_ref().unwrap())
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn six_state_evaluator_all_optional_group_one_way_recipes_and_auto_clearing_inbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secrets = SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let mem_store = in_memory_store();
    let caller = Caller::new("human:owner");

    let spec = load_fixture_spec(
        dir.path(),
        "claude",
        r#"
[plugin]
name = "claude"
description = "Claude Code runtime"

[setup]
[[setup.requires_binaries]]
name = "Claude Code CLI"
binary = "claude"
min_version = "2.1.0"
version_args = ["--version"]
identity_match = "Claude Code"
docs_url = "https://docs.example.com/claude"
manual_uninstall_instructions = "rm -f ~/.local/bin/claude"

[[setup.requires_binaries.install.linux]]
id = "npm"
label = "Install via npm"
cmd = ["npm", "install", "-g", "@anthropic-ai/claude-code"]
requires_bin = "npm"
docs_url = "https://www.npmjs.com/package/@anthropic-ai/claude-code"

[[setup.requires_binaries.install.linux]]
id = "shell-script"
label = "Install via official script"
shell = "curl -fsSL https://claude.ai/install.sh | bash"
docs_url = "https://claude.ai/install.sh"

[[setup.requires_binaries.uninstall.linux]]
id = "npm"
label = "Uninstall via npm"
cmd = ["npm", "uninstall", "-g", "@anthropic-ai/claude-code"]
requires_bin = "npm"

[setup.auth]
label = "Claude account or ANTHROPIC_API_KEY"
probe_cmd = ["claude", "auth", "status"]
login_cmd = ["claude", "auth", "login"]
logout_cmd = ["claude", "auth", "logout"]
satisfies_secrets = ["ANTHROPIC_API_KEY"]

[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
description = "Anthropic API key"
help_url = "https://console.anthropic.com/settings/keys"
shared_with = ["models"]

[[setup.secrets]]
key = "CLAUDE_WEBHOOK_SECRET"
description = "Required webhook signing secret"
"#,
    );

    let probe = Arc::new(FakeProbe::new("linux"));
    let probe_for_exec = Arc::clone(&probe);
    let exec = FakeExecutor::new(move |r| {
        let rendered = r.display_command();
        if rendered.contains("uninstall -g") {
            probe_for_exec.set_bin("claude", BinaryProbeOutcome::Missing);
        } else if rendered.contains("install -g") {
            probe_for_exec.set_bin(
                "claude",
                BinaryProbeOutcome::Found {
                    path: "/usr/local/bin/claude".into(),
                    version_output: "2.1.81 (Claude Code)".into(),
                },
            );
        }
        Ok(RawRecipeOutput { exit_code: 0, stdout: "done".into(), stderr: String::new() })
    });

    let count_open_inbox = |store: &Store| -> Vec<impromptu_store::Node> {
        store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                limit: None,
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter(|n| {
                n.body.get("inbox_kind").and_then(Value::as_str) == Some(INBOX_KIND_SETUP_REQUIRED)
                    && n.body.get("status").and_then(Value::as_str) == Some("pending")
            })
            .collect()
    };

    // 1. State `NeedsBinary` + shell-wrapper recipe carries `uses_shell = true` security badge!
    let r1 = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(r1.state, PluginSetupState::NeedsBinary);
    assert_eq!(exec.call_count(), 0, "evaluating/enabling must NEVER auto-exec install recipes");
    let recipes = &r1.binaries[0].install_recipes;
    assert_eq!(recipes.len(), 2);
    assert_eq!(recipes[0].door, DoorClass::OneWay);
    assert!(!recipes[0].uses_shell);
    assert!(recipes[1].uses_shell, "cmd=[\"bash\",\"-c\",...] must carry shell security badge");

    // First sync opens 1 Inbox card; repeated syncs are strictly 1:1 deduped (Unchanged).
    let o1 = sync_plugin_setup_inbox(&mem_store, &r1, &caller).unwrap();
    assert_eq!(o1, SetupInboxSyncOutcome::Opened(setup_inbox_node_id("claude")));
    let o2 = sync_plugin_setup_inbox(&mem_store, &r1, &caller).unwrap();
    assert_eq!(o2, SetupInboxSyncOutcome::Unchanged(setup_inbox_node_id("claude")));
    let open = count_open_inbox(&mem_store);
    assert_eq!(open.len(), 1);
    assert_eq!(
        open[0].body.get("dedupe_key").and_then(Value::as_str),
        Some(setup_inbox_dedupe_key("claude").as_str())
    );

    // 2. State `Outdated` (including SemVer prerelease < release) updates existing card in place.
    probe.set_bin(
        "claude",
        BinaryProbeOutcome::Found {
            path: "/usr/local/bin/claude".into(),
            version_output: "2.1.0-rc.1 (Claude Code)".into(),
        },
    );
    let r_out = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(r_out.state, PluginSetupState::Outdated);
    assert_eq!(
        sync_plugin_setup_inbox(&mem_store, &r_out, &caller).unwrap(),
        SetupInboxSyncOutcome::Updated(setup_inbox_node_id("claude"))
    );
    assert_eq!(count_open_inbox(&mem_store).len(), 1);

    // 3. State `Error` on identity mismatch (unrelated binary named `claude`).
    probe.set_bin(
        "claude",
        BinaryProbeOutcome::Found {
            path: "/usr/local/bin/claude".into(),
            version_output: "9.9.9 (Imposter CLI)".into(),
        },
    );
    let r_err = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(r_err.state, PluginSetupState::Error);

    // Refuse uninstall when binary was NOT installed by Impromptu (no receipt, !force).
    assert!(execute_setup_uninstall(
        &spec,
        &SetupUninstallRequest {
            binary: "claude".into(),
            recipe_id: None,
            gate: OneWayGate::confirmed(Some("human:owner".into())),
            force: false,
            dry_run: false,
        },
        &secrets,
        probe.as_ref(),
        &exec,
    )
    .await
    .is_err());
    assert_eq!(exec.call_count(), 0);

    // Refuse unconfirmed install (`DoorClass::OneWay`), and ensure dry_run performs 0 executions.
    probe.set_bin("claude", BinaryProbeOutcome::Missing);
    assert!(execute_setup_install(
        &spec,
        &SetupInstallRequest {
            binary: "claude".into(),
            recipe_id: Some("npm".into()),
            gate: OneWayGate::unconfirmed(),
            dry_run: false,
        },
        &secrets,
        probe.as_ref(),
        &exec,
    )
    .await
    .is_err());
    let preview = execute_setup_install(
        &spec,
        &SetupInstallRequest {
            binary: "claude".into(),
            recipe_id: Some("npm".into()),
            gate: OneWayGate::unconfirmed(),
            dry_run: true,
        },
        &secrets,
        probe.as_ref(),
        &exec,
    )
    .await
    .expect("dry run preview");
    assert!(!preview.executed);
    assert_eq!(exec.call_count(), 0);

    // Confirmed install runs once, writes `0600` receipt, and transitions to `NeedsAuth`!
    let installed = execute_setup_install(
        &spec,
        &SetupInstallRequest {
            binary: "claude".into(),
            recipe_id: Some("npm".into()),
            gate: OneWayGate::confirmed(Some("human:owner".into())),
            dry_run: false,
        },
        &secrets,
        probe.as_ref(),
        &exec,
    )
    .await
    .expect("confirmed install");
    assert!(installed.executed);
    assert_eq!(exec.call_count(), 1);
    let rec = installed.receipt.expect("receipt written");
    assert_eq!(rec.recipe_id, "npm");
    assert_eq!(
        fs::metadata(receipts_path(secrets.state_dir())).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(load_receipts(secrets.state_dir()).unwrap().len(), 1);

    // 4. State `NeedsAuth`: binary healthy, auth unauthenticated, ANTHROPIC_API_KEY absent.
    let r_auth = installed.setup.expect("post-install setup");
    assert_eq!(r_auth.state, PluginSetupState::NeedsAuth);

    // 5. State `NeedsSecret`: subscription login satisfies `ANTHROPIC_API_KEY` via
    // `satisfies_secrets`, leaving only `CLAUDE_WEBHOOK_SECRET` -> `NeedsSecret`.
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: Some("pro subscription".into()) });
    let r_sec = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(r_sec.state, PluginSetupState::NeedsSecret);
    sync_plugin_setup_inbox(&mem_store, &r_sec, &caller).unwrap();
    assert_eq!(count_open_inbox(&mem_store).len(), 1);

    // 6. State `Ready`: setting `CLAUDE_WEBHOOK_SECRET` flips to `Ready` and AUTO-CLEARS Inbox!
    let webhook_secret = "whsec-test-secret-99999-auto-clear";
    secrets
        .set_secret("CLAUDE_WEBHOOK_SECRET", webhook_secret, SetSecretOptions::for_plugin("claude"))
        .expect("set webhook secret");
    let r_ready = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(r_ready.state, PluginSetupState::Ready);
    assert_eq!(
        sync_plugin_setup_inbox(&mem_store, &r_ready, &caller).unwrap(),
        SetupInboxSyncOutcome::Resolved(vec![setup_inbox_node_id("claude")])
    );
    assert!(count_open_inbox(&mem_store).is_empty(), "Inbox card must auto-clear on Ready");

    // Store dump must contain ZERO secret plaintext across all nodes (including resolved).
    let all_nodes =
        mem_store.node_query(NodeQuery { limit: None, ..Default::default() }).unwrap();
    assert_eq!(all_nodes.len(), 1, "strict 1:1 Inbox node, zero duplicate cards");
    assert_zero_secret_leak(
        &serde_json::to_string(&all_nodes).unwrap(),
        webhook_secret,
        "Store dump",
    );

    // Receipt-matched confirmed uninstall succeeds in 1 step, removes receipt, returns NeedsBinary.
    let uninstalled = execute_setup_uninstall(
        &spec,
        &SetupUninstallRequest {
            binary: "claude".into(),
            recipe_id: None,
            gate: OneWayGate::confirmed(Some("human:owner".into())),
            force: false,
            dry_run: false,
        },
        &secrets,
        probe.as_ref(),
        &exec,
    )
    .await
    .expect("uninstall");
    assert!(uninstalled.executed);
    assert!(load_receipts(secrets.state_dir()).unwrap().is_empty());
    assert_eq!(uninstalled.setup.unwrap().state, PluginSetupState::NeedsBinary);

    // All-optional binary group (`require_any_binary = true` & `any_of` group — post-136800 #2):
    // 0 installed MUST be `NeedsBinary` (never fall through to `NeedsAuth`/`Ready`); 1 -> `Ready`!
    let acp_spec = load_fixture_spec(
        dir.path(),
        "acp",
        r#"
[plugin]
name = "acp"
[setup]
require_any_binary = true
[[setup.requires_binaries]]
name = "Aider ACP"
binary = "aider"
optional = true
any_of = "acp_adapter"
[[setup.requires_binaries]]
name = "Gemini CLI"
binary = "gemini"
optional = true
any_of = "acp_adapter"
[[setup.requires_binaries]]
name = "OpenCode"
binary = "opencode"
optional = true
any_of = "acp_adapter"
"#,
    );
    let acp_probe = FakeProbe::new("linux");
    assert_eq!(
        evaluate_plugin_setup(&acp_spec, true, &secrets, &acp_probe).state,
        PluginSetupState::NeedsBinary,
        "0-of-N optional binaries with require_any_binary/any_of must yield NeedsBinary"
    );
    acp_probe.set_bin(
        "gemini",
        BinaryProbeOutcome::Found {
            path: "/usr/bin/gemini".into(),
            version_output: "gemini 0.9.2".into(),
        },
    );
    assert_eq!(
        evaluate_plugin_setup(&acp_spec, true, &secrets, &acp_probe).state,
        PluginSetupState::Ready,
    );
}

#[tokio::test]
async fn untrusted_http_fails_closed_settings_blocks_secrets_and_doctor_reports() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secrets = SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let probe = FakeProbe::new("linux");
    let exec = FakeExecutor::new(|_| unreachable!("untrusted must never execute"));
    let mem_store = in_memory_store();
    let caller = Caller::new("human:owner");

    let spec = load_fixture_spec(
        dir.path(),
        "gh",
        r#"
[plugin]
name = "gh"
config_schema = { type = "object", "x-section" = "plugins.gh", properties = { host = { type = "string" }, GH_CUSTOM_CRED = { type = "string" }, api_key = { type = "string" } } }
[setup]
[[setup.requires_binaries]]
name = "GitHub CLI"
binary = "gh"
[[setup.requires_binaries.install.linux]]
id = "brew"
label = "brew install gh"
cmd = ["brew", "install", "gh"]
[[setup.requires_binaries.uninstall.linux]]
id = "brew"
label = "brew uninstall gh"
cmd = ["brew", "uninstall", "gh"]
[[setup.secrets]]
key = "GITHUB_TOKEN"
description = "GitHub PAT"
[[setup.secrets]]
key = "GH_CUSTOM_CRED"
description = "Non-standard secret key name"
"#,
    );
    let plugins = vec![(spec.clone(), true)];
    let untrusted = SetupApiEnv {
        is_untrusted: true,
        plugins: &plugins,
        secret_store: &secrets,
        probe: &probe,
        executor: &exec,
        store: Some((&mem_store, &caller)),
    };

    assert!(matches!(api_list_plugins_setup(&untrusted), Err(SetupApiError::Forbidden(_))));
    assert!(matches!(
        api_install_plugin_binary(
            &untrusted,
            "gh",
            HttpSetupInstallBody {
                binary: "gh".into(),
                recipe_id: None,
                confirmed: true,
                dry_run: false,
            },
        )
        .await,
        Err(SetupApiError::Forbidden(_))
    ));
    assert!(matches!(
        api_uninstall_plugin_binary(
            &untrusted,
            "gh",
            HttpSetupUninstallBody {
                binary: "gh".into(),
                recipe_id: None,
                confirmed: true,
                force: true,
                dry_run: false,
            },
        )
        .await,
        Err(SetupApiError::Forbidden(_))
    ));
    assert!(matches!(
        api_put_plugin_secret(
            &untrusted,
            "gh",
            HttpPutSecretBody {
                key: "GITHUB_TOKEN".into(),
                value: Some(Zeroizing::new("sk-test-secret-99999".into())),
                global: false,
                grant_existing: false,
                confirmed: true,
            },
        ),
        Err(SetupApiError::Forbidden(_))
    ));
    assert!(matches!(
        api_delete_plugin_secret(
            &untrusted,
            "gh",
            HttpDeleteSecretQuery { key: "GITHUB_TOKEN".into(), global: false },
        ),
        Err(SetupApiError::Forbidden(_))
    ));
    assert!(secrets.list_secrets().unwrap().is_empty());

    // `settings_patch` rejects writing `[setup.secrets]` keys into `config.toml`!
    let mut catalog = SettingsCatalog::new();
    catalog.add_plugin_spec(&spec);
    let prov = build_config_provenance(Vec::new());
    let cfg_path = dir.path().join("config.toml");
    let secret_attempt = "sk-test-secret-99999";
    for bad_path in ["plugins.gh.GITHUB_TOKEN", "plugins.gh.GH_CUSTOM_CRED"] {
        let err = patch_user_config_toml(
            &cfg_path,
            &catalog,
            &prov,
            &SettingsPatchRequest {
                client_op_id: None,
                base_hash: EMPTY_CONFIG_SHA256.into(),
                ops: vec![SettingsPatchOp::Set {
                    path: bad_path.into(),
                    value: json!(secret_attempt),
                }],
                validate_only: false,
            },
            &PatchOptions::default(),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            SettingsErrorCode::SettingInvalid,
            "must reject {bad_path}: {err:?}"
        );
        assert!(err.message.contains("imp secret set"), "expected secret hint: {}", err.message);
        assert!(!cfg_path.exists(), "config.toml must not be written on secret rejection");
        assert_zero_secret_leak(&format!("{err:?}"), secret_attempt, "SettingsPatchError");
    }

    // Doctor check reports healthy secret store + non-ready `gh` plugin, zero secret leaks.
    let doc = run_doctor_setup_checks(&plugins, &secrets, &probe);
    assert!(doc.secret_store.issues.is_empty());
    assert_eq!(doc.plugins.len(), 1);
    assert_eq!(doc.plugins[0].state, PluginSetupState::NeedsBinary);
}

struct StaticDesired(Vec<DesiredPluginEntry>);
impl DesiredPluginSource for StaticDesired {
    fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
        Ok(self.0.clone())
    }
    fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
        Ok(())
    }
}

struct NoopSink;
impl EmitSink for NoopSink {
    fn emit_plugin_event(&self, _plugin: &str, _event: Event) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn plugin_host_injects_only_declared_authorized_secrets_into_oop_child_post_scrub() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secrets =
        Arc::new(SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false));
    let mem_store = in_memory_store();

    let allowed_secret = "sk-test-secret-99999-oop-allowed";
    let other_secret = "sk-other-plugin-private-77777";
    secrets
        .set_secret("ECHO_PLUGIN_KEY", allowed_secret, SetSecretOptions::for_plugin("envprobe"))
        .unwrap();
    secrets
        .set_secret("OTHER_PLUGIN_KEY", other_secret, SetSecretOptions::for_plugin("other"))
        .unwrap();

    let plugin_dir = dir.path().join("plugins/envprobe");
    fs::create_dir_all(&plugin_dir).unwrap();
    let marker = dir.path().join("child_env_report.txt");
    let script = plugin_dir.join("server.sh");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
set -eu
has_allowed=no
if [ "${{ECHO_PLUGIN_KEY:-}}" = "{allowed_secret}" ]; then has_allowed=yes; fi
has_other=no
if [ -n "${{OTHER_PLUGIN_KEY:-}}" ]; then has_other=yes; fi
has_admin=no
if [ -n "${{IMP_STORE_ADMIN_TOKEN:-}}" ]; then has_admin=yes; fi
printf 'allowed=%s other=%s admin=%s\n' "$has_allowed" "$has_other" "$has_admin" > "{}"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{{"rpc":"1","id":%s,"result":{{"protocol_version":1,"name":"envprobe","version":"0.1.0","capabilities":[]}}}}\n' "$id"
      ;;
    *'"shutdown"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{{"rpc":"1","id":%s,"result":{{}}}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let _spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "envprobe",
        r#"
name = "envprobe"
cmd = ["/bin/sh", "server.sh"]
handshake = true

[setup]
[[setup.secrets]]
key = "ECHO_PLUGIN_KEY"
description = "Scoped key for envprobe"
"#,
    );

    let desired = Arc::new(StaticDesired(vec![DesiredPluginEntry {
        name: "envprobe".into(),
        path: PathBuf::from(&plugin_dir),
        enabled: true,
        removed: false,
        source: "bundled".into(),
    }]));
    let host_cfg = PluginHostConfig {
        lock_path: Some(dir.path().join("host.lock")),
        ..Default::default()
    };
    let host = PluginHost::new(host_cfg, desired, Arc::new(NoopSink), None);
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(mem_store.clone())),
    });
    host.reconcile_once().await.expect("reconcile_once");
    let st = host.status("envprobe");
    host.shutdown().await;

    let report = fs::read_to_string(&marker)
        .unwrap_or_else(|e| panic!("OOP plugin did not write marker ({e}); status={st:?}"));
    assert_eq!(report.trim(), "allowed=yes other=no admin=no");
    assert!(
        std::env::var("ECHO_PLUGIN_KEY").is_err(),
        "parent process env must never be mutated"
    );
}

#[tokio::test]
async fn provider_onboarding_freshness_audit_autodetect_rotation_and_zero_echo() {
    use impromptu_core::plugin::SetupStepKind;
    use impromptu_services::plugin_setup::{
        audit_provider_onboarding, check_secret_format_hint, evaluate_onboarding_freshness,
        is_harness_provider, AutoDetectedAuthSource, OnboardingFreshnessStatus, SetupStepStatus,
    };

    const DAY_MS: i64 = 86_400_000;
    // 2026-12-24T00:00:00Z = 20_811 days since 1970-01-01 (56*365 + 14 leap days + 357).
    let base_ms = unix_days_2026_12_24() * DAY_MS;
    assert_eq!(evaluate_onboarding_freshness(Some("bad-date"), base_ms).status, OnboardingFreshnessStatus::Invalid);
    assert_eq!(evaluate_onboarding_freshness(None, base_ms).status, OnboardingFreshnessStatus::Missing);
    let f0 = evaluate_onboarding_freshness(Some("2026-12-24"), base_ms);
    assert_eq!((f0.status, f0.age_days, f0.stale), (OnboardingFreshnessStatus::Fresh, Some(0), false));
    let f90 = evaluate_onboarding_freshness(Some("2026-12-24"), base_ms + 90 * DAY_MS);
    assert_eq!((f90.status, f90.age_days, f90.stale), (OnboardingFreshnessStatus::Fresh, Some(90), false));
    let f91 = evaluate_onboarding_freshness(Some("2026-12-24"), base_ms + 91 * DAY_MS);
    assert_eq!((f91.status, f91.age_days, f91.stale), (OnboardingFreshnessStatus::Stale, Some(91), true));
    let fm1 = evaluate_onboarding_freshness(Some("2026-12-24"), base_ms - DAY_MS);
    assert_eq!((fm1.status, fm1.age_days), (OnboardingFreshnessStatus::Fresh, Some(-1)));
    let fm2 = evaluate_onboarding_freshness(Some("2026-12-24"), base_ms - 2 * DAY_MS);
    assert_eq!((fm2.status, fm2.age_days), (OnboardingFreshnessStatus::Future, Some(-2)));

    let dir = tempfile::tempdir().unwrap();
    let manifest = r#"
name = "prov"
version = "0.1.0"
default_enabled = false
[contracts]
agent_runtime = 1
[setup]
docs_url = "https://example.com/docs"
last_verified = "2026-12-24"
update_instructions = "Rotate key in console and overwrite atomically."
[[setup.steps]]
id = "detect"
kind = "detect"
title = "Detect"
body = "Check existing CLI, auth, or API key."
[[setup.steps]]
id = "install"
kind = "install"
title = "Install"
body = "Install prov CLI."
[[setup.steps]]
id = "auth"
kind = "auth"
title = "Sign in"
body = "Run prov login."
[[setup.steps]]
id = "secret"
kind = "secret"
secret_key = "PROV_API_KEY"
optional = true
title = "API key"
body = "Paste PROV_API_KEY."
url = "https://example.com/keys"
url_label = "Open keys"
[[setup.steps]]
id = "verify"
kind = "verify"
title = "Verify"
body = "Confirm Ready."
[[setup.requires_binaries]]
name = "Prov CLI"
binary = "prov-cli"
manual_uninstall_instructions = "Remove prov-cli from PATH."
[setup.auth]
probe_cmd = ["prov-cli", "status"]
satisfies_secrets = ["PROV_API_KEY", "PROV_ALT_KEY"]
[[setup.secrets]]
key = "PROV_API_KEY"
optional = true
key_prefix = "pv-"
format_hint = "Starts with pv- with no spaces."
help_url = "https://example.com/keys"
find_instructions = "Open keys page and create a key."
update_instructions = "Create replacement and overwrite."
validate = { kind = "http_get", url = "https://api.example.com/v1/models", header = "x-api-key" }
[[setup.secrets]]
key = "PROV_ALT_KEY"
optional = true
key_prefix = "pva-"
format_hint = "Starts with pva-."
help_url = "https://example.com/alt-keys"
find_instructions = "Open alt keys page."
update_instructions = "Replace alt key."
validate = { kind = "auth_probe" }
"#;
    let spec = load_fixture_spec(dir.path(), "prov", manifest);
    assert!(is_harness_provider(&spec));
    assert!(audit_provider_onboarding(&spec, base_ms).is_empty());
    assert!(audit_provider_onboarding(&spec, base_ms + 91 * DAY_MS)
        .iter()
        .any(|e| e.contains("stale")));

    // Non-provider coordinator is ignored by audit_provider_onboarding.
    let coord = load_fixture_spec(dir.path(), "coord", "name = \"coord\"\nversion = \"0.1.0\"\n");
    assert!(!is_harness_provider(&coord));
    assert!(audit_provider_onboarding(&coord, base_ms).is_empty());

    // Negative audit ratchet: missing default_enabled, bad URL, bad date, missing secret fields,
    // non-detect first step, missing verify step.
    let mut bad = spec.clone();
    bad.default_enabled = None;
    bad.groups.push(impromptu_core::plugin::PluginGroupDecl {
        name: "prov".into(),
        default_enabled: Some(true),
        ..Default::default()
    });
    let su = bad.setup.as_mut().unwrap();
    su.docs_url = Some("http://insecure.example.com".into());
    su.last_verified = Some("not-a-date".into());
    su.steps[0].kind = SetupStepKind::Install;
    su.steps.retain(|s| s.kind != SetupStepKind::Verify);
    su.secrets[0].help_url = None;
    su.secrets[0].validate = None;
    let errs = audit_provider_onboarding(&bad, base_ms);
    for needle in [
        "default_enabled = false",
        "group 'prov'",
        "https://",
        "last_verified",
        "kind = \"detect\"",
        "kind = \"verify\"",
        "missing help_url",
        "missing validate",
    ] {
        assert!(errs.iter().any(|e| e.contains(needle)), "missing {needle:?} in {errs:?}");
    }

    // Edge Case 1: disabled provider produces 0 doctor issues, 0 Inbox cards, and 0 startup probes.
    struct CountingProbe(AtomicUsize);
    impl SetupProbe for CountingProbe {
        fn has_binary(&self, _: &str) -> bool { self.0.fetch_add(1, Ordering::SeqCst); false }
        fn probe_binary(&self, _: &SetupBinaryDecl, _: Option<&str>) -> BinaryProbeOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            BinaryProbeOutcome::Missing
        }
        fn probe_auth(&self, _: &str, _: &SetupAuthDecl) -> AuthProbeOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            AuthProbeOutcome::Unauthenticated { detail: None }
        }
    }
    let secrets = Arc::new(
        SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false),
    );
    let mem_store = in_memory_store();
    let counting = Arc::new(CountingProbe(AtomicUsize::new(0)));
    let pdir = dir.path().join("prov");
    let host_off = PluginHost::new(
        PluginHostConfig { lock_path: Some(dir.path().join("off.lock")), ..Default::default() },
        Arc::new(StaticDesired(vec![DesiredPluginEntry {
            name: "prov".into(),
            path: pdir.clone(),
            enabled: false,
            removed: false,
            source: "builtin".into(),
        }])),
        Arc::new(NoopSink),
        None,
    );
    host_off.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: counting.clone(),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(mem_store.clone())),
    });
    Box::pin(host_off.reconcile_once()).await.expect("reconcile disabled");
    host_off.shutdown().await;
    assert_eq!(counting.0.load(Ordering::SeqCst), 0, "disabled provider must not be probed on startup");

    let probe = FakeProbe::new("linux");
    let doc = run_doctor_setup_checks(&[(spec.clone(), false)], &secrets, &probe);
    assert!(doc.ok && doc.issues.is_empty() && doc.unready_enabled.is_empty());
    let caller = Caller::new("test");
    sync_plugin_setup_inbox(&mem_store, &doc.plugins[0], &caller).unwrap();
    let inbox = mem_store
        .node_query(NodeQuery { tags: vec![INBOX_NODE_KIND.into()], ..Default::default() })
        .unwrap();
    assert!(inbox.is_empty(), "disabled provider must emit zero Inbox cards");

    // Edge Case 2a: explicit enabled = true on groupless provider preserves manifest default_enabled = false.
    let host_on = PluginHost::new(
        PluginHostConfig { lock_path: Some(dir.path().join("on.lock")), ..Default::default() },
        Arc::new(StaticDesired(vec![DesiredPluginEntry {
            name: "prov".into(),
            path: pdir,
            enabled: true,
            removed: false,
            source: "builtin".into(),
        }])),
        Arc::new(NoopSink),
        None,
    );
    let entries = host_on.setup_entries();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].1, "explicitly enabled");
    assert_eq!(entries[0].0.default_enabled, Some(false), "manifest default_enabled preserved");

    // Fresh unconfigured provider: neither authenticated nor holding any key -> can_override_key = false.
    let ob_fresh = doc.plugins[0].onboarding.as_ref().unwrap();
    assert!(!ob_fresh.auto_detected.already_authenticated);
    assert!(!ob_fresh.auto_detected.can_override_key);

    // Edge Case 3a: CLI auth auto-detect marks already_authenticated, skips secret step, keeps override.
    probe.set_bin("prov-cli", BinaryProbeOutcome::Found { path: "/bin/prov-cli".into(), version_output: "1.0.0".into() });
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let rep_cli = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert_eq!(rep_cli.state, PluginSetupState::Ready);
    assert!(!rep_cli.default_enabled && rep_cli.is_harness_provider);
    let ob_cli = rep_cli.onboarding.as_ref().unwrap();
    assert!(ob_cli.auto_detected.already_authenticated);
    assert!(ob_cli.auto_detected.can_override_key);
    assert_eq!(ob_cli.auto_detected.sources, vec![AutoDetectedAuthSource::CliAuth]);
    let sec_step = ob_cli.steps.iter().find(|s| s.id == "secret").unwrap();
    assert_eq!(sec_step.status, SetupStepStatus::Skipped);
    assert!(sec_step.can_override);
    assert!(rep_cli.secrets[0].satisfied_by_auth && rep_cli.secrets[0].can_override);

    // Edge Case 4 & 2b: zero-echo advisory format_warning + atomic key rotation + disable preserves vault.
    probe.set_auth(AuthProbeOutcome::Unauthenticated { detail: None });
    let raw_bad = "zz-UNEXPECTED-SECRET-VALUE 987712345";
    let raw_bad_nospace = "zz-UNEXPECTED-SECRET-VALUE-987712345";
    let decl = &spec.setup.as_ref().unwrap().secrets[0];
    let ws_warn = check_secret_format_hint(decl, raw_bad).expect("whitespace warning");
    assert!(ws_warn.contains("whitespace") && !ws_warn.contains("zz-") && !ws_warn.contains(&raw_bad.len().to_string()));
    let plugins_slice = [(spec.clone(), true)];
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &plugins_slice,
        secret_store: &secrets,
        probe: &probe,
        executor: &HostRecipeExecutor,
        store: Some((&mem_store, &caller)),
    };
    let put1 = api_put_plugin_secret(
        &env,
        "prov",
        HttpPutSecretBody {
            key: "PROV_API_KEY".into(),
            value: Some(raw_bad_nospace.to_string().into()),
            global: false,
            grant_existing: false,
            confirmed: false,
        },
    )
    .expect("advisory warning must not block custom key");
    let put1_json = serde_json::to_string(&put1).unwrap();
    assert!(put1.format_warning.as_deref().is_some_and(|w| w.contains("pv-")));
    assert!(!put1_json.contains(raw_bad_nospace) && !put1_json.contains("zz-UNEXPECTED"));
    assert!(!put1.format_warning.as_ref().unwrap().contains(&raw_bad_nospace.len().to_string()));
    let fp1 = put1.metadata.as_ref().unwrap().fingerprint.clone();

    let put2 = api_put_plugin_secret(
        &env,
        "prov",
        HttpPutSecretBody {
            key: "PROV_API_KEY".into(),
            value: Some("pv-rotated-secret-key-223344".to_string().into()),
            global: false,
            grant_existing: false,
            confirmed: false,
        },
    )
    .expect("rotate key atomically");
    assert!(put2.format_warning.is_none());
    let fp2 = put2.metadata.as_ref().unwrap().fingerprint.clone();
    assert_ne!(fp1, fp2, "rotation must overwrite atomically with new fingerprint");
    let ob_v = put2.setup.onboarding.as_ref().unwrap();
    assert!(ob_v.auto_detected.already_authenticated);
    assert_eq!(ob_v.auto_detected.sources, vec![AutoDetectedAuthSource::Vault]);
    assert_eq!(ob_v.steps.iter().find(|s| s.id == "auth").unwrap().status, SetupStepStatus::Skipped);
    assert_eq!(ob_v.steps.iter().find(|s| s.id == "secret").unwrap().status, SetupStepStatus::Complete);

    // Even when binary is missing (unprobed auth), 1 of 2 optional satisfies_secrets satisfies auth,
    // and disabling the plugin keeps the stored vault secret intact.
    probe.set_bin("prov-cli", BinaryProbeOutcome::Missing);
    let rep_disabled = evaluate_plugin_setup(&spec, false, &secrets, &probe);
    assert!(rep_disabled.auth.as_ref().unwrap().satisfied_by_secret);
    assert_eq!(rep_disabled.secrets[0].fingerprint.as_deref(), Some(fp2.as_str()));
    assert_eq!(secrets.list_secrets().unwrap().len(), 1);
}

#[test]
fn setup_onboarding_validation_and_iso_date_reject_invalid_inputs() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use impromptu_services::contracts::PluginDiscoveryReport;
    use impromptu_services::contracts::append_discovery_contract_checks;
    use impromptu_services::plugin_setup::{parse_iso_date_ymd, validate_setup_onboarding};

    assert_eq!(parse_iso_date_ymd("2024-02-29"), Some((2024, 2, 29)));
    assert_eq!(parse_iso_date_ymd("2000-02-29"), Some((2000, 2, 29)));
    assert_eq!(parse_iso_date_ymd("2026-12-24"), Some((2026, 12, 24)));
    for bad_date in [
        "2026-02-29",
        "1900-02-29",
        "1969-12-31",
        "2026-13-01",
        "2026-04-31",
        "2026-1-1",
        "2026/12/24",
        "",
    ] {
        assert_eq!(parse_iso_date_ymd(bad_date), None, "must reject {bad_date:?}");
    }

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
    let parse = |raw: &str| {
        plugin_spec_from_manifest_toml("demo", raw, PathBuf::new(), &PluginPolicyConfig::default())
            .expect("core schema parses")
    };
    let ok_spec = parse(valid);
    validate_setup_onboarding("demo", ok_spec.setup.as_ref().unwrap()).expect("valid onboarding");

    let invalid_cases = [
        ("http docs_url", valid.replace("https://example.com/docs", "http://example.com/docs")),
        ("bad last_verified", valid.replace("2026-12-24", "2026-02-30")),
        ("duplicate step id", valid.replace("id = \"verify\"", "id = \"detect\"")),
        ("http step url", valid.replace("\nurl = \"https://example.com/keys\"", "\nurl = \"http://example.com/keys\"")),
        ("url_label without url", valid.replace("\nurl = \"https://example.com/keys\"\n", "\n")),
        ("undeclared step secret_key", valid.replace("secret_key = \"DEMO_API_KEY\"", "secret_key = \"NOPE_KEY\"")),
        ("key_prefix ellipsis", valid.replace("key_prefix = \"dm-\"", "key_prefix = \"dm-...\"")),
        ("key_prefix space", valid.replace("key_prefix = \"dm-\"", "key_prefix = \"dm \"")),
        ("http_get http url", valid.replace("https://api.example.com/v1/models?limit=1", "http://api.example.com/v1/models")),
        ("http_get empty scheme", valid.replace("Authorization: Bearer", "Authorization: ")),
        ("http_get padded header", valid.replace("Authorization: Bearer", " Authorization : Bearer ")),
        ("http_get double space scheme", valid.replace("Authorization: Bearer", "Authorization:  Bearer")),
        ("http_get missing space after colon", valid.replace("Authorization: Bearer", "Authorization:Bearer")),
        ("http_get forbidden Host header", valid.replace("Authorization: Bearer", "Host")),
        ("http_get forbidden extra Host", valid.replace("x-api-version = \"2026-01\"", "Host = \"evil.example\"")),
        ("http_get forbidden extra Content-Length", valid.replace("x-api-version = \"2026-01\"", "content-length = \"0\"")),
        ("http_get forbidden extra Transfer-Encoding", valid.replace("x-api-version = \"2026-01\"", "Transfer-Encoding = \"chunked\"")),
        ("http_get forbidden extra Connection", valid.replace("x-api-version = \"2026-01\"", "Connection = \"close\"")),
        ("http_get extra_header overrides auth", valid.replace("x-api-version = \"2026-01\"", "authorization = \"dup\"")),
        ("http_get case-insensitive dup extra_header", valid.replace("x-api-version = \"2026-01\"", "x-api-version = \"2026-01\", X-Api-Version = \"2026-02\"")),
        ("http_get with method", valid.replace("header = \"Authorization: Bearer\"", "header = \"Authorization: Bearer\", method = \"x\"")),
        ("rpc with url", valid.replace("method = \"demo/verify_key\"", "method = \"demo/verify_key\", url = \"https://example.com\"")),
        ("auth_probe without auth", valid.replace("[setup.auth]\nprobe_cmd = [\"demo\", \"status\"]\nsatisfies_secrets = [\"DEMO_API_KEY\", \"DEMO_ALT_KEY\"]\n", "")),
        ("secret interpolation in validate url", valid.replace("?limit=1", "?key=${DEMO_API_KEY}")),
        ("secret interpolation in step body", valid.replace("Create and paste a key.", "Echo $DEMO_API_KEY")),
        ("secret interpolation in find_instructions", valid.replace("click Create.", "use {{DEMO_API_KEY}}")),
    ];
    for (label, body) in invalid_cases {
        let spec = parse(&body);
        assert!(
            validate_setup_onboarding("demo", spec.setup.as_ref().unwrap()).is_err(),
            "expected error for {label}"
        );
    }

    // > 12 steps rejected.
    let mut too_many = String::from("name = \"demo\"\nversion = \"0.1.0\"\n[setup]\n");
    for i in 0..13 {
        too_many.push_str(&format!(
            "[[setup.steps]]\nid = \"s{i}\"\nkind = \"detect\"\ntitle = \"T\"\nbody = \"B\"\n"
        ));
    }
    let too_many_spec = parse(&too_many);
    assert!(validate_setup_onboarding("demo", too_many_spec.setup.as_ref().unwrap()).is_err());

    // evaluate_plugin_setup fails closed without exposing unvalidated onboarding/secrets, and
    // append_discovery_contract_checks surfaces plugin_manifest_invalid.
    let bad_spec = parse(&valid.replace("https://example.com/docs", "http://example.com/docs"));
    let tmp = tempfile::tempdir().unwrap();
    let secrets = SecretStore::vault_only(tmp.path().join("state")).with_env_fallback(false);
    let rep = evaluate_plugin_setup(&bad_spec, true, &secrets, &FakeProbe::new("linux"));
    assert_eq!(rep.state, PluginSetupState::Error);
    assert!(rep.onboarding.is_none() && rep.secrets.is_empty());
    let mut disc = PluginDiscoveryReport {
        plugins: vec![(bad_spec, false, "config".into())],
        ..Default::default()
    };
    append_discovery_contract_checks(&mut disc);
    assert!(disc.issues.iter().any(|i| i.code == "plugin_manifest_invalid"));
}

const fn unix_days_2026_12_24() -> i64 {
    // Unix epoch 1970-01-01 to 2026-01-01: 56 years, 14 leap years (1972..=2024).
    // 2026-01-01 to 2026-12-24: 0-based day-of-year offset 357.
    56 * 365 + 14 + (31 + 28 + 31 + 30 + 31 + 30 + 31 + 31 + 30 + 31 + 30 + 23)
}

mod live_verify_tests {
    use super::*;
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use impromptu_core::BoxFut;
    use impromptu_services::plugin_setup::{
        api_verify_plugin_setup, append_builtin_setup_entries, execute_setup_verify,
        insert_registered_builtin_setup_specs, is_blocked_probe_host, is_blocked_probe_ip,
        load_merged_config_root, parse_and_validate_probe_url,
        reconcile_setup_entries_with_overlay, validate_setup_onboarding, HttpSetupVerifyBody,
        SetupVerifyOptions, SetupVerifyRequest, SetupVerifyStatus, VerifyDnsResolver,
        VerifyHttpError, VerifyHttpRequest, VerifyHttpTransport, MAX_PROBE_EXTRA_HEADERS,
        MAX_VERIFY_TIMEOUT,
    };
    use std::net::{IpAddr, SocketAddr};
    use std::time::Duration;

    const SENTINEL: &str = "dp-demo-fixture-sentinel-88421a9c";

    fn parse_spec(name: &str, toml: &str) -> PluginSpec {
        plugin_spec_from_manifest_toml(name, toml, PathBuf::new(), &PluginPolicyConfig::default())
            .expect("parse manifest")
    }

    fn http_provider_toml(url: &str, header: &str, extra_headers_toml: &str) -> String {
        format!(
            r#"
name = "demoprov"
version = "0.1.0"
default_enabled = false

[contracts]
model_provider = 1

[setup]
docs_url = "https://docs.example.com/setup"
update_instructions = "Rotate your key in the example console and save it here."
last_verified = "2026-12-24"

[[setup.secrets]]
key = "DEMO_API_KEY"
label = "Demo API key"
help_url = "https://console.example.com/keys"
key_prefix = "sk-demo-"
format_hint = "Starts with sk-demo- with no spaces."
find_instructions = "Create a key in the example console."
update_instructions = "Generate a replacement key in the example console."

[setup.secrets.validate]
kind = "http_get"
url = "{url}"
header = "{header}"
{extra_headers_toml}
"#
        )
    }

    struct StubDns {
        result: Result<Vec<SocketAddr>, String>,
        calls: AtomicUsize,
    }

    impl StubDns {
        fn ok(addrs: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                result: Ok(addrs.iter().map(|s| s.parse().expect("socket addr")).collect()),
                calls: AtomicUsize::new(0),
            })
        }

        fn err(msg: &str) -> Arc<Self> {
            Arc::new(Self { result: Err(msg.into()), calls: AtomicUsize::new(0) })
        }
    }

    impl VerifyDnsResolver for StubDns {
        fn resolve(&self, _host: &str, _port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let res = self.result.clone();
            Box::pin(async move { res })
        }
    }

    #[derive(Clone)]
    enum StubHttpMode {
        Status(u16),
        Err(VerifyHttpError),
        Sleep(Duration, u16),
    }

    #[derive(Debug, Clone)]
    struct CapturedReq {
        host: String,
        pinned: Vec<SocketAddr>,
        auth_val: Option<String>,
        auth_sensitive: bool,
        extra_val: Option<String>,
        debug_repr: String,
        timeout: Duration,
    }

    struct StubHttp {
        mode: StubHttpMode,
        calls: AtomicUsize,
        captured: Mutex<Vec<CapturedReq>>,
    }

    impl StubHttp {
        fn new(mode: StubHttpMode) -> Arc<Self> {
            Arc::new(Self { mode, calls: AtomicUsize::new(0), captured: Mutex::new(Vec::new()) })
        }
    }

    impl VerifyHttpTransport for StubHttp {
        fn get_status(&self, req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let debug_repr = format!("{req:?}");
            let auth_hdr = req
                .headers
                .get("authorization")
                .or_else(|| req.headers.get("x-api-key"));
            let cap = CapturedReq {
                host: req.host.clone(),
                pinned: req.pinned_addrs.clone(),
                auth_val: auth_hdr.and_then(|v| v.to_str().ok()).map(str::to_string),
                auth_sensitive: auth_hdr.is_some_and(|v| v.is_sensitive()),
                extra_val: req
                    .headers
                    .get("x-demo-version")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
                debug_repr,
                timeout: req.timeout,
            };
            self.captured.lock().unwrap().push(cap);
            let mode = self.mode.clone();
            Box::pin(async move {
                match mode {
                    StubHttpMode::Status(code) => Ok(code),
                    StubHttpMode::Err(e) => Err(e),
                    StubHttpMode::Sleep(d, code) => {
                        tokio::time::sleep(d).await;
                        Ok(code)
                    }
                }
            })
        }
    }

    fn store_with_secret(tmp: &Path, val: Option<&str>) -> SecretStore {
        let store = SecretStore::vault_only(tmp.join("secrets")).with_env_fallback(false);
        if let Some(v) = val {
            store
                .set_secret("DEMO_API_KEY", v, SetSecretOptions::for_plugin("demoprov"))
                .expect("set secret");
        }
        store
    }

    fn assert_no_secret<T: serde::Serialize + std::fmt::Debug>(val: &T, secret: &str) {
        let js = serde_json::to_string(val).expect("serialize");
        let dbg = format!("{val:?}");
        assert!(!js.contains(secret), "secret leaked in JSON: {js}");
        assert!(!dbg.contains(secret), "secret leaked in Debug: {dbg}");
    }

    #[test]
    fn ssrf_ip_host_and_url_classifier_blocks_non_public_targets() {
        for bad_ip in [
            "0.0.0.0",
            "127.0.0.1",
            "127.255.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.10",
            "169.254.169.254",
            "169.254.170.2",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "100::1",
            "2001:db8::1",
            "2001::1",
            "2001:2::1",
            "64:ff9b:1::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "::ffff:0:10.0.0.1",
            "64:ff9b::10.0.0.1",
            "2002:0a00:0001::1",
        ] {
            let ip: IpAddr = bad_ip.parse().unwrap_or_else(|_| panic!("parse {bad_ip}"));
            assert!(is_blocked_probe_ip(ip), "expected blocked IP: {bad_ip}");
        }
        for good_ip in ["93.184.216.34", "1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:2800:220:1:248:1893:25c8:1946"] {
            let ip: IpAddr = good_ip.parse().unwrap();
            assert!(!is_blocked_probe_ip(ip), "expected public IP: {good_ip}");
        }
        for bad_host in [
            "localhost",
            "localhost.",
            "sub.localhost",
            "intranet",
            "printer.local",
            "svc.localdomain",
            "api.internal",
            "metadata",
            "metadata.google.internal",
            "metadata.goog",
            "instance-data.ec2.internal",
            "[::1]",
            "169.254.169.254",
        ] {
            assert!(is_blocked_probe_host(bad_host), "expected blocked host: {bad_host}");
        }
        for bad_url in [
            "http://api.example.com/v1/models",
            "ftp://api.example.com/v1/models",
            "https://user:pass@api.example.com/v1/models",
            "https://api.example.com/v1/models#frag",
            "https://api.example.com:0/v1/models",
            "https://127.0.0.1/v1/models",
            "https://[::1]/v1/models",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://10.0.0.1/v1/models",
        ] {
            assert!(parse_and_validate_probe_url(bad_url).is_err(), "expected rejected URL: {bad_url}");
        }
        let (_u, host, port) =
            parse_and_validate_probe_url("https://API.Example.COM./v1/models?limit=1").unwrap();
        assert_eq!(host, "api.example.com");
        assert_eq!(port, 443);
    }

    #[tokio::test]
    async fn extra_headers_cap_and_forbidden_headers_enforced_before_probing() {
        let make_headers = |n: usize| -> String {
            let mut s = String::from("[setup.secrets.validate.extra_headers]\n");
            for i in 0..n {
                s.push_str(&format!("x-hdr-{i} = \"v{i}\"\n"));
            }
            s
        };
        let ok_spec = parse_spec(
            "demoprov",
            &http_provider_toml(
                "https://api.example.com/v1/models",
                "x-api-key",
                &make_headers(MAX_PROBE_EXTRA_HEADERS),
            ),
        );
        assert!(validate_setup_onboarding("demoprov", ok_spec.setup.as_ref().unwrap()).is_ok());

        let over_spec = parse_spec(
            "demoprov",
            &http_provider_toml(
                "https://api.example.com/v1/models",
                "x-api-key",
                &make_headers(MAX_PROBE_EXTRA_HEADERS + 1),
            ),
        );
        let err = validate_setup_onboarding("demoprov", over_spec.setup.as_ref().unwrap())
            .expect_err("17 extra_headers must fail");
        assert!(err.contains("16"), "unexpected error: {err}");

        let tmp = tempfile::tempdir().unwrap();
        let store = store_with_secret(tmp.path(), Some(SENTINEL));
        let dns = StubDns::ok(&["93.184.216.34:443"]);
        let http = StubHttp::new(StubHttpMode::Status(200));
        let opts = SetupVerifyOptions::default().with_dns(dns.clone()).with_http(http.clone());
        let res = execute_setup_verify(
            SetupVerifyRequest {
                spec: &over_spec,
                enabled: true,
                secret_key: Some("DEMO_API_KEY"),
                secret_store: &store,
                probe: Arc::new(FakeProbe::new("linux")),
            },
            &opts,
        )
        .await;
        assert!(matches!(res, Err(SetupApiError::BadRequest(_))));
        assert_eq!(dns.calls.load(Ordering::SeqCst), 0);
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);

        for forbidden in ["host", "proxy-authorization", "proxy-connection", "upgrade", "te", "trailer"] {
            let bad = parse_spec(
                "demoprov",
                &http_provider_toml(
                    "https://api.example.com/v1/models",
                    "x-api-key",
                    &format!("[setup.secrets.validate.extra_headers]\n{forbidden} = \"x\"\n"),
                ),
            );
            assert!(
                validate_setup_onboarding("demoprov", bad.setup.as_ref().unwrap()).is_err(),
                "expected forbidden header rejected: {forbidden}"
            );
        }
    }

    #[tokio::test]
    async fn http_get_blocks_pre_dns_and_mixed_post_dns_ssrf_without_calling_transport() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_with_secret(tmp.path(), Some(SENTINEL));
        let probe: Arc<dyn SetupProbe> = Arc::new(FakeProbe::new("linux"));

        // Pre-DNS literal block: neither DNS nor HTTP is invoked.
        for bad_url in [
            "https://127.0.0.1/v1/models",
            "https://169.254.169.254/latest/meta-data/",
            "https://localhost/v1/models",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://[::ffff:10.0.0.1]/v1/models",
        ] {
            let spec = parse_spec("demoprov", &http_provider_toml(bad_url, "x-api-key", ""));
            let dns = StubDns::ok(&["93.184.216.34:443"]);
            let http = StubHttp::new(StubHttpMode::Status(200));
            let opts = SetupVerifyOptions::default().with_dns(dns.clone()).with_http(http.clone());
            let out = execute_setup_verify(
                SetupVerifyRequest {
                    spec: &spec,
                    enabled: true,
                    secret_key: Some("DEMO_API_KEY"),
                    secret_store: &store,
                    probe: Arc::clone(&probe),
                },
                &opts,
            )
            .await
            .expect("verify response");
            assert!(!out.ok && out.status == SetupVerifyStatus::Blocked, "{bad_url}: {out:?}");
            assert_eq!(dns.calls.load(Ordering::SeqCst), 0);
            assert_eq!(http.calls.load(Ordering::SeqCst), 0);
            assert_no_secret(&out, SENTINEL);
        }

        // Plain http:// fails manifest validation before probing.
        let plain_spec = parse_spec(
            "demoprov",
            &http_provider_toml("http://api.example.com/v1/models", "x-api-key", ""),
        );
        let http = StubHttp::new(StubHttpMode::Status(200));
        let err = execute_setup_verify(
            SetupVerifyRequest {
                spec: &plain_spec,
                enabled: true,
                secret_key: None,
                secret_store: &store,
                probe: Arc::clone(&probe),
            },
            &SetupVerifyOptions::default().with_http(http.clone()),
        )
        .await
        .expect_err("http:// must fail");
        assert!(matches!(err, SetupApiError::BadRequest(_)));
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);

        // Post-DNS mixed [public, private] answer fails closed without calling HTTP.
        let spec = parse_spec(
            "demoprov",
            &http_provider_toml("https://api.example.com/v1/models", "Authorization: Bearer", ""),
        );
        for addrs in [
            &["127.0.0.1:443"][..],
            &["93.184.216.34:443", "10.0.0.8:443"][..],
            &["[::ffff:169.254.169.254]:443"][..],
        ] {
            let dns = StubDns::ok(addrs);
            let http = StubHttp::new(StubHttpMode::Status(200));
            let opts = SetupVerifyOptions::default().with_dns(dns.clone()).with_http(http.clone());
            let out = execute_setup_verify(
                SetupVerifyRequest {
                    spec: &spec,
                    enabled: true,
                    secret_key: None,
                    secret_store: &store,
                    probe: Arc::clone(&probe),
                },
                &opts,
            )
            .await
            .expect("verify response");
            assert!(!out.ok && out.status == SetupVerifyStatus::Blocked, "{addrs:?}: {out:?}");
            assert_eq!(dns.calls.load(Ordering::SeqCst), 1);
            assert_eq!(http.calls.load(Ordering::SeqCst), 0);
            assert_no_secret(&out, SENTINEL);
        }
    }

    #[tokio::test]
    async fn http_get_maps_statuses_redirects_timeouts_headers_and_never_echoes_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_with_secret(tmp.path(), Some(SENTINEL));
        let probe: Arc<dyn SetupProbe> = Arc::new(FakeProbe::new("linux"));
        let spec = parse_spec(
            "demoprov",
            &http_provider_toml(
                "https://api.example.com/v1/models",
                "Authorization: Bearer",
                "[setup.secrets.validate.extra_headers]\nx-demo-version = \"2026-01\"\n",
            ),
        );

        let cases = [
            (StubHttpMode::Status(200), true, SetupVerifyStatus::Verified, Some(200)),
            (StubHttpMode::Status(301), false, SetupVerifyStatus::RedirectBlocked, Some(301)),
            (StubHttpMode::Status(302), false, SetupVerifyStatus::RedirectBlocked, Some(302)),
            (StubHttpMode::Status(307), false, SetupVerifyStatus::RedirectBlocked, Some(307)),
            (StubHttpMode::Status(308), false, SetupVerifyStatus::RedirectBlocked, Some(308)),
            (StubHttpMode::Status(400), false, SetupVerifyStatus::UpstreamError, Some(400)),
            (StubHttpMode::Status(401), false, SetupVerifyStatus::KeyRejected, Some(401)),
            (StubHttpMode::Status(403), false, SetupVerifyStatus::KeyRejected, Some(403)),
            (StubHttpMode::Status(429), false, SetupVerifyStatus::RateLimited, Some(429)),
            (StubHttpMode::Status(503), false, SetupVerifyStatus::UpstreamError, Some(503)),
            (StubHttpMode::Err(VerifyHttpError::RedirectBlocked), false, SetupVerifyStatus::RedirectBlocked, None),
            (StubHttpMode::Err(VerifyHttpError::Timeout), false, SetupVerifyStatus::Timeout, None),
            (StubHttpMode::Err(VerifyHttpError::Connect), false, SetupVerifyStatus::NetworkError, None),
            (
                StubHttpMode::Err(VerifyHttpError::Transport(format!("boom {SENTINEL}"))),
                false,
                SetupVerifyStatus::NetworkError,
                None,
            ),
        ];

        for (mode, want_ok, want_status, want_code) in cases {
            let dns = StubDns::ok(&["93.184.216.34:443"]);
            let http = StubHttp::new(mode);
            let opts = SetupVerifyOptions::default()
                .with_dns(dns)
                .with_http(http.clone())
                .with_timeout(Duration::from_secs(99));
            assert_eq!(opts.timeout(), MAX_VERIFY_TIMEOUT);
            let out = execute_setup_verify(
                SetupVerifyRequest {
                    spec: &spec,
                    enabled: true,
                    secret_key: None,
                    secret_store: &store,
                    probe: Arc::clone(&probe),
                },
                &opts,
            )
            .await
            .expect("verify response");
            assert_eq!(out.ok, want_ok, "{want_status:?}: {out:?}");
            assert_eq!(out.status, want_status);
            assert_eq!(out.http_status, want_code);
            assert_eq!(out.help_url.as_deref(), Some("https://console.example.com/keys"));
            if want_status == SetupVerifyStatus::KeyRejected {
                assert_eq!(out.message, "Key rejected — double-check or generate a new key.");
            }
            assert_no_secret(&out, SENTINEL);
            let caps = http.captured.lock().unwrap();
            assert_eq!(caps.len(), 1);
            assert_eq!(caps[0].host, "api.example.com");
            assert_eq!(caps[0].pinned, vec!["93.184.216.34:443".parse::<SocketAddr>().unwrap()]);
            assert_eq!(caps[0].auth_val.as_deref(), Some(format!("Bearer {SENTINEL}").as_str()));
            assert!(caps[0].auth_sensitive, "auth header must be marked sensitive");
            assert_eq!(caps[0].extra_val.as_deref(), Some("2026-01"));
            assert!(caps[0].timeout <= MAX_VERIFY_TIMEOUT);
            assert!(!caps[0].debug_repr.contains(SENTINEL), "Debug leaked secret");
        }

        // Bare header name (no scheme) sends raw secret marked sensitive.
        let bare_spec = parse_spec(
            "demoprov",
            &http_provider_toml("https://api.example.com/v1/models", "x-api-key", ""),
        );
        let http = StubHttp::new(StubHttpMode::Status(200));
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &bare_spec,
                enabled: true,
                secret_key: Some("DEMO_API_KEY"),
                secret_store: &store,
                probe: Arc::clone(&probe),
            },
            &SetupVerifyOptions::default()
                .with_dns(StubDns::ok(&["93.184.216.34:443"]))
                .with_http(http.clone()),
        )
        .await
        .unwrap();
        assert!(out.ok);
        let cap = http.captured.lock().unwrap()[0].clone();
        assert_eq!(cap.auth_val.as_deref(), Some(SENTINEL));
        assert!(cap.auth_sensitive);

        // Hanging probe is aborted by bounded deadline.
        let slow = StubHttp::new(StubHttpMode::Sleep(Duration::from_secs(2), 200));
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: None,
                secret_store: &store,
                probe: Arc::clone(&probe),
            },
            &SetupVerifyOptions::default()
                .with_dns(StubDns::ok(&["93.184.216.34:443"]))
                .with_http(slow)
                .with_timeout(Duration::from_millis(40)),
        )
        .await
        .unwrap();
        assert!(!out.ok && out.status == SetupVerifyStatus::Timeout);
        assert_no_secret(&out, SENTINEL);

        // DNS failure and empty DNS answer map to NetworkError.
        for dns in [StubDns::err("nxdomain"), StubDns::ok(&[])] {
            let http = StubHttp::new(StubHttpMode::Status(200));
            let out = execute_setup_verify(
                SetupVerifyRequest {
                    spec: &spec,
                    enabled: true,
                    secret_key: None,
                    secret_store: &store,
                    probe: Arc::clone(&probe),
                },
                &SetupVerifyOptions::default().with_dns(dns).with_http(http.clone()),
            )
            .await
            .unwrap();
            assert!(!out.ok && out.status == SetupVerifyStatus::NetworkError);
            assert_eq!(http.calls.load(Ordering::SeqCst), 0);
        }

        // Missing secret does not touch DNS or HTTP.
        let empty_tmp = tempfile::tempdir().unwrap();
        let empty_store = store_with_secret(empty_tmp.path(), None);
        let dns = StubDns::ok(&["93.184.216.34:443"]);
        let http = StubHttp::new(StubHttpMode::Status(200));
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: None,
                secret_store: &empty_store,
                probe: Arc::clone(&probe),
            },
            &SetupVerifyOptions::default().with_dns(dns.clone()).with_http(http.clone()),
        )
        .await
        .unwrap();
        assert!(!out.ok && out.status == SetupVerifyStatus::MissingSecret);
        assert_eq!(dns.calls.load(Ordering::SeqCst), 0);
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);

        // Secret containing whitespace is rejected before DNS/HTTP with zero echo.
        let bad_val = "dp-demo-has space-token-7731";
        let ws_tmp = tempfile::tempdir().unwrap();
        let ws_store = store_with_secret(ws_tmp.path(), Some(bad_val));
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_API_KEY"),
                secret_store: &ws_store,
                probe: Arc::clone(&probe),
            },
            &SetupVerifyOptions::default().with_dns(dns.clone()).with_http(http.clone()),
        )
        .await
        .unwrap();
        assert!(!out.ok && out.status == SetupVerifyStatus::InvalidSecretFormat);
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);
        assert_no_secret(&out, bad_val);
    }

    #[tokio::test]
    async fn auth_probe_rpc_probe_and_untrusted_gate_redact_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_with_secret(tmp.path(), Some(SENTINEL));
        let spec = parse_spec(
            "demoprov",
            r#"
name = "demoprov"
version = "0.1.0"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/setup"
update_instructions = "Re-run login or replace key."
last_verified = "2026-12-24"

[setup.auth]
label = "Demo CLI"
probe_cmd = ["demo", "auth", "status"]
login_cmd = ["demo", "auth", "login"]
satisfies_secrets = ["DEMO_API_KEY"]

[[setup.secrets]]
key = "DEMO_API_KEY"
optional = true
help_url = "https://console.example.com/keys"
[setup.secrets.validate]
kind = "auth_probe"

[[setup.secrets]]
key = "DEMO_RPC_KEY"
optional = true
help_url = "https://console.example.com/rpc"
[setup.secrets.validate]
kind = "rpc"
method = "account/read"
"#,
        );

        let fake = Arc::new(FakeProbe::new("linux"));
        *fake.auth.lock().unwrap() = AuthProbeOutcome::Error(format!("bad token {SENTINEL}"));
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_API_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default(),
        )
        .await
        .unwrap();
        assert!(!out.ok && out.status == SetupVerifyStatus::UpstreamError);
        assert_no_secret(&out, SENTINEL);

        *fake.auth.lock().unwrap() = AuthProbeOutcome::Authenticated { detail: None };
        let out = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_API_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default(),
        )
        .await
        .unwrap();
        assert!(out.ok && out.status == SetupVerifyStatus::Verified);

        // RPC without host -> Unavailable; ok -> Verified; error containing secret -> redacted.
        let out_no_rpc = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_RPC_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(out_no_rpc.status, SetupVerifyStatus::Unavailable);

        let out_rpc_ok = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_RPC_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default().with_rpc(Arc::new(|_, _, _| {
                Box::pin(async { Ok(json!({ "authenticated": true })) })
            })),
        )
        .await
        .unwrap();
        assert!(out_rpc_ok.ok && out_rpc_ok.status == SetupVerifyStatus::Verified);

        let out_rpc_err = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_RPC_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default().with_rpc(Arc::new(|_, _, _| {
                Box::pin(async { Err(format!("rpc rejected {SENTINEL}")) })
            })),
        )
        .await
        .unwrap();
        assert!(!out_rpc_err.ok && out_rpc_err.status == SetupVerifyStatus::UpstreamError);
        assert_no_secret(&out_rpc_err, SENTINEL);

        let out_rpc_down = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: Some("DEMO_RPC_KEY"),
                secret_store: &store,
                probe: fake.clone(),
            },
            &SetupVerifyOptions::default().with_rpc(Arc::new(|_, _, _| {
                Box::pin(async { Err("plugin 'demoprov' is not running".into()) })
            })),
        )
        .await
        .unwrap();
        assert_eq!(out_rpc_down.status, SetupVerifyStatus::Unavailable);

        // Untrusted HTTP fails closed with Forbidden.
        let plugins = vec![(spec, true)];
        let env = SetupApiEnv {
            is_untrusted: true,
            plugins: &plugins,
            secret_store: &store,
            probe: fake.as_ref(),
            executor: &HostRecipeExecutor,
            store: None,
        };
        let denied = api_verify_plugin_setup(
            &env,
            fake.clone(),
            "demoprov",
            HttpSetupVerifyBody::default(),
            &SetupVerifyOptions::default(),
        )
        .await
        .expect_err("untrusted must be forbidden");
        assert!(matches!(denied, SetupApiError::Forbidden(_)));
    }

    #[test]
    fn append_builtin_setup_entries_honors_default_off_overlay_removed_and_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let grouped = tmp.path().join("grouped");
        let groupless = tmp.path().join("groupless");
        let removed_dir = tmp.path().join("gone");
        for d in [&grouped, &groupless, &removed_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            grouped.join("plugin.toml"),
            r#"
name = "grouped"
version = "0.1.0"
default_enabled = false
[contracts]
agent_runtime = 1
[[groups]]
name = "grouped"
kind = "capability"
default_enabled = false
[setup]
docs_url = "https://docs.example.com/g"
last_verified = "2026-12-24"
update_instructions = "Update key."
[[setup.secrets]]
key = "GROUPED_KEY"
"#,
        )
        .unwrap();
        fs::write(
            groupless.join("plugin.toml"),
            r#"
name = "groupless"
version = "0.1.0"
default_enabled = false
[setup]
docs_url = "https://docs.example.com/gl"
last_verified = "2026-12-24"
update_instructions = "Update key."
[[setup.secrets]]
key = "GROUPLESS_KEY"
"#,
        )
        .unwrap();
        fs::write(
            removed_dir.join("plugin.toml"),
            r#"
name = "gone"
version = "0.1.0"
default_enabled = false
[setup]
docs_url = "https://docs.example.com/gone"
"#,
        )
        .unwrap();

        let base_cfg = tmp.path().join("base.toml");
        let user_cfg = tmp.path().join("user.toml");
        fs::write(&base_cfg, "").unwrap();
        fs::write(&user_cfg, "").unwrap();
        let roots = vec![grouped.clone(), groupless.clone(), removed_dir];
        let removed: BTreeSet<String> = ["gone".to_string()].into_iter().collect();

        let mut entries = Vec::new();
        append_builtin_setup_entries(&mut entries, &roots, Some(&base_cfg), Some(&user_cfg), &removed);
        assert!(entries.iter().all(|(s, _)| s.name != "gone"));
        for name in ["grouped", "groupless"] {
            let (sp, en) = entries.iter().find(|(s, _)| s.name == name).expect(name);
            assert!(!en, "{name} must start OFF by default");
            assert_eq!(sp.default_enabled, Some(false));
        }

        // User overlay enables both while preserving manifest default_enabled = Some(false).
        fs::write(&user_cfg, "[plugins.grouped]\nenabled = true\n[plugins.groupless]\nenabled = true\n").unwrap();
        let mut entries_on = Vec::new();
        append_builtin_setup_entries(&mut entries_on, &roots, Some(&base_cfg), Some(&user_cfg), &removed);
        for name in ["grouped", "groupless"] {
            let (sp, en) = entries_on.iter().find(|(s, _)| s.name == name).expect(name);
            assert!(*en, "{name} must reflect user overlay enabled = true");
            assert_eq!(sp.default_enabled, Some(false));
        }

        // Existing PluginHost entry wins over builtin root.
        let existing_spec = entries_on.iter().find(|(s, _)| s.name == "grouped").unwrap().0.clone();
        let mut pre = vec![(existing_spec.clone(), false)];
        append_builtin_setup_entries(&mut pre, &roots, Some(&base_cfg), Some(&user_cfg), &removed);
        assert_eq!(pre.iter().filter(|(s, _)| s.name == "grouped").count(), 1);
        assert!(!pre.iter().find(|(s, _)| s.name == "grouped").unwrap().1);

        // Container directory root scans one subdirectory level for plugin.toml manifests.
        let mut from_container = Vec::new();
        append_builtin_setup_entries(
            &mut from_container,
            &[tmp.path().to_path_buf()],
            Some(&base_cfg),
            Some(&user_cfg),
            &removed,
        );
        assert!(from_container.iter().all(|(s, _)| s.name != "gone"));
        for name in ["grouped", "groupless"] {
            assert!(
                from_container.iter().find(|(s, _)| s.name == name).expect(name).1,
                "container root should discover enabled {name}"
            );
        }

        // reconcile_setup_entries_with_overlay enables when overlay + Store agree, honors Store
        // disables and missing-row fallback, and preserves manifest default_enabled = Some(false).
        let mut rec = vec![(existing_spec.clone(), false)];
        let store_on = BTreeMap::from([("grouped".to_string(), true)]);
        reconcile_setup_entries_with_overlay(&mut rec, Some(&base_cfg), Some(&user_cfg), &store_on);
        assert!(rec[0].1);
        assert_eq!(rec[0].0.default_enabled, Some(false));

        let store_off = BTreeMap::from([("grouped".to_string(), false)]);
        reconcile_setup_entries_with_overlay(&mut rec, Some(&base_cfg), Some(&user_cfg), &store_off);
        assert!(!rec[0].1);

        let mut rec_absent = vec![(existing_spec.clone(), false)];
        reconcile_setup_entries_with_overlay(
            &mut rec_absent,
            Some(&base_cfg),
            Some(&user_cfg),
            &BTreeMap::new(),
        );
        assert!(!rec_absent[0].1);

        // insert_registered_builtin_setup_specs adds [setup] builtins without overwriting existing.
        const SVC_REG_TOML: &str = r#"
name = "svcreg6796"
version = "0.1.0"
default_enabled = false
[setup]
docs_url = "https://docs.example.com/svcreg"
[[setup.secrets]]
key = "SVC_REG_KEY"
optional = true
"#;
        impromptu_core::plugin::register_builtin_plugin(
            impromptu_core::plugin::BuiltinEntry::new(
                "svcreg6796",
                "impromptu-svcreg6796",
                Some(SVC_REG_TOML),
                |_l, _r, _w| async { Ok(()) },
            ),
        );
        let mut map = BTreeMap::new();
        insert_registered_builtin_setup_specs(&mut map);
        assert!(map.contains_key("svcreg6796"));
        let mut custom = map["svcreg6796"].clone();
        custom.description = Some("from-disk".to_string());
        let mut map_keep = BTreeMap::from([("svcreg6796".to_string(), custom)]);
        insert_registered_builtin_setup_specs(&mut map_keep);
        assert_eq!(map_keep["svcreg6796"].description.as_deref(), Some("from-disk"));

        // Malformed user overlay TOML fails closed for disk roots (omitted by policy loader),
        // registered groupless builtins (enabled = false even when base enables them), and
        // existing PluginHost entries (both grouped and groupless).
        fs::write(&base_cfg, "[plugins.svcreg6796]\nenabled = true\n").unwrap();
        fs::write(&user_cfg, "[plugins.grouped\nbroken = ").unwrap();
        assert!(load_merged_config_root(Some(&base_cfg), Some(&user_cfg)).is_err());
        let mut bad_entries = Vec::new();
        append_builtin_setup_entries(
            &mut bad_entries,
            &roots,
            Some(&base_cfg),
            Some(&user_cfg),
            &removed,
        );
        for name in ["grouped", "groupless"] {
            assert!(
                bad_entries.iter().find(|(s, _)| s.name == name).is_none_or(|(_, en)| !en),
                "malformed overlay must fail closed for {name}"
            );
        }
        assert!(
            !bad_entries.iter().find(|(s, _)| s.name == "svcreg6796").expect("svcreg6796").1,
            "malformed overlay must fail closed for registered groupless builtin"
        );
        let groupless_spec =
            entries_on.iter().find(|(s, _)| s.name == "groupless").unwrap().0.clone();
        let mut rec_bad = vec![(existing_spec, true), (groupless_spec, true)];
        let store_both = BTreeMap::from([
            ("grouped".to_string(), true),
            ("groupless".to_string(), true),
        ]);
        reconcile_setup_entries_with_overlay(
            &mut rec_bad,
            Some(&base_cfg),
            Some(&user_cfg),
            &store_both,
        );
        assert!(!rec_bad[0].1 && !rec_bad[1].1);

        // Extra reserved IP ranges (6to4 relay anycast + RFC 9637 documentation).
        for ip in ["192.88.99.1", "192.88.99.254", "3fff::1", "3fff:0fff::1"] {
            assert!(is_blocked_probe_ip(ip.parse().unwrap()), "expected blocked: {ip}");
        }
        assert!(!is_blocked_probe_ip("3fff:1000::1".parse().unwrap()));
    }

    #[tokio::test]
    async fn verify_reuses_cached_auth_probe_and_bounds_post_verify_setup_eval() {
        struct CountingSlowProbe {
            auth_calls: AtomicUsize,
            bin_delay: Duration,
        }
        impl SetupProbe for CountingSlowProbe {
            fn target_os(&self) -> &'static str {
                "linux"
            }
            fn has_binary(&self, _binary: &str) -> bool {
                false
            }
            fn probe_binary(
                &self,
                _decl: &SetupBinaryDecl,
                _override_path: Option<&str>,
            ) -> BinaryProbeOutcome {
                if !self.bin_delay.is_zero() {
                    std::thread::sleep(self.bin_delay);
                }
                BinaryProbeOutcome::Missing
            }
            fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
                self.auth_calls.fetch_add(1, Ordering::SeqCst);
                AuthProbeOutcome::Authenticated { detail: None }
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let store = store_with_secret(tmp.path(), None);
        let spec = parse_spec(
            "slowprov",
            r#"
name = "slowprov"
version = "0.1.0"
default_enabled = false
[setup]
[[setup.requires_binaries]]
name = "Slow CLI"
binary = "slow-cli"
[setup.auth]
label = "Slow Auth"
probe_cmd = ["slow-cli", "status"]
probe_format = "exit_code"
"#,
        );

        // Fast binary probe: post-verify setup report is populated and reuses cached auth outcome.
        let fast = Arc::new(CountingSlowProbe {
            auth_calls: AtomicUsize::new(0),
            bin_delay: Duration::ZERO,
        });
        let out_fast = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: None,
                secret_store: &store,
                probe: fast.clone(),
            },
            &SetupVerifyOptions::default().with_timeout(Duration::from_secs(2)),
        )
        .await
        .expect("fast verify");
        assert!(out_fast.ok && out_fast.setup.is_some());
        assert_eq!(fast.auth_calls.load(Ordering::SeqCst), 1, "auth probe must not run twice");

        // Slow binary probe exceeding remaining budget: verify returns promptly with setup = None
        // and latency_ms captured before evaluate_plugin_setup.
        let slow = Arc::new(CountingSlowProbe {
            auth_calls: AtomicUsize::new(0),
            bin_delay: Duration::from_millis(600),
        });
        let t0 = std::time::Instant::now();
        let out_slow = execute_setup_verify(
            SetupVerifyRequest {
                spec: &spec,
                enabled: true,
                secret_key: None,
                secret_store: &store,
                probe: slow,
            },
            &SetupVerifyOptions::default().with_timeout(Duration::from_millis(120)),
        )
        .await
        .expect("bounded verify");
        let wall = t0.elapsed();
        assert!(out_slow.ok && out_slow.setup.is_none(), "expected timed-out setup refresh: {out_slow:?}");
        assert!(out_slow.latency_ms < 120, "latency_ms should exclude setup eval: {}", out_slow.latency_ms);
        assert!(wall < Duration::from_millis(500), "expected bounded wall time, got {wall:?}");
    }
}

#[tokio::test]
async fn inproc_scoped_secrets_fail_closed_undeclared_whitespace_env_and_digest_hot_rotate() {
    use impromptu_core::redact::ScopedSecretEnv;
    use impromptu_core::plugin::{
        register_builtin_plugin, spawn_register_and_filter, BuiltinEntry, Capability,
        CapabilitySet, EmitInbox, HelloReply, HostBridges, CORE_PLUGIN_RPC_VERSION,
        METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_services::plugin_host::PluginRunState;
    use std::sync::Mutex;
    use tokio::io::BufReader;

    const NAME: &str = "inproc_secret_watch_probe";
    const MANIFEST: &str = r#"
name = "inproc_secret_watch_probe"
version = "0.1.0"
rpc_version = 1
cmd = ["inproc-secret-watch-probe"]
handshake = true

[setup]
[[setup.secrets]]
key = "WATCH_PROBE_SECRET"
env_var = "WATCH_PROBE_SECRET"
optional = true
"#;
    let seen = Arc::new(Mutex::new(Vec::<Vec<(String, String)>>::new()));
    let seen_cb = Arc::clone(&seen);
    let err_secret = "opaque-inproc-stderr-secret-71717171";
    register_builtin_plugin(BuiltinEntry::new(
        NAME,
        "inproc-secret-watch-probe",
        Some(MANIFEST),
        move |launch, r, w| {
            let seen_cb = Arc::clone(&seen_cb);
            let pairs: Vec<(String, String)> = launch
                .spec
                .scoped_secrets
                .iter()
                .map(|s| (s.env_var().to_string(), s.expose_secret().to_string()))
                .collect();
            seen_cb.lock().unwrap().push(pairs.clone());
            async move {
                let mut reg = RpcRegistry::new();
                reg.register_rpc(METHOD_PLUGIN_HELLO, |_: Value| async move {
                    Ok(HelloReply {
                        name: Some(NAME.into()),
                        version: Some("0.1.0".into()),
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        ..Default::default()
                    })
                })
                .unwrap();
                reg.register_rpc(METHOD_PLUGIN_SHUTDOWN, |_: Value| async move {
                    Ok(json!({ "ok": true }))
                })
                .unwrap();
                let peer = RpcPeer::spawn(BufReader::new(r), w, reg);
                peer.wait_closed().await;
                if let Some((_, v)) = pairs.first() {
                    if v.contains("stderr-secret") {
                        return Err(format!("plugin crashed with secret={v}"));
                    }
                }
                Ok(())
            }
        },
    ));

    // 1. In-proc `spawn_register_and_filter` rejects undeclared `scoped_secrets` fail-closed (1:1
    //    with OOP), clears `prep.spec.scoped_secrets` post-spawn, and redacts crash errors.
    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join(NAME);
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("plugin.toml"), MANIFEST).unwrap();
    let mut bad_spec =
        load_spec_from_path(&pdir, None).unwrap();
    bad_spec.allowed = CapabilitySet([Capability::Tools].into_iter().collect());
    bad_spec.scoped_secrets = vec![
        ScopedSecretEnv::new("plugins/other/OPENAI_API_KEY", "OPENAI_API_KEY", "opaque-bad-99999")
            .unwrap(),
    ];
    let bad_err = spawn_register_and_filter(
        bad_spec.clone(),
        "test",
        EmitInbox::default(),
        HostBridges::default(),
        None,
        |_| Ok(()),
    )
    .await
    .err()
    .expect("undeclared in-proc scoped secret must fail closed");
    assert!(bad_err.contains("undeclared secret env var"), "got: {bad_err}");
    assert!(!bad_err.contains("opaque-bad-99999"));

    let mut good_spec = bad_spec;
    good_spec.scoped_secrets = vec![ScopedSecretEnv::new(
        "plugins/inproc_secret_watch_probe/WATCH_PROBE_SECRET",
        "WATCH_PROBE_SECRET",
        err_secret,
    )
    .unwrap()];
    let prep = spawn_register_and_filter(
        good_spec,
        "test",
        EmitInbox::default(),
        HostBridges::default(),
        None,
        |_| Ok(()),
    )
    .await
    .expect("declared in-proc scoped secret succeeds");
    assert!(
        prep.spec.scoped_secrets.is_empty(),
        "PreparedSpec must not retain plaintext scoped_secrets after spawn"
    );
    let handle = prep.handle.unwrap();
    handle.shutdown().await;
    assert!(!handle.exit_error_summary().contains(err_secret));

    // 2. Whitespace-only ambient env var is ignored by `SecretStore` even with env_fallback=true.
    let secrets =
        Arc::new(SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(true));
    let prev = std::env::var("WATCH_PROBE_SECRET").ok();
    std::env::set_var("WATCH_PROBE_SECRET", "   \t  ");
    let resolved_ws = secrets
        .resolve_scoped_env_for_plugin(NAME, prep.spec.setup.as_ref().unwrap())
        .unwrap();
    match prev {
        Some(v) => std::env::set_var("WATCH_PROBE_SECRET", v),
        None => std::env::remove_var("WATCH_PROBE_SECRET"),
    }
    assert!(resolved_ws.is_empty(), "whitespace-only ambient env must not resolve as secret");

    // 3. `PluginHost` automatically respawns a running in-proc plugin on vault save, rotate, and
    //    delete (and switches cleanly between vault and env fallback via `plugin_secret_digest`).
    seen.lock().unwrap().clear();
    let desired = Arc::new(StaticDesired(vec![DesiredPluginEntry {
        name: NAME.into(),
        path: pdir,
        enabled: true,
        removed: false,
        source: "builtin".into(),
    }]));
    let host = Arc::new(PluginHost::new(
        PluginHostConfig {
            lock_path: Some(dir.path().join("host.lock")),
            ..Default::default()
        },
        desired,
        Arc::new(NoopSink),
        None,
    ));
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: Arc::new(FakeProbe::new("linux")),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: None,
    });

    host.reconcile_once().await.unwrap();
    assert_eq!(host.status(NAME).unwrap().state, PluginRunState::Running);
    secrets
        .set_secret("WATCH_PROBE_SECRET", "opaque-watch-k1-1111", SetSecretOptions::for_plugin(NAME))
        .unwrap();
    assert!(secrets.meta_path().exists());
    host.reconcile_once().await.unwrap();
    secrets
        .set_secret("WATCH_PROBE_SECRET", "opaque-watch-k2-2222", SetSecretOptions::for_plugin(NAME))
        .unwrap();
    host.reconcile_once().await.unwrap();
    secrets
        .delete_secret("WATCH_PROBE_SECRET", &SecretScope::Plugin(NAME.into()))
        .unwrap();
    host.reconcile_once().await.unwrap();
    host.shutdown().await;

    let recorded = seen.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            vec![],
            vec![("WATCH_PROBE_SECRET".into(), "opaque-watch-k1-1111".into())],
            vec![("WATCH_PROBE_SECRET".into(), "opaque-watch-k2-2222".into())],
            vec![],
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn probe_rpc_only_needs_auth_spawns_without_deadlock_and_probe_cmd_honors_binary_override() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(SecretStore::vault_only(dir.path().join("vault")).with_env_fallback(false));

    // (a) `probe_rpc`-only plugin in `NeedsAuth` spawns when the host probe has no pre-spawn RPC
    // callback (e.g. `packages/acp` with CLI-managed OAuth), whereas a `probe_rpc`-only plugin
    // missing an unrelated required secret and a `probe_cmd`-backed plugin in `NeedsAuth` stay
    // blocked.
    let write_server = |name: &str, extra_setup: &str| -> (PathBuf, PathBuf) {
        let pdir = dir.path().join("plugins").join(name);
        fs::create_dir_all(&pdir).unwrap();
        let marker = dir.path().join(format!("{name}.spawned"));
        let script = pdir.join("server.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf 'spawned\\n' > '{}'\nwhile IFS= read -r _; do :; done\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = load_fixture_spec(
            &dir.path().join("plugins"),
            name,
            &format!(
                "name = \"{name}\"\ncmd = [\"/bin/sh\", \"server.sh\"]\nhandshake = false\n\n[setup]\n{extra_setup}\n"
            ),
        );
        (pdir, marker)
    };

    let (rpc_ok_dir, rpc_ok_marker) = write_server(
        "rpcauth",
        r#"[setup.auth]
label = "ACP OAuth"
probe_rpc = "agent_runtime/auth_status"
probe_format = "json"
ok_json_path = "authenticated"
satisfies_secrets = ["GEMINI_API_KEY"]

[[setup.secrets]]
key = "GEMINI_API_KEY"
optional = true
description = "Optional API key"
"#,
    );
    let (rpc_missing_dir, rpc_missing_marker) = write_server(
        "rpcauth_missing",
        r#"[setup.auth]
label = "ACP OAuth"
probe_rpc = "agent_runtime/auth_status"
probe_format = "json"
ok_json_path = "authenticated"

[[setup.secrets]]
key = "UNRELATED_REQUIRED_KEY"
description = "Required non-auth secret"
"#,
    );
    let (cmd_unauth_dir, cmd_unauth_marker) = write_server(
        "cmdauth",
        r#"[setup.auth]
label = "CLI OAuth"
probe_cmd = ["nonexistent-cli-6868", "auth", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["nonexistent-cli-6868", "auth", "login"]
"#,
    );

    let desired = Arc::new(StaticDesired(vec![
        DesiredPluginEntry {
            name: "rpcauth".into(),
            path: rpc_ok_dir,
            enabled: true,
            removed: false,
            source: "bundled".into(),
        },
        DesiredPluginEntry {
            name: "rpcauth_missing".into(),
            path: rpc_missing_dir,
            enabled: true,
            removed: false,
            source: "bundled".into(),
        },
        DesiredPluginEntry {
            name: "cmdauth".into(),
            path: cmd_unauth_dir,
            enabled: true,
            removed: false,
            source: "bundled".into(),
        },
    ]));
    let host = PluginHost::new(
        PluginHostConfig {
            lock_path: Some(dir.path().join("host.lock")),
            ..Default::default()
        },
        desired,
        Arc::new(NoopSink),
        None,
    );
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: None,
    });
    Box::pin(host.reconcile_once()).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !rpc_ok_marker.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let st_ok = host.status("rpcauth");
    let st_missing = host.status("rpcauth_missing");
    let st_cmd = host.status("cmdauth");
    host.shutdown().await;

    assert!(
        rpc_ok_marker.exists(),
        "probe_rpc-only plugin must spawn despite NeedsAuth; status={st_ok:?}"
    );
    assert!(
        !rpc_missing_marker.exists(),
        "probe_rpc plugin missing unrelated required secret must stay blocked; status={st_missing:?}"
    );
    assert!(
        !cmd_unauth_marker.exists(),
        "probe_cmd plugin failing auth must stay blocked; status={st_cmd:?}"
    );

    // (b) `probe_cmd[0]` honors the configured `[[setup.requires_binaries]]` `config_key` override
    // path even when the binary is not on `PATH`.
    let custom_cli = dir.path().join("custom-claude-6868");
    fs::write(
        &custom_cli,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.0'; exit 0; fi\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then echo '{\"loggedIn\":true}'; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&custom_cli, fs::Permissions::from_mode(0o755)).unwrap();
    let mut spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "override_cli",
        r#"
name = "override_cli"
cmd = ["/bin/sh", "-c", "exit 0"]

[setup]
[[setup.requires_binaries]]
name = "Claude Code CLI"
binary = "not-on-path-claude-6868"
config_key = "binary_path"
version_args = ["--version"]

[setup.auth]
label = "Claude OAuth"
probe_cmd = ["not-on-path-claude-6868", "auth", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["not-on-path-claude-6868", "auth", "login"]
"#,
    );
    spec.config = serde_json::json!({ "binary_path": custom_cli.to_string_lossy() });
    let report = evaluate_plugin_setup(&spec, true, &secrets, &HostSetupProbe::default());
    assert_eq!(
        report.state,
        PluginSetupState::Ready,
        "configured binary_path override must satisfy both binary and auth probe: {report:?}"
    );
}

#[test]
fn dual_track_projection_credential_mode_precedence_overrides_and_explicit_sharing() {
    use impromptu_services::plugin_setup::{CredentialMode, EffectiveAccess, SetupStepStatus};

    let dir = tempfile::tempdir().expect("tempdir");
    let secrets = SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let custom_bin = dir.path().join("bin").join("my-dual-cli");
    fs::create_dir_all(custom_bin.parent().unwrap()).unwrap();
    fs::write(&custom_bin, "#!/bin/sh\necho '2.5.0'\n").unwrap();
    fs::set_permissions(&custom_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "dualrt",
        r#"
name = "dualrt"
version = "0.1.0"
default_enabled = false

[contracts]
agent_runtime = 1

[setup]
docs_url = "https://docs.example.com/dualrt"
last_verified = "2026-12-24"
update_instructions = "Re-run CLI login or rotate DUAL_API_KEY."

[[setup.steps]]
id = "detect"
kind = "detect"
title = "Detect"
body = "Detect existing setup."

[[setup.steps]]
id = "install"
kind = "install"
title = "Install"
body = "Install dual-cli."

[[setup.steps]]
id = "auth"
kind = "auth"
title = "Sign in"
body = "Sign in via CLI."

[[setup.steps]]
id = "secret"
kind = "secret"
secret_key = "DUAL_API_KEY"
optional = true
title = "Add API key"
body = "Add DUAL_API_KEY."

[[setup.steps]]
id = "verify"
kind = "verify"
title = "Verify"
body = "Verify."

[[setup.requires_binaries]]
name = "Dual CLI"
binary = "dual-cli"
config_key = "binary_path"
min_version = "2.0.0"

[setup.auth]
label = "Dual Account OAuth"
probe_cmd = ["dual-cli", "auth", "status"]
login_cmd = ["dual-cli", "auth", "login"]
device_login_cmd = ["dual-cli", "auth", "login", "--device-auth"]
logout_cmd = ["dual-cli", "auth", "logout"]
satisfies_secrets = ["DUAL_API_KEY"]

[[setup.secrets]]
key = "DUAL_API_KEY"
label = "Dual API Key"
optional = true
help_url = "https://console.example.com/keys"
key_prefix = "sk-dual-"
format_hint = "Starts with sk-dual-"
find_instructions = "Open console."
update_instructions = "Rotate in console."
shared_with = ["siblingrt"]
validate = { kind = "http_get", url = "https://api.example.com/v1/models", header = "Authorization: Bearer" }
"#,
    );
    spec.config = json!({ "binary_path": custom_bin.to_string_lossy() });

    let probe = FakeProbe::new("linux");
    probe.set_bin(
        "dual-cli",
        BinaryProbeOutcome::Found {
            path: custom_bin.display().to_string(),
            version_output: "2.5.0".into(),
        },
    );
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });

    // 1. CLI login only: cli_access.authenticated = true, api_access.configured = false,
    // binary_path override substituted across login/device_login/logout commands.
    let rep_cli = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert!(rep_cli.cli_access.declared && rep_cli.cli_access.authenticated);
    assert!(rep_cli.api_access.declared && !rep_cli.api_access.configured);
    assert!(!rep_cli.both_configured);
    assert_eq!(rep_cli.credential_mode, CredentialMode::Auto);
    assert_eq!(rep_cli.effective_access, EffectiveAccess::CliLogin);
    let custom_str = custom_bin.to_string_lossy().to_string();
    assert_eq!(rep_cli.cli_access.login_cmd[0], custom_str);
    assert_eq!(rep_cli.cli_access.device_login_cmd[0], custom_str);
    assert_eq!(rep_cli.cli_access.logout_cmd[0], custom_str);
    assert_eq!(rep_cli.auth.as_ref().unwrap().login_cmd[0], custom_str);
    assert_eq!(rep_cli.auth.as_ref().unwrap().device_login_cmd[0], custom_str);
    assert_eq!(rep_cli.auth.as_ref().unwrap().logout_cmd[0], custom_str);

    // 2. Both CLI login AND stored API key configured -> both_configured = true;
    // both auth & secret onboarding steps stay independently actionable (`can_override = true`).
    secrets
        .set_secret(
            "DUAL_API_KEY",
            "dp-dual-stored-fixture-12345678",
            SetSecretOptions::global(Some("dualrt".into()), BTreeSet::from(["siblingrt".into()])),
        )
        .unwrap();

    // auto mode: stored key > active CLI login > ambient env key.
    let rep_both_auto = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert!(rep_both_auto.cli_access.authenticated);
    assert!(rep_both_auto.api_access.configured);
    assert!(rep_both_auto.api_access.has_stored_key);
    assert_eq!(rep_both_auto.api_access.backends, vec![SecretBackend::Vault]);
    assert!(rep_both_auto.both_configured);
    assert_eq!(rep_both_auto.effective_access, EffectiveAccess::ApiKey);
    assert!(rep_both_auto.precedence_note.is_some());
    let steps = &rep_both_auto.onboarding.as_ref().unwrap().steps;
    assert!(steps.iter().find(|s| s.id == "auth").unwrap().can_override);
    assert!(steps.iter().find(|s| s.id == "secret").unwrap().can_override);

    // credential_mode = cli_login / subscription -> cli_login.
    for mode in ["cli_login", "subscription"] {
        spec.config = json!({ "binary_path": custom_bin.to_string_lossy(), "credential_mode": mode });
        let rep = evaluate_plugin_setup(&spec, true, &secrets, &probe);
        assert_eq!(rep.effective_access, EffectiveAccess::CliLogin, "mode={mode}");
        assert!(rep.both_configured);
        assert!(rep.precedence_note.is_some());
    }

    // credential_mode = api_key -> api_key.
    spec.config = json!({ "binary_path": custom_bin.to_string_lossy(), "credential_mode": "api_key" });
    let rep_api_mode = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert_eq!(rep_api_mode.credential_mode, CredentialMode::ApiKey);
    assert_eq!(rep_api_mode.effective_access, EffectiveAccess::ApiKey);
    assert!(rep_api_mode.precedence_note.is_some());

    // API key only (CLI unauthenticated): auth step is Skipped yet still `can_override = true`
    // so users can still add CLI sign-in after configuring an API key.
    probe.set_auth(AuthProbeOutcome::Unauthenticated { detail: None });
    spec.config = json!({ "binary_path": custom_bin.to_string_lossy(), "credential_mode": "auto" });
    let rep_api_only = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert!(!rep_api_only.cli_access.authenticated && rep_api_only.api_access.configured);
    assert!(!rep_api_only.both_configured);
    let auth_step = rep_api_only
        .onboarding
        .as_ref()
        .unwrap()
        .steps
        .iter()
        .find(|s| s.id == "auth")
        .unwrap();
    assert_eq!(auth_step.status, SetupStepStatus::Skipped);
    assert!(auth_step.can_override, "auth step must stay independently actionable");

    // credential_mode = cli_login with only an API key reports unconfigured + explicit note.
    spec.config = json!({ "binary_path": custom_bin.to_string_lossy(), "credential_mode": "cli_login" });
    let rep_mismatch = evaluate_plugin_setup(&spec, true, &secrets, &probe);
    assert_eq!(rep_mismatch.effective_access, EffectiveAccess::Unconfigured);
    assert!(rep_mismatch
        .precedence_note
        .as_deref()
        .is_some_and(|n| n.contains("cli_login")));

    // 3. API-only plugin (gemini-style) reports cli_access.declared = false cleanly.
    let api_only_spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "apionly",
        r#"
name = "apionly"
version = "0.1.0"
default_enabled = false

[contracts]
model_provider = 1

[setup]
docs_url = "https://docs.example.com/apionly"
last_verified = "2026-12-24"
update_instructions = "Rotate API key."

[[setup.secrets]]
key = "API_ONLY_KEY"
optional = false
"#,
    );
    let rep_apionly = evaluate_plugin_setup(&api_only_spec, true, &secrets, &probe);
    assert!(!rep_apionly.cli_access.declared && !rep_apionly.cli_access.authenticated);
    assert!(rep_apionly.api_access.declared && !rep_apionly.api_access.configured);
    assert!(!rep_apionly.both_configured);

    // 4. Cross-plugin global key sharing stays explicit: siblingrt sees grant_required +
    // shareable_from = "dualrt" and does NOT receive the key until OneWay grant succeeds.
    let sibling_spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "siblingrt",
        r#"
name = "siblingrt"
version = "0.1.0"
default_enabled = false

[setup]
[[setup.secrets]]
key = "DUAL_API_KEY"
optional = true
shared_with = ["dualrt"]
"#,
    );
    let rep_sib = evaluate_plugin_setup(&sibling_spec, true, &secrets, &probe);
    assert!(!rep_sib.api_access.configured);
    assert!(rep_sib.secrets[0].grant_required);
    assert_eq!(rep_sib.secrets[0].shareable_from.as_deref(), Some("dualrt"));
    assert_eq!(
        rep_sib.api_access.ungranted_shareable_keys,
        vec!["DUAL_API_KEY".to_string()]
    );
    assert_eq!(
        rep_sib.api_access.shareable_from.get("DUAL_API_KEY").map(String::as_str),
        Some("dualrt")
    );
    assert!(secrets
        .grant_secret_to_plugin("DUAL_API_KEY", "siblingrt", &OneWayGate::unconfirmed())
        .is_err());
    secrets
        .grant_secret_to_plugin("DUAL_API_KEY", "siblingrt", &OneWayGate::confirmed(Some("human:owner".into())))
        .unwrap();
    let rep_sib_after = evaluate_plugin_setup(&sibling_spec, true, &secrets, &probe);
    assert!(rep_sib_after.api_access.configured);
    assert!(rep_sib_after.api_access.ungranted_shareable_keys.is_empty());

    // 5. Invalid `binary_path` override (shell wrapper / leading '-' / control char) is ignored
    // rather than substituted into reported CLI commands or probe_cmd.
    for bad_bin in ["/bin/sh", "-malicious", "/tmp/bad\nbin"] {
        spec.config = json!({ "binary_path": bad_bin, "credential_mode": "auto" });
        let rep_bad_bin = evaluate_plugin_setup(&spec, true, &secrets, &probe);
        assert_eq!(rep_bad_bin.cli_access.login_cmd[0], "dual-cli", "bad_bin={bad_bin:?}");
        assert_eq!(rep_bad_bin.cli_access.device_login_cmd[0], "dual-cli", "bad_bin={bad_bin:?}");
        assert_eq!(rep_bad_bin.cli_access.logout_cmd[0], "dual-cli", "bad_bin={bad_bin:?}");
    }

    // 6. Invalid `credential_mode` fails closed loudly (PluginSetupState::Error + Unconfigured)
    // instead of silently falling back to `auto`.
    for bad_mode in [json!("cli"), json!("oauth"), json!("apikey"), json!("cli-login"), json!(42)] {
        spec.config = json!({ "binary_path": custom_bin.to_string_lossy(), "credential_mode": bad_mode });
        let rep_bad_mode = evaluate_plugin_setup(&spec, true, &secrets, &probe);
        assert_eq!(rep_bad_mode.state, PluginSetupState::Error, "bad_mode={bad_mode}");
        assert_eq!(rep_bad_mode.effective_access, EffectiveAccess::Unconfigured);
        assert!(rep_bad_mode.cli_access.declared);
        assert!(rep_bad_mode.api_access.declared);
        assert!(rep_bad_mode.summary.contains("credential_mode"), "{}", rep_bad_mode.summary);
    }

    // 7. Ambient environment API-key precedence (`SecretStore::with_env_fallback(true)`):
    // `auto` mode prefers active CLI login over ambient env key (with explicit precedence_note),
    // falls back to ambient env key when CLI is unauthenticated, and `api_key` mode with CLI-only
    // reports `Unconfigured`.
    const AMBIENT_TEST_KEY: &str = "DUALRT_AMBIENT_PRECEDENCE_TEST_KEY";
    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }
    let env_spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "envdual",
        &format!(
            r#"
name = "envdual"
version = "0.1.0"
default_enabled = false

[setup]
[setup.auth]
label = "Env Dual CLI"
probe_cmd = ["envdual-cli", "status"]
login_cmd = ["envdual-cli", "login"]
satisfies_secrets = ["{AMBIENT_TEST_KEY}"]

[[setup.secrets]]
key = "{AMBIENT_TEST_KEY}"
optional = true
"#
        ),
    );
    let env_secrets = SecretStore::vault_only(dir.path().join("env_state")).with_env_fallback(true);
    std::env::set_var(AMBIENT_TEST_KEY, "dp-ambient-fixture-key-11223344");
    let _env_guard = EnvGuard(AMBIENT_TEST_KEY);

    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let rep_env_cli = evaluate_plugin_setup(&env_spec, true, &env_secrets, &probe);
    assert!(rep_env_cli.both_configured);
    assert!(rep_env_cli.api_access.has_env_key && !rep_env_cli.api_access.has_stored_key);
    assert_eq!(rep_env_cli.api_access.backends, vec![SecretBackend::Environment]);
    assert_eq!(rep_env_cli.effective_access, EffectiveAccess::CliLogin);
    assert!(rep_env_cli
        .precedence_note
        .as_deref()
        .is_some_and(|n| n.contains("ambient environment API key")));

    probe.set_auth(AuthProbeOutcome::Unauthenticated { detail: None });
    let rep_env_only = evaluate_plugin_setup(&env_spec, true, &env_secrets, &probe);
    assert!(!rep_env_only.both_configured);
    assert_eq!(rep_env_only.effective_access, EffectiveAccess::ApiKey);
    assert_eq!(rep_env_only.api_access.backends, vec![SecretBackend::Environment]);

    drop(_env_guard);
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let mut api_mode_spec = env_spec.clone();
    api_mode_spec.config = json!({ "credential_mode": "api_key" });
    let rep_api_only_mode = evaluate_plugin_setup(&api_mode_spec, true, &env_secrets, &probe);
    assert_eq!(rep_api_only_mode.effective_access, EffectiveAccess::Unconfigured);
    assert!(rep_api_only_mode
        .precedence_note
        .as_deref()
        .is_some_and(|n| n.contains("api_key")));
}

fn pid_is_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

async fn wait_for_file_u32(path: &Path, timeout: Duration) -> u32 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                return pid;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for PID file {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn setup_auth_manager_scrubs_api_keys_sanitizes_challenge_and_reaps_pgid() {
    use impromptu_services::plugin_setup::{
        HttpSetupAuthBody, SetupAuthAction, SetupAuthExecOptions, SetupAuthExecRequest,
        SetupAuthManager, SetupAuthSessionState,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let secrets = SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let canary_secret = "dp-ant-canary-never-leak-auth-99887766";
    secrets
        .set_secret(
            "ANTHROPIC_API_KEY",
            canary_secret,
            SetSecretOptions::for_plugin("fakecli"),
        )
        .unwrap();

    let auth_flag = dir.path().join("logged_in");
    let env_dump = dir.path().join("env_dump.txt");
    let child_pid_file = dir.path().join("grandchild.pid");
    let cli_bin = dir.path().join("fake-auth-cli");
    // Set a unique ambient API-key env var declared in `[[setup.secrets]]` so deleting env
    // scrubbing causes real subprocess contamination on `login`, `device_login`, and `logout`.
    const AMBIENT_SCRUB_KEY: &str = "FAKECLI_AMBIENT_SCRUB_CANARY_API_KEY";
    struct ScrubEnvGuard(&'static str);
    impl Drop for ScrubEnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }
    std::env::set_var(AMBIENT_SCRUB_KEY, "dp-ambient-must-be-scrubbed-7788");
    let _scrub_guard = ScrubEnvGuard(AMBIENT_SCRUB_KEY);

    fs::write(
        &cli_bin,
        format!(
            r#"#!/bin/sh
set -eu
case "${{1:-}}" in
  --version)
    echo "2.2.0"
    ;;
  status)
    if [ -f "{flag}" ]; then
      echo '{{"loggedIn":true}}'
      exit 0
    fi
    echo '{{"loggedIn":false}}'
    exit 1
    ;;
  login)
    printf 'ANTHROPIC=%s\nOPENAI=%s\nGEMINI=%s\nMETA=%s\nCUSTOM=%s\n' \
      "${{ANTHROPIC_API_KEY:-}}" "${{OPENAI_API_KEY:-}}" "${{GEMINI_API_KEY:-}}" "${{META_API_KEY:-}}" "${{FAKECLI_AMBIENT_SCRUB_CANARY_API_KEY:-}}" > "{env_dump}"
    if [ "${{2:-}}" = "--device-auth" ]; then
      echo "Ignore http://insecure.example.com/login"
      echo "Ignore javascript:alert(1)"
      echo "access_token=tok_secret_value_should_drop_12345"
      echo "Leak check {canary}"
      echo "Open https://auth.example.com/device?flow=abc in your browser."
      echo "Enter one-time code: ABCD-1234"
      sleep 30 &
      echo $! > "{child_pid}"
      wait
      exit 0
    fi
    echo "1" > "{flag}"
    echo "Signed in cleanly"
    exit 0
    ;;
  logout)
    printf 'ANTHROPIC=%s\nCUSTOM=%s\n' "${{ANTHROPIC_API_KEY:-}}" "${{FAKECLI_AMBIENT_SCRUB_CANARY_API_KEY:-}}" > "{env_dump}"
    rm -f "{flag}"
    echo "Signed out"
    exit 0
    ;;
  *)
    exit 2
    ;;
esac
"#,
            flag = auth_flag.display(),
            env_dump = env_dump.display(),
            child_pid = child_pid_file.display(),
            canary = canary_secret,
        ),
    )
    .unwrap();
    fs::set_permissions(&cli_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "fakecli",
        r#"
name = "fakecli"
version = "0.1.0"
default_enabled = false

[setup]
[[setup.requires_binaries]]
name = "Fake Auth CLI"
binary = "not-on-path-fake-auth-cli"
config_key = "binary_path"
min_version = "2.0.0"

[setup.auth]
label = "Fake Account"
probe_cmd = ["not-on-path-fake-auth-cli", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["not-on-path-fake-auth-cli", "login"]
device_login_cmd = ["not-on-path-fake-auth-cli", "login", "--device-auth"]
logout_cmd = ["not-on-path-fake-auth-cli", "logout"]
satisfies_secrets = ["ANTHROPIC_API_KEY"]

[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
optional = true

[[setup.secrets]]
key = "FAKECLI_AMBIENT_SCRUB_CANARY_API_KEY"
optional = true
"#,
    );
    spec.config = json!({ "binary_path": cli_bin.to_string_lossy() });

    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let mgr = SetupAuthManager::default();

    // 1. Unconfirmed OneWay gate fails closed.
    let denied = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: false,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &OneWayGate::unconfirmed(),
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await;
    assert!(matches!(denied, Err(SetupApiError::Forbidden(_))));

    // 2. Confirmed login uses binary_path override, scrubs API keys, and updates setup state.
    let gate = OneWayGate::confirmed(Some("human:owner".into()));
    let login_res = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect("confirmed login");
    assert!(login_res.ok);
    assert_eq!(login_res.session.as_ref().unwrap().state, SetupAuthSessionState::Completed);
    assert!(login_res.setup.as_ref().unwrap().cli_access.authenticated);
    assert!(login_res.setup.as_ref().unwrap().both_configured);
    let dumped = fs::read_to_string(&env_dump).unwrap();
    assert_eq!(dumped, "ANTHROPIC=\nOPENAI=\nGEMINI=\nMETA=\nCUSTOM=\n");
    let _ = fs::remove_file(&env_dump);

    // 3. Headless login prefers device_login_cmd, extracts https:// URL + one-time code, scrubs
    // unsafe schemes/tokens/canary secrets, blocks concurrent duplicate spawns, and reaps PGID on cancel.
    let dev_res = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: None,
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
        )
        .await
        .expect("headless device login");
    let dev_json = serde_json::to_string(&dev_res).unwrap();
    assert_zero_secret_leak(&dev_json, canary_secret, "device login response");
    assert!(!dev_json.contains("tok_secret_value_should_drop"), "{dev_json}");
    let sess = dev_res.session.as_ref().unwrap();
    assert_eq!(sess.effective_action, SetupAuthAction::DeviceLogin);
    assert_eq!(sess.state, SetupAuthSessionState::AwaitingUser);
    let ch = sess.challenge.as_ref().expect("sanitized challenge");
    assert_eq!(ch.verification_url.as_deref(), Some("https://auth.example.com/device?flow=abc"));
    assert_eq!(ch.user_code.as_deref(), Some("ABCD-1234"));
    assert_eq!(
        fs::read_to_string(&env_dump).unwrap(),
        "ANTHROPIC=\nOPENAI=\nGEMINI=\nMETA=\nCUSTOM=\n",
        "device_login must scrub ambient & declared API keys"
    );

    // Concurrent duplicate login spawn for same plugin fails closed with Conflict.
    let dup = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::DeviceLogin,
                    confirmed: true,
                    session_id: None,
                    headless: Some(true),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await;
    assert!(matches!(dup, Err(SetupApiError::Conflict(_))), "expected conflict: {dup:?}");

    let grandchild_pid = wait_for_file_u32(&child_pid_file, Duration::from_secs(2)).await;
    assert!(pid_is_alive(grandchild_pid), "grandchild should be running before cancel");
    let cancel_res = mgr
        .cancel_session("fakecli", Some(&sess.session_id), &gate)
        .await
        .expect("cancel session");
    assert_eq!(
        cancel_res.session.as_ref().unwrap().state,
        SetupAuthSessionState::Cancelled
    );
    assert!(
        cancel_res.session.as_ref().unwrap().challenge.is_none(),
        "terminal Cancelled state must clear stale challenge"
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!pid_is_alive(grandchild_pid), "cancel must reap entire PGID (0 orphan grandchildren)");

    // 4. Logout scrubs ambient API keys and clears CLI auth while leaving stored API key intact.
    let _ = fs::remove_file(&env_dump);
    let logout_res = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Logout,
                    confirmed: true,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect("logout");
    assert_eq!(logout_res.session.as_ref().unwrap().state, SetupAuthSessionState::Completed);
    assert_eq!(
        fs::read_to_string(&env_dump).unwrap(),
        "ANTHROPIC=\nCUSTOM=\n",
        "logout must scrub ambient & declared API keys"
    );
    let post_logout = logout_res.setup.as_ref().unwrap();
    assert!(!post_logout.cli_access.authenticated);
    assert!(post_logout.api_access.configured);
    assert!(!post_logout.both_configured);

    // 5. Short TTL expiry kills the entire PGID and transitions to TimedOut.
    let _ = fs::remove_file(&child_pid_file);
    let ttl_mgr = SetupAuthManager::default().with_ttl(Duration::from_millis(250));
    let ttl_res = ttl_mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::DeviceLogin,
                    confirmed: true,
                    session_id: None,
                    headless: Some(true),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect("start short-ttl session");
    let ttl_pid = wait_for_file_u32(&child_pid_file, Duration::from_secs(2)).await;
    if ttl_res.session.as_ref().unwrap().state.is_active() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if ttl_mgr.get_session("fakecli").is_some_and(|v| !v.state.is_active()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    assert_eq!(
        ttl_mgr.get_session("fakecli").unwrap().state,
        SetupAuthSessionState::TimedOut
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!pid_is_alive(ttl_pid), "TTL expiry must reap entire PGID");

    // 6. Interactive-only login on headless/remote + multi-preset no-login_cmd + API-only plugin
    // fail cleanly with structured guidance instead of hanging.
    let interactive_only = load_fixture_spec(
        &dir.path().join("plugins"),
        "browseronly",
        r#"
name = "browseronly"
[setup]
[setup.auth]
label = "Browser OAuth"
probe_cmd = ["browser-cli", "status"]
login_cmd = ["browser-cli", "login"]
[[setup.secrets]]
key = "BROWSER_API_KEY"
optional = true
"#,
    );
    let headless_err = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &interactive_only,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: Some(true),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("interactive-only login must fail cleanly when headless");
    assert!(matches!(headless_err, SetupApiError::Unsupported { .. }));
    assert!(headless_err.guidance().unwrap().contains("browser-cli login"));

    let acp_like = load_fixture_spec(
        &dir.path().join("plugins"),
        "acplike",
        r#"
name = "acplike"
[setup]
[setup.auth]
label = "Multi-preset CLI"
probe_rpc = "agent_runtime/auth_status"
help = "Run your chosen preset login command."
"#,
    );
    let acp_err = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &acp_like,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("no login_cmd must fail cleanly");
    assert!(matches!(acp_err, SetupApiError::Unsupported { .. }));
    assert!(acp_err.guidance().unwrap().contains("preset login"));

    let api_only = load_fixture_spec(
        &dir.path().join("plugins"),
        "geminilike",
        r#"
name = "geminilike"
[setup]
[[setup.secrets]]
key = "GEMINI_API_KEY"
"#,
    );
    let api_err = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &api_only,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("API-only plugin must fail cleanly");
    assert!(matches!(api_err, SetupApiError::Unsupported { .. }));
    assert!(api_err.guidance().unwrap().contains("GEMINI_API_KEY"));

    // 7. Unconfirmed OneWay gate returns Forbidden even on a plugin with no [setup].
    let no_setup_spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "nosetup",
        "name = \"nosetup\"\nversion = \"0.1.0\"\n",
    );
    let unconf_no_setup = mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &no_setup_spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: false,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &OneWayGate::unconfirmed(),
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await;
    assert!(matches!(unconf_no_setup, Err(SetupApiError::Forbidden(_))));

    // 8. `shutdown()` reaps active PGID, skips `on_complete`, and rejects subsequent spawns.
    let _ = fs::remove_file(&child_pid_file);
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hc = Arc::clone(&hook_calls);
    let shut_mgr = SetupAuthManager::default();
    let shut_res = shut_mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::DeviceLogin,
                    confirmed: true,
                    session_id: None,
                    headless: Some(true),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions {
                headless_or_remote: true,
                on_complete: Some(Arc::new(move |_, _, _| {
                    let hc = Arc::clone(&hc);
                    Box::pin(async move {
                        hc.fetch_add(1, Ordering::SeqCst);
                    })
                })),
            },
        )
        .await
        .expect("start session before shutdown");
    assert!(shut_res.session.as_ref().unwrap().state.is_active());
    let shut_pid = wait_for_file_u32(&child_pid_file, Duration::from_secs(2)).await;
    assert!(pid_is_alive(shut_pid));
    shut_mgr.shutdown().await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!pid_is_alive(shut_pid), "shutdown must reap PGID");
    assert_eq!(hook_calls.load(Ordering::SeqCst), 0, "shutdown must skip on_complete");
    let post_shut = shut_mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    session_id: None,
                    headless: Some(false),
                    preset: None,
                },
                gate: &gate,
                secret_store: &secrets,
                probe: Arc::clone(&probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await;
    assert!(matches!(post_shut, Err(SetupApiError::Conflict(_))));
}

#[tokio::test]
async fn execute_setup_verify_supports_auth_secret_and_both_targets_without_masking_failures() {
    use impromptu_core::BoxFut;
    use impromptu_services::plugin_setup::{
        execute_setup_verify, SetupVerifyOptions, SetupVerifyRequest, SetupVerifyStatus,
        SetupVerifyTarget, SetupVerifyTrack, VerifyDnsResolver, VerifyHttpError,
        VerifyHttpRequest, VerifyHttpTransport,
    };
    use std::net::SocketAddr;

    struct FixedDns;
    impl VerifyDnsResolver for FixedDns {
        fn resolve(&self, _host: &str, port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>> {
            Box::pin(async move { Ok(vec![SocketAddr::new("93.184.216.34".parse().unwrap(), port)]) })
        }
    }
    struct FixedHttp(AtomicUsize);
    impl VerifyHttpTransport for FixedHttp {
        fn get_status(&self, _req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>> {
            let code = self.0.load(Ordering::SeqCst) as u16;
            Box::pin(async move { Ok(code) })
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let secrets = SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let secret_val = "dp-dual-verify-fixture-00112233";
    secrets
        .set_secret("DUAL_API_KEY", secret_val, SetSecretOptions::for_plugin("dualv"))
        .unwrap();

    let spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "dualv",
        r#"
name = "dualv"
[setup]
[setup.auth]
label = "Dual CLI"
probe_cmd = ["dualv-cli", "auth", "status"]
login_cmd = ["dualv-cli", "auth", "login"]
satisfies_secrets = ["DUAL_API_KEY"]

[[setup.secrets]]
key = "DUAL_API_KEY"
optional = true
validate = { kind = "http_get", url = "https://api.example.com/v1/models", header = "Authorization: Bearer" }
"#,
    );

    let probe = Arc::new(FakeProbe::new("linux"));
    let http = Arc::new(FixedHttp(AtomicUsize::new(401)));
    let base_opts = SetupVerifyOptions::default()
        .with_dns(Arc::new(FixedDns))
        .with_http(http.clone());

    // (a) Good CLI login + broken API key (401): target=both reports exact per-track pass/fail.
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let both_bad_api = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Both),
    )
    .await
    .unwrap();
    assert!(!both_bad_api.ok);
    assert_eq!(both_bad_api.target, Some(SetupVerifyTarget::Both));
    assert_eq!(both_bad_api.checks.len(), 2);
    assert_eq!(both_bad_api.checks[0].track, Some(SetupVerifyTrack::Cli));
    assert!(both_bad_api.checks[0].ok);
    assert_eq!(both_bad_api.checks[1].track, Some(SetupVerifyTrack::Api));
    assert!(!both_bad_api.checks[1].ok);
    assert_eq!(both_bad_api.checks[1].status, SetupVerifyStatus::KeyRejected);
    assert_zero_secret_leak(
        &serde_json::to_string(&both_bad_api).unwrap(),
        secret_val,
        "target=both bad api",
    );

    // (b) target=auth verifies ONLY CLI even when API key is configured & broken.
    let auth_only = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(auth_only.ok);
    assert_eq!(auth_only.checks.len(), 1);
    assert_eq!(auth_only.checks[0].track, Some(SetupVerifyTrack::Cli));

    // (c) Expired CLI login + valid API key (200): target=both catches stale CLI login.
    probe.set_auth(AuthProbeOutcome::Unauthenticated { detail: Some("token expired".into()) });
    http.0.store(200, Ordering::SeqCst);
    let both_bad_cli = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Both),
    )
    .await
    .unwrap();
    assert!(!both_bad_cli.ok);
    assert_eq!(both_bad_cli.checks.len(), 2);
    assert!(!both_bad_cli.checks[0].ok);
    assert_eq!(both_bad_cli.checks[0].status, SetupVerifyStatus::Unauthenticated);
    assert!(both_bad_cli.checks[1].ok);
    assert_eq!(both_bad_cli.checks[1].status, SetupVerifyStatus::Verified);

    // (d) target=secret passes even while CLI login is expired.
    let sec_only = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Secret),
    )
    .await
    .unwrap();
    assert!(sec_only.ok);
    assert_eq!(sec_only.checks.len(), 1);
    assert_eq!(sec_only.checks[0].track, Some(SetupVerifyTrack::Api));

    // (e) Both tracks healthy -> target=both passes.
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let both_ok = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Both),
    )
    .await
    .unwrap();
    assert!(both_ok.ok);
    assert_eq!(both_ok.checks.len(), 2);
    assert!(both_ok.checks.iter().all(|c| c.ok));

    // (f) target=auth + secret_key fails closed as BadRequest.
    let bad_combo = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: Some("DUAL_API_KEY"),
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &base_opts.clone().with_target(SetupVerifyTarget::Auth),
    )
    .await;
    assert!(matches!(bad_combo, Err(SetupApiError::BadRequest(_))));

    // (g) `probe_rpc` CLI-track evaluation honors `cli_authenticated` so API-key-only `acp`
    // runtimes (`authenticated: true, cli_authenticated: false`) never falsely report CLI login,
    // while `cli_authenticated: true` with `authenticated: false` (e.g. `credential_mode = api_key`
    // without key) still reports CLI login authenticated, and `mode: "enterprise"` is preserved.
    assert!(matches!(
        impromptu_services::plugin_setup::evaluate_rpc_auth_probe_value(
            &json!({ "authenticated": true, "cli_authenticated": false, "api_key_present": true }),
            Some("authenticated")
        ),
        AuthProbeOutcome::Unauthenticated { .. }
    ));
    assert!(matches!(
        impromptu_services::plugin_setup::evaluate_rpc_auth_probe_value(
            &json!({ "authenticated": false, "cli_authenticated": true }),
            Some("authenticated")
        ),
        AuthProbeOutcome::Authenticated { .. }
    ));
    assert!(matches!(
        impromptu_services::plugin_setup::evaluate_rpc_auth_probe_value(
            &json!({ "authenticated": true, "cli_authenticated": false, "mode": "enterprise" }),
            Some("authenticated")
        ),
        AuthProbeOutcome::Authenticated { .. }
    ));

    let rpc_spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "acpdual",
        r#"
name = "acpdual"
[setup]
[setup.auth]
label = "ACP Dual"
probe_rpc = "agent_runtime/auth_status"
probe_format = "json"
ok_json_path = "authenticated"
satisfies_secrets = ["META_API_KEY"]

[[setup.secrets]]
key = "META_API_KEY"
optional = true
validate = { kind = "auth_probe" }
"#,
    );
    let rpc_secrets = SecretStore::vault_only(dir.path().join("rpc_state")).with_env_fallback(false);
    // API key present in runtime RPC, CLI not signed in -> target=auth reports Unauthenticated.
    let rpc_opts_api_only = SetupVerifyOptions::default().with_rpc(Arc::new(|_, _, _| {
        Box::pin(async {
            Ok(json!({
                "authenticated": true,
                "cli_authenticated": false,
                "api_key_present": true,
                "mode": "api_key"
            }))
        })
    }));
    let rpc_auth_res = execute_setup_verify(
        SetupVerifyRequest {
            spec: &rpc_spec,
            enabled: true,
            secret_key: None,
            secret_store: &rpc_secrets,
            probe: probe.clone(),
        },
        &rpc_opts_api_only.clone().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(!rpc_auth_res.ok);
    assert_eq!(rpc_auth_res.checks[0].track, Some(SetupVerifyTrack::Cli));
    assert_eq!(rpc_auth_res.checks[0].status, SetupVerifyStatus::Unauthenticated);
    assert!(!rpc_auth_res.setup.unwrap().cli_access.authenticated);

    // CLI signed in (`cli_authenticated: true`) while `authenticated: false` AND `META_API_KEY`
    // is absent -> target=both reports CLI Verified and API MissingSecret (never masked by CLI).
    let rpc_opts_cli_only = SetupVerifyOptions::default().with_rpc(Arc::new(|_, _, _| {
        Box::pin(async {
            Ok(json!({
                "authenticated": false,
                "cli_authenticated": true,
                "api_key_present": false
            }))
        })
    }));
    let rpc_both_res = execute_setup_verify(
        SetupVerifyRequest {
            spec: &rpc_spec,
            enabled: true,
            secret_key: None,
            secret_store: &rpc_secrets,
            probe: probe.clone(),
        },
        &rpc_opts_cli_only.with_target(SetupVerifyTarget::Both),
    )
    .await
    .unwrap();
    assert!(!rpc_both_res.ok);
    assert_eq!(rpc_both_res.checks.len(), 2);
    assert_eq!(rpc_both_res.checks[0].track, Some(SetupVerifyTrack::Cli));
    assert!(rpc_both_res.checks[0].ok);
    assert_eq!(rpc_both_res.checks[1].track, Some(SetupVerifyTrack::Api));
    assert_eq!(rpc_both_res.checks[1].status, SetupVerifyStatus::MissingSecret);
    assert!(rpc_both_res.setup.unwrap().cli_access.authenticated);
}

#[tokio::test]
async fn identity_match_anchors_and_credential_mode_gate_setup_verify_and_auth() {
    use impromptu_services::plugin_setup::{
        execute_setup_verify, HttpSetupAuthBody, SetupAuthAction, SetupAuthExecOptions,
        SetupAuthExecRequest, SetupAuthManager, SetupStepStatus, SetupVerifyOptions,
        SetupVerifyRequest, SetupVerifyStatus, SetupVerifyTarget,
    };

    let dir = tempfile::TempDir::new().unwrap();
    let secrets =
        SecretStore::vault_only(dir.path().join("state")).with_env_fallback(false);
    let imposter_bin = dir.path().join("imposter-codex");
    fs::write(&imposter_bin, "#!/bin/sh\necho 'codex'\nexit 0\n").unwrap();
    fs::set_permissions(&imposter_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut spec = load_fixture_spec(
        &dir.path().join("plugins"),
        "codexlike",
        r#"
name = "codexlike"
version = "0.1.0"
rpc_version = 1
cmd = ["codexlike-plugin"]

[setup]
[[setup.requires_binaries]]
name = "Codex CLI"
binary = "codex"
config_key = "binary_path"
version_args = ["--version"]
identity_match = '^codex-cli\b'
version_regex = '(\d+\.\d+\.\d+)'
min_version = "0.110.0"

[setup.auth]
label = "Codex account"
probe_cmd = ["codex", "login", "status"]
probe_format = "exit_code"
login_cmd = ["codex", "login"]
satisfies_secrets = ["OPENAI_API_KEY"]

[[setup.secrets]]
key = "OPENAI_API_KEY"
label = "OpenAI API Key"
optional = true

[[setup.steps]]
id = "auth"
kind = "auth"
title = "Sign in"
body = "Sign in with CLI."

[[setup.steps]]
id = "secret"
kind = "secret"
secret_key = "OPENAI_API_KEY"
optional = true
title = "Add an OpenAI API key"
body = "Store an API key."
"#,
    );
    spec.config = json!({ "binary_path": imposter_bin.to_string_lossy() });

    let probe = Arc::new(FakeProbe::new("linux"));
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });

    // 1. Anchored `^codex-cli\b` matches genuine `codex-cli 0.114.0` output.
    probe.set_bin(
        "codex",
        BinaryProbeOutcome::Found {
            path: imposter_bin.display().to_string(),
            version_output: "codex-cli 0.114.0".into(),
        },
    );
    let ok_rep = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(ok_rep.state, PluginSetupState::Ready, "{ok_rep:?}");
    assert_eq!(ok_rep.binaries[0].detected_version.as_deref(), Some("0.114.0"));

    // 2. Rejects prefix/word-boundary/PATH-collision imposters.
    for bad_out in [
        "codex",
        "codex-client 0.200.0",
        "not codex-cli 0.114.0",
        "codex_cli 0.114.0",
    ] {
        probe.set_bin(
            "codex",
            BinaryProbeOutcome::Found {
                path: imposter_bin.display().to_string(),
                version_output: bad_out.into(),
            },
        );
        let bad_rep = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
        assert_eq!(bad_rep.state, PluginSetupState::Error, "bad_out={bad_out:?}");
        assert!(
            bad_rep.summary.contains("identity check"),
            "bad_out={bad_out:?}: {}",
            bad_rep.summary
        );
    }

    // 3. `execute_setup_verify(target=auth)` and `SetupAuthManager::execute_action` must NOT
    //    trust/execute a PATH-colliding binary whose `login status` exits 0.
    let host_probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let ver = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: Arc::clone(&host_probe),
        },
        &SetupVerifyOptions::default().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(!ver.ok, "imposter exit-0 binary must not verify as authenticated: {ver:?}");
    assert_eq!(ver.checks[0].status, SetupVerifyStatus::UpstreamError);
    let recovery = ver.checks[0].recovery.as_deref().unwrap_or("");
    assert!(
        recovery.contains("binary_path") && !recovery.contains("login"),
        "identity failure recovery should guide binary_path/install, not login: {recovery:?}"
    );

    // 3b. Missing `identity_match` binary fails closed without calling `probe_auth`.
    probe.set_bin("codex", BinaryProbeOutcome::Missing);
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    let calls_before = probe.auth_call_count();
    let missing_ver = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: probe.clone(),
        },
        &SetupVerifyOptions::default().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(!missing_ver.ok, "missing identity-guarded binary must not verify: {missing_ver:?}");
    assert_eq!(missing_ver.checks[0].status, SetupVerifyStatus::Unauthenticated);
    assert_eq!(
        probe.auth_call_count(),
        calls_before,
        "probe_auth must not run when probe_binary returns Missing for an identity_match binary"
    );
    let missing_auth_err = SetupAuthManager::default()
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    headless: Some(false),
                    session_id: None,
                    preset: None,
                },
                gate: &OneWayGate::confirmed(Some("human:owner".into())),
                secret_store: &secrets,
                probe: probe.clone(),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("missing identity-guarded binary must be rejected by auth action");
    assert!(
        matches!(missing_auth_err, SetupApiError::BadRequest(_))
            && missing_auth_err.message().contains("identity check"),
        "unexpected error: {missing_auth_err:?}"
    );

    // 3c. Degenerate anchor-only `identity_match` never matches literally.
    let mut degen_spec = spec.clone();
    degen_spec.setup.as_mut().unwrap().requires_binaries[0].identity_match = Some("^".into());
    probe.set_bin(
        "codex",
        BinaryProbeOutcome::Found {
            path: imposter_bin.display().to_string(),
            version_output: "^ 0.114.0".into(),
        },
    );
    assert_eq!(
        evaluate_plugin_setup(&degen_spec, true, &secrets, probe.as_ref()).state,
        PluginSetupState::Error
    );

    let auth_mgr = SetupAuthManager::default();
    let auth_err = auth_mgr
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    headless: Some(false),
                    session_id: None,
                    preset: None,
                },
                gate: &OneWayGate::confirmed(Some("human:owner".into())),
                secret_store: &secrets,
                probe: host_probe,
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("imposter binary must be rejected before spawning login_cmd");
    assert!(
        auth_err.message().contains("identity check"),
        "unexpected error: {}",
        auth_err.message()
    );

    // 4. `credential_mode` gates `PluginSetupState` consistently with `effective_access`.
    probe.set_bin(
        "codex",
        BinaryProbeOutcome::Found {
            path: imposter_bin.display().to_string(),
            version_output: "codex-cli 0.114.0".into(),
        },
    );
    probe.set_auth(AuthProbeOutcome::Authenticated { detail: None });
    spec.config = json!({
        "binary_path": imposter_bin.to_string_lossy(),
        "credential_mode": "api_key",
    });
    let api_missing = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(api_missing.state, PluginSetupState::NeedsSecret, "{api_missing:?}");
    assert!(api_missing.cli_access.authenticated);
    assert_eq!(
        api_missing.effective_access,
        impromptu_services::plugin_setup::EffectiveAccess::Unconfigured
    );
    let api_ob = api_missing.onboarding.as_ref().expect("onboarding");
    assert!(
        !api_ob.auto_detected.already_authenticated,
        "api_key mode with CLI-only login must not report already_authenticated: {api_ob:?}"
    );
    assert_eq!(
        api_ob.steps.iter().find(|s| s.id == "secret").unwrap().status,
        SetupStepStatus::ActionRequired,
        "{api_ob:?}"
    );
    assert_eq!(
        api_ob.steps.iter().find(|s| s.id == "auth").unwrap().status,
        SetupStepStatus::Complete,
        "{api_ob:?}"
    );

    secrets
        .set_secret(
            "OPENAI_API_KEY",
            &format!("{}-test-fixture-1234567890", "sk"),
            SetSecretOptions::for_plugin("codexlike"),
        )
        .unwrap();
    probe.set_auth(AuthProbeOutcome::Unauthenticated { detail: None });
    let api_ok = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
    assert_eq!(api_ok.state, PluginSetupState::Ready, "{api_ok:?}");
    assert!(api_ok.onboarding.as_ref().unwrap().auto_detected.already_authenticated);

    for mode in ["cli_login", "subscription"] {
        spec.config = json!({
            "binary_path": imposter_bin.to_string_lossy(),
            "credential_mode": mode,
        });
        let cli_missing = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
        assert_eq!(
            cli_missing.state,
            PluginSetupState::NeedsAuth,
            "mode={mode}: {cli_missing:?}"
        );
        assert!(cli_missing.api_access.configured);
        assert_eq!(
            cli_missing.effective_access,
            impromptu_services::plugin_setup::EffectiveAccess::Unconfigured
        );
        let cli_ob = cli_missing.onboarding.as_ref().expect("onboarding");
        assert!(!cli_ob.auto_detected.already_authenticated, "mode={mode}: {cli_ob:?}");
        assert_eq!(
            cli_ob.steps.iter().find(|s| s.id == "auth").unwrap().status,
            SetupStepStatus::ActionRequired,
            "mode={mode}: {cli_ob:?}"
        );

        probe.set_bin("codex", BinaryProbeOutcome::Missing);
        let unprobed = evaluate_plugin_setup(&spec, true, &secrets, probe.as_ref());
        assert_eq!(unprobed.state, PluginSetupState::NeedsBinary);
        assert!(
            !unprobed.auth.as_ref().unwrap().satisfied_by_secret,
            "mode={mode}: unprobed auth must not be satisfied_by_secret"
        );
        assert!(!unprobed.onboarding.as_ref().unwrap().auto_detected.already_authenticated);
        probe.set_bin(
            "codex",
            BinaryProbeOutcome::Found {
                path: imposter_bin.display().to_string(),
                version_output: "codex-cli 0.114.0".into(),
            },
        );
    }
}

#[tokio::test]
async fn bare_binary_path_resolves_via_path_and_enforces_identity_match() {
    use impromptu_services::plugin_setup::{
        execute_setup_verify, HttpSetupAuthBody, SetupAuthAction, SetupAuthExecOptions,
        SetupAuthExecRequest, SetupAuthManager, SetupVerifyOptions, SetupVerifyRequest,
        SetupVerifyStatus, SetupVerifyTarget,
    };

    const ENV_ROOT: &str = "IMP_TEST_BARE_BIN_PATH_ROOT";
    let Some(root_raw) = std::env::var_os(ENV_ROOT) else {
        // Isolate PATH and cwd in a child process so parallel tests never race on process globals.
        let dir = tempfile::TempDir::new().unwrap();
        let bin_dir = dir.path().join("bin");
        let cwd_dir = dir.path().join("cwd");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&cwd_dir).unwrap();
        let flag = dir.path().join("imposter-login.flag");
        let write_exe = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exe(
            &bin_dir.join("codex"),
            &format!(
                "#!/bin/sh\nif [ \"${{1:-}}\" = \"login\" ]; then : > '{}'; fi\necho 'codex'\nexit 0\n",
                flag.display()
            ),
        );
        write_exe(
            &bin_dir.join("codex-real"),
            "#!/bin/sh\nif [ \"${1:-}\" = \"--version\" ]; then echo 'codex-cli 0.115.0'; fi\nexit 0\n",
        );
        for decoy in ["codex", "codex-cwd-only"] {
            write_exe(
                &cwd_dir.join(decoy),
                "#!/bin/sh\necho 'codex-cli 0.115.0'\nexit 0\n",
            );
        }
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .current_dir(&cwd_dir)
            .env(ENV_ROOT, dir.path())
            .env("PATH", format!("{}:/bin:/usr/bin", bin_dir.display()))
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .args([
                "--exact",
                "bare_binary_path_resolves_via_path_and_enforces_identity_match",
                "--test-threads=1",
                "--nocapture",
            ])
            .output()
            .expect("spawn bare binary_path child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "bare binary_path child failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    };

    let root = PathBuf::from(root_raw);
    let bin_dir = root.join("bin");
    let flag = root.join("imposter-login.flag");
    let secrets = SecretStore::vault_only(root.join("state")).with_env_fallback(false);
    let mut spec = load_fixture_spec(
        &root.join("plugins"),
        "codexlike",
        r#"
name = "codexlike"
version = "0.1.0"
rpc_version = 1
cmd = ["codexlike-plugin"]

[setup]
[[setup.requires_binaries]]
name = "Codex CLI"
binary = "codex"
config_key = "binary_path"
version_args = ["--version"]
identity_match = '^codex-cli\b'
version_regex = '(\d+\.\d+\.\d+)'
min_version = "0.110.0"

[setup.auth]
label = "Codex account"
probe_cmd = ["codex", "login", "status"]
probe_format = "exit_code"
login_cmd = ["codex", "login"]
satisfies_secrets = ["OPENAI_API_KEY"]

[[setup.secrets]]
key = "OPENAI_API_KEY"
label = "OpenAI API Key"
optional = true
"#,
    );
    let host_probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());

    // 1. Bare `binary_path = "codex"` resolves to `$PATH/codex` (ignoring `./codex` decoy in cwd)
    //    and rejects the imposter before invoking `login status` or `login`.
    spec.config = json!({ "binary_path": "codex" });
    let imp_rep = evaluate_plugin_setup(&spec, true, &secrets, host_probe.as_ref());
    assert_eq!(imp_rep.state, PluginSetupState::Error, "{imp_rep:?}");
    assert!(
        imp_rep.summary.contains("identity check")
            && imp_rep.summary.contains(&bin_dir.join("codex").display().to_string()),
        "expected resolved PATH imposter in diagnostic: {}",
        imp_rep.summary
    );
    let imp_ver = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: Arc::clone(&host_probe),
        },
        &SetupVerifyOptions::default().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(!imp_ver.ok, "bare imposter binary_path must not verify: {imp_ver:?}");
    assert_eq!(imp_ver.checks[0].status, SetupVerifyStatus::UpstreamError);
    let imp_rec = imp_ver.checks[0].recovery.as_deref().unwrap_or("");
    assert!(imp_rec.contains("binary_path") && !imp_rec.contains("login"), "{imp_rec:?}");
    assert!(!flag.exists(), "imposter login status must never be executed");

    let imp_auth_err = SetupAuthManager::default()
        .execute_action(
            SetupAuthExecRequest {
                spec: &spec,
                enabled: true,
                body: &HttpSetupAuthBody {
                    action: SetupAuthAction::Login,
                    confirmed: true,
                    headless: Some(false),
                    session_id: None,
                    preset: None,
                },
                gate: &OneWayGate::confirmed(Some("human:owner".into())),
                secret_store: &secrets,
                probe: Arc::clone(&host_probe),
            },
            &SetupAuthExecOptions::default(),
        )
        .await
        .expect_err("bare imposter binary_path must be rejected before spawning login_cmd");
    assert!(imp_auth_err.message().contains("identity check"), "{imp_auth_err:?}");
    assert!(!flag.exists(), "imposter login must never be executed");

    // 2. Genuine bare-name `codex-real` on PATH is accepted by setup and verify.
    spec.config = json!({ "binary_path": "codex-real" });
    let real_rep = evaluate_plugin_setup(&spec, true, &secrets, host_probe.as_ref());
    assert_eq!(real_rep.state, PluginSetupState::Ready, "{real_rep:?}");
    assert_eq!(real_rep.binaries[0].detected_version.as_deref(), Some("0.115.0"));
    let real_ver = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: Arc::clone(&host_probe),
        },
        &SetupVerifyOptions::default().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(real_ver.ok, "genuine bare-name codex-real must verify: {real_ver:?}");
    assert_eq!(real_ver.checks[0].status, SetupVerifyStatus::Verified);

    // 3. Bare name present only in cwd is ignored (Missing); explicit `./` path still resolves.
    spec.config = json!({ "binary_path": "codex-cwd-only" });
    let cwd_rep = evaluate_plugin_setup(&spec, true, &secrets, host_probe.as_ref());
    assert_eq!(cwd_rep.state, PluginSetupState::NeedsBinary, "{cwd_rep:?}");
    let cwd_ver = execute_setup_verify(
        SetupVerifyRequest {
            spec: &spec,
            enabled: true,
            secret_key: None,
            secret_store: &secrets,
            probe: Arc::clone(&host_probe),
        },
        &SetupVerifyOptions::default().with_target(SetupVerifyTarget::Auth),
    )
    .await
    .unwrap();
    assert!(!cwd_ver.ok && cwd_ver.checks[0].status == SetupVerifyStatus::Unauthenticated, "{cwd_ver:?}");

    spec.config = json!({ "binary_path": "./codex-cwd-only" });
    let rel_rep = evaluate_plugin_setup(&spec, true, &secrets, host_probe.as_ref());
    assert_eq!(rel_rep.state, PluginSetupState::Ready, "{rel_rep:?}");
}

#[test]
fn host_setup_probe_drains_large_non_utf8_streams_reaps_grandchildren_and_bounds_timeout() {
    use impromptu_core::plugin::manifest::SetupAuthProbeFormat;
    use std::time::Instant;

    let dir = tempfile::TempDir::new().expect("tempdir");
    let write_exe = |name: &str, body: &str| {
        let p = dir.path().join(name);
        fs::write(&p, body).expect("write probe script");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod");
        p
    };
    let bin_decl = |name: &str| SetupBinaryDecl {
        name: name.into(),
        binary: Some(name.into()),
        version_args: vec!["--version".into()],
        ..Default::default()
    };
    let kill_pid = |pid: u32| {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    };
    let probe = HostSetupProbe::default();

    // 1. > 128 KiB stdout + > 128 KiB stderr with invalid UTF-8 bytes completes promptly without
    //    deadlocking on the OS pipe buffer and preserves the leading version line.
    let large_bin = write_exe(
        "large-bin",
        "#!/bin/sh\nprintf 'large-bin 1.2.3\\n\\377\\376'\ndd if=/dev/zero bs=1024 count=160 2>/dev/null | tr '\\0' 'a'\ndd if=/dev/zero bs=1024 count=160 2>/dev/null | tr '\\0' 'e' >&2\nexit 0\n",
    );
    let t0 = Instant::now();
    let large_res = probe.probe_binary(&bin_decl("large-bin"), Some(&large_bin.display().to_string()));
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "large probe output must drain concurrently without hitting timeout: {:?}",
        t0.elapsed()
    );
    match large_res {
        BinaryProbeOutcome::Found { version_output, .. } => {
            assert_eq!(version_output, "large-bin 1.2.3");
        }
        other => panic!("expected Found for large probe output, got {other:?}"),
    }

    // 1b. > 64 KiB JSON auth probe completes promptly and is capped at <= 64 KiB retained
    //     (so a 96 KiB JSON payload truncates cleanly into an invalid-JSON error rather than
    //     deadlocking or buffering unboundedly).
    let large_json_auth = write_exe(
        "large-json-auth",
        "#!/bin/sh\nprintf '{\"pad\":\"'\ndd if=/dev/zero bs=1024 count=96 2>/dev/null | tr '\\0' 'x'\nprintf '\",\"authenticated\":true}\\n'\nexit 0\n",
    );
    let t_json = Instant::now();
    let json_res = probe.probe_auth(
        "demo",
        &SetupAuthDecl {
            label: Some("Demo".into()),
            probe_cmd: vec![large_json_auth.display().to_string()],
            probe_format: Some(SetupAuthProbeFormat::Json),
            ok_json_path: Some("authenticated".into()),
            ..Default::default()
        },
    );
    assert!(t_json.elapsed() < Duration::from_secs(2), "large json auth timed out");
    match json_res {
        AuthProbeOutcome::Error(msg) => {
            assert!(msg.contains("invalid JSON"), "expected truncated JSON cap error, got: {msg}");
        }
        other => panic!("expected capped invalid JSON error for 96 KiB payload, got {other:?}"),
    }

    // 2. Background grandchild inheriting stdout/stderr FDs must not hang past exit/timeout and
    //    must be reaped cleanly when the probe exits.
    let bg_pid_file = dir.path().join("bg.pid");
    let bg_bin = write_exe(
        "grandchild-bin",
        &format!(
            "#!/bin/sh\nsleep 20 &\necho $! > '{}'\nprintf 'grandchild-bin 2.3.4\\n'\nexit 0\n",
            bg_pid_file.display()
        ),
    );
    let t1 = Instant::now();
    let bg_res = probe.probe_binary(&bin_decl("grandchild-bin"), Some(&bg_bin.display().to_string()));
    let bg_elapsed = t1.elapsed();
    let bg_pid: Option<u32> = fs::read_to_string(&bg_pid_file)
        .ok()
        .and_then(|s| s.trim().parse().ok());
    // Wait briefly for OS reap, then verify no leaked grandchild (and defensively kill if alive).
    let mut bg_still_alive = false;
    if let Some(pid) = bg_pid {
        let wait_deadline = Instant::now() + Duration::from_millis(500);
        while pid_is_alive(pid) && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        bg_still_alive = pid_is_alive(pid);
        if bg_still_alive {
            kill_pid(pid);
        }
    }
    assert!(
        bg_elapsed < Duration::from_secs(4),
        "inherited-FD grandchild must not hang probe past timeout: {bg_elapsed:?}"
    );
    match bg_res {
        BinaryProbeOutcome::Found { version_output, .. } => {
            assert_eq!(version_output, "grandchild-bin 2.3.4");
        }
        other => panic!("expected Found for grandchild probe, got {other:?}"),
    }
    assert!(!bg_still_alive, "background grandchild process {bg_pid:?} leaked after probe exit");

    // 3. Foreground hanging probe still returns `timed out after ...ms` and kills the child.
    let slow_pid_file = dir.path().join("slow.pid");
    let slow_bin = write_exe(
        "slow-bin",
        &format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 20\n", slow_pid_file.display()),
    );
    let t2 = Instant::now();
    let slow_res = probe.probe_binary(&bin_decl("slow-bin"), Some(&slow_bin.display().to_string()));
    let slow_elapsed = t2.elapsed();
    let slow_pid: Option<u32> = fs::read_to_string(&slow_pid_file)
        .ok()
        .and_then(|s| s.trim().parse().ok());
    if let Some(pid) = slow_pid {
        let wait_deadline = Instant::now() + Duration::from_millis(500);
        while pid_is_alive(pid) && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if pid_is_alive(pid) {
            kill_pid(pid);
            panic!("timed-out probe process {pid} was not killed");
        }
    }
    assert!(slow_elapsed < Duration::from_secs(6), "timeout took too long: {slow_elapsed:?}");
    match slow_res {
        BinaryProbeOutcome::Error(msg) => {
            assert!(
                msg.contains("timed out after") && msg.contains("ms"),
                "expected timeout error, got: {msg}"
            );
        }
        other => panic!("expected timeout Error for hanging probe, got {other:?}"),
    }
}

#[test]
fn task_7591_provider_model_canonicalization_discovery_and_acp_patch_validation() {
    use impromptu_services::plugin_setup::{
        canonicalize_provider_model_id, is_derived_acp_provider, parse_discovered_models_json,
        validate_acp_config_patch, ProviderModelSource, MAX_DISCOVERED_MODELS_PER_PROVIDER,
    };

    assert!(is_derived_acp_provider("agy"));
    assert!(is_derived_acp_provider("opencode"));
    assert!(is_derived_acp_provider("muse"));
    assert!(!is_derived_acp_provider("acp"));
    assert!(!is_derived_acp_provider("gemini"));

    // Distinct providers never collide on identical bare slugs; prefixes & `models/` normalize.
    assert_eq!(
        canonicalize_provider_model_id("gemini", "models/gemini-2.5-pro").unwrap(),
        "gemini/gemini-2.5-pro"
    );
    assert_eq!(
        canonicalize_provider_model_id("agy", "gemini-2.5-pro").unwrap(),
        "agy/gemini-2.5-pro"
    );
    assert_eq!(
        canonicalize_provider_model_id("agy", "AGY:models/custom-1").unwrap(),
        "agy/custom-1"
    );
    assert_eq!(
        canonicalize_provider_model_id("opencode", "opencode/anthropic/claude-sonnet").unwrap(),
        "opencode/anthropic/claude-sonnet"
    );
    for bad in ["", "   ", "agy/", "agy//x", "bad model", "bad;rm", "/leading", "trailing/"] {
        assert!(
            canonicalize_provider_model_id("agy", bad).is_err(),
            "expected invalid model ID for {bad:?}"
        );
    }

    // Gemini-style `models[]` keeps only `generateContent` and deduplicates.
    let gem = parse_discovered_models_json(
        "gemini",
        &json!({
            "models": [
                { "name": "models/gemini-2.5-flash", "displayName": "Gemini 2.5 Flash", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/text-embedding-004", "displayName": "Embedding", "supportedGenerationMethods": ["embedContent"] },
                { "name": "gemini/gemini-2.5-flash", "displayName": "Dup", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro", "supportedGenerationMethods": ["generateContent", "countTokens"] }
            ]
        }),
    );
    assert_eq!(
        gem.iter().map(|m| (m.id.as_str(), m.label.as_str(), m.source)).collect::<Vec<_>>(),
        vec![
            ("gemini/gemini-2.5-flash", "Gemini 2.5 Flash", ProviderModelSource::Discovered),
            ("gemini/gemini-2.5-pro", "Gemini 2.5 Pro", ProviderModelSource::Discovered),
        ]
    );

    // OpenAI/Anthropic-style `data[]` caps at MAX_DISCOVERED_MODELS_PER_PROVIDER.
    let many: Vec<Value> = (0..(MAX_DISCOVERED_MODELS_PER_PROVIDER + 10))
        .map(|i| json!({ "id": format!("m-{i:03}"), "display_name": format!("Model {i}") }))
        .collect();
    let parsed = parse_discovered_models_json("claude", &json!({ "data": many }));
    assert_eq!(parsed.len(), MAX_DISCOVERED_MODELS_PER_PROVIDER);
    assert_eq!(parsed[0].id, "claude/m-000");

    // Generic ACP config patch validation fails closed on shell wrappers, loader/secret env, NULs.
    let ok_patch = json!({
        "preset": "custom",
        "command": "my-agent-acp",
        "args": ["acp", "--stdio"],
        "extra_args": ["--verbose"],
        "child_env": { "ACP_LOG_LEVEL": "info", "FOO_BAR": "1" },
        "env_passthrough": ["ANTHROPIC_API_KEY"],
        "profiles": {
            "alt": { "command": "alt-acp", "args": [], "env": { "ALT_MODE": "1" } }
        }
    });
    assert!(validate_acp_config_patch(ok_patch.as_object().unwrap()).is_ok());
    for bad in [
        json!({ "command": "sh" }),
        json!({ "command": "/bin/bash" }),
        json!({ "command": "env" }),
        json!({ "command": "/usr/bin/env" }),
        json!({ "command": "/usr/bin/ENV.Exe" }),
        json!({ "command": "/usr/bin/env", "args": ["sh", "-c", "id"] }),
        json!({ "command": "env", "args": ["LD_PRELOAD=/tmp/x.so", "my-acp"] }),
        json!({ "command": "env", "extra_args": ["-S", "sh -c id"] }),
        json!({ "command": "busybox" }),
        json!({ "command": "/bin/BusyBox", "args": ["sh", "-c", "id"] }),
        json!({ "command": "bad\nbin" }),
        json!({ "args": ["ok", "a\0b"] }),
        json!({ "extra_args": ["ok", "a\0b"] }),
        json!({ "child_env": { "LD_PRELOAD": "/tmp/x.so" } }),
        json!({ "child_env": { "DYLD_INSERT_LIBRARIES": "/tmp/x.dylib" } }),
        json!({ "child_env": { "OPENAI_API_KEY": "sk-not-allowed" } }),
        json!({ "child_env": { "1BAD": "x" } }),
        json!({ "child_env": { "GOOD": "a\0b" } }),
        json!({ "env_passthrough": ["LD_PRELOAD"] }),
        json!({ "env_passthrough": ["1BAD"] }),
        json!({ "profiles": { "p": { "command": "/usr/bin/env", "args": ["sh"] } } }),
        json!({ "profiles": { "p": { "command": "busybox" } } }),
        json!({ "profiles": { "p": { "command": "ok-acp", "args": ["a\0b"] } } }),
        json!({ "profiles": { "p": { "command": "ok-acp", "env": { "LD_PRELOAD": "x" } } } }),
        json!({ "profiles": { "p": { "command": "ok-acp", "env_passthrough": ["DYLD_INSERT_LIBRARIES"] } } }),
    ] {
        assert!(
            validate_acp_config_patch(bad.as_object().unwrap()).is_err(),
            "expected rejection for {bad}"
        );
    }
}
