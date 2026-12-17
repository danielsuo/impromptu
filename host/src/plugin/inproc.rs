//! Process-wide registry for first-party built-in plugins served in-process over `core::rpc`.
//!
//! Registered entries speak the exact same JSON-RPC wire contract as external out-of-process
//! plugins, connected through an in-memory [`tokio::io::duplex`] stream instead of spawning a
//! child process. External / third-party plugins and explicit `[plugins.<name>].cmd` (or
//! path-qualified `cmd[0]`) overrides continue to spawn over stdio pipes unchanged.

use super::{parse_config_cli_arg, PluginSpec};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

/// Buffer size in bytes for each direction of an in-process plugin [`tokio::io::duplex`] stream.
pub const INPROC_DUPLEX_BUFFER_BYTES: usize = 256 * 1024;

/// Read half handed to an in-process plugin factory.
pub type InprocReader = ReadHalf<DuplexStream>;

/// Write half handed to an in-process plugin factory.
pub type InprocWriter = WriteHalf<DuplexStream>;

/// Boxed future returned by an [`InprocFactory`].
pub type InprocFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'static>>;

/// Factory spawning one in-process plugin RPC server over `(reader, writer)`.
pub type InprocFactory =
    Arc<dyn Fn(InprocLaunch, InprocReader, InprocWriter) -> InprocFuture + Send + Sync>;

/// Per-instance launch parameters passed to an [`InprocFactory`] without mutating process globals.
#[derive(Debug, Clone)]
pub struct InprocLaunch {
    pub spec: PluginSpec,
    pub agent_id: String,
}

impl InprocLaunch {
    /// Reads `key` from `self.spec.env` only (ignoring process-wide environment variables).
    pub fn env_var(&self, key: &str) -> Option<&str> {
        self.spec.env.get(key).map(String::as_str)
    }

    /// Reads `key` from `self.spec.env`, falling back to the current process environment.
    pub fn env_or_process(&self, key: &str) -> Option<String> {
        env_or_process(&self.spec.env, key)
    }

    /// Resolves the config path from `--config` in `spec.cmd`, `spec.host.config_path`, or
    /// `IMP_CONFIG_PATH` in `spec.env` (without mutating `std::env`).
    pub fn config_path(&self) -> Option<PathBuf> {
        parse_config_cli_arg(self.spec.cmd.iter().cloned())
            .or_else(|| self.spec.host.config_path.clone())
            .or_else(|| {
                self.env_var("IMP_CONFIG_PATH")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
    }

    /// Returns `true` when `flag` appears in `spec.cmd[1..]`.
    pub fn has_arg(&self, flag: &str) -> bool {
        self.spec.cmd.iter().skip(1).any(|a| a == flag)
    }
}

/// Reads `key` from an explicit per-plugin `env` map, falling back to `std::env::var`.
pub fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

/// Registration record for a built-in first-party plugin.
#[derive(Clone)]
pub struct BuiltinEntry {
    pub name: String,
    pub default_bins: Vec<String>,
    pub manifest_toml: Option<&'static str>,
    pub factory: InprocFactory,
}

impl fmt::Debug for BuiltinEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltinEntry")
            .field("name", &self.name)
            .field("default_bins", &self.default_bins)
            .field("has_manifest", &self.manifest_toml.is_some())
            .finish()
    }
}

impl BuiltinEntry {
    /// Constructs a [`BuiltinEntry`] with a single default bare binary name.
    pub fn new<F, Fut>(
        name: impl Into<String>,
        default_bin: impl Into<String>,
        manifest_toml: Option<&'static str>,
        factory: F,
    ) -> Self
    where
        F: Fn(InprocLaunch, InprocReader, InprocWriter) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        Self {
            name: name.into(),
            default_bins: vec![default_bin.into()],
            manifest_toml,
            factory: Arc::new(move |launch, r, w| Box::pin(factory(launch, r, w))),
        }
    }

    /// Returns `true` when `cmd[0]` is a bare (no path separator) executable name listed in
    /// `self.default_bins`.
    pub fn matches_cmd(&self, cmd: &[String]) -> bool {
        let Some(prog) = cmd.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            return false;
        };
        if prog.contains('/') || prog.contains('\\') {
            return false;
        }
        self.default_bins.iter().any(|b| b == prog)
    }

    /// Returns `true` when `spec` targets this built-in entry and was not explicitly overridden
    /// to an external command.
    pub fn matches_spec(&self, spec: &PluginSpec) -> bool {
        !spec.cmd_overridden && spec.name == self.name && self.matches_cmd(&spec.cmd)
    }
}

/// Collection of built-in first-party plugin entries keyed by canonical plugin name.
#[derive(Debug, Clone, Default)]
pub struct BuiltinRegistry {
    entries: BTreeMap<String, BuiltinEntry>,
}

impl BuiltinRegistry {
    pub fn register(&mut self, entry: BuiltinEntry) {
        self.entries.insert(entry.name.clone(), entry);
    }

    pub fn get(&self, name: &str) -> Option<&BuiltinEntry> {
        self.entries.get(name)
    }

    pub fn lookup_for_spec(&self, spec: &PluginSpec) -> Option<&BuiltinEntry> {
        self.entries.get(&spec.name).filter(|e| e.matches_spec(spec))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn entries(&self) -> impl Iterator<Item = &BuiltinEntry> {
        self.entries.values()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn global_registry() -> &'static RwLock<BuiltinRegistry> {
    static REGISTRY: OnceLock<RwLock<BuiltinRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(BuiltinRegistry::default()))
}

/// Registers (or replaces) a single built-in plugin entry in the process-wide registry.
pub fn register_builtin_plugin(entry: BuiltinEntry) {
    let mut guard = global_registry().write().unwrap_or_else(|e| e.into_inner());
    guard.register(entry);
}

/// Registers a batch of built-in plugin entries in the process-wide registry.
pub fn register_builtin_plugins(entries: impl IntoIterator<Item = BuiltinEntry>) {
    let mut guard = global_registry().write().unwrap_or_else(|e| e.into_inner());
    for entry in entries {
        guard.register(entry);
    }
}

/// Looks up a registered built-in plugin entry by canonical plugin name.
pub fn lookup_builtin_plugin(name: &str) -> Option<BuiltinEntry> {
    let guard = global_registry().read().unwrap_or_else(|e| e.into_inner());
    guard.get(name).cloned()
}

/// Looks up a registered built-in plugin entry matching `spec` (respecting `cmd` overrides).
pub fn lookup_builtin_for_spec(spec: &PluginSpec) -> Option<BuiltinEntry> {
    let guard = global_registry().read().unwrap_or_else(|e| e.into_inner());
    guard.lookup_for_spec(spec).cloned()
}

/// Returns `true` when `name` is registered as an in-process built-in plugin.
pub fn has_builtin_plugin(name: &str) -> bool {
    let guard = global_registry().read().unwrap_or_else(|e| e.into_inner());
    guard.contains(name)
}

/// Returns a snapshot of all registered built-in plugin entries ordered by name.
pub fn registered_builtin_plugins() -> Vec<BuiltinEntry> {
    let guard = global_registry().read().unwrap_or_else(|e| e.into_inner());
    guard.entries().cloned().collect()
}
