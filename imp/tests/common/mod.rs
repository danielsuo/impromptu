pub mod http;
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod imp_common;
pub use imp_common::{
    reply_calls, reply_text, tc, with_test_turn_driver, AsyncModel, EchoModel, MockModel, MockStep,
};
pub use impromptu_core::child::is_pid_alive;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    Capability, CapabilitySet, CmdField, PluginManifest, PluginSpec, TableItem,
    CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::{Context, Event};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{ContextTurnExt, Message, ModelReply, TurnState as State};
use process_wrap::std::{ChildWrapper, CommandWrap, ProcessGroup};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

static ENV_LOCK: Mutex<()> = Mutex::new(());
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub struct EnvRestore(&'static str, Option<std::ffi::OsString>);
impl EnvRestore {
    pub fn capture(key: &'static str) -> Self {
        Self(key, std::env::var_os(key))
    }
}
impl Drop for EnvRestore {
    fn drop(&mut self) {
        if let Some(v) = &self.1 {
            std::env::set_var(self.0, v);
        } else {
            std::env::remove_var(self.0);
        }
    }
}
pub fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn with_env<T>(key: &'static str, val: Option<&str>, f: impl FnOnce() -> T) -> T {
    let _g = env_lock();
    let _prev = EnvRestore::capture(key);
    match val {
        Some(v) => std::env::set_var(key, v),
        None => std::env::remove_var(key),
    }
    f()
}

pub fn iso_state() -> &'static Path {
    STATE_DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("imp_test_state_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_STATE_HOME", &dir);
        dir
    })
}

fn walk_find(dir: &Path, pred: &impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        if p.is_dir() {
            out.extend(walk_find(&p, pred));
        } else if pred(&p) {
            out.push(p);
        }
    }
    out.sort();
    out
}

pub fn find_runfile_any(names: &[&str]) -> PathBuf {
    let matches_name =
        |p: &Path| p.file_name().and_then(|s| s.to_str()).is_some_and(|n| names.contains(&n));
    let bin = option_env!("CARGO_BIN_EXE_imp")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CARGO_BIN_EXE_imp").map(PathBuf::from))
        .filter(|_| names.contains(&"imp"));
    let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
    let exe_dirs: Vec<PathBuf> =
        exe.iter().flat_map(|d| d.ancestors().take(6).map(PathBuf::from)).collect();
    let md = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let ws =
        md.as_deref().and_then(|p| p.parent()?.parent()?.parent()?.parent()).map(PathBuf::from);
    let sub = ["imp/recipes", "imp/examples", "examples"];
    bin.into_iter()
        .chain(exe_dirs.into_iter().flat_map(|d| names.iter().map(move |n| d.join(n))))
        .chain(md.iter().chain(ws.iter()).flat_map(|m| {
            sub.into_iter().flat_map(move |s| names.iter().map(move |n| m.join(s).join(n)))
        }))
        .find(|p| p.is_file())
        .or_else(|| {
            let td = std::env::var("TEST_SRCDIR").ok()?;
            walk_find(Path::new(&td), &matches_name).into_iter().next()
        })
        .unwrap_or_else(|| panic!("could not locate runfile `{names:?}`"))
}

pub fn find_runfile(name: &str) -> PathBuf {
    find_runfile_any(&[name])
}

pub fn find_imp_binary() -> PathBuf {
    std::env::current_dir().unwrap().join(find_runfile_any(&["imp"]))
}

pub fn find_plugin_manifest(name: &str) -> PathBuf {
    let rel = match name {
        "agents" => PathBuf::from("agent/plugin.toml"),
        "store" => PathBuf::from("state/store/plugin.toml"),
        "store_http" => PathBuf::from("state/http/plugin.toml"),
        "postgres_store" => PathBuf::from("state/postgres/plugin.toml"),
        _ => PathBuf::from("packages").join(name).join("plugin.toml"),
    };
    let md = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    for base in md.iter().chain(cwd.iter()) {
        for anc in base.ancestors() {
            let p = anc.join(&rel);
            if p.is_file() {
                return p;
            }
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&td), &|p| p.ends_with(&rel)).into_iter().next() {
            return found;
        }
    }
    panic!("could not locate plugin.toml for `{name}`")
}

pub fn oss_plugins_toml(names: &[&str]) -> String {
    let paths: Vec<String> =
        names.iter().map(|n| format!("\"{}\"", find_plugin_manifest(n).display())).collect();
    let mut out = format!("[plugins]\npaths = [{}]\n", paths.join(", "));
    for n in names {
        match *n {
            "fs" => out.push_str("\n[plugins.fs]\nallow = [\"tools\", \"events.emit\", \"tables\"]\nemit_allow = [\"fs.changed\"]\nallow_in_subagent = true\n"),
            "shell" => out.push_str("\n[plugins.shell]\nallow = [\"tools\", \"events.blocking\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"*\"]\nallow_in_subagent = true\n"),
            "skills" => out.push_str("\n[plugins.skills]\nallow = [\"events.blocking\", \"events.observe\", \"tables\", \"graph.read\"]\nread_tables = [\"skills\", \"role_skills\", \"agent_skills\", \"skill_paths\", \"store_members\"]\nwrite_tables = [\"skills\", \"role_skills\", \"agent_skills\", \"skill_paths\"]\nallow_in_subagent = true\n"),
            "knowledge" => out.push_str("\n[plugins.knowledge]\nallow = [\"tools\", \"events.blocking\"]\nallow_in_subagent = true\n"),
            "feedback" => out.push_str("\n[plugins.feedback]\nallow = [\"tools\", \"events.blocking\"]\nallow_in_subagent = true\n"),
            "flywheel" => out.push_str("\n[plugins.flywheel]\nallow = [\"tools\", \"tools.invoke\", \"skills\", \"events.blocking\", \"events.emit\"]\nemit_allow = [\"store.commit.apply\", \"trace.flywheel_landing_blocked\", \"trace.flywheel_cleanup\", \"task.promoted\", \"trace.flywheel_promote_train\", \"trace.flywheel_media_quarantined\", \"trace.flywheel_media_budget\"]\nallow_in_subagent = true\n"),
            "github" => out.push_str("\n[plugins.github]\nenabled = true\nallow = [\"tools\", \"events.emit\"]\nemit_allow = [\"github.issue.synced\", \"github.comment.synced\", \"github.rate_limited\"]\nallow_in_subagent = true\n"),
            "tape" => out.push_str("\n[plugins.tape]\nallow = [\"events.blocking\", \"events.async\", \"events.observe\"]\nallow_in_subagent = true\n"),
            "telemetry" => out.push_str("\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage\"]\nallow_in_subagent = true\n"),
            "net" => out.push_str("\n[plugins.net]\nallow = [\"events.emit\"]\nemit_allow = [\"external\"]\n"),
            "compaction" => out.push_str("\n[plugins.compaction]\nallow = [\"events.blocking\", \"events.observe\"]\nallow_in_subagent = true\n"),
            "automations" => out.push_str("\n[plugins.automations]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"cron._fire\"]\n"),
            "cron" => out.push_str("\n[plugins.cron]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"cron._fire\"]\n"),
            "turn" => out.push_str("\n[plugins.turn]\nallow = [\"events.blocking\", \"events.emit\", \"events.observe\"]\nallow_in_subagent = true\n"),
            "gemini" => out.push_str("\n[plugins.gemini]\nenabled = true\nallow = [\"models\", \"tools\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"catalog.delta\", \"gemini.discovered\", \"gemini.usage\"]\nallow_in_subagent = true\n"),
            "grok" => out.push_str("\n[plugins.grok]\nenabled = true\nallow = [\"models\", \"tools\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"catalog.delta\", \"grok.discovered\", \"grok.usage\"]\nallow_in_subagent = true\n"),
            "models" => out.push_str("\n[plugins.models]\nallow = [\"models\", \"tools\", \"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"catalog.delta\", \"trace.quota_cooldown\", \"trace.quota_warning\", \"quota.cleared\", \"model.swap\", \"model.fork\"]\nread_tables = [\"models\", \"quota_profiles\", \"quota_snapshots\"]\nwrite_tables = [\"models\", \"quota_profiles\", \"quota_snapshots\"]\nallow_in_subagent = true\n"),
            _ => {}
        }
    }
    out
}

/// Process-group child guard for integration tests (mirrors `impromptu::runtime::ChildProcessGroup`
/// without linking `impromptu`, avoiding a dev-dependency cycle with sibling plugin test crates).
pub struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    exit_status: Option<std::process::ExitStatus>,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub fn spawn(cmd: Command, kill_on_drop: bool) -> std::io::Result<Self> {
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, exit_status: None, kill_on_drop })
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn take_std_pipes(
        &mut self,
    ) -> (
        Option<std::process::ChildStdin>,
        Option<std::process::ChildStdout>,
        Option<std::process::ChildStderr>,
    ) {
        let Some(child) = self.child.as_mut() else {
            return (None, None, None);
        };
        (
            child.inner_mut().stdin().take(),
            child.inner_mut().stdout().take(),
            child.inner_mut().stderr().take(),
        )
    }

    pub fn signal_term(&self) {
        #[cfg(unix)]
        {
            const SIGTERM_NUM: i32 = 15;
            if let Some(child) = self.child.as_ref() {
                let _ = child.signal(SIGTERM_NUM);
            }
        }
    }

    pub fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
            loop {
                match child.wait() {
                    Ok(status) => {
                        self.exit_status.get_or_insert(status);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        if let Ok(Some(status)) = child.inner_mut().try_wait() {
                            self.exit_status.get_or_insert(status);
                        }
                        break;
                    }
                }
            }
        }
        self.kill_on_drop = false;
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        if let Some(status) = self.exit_status {
            return Ok(Some(status));
        }
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        loop {
            match child.inner_mut().try_wait() {
                Ok(Some(status)) => {
                    self.exit_status = Some(status);
                    return Ok(Some(status));
                }
                Ok(None) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if let Some(status) = self.exit_status {
            return Ok(status);
        }
        let Some(child) = self.child.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "child already reaped",
            ));
        };
        loop {
            match child.wait() {
                Ok(status) => {
                    self.exit_status = Some(status);
                    return Ok(status);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

/// Parses a `plugin.toml` manifest directly into a manifest-granted [`PluginSpec`] for integration
/// tests without importing `impromptu` or legacy `core::plugin::discovery`.
pub fn load_test_plugin_spec(manifest_path: &Path) -> PluginSpec {
    let raw = std::fs::read_to_string(manifest_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", manifest_path.display()));
    let manifest: PluginManifest = parse_toml_str(&raw)
        .unwrap_or_else(|e| panic!("parse {}: {e}", manifest_path.display()));
    let root_dir = manifest_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let fallback_name = root_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin")
        .to_string();
    let name = manifest.name.unwrap_or(fallback_name);
    let mut cmd = manifest.cmd.map(CmdField::into_vec).unwrap_or_default();
    cmd.extend(manifest.args);
    if let Some(first) = cmd.first_mut() {
        if !first.contains('/') && !first.contains('\\') {
            if let Some(resolved) = impromptu_core::plugin::resolve_bare_plugin_exe(first) {
                *first = resolved.display().to_string();
            }
        }
    }
    let mut callbacks = manifest.callbacks;
    callbacks.extend(manifest.events);
    let mut tables = Vec::new();
    let mut table_access = Vec::new();
    for item in manifest.tables {
        match item {
            TableItem::Decl(d) => tables.push(d),
            TableItem::Access(a) => table_access.push(a),
        }
    }
    let mc = manifest.capabilities;
    let allowed = CapabilitySet::from_strings(mc.allow.iter().map(String::as_str))
        .unwrap_or_else(|e| panic!("capabilities in {}: {e}", manifest_path.display()));
    let cwd = manifest.cwd.as_deref().map(|c| root_dir.join(c)).unwrap_or_else(|| root_dir.clone());
    PluginSpec {
        name,
        version: manifest.version,
        description: manifest.description,
        scope: manifest.scope,
        kind: manifest.kind,
        default_enabled: manifest.default_enabled,
        pinned: manifest.pinned,
        rpc_version: manifest.rpc_version.unwrap_or(CORE_PLUGIN_RPC_VERSION),
        contracts: manifest.contracts,
        root_dir,
        cmd,
        cwd,
        env: manifest.env,
        handshake: manifest.handshake,
        handshake_timeout_ms: manifest.handshake_timeout_ms,
        allowed,
        allow_in_subagent: mc.allow_in_subagent,
        emit_allow: mc.emit_allow,
        requires: manifest.requires,
        emit_schemes: manifest.emit_schemes,
        isolated_edge_kinds: manifest.isolated_edge_kinds,
        consumes: manifest.consumes,
        emits: manifest.emits,
        lifecycle_emits: manifest.lifecycle_emits,
        event_schemas: manifest.event_schemas,
        state_keys: manifest.state_keys,
        tables_allow: mc.tables_allow,
        read_tables: mc.read_tables,
        write_tables: mc.write_tables,
        tools: manifest.tools,
        callbacks,
        widgets: manifest.widgets,
        commands: manifest.commands,
        objects: manifest.objects,
        tables,
        table_access,
        models: manifest.models,
        groups: manifest.groups,
        config_schema: manifest.config_schema,
        setup: manifest.setup,
        ..PluginSpec::default()
    }
}

struct AttachedBackendTestBridge(Arc<dyn impromptu_core::state::StoreBackend>);

impl impromptu_core::plugin::PluginStoreBridge for AttachedBackendTestBridge {
    fn ensure_tables(
        &self,
        _plugin: &str,
        _tables: &[impromptu_core::plugin::TableDecl],
    ) -> Result<(), String> {
        Ok(())
    }

    fn call_rpc(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, impromptu_core::rpc::RpcError> {
        use impromptu_core::rpc::{RpcError, RpcErrorCode};
        use impromptu_core::state::{
            BridgeCommitParams, BridgeEnsureTableParams, BridgeReadParams,
            BridgeTryReadTableParams, BridgeTryReadTableResult, BRIDGE_METHOD_STORE_COMMIT,
            BRIDGE_METHOD_STORE_ENSURE_TABLE, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        };
        let invalid = |e: serde_json::Error| RpcError::new(RpcErrorCode::InvalidParams, e.to_string());
        let internal = |e: String| RpcError::new(RpcErrorCode::InternalError, e);
        match method {
            BRIDGE_METHOD_STORE_READ => {
                let p: BridgeReadParams = serde_json::from_value(params).map_err(invalid)?;
                let res = self.0.read(p.req).map_err(internal)?;
                serde_json::to_value(res).map_err(|e| internal(e.to_string()))
            }
            BRIDGE_METHOD_STORE_TRY_READ_TABLE => {
                let p: BridgeTryReadTableParams = serde_json::from_value(params).map_err(invalid)?;
                let result = self.0.try_read_table_spec(&p.spec, p.req).map_err(internal)?;
                serde_json::to_value(BridgeTryReadTableResult { result })
                    .map_err(|e| internal(e.to_string()))
            }
            BRIDGE_METHOD_STORE_ENSURE_TABLE => {
                let p: BridgeEnsureTableParams = serde_json::from_value(params).map_err(invalid)?;
                self.0.ensure_table_spec(&p.spec).map_err(internal)?;
                Ok(json!({ "ok": true }))
            }
            BRIDGE_METHOD_STORE_COMMIT => {
                let p: BridgeCommitParams = serde_json::from_value(params).map_err(invalid)?;
                let caller = format!("agent:plugin.{plugin}");
                let meta = impromptu_core::state::CommitMeta {
                    client_op_id: p.client_op_id,
                    ..Default::default()
                };
                let res = self
                    .0
                    .commit_with_meta(&caller, &p.preconditions, &p.ops, &meta)
                    .map_err(|e| internal(e.to_string()))?;
                serde_json::to_value(res).map_err(|e| internal(e.to_string()))
            }
            other => Err(RpcError::new(
                RpcErrorCode::MethodNotFound,
                format!("unsupported test bridge method '{other}'"),
            )),
        }
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        _widgets: &[impromptu_core::plugin::WidgetDescriptor],
        _layouts: &[impromptu_core::plugin::LayoutDescriptor],
    ) -> Result<(), String> {
        Ok(())
    }
}

pub async fn attach_skills_oop_for_test(ctx: &mut Context, cfg_p: Option<&Path>) {
    let manifest = find_plugin_manifest("skills");
    let mut spec = load_test_plugin_spec(&manifest);
    spec.allowed.0.insert(Capability::EventsBlocking);
    spec.allowed.0.insert(Capability::EventsObserve);
    spec.allowed.0.insert(Capability::Tables);
    spec.allowed.0.insert(Capability::GraphRead);
    spec.allow_in_subagent = true;
    let mut env = std::collections::BTreeMap::new();
    if let Some(p) = cfg_p {
        env.insert("IMP_CONFIG_PATH".into(), p.display().to_string());
    }
    if let Some(sp) = ctx.trusted().get("store_path").and_then(Value::as_str) {
        env.insert("IMP_STORE_PATH".into(), sp.to_string());
        spec.host.store_target = Some(sp.to_string());
    }
    if let Some(pr) = ctx.trusted().get("principal").and_then(Value::as_str) {
        env.insert("IMP_PRINCIPAL".into(), pr.to_string());
    }
    if let Some(r) = ctx.trusted().get("role").and_then(Value::as_str) {
        env.insert("IMP_ROLE".into(), r.to_string());
    }
    let bridge_be = ctx
        .extensions
        .get::<impromptu_core::state::AttachedBackend>()
        .map(|att| Arc::clone(&att.backend))
        .or_else(|| {
            let host = ctx
                .extensions
                .get::<Arc<dyn impromptu_core::state::PluginStoreHost>>()?;
            let raw = spec.host.store_target.as_deref()?;
            let target = if impromptu_core::state::is_memory_target(raw) {
                impromptu_core::state::StoreTarget::Memory
            } else if impromptu_core::state::parse_store_uri_scheme(raw).is_some() {
                impromptu_core::state::StoreTarget::Uri(raw.to_string())
            } else {
                impromptu_core::state::StoreTarget::Sqlite(PathBuf::from(raw))
            };
            host.open_from_config(&target, cfg_p).ok()
        });
    let mut oop = ExecPlugins::from_specs(vec![spec]).with_extra_env(env);
    if let Some(be) = bridge_be {
        oop = oop.with_store_bridge(Arc::new(AttachedBackendTestBridge(be)));
    }
    oop.prepare().await.unwrap();
    oop.register(ctx);
}

pub fn agent_cmd(home: &Path, state_home: &Path) -> Command {
    agent_cmd_for(&find_imp_binary(), home, state_home)
}

pub fn agent_cmd_for(bin: &Path, home: &Path, state_home: &Path) -> Command {
    let mut cmd = Command::new(bin);
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|s| s.starts_with("IMP_")) {
            cmd.env_remove(k);
        }
    }
    cmd.env("HOME", home)
        .env("XDG_STATE_HOME", state_home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"));
    cmd
}

pub fn run_agent_ok(home: &Path, state_home: &Path, args: &[&str]) -> Output {
    let out = agent_cmd(home, state_home).args(args).output().unwrap();
    assert!(out.status.success(), "args={args:?} stderr={}", String::from_utf8_lossy(&out.stderr));
    out
}

pub fn run_cfg_ok(h: &Path, sh: &Path, cfg: &Path, fmt: &str, extra: &[&str]) -> Output {
    let cs = cfg.display().to_string();
    run_agent_ok(h, sh, &[&["--config", &cs, "--output-format", fmt], extra].concat())
}

pub fn parse_jsonl(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect(l))
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct TestRunOutcome {
    pub ok: bool,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tokens_thought: u64,
    pub tokens_cached: u64,
    pub cost_usd: Option<f64>,
    pub turns: u64,
    pub tape_path: Option<String>,
}

pub fn parse_run_outcome(bytes: &[u8]) -> TestRunOutcome {
    let v: Value = serde_json::from_str(String::from_utf8_lossy(bytes).trim()).unwrap();
    TestRunOutcome {
        ok: v["ok"].as_bool().unwrap_or(false),
        output: v.get("output").cloned().filter(|x| !x.is_null()),
        error: v["error"].as_str().map(String::from),
        tokens_in: v["tokens_in"].as_u64().unwrap_or(0),
        tokens_out: v["tokens_out"].as_u64().unwrap_or(0),
        tokens_thought: v["tokens_thought"].as_u64().unwrap_or(0),
        tokens_cached: v["tokens_cached"].as_u64().unwrap_or(0),
        cost_usd: v["cost_usd"].as_f64(),
        turns: v["turns"].as_u64().unwrap_or(0),
        tape_path: v["tape_path"].as_str().map(String::from),
    }
}

pub fn find_tapes(root: &Path) -> Vec<PathBuf> {
    walk_find(&root.join("trajectories"), &|p| p.extension() == Some("jsonl".as_ref()))
}

pub fn has_all_msgs(msgs: &[Message], needles: &[&str]) -> bool {
    needles.iter().all(|s| msgs.iter().any(|m| m.content.contains(s)))
}

pub fn ext_ev(text: &str) -> Event {
    Event::new("external", json!({"source": "cli", "text": text}))
}

pub fn write_file(path: &Path, body: &str) -> PathBuf {
    path.parent().map(fs::create_dir_all).transpose().unwrap();
    fs::write(path, body).unwrap();
    path.to_path_buf()
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    path.with_file_name(format!(".{name}.tmp.{}.{n}", std::process::id()))
}

pub fn write_executable(path: &Path, body: &str) -> PathBuf {
    path.parent().map(fs::create_dir_all).transpose().unwrap();
    let tmp = temp_sibling_path(path);
    fs::write(&tmp, body).unwrap();
    fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&tmp, path).unwrap();
    path.to_path_buf()
}

/// Stages an executable at `dst` without opening a writable fd in this process.
///
/// Copying a large debug binary in-process with `fs::copy` keeps an `O_WRONLY | O_CLOEXEC` fd
/// open while sibling test threads `fork()`; under load, a child stalled before `execve()` can
/// outlive [`retry_etxtbsy`] and fail with `ETXTBSY` (errno 26). Hard-linking a canonicalized,
/// already-executable source avoids both the write fd and copying the binary; otherwise
/// (cross-device, non-executable source, or restricted hard links), `cp` runs in a separate
/// process whose write fd closes before `status()` returns. Callers must only execute `dst` or
/// replace it via `rename`, never mutate it in place.
pub fn copy_executable(src: &Path, dst: &Path) -> PathBuf {
    dst.parent().map(fs::create_dir_all).transpose().unwrap();
    let resolved = fs::canonicalize(src).unwrap();
    let meta = fs::metadata(&resolved).unwrap();
    let tmp = temp_sibling_path(dst);
    let already_exec = meta.is_file() && (meta.permissions().mode() & 0o100) != 0;
    if !(already_exec && fs::hard_link(&resolved, &tmp).is_ok()) {
        let status = Command::new("cp")
            .arg("--")
            .arg(&resolved)
            .arg(&tmp)
            .status()
            .expect("spawn cp to stage executable");
        assert!(
            status.success(),
            "cp {} -> {} failed with {status}",
            resolved.display(),
            tmp.display()
        );
        fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::rename(&tmp, dst).unwrap();
    dst.to_path_buf()
}

/// Retries transient Linux `ETXTBSY` (errno 26) when a sibling test thread's `fork()` briefly
/// inherits a freshly written executable's `O_WRONLY | O_CLOEXEC` fd before `execve()`.
pub fn retry_etxtbsy<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut backoff = std::time::Duration::from_millis(10);
    loop {
        match f() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && backoff <= std::time::Duration::from_millis(640) =>
            {
                std::thread::sleep(backoff);
                backoff *= 2;
            }
            res => return res,
        }
    }
}

pub fn spawn_group_retry_etxtbsy(
    mut make_cmd: impl FnMut() -> Command,
    kill_on_drop: bool,
) -> std::io::Result<ChildProcessGroup> {
    retry_etxtbsy(|| ChildProcessGroup::spawn(make_cmd(), kill_on_drop))
}

#[derive(Debug, Clone, Default)]
pub struct TapeHeaderInfo {
    pub session_id: Option<String>,
    pub parent_tape: Option<PathBuf>,
    pub parent_node_id: Option<String>,
    pub init_state: Option<impromptu_turn::TurnState>,
}

#[derive(Debug, Clone, Default)]
pub struct TapeLogSummary {
    pub header: TapeHeaderInfo,
    pub own_turn_done_count: usize,
    pub turn_done_count: usize,
    pub messages: Vec<impromptu_turn::Message>,
}

pub fn read_tape_summary(path: &Path) -> TapeLogSummary {
    read_tape_summary_until(path, None)
}

fn read_tape_summary_until(path: &Path, stop_node: Option<&str>) -> TapeLogSummary {
    let raw = fs::read_to_string(path).expect("read tape jsonl");
    let mut header = TapeHeaderInfo::default();
    let mut nodes: Vec<(Option<String>, String, Value, Value)> = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(h) = v.get("header") {
                header = TapeHeaderInfo {
                    session_id: h.get("session_id").and_then(Value::as_str).map(String::from),
                    parent_tape: h.get("parent_tape").and_then(Value::as_str).map(PathBuf::from),
                    parent_node_id: h
                        .get("parent_node_id")
                        .and_then(Value::as_str)
                        .map(String::from),
                    init_state: h.get("init_state").and_then(|s| {
                        serde_json::from_value::<impromptu_turn::TurnState>(s.clone()).ok()
                    }),
                };
                continue;
            }
            if let Some(kind) = v.get("kind").and_then(Value::as_str) {
                let id = v.get("id").and_then(Value::as_str).map(String::from);
                let input = v.get("input").cloned().unwrap_or(Value::Null);
                let output = v.get("output").cloned().unwrap_or(Value::Null);
                let stop = stop_node.is_some_and(|s| id.as_deref() == Some(s));
                nodes.push((id, kind.to_string(), input, output));
                if stop {
                    break;
                }
            }
        }
    }
    let own_turn_done_count = nodes.iter().filter(|(_, k, _, _)| k == "turn.done").count();
    let mut turn_done_count = own_turn_done_count;
    let mut messages = header.init_state.clone().unwrap_or_default().messages.to_vec();
    if let Some(pt) = header.parent_tape.as_deref() {
        let parent = read_tape_summary_until(pt, header.parent_node_id.as_deref());
        turn_done_count += parent.turn_done_count;
        if messages.is_empty() {
            messages = parent.messages;
        }
    }
    for (_, k, inp, out) in &nodes {
        if k == "event" {
            let ek = out.get("kind").and_then(Value::as_str).unwrap_or("");
            if matches!(ek, "user_input" | "prompt" | "spawn") {
                let txt = out
                    .get("payload")
                    .and_then(|p| {
                        p.as_str().map(str::to_string).or_else(|| {
                            ["text", "prompt", "input"]
                                .iter()
                                .find_map(|f| p.get(*f).and_then(Value::as_str).map(str::to_string))
                        })
                    })
                    .unwrap_or_else(|| out["payload"].to_string());
                messages.push(impromptu_turn::Message::user(txt));
            }
        } else if k == "callback" && inp.get("kind").and_then(Value::as_str) == Some("turn.start") {
            if let Some(txt) = inp.get("payload").and_then(|p| {
                p.as_str().map(str::to_string).or_else(|| {
                    ["text", "prompt", "input", "user_input"]
                        .iter()
                        .find_map(|f| p.get(*f).and_then(Value::as_str).map(str::to_string))
                })
            }) {
                if !messages.iter().any(|m| m.role == "user" && m.content == txt) {
                    messages.push(impromptu_turn::Message::user(txt));
                }
            }
        } else if k == "model" {
            let raw_reply = out.get("Ok").unwrap_or(out);
            if let Ok(r) = serde_json::from_value::<impromptu_turn::ModelReply>(raw_reply.clone()) {
                let model =
                    r.meta.get("model").and_then(serde_json::Value::as_str).map(String::from);
                messages.push(impromptu_turn::Message {
                    role: "assistant".into(),
                    content: r.text,
                    parts: Vec::new(),
                    thought: r.thought,
                    signature: r.signature,
                    model,
                    calls: r.calls,
                    results: Vec::new(),
                });
            }
        }
    }
    TapeLogSummary { header, own_turn_done_count, turn_done_count, messages }
}

pub fn write_exec_model_config(dir: &Path, sh_body: &str) -> PathBuf {
    let script = write_executable(&dir.join("model.sh"), &format!("#!/bin/sh\n{sh_body}"));
    let cfg = format!("[models]\ncmd = \"/bin/sh {}\"\ntimeout_secs = 15\n", script.display());
    write_file(&dir.join("config.toml"), &cfg)
}

pub fn write_skill(skills_root: &Path, name: &str, extra_fm: &str) {
    let fm = format!("---\nname: {name}\ndescription: {name} desc\n{extra_fm}---\n{name} body.\n");
    write_file(&skills_root.join(name).join("SKILL.md"), &fm);
}

pub fn count_script(cnt: &Path, body: &str) -> String {
    format!("#!/usr/bin/env bash\nset -euo pipefail\nc=$(($(cat '{0}' 2>/dev/null || echo 0)+1)); echo \"$c\" > '{0}'\n{body}\n", cnt.display())
}

pub fn read_counter(p: &Path) -> u32 {
    std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0)
}

pub async fn poll_until(ms: u64, label: &str, mut cond: impl FnMut() -> bool) {
    let dl = tokio::time::Instant::now() + std::time::Duration::from_millis(ms);
    while !cond() {
        assert!(tokio::time::Instant::now() < dl, "timed out: {label}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

pub fn find_tool_decl<'a>(tools: &'a Value, name: &str) -> &'a Value {
    let arr = tools
        .get("function_declarations")
        .or_else(|| tools.get("functionDeclarations"))
        .and_then(Value::as_array)
        .expect("function_declarations");
    arr.iter().find(|d| d["name"] == name).unwrap_or_else(|| panic!("missing decl {name}"))
}

pub fn s_ctx(steps: Vec<Result<ModelReply, String>>) -> (Context, Arc<MockModel>) {
    let m = Arc::new(MockModel::scripted(steps));
    let mut ctx = Context::with_model(m.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    (ctx, m)
}

pub fn d_ctx(
    f: impl Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
) -> Context {
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(f)));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx
}

pub fn slow_ctx(ms: u64) -> Context {
    let mut ctx = Context::with_model(Arc::new(AsyncModel(move |_| async move {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        reply_text("ok")
    })));
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx
}

pub async fn run_turn(mut ctx: Context, text: &str) -> Result<State, String> {
    if ctx.run_driver().is_none() {
        impromptu_turn::Turn::default().register(&mut ctx);
    }
    let t = text.to_string();
    ctx.source(move |s, _| {
        let t = t.clone();
        async move {
            s.push(Event::new("external", json!({"source": "u", "text": t})));
            s.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await?;
    Ok(ctx.turn_state())
}

pub async fn send_spawn(mut ctx: Context, ev: Event, shutdown_after: bool) -> State {
    if ctx.run_driver().is_none() {
        impromptu_turn::Turn::default().register(&mut ctx);
    }
    ctx.source(move |sink, _| {
        let ev = ev.clone();
        async move {
            sink.push(ev);
            if shutdown_after {
                sink.push(Event::new("shutdown", Value::Null));
            }
        }
    });
    ctx.run().await.unwrap();
    ctx.turn_state()
}

pub fn hook_model(
    reply: &'static str,
    f: impl FnOnce(&mut Context) + Send + 'static,
) -> impl FnOnce(&mut Context) + Send + 'static {
    move |ctx: &mut Context| {
        f(ctx);
        ctx.set_model(Arc::new(MockModel::static_reply(reply)));
    }
}

/// Default readiness timeout for `store-ui listening on http://<addr>` in subprocess UI tests.
pub const UI_LISTEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits for `store-ui listening on http://<addr>` on `child`'s stdout while draining both stdout
/// and stderr to EOF on background threads (avoiding `BrokenPipe` panics on later writes and
/// surfacing captured stderr/exit status on failure).
pub fn wait_for_ui_url(child: &mut ChildProcessGroup, label: &str) -> String {
    use std::io::{BufRead, BufReader, Read};
    use std::sync::Mutex;

    let (_, stdout, stderr) = child.take_std_pipes();
    let stdout = stdout.expect("piped ui stdout");
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    if let Some(mut stderr) = stderr {
        let buf = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() < 64 * 1024 {
                    let take = n.min(64 * 1024 - guard.len());
                    guard.extend_from_slice(&chunk[..take]);
                }
            }
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut sent = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if !sent {
                if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                    let _ = tx.send(rest.trim().to_string());
                    sent = true;
                }
            }
        }
    });
    match rx.recv_timeout(UI_LISTEN_TIMEOUT) {
        Ok(addr) => addr,
        Err(err) => {
            let status = child.try_wait().ok().flatten();
            let err_text = {
                let guard = stderr_buf.lock().unwrap_or_else(|e| e.into_inner());
                String::from_utf8_lossy(&guard).into_owned()
            };
            panic!(
                "{label}: {err} after {UI_LISTEN_TIMEOUT:?} (status={status:?}, stderr={err_text:?})"
            );
        }
    }
}

pub struct EnvGuard(Vec<(&'static str, Option<String>)>);

impl EnvGuard {
    pub fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let prev = pairs.iter().map(|(k, _)| (*k, std::env::var(k).ok())).collect();
        for (k, v) in pairs {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        Self(prev)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in &self.0 {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}
