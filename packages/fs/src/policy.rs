//! Decoupled `SafeFs` (`"safe_fs"`) filesystem safety policy `core::Plugin`.
//!
//! Enforces path/symlink jail roots, credential file/glob denylist, [`SearchScopePolicy`], and
//! opt-in `require_read_before_edit` (`state: r/w ["fs.read_set"]`) purely on `tool.call` and
//! `tool.done`. Disabling `SafeFs` leaves all 7 [`crate::Fs`] capability tools 100% functional on
//! any OS-accessible path.

use crate::contract::{
    EditArgs, GlobArgs, GrepArgs, ReadArgs, WatchArgs, TOOL_EDIT_FILE, TOOL_FS_LIST_WATCHES,
    TOOL_FS_UNWATCH, TOOL_FS_WATCH, TOOL_GLOB, TOOL_GREP, TOOL_READ_FILE,
};
use crate::dry_run::{fs_tool_door, FsDryRunRefusal};
use crate::fs::{
    canon, check_edit_preconditions, compile_glob, guard_scope, resolve_unjailed_path,
    verified_spill_file, SearchScopePolicy,
};
use crate::host_io::fold_jailed_path;
use crate::Fs;
use grep_regex::RegexMatcherBuilder;
use impromptu_core::tool::{
    check_sensitive_glob_pattern, fold_lex_path_pure, sensitive_reason, strip_home_prefix_pure,
    PathGuard,
};
use impromptu_core::agent::ToolCall;
use impromptu_core::{annotate_contract, err_if, Context, Func, Output, Plugin, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub const SAFE_FS_NAME: &str = "safe_fs";
pub const STATE_FS_READ_SET: &str = "fs.read_set";

#[derive(Default)]
struct CanonCache {
    cwd: Option<Option<PathBuf>>,
    entries: HashMap<PathBuf, Option<PathBuf>>,
}

impl CanonCache {
    fn canonicalize(&mut self, path: &Path) -> Option<PathBuf> {
        if let Some(hit) = self.entries.get(path) {
            return hit.clone();
        }
        let res = std::fs::canonicalize(path).ok();
        self.entries.insert(path.to_path_buf(), res.clone());
        res
    }

    fn best_effort(&mut self, path: &Path) -> PathBuf {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(cwd) = self
            .cwd
            .get_or_insert_with(|| std::env::current_dir().ok())
            .as_deref()
        {
            cwd.join(path)
        } else {
            path.to_path_buf()
        };
        let lex = fold_lex_path_pure(&abs);
        if let Some(canon) = self.canonicalize(&lex) {
            return canon;
        }
        lex.ancestors()
            .skip(1)
            .find_map(|anc| {
                let base = self.canonicalize(anc)?;
                let tail = lex.strip_prefix(anc).ok()?;
                Some(base.join(tail))
            })
            .unwrap_or(lex)
    }
}

fn strip_home_prefix(raw: &str) -> (&str, Option<PathBuf>) {
    let t = raw.trim();
    let rest = strip_home_prefix_pure(raw);
    if rest.len() == t.len() && rest == t {
        return (t, None);
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let expanded = home.map(|h| if rest.is_empty() { h } else { h.join(rest) });
    (rest, expanded)
}

fn deny_path(raw: &str, reason: &str) -> String {
    format!("Security policy blocked access to '{raw}': {reason}")
}

fn check_credential_path_cached(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
    cache: &mut CanonCache,
) -> Result<(), String> {
    let (stripped, expanded) = strip_home_prefix(raw);
    for cand in [Some(Path::new(raw)), Some(Path::new(stripped)), expanded.as_deref(), Some(resolved)]
        .into_iter()
        .flatten()
    {
        if let Some(reason) = sensitive_reason(cand) {
            return Err(deny_path(raw, &reason));
        }
    }
    let canon_resolved = cache.best_effort(resolved);
    if let Some(reason) = sensitive_reason(&canon_resolved) {
        return Err(deny_path(raw, &reason));
    }
    if let Some(ref exp) = expanded {
        if exp.as_path() != resolved {
            if let Some(reason) = sensitive_reason(&cache.best_effort(exp)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    if let Some(r) = root {
        let joined = if Path::new(stripped).is_absolute() {
            PathBuf::from(stripped)
        } else {
            r.join(stripped)
        };
        if joined.as_path() != resolved && expanded.as_deref() != Some(joined.as_path()) {
            if let Some(reason) = sensitive_reason(&cache.best_effort(&joined)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    Ok(())
}

/// Filesystem-resolving [`impromptu_core::tool::PathGuard`] for `packages/fs`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsPathGuard;

impl PathGuard for FsPathGuard {
    fn check_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        check_credential_path_cached(raw, resolved, root, &mut CanonCache::default())
    }

    fn check_jailed_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        let mut cache = CanonCache::default();
        check_credential_path_cached(raw, resolved, root, &mut cache)?;
        if let Some(r) = root {
            let canon = cache.best_effort(resolved);
            let cr = cache.best_effort(r);
            if !canon.starts_with(&cr) {
                return Err(deny_path(
                    raw,
                    &format!("symlink target '{}' escapes root '{}'", canon.display(), cr.display()),
                ));
            }
        }
        Ok(())
    }

    fn is_sensitive_entry(&self, path: &Path) -> bool {
        sensitive_reason(path).is_some()
            || std::fs::symlink_metadata(path).is_ok_and(|m| {
                m.file_type().is_symlink()
                    && std::fs::canonicalize(path).is_ok_and(|c| sensitive_reason(&c).is_some())
            })
    }
}

pub(crate) fn check_credential_path(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
) -> Result<(), String> {
    FsPathGuard.check_credential_path(raw, resolved, root)
}

pub(crate) fn check_jailed_credential_path(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
) -> Result<(), String> {
    FsPathGuard.check_jailed_credential_path(raw, resolved, root)
}

pub(crate) fn is_sensitive_entry(path: &Path) -> bool {
    FsPathGuard.is_sensitive_entry(path)
}

fn default_true() -> bool {
    true
}

/// Decoupled agent-scope filesystem safety policy `core::Plugin` (`"safe_fs"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SafeFs {
    /// Allowed filesystem root directories. Empty disables root jailing.
    pub jail_roots: Vec<PathBuf>,
    /// Optional base directory used to resolve relative paths when checking calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
    /// Optional verified tool-output spill directory exempted for `read_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_dir: Option<PathBuf>,
    /// Block credential files (`.env`, private keys, cloud tokens) and sensitive glob patterns.
    #[serde(default = "default_true")]
    pub deny_credentials: bool,
    /// Broad-directory refusal rules for `glob` and `grep`.
    pub search_scope: SearchScopePolicy,
    /// When `true`, `edit_file` on an already-existing file requires a prior `read_file` recorded
    /// in `state` under [`STATE_FS_READ_SET`].
    #[serde(default)]
    pub require_read_before_edit: bool,
}

impl Default for SafeFs {
    fn default() -> Self {
        Self {
            jail_roots: Vec::new(),
            working_dir: None,
            spill_dir: None,
            deny_credentials: true,
            search_scope: SearchScopePolicy::default(),
            require_read_before_edit: false,
        }
    }
}

impl SafeFs {
    pub fn in_dir(root: impl Into<PathBuf>) -> Self {
        let r = root.into();
        Self {
            jail_roots: vec![r.clone()],
            working_dir: Some(r),
            ..Self::default()
        }
    }

    pub fn from_fs(fs: &Fs) -> Self {
        let jail_roots = fs.root_dir.iter().cloned().collect();
        Self {
            jail_roots,
            working_dir: fs.root_dir.clone(),
            spill_dir: fs.spill_dir.clone(),
            deny_credentials: true,
            search_scope: fs.search_scope.clone(),
            require_read_before_edit: false,
        }
    }

    pub fn from_fs_and_config(fs: &Fs, cfg: Option<&Value>) -> Result<Self, String> {
        let mut policy = Self::from_fs(fs);
        if let Some(val) = cfg {
            policy.apply_config(val)?;
        }
        Ok(policy)
    }

    pub fn apply_config(&mut self, cfg: &Value) -> Result<(), String> {
        let Some(obj) = cfg.as_object() else {
            return Ok(());
        };
        if let Some(v) = obj.get("jail_roots") {
            let roots: Vec<PathBuf> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.jail_roots: {e}"))?;
            self.jail_roots = roots;
        }
        if let Some(v) = obj.get("working_dir").filter(|v| !v.is_null()) {
            let wd: PathBuf = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.working_dir: {e}"))?;
            self.working_dir = Some(wd);
        }
        if let Some(v) = obj.get("spill_dir").filter(|v| !v.is_null()) {
            let sd: PathBuf = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.spill_dir: {e}"))?;
            self.spill_dir = Some(sd);
        }
        if let Some(v) = obj.get("deny_credentials") {
            self.deny_credentials = v
                .as_bool()
                .ok_or_else(|| "invalid safe_fs.deny_credentials: expected boolean".to_string())?;
        }
        if let Some(v) = obj.get("require_read_before_edit") {
            self.require_read_before_edit = v.as_bool().ok_or_else(|| {
                "invalid safe_fs.require_read_before_edit: expected boolean".to_string()
            })?;
        }
        if let Some(v) = obj.get("search_scope") {
            self.search_scope = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.search_scope: {e}"))?;
        }
        if let Some(v) = obj.get("blocked_roots") {
            self.search_scope.blocked_roots = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.blocked_roots: {e}"))?;
        }
        if let Some(v) = obj.get("blocked_markers") {
            self.search_scope.blocked_markers = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.blocked_markers: {e}"))?;
        }
        if let Some(v) = obj.get("max_top_level_subdirs") {
            self.search_scope.max_top_level_subdirs = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_fs.max_top_level_subdirs: {e}"))?;
        }
        Ok(())
    }

    pub fn with_jail_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.jail_roots = roots;
        self
    }

    pub fn with_spill_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.spill_dir = Some(dir.into());
        self
    }

    pub fn with_deny_credentials(mut self, deny: bool) -> Self {
        self.deny_credentials = deny;
        self
    }

    pub fn with_search_scope(mut self, scope: SearchScopePolicy) -> Self {
        self.search_scope = scope;
        self
    }

    pub fn with_blocked_search_roots(mut self, roots: Vec<String>) -> Self {
        self.search_scope.blocked_roots = roots;
        self
    }

    pub fn with_blocked_search_markers(mut self, markers: Vec<String>) -> Self {
        self.search_scope.blocked_markers = markers;
        self
    }

    pub fn with_max_top_level_subdirs(mut self, max: usize) -> Self {
        self.search_scope.max_top_level_subdirs = max;
        self
    }

    pub fn with_require_read_before_edit(mut self, require: bool) -> Self {
        self.require_read_before_edit = require;
        self
    }

    /// Returns a child copy rebound to a `Spawn`-provisioned workspace root
    /// (`trusted["workspace_cwd"]`), replacing any configured jail roots with `[workspace_cwd]`
    /// and updating `working_dir` without mutating the parent [`SafeFs`].
    pub fn rebound_to_workspace(&self, workspace_cwd: &Path) -> Self {
        let mut next = self.clone();
        next.working_dir = Some(workspace_cwd.to_path_buf());
        if !next.jail_roots.is_empty() {
            next.jail_roots = vec![workspace_cwd.to_path_buf()];
        }
        next
    }

    /// Resolves the per-call [`SafeFs`] for `inp`: rebinds `jail_roots` only for a genuine
    /// provisioned `trusted["workspace_cwd"]`, and shifts `working_dir` only (preserving
    /// `jail_roots` intact) for an explicit caller `trusted["spawn_cwd"]`.
    pub(crate) fn for_input(&self, inp: &impromptu_core::Input) -> Self {
        let mut next = match crate::fs::ctx_workspace_cwd(inp) {
            Some(wd) => self.rebound_to_workspace(&wd),
            None => self.clone(),
        };
        if let Some(sc) = crate::fs::ctx_spawn_cwd(inp) {
            next.working_dir = Some(sc);
        }
        next
    }

    fn effective_base(&self) -> Option<&Path> {
        self.working_dir
            .as_deref()
            .or_else(|| self.jail_roots.first().map(PathBuf::as_path))
    }

    pub fn resolve_jailed_path(&self, raw: &str, allow_spill: bool) -> Result<PathBuf, String> {
        err_if(raw.trim().is_empty(), "file_path must not be empty")?;
        if self.jail_roots.is_empty() {
            return resolve_unjailed_path(self.working_dir.as_deref(), raw);
        }
        let mut last_err = None;
        for root in &self.jail_roots {
            let target = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                match self.working_dir.as_deref() {
                    Some(wd) if wd != root.as_path() => wd.join(raw),
                    _ => PathBuf::from(raw),
                }
            };
            match fold_jailed_path(&target, root) {
                Ok(p) => return Ok(p),
                Err(e) => last_err = Some(e),
            }
        }
        if allow_spill && Path::new(raw).is_absolute() {
            if let Some(cp) = verified_spill_file(Path::new(raw), self.spill_dir.as_deref()) {
                return Ok(cp);
            }
        }
        Err(last_err.unwrap_or_else(|| format!("Path '{raw}' escapes root")))
    }

    pub fn check_symlink_containment(
        &self,
        raw: &str,
        path: &Path,
        allow_spill: bool,
    ) -> Result<(), String> {
        self.check_symlink_containment_depth(raw, path, allow_spill, 0)
    }

    fn check_symlink_containment_depth(
        &self,
        raw: &str,
        path: &Path,
        allow_spill: bool,
        depth: u8,
    ) -> Result<(), String> {
        if depth > 40 {
            return Err(format!(
                "Security policy blocked access to '{raw}': too many levels of symbolic links"
            ));
        }
        if self.jail_roots.is_empty() {
            return Ok(());
        }
        // Walk up `path.ancestors()` to the deepest existing ancestor, canonicalize it (resolving
        // any intermediate symlink such as `<jail>/link -> /outside`), and re-append all trailing
        // non-existent components with lexical `.` / `..` normalization so multi-level creates
        // like `link/newdir/file.txt` cannot escape `jail_roots`.
        let target = if path.exists() {
            canon(path)
        } else {
            let mut existing: Option<(&Path, Vec<std::ffi::OsString>)> = None;
            let mut cur = path;
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            loop {
                if !cur.as_os_str().is_empty() {
                    if let Ok(meta) = std::fs::symlink_metadata(cur) {
                        if meta.file_type().is_symlink() && !cur.exists() {
                            // Dangling symlink pointing at a non-existent path (possibly outside
                            // `jail_roots`, e.g. `<jail>/dangling -> /outside/newdir`): resolve
                            // the link target relative to `cur.parent()` and continue walking up!
                            if let Ok(link_target) = std::fs::read_link(cur) {
                                let base = cur.parent().unwrap_or_else(|| Path::new("/"));
                                let expanded = if link_target.is_absolute() {
                                    link_target
                                } else {
                                    base.join(link_target)
                                };
                                let mut rebuilt = expanded;
                                for c in tail.iter().rev() {
                                    rebuilt.push(c);
                                }
                                return self.check_symlink_containment_depth(
                                    raw,
                                    &rebuilt,
                                    allow_spill,
                                    depth + 1,
                                );
                            }
                        }
                        if cur.exists() {
                            existing = Some((cur, tail));
                            break;
                        }
                    }
                }
                match (cur.parent(), cur.file_name()) {
                    (Some(parent), Some(name)) => {
                        tail.push(name.to_os_string());
                        cur = parent;
                    }
                    (Some(parent), None) if parent != cur => {
                        // Preserve `..` segments when `file_name()` returns `None`.
                        if let Some(std::path::Component::ParentDir) = cur.components().next_back()
                        {
                            tail.push(std::ffi::OsString::from(".."));
                        }
                        cur = parent;
                    }
                    _ => break,
                }
            }
            let Some((anc, mut rest)) = existing else {
                return Err(format!(
                    "Security policy blocked access to '{raw}': path has no existing ancestor inside '{}'",
                    canon(&self.jail_roots[0]).display()
                ));
            };
            let mut resolved = canon(anc);
            rest.reverse();
            for comp in rest {
                if comp == "." {
                    continue;
                } else if comp == ".." {
                    resolved.pop();
                } else {
                    resolved.push(comp);
                }
            }
            resolved
        };
        let contained = self.jail_roots.iter().any(|r| target.starts_with(canon(r)));
        let spill_ok = allow_spill && verified_spill_file(path, self.spill_dir.as_deref()).is_some();
        if !contained && !spill_ok {
            return Err(format!(
                "Security policy blocked access to '{raw}': symlink target '{}' escapes root '{}'",
                target.display(),
                canon(&self.jail_roots[0]).display()
            ));
        }
        Ok(())
    }

    pub fn check_credentials(
        &self,
        raw: &str,
        resolved: &Path,
        jail: Option<&Path>,
    ) -> Result<(), String> {
        if !self.deny_credentials {
            return Ok(());
        }
        check_jailed_credential_path(raw, resolved, jail)
    }

    pub fn check_glob_pattern(&self, pattern: &str, tool: &str) -> Result<(), String> {
        if !self.deny_credentials {
            return Ok(());
        }
        check_sensitive_glob_pattern(pattern, tool)
    }

    /// Returns `true` when `path` may be surfaced during recursive `glob`/`grep` walks.
    pub fn allows_walk_entry(&self, path: &Path, is_file: bool) -> bool {
        if self.deny_credentials && is_sensitive_entry(path) {
            return false;
        }
        if is_file && !self.jail_roots.is_empty() {
            let cp = canon(path);
            if !self.jail_roots.iter().any(|r| cp.starts_with(canon(r))) {
                return false;
            }
        }
        true
    }

    pub fn normalized_read_key(&self, raw: &str) -> Option<String> {
        let resolved = resolve_unjailed_path(self.effective_base(), raw).ok()?;
        Some(canon(&resolved).to_string_lossy().into_owned())
    }

    /// Evaluates `SafeFs` against `call` without performing any filesystem mutations.
    pub fn would_refuse_with_reads(
        &self,
        call: &ToolCall,
        read_set: Option<&BTreeSet<String>>,
    ) -> FsDryRunRefusal {
        let mut checks = Vec::new();
        let mut reasons = Vec::new();
        let door = fs_tool_door(&call.name);
        let primary_jail = self.jail_roots.first().map(PathBuf::as_path);

        match call.name.as_str() {
            TOOL_READ_FILE => {
                checks.push("fs_read_guard".into());
                match serde_json::from_value::<ReadArgs>(call.args.clone()) {
                    Ok(a) => {
                        if let Err(e) = self.check_credentials(&a.file_path, Path::new(&a.file_path), None)
                            .and_then(|()| self.resolve_jailed_path(&a.file_path, true))
                            .and_then(|path| {
                                self.check_credentials(&a.file_path, &path, None)?;
                                self.check_symlink_containment(&a.file_path, &path, true)
                            })
                        {
                            reasons.push(e);
                        }
                    }
                    Err(e) => reasons.push(format!("invalid read_file args: {e}")),
                }
            }
            TOOL_EDIT_FILE => {
                checks.push("fs_edit_guard".into());
                match serde_json::from_value::<EditArgs>(call.args.clone()) {
                    Ok(a) => match self.resolve_jailed_path(&a.file_path, false) {
                        Ok(p) => {
                            if let Err(e) = self
                                .check_credentials(&a.file_path, &p, primary_jail)
                                .and_then(|()| {
                                    self.check_symlink_containment(&a.file_path, &p, false)
                                })
                                .and_then(|()| check_edit_preconditions(&a))
                            {
                                reasons.push(e);
                            } else if self.require_read_before_edit && p.exists() {
                                let key = canon(&p).to_string_lossy().into_owned();
                                if !read_set.is_some_and(|s| s.contains(&key)) {
                                    reasons.push(format!(
                                        "SafeFs policy blocked edit_file on '{}': read_file must be called before editing an existing file",
                                        a.file_path
                                    ));
                                }
                            }
                        }
                        Err(e) => {
                            if self.deny_credentials {
                                if let Err(ce) =
                                    check_jailed_credential_path(&a.file_path, Path::new(&a.file_path), None)
                                {
                                    reasons.push(ce);
                                } else {
                                    reasons.push(e);
                                }
                            } else {
                                reasons.push(e);
                            }
                        }
                    },
                    Err(e) => reasons.push(format!("invalid edit_file args: {e}")),
                }
            }
            TOOL_GLOB => {
                checks.push("fs_search_guard".into());
                match serde_json::from_value::<GlobArgs>(call.args.clone()) {
                    Ok(a) => {
                        if let Err(e) = self
                            .check_glob_pattern(&a.pattern, TOOL_GLOB)
                            .and_then(|()| compile_glob(&a.pattern).map(|_| ()))
                        {
                            reasons.push(e);
                        } else {
                            let raw = a.path.as_deref().unwrap_or(".");
                            match self.resolve_jailed_path(raw, false) {
                                Ok(base) => {
                                    if let Err(e) = self
                                        .check_credentials(raw, &base, primary_jail)
                                        .and_then(|()| {
                                            self.check_symlink_containment(raw, &base, false)
                                        })
                                        .and_then(|()| {
                                            guard_scope(&base, &self.search_scope, TOOL_GLOB)
                                        })
                                    {
                                        reasons.push(e);
                                    }
                                }
                                Err(e) => reasons.push(e),
                            }
                        }
                    }
                    Err(e) => reasons.push(format!("invalid glob args: {e}")),
                }
            }
            TOOL_GREP => {
                checks.push("fs_search_guard".into());
                match serde_json::from_value::<GrepArgs>(call.args.clone()) {
                    Ok(a) => {
                        let pre = err_if(a.pattern.is_empty(), "grep pattern must not be empty")
                            .and_then(|()| {
                                a.glob.as_deref().map_or(Ok(()), |g| {
                                    self.check_glob_pattern(g, TOOL_GREP)
                                        .and_then(|()| compile_glob(g).map(|_| ()))
                                })
                            })
                            .and_then(|()| {
                                RegexMatcherBuilder::new()
                                    .case_insensitive(a.case_insensitive)
                                    .build(&a.pattern)
                                    .map(|_| ())
                                    .map_err(|e| format!("Invalid regex: {e}"))
                            });
                        if let Err(e) = pre {
                            reasons.push(e);
                        } else {
                            let raw = a.path.as_deref().unwrap_or(".");
                            match self.resolve_jailed_path(raw, false) {
                                Ok(base) => {
                                    if let Err(e) = self
                                        .check_credentials(raw, &base, primary_jail)
                                        .and_then(|()| {
                                            self.check_symlink_containment(raw, &base, false)
                                        })
                                        .and_then(|()| {
                                            guard_scope(&base, &self.search_scope, TOOL_GREP)
                                        })
                                    {
                                        reasons.push(e);
                                    }
                                }
                                Err(e) => reasons.push(e),
                            }
                        }
                    }
                    Err(e) => reasons.push(format!("invalid grep args: {e}")),
                }
            }
            TOOL_FS_WATCH => {
                checks.push("fs_watch_guard".into());
                match serde_json::from_value::<WatchArgs>(call.args.clone()) {
                    Ok(a) => match self.resolve_jailed_path(&a.path, false) {
                        Ok(p) => {
                            if let Err(e) = self
                                .check_credentials(&a.path, &p, primary_jail)
                                .and_then(|()| self.check_symlink_containment(&a.path, &p, false))
                            {
                                reasons.push(e);
                            }
                        }
                        Err(e) => reasons.push(e),
                    },
                    Err(e) => reasons.push(format!("invalid fs_watch args: {e}")),
                }
            }
            TOOL_FS_UNWATCH | TOOL_FS_LIST_WATCHES => {}
            _ => return FsDryRunRefusal::default(),
        }

        FsDryRunRefusal {
            refused: !reasons.is_empty(),
            checks,
            reasons,
            door: Some(door),
        }
    }

    pub fn would_refuse(&self, call: &ToolCall) -> FsDryRunRefusal {
        self.would_refuse_with_reads(call, None)
    }

    pub fn check_call(
        &self,
        call: &ToolCall,
        read_set: Option<&BTreeSet<String>>,
    ) -> Result<(), String> {
        self.would_refuse_with_reads(call, read_set).into_result()
    }

    pub fn check_watch_path(&self, raw_path: &str) -> Result<(), String> {
        let primary_jail = self.jail_roots.first().map(PathBuf::as_path);
        let p = self.resolve_jailed_path(raw_path, false)?;
        self.check_credentials(raw_path, &p, primary_jail)?;
        self.check_symlink_containment(raw_path, &p, false)
    }

    pub fn record_read_done(&self, payload: &Value, prev: Option<Value>) -> Option<Value> {
        if !payload.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        let call = payload.get("call")?;
        if call.get("name").and_then(Value::as_str) != Some(TOOL_READ_FILE) {
            return None;
        }
        let raw = call.get("args")?.get("file_path")?.as_str()?;
        let key = self.normalized_read_key(raw)?;
        let mut set = decode_read_set(prev.as_ref());
        if !set.insert(key) {
            return None;
        }
        Some(json!(set))
    }
}

pub fn decode_read_set(val: Option<&Value>) -> BTreeSet<String> {
    val.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

pub fn parse_tool_call_payload(payload: &Value) -> Option<ToolCall> {
    let target = payload.get("call").filter(|v| v.is_object()).unwrap_or(payload);
    let name = target.get("name")?.as_str()?;
    Some(ToolCall {
        id: target
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        name: name.to_string(),
        args: target.get("args").cloned().unwrap_or_else(|| json!({})),
        signature: None,
    })
}

async fn load_state_read_set(state: &Option<StateFn>) -> BTreeSet<String> {
    let Some(sf) = state else {
        return BTreeSet::new();
    };
    let val = sf(STATE_FS_READ_SET.to_string()).await.ok().flatten();
    decode_read_set(val.as_ref())
}

impl Plugin for SafeFs {
    fn name(&self) -> &str {
        SAFE_FS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_core::tool::ContextToolExt as _;
        ctx.extensions.insert(self.clone());
        if !self.jail_roots.is_empty() {
            let roots: Vec<String> =
                self.jail_roots.iter().map(|r| canon(r).to_string_lossy().into_owned()).collect();
            ctx.set_trusted("fs_jail_roots", serde_json::json!(roots));
        }

        let policy_before = self.clone();
        let before = annotate_contract(
            Func::on("safe_fs.before", ["tool.call"], move |inp, state| {
                let ws_cwd = crate::fs::ctx_workspace_cwd(&inp);
                let parent_ws_base = policy_before.effective_base().map(canon);
                let policy = policy_before.for_input(&inp);
                async move {
                    let Some(call) = parse_tool_call_payload(inp.payload()) else {
                        return Ok(Output::default());
                    };
                    if !matches!(
                        call.name.as_str(),
                        TOOL_READ_FILE
                            | TOOL_EDIT_FILE
                            | TOOL_GLOB
                            | TOOL_GREP
                            | TOOL_FS_WATCH
                            | TOOL_FS_UNWATCH
                            | TOOL_FS_LIST_WATCHES
                    ) {
                        return Ok(Output::default());
                    }
                    let reads = if policy.require_read_before_edit && call.name == TOOL_EDIT_FILE {
                        let mut set = load_state_read_set(&state).await;
                        if let (Some(ref wd), Some(ref pbase)) = (&ws_cwd, &parent_ws_base) {
                            let cwd_canon = canon(wd);
                            let rebased: Vec<String> = set
                                .iter()
                                .filter_map(|p| {
                                    Path::new(p)
                                        .strip_prefix(pbase)
                                        .ok()
                                        .map(|rel| canon(&cwd_canon.join(rel)).to_string_lossy().into_owned())
                                })
                                .collect();
                            set.extend(rebased);
                        }
                        Some(set)
                    } else {
                        None
                    };
                    policy.check_call(&call, reads.as_ref())?;
                    Ok(Output::default())
                }
            })
            .with_priority(-50),
            "Enforces filesystem jail roots, credential denylist, search scope, and read-before-edit.",
            &[],
            &[STATE_FS_READ_SET],
            &[],
            &["fs"],
        );
        ctx.func(before);

        let policy_after = self.clone();
        let after = annotate_contract(
            Func::on("safe_fs.after", ["tool.done"], move |inp, state| {
                let policy = policy_after.for_input(&inp);
                async move {
                    let is_read_ok = inp
                        .payload()
                        .get("ok")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        && inp
                            .payload()
                            .get("call")
                            .and_then(|c| c.get("name"))
                            .and_then(Value::as_str)
                            == Some(TOOL_READ_FILE);
                    if !is_read_ok {
                        return Ok(Output::default());
                    }
                    let prev = match state {
                        Some(sf) => sf(STATE_FS_READ_SET.to_string()).await.ok().flatten(),
                        None => None,
                    };
                    let mut out = Output::default();
                    if let Some(next) = policy.record_read_done(inp.payload(), prev) {
                        out.state_patch.insert(STATE_FS_READ_SET.to_string(), Some(next));
                    }
                    Ok(out)
                }
            }),
            "Tracks read_file paths in fs.read_set for SafeFs require_read_before_edit.",
            &[],
            &[STATE_FS_READ_SET],
            &[STATE_FS_READ_SET],
            &["fs"],
        );
        ctx.func(after);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::contract::{TOOL_EDIT_FILE, TOOL_READ_FILE};
    use serde_json::json;

    #[test]
    fn r1_p0_safe_fs_blocks_multilevel_nonexistent_path_under_escaping_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let jail = tmp.path().join("jail");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&jail).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = jail.join("symlink_out");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let policy = SafeFs::default().with_jail_roots(vec![jail.clone()]);

        for (tool, rel) in [
            (TOOL_EDIT_FILE, "symlink_out/new_sub/file.txt"),
            (TOOL_EDIT_FILE, "symlink_out/a/b/c/pwn.txt"),
            (TOOL_EDIT_FILE, "symlink_out/a/b/../pwn.txt"),
            (TOOL_READ_FILE, "symlink_out/new_sub/file.txt"),
        ] {
            let full = jail.join(rel);
            let args = if tool == TOOL_READ_FILE {
                json!({ "file_path": full.to_string_lossy() })
            } else {
                json!({ "file_path": full.to_string_lossy(), "new_string": "pwn" })
            };
            let err = policy
                .check_call(
                    &ToolCall {
                        id: "c1".into(),
                        name: tool.into(),
                        args,
                        signature: None,
                    },
                    None,
                )
                .expect_err(&format!("{tool} on {rel} must be blocked by SafeFs jail"));
            assert!(
                err.contains("symlink") || err.contains("jail") || err.contains("outside"),
                "unexpected error for {rel}: {err}"
            );
        }
        assert!(!outside.join("new_sub").exists());

        // Legitimate multi-level non-existent path strictly inside `jail` succeeds.
        let ok_path = jail.join("fresh_sub/deeper/file.txt");
        policy
            .check_call(
                &ToolCall {
                    id: "c2".into(),
                    name: TOOL_EDIT_FILE.into(),
                    args: json!({ "file_path": ok_path.to_string_lossy(), "new_string": "ok" }),
                    signature: None,
                },
                None,
            )
            .expect("legitimate in-jail multi-level new path allowed");

        // `FsPathGuard` via `core::tool::PathGuard` blocks credential symlinks too.
        let cred_link = jail.join("alias.txt");
        let secret = jail.join(".env");
        std::fs::write(&secret, b"SECRET=1").unwrap();
        std::os::unix::fs::symlink(&secret, &cred_link).unwrap();
        let guard: &dyn PathGuard = &FsPathGuard;
        assert!(guard.is_sensitive_entry(&cred_link));
        assert!(guard.check_jailed_credential_path("alias.txt", &cred_link, Some(&jail)).is_err());
    }
}
