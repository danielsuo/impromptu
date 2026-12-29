//! Crate-local config, path, atomic-write, and process-group I/O helpers for
//! `impromptu_postgres_store` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::de::DeserializeOwned;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn format_config_parse_err(path: &Path, err: String) -> String {
    for prefix in ["invalid TOML: ", "invalid JSON5: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            let kind = prefix.trim_end_matches(": ");
            return format!("{kind} in {}: {rest}", path.display());
        }
    }
    if err == "config root must be a table/object" {
        return format!("config root in {} must be a table/object", path.display());
    }
    format!("{}: {err}", path.display())
}

pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format_config_parse_err(path, e))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}

/// Generates a fresh 128-bit (32 lowercase hex char) `store_uid` from OS `/dev/urandom`,
/// failing closed on any open or short-read error.
pub(crate) fn generate_store_uid() -> Result<String, String> {
    generate_store_uid_from(Path::new("/dev/urandom"))
}

fn generate_store_uid_from(source: &Path) -> Result<String, String> {
    generate_random_bytes::<16>(source, "store_uid").map(hex::encode)
}

/// Generates a fresh 256-bit (64 lowercase hex char) per-peer admin secret from `/dev/urandom`.
pub(crate) fn generate_store_secret_hex() -> Result<String, String> {
    generate_random_bytes::<32>(Path::new("/dev/urandom"), "store auth secret").map(hex::encode)
}

fn generate_random_bytes<const N: usize>(source: &Path, label: &str) -> Result<[u8; N], String> {
    use std::io::Read as _;
    let mut buf = [0u8; N];
    let mut f = std::fs::File::open(source)
        .map_err(|e| format!("failed to open {} for {label}: {e}", source.display()))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read {N} random bytes for {label}: {e}"))?;
    Ok(buf)
}

fn resolve_bare_store_exe(prog: &str, allow_cargo_bin: bool) -> PathBuf {
    if let Some(found) = impromptu_core::plugin::resolve_bare_plugin_exe(prog) {
        return found;
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(prog);
            if cand.is_file() {
                return cand;
            }
        }
    }
    if allow_cargo_bin {
        if let Some(cargo_home) = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()) {
            let cand = PathBuf::from(cargo_home).join("bin").join(prog);
            if cand.is_file() {
                return cand;
            }
        }
        if let Some(cand) = resolve_path(&format!("~/.cargo/bin/{prog}")).filter(|p| p.is_file()) {
            return cand;
        }
    }
    PathBuf::from(prog)
}

/// Resolves an out-of-process `store` plugin command `(program, args)` from explicit override,
/// `IMP_STORE_BIN` / `IMP_<NAME>_STORE_BIN` env vars, `[plugins.policy.overrides]` and
/// `[[plugins.external]]` in `cfg_path` (or default config path), `CARGO_BIN_EXE_*`, sibling of
/// `current_exe()`, `PATH`, and (for named plugins) `~/.cargo/bin/`.
pub(crate) fn resolve_store_plugin_cmd(
    kind: &impromptu_core::state::StoreBackendKind,
    explicit_bin: Option<&Path>,
    cfg_path: Option<&Path>,
) -> Result<Option<(PathBuf, Vec<String>)>, String> {
    use impromptu_core::config::resolve_config_path;
    use impromptu_core::plugin::{load_plugins_from_config, policy_for_plugin};
    use impromptu_core::state::{opt_trimmed, StoreBackendKind, STORE_BIN_ENV};

    let Some(bin_name) = kind.binary_name() else {
        return Ok(None);
    };
    if let Some(p) = explicit_bin {
        return Ok(Some((p.to_path_buf(), Vec::new())));
    }
    let pname = kind.plugin_name().unwrap_or("");
    let short = pname
        .strip_suffix("_store")
        .or_else(|| pname.strip_suffix("-store"))
        .unwrap_or(pname);
    let mut env_keys = Vec::new();
    match kind {
        StoreBackendKind::Sqlite => env_keys.push(STORE_BIN_ENV.to_string()),
        StoreBackendKind::Plugin(_) => {
            let up = short.to_ascii_uppercase().replace('-', "_");
            env_keys.push(format!("IMP_{up}_STORE_BIN"));
            env_keys.push(format!("IMP_{up}_BIN"));
        }
        StoreBackendKind::Memory => {}
    }
    for key in &env_keys {
        if let Some(p) = std::env::var(key)
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .and_then(|v| resolve_path(&v))
        {
            return Ok(Some((p, Vec::new())));
        }
    }

    let effective_cfg = match cfg_path {
        Some(p) => {
            let _ = load_plugins_from_config(Some(p))?;
            Some(p.to_path_buf())
        }
        None => resolve_config_path(None).filter(|p| p.exists()),
    };
    let is_named_plugin = matches!(kind, StoreBackendKind::Plugin(_));
    if let Some(cp) = effective_cfg.as_deref().filter(|p| p.exists()) {
        if !pname.is_empty() {
            let full = format!("{short}_store");
            for cand in [pname, short, full.as_str()] {
                if let Ok(pol) = policy_for_plugin(Some(cp), cand) {
                    if let Some(cmd) = pol.cmd {
                        let v = cmd.into_vec();
                        if !v.is_empty() {
                            let prog = &v[0];
                            let args = v[1..].to_vec();
                            let resolved = if Path::new(prog).is_absolute()
                                || prog.contains('/')
                                || prog.contains('\\')
                            {
                                resolve_path(prog).unwrap_or_else(|| PathBuf::from(prog))
                            } else {
                                impromptu_core::plugin::resolve_bare_plugin_exe(prog)
                                    .unwrap_or_else(|| PathBuf::from(prog))
                            };
                            return Ok(Some((resolved, args)));
                        }
                    }
                }
            }
            if let Ok(specs) = load_plugins_from_config(Some(cp)) {
                let is_sqlite = matches!(kind, StoreBackendKind::Sqlite);
                let matched = specs
                    .iter()
                    .find(|s| {
                        !s.cmd.is_empty()
                            && (s.name == pname || s.name == short || s.name == full)
                    })
                    .or_else(|| {
                        is_sqlite.then(|| {
                            specs
                                .iter()
                                .find(|s| !s.cmd.is_empty() && s.contracts.contains_key("store"))
                        })?
                    });
                if let Some(spec) = matched {
                    let prog = &spec.cmd[0];
                    let args = spec.cmd[1..].to_vec();
                    let resolved = if Path::new(prog).is_absolute() {
                        PathBuf::from(prog)
                    } else if prog.contains('/') || prog.contains('\\') {
                        spec.root_dir.join(prog)
                    } else {
                        resolve_bare_store_exe(prog, is_named_plugin)
                    };
                    return Ok(Some((resolved, args)));
                }
            }
        }
    }

    let cargo_key = format!("CARGO_BIN_EXE_{bin_name}");
    if let Some(p) = std::env::var_os(&cargo_key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return Ok(Some((p, Vec::new())));
    }
    Ok(Some((
        resolve_bare_store_exe(&bin_name, is_named_plugin),
        Vec::new(),
    )))
}

pub(crate) fn write_file_atomic_mode(
    path: &Path,
    content: &[u8],
    force_0600: bool,
) -> Result<(), String> {
    use std::io::Write as _;
    #[cfg(not(unix))]
    let _ = force_0600;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    let target_mode: u32 = {
        use std::os::unix::fs::PermissionsExt;
        if force_0600 {
            0o600
        } else {
            std::fs::metadata(path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o600)
        }
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    if let Err(e) = (|| -> io::Result<()> {
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(target_mode))?;
        }
        file.sync_all()?;
        Ok(())
    })() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}

fn spawn_command_wrap(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    let mut wrap = CommandWrap::from(cmd);
    #[cfg(unix)]
    wrap.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
        wrap.wrap(JobObject);
    }
    wrap.spawn()
}

/// Spawns from a process-lifetime thread on Linux so a child arming `PR_SET_PDEATHSIG`
/// via [`arm_parent_death_signal`] is not terminated when a short-lived caller thread exits.
#[cfg(target_os = "linux")]
fn spawn_on_lifetime_thread(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::sync::Mutex;

    type SpawnReq = (Command, SyncSender<io::Result<Box<dyn ChildWrapper>>>);
    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let tx = {
        let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
        if let Some(ref existing) = *guard {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnReq>();
            std::thread::Builder::new()
                .name("imp-pg-spawner".into())
                .spawn(move || {
                    while let Ok((req_cmd, reply)) = rx.recv() {
                        let _ = reply.send(spawn_command_wrap(req_cmd));
                    }
                })?;
            *guard = Some(tx.clone());
            tx
        }
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| io::Error::other("imp-pg-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("imp-pg-spawner thread exited before replying"))?
}

/// Arms Linux `PR_SET_PDEATHSIG(SIGTERM)` inside the OOP driver child when
/// `IMP_DIE_WITH_PARENT` is `1` or `true`. Returns `false` if the parent already
/// exited (`getppid() <= 1`) before arming.
pub(crate) fn arm_parent_death_signal() -> bool {
    #[cfg(unix)]
    {
        let enabled = std::env::var("IMP_DIE_WITH_PARENT")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if !enabled {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            let _ = nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM));
        }
        nix::unistd::getppid().as_raw() > 1
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Owns a child spawned into its own process group and kills the group on drop
/// unless [`Self::disarm`] is called after clean exit.
pub(crate) struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        let child = if kill_on_drop {
            spawn_on_lifetime_thread(cmd)?
        } else {
            spawn_command_wrap(cmd)?
        };
        #[cfg(not(target_os = "linux"))]
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
    }

    pub(crate) fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let stdin = child.inner_mut().stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout =
            child.inner_mut().stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr =
            child.inner_mut().stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        let _ = child.signal(15);
        #[cfg(not(unix))]
        let _ = child;
    }

    pub(crate) fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let pgid = nix::unistd::Pid::from_raw(raw);
                let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = self.pid;
        self.kill_on_drop = false;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
        }
    }

    pub(crate) fn disarm(&mut self) {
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

#[cfg(test)]
mod tests {
    use super::{generate_store_uid, generate_store_uid_from};
    use impromptu_core::state::is_valid_store_uid;
    #[cfg(unix)]
    use std::path::Path;

    #[test]
    fn generate_store_uid_returns_distinct_valid_hex_uids() {
        let first = generate_store_uid().expect("first store uid");
        let second = generate_store_uid().expect("second store uid");
        assert!(is_valid_store_uid(&first), "invalid store uid: {first}");
        assert!(is_valid_store_uid(&second), "invalid store uid: {second}");
        assert_ne!(first, second, "expected fresh random store uids");
    }

    #[test]
    fn generate_store_uid_fails_closed_on_missing_or_short_source() {
        let missing = std::env::temp_dir().join("imp-pg-nonexistent-entropy-source");
        let open_err = generate_store_uid_from(&missing).expect_err("missing source must fail");
        assert!(open_err.contains("failed to open"), "unexpected error: {open_err}");

        #[cfg(unix)]
        {
            let short_err = generate_store_uid_from(Path::new("/dev/null"))
                .expect_err("short entropy read must fail");
            assert!(
                short_err.contains("failed to read 16 random bytes"),
                "unexpected error: {short_err}"
            );
        }
    }
}
