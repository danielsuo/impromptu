//! Host-local config, path, process, and plugin-manifest I/O helpers built on pure
//! `impromptu_core::pkg::runtime` and `impromptu_core::plugin` contracts.

#[doc(hidden)]
pub mod host_io {
    use impromptu_core::pkg::runtime::{
        fold_lexical_path, lookup_config_value, parse_config_str, parse_toml_str, ConfigFormat,
    };
    use impromptu_core::plugin::{
        resolve_theme_descriptor_with, theme_decl_from_path, validate_callback_decl,
        validate_manifest_commands, validate_manifest_groups, validate_manifest_objects,
        validate_manifest_setup, validate_manifest_tables, validate_plugin_name,
        validate_rpc_version, CapabilitySet, CmdField, HostContext, LayoutDecl, LayoutItem,
        PluginManifest, PluginPolicyConfig, PluginSpec, SkillDecl, SkillItem, ThemeDecl,
        ThemeDescriptor, ThemeItem, WidgetDecl, CORE_PLUGIN_RPC_VERSION,
    };
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::path::{Component, Path, PathBuf};
    use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
    use std::time::Duration;
    use tokio::io::AsyncReadExt as _;
    use tokio::process::{ChildStderr as TokioChildStderr, ChildStdout as TokioChildStdout};
    use tokio_util::sync::CancellationToken;

    fn is_valid_env_ident(name: &str) -> bool {
        let b = name.as_bytes();
        !b.is_empty()
            && (b[0].is_ascii_alphabetic() || b[0] == b'_')
            && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
    }

    fn expand_env_with<F>(raw: &str, mut env: F) -> String
    where
        F: FnMut(&str) -> Option<String>,
    {
        if !raw.contains('$') {
            return raw.to_string();
        }
        let bytes = raw.as_bytes();
        let mut out = String::with_capacity(raw.len());
        let mut i = 0;
        while i < bytes.len() {
            let Some(rel) = raw[i..].find('$') else {
                out.push_str(&raw[i..]);
                break;
            };
            out.push_str(&raw[i..i + rel]);
            i += rel;
            if i + 1 >= bytes.len() {
                out.push('$');
                break;
            }
            let next = bytes[i + 1];
            if next == b'{' {
                if let Some(close_rel) = raw[i + 2..].find('}') {
                    let close = i + 2 + close_rel;
                    let inner = &raw[i + 2..close];
                    let (name, default_opt) = match inner.split_once(":-") {
                        Some((n, d)) => (n, Some(d)),
                        None => (inner, None),
                    };
                    if is_valid_env_ident(name) {
                        match (env(name), default_opt) {
                            (Some(v), Some(_)) if !v.is_empty() => out.push_str(&v),
                            (_, Some(def)) => out.push_str(def),
                            (Some(v), None) => out.push_str(&v),
                            (None, None) => out.push_str(&raw[i..=close]),
                        }
                        i = close + 1;
                        continue;
                    }
                }
                out.push('$');
                i += 1;
            } else if next.is_ascii_alphabetic() || next == b'_' {
                let mut end = i + 2;
                while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let name = &raw[i + 1..end];
                match env(name) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&raw[i..end]),
                }
                i = end;
            } else {
                out.push('$');
                i += 1;
            }
        }
        out
    }

    /// Expands `$VAR` / `${VAR}` / `${VAR:-default}` and a leading `~` or `~/`.
    /// Only expands `~` when `raw` itself started with `~` (matching `shellexpand::full_with_context`),
    /// leaving `~user` and unset variables without defaults intact.
    pub(super) fn expand_tilde_and_env_with<H, E>(raw: &str, home: H, env: E) -> String
    where
        H: FnOnce() -> Option<String>,
        E: FnMut(&str) -> Option<String>,
    {
        let expanded = expand_env_with(raw, env);
        if raw.starts_with('~') {
            if expanded == "~" {
                if let Some(h) = home() {
                    return h;
                }
            } else if let Some(rest) = expanded.strip_prefix("~/") {
                if let Some(h) = home() {
                    return format!("{h}/{rest}");
                }
            }
        }
        expanded
    }

    pub(crate) fn resolve_path_with_roots(raw: &str, roots: &[(&str, &Path)]) -> Option<PathBuf> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let s = expand_tilde_and_env_with(
            raw,
            || std::env::var("HOME").ok(),
            |k| std::env::var(k).ok(),
        );
        if let Some(p) = roots.iter().find_map(|&(pfx, r)| s.strip_prefix(pfx).map(|t| r.join(t))) {
            return Some(p);
        }
        if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
            return Some(Path::new(&r).join(t));
        }
        Some(PathBuf::from(s))
    }

    pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
        resolve_path_with_roots(raw, &[])
    }

    fn parse_cfg<T: DeserializeOwned>(path: &Path, raw: &str) -> Result<T, String> {
        let fmt = ConfigFormat::from_path(path);
        if fmt.is_json() {
            let val = parse_config_str(Some(fmt.as_str()), raw).map_err(|e| {
                let detail = e.strip_prefix("invalid JSON5: ").unwrap_or(&e);
                format!("invalid JSON5 in {}: {detail}", path.display())
            })?;
            serde_json::from_value(val)
                .map_err(|e| format!("invalid JSON5 in {}: {e}", path.display()))
        } else {
            parse_toml_str(raw).map_err(|e| {
                let detail = e.strip_prefix("invalid TOML: ").unwrap_or(&e);
                format!("invalid TOML in {}: {detail}", path.display())
            })
        }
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
        let root = parse_cfg::<Value>(path, &raw)?;
        match lookup_config_value(&root, key) {
            None => Ok(T::default()),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
        }
    }


    fn os_config_dir() -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            std::env::home_dir().map(|h| h.join("Library/Application Support"))
        }
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA").filter(|s| !s.is_empty()).map(PathBuf::from)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            std::env::home_dir().map(|h| h.join(".config"))
        }
    }


    fn xdg(env: &str, fb: Option<PathBuf>, def: &str, sub: &str) -> PathBuf {
        std::env::var_os(env)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or(fb)
            .unwrap_or_else(|| PathBuf::from(def))
            .join(sub)
    }

    pub(crate) fn default_config_path() -> PathBuf {
        xdg("XDG_CONFIG_HOME", os_config_dir(), ".config", "impromptu/config.toml")
    }

    pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
        explicit
            .map(Path::to_path_buf)
            .or_else(|| Some(default_config_path()).filter(|p| p.exists()))
    }


    pub(crate) fn fold_lex_path(path: &Path, jail_root: Option<&Path>) -> Result<PathBuf, String> {
        let Some(root) = jail_root else {
            return Ok(fold_lexical_path(path));
        };
        let cr = std::fs::canonicalize(root).map_err(|e| format!("root: {e}"))?;
        let raw = path.to_string_lossy();
        let esc = || format!("Path '{raw}' escapes root");
        if path.is_absolute() && !path.starts_with(root) && !path.starts_with(&cr) {
            return Err(esc());
        }
        let rel = path.strip_prefix(root).or_else(|_| path.strip_prefix(&cr)).unwrap_or(path);
        let mut cur = cr.clone();
        let mut miss = false;
        for c in rel.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    if miss || cur == cr {
                        return Err(esc());
                    }
                    cur.pop();
                }
                Component::Normal(s) => {
                    cur.push(s);
                    if !miss {
                        match std::fs::symlink_metadata(&cur) {
                            Ok(_) => {
                                cur =
                                    std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                                if !cur.starts_with(&cr) {
                                    return Err(esc());
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::NotFound => miss = true,
                            Err(e) => return Err(format!("{raw}: {e}")),
                        }
                    }
                }
                _ => {}
            }
        }
        if !cur.starts_with(&cr) {
            return Err(esc());
        }
        Ok(cur)
    }


    #[cfg(unix)]
    pub(super) fn kill_process_group(pgid: u32) {
        let Ok(raw) = i32::try_from(pgid) else {
            return;
        };
        if raw <= 1 {
            return;
        }
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(raw),
            nix::sys::signal::Signal::SIGKILL,
        );
    }

    pub(crate) struct ChildProcessGroup {
        child: Option<Child>,
        pid: u32,
        kill_on_drop: bool,
    }

    impl ChildProcessGroup {
        pub(crate) fn spawn(mut cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt as _;
                cmd.process_group(0);
            }
            let child = cmd.spawn()?;
            let pid = child.id();
            Ok(Self { child: Some(child), pid, kill_on_drop })
        }

        pub(crate) fn take_std_pipes(
            &mut self,
        ) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
            let Some(child) = self.child.as_mut() else {
                return (None, None, None);
            };
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        }

        pub(crate) fn kill_group(&mut self) {
            #[cfg(unix)]
            kill_process_group(self.pid);
            if let Some(child) = self.child.as_mut() {
                if child.kill().is_err() {
                    let _ = child.try_wait();
                }
            }
            self.kill_on_drop = false;
        }

        pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            match self.child.as_mut() {
                Some(child) => child.try_wait(),
                None => Ok(None),
            }
        }

        pub(crate) fn wait(&mut self) -> io::Result<Option<ExitStatus>> {
            match self.child.as_mut() {
                Some(child) => child.wait().map(Some),
                None => Ok(None),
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
                let _ = self.wait();
            }
        }
    }

    const SENSITIVE_ENV_EXACT: &[&str] =
        &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
    const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
        "_KEY",
        "_APIKEY",
        "_TOKEN",
        "_TOKENS",
        "_SECRET",
        "_SECRETS",
        "_PASSWORD",
        "_PASS",
        "_PASSWD",
        "_AUTH",
        "_BEARER",
    ];
    const SENSITIVE_ENV_PREFIXES: &[&str] =
        &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
    const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

    pub(super) fn should_scrub_env_var(name: &str) -> bool {
        let u = name.trim().to_ascii_uppercase();
        !u.is_empty()
            && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
                || SENSITIVE_ENV_EXACT.contains(&u.as_str())
                || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
                || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
                || u.contains("_CREDENTIAL"))
    }

    /// Removes sensitive inherited parent environment variables from `cmd`.
    pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
        for (k, _) in std::env::vars_os() {
            if let Some(name) = k.to_str() {
                if should_scrub_env_var(name) {
                    cmd.env_remove(&k);
                }
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum CommandRunOutcome {
        Exited { code: i32, stdout: Vec<u8> },
        TimedOut,
        Cancelled,
    }

    fn spawn_pipe_reader<R>(pipe: Option<R>) -> tokio::task::JoinHandle<Vec<u8>>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut r) = pipe {
                let _ = r.read_to_end(&mut buf).await;
            }
            buf
        })
    }

    /// Runs `cmd` in its own process group with null stdin, bounded `timeout`, and optional
    /// `cancel`, reaping the group on cancel, timeout, exit, or future drop.
    pub(crate) async fn run_command_pgid(
        mut cmd: Command,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> io::Result<CommandRunOutcome> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut group = ChildProcessGroup::spawn(cmd, true)?;
        let (_stdin, stdout, stderr) = group.take_std_pipes();
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        let mut out_task = spawn_pipe_reader(stdout);
        let mut err_task = spawn_pipe_reader(stderr);

        let deadline = tokio::time::Instant::now() + timeout;
        let mut exit_code: Option<i32> = None;
        let mut outcome_kind: Option<CommandRunOutcome> = None;
        loop {
            if let Some(st) = group.try_wait()? {
                exit_code = Some(st.code().unwrap_or(1));
                break;
            }
            let cancelled = async {
                match cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                _ = cancelled => {
                    outcome_kind = Some(CommandRunOutcome::Cancelled);
                    break;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    outcome_kind = Some(CommandRunOutcome::TimedOut);
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }

        if let Some(kind) = outcome_kind {
            let _ = tokio::task::spawn_blocking(move || {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
            })
            .await;
            out_task.abort();
            err_task.abort();
            return Ok(kind);
        }

        // Reap any detached grandchildren remaining in this PGID after the leader exits.
        group.kill_group();
        group.disarm();
        let stdout = match tokio::time::timeout(Duration::from_millis(500), async {
            tokio::join!(&mut out_task, &mut err_task)
        })
        .await
        {
            Ok((o, _e)) => o.unwrap_or_default(),
            Err(_) => {
                out_task.abort();
                err_task.abort();
                Vec::new()
            }
        };
        Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout })
    }


    struct EffectiveManifestPolicy {
        allowed: CapabilitySet,
        allow_in_subagent: bool,
        emit_allow: Vec<String>,
        tables_allow: Vec<String>,
        read_tables: Vec<String>,
        write_tables: Vec<String>,
    }

    fn resolve_manifest_policy(
        manifest: &PluginManifest,
        policy: &PluginPolicyConfig,
    ) -> Result<EffectiveManifestPolicy, String> {
        let mc = &manifest.capabilities;
        let effective_allow: Vec<&str> = match &policy.allow {
            Some(explicit) => explicit.iter().map(String::as_str).collect(),
            None if policy.grant_manifest => mc.allow.iter().map(String::as_str).collect(),
            None => Vec::new(),
        };
        let pick_list = |explicit: &Option<Vec<String>>, fallback: &Vec<String>| match explicit {
            Some(v) => v.clone(),
            None if policy.grant_manifest => fallback.clone(),
            None => Vec::new(),
        };
        Ok(EffectiveManifestPolicy {
            allowed: CapabilitySet::from_strings(effective_allow)?,
            allow_in_subagent: policy
                .allow_in_subagent
                .unwrap_or(policy.grant_manifest && mc.allow_in_subagent),
            emit_allow: pick_list(&policy.emit_allow, &mc.emit_allow),
            tables_allow: pick_list(&policy.tables_allow, &mc.tables_allow),
            read_tables: pick_list(&policy.read_tables, &mc.read_tables),
            write_tables: pick_list(&policy.write_tables, &mc.write_tables),
        })
    }

    fn parse_manifest_scope(name: &str, raw: Option<&str>) -> Result<Option<String>, String> {
        raw.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| match s.to_ascii_lowercase().as_str() {
                "agent" => Ok("agent".to_string()),
                "store" => Ok("store".to_string()),
                other => Err(format!(
                    "invalid scope '{other}' in plugin '{name}' (expected 'agent' or 'store')"
                )),
            })
            .transpose()
    }

    fn resolve_theme_descriptor(
        plugin: &str,
        root_dir: &Path,
        decl: &ThemeDecl,
    ) -> Result<ThemeDescriptor, String> {
        resolve_theme_descriptor_with(plugin, root_dir, decl, fold_lex_path)
    }


    fn discover_colocated_skills(root_dir: &Path) -> Vec<PathBuf> {
        let skills_dir = root_dir.join("skills");
        if !skills_dir.is_dir() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&skills_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let sm = p.join("SKILL.md");
                if p.is_dir() && sm.is_file() {
                    if let Ok(folded) = fold_lex_path(&sm, Some(root_dir)) {
                        out.push(folded);
                    }
                }
            }
        }
        out.sort();
        out
    }

    fn collect_manifest_widgets(
        root_dir: &Path,
        items: Vec<WidgetDecl>,
    ) -> Result<Vec<WidgetDecl>, String> {
        let _ = root_dir;
        let mut out = Vec::new();
        let mut seen_kinds = BTreeSet::new();
        for w in items {
            if seen_kinds.insert(w.kind.clone()) {
                out.push(w);
            }
        }
        Ok(out)
    }

    fn collect_manifest_skills(
        root_dir: &Path,
        items: Vec<SkillItem>,
    ) -> Result<(Vec<PathBuf>, Vec<SkillDecl>), String> {
        if root_dir.as_os_str().is_empty() {
            // Embedded manifests without an on-disk plugin directory must not scan CWD `./skills`.
            let skills = items
                .into_iter()
                .filter_map(|item| match item {
                    SkillItem::Decl(s)
                        if s.path.as_deref().map(str::trim).is_none_or(str::is_empty) =>
                    {
                        Some(s)
                    }
                    _ => None,
                })
                .collect();
            return Ok((Vec::new(), skills));
        }
        let mut skill_paths = Vec::new();
        let mut seen_skill_paths = BTreeSet::new();
        let mut skills = Vec::new();
        for item in items {
            match item {
                SkillItem::Path(raw) => {
                    let p = fold_lex_path(Path::new(raw.trim()), Some(root_dir))?;
                    if seen_skill_paths.insert(p.clone()) {
                        skill_paths.push(p);
                    }
                }
                SkillItem::Decl(mut s) => {
                    if let Some(p) = s.path.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                        let abs = fold_lex_path(Path::new(p), Some(root_dir))?;
                        seen_skill_paths.insert(abs.clone());
                        s.path = Some(abs.display().to_string());
                    }
                    skills.push(s);
                }
            }
        }
        for p in discover_colocated_skills(root_dir) {
            if seen_skill_paths.insert(p.clone()) {
                skill_paths.push(p);
            }
        }
        Ok((skill_paths, skills))
    }

    fn collect_manifest_layouts(root_dir: &Path, items: Vec<LayoutItem>) -> Vec<LayoutDecl> {
        let mut layouts = Vec::new();
        let mut seen_layouts = BTreeSet::new();
        let mut seen_layout_paths = BTreeSet::new();
        for item in items {
            let decl = match item {
                LayoutItem::Path(raw) => {
                    let nm = Path::new(raw.trim())
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("layout")
                        .to_string();
                    LayoutDecl { name: nm, path: raw }
                }
                LayoutItem::Decl(d) => d,
            };
            if seen_layouts.insert(decl.name.clone()) {
                if let Ok(abs) = fold_lex_path(Path::new(decl.path.trim()), Some(root_dir)) {
                    seen_layout_paths.insert(abs);
                }
                layouts.push(decl);
            }
        }

        layouts
    }

    fn collect_manifest_themes(
        plugin: &str,
        root_dir: &Path,
        items: Vec<ThemeItem>,
    ) -> Result<Vec<ThemeDecl>, String> {
        let mut themes = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut seen_paths = BTreeSet::new();
        for item in items {
            let decl = match item {
                ThemeItem::Path(raw) => theme_decl_from_path(raw),
                ThemeItem::Decl(d) => d,
            };
            let desc = resolve_theme_descriptor(plugin, root_dir, &decl)?;
            if seen_ids.insert(decl.id.clone()) {
                seen_paths.insert(PathBuf::from(desc.entry));
                themes.push(decl);
            }
        }

        Ok(themes)
    }

    fn plugin_spec_from_manifest_with_colocated(
        name: &str,
        manifest: PluginManifest,
        root_dir: PathBuf,
        policy: &PluginPolicyConfig,
        scan_colocated: bool,
    ) -> Result<PluginSpec, String> {
        let name = validate_plugin_name(name)?;
        let eff = resolve_manifest_policy(&manifest, policy)?;
        let (cmd, cmd_overridden) = if let Some(ref override_cmd) = policy.cmd {
            let v = override_cmd.clone().into_vec();
            if v.is_empty() {
                return Err(format!("invalid [plugins.{name}].cmd: must not be empty"));
            }
            (v, true)
        } else {
            let mut cmd = manifest.cmd.map(CmdField::into_vec).unwrap_or_default();
            cmd.extend(manifest.args);
            (cmd, false)
        };
        let cwd = match manifest.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(rel) => fold_lex_path(Path::new(rel), Some(&root_dir))?,
            None => root_dir.clone(),
        };
        let mut env = manifest.env;
        env.extend(policy.env.clone());
        let mut callbacks = manifest.callbacks;
        callbacks.extend(manifest.events);
        for cb in &callbacks {
            validate_callback_decl(cb)?;
        }

        let (skill_paths, skills) = if scan_colocated || !manifest.skills.is_empty() {
            collect_manifest_skills(&root_dir, manifest.skills)?
        } else {
            (Vec::new(), Vec::new())
        };
        let widgets = if scan_colocated || !manifest.widgets.is_empty() {
            collect_manifest_widgets(&root_dir, manifest.widgets)?
        } else {
            Vec::new()
        };
        let layouts = if scan_colocated || !manifest.layouts.is_empty() {
            collect_manifest_layouts(&root_dir, manifest.layouts)
        } else {
            Vec::new()
        };
        let themes = if scan_colocated || !manifest.themes.is_empty() {
            collect_manifest_themes(&name, &root_dir, manifest.themes)?
        } else {
            Vec::new()
        };
        let rpc_version = manifest.rpc_version.unwrap_or(CORE_PLUGIN_RPC_VERSION);
        validate_rpc_version(&name, rpc_version)?;
        for (contract, ver) in &manifest.contracts {
            if *ver != CORE_PLUGIN_RPC_VERSION {
                return Err(format!(
                    "plugin '{name}' contract '{contract}' requires rpc_version={ver}, but host provides rpc_version={CORE_PLUGIN_RPC_VERSION}"
                ));
            }
        }
        let (tables, table_access) = validate_manifest_tables(&name, manifest.tables)?;
        validate_manifest_commands(&name, &manifest.commands)?;
        validate_manifest_objects(&name, &manifest.objects)?;
        if let Some(ref setup) = manifest.setup {
            validate_manifest_setup(&name, setup, &cmd, &env)?;
        }
        let scope = parse_manifest_scope(&name, manifest.scope.as_deref())?;

        let groups = validate_manifest_groups(&name, &manifest.groups)?;
        let eff_scope = if scope.as_deref() == Some("store") { "store" } else { "agent" };
        for g in &groups {
            if g.effective_scope(scope.as_deref()) == eff_scope {
                for cb in &g.callbacks {
                    if !callbacks.iter().any(|e| {
                        e.pattern == cb.pattern && e.mode == cb.mode && e.command == cb.command
                    }) {
                        callbacks.push(cb.clone());
                    }
                }
            }
        }

        Ok(PluginSpec {
            name,
            version: manifest.version,
            description: manifest.description,
            scope,
            kind: manifest.kind,
            default_enabled: manifest.default_enabled,
            pinned: manifest.pinned,
            rpc_version,
            contracts: manifest.contracts,
            root_dir,
            cmd,
            cmd_overridden,
            cwd,
            env,
            handshake: manifest.handshake,
            handshake_timeout_ms: manifest.handshake_timeout_ms,
            allowed: eff.allowed,
            allow_in_subagent: eff.allow_in_subagent,
            emit_allow: eff.emit_allow,
            requires: manifest.requires,
            emit_schemes: manifest
                .emit_schemes
                .into_iter()
                .map(|s| s.trim().trim_end_matches("://").to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            isolated_edge_kinds: manifest
                .isolated_edge_kinds
                .into_iter()
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect(),
            consumes: manifest.consumes,
            emits: manifest.emits,
            lifecycle_emits: manifest.lifecycle_emits,
            event_schemas: manifest.event_schemas,
            state_keys: manifest.state_keys,
            tables_allow: eff.tables_allow,
            read_tables: eff.read_tables,
            write_tables: eff.write_tables,
            tools: manifest.tools,
            callbacks,
            skill_paths,
            skills,
            widgets,
            commands: manifest.commands,
            objects: manifest.objects,
            layouts,
            themes,
            tables,
            table_access,
            models: manifest.models,
            groups,
            group_configs: BTreeMap::new(),
            group_config_error: None,
            host: HostContext::default(),
            config: Value::Null,
            has_background_source: false,
            setup: manifest.setup,
            scoped_secrets: Vec::new(),
            config_schema: manifest.config_schema,
        })
    }


    pub(crate) fn plugin_spec_from_manifest(
        name: &str,
        manifest: PluginManifest,
        root_dir: PathBuf,
        policy: &PluginPolicyConfig,
    ) -> Result<PluginSpec, String> {
        plugin_spec_from_manifest_with_colocated(name, manifest, root_dir, policy, false)
    }

    pub(crate) fn plugin_spec_from_manifest_toml(
        name: &str,
        raw_toml: &str,
        root_dir: PathBuf,
        policy: &PluginPolicyConfig,
    ) -> Result<PluginSpec, String> {
        let manifest: PluginManifest = parse_toml_str(raw_toml)?;
        plugin_spec_from_manifest(name, manifest, root_dir, policy)
    }

}
