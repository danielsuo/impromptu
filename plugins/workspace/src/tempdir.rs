//! [`TempDir`] (`"tempdir"`) universal fallback workspace backend with SHA-256 baseline manifests.

use crate::backend::{
    allocate_workspace_id, now_epoch_ms, truncate_utf8, validate_rel_path, validate_workspace_id,
    WorkspaceBackend, WorkspaceCreateReq, WorkspaceDiff, WorkspaceDiffReq, WorkspaceError,
    WorkspaceInfo, WorkspaceIntegrateResult, WorkspaceListReq, WorkspaceMergeReq, WorkspaceSyncReq,
    DEFAULT_MAX_COPY_BYTES,
};
use crate::registry::WorkspaceRegistry;
use async_trait::async_trait;
use impromptu_core::config::write_file_atomic;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

pub const BACKEND_TEMPDIR: &str = "tempdir";
const SKIPPED_DIRS: &[&str] = &[".git", "target", "node_modules"];
const META_BASELINE_DIR: &str = "baseline_dir";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BaselineEntry {
    sha256: String,
    size: u64,
    executable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    symlink_target: Option<String>,
}

impl BaselineEntry {
    fn is_symlink(&self) -> bool {
        self.symlink_target.is_some()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BaselineManifest {
    files: BTreeMap<String, BaselineEntry>,
}

/// Directory-backed workspace creating `<root>/temp/<id>` with a sidecar SHA-256 baseline manifest.
#[derive(Debug, Clone)]
pub struct TempDir {
    max_copy_bytes: u64,
}

impl Default for TempDir {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_COPY_BYTES)
    }
}

impl TempDir {
    pub fn new(max_copy_bytes: u64) -> Self {
        Self { max_copy_bytes }
    }

    fn baseline_dir_for(root: &Path, id: &str) -> Result<PathBuf, WorkspaceError> {
        let valid = validate_workspace_id(id)?;
        Ok(root.join("temp_baselines").join(valid))
    }

    fn baseline_dir_from_ws(ws: &WorkspaceInfo) -> Result<PathBuf, WorkspaceError> {
        if let Some(raw) = ws.meta.get(META_BASELINE_DIR).and_then(|v| v.as_str()) {
            return Ok(PathBuf::from(raw));
        }
        let temp_parent = ws.path.parent().ok_or_else(|| {
            WorkspaceError::InvalidInput("tempdir path has no parent directory".into())
        })?;
        let root = temp_parent.parent().ok_or_else(|| {
            WorkspaceError::InvalidInput("tempdir path has no workspace root".into())
        })?;
        Self::baseline_dir_for(root, &ws.id)
    }

    fn manifest_path(baseline_dir: &Path) -> PathBuf {
        baseline_dir.join("manifest.json")
    }

    fn snapshot_root(baseline_dir: &Path) -> PathBuf {
        baseline_dir.join("files")
    }

    fn save_manifest(
        baseline_dir: &Path,
        manifest: &BaselineManifest,
    ) -> Result<(), WorkspaceError> {
        let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to serialize baseline manifest: {e}"),
        })?;
        write_file_atomic(&Self::manifest_path(baseline_dir), &bytes)
            .map_err(|message| WorkspaceError::Exec { backend: BACKEND_TEMPDIR.into(), message })
    }

    fn load_manifest(baseline_dir: &Path) -> Result<BaselineManifest, WorkspaceError> {
        let path = Self::manifest_path(baseline_dir);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("corrupt baseline manifest {}: {e}", path.display()),
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(BaselineManifest::default()),
            Err(e) => Err(WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to read {}: {e}", path.display()),
            }),
        }
    }

    fn manifest_digest(manifest: &BaselineManifest) -> String {
        let mut h = Sha256::new();
        for (path, entry) in &manifest.files {
            h.update(path.as_bytes());
            h.update([0]);
            h.update(entry.sha256.as_bytes());
            h.update([u8::from(entry.executable), u8::from(entry.is_symlink())]);
            if let Some(ref target) = entry.symlink_target {
                h.update([0]);
                h.update(target.as_bytes());
            }
            h.update([b'\n']);
        }
        hex::encode(h.finalize())
    }

    fn copy_tree_with_baseline(
        &self,
        source: &Path,
        dest: &Path,
        snapshot_dir: &Path,
    ) -> Result<BaselineManifest, WorkspaceError> {
        let mut manifest = BaselineManifest::default();
        let mut total_bytes: u64 = 0;
        let mut stack: Vec<PathBuf> = vec![PathBuf::new()];
        while let Some(rel_dir) = stack.pop() {
            let cur = source.join(&rel_dir);
            let mut children: Vec<(String, PathBuf)> = Vec::new();
            let entries = fs::read_dir(&cur).map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to read {}: {e}", cur.display()),
            })?;
            for entry in entries {
                let entry = entry.map_err(|e| WorkspaceError::Exec {
                    backend: BACKEND_TEMPDIR.into(),
                    message: format!("failed to iterate {}: {e}", cur.display()),
                })?;
                let name = entry.file_name().to_string_lossy().into_owned();
                children.push((name, entry.path()));
            }
            children.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, src_path) in children {
                let meta = fs::symlink_metadata(&src_path).map_err(|e| WorkspaceError::Exec {
                    backend: BACKEND_TEMPDIR.into(),
                    message: format!("failed to stat {}: {e}", src_path.display()),
                })?;
                let ft = meta.file_type();
                if ft.is_symlink() {
                    continue;
                }
                let rel = if rel_dir.as_os_str().is_empty() {
                    PathBuf::from(&name)
                } else {
                    rel_dir.join(&name)
                };
                if ft.is_dir() {
                    if SKIPPED_DIRS.contains(&name.as_str()) {
                        continue;
                    }
                    stack.push(rel);
                } else if ft.is_file() {
                    total_bytes = total_bytes.saturating_add(meta.len());
                    if total_bytes > self.max_copy_bytes {
                        return Err(WorkspaceError::InvalidInput(format!(
                            "fork copy ({total_bytes} bytes) exceeds max_copy_bytes ({})",
                            self.max_copy_bytes
                        )));
                    }
                    let entry = hash_file(&src_path, &meta)?;
                    copy_preserving_exec(&src_path, &dest.join(&rel), entry.executable)?;
                    copy_preserving_exec(&src_path, &snapshot_dir.join(&rel), entry.executable)?;
                    manifest.files.insert(rel_to_slash(&rel), entry);
                }
            }
        }
        Ok(manifest)
    }

    fn refresh_baseline_from_dir(
        &self,
        dir: &Path,
        baseline_dir: &Path,
    ) -> Result<BaselineManifest, WorkspaceError> {
        let snap = Self::snapshot_root(baseline_dir);
        let _ = fs::remove_dir_all(&snap);
        fs::create_dir_all(&snap).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to create {}: {e}", snap.display()),
        })?;
        let manifest = scan_dir(dir)?;
        let mut total: u64 = 0;
        for (rel, entry) in &manifest.files {
            if entry.is_symlink() {
                continue;
            }
            total = total.saturating_add(entry.size);
            if total <= self.max_copy_bytes {
                copy_preserving_exec(&dir.join(rel), &snap.join(rel), entry.executable)?;
            }
        }
        Self::save_manifest(baseline_dir, &manifest)?;
        Ok(manifest)
    }
}

fn is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn set_executable(path: &Path, executable: bool) -> Result<(), WorkspaceError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| {
            WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to chmod {}: {e}", path.display()),
            }
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, executable);
    }
    Ok(())
}

fn copy_preserving_exec(src: &Path, dst: &Path, executable: bool) -> Result<(), WorkspaceError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to create {}: {e}", parent.display()),
        })?;
    }
    fs::copy(src, dst).map_err(|e| WorkspaceError::Exec {
        backend: BACKEND_TEMPDIR.into(),
        message: format!("failed to copy {} -> {}: {e}", src.display(), dst.display()),
    })?;
    set_executable(dst, executable)
}

fn copy_file_atomic(src: &Path, dst: &Path, executable: bool) -> Result<(), WorkspaceError> {
    let meta = fs::symlink_metadata(src).map_err(|e| WorkspaceError::Exec {
        backend: BACKEND_TEMPDIR.into(),
        message: format!("failed to stat {}: {e}", src.display()),
    })?;
    if !meta.file_type().is_file() {
        return Err(WorkspaceError::InvalidInput(format!(
            "refusing to copy non-regular file '{}'",
            src.display()
        )));
    }
    let bytes = fs::read(src).map_err(|e| WorkspaceError::Exec {
        backend: BACKEND_TEMPDIR.into(),
        message: format!("failed to read {}: {e}", src.display()),
    })?;
    write_file_atomic(dst, &bytes)
        .map_err(|message| WorkspaceError::Exec { backend: BACKEND_TEMPDIR.into(), message })?;
    set_executable(dst, executable)
}

fn hash_file(path: &Path, meta: &fs::Metadata) -> Result<BaselineEntry, WorkspaceError> {
    let mut file = fs::File::open(path).map_err(|e| WorkspaceError::Exec {
        backend: BACKEND_TEMPDIR.into(),
        message: format!("failed to open {}: {e}", path.display()),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut size: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to read {}: {e}", path.display()),
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok(BaselineEntry {
        sha256: hex::encode(hasher.finalize()),
        size,
        executable: is_executable(meta),
        symlink_target: None,
    })
}

fn rel_to_slash(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn scan_dir(root: &Path) -> Result<BaselineManifest, WorkspaceError> {
    let mut manifest = BaselineManifest::default();
    if !root.is_dir() {
        return Ok(manifest);
    }
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        let cur = root.join(&rel_dir);
        let entries = fs::read_dir(&cur).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to read {}: {e}", cur.display()),
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to iterate {}: {e}", cur.display()),
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to stat {}: {e}", path.display()),
            })?;
            let rel = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel_dir.join(&name)
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = fs::read_link(&path).map_err(|e| WorkspaceError::Exec {
                    backend: BACKEND_TEMPDIR.into(),
                    message: format!("failed to read_link {}: {e}", path.display()),
                })?;
                let target_str = target.to_string_lossy().into_owned();
                let mut h = Sha256::new();
                h.update(target_str.as_bytes());
                manifest.files.insert(
                    rel_to_slash(&rel),
                    BaselineEntry {
                        sha256: hex::encode(h.finalize()),
                        size: target_str.len() as u64,
                        executable: false,
                        symlink_target: Some(target_str),
                    },
                );
            } else if ft.is_dir() {
                if SKIPPED_DIRS.contains(&name.as_str()) {
                    continue;
                }
                stack.push(rel);
            } else if ft.is_file() {
                manifest.files.insert(rel_to_slash(&rel), hash_file(&path, &meta)?);
            }
        }
    }
    Ok(manifest)
}

fn diff_manifests(baseline: &BaselineManifest, current: &BaselineManifest) -> Vec<String> {
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(baseline.files.keys().map(String::as_str));
    keys.extend(current.files.keys().map(String::as_str));
    keys.into_iter()
        .filter(|k| baseline.files.get(*k) != current.files.get(*k))
        .map(str::to_string)
        .collect()
}

fn is_symlink_path(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn has_symlink_ancestor(root: &Path, rel: &str) -> bool {
    let mut cur = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(seg) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(seg);
        if is_symlink_path(&cur) {
            return true;
        }
    }
    false
}

fn read_regular_file(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    fs::read(path).ok()
}

fn render_file_patch(
    rel: &str,
    old: Option<(&Path, &BaselineEntry)>,
    new: Option<(&Path, &BaselineEntry)>,
) -> String {
    if old.is_some_and(|(_, e)| e.is_symlink()) || new.is_some_and(|(_, e)| e.is_symlink()) {
        let a_header = if old.is_some() { format!("a/{rel}") } else { "/dev/null".into() };
        let b_header = if new.is_some() { format!("b/{rel}") } else { "/dev/null".into() };
        let mut out = format!("--- {a_header}\n+++ {b_header}\n");
        if let Some((_, e)) = old {
            match e.symlink_target.as_deref() {
                Some(t) => {
                    let _ = writeln!(out, "-symlink -> {t}");
                }
                None => {
                    let _ = writeln!(out, "-regular file ({} bytes)", e.size);
                }
            }
        }
        if let Some((_, e)) = new {
            match e.symlink_target.as_deref() {
                Some(t) => {
                    let _ = writeln!(out, "+symlink -> {t}");
                }
                None => {
                    let _ = writeln!(out, "+regular file ({} bytes)", e.size);
                }
            }
        }
        return out;
    }
    let old_bytes = old.and_then(|(p, _)| read_regular_file(p));
    let new_bytes = new.and_then(|(p, _)| read_regular_file(p));
    let old_str = match old_bytes.as_deref() {
        Some(b) => match std::str::from_utf8(b) {
            Ok(s) => Some(s),
            Err(_) => return format!("Binary files a/{rel} and b/{rel} differ\n"),
        },
        None => None,
    };
    let new_str = match new_bytes.as_deref() {
        Some(b) => match std::str::from_utf8(b) {
            Ok(s) => Some(s),
            Err(_) => return format!("Binary files a/{rel} and b/{rel} differ\n"),
        },
        None => None,
    };
    let a_header = if old_str.is_some() { format!("a/{rel}") } else { "/dev/null".into() };
    let b_header = if new_str.is_some() { format!("b/{rel}") } else { "/dev/null".into() };
    let old_lines: Vec<&str> = old_str.map_or_else(Vec::new, |s| s.lines().collect());
    let new_lines: Vec<&str> = new_str.map_or_else(Vec::new, |s| s.lines().collect());
    let old_start = usize::from(!old_lines.is_empty());
    let new_start = usize::from(!new_lines.is_empty());

    let mut out = format!(
        "--- {a_header}\n+++ {b_header}\n@@ -{old_start},{} +{new_start},{} @@\n",
        old_lines.len(),
        new_lines.len()
    );
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    for line in &old_lines[..prefix] {
        let _ = writeln!(out, " {line}");
    }
    for line in &old_lines[prefix..old_lines.len() - suffix] {
        let _ = writeln!(out, "-{line}");
    }
    for line in &new_lines[prefix..new_lines.len() - suffix] {
        let _ = writeln!(out, "+{line}");
    }
    for line in &old_lines[old_lines.len() - suffix..] {
        let _ = writeln!(out, " {line}");
    }
    out
}

fn validate_target_dir(
    label: &str,
    raw: Option<&str>,
    fallback: Option<&Path>,
) -> Result<PathBuf, WorkspaceError> {
    let dir = match raw {
        Some(s) => {
            if s.is_empty() || s.starts_with('-') || s.contains('\0') {
                return Err(WorkspaceError::InvalidInput(format!("invalid {label} path '{s}'")));
            }
            PathBuf::from(s)
        }
        None => fallback.map(Path::to_path_buf).ok_or_else(|| {
            WorkspaceError::InvalidInput(format!("{label} directory is required"))
        })?,
    };
    if !dir.is_dir() {
        return Err(WorkspaceError::InvalidInput(format!(
            "{label} directory '{}' does not exist",
            dir.display()
        )));
    }
    Ok(dir)
}

#[async_trait]
impl WorkspaceBackend for TempDir {
    fn name(&self) -> &str {
        BACKEND_TEMPDIR
    }

    async fn probe(&self, _source_cwd: &Path) -> bool {
        true
    }

    async fn create(
        &self,
        root: &Path,
        req: &WorkspaceCreateReq,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        if req.base_rev.is_some() || req.branch.is_some() {
            return Err(WorkspaceError::InvalidInput(
                "tempdir backend does not accept `base_rev` or `branch`".into(),
            ));
        }
        let temp_parent = root.join("temp");
        let id =
            allocate_workspace_id(req.name.as_deref(), |cand| temp_parent.join(cand).exists())?;
        let ws_path = temp_parent.join(&id);
        let baseline_dir = Self::baseline_dir_for(root, &id)?;
        let snapshot_dir = Self::snapshot_root(&baseline_dir);
        if ws_path.exists() {
            return Err(WorkspaceError::InvalidInput(format!(
                "tempdir path '{}' already exists",
                ws_path.display()
            )));
        }

        fs::create_dir_all(&ws_path).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to create {}: {e}", ws_path.display()),
        })?;
        fs::create_dir_all(&snapshot_dir).map_err(|e| WorkspaceError::Exec {
            backend: BACKEND_TEMPDIR.into(),
            message: format!("failed to create {}: {e}", snapshot_dir.display()),
        })?;

        let manifest = if req.fork {
            let source = req.source_cwd.as_deref().ok_or_else(|| {
                let _ = fs::remove_dir_all(&ws_path);
                let _ = fs::remove_dir_all(&baseline_dir);
                WorkspaceError::InvalidInput("source_cwd is required when `fork: true`".into())
            })?;
            if !source.is_dir() {
                let _ = fs::remove_dir_all(&ws_path);
                let _ = fs::remove_dir_all(&baseline_dir);
                return Err(WorkspaceError::InvalidInput(format!(
                    "source_cwd '{}' is not a directory",
                    source.display()
                )));
            }
            match self.copy_tree_with_baseline(source, &ws_path, &snapshot_dir) {
                Ok(m) => m,
                Err(err) => {
                    let _ = fs::remove_dir_all(&ws_path);
                    let _ = fs::remove_dir_all(&baseline_dir);
                    return Err(err);
                }
            }
        } else {
            BaselineManifest::default()
        };

        if let Err(err) = Self::save_manifest(&baseline_dir, &manifest) {
            let _ = fs::remove_dir_all(&ws_path);
            let _ = fs::remove_dir_all(&baseline_dir);
            return Err(err);
        }

        let digest = Self::manifest_digest(&manifest);
        Ok(WorkspaceInfo {
            id: id.clone(),
            uri: WorkspaceInfo::uri_for(BACKEND_TEMPDIR, &id),
            backend: BACKEND_TEMPDIR.into(),
            path: ws_path,
            source_cwd: req.source_cwd.clone(),
            base_rev: Some(digest.clone()),
            head_rev: Some(digest),
            branch: None,
            dirty: false,
            created_at_ms: now_epoch_ms(),
            meta: json!({
                META_BASELINE_DIR: baseline_dir,
                "baseline_files": manifest.files.len(),
            }),
        })
    }

    async fn status(
        &self,
        ws: &WorkspaceInfo,
    ) -> Result<(bool, Vec<String>, usize), WorkspaceError> {
        if !ws.path.exists() {
            return Ok((false, Vec::new(), 0));
        }
        let baseline_dir = Self::baseline_dir_from_ws(ws)?;
        let baseline = Self::load_manifest(&baseline_dir)?;
        let current = scan_dir(&ws.path)?;
        let dirty_files = diff_manifests(&baseline, &current);
        Ok((!dirty_files.is_empty(), dirty_files, 0))
    }

    async fn list(
        &self,
        root: &Path,
        req: &WorkspaceListReq,
    ) -> Result<Vec<WorkspaceInfo>, WorkspaceError> {
        if req.backend.as_deref().is_some_and(|b| b != BACKEND_TEMPDIR) {
            return Ok(Vec::new());
        }
        let reg = WorkspaceRegistry::new(root);
        let mut out = Vec::new();
        for mut ws in reg.list()? {
            if ws.backend != BACKEND_TEMPDIR {
                continue;
            }
            if let Some(ref want) = req.source_cwd {
                if ws.source_cwd.as_deref() != Some(want.as_path()) {
                    continue;
                }
            }
            if ws.path.is_dir() {
                let current = scan_dir(&ws.path)?;
                ws.head_rev = Some(Self::manifest_digest(&current));
                let baseline = Self::load_manifest(&Self::baseline_dir_from_ws(&ws)?)?;
                ws.dirty = !diff_manifests(&baseline, &current).is_empty();
            }
            out.push(ws);
        }
        Ok(out)
    }

    async fn diff(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceDiffReq,
    ) -> Result<WorkspaceDiff, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let filters: Vec<String> = req
            .paths
            .iter()
            .map(|p| validate_rel_path(p).map(|pb| rel_to_slash(&pb)))
            .collect::<Result<_, _>>()?;
        let baseline_dir = Self::baseline_dir_from_ws(ws)?;
        let snap_root = Self::snapshot_root(&baseline_dir);
        let baseline = Self::load_manifest(&baseline_dir)?;
        let current = scan_dir(&ws.path)?;
        let all_dirty = diff_manifests(&baseline, &current);
        let changed_files: Vec<String> = all_dirty
            .iter()
            .filter(|rel| {
                filters.is_empty()
                    || filters.iter().any(|f| {
                        *rel == f
                            || rel.strip_prefix(f.as_str()).is_some_and(|r| r.starts_with('/'))
                    })
            })
            .cloned()
            .collect();

        let mut patch = String::new();
        for rel in &changed_files {
            if patch.len() > req.max_bytes {
                break;
            }
            let in_base = baseline.files.contains_key(rel);
            let in_cur = current.files.contains_key(rel);
            if req.stat_only {
                let tag = match (in_base, in_cur) {
                    (false, true) => "added",
                    (true, false) => "deleted",
                    _ => "modified",
                };
                let _ = writeln!(patch, " {rel} ({tag})");
            } else {
                let old_path = snap_root.join(rel);
                let new_path = ws.path.join(rel);
                let old = baseline.files.get(rel).map(|e| (old_path.as_path(), e));
                let new = current.files.get(rel).map(|e| (new_path.as_path(), e));
                patch.push_str(&render_file_patch(rel, old, new));
            }
        }
        let (patch, truncated) = truncate_utf8(patch, req.max_bytes);
        Ok(WorkspaceDiff {
            id: ws.id.clone(),
            dirty: !all_dirty.is_empty(),
            changed_files,
            patch,
            truncated,
        })
    }

    async fn sync(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceSyncReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let upstream_dir =
            validate_target_dir("onto", req.onto.as_deref(), ws.source_cwd.as_deref())?;
        let baseline_dir = Self::baseline_dir_from_ws(ws)?;
        let snap_root = Self::snapshot_root(&baseline_dir);
        let mut baseline = Self::load_manifest(&baseline_dir)?;
        let current = scan_dir(&ws.path)?;
        let upstream = scan_dir(&upstream_dir)?;

        let mut all_paths: BTreeSet<String> = BTreeSet::new();
        all_paths.extend(baseline.files.keys().cloned());
        all_paths.extend(upstream.files.keys().cloned());

        let mut conflicts = Vec::new();
        let mut updated = 0usize;
        let mut copied_bytes: u64 = 0;

        for rel in &all_paths {
            let rel = rel.as_str();
            let base_e = baseline.files.get(rel);
            let up_e = upstream.files.get(rel);
            if base_e == up_e {
                continue;
            }
            let cur_e = current.files.get(rel);
            if cur_e == up_e {
                match up_e.cloned() {
                    Some(entry) => {
                        if entry.is_symlink() {
                            let _ = fs::remove_file(snap_root.join(rel));
                        } else {
                            copy_preserving_exec(
                                &upstream_dir.join(rel),
                                &snap_root.join(rel),
                                entry.executable,
                            )?;
                        }
                        baseline.files.insert(rel.to_string(), entry);
                    }
                    None => {
                        baseline.files.remove(rel);
                        let _ = fs::remove_file(snap_root.join(rel));
                    }
                }
                continue;
            }
            if cur_e != base_e
                || cur_e.is_some_and(BaselineEntry::is_symlink)
                || up_e.is_some_and(BaselineEntry::is_symlink)
                || has_symlink_ancestor(&ws.path, rel)
                || is_symlink_path(&ws.path.join(rel))
            {
                conflicts.push(rel.to_string());
                continue;
            }
            match up_e.cloned() {
                Some(entry) => {
                    copied_bytes = copied_bytes.saturating_add(entry.size);
                    if copied_bytes > self.max_copy_bytes {
                        return Err(WorkspaceError::InvalidInput(format!(
                            "sync copy ({copied_bytes} bytes) exceeds max_copy_bytes ({})",
                            self.max_copy_bytes
                        )));
                    }
                    copy_file_atomic(
                        &upstream_dir.join(rel),
                        &ws.path.join(rel),
                        entry.executable,
                    )?;
                    copy_preserving_exec(
                        &upstream_dir.join(rel),
                        &snap_root.join(rel),
                        entry.executable,
                    )?;
                    baseline.files.insert(rel.to_string(), entry);
                    updated += 1;
                }
                None => {
                    let _ = fs::remove_file(ws.path.join(rel));
                    let _ = fs::remove_file(snap_root.join(rel));
                    baseline.files.remove(rel);
                    updated += 1;
                }
            }
        }

        Self::save_manifest(&baseline_dir, &baseline)?;
        let new_digest = Self::manifest_digest(&scan_dir(&ws.path)?);
        let ok = conflicts.is_empty();
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok,
            head_rev: Some(new_digest),
            summary: if ok {
                format!("synced {updated} file(s) from '{}'", upstream_dir.display())
            } else {
                format!("synced {updated} file(s) with {} conflict(s) skipped", conflicts.len())
            },
            conflicts,
        })
    }

    async fn synced_base_rev(&self, ws: &WorkspaceInfo, _req: &WorkspaceSyncReq) -> Option<String> {
        let baseline_dir = Self::baseline_dir_from_ws(ws).ok()?;
        let baseline = Self::load_manifest(&baseline_dir).ok()?;
        Some(Self::manifest_digest(&baseline))
    }

    async fn merge(
        &self,
        ws: &WorkspaceInfo,
        req: &WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        if !ws.path.is_dir() {
            return Err(WorkspaceError::NotFound(ws.id.clone()));
        }
        let target_dir =
            validate_target_dir("into", req.into.as_deref(), ws.source_cwd.as_deref())?;
        let baseline_dir = Self::baseline_dir_from_ws(ws)?;
        let baseline = Self::load_manifest(&baseline_dir)?;
        let current = scan_dir(&ws.path)?;
        let target = scan_dir(&target_dir)?;

        let changed = diff_manifests(&baseline, &current);
        let mut conflicts = Vec::new();
        for rel in &changed {
            let _ = validate_rel_path(rel)?;
            let base_e = baseline.files.get(rel);
            let cur_e = current.files.get(rel);
            let tgt_e = target.files.get(rel);
            if base_e.is_some_and(BaselineEntry::is_symlink)
                || cur_e.is_some_and(BaselineEntry::is_symlink)
                || tgt_e.is_some_and(BaselineEntry::is_symlink)
                || has_symlink_ancestor(&ws.path, rel)
                || has_symlink_ancestor(&target_dir, rel)
                || is_symlink_path(&target_dir.join(rel))
            {
                conflicts.push(rel.clone());
                continue;
            }
            if tgt_e != base_e && tgt_e != cur_e {
                conflicts.push(rel.clone());
            }
        }
        if !conflicts.is_empty() {
            return Ok(WorkspaceIntegrateResult {
                id: ws.id.clone(),
                ok: false,
                head_rev: Some(Self::manifest_digest(&target)),
                summary: format!(
                    "merge into '{}' aborted: {} conflicting file(s)",
                    target_dir.display(),
                    conflicts.len()
                ),
                conflicts,
            });
        }

        let mut applied = 0usize;
        for rel in &changed {
            match current.files.get(rel) {
                Some(entry) => {
                    copy_file_atomic(&ws.path.join(rel), &target_dir.join(rel), entry.executable)?;
                    applied += 1;
                }
                None => match fs::remove_file(target_dir.join(rel)) {
                    Ok(()) => applied += 1,
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(WorkspaceError::Exec {
                            backend: BACKEND_TEMPDIR.into(),
                            message: format!("failed to remove {rel}: {e}"),
                        });
                    }
                },
            }
        }

        let refreshed = self.refresh_baseline_from_dir(&ws.path, &baseline_dir)?;
        let digest = Self::manifest_digest(&refreshed);
        Ok(WorkspaceIntegrateResult {
            id: ws.id.clone(),
            ok: true,
            head_rev: Some(digest),
            conflicts: Vec::new(),
            summary: format!("merged {applied} file(s) into '{}'", target_dir.display()),
        })
    }

    async fn remove(&self, ws: &WorkspaceInfo, force: bool) -> Result<(), WorkspaceError> {
        let (dirty, dirty_files, unmerged_commits) = self.status(ws).await?;
        if !force && dirty {
            return Err(WorkspaceError::Dirty { id: ws.id.clone(), dirty_files, unmerged_commits });
        }
        if ws.path.exists() {
            fs::remove_dir_all(&ws.path).map_err(|e| WorkspaceError::Exec {
                backend: BACKEND_TEMPDIR.into(),
                message: format!("failed to remove {}: {e}", ws.path.display()),
            })?;
        }
        if let Ok(baseline_dir) = Self::baseline_dir_from_ws(ws) {
            if baseline_dir.exists() {
                let _ = fs::remove_dir_all(&baseline_dir);
            }
        }
        Ok(())
    }
}
