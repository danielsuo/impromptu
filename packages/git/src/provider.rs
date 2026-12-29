//! Core `DiffProvider` engine for `packages/git`: target resolution, stacked
//! branches, linked worktrees, snapshot cache, and `snapshot_capture`.

use crate::config::GitConfig;
use crate::contract::{
    change_key_for, ChangeSnapshot, ChangeStack, ChangeStackEntry, ChangeState, DiffProviderCaps,
    DiffProviderDescriptor, DiffScope, GitError, ResolveReq, RevisionMeta, SnapshotCaptureReq,
    PROVIDER_DISPLAY_NAME, PROVIDER_ID, SCHEMA_VERSION,
};
use crate::diff::{
    build_untracked_file, finalize_parsed_diff, parse_unified_diff, ParseOptions, ParsedDiff,
    ParsedFile,
};
use crate::exec::{GitRunOpts, GitRunner, SAFE_DIFF_FLAGS};
use crate::patch_bundle::{
    build_patch_series_snapshot, read_confined_patch_input, read_file_capped,
    split_format_patch_series, BuildPatchSeriesInput,
};
use crate::snapshot::{
    capture_snapshot, list_snapshots, CaptureInput, CaptureSource, SnapshotStorage, StoredSnapshot,
};
use crate::validate::{
    is_escaping_symlink, is_git_oid, is_within_any, parse_change_ref, path_to_posix,
    resolve_candidate_root, validate_label, validate_rel_path, validate_rev_spec, GitTarget,
    ParsedChangeRef,
};
use impromptu_core::lock_or_recover;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_CACHED_SNAPSHOTS: usize = 32;
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STACK_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub(crate) enum ContentSource {
    Empty,
    Treeish(String),
    Index,
    Worktree,
    PatchedBase { base_rev: String },
    Unavailable(String),
}

#[derive(Debug, Clone)]
pub(crate) enum DiffOrigin {
    Trees { old: String, new: String },
    Live { scope: DiffScope, base_tree: String },
    Static,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedSnapshot {
    pub(crate) repo_root: PathBuf,
    pub(crate) snapshot_hash: String,
    pub(crate) change_refs: BTreeSet<String>,
    pub(crate) old_source: ContentSource,
    pub(crate) new_source: ContentSource,
    pub(crate) origin: DiffOrigin,
    pub(crate) parsed: ParsedDiff,
}

#[derive(Debug, Default)]
pub(crate) struct SnapshotCache {
    entries: VecDeque<CachedSnapshot>,
    total_bytes: u64,
}

impl SnapshotCache {
    pub(crate) fn get(
        &self,
        repo_root: &Path,
        change_ref: &str,
        snapshot_hash: &str,
    ) -> Option<CachedSnapshot> {
        self.entries
            .iter()
            .rev()
            .find(|e| {
                e.repo_root == repo_root
                    && e.snapshot_hash == snapshot_hash
                    && e.change_refs.contains(change_ref)
            })
            .cloned()
    }

    pub(crate) fn evict_live(&mut self, repo_root: &Path, snapshot_hash: &str) {
        let mut i = 0;
        while i < self.entries.len() {
            let is_match = self.entries[i].repo_root == repo_root
                && self.entries[i].snapshot_hash == snapshot_hash
                && matches!(self.entries[i].origin, DiffOrigin::Live { .. });
            if is_match {
                if let Some(removed) = self.entries.remove(i) {
                    self.total_bytes = self
                        .total_bytes
                        .saturating_sub(removed.parsed.indexed_bytes);
                }
            } else {
                i += 1;
            }
        }
    }

    pub(crate) fn insert(&mut self, mut entry: CachedSnapshot) {
        if let Some(pos) = self.entries.iter().position(|e| {
            e.repo_root == entry.repo_root
                && e.snapshot_hash == entry.snapshot_hash
                && !e.change_refs.is_disjoint(&entry.change_refs)
        }) {
            if let Some(mut existing) = self.entries.remove(pos) {
                if matches!(existing.origin, DiffOrigin::Trees { .. })
                    && matches!(entry.origin, DiffOrigin::Live { .. })
                {
                    existing.change_refs.extend(entry.change_refs);
                    self.entries.push_back(existing);
                    return;
                }
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(existing.parsed.indexed_bytes);
                entry.change_refs.extend(existing.change_refs);
            }
        }
        let bytes = entry.parsed.indexed_bytes;
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push_back(entry);
        while self.entries.len() > MAX_CACHED_SNAPSHOTS
            || (self.entries.len() > 1 && self.total_bytes > MAX_CACHE_BYTES)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.parsed.indexed_bytes);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CommitInfo {
    pub(crate) oid: String,
    pub(crate) parents: Vec<String>,
    author: Option<String>,
    timestamp_ms: Option<i64>,
    subject: String,
    body: String,
}

#[derive(Debug, Clone)]
struct ResolvedLive {
    parsed: ParsedDiff,
    base_tree: String,
    head_rev: Option<String>,
    untracked_paths: Vec<String>,
}

#[derive(Debug, Clone)]
struct WorktreeEntry {
    path: PathBuf,
    branch: Option<String>,
    bare: bool,
    prunable: bool,
}

#[derive(Debug, Clone)]
struct LocalBranch {
    name: String,
    oid: String,
    upstream: Option<String>,
    subject: String,
}

/// Shared `DiffProvider` execution state backing [`crate::Git`].
#[derive(Debug, Clone)]
pub(crate) struct GitEngine {
    pub(crate) cfg: GitConfig,
    pub(crate) runner: GitRunner,
    default_cwd: Arc<Mutex<Option<PathBuf>>>,
    pub(crate) cache: Arc<Mutex<SnapshotCache>>,
}

impl GitEngine {
    pub fn new(cfg: GitConfig, env: &BTreeMap<String, String>) -> Self {
        let runner =
            GitRunner::new(cfg.git_bin.clone(), cfg.command_timeout()).with_runtime_env(env);
        Self {
            cfg,
            runner,
            default_cwd: Arc::new(Mutex::new(None)),
            cache: Arc::new(Mutex::new(SnapshotCache::default())),
        }
    }

    pub fn config(&self) -> &GitConfig {
        &self.cfg
    }

    pub fn set_default_cwd(&self, cwd: Option<PathBuf>) {
        *lock_or_recover(&self.default_cwd) = cwd;
    }

    pub fn default_cwd(&self) -> Option<PathBuf> {
        lock_or_recover(&self.default_cwd).clone()
    }

    pub fn describe(&self) -> DiffProviderDescriptor {
        DiffProviderDescriptor {
            schema_version: SCHEMA_VERSION,
            id: PROVIDER_ID.to_string(),
            schemes: vec![PROVIDER_ID.to_string()],
            display_name: PROVIDER_DISPLAY_NAME.to_string(),
            caps: DiffProviderCaps::git_default(),
        }
    }

    pub(crate) async fn resolve_repo_for_ref(
        &self,
        parsed: &ParsedChangeRef,
        repo_root: Option<&str>,
        runtime_cwd: Option<&Path>,
    ) -> Result<PathBuf, GitError> {
        let fallback_cwd = self.default_cwd();
        let eff_cwd = runtime_cwd.or(fallback_cwd.as_deref());
        let resolved = resolve_candidate_root(repo_root, eff_cwd, &self.cfg)?;
        let toplevel = self.runner.repo_toplevel(&resolved.candidate).await?;
        if (resolved.explicit_allowed_roots || resolved.explicit_request)
            && !is_within_any(&toplevel, &resolved.allowed_roots)
        {
            return Err(GitError::Forbidden(format!(
                "repository root '{}' is outside allowed roots",
                toplevel.display()
            )));
        }
        let Some(ref wt_id) = parsed.worktree_id else {
            return Ok(toplevel);
        };
        self.resolve_linked_worktree(
            &toplevel,
            wt_id,
            resolved.explicit_allowed_roots,
            &resolved.allowed_roots,
        )
        .await
    }

    async fn resolve_linked_worktree(
        &self,
        base_repo: &Path,
        wt_id: &str,
        explicit_allowed_roots: bool,
        allowed_roots: &[PathBuf],
    ) -> Result<PathBuf, GitError> {
        let out = self
            .runner
            .run_ok(
                base_repo,
                &["worktree", "list", "--porcelain"],
                GitRunOpts::read(),
            )
            .await?;
        let entries: Vec<WorktreeEntry> = parse_worktree_porcelain(&out.stdout_str())
            .into_iter()
            .filter(|e| !e.bare && !e.prunable)
            .collect();

        let mut matches: Vec<&WorktreeEntry> = entries
            .iter()
            .filter(|e| e.path.file_name().and_then(|n| n.to_str()) == Some(wt_id))
            .collect();
        if matches.is_empty() {
            matches = entries
                .iter()
                .filter(|e| e.branch.as_deref() == Some(wt_id))
                .collect();
        }
        if matches.is_empty() {
            return Err(GitError::NotFound(format!(
                "linked git worktree '{wt_id}' not found"
            )));
        }
        if matches.len() > 1 {
            return Err(GitError::InvalidInput(format!(
                "ambiguous linked git worktree '{wt_id}' ({} matches)",
                matches.len()
            )));
        }

        let wt_canon = fs::canonicalize(&matches[0].path).map_err(|e| {
            GitError::NotFound(format!("linked worktree '{wt_id}' unavailable: {e}"))
        })?;
        if !wt_canon.is_dir() {
            return Err(GitError::NotFound(format!(
                "linked worktree '{wt_id}' is not a directory"
            )));
        }
        if explicit_allowed_roots && !is_within_any(&wt_canon, allowed_roots) {
            return Err(GitError::Forbidden(format!(
                "linked worktree '{wt_id}' is outside configured allowed_roots"
            )));
        }
        let base_common = self
            .runner
            .git_path(base_repo, &["--git-common-dir"])
            .await?;
        let wt_common = self
            .runner
            .git_path(&wt_canon, &["--git-common-dir"])
            .await?;
        if base_common != wt_common {
            return Err(GitError::Forbidden(format!(
                "linked worktree '{wt_id}' does not share repository common dir"
            )));
        }
        Ok(wt_canon)
    }

    pub async fn resolve(
        &self,
        req: ResolveReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<ChangeSnapshot, GitError> {
        let mut parsed_ref = parse_change_ref(&req.change_ref)?;
        let original_canonical = parsed_ref.canonical.clone();

        if let Some(scope) = req.scope {
            match parsed_ref.target {
                GitTarget::Live(_) => {
                    parsed_ref.target = GitTarget::Live(scope);
                    parsed_ref.canonical =
                        parsed_ref.format_sibling(&format!("@{}", scope.as_str()));
                }
                _ => {
                    return Err(GitError::InvalidInput(
                        "scope is only valid for live git targets (@worktree, @staged, @unstaged)"
                            .into(),
                    ));
                }
            }
        }

        if let Some(ref r) = req.rev {
            validate_rev_spec("rev", r)?;
        }

        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;

        let (snapshot, mut cached) = self
            .resolve_inner(&repo_root, &parsed_ref, req.rev.as_deref())
            .await?;
        cached.change_refs.insert(original_canonical);
        cached.change_refs.insert(parsed_ref.canonical);
        lock_or_recover(&self.cache).insert(cached);
        Ok(snapshot)
    }

    pub(crate) async fn resolve_inner(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        requested_rev: Option<&str>,
    ) -> Result<(ChangeSnapshot, CachedSnapshot), GitError> {
        if let GitTarget::Patch {
            ref rel_path,
            ref rel_display,
            patch_index,
        } = parsed_ref.target
        {
            if requested_rev.is_some() {
                return Err(GitError::InvalidInput(
                    "rev override is not supported for immutable git:patch: targets".into(),
                ));
            }
            return self
                .resolve_patch_target(repo_root, parsed_ref, rel_path, rel_display, patch_index)
                .await;
        }

        let stored =
            list_snapshots(&self.runner, repo_root, &parsed_ref.canonical, &self.cfg).await?;
        let revisions: Vec<RevisionMeta> = stored.iter().map(|s| s.meta.clone()).collect();

        if let Some(rev_req) = requested_rev {
            if let Some(found) = stored.iter().find(|s| s.meta.rev_id == rev_req) {
                return self
                    .resolve_stored_snapshot(repo_root, parsed_ref, found, revisions)
                    .await;
            }
            return self
                .resolve_commit_target(repo_root, parsed_ref, rev_req, revisions)
                .await;
        }

        match &parsed_ref.target {
            GitTarget::Live(scope) => {
                let live = self.collect_live_diff(repo_root, *scope, true).await?;
                let (title, old_source, new_source) = match scope {
                    DiffScope::Worktree => (
                        "Working tree changes".to_string(),
                        source_for_head(live.head_rev.as_deref()),
                        ContentSource::Worktree,
                    ),
                    DiffScope::Staged => (
                        "Staged changes".to_string(),
                        source_for_head(live.head_rev.as_deref()),
                        ContentSource::Index,
                    ),
                    DiffScope::Unstaged => (
                        "Unstaged changes".to_string(),
                        ContentSource::Index,
                        ContentSource::Worktree,
                    ),
                };
                let next_ord = revisions.last().map_or(0, |r| r.ordinal);
                let rev = RevisionMeta {
                    rev_id: format!("@{}", scope.as_str()),
                    ordinal: next_ord,
                    snapshot_hash: live.parsed.snapshot_hash.clone(),
                    base_rev: live.head_rev.clone(),
                    parent_revs: live.head_rev.iter().cloned().collect(),
                    author: None,
                    timestamp_ms: None,
                    label: Some(scope.as_str().to_string()),
                    provider_meta: Some(json!({
                        "scope": scope.as_str(),
                        "unborn": live.head_rev.is_none(),
                    })),
                };
                let snapshot = ChangeSnapshot {
                    schema_version: SCHEMA_VERSION,
                    change_ref: parsed_ref.canonical.clone(),
                    change_key: change_key_for(PROVIDER_ID, &parsed_ref.canonical),
                    provider: PROVIDER_ID.to_string(),
                    title,
                    description: String::new(),
                    state: ChangeState::Draft,
                    mutable: true,
                    rev,
                    revisions,
                    interdiff: None,
                    stack: None,
                    stats: live.parsed.stats,
                    files: live.parsed.files.iter().map(|f| f.meta.clone()).collect(),
                    media: Vec::new(),
                    caps: DiffProviderCaps::git_default(),
                    external_url: None,
                    truncated: live.parsed.truncated.clone(),
                };
                let cached = CachedSnapshot {
                    repo_root: repo_root.to_path_buf(),
                    snapshot_hash: snapshot.rev.snapshot_hash.clone(),
                    change_refs: BTreeSet::from([parsed_ref.canonical.clone()]),
                    old_source,
                    new_source,
                    origin: DiffOrigin::Live {
                        scope: *scope,
                        base_tree: live.base_tree,
                    },
                    parsed: live.parsed,
                };
                Ok((snapshot, cached))
            }
            GitTarget::Head => {
                if self
                    .runner
                    .try_resolve_commit(repo_root, "HEAD")
                    .await?
                    .is_none()
                {
                    return Err(GitError::NotFound(
                        "repository has no commits (unborn HEAD)".into(),
                    ));
                }
                self.resolve_commit_target(repo_root, parsed_ref, "HEAD", revisions)
                    .await
            }
            GitTarget::Commit(rev) => {
                self.resolve_commit_target(repo_root, parsed_ref, rev, revisions)
                    .await
            }
            GitTarget::TwoDot { base, head } => {
                self.resolve_range_target(
                    repo_root,
                    parsed_ref,
                    RangeSpec {
                        base,
                        head,
                        use_merge_base: false,
                        explicit_stack: false,
                    },
                    revisions,
                )
                .await
            }
            GitTarget::ThreeDot { base, head } => {
                self.resolve_range_target(
                    repo_root,
                    parsed_ref,
                    RangeSpec {
                        base,
                        head,
                        use_merge_base: true,
                        explicit_stack: false,
                    },
                    revisions,
                )
                .await
            }
            GitTarget::Stack {
                base,
                tip,
                merge_base,
            } => {
                self.resolve_range_target(
                    repo_root,
                    parsed_ref,
                    RangeSpec {
                        base,
                        head: tip,
                        use_merge_base: *merge_base,
                        explicit_stack: true,
                    },
                    revisions,
                )
                .await
            }
            GitTarget::Patch { .. } => unreachable!("handled above"),
        }
    }

    async fn resolve_commit_target(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        rev_spec: &str,
        mut revisions: Vec<RevisionMeta>,
    ) -> Result<(ChangeSnapshot, CachedSnapshot), GitError> {
        let oid = self.runner.resolve_commit(repo_root, rev_spec).await?;
        let info = self.read_commit_info(repo_root, &oid).await?;
        let empty_tree = self.runner.empty_tree_oid(repo_root).await?;
        let first_parent = info.parents.first().cloned();
        let (base_tree, old_source) = match first_parent.as_deref() {
            Some(p) if self.runner.has_treeish(repo_root, p).await? => {
                (p.to_string(), ContentSource::Treeish(p.to_string()))
            }
            _ => (empty_tree.to_string(), ContentSource::Empty),
        };
        let parsed = self
            .diff_trees(repo_root, &base_tree, &oid, first_parent.as_deref(), &[])
            .await?;
        let rev = RevisionMeta {
            rev_id: oid.clone(),
            ordinal: revisions.last().map_or(1, |r| r.ordinal),
            snapshot_hash: parsed.snapshot_hash.clone(),
            base_rev: first_parent,
            parent_revs: info.parents,
            author: info.author,
            timestamp_ms: info.timestamp_ms,
            label: Some(short_oid(&oid)),
            provider_meta: Some(json!({ "commit": oid })),
        };
        if revisions.is_empty() {
            revisions.push(rev.clone());
        }
        let is_pinned_oid = matches!(&parsed_ref.target, GitTarget::Commit(r) if is_git_oid(r));
        let snapshot = ChangeSnapshot {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical.clone(),
            change_key: change_key_for(PROVIDER_ID, &parsed_ref.canonical),
            provider: PROVIDER_ID.to_string(),
            title: info.subject,
            description: info.body,
            state: if is_pinned_oid {
                ChangeState::Landed
            } else {
                ChangeState::Pending
            },
            mutable: !is_pinned_oid,
            rev,
            revisions,
            interdiff: None,
            stack: None,
            stats: parsed.stats,
            files: parsed.files.iter().map(|f| f.meta.clone()).collect(),
            media: Vec::new(),
            caps: DiffProviderCaps::git_default(),
            external_url: None,
            truncated: parsed.truncated.clone(),
        };
        let cached = CachedSnapshot {
            repo_root: repo_root.to_path_buf(),
            snapshot_hash: snapshot.rev.snapshot_hash.clone(),
            change_refs: BTreeSet::from([parsed_ref.canonical.clone()]),
            old_source,
            new_source: ContentSource::Treeish(oid.clone()),
            origin: DiffOrigin::Trees {
                old: base_tree,
                new: oid,
            },
            parsed,
        };
        Ok((snapshot, cached))
    }

    async fn resolve_range_target(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        spec: RangeSpec<'_>,
        mut revisions: Vec<RevisionMeta>,
    ) -> Result<(ChangeSnapshot, CachedSnapshot), GitError> {
        let base_commit = self.runner.resolve_commit(repo_root, spec.base).await?;
        let head_commit = self.runner.resolve_commit(repo_root, spec.head).await?;
        let eff_base = if spec.use_merge_base {
            let out = self
                .runner
                .run(
                    repo_root,
                    &["merge-base", &base_commit, &head_commit],
                    GitRunOpts::read(),
                )
                .await?;
            if out.code != 0 {
                return Err(GitError::NotFound(format!(
                    "no merge-base between '{}' and '{}'",
                    spec.base, spec.head
                )));
            }
            out.stdout_str().trim().to_string()
        } else {
            base_commit
        };

        let stack = self
            .detect_stack(repo_root, parsed_ref, &spec, &eff_base, &head_commit)
            .await?;
        let head_info = self.read_commit_info(repo_root, &head_commit).await?;
        let parsed = self
            .diff_trees(repo_root, &eff_base, &head_commit, Some(&eff_base), &[])
            .await?;
        let sep = if spec.use_merge_base { "..." } else { ".." };
        let rev = RevisionMeta {
            rev_id: head_commit.clone(),
            ordinal: revisions.last().map_or(1, |r| r.ordinal),
            snapshot_hash: parsed.snapshot_hash.clone(),
            base_rev: Some(eff_base.clone()),
            parent_revs: vec![eff_base.clone()],
            author: head_info.author,
            timestamp_ms: head_info.timestamp_ms,
            label: Some(format!("{}{sep}{}", spec.base, spec.head)),
            provider_meta: Some(json!({
                "base_commit": eff_base,
                "head_commit": head_commit,
                "merge_base": spec.use_merge_base,
            })),
        };
        if revisions.is_empty() {
            revisions.push(rev.clone());
        }
        let snapshot = ChangeSnapshot {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical.clone(),
            change_key: change_key_for(PROVIDER_ID, &parsed_ref.canonical),
            provider: PROVIDER_ID.to_string(),
            title: if head_info.subject.is_empty() {
                format!("{}{sep}{}", spec.base, spec.head)
            } else {
                head_info.subject
            },
            description: head_info.body,
            state: ChangeState::Pending,
            mutable: true,
            rev,
            revisions,
            interdiff: None,
            stack,
            stats: parsed.stats,
            files: parsed.files.iter().map(|f| f.meta.clone()).collect(),
            media: Vec::new(),
            caps: DiffProviderCaps::git_default(),
            external_url: None,
            truncated: parsed.truncated.clone(),
        };
        let cached = CachedSnapshot {
            repo_root: repo_root.to_path_buf(),
            snapshot_hash: snapshot.rev.snapshot_hash.clone(),
            change_refs: BTreeSet::from([parsed_ref.canonical.clone()]),
            old_source: ContentSource::Treeish(eff_base.clone()),
            new_source: ContentSource::Treeish(head_commit.clone()),
            origin: DiffOrigin::Trees {
                old: eff_base,
                new: head_commit,
            },
            parsed,
        };
        Ok((snapshot, cached))
    }

    pub(crate) async fn resolve_stored_snapshot(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        stored: &StoredSnapshot,
        revisions: Vec<RevisionMeta>,
    ) -> Result<(ChangeSnapshot, CachedSnapshot), GitError> {
        let empty_tree = self.runner.empty_tree_oid(repo_root).await?;
        let (parsed, old_source, new_source, origin, caps) = match &stored.storage {
            SnapshotStorage::GitRef { commit_oid, .. } => {
                let (base_tree, old_src) = match stored.meta.base_rev.as_deref() {
                    Some(b) if b == empty_tree => (empty_tree.to_string(), ContentSource::Empty),
                    Some(b) if self.runner.has_treeish(repo_root, b).await? => {
                        (b.to_string(), ContentSource::Treeish(b.to_string()))
                    }
                    _ => (empty_tree.to_string(), ContentSource::Empty),
                };
                let pd = self
                    .diff_trees(
                        repo_root,
                        &base_tree,
                        commit_oid,
                        stored.meta.base_rev.as_deref(),
                        &[],
                    )
                    .await?;
                (
                    pd,
                    old_src,
                    ContentSource::Treeish(commit_oid.clone()),
                    DiffOrigin::Trees {
                        old: base_tree,
                        new: commit_oid.clone(),
                    },
                    DiffProviderCaps::git_default(),
                )
            }
            SnapshotStorage::Sidecar { patch_path, .. } => {
                let (raw, trunc) = read_file_capped(patch_path, self.cfg.max_patch_bytes)?;
                let plugin_roots = self.cfg.plugin_root_refs();
                let empty_conflicts = BTreeSet::new();
                let pd = parse_unified_diff(
                    &raw,
                    &ParseOptions {
                        max_files: self.cfg.max_manifest_files,
                        max_bytes: self.cfg.max_patch_bytes,
                        include_lines: false,
                        plugin_roots: &plugin_roots,
                        input_truncated: trunc,
                        total_files_hint: None,
                        base_rev: stored.meta.base_rev.as_deref(),
                        conflicted_paths: &empty_conflicts,
                    },
                );
                let has_base = match stored.meta.base_rev.as_deref() {
                    Some(b) => self.runner.has_treeish(repo_root, b).await?,
                    None => false,
                };
                let (old_src, new_src) = match (has_base, stored.meta.base_rev.clone()) {
                    (true, Some(b)) => (
                        ContentSource::Treeish(b.clone()),
                        ContentSource::PatchedBase { base_rev: b },
                    ),
                    _ => {
                        let msg = "sidecar snapshot has no local base commit".to_string();
                        (
                            ContentSource::Unavailable(msg.clone()),
                            ContentSource::Unavailable(msg),
                        )
                    }
                };
                let mut caps = DiffProviderCaps::git_default();
                caps.context = has_base;
                caps.blame = false;
                caps.blobs = has_base;
                (pd, old_src, new_src, DiffOrigin::Static, caps)
            }
        };

        let title = stored
            .meta
            .label
            .clone()
            .unwrap_or_else(|| format!("Snapshot {}", stored.meta.rev_id));
        let snapshot = ChangeSnapshot {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical.clone(),
            change_key: change_key_for(PROVIDER_ID, &parsed_ref.canonical),
            provider: PROVIDER_ID.to_string(),
            title,
            description: String::new(),
            state: ChangeState::Draft,
            mutable: false,
            rev: stored.meta.clone(),
            revisions,
            interdiff: None,
            stack: None,
            stats: parsed.stats,
            files: parsed.files.iter().map(|f| f.meta.clone()).collect(),
            media: Vec::new(),
            caps,
            external_url: None,
            truncated: parsed.truncated.clone(),
        };
        let cached = CachedSnapshot {
            repo_root: repo_root.to_path_buf(),
            snapshot_hash: stored.meta.snapshot_hash.clone(),
            change_refs: BTreeSet::from([parsed_ref.canonical.clone()]),
            old_source,
            new_source,
            origin,
            parsed,
        };
        Ok((snapshot, cached))
    }

    async fn resolve_patch_target(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        rel_path: &Path,
        rel_display: &str,
        patch_index: Option<usize>,
    ) -> Result<(ChangeSnapshot, CachedSnapshot), GitError> {
        let disk = read_confined_patch_input(repo_root, rel_path, rel_display, &self.cfg)?;
        let detected_base = disk.base_rev.clone().or_else(|| {
            split_format_patch_series(&disk.raw)
                .ok()
                .and_then(|ps| ps.into_iter().find_map(|p| p.base_commit))
        });
        let has_local_base = match detected_base.as_deref() {
            Some(b) => self.runner.has_treeish(repo_root, b).await?,
            None => false,
        };
        let base_ref = parsed_ref.format_sibling(&format!("patch:{rel_display}"));
        let loaded = build_patch_series_snapshot(BuildPatchSeriesInput {
            raw: &disk.raw,
            base_change_ref: &base_ref,
            active_change_ref: &parsed_ref.canonical,
            active_index: patch_index,
            explicit_base_rev: disk.base_rev,
            has_local_base,
            title_override: disk.title,
            description_override: disk.summary,
            media: disk.media,
            input_truncated: disk.truncated,
            cfg: &self.cfg,
        })?;
        let (old_source, new_source) = match (has_local_base, loaded.base_rev) {
            (true, Some(b)) => (
                ContentSource::Treeish(b.clone()),
                ContentSource::PatchedBase { base_rev: b },
            ),
            _ => {
                let msg = "context unavailable in patch bundle without local base_rev".to_string();
                (
                    ContentSource::Unavailable(msg.clone()),
                    ContentSource::Unavailable(msg),
                )
            }
        };
        let cached = CachedSnapshot {
            repo_root: repo_root.to_path_buf(),
            snapshot_hash: loaded.snapshot.rev.snapshot_hash.clone(),
            change_refs: BTreeSet::from([parsed_ref.canonical.clone()]),
            old_source,
            new_source,
            origin: DiffOrigin::Static,
            parsed: loaded.parsed,
        };
        Ok((loaded.snapshot, cached))
    }

    async fn collect_live_diff(
        &self,
        repo_root: &Path,
        scope: DiffScope,
        include_untracked: bool,
    ) -> Result<ResolvedLive, GitError> {
        let head_rev = self.runner.try_resolve_commit(repo_root, "HEAD").await?;
        let empty_tree = self.runner.empty_tree_oid(repo_root).await?;
        let base_tree = head_rev.clone().unwrap_or_else(|| empty_tree.to_string());

        let mut args = vec!["diff"];
        args.extend_from_slice(SAFE_DIFF_FLAGS);
        match scope {
            DiffScope::Worktree => args.push(base_tree.as_str()),
            DiffScope::Staged => {
                args.push("--cached");
                args.push(base_tree.as_str());
            }
            DiffScope::Unstaged => {}
        }
        args.push("--");

        let out = self
            .runner
            .run_bounded(
                repo_root,
                &args,
                GitRunOpts::read(),
                self.cfg.max_patch_bytes,
            )
            .await?;
        if out.code != 0 && !out.truncated {
            return Err(GitError::Exec(format!(
                "git diff exited {}: {}",
                out.code,
                out.detail()
            )));
        }

        let conflicted = self.list_conflicted_paths(repo_root).await;
        let plugin_roots = self.cfg.plugin_root_refs();
        let mut opts = ParseOptions {
            max_files: self.cfg.max_manifest_files,
            max_bytes: self.cfg.max_patch_bytes,
            include_lines: false,
            plugin_roots: &plugin_roots,
            input_truncated: out.truncated,
            total_files_hint: None,
            base_rev: head_rev.as_deref(),
            conflicted_paths: &conflicted,
        };
        let mut parsed = parse_unified_diff(&out.stdout, &opts);
        let mut untracked_paths = Vec::new();

        if include_untracked && matches!(scope, DiffScope::Worktree | DiffScope::Unstaged) {
            let candidates = self.list_safe_untracked(repo_root).await?;
            let mut files = parsed.files;
            let mut indexed_bytes = parsed.indexed_bytes;
            let mut trunc_reason = parsed.truncated.as_ref().map(|t| t.reason.clone());
            let mut total_hint = parsed
                .truncated
                .as_ref()
                .and_then(|t| t.total_files.map(|n| n as u32));
            let existing: BTreeSet<String> = files.iter().map(|f| f.meta.path.clone()).collect();

            for (idx, rel_posix) in candidates.iter().enumerate() {
                if existing.contains(rel_posix) {
                    continue;
                }
                untracked_paths.push(rel_posix.clone());
                if trunc_reason.is_some() {
                    continue;
                }
                if files.len() >= self.cfg.max_manifest_files {
                    trunc_reason = Some("max_manifest_files".to_string());
                    total_hint = Some((files.len() + (candidates.len() - idx)) as u32);
                    continue;
                }
                let remaining = (self.cfg.max_patch_bytes as u64).saturating_sub(indexed_bytes);
                let full = repo_root.join(rel_posix);
                let Ok(meta) = fs::symlink_metadata(&full) else {
                    continue;
                };
                let (mode, bytes, size_bytes) = if meta.file_type().is_symlink() {
                    let Ok(target) = fs::read_link(&full) else {
                        continue;
                    };
                    let b = target.to_string_lossy().into_owned().into_bytes();
                    let sz = b.len() as u64;
                    ("120000", b, sz)
                } else if meta.is_file() {
                    let sz = meta.len();
                    if sz > remaining {
                        trunc_reason = Some("max_patch_bytes".to_string());
                        continue;
                    }
                    let (b, was_trunc) = read_file_capped(&full, remaining as usize)?;
                    if was_trunc {
                        trunc_reason = Some("max_patch_bytes".to_string());
                        continue;
                    }
                    (file_mode_str(&meta), b, sz)
                } else {
                    continue;
                };
                let pf =
                    build_untracked_file(rel_posix, mode, &bytes, size_bytes, false, &plugin_roots);
                let patch_len = pf.raw_patch.len() as u64;
                if indexed_bytes.saturating_add(patch_len) > self.cfg.max_patch_bytes as u64 {
                    trunc_reason = Some("max_patch_bytes".to_string());
                    continue;
                }
                indexed_bytes = indexed_bytes.saturating_add(patch_len);
                files.push(pf);
            }

            opts.total_files_hint = total_hint;
            parsed = finalize_parsed_diff(files, indexed_bytes, trunc_reason, total_hint, &opts);
        }

        Ok(ResolvedLive {
            parsed,
            base_tree,
            head_rev,
            untracked_paths,
        })
    }

    async fn list_safe_untracked(&self, repo_root: &Path) -> Result<Vec<String>, GitError> {
        let out = self
            .runner
            .run_ok(
                repo_root,
                &["ls-files", "--others", "--exclude-standard", "-z"],
                GitRunOpts::read(),
            )
            .await?;
        let mut paths = Vec::new();
        for raw in out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let Ok(s) = std::str::from_utf8(raw) else {
                continue;
            };
            let Ok(rel) = validate_rel_path(s) else {
                continue;
            };
            if is_escaping_symlink(repo_root, &rel).unwrap_or(true) {
                continue;
            }
            paths.push(path_to_posix(&rel));
        }
        paths.sort();
        Ok(paths)
    }

    async fn list_conflicted_paths(&self, repo_root: &Path) -> BTreeSet<String> {
        let Ok(out) = self
            .runner
            .run(
                repo_root,
                &["diff", "--name-only", "--diff-filter=U", "-z"],
                GitRunOpts::read(),
            )
            .await
        else {
            return BTreeSet::new();
        };
        if out.code != 0 {
            return BTreeSet::new();
        }
        out.stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    }

    pub(crate) async fn diff_trees(
        &self,
        repo_root: &Path,
        old_tree: &str,
        new_tree: &str,
        base_rev: Option<&str>,
        extra_env: &[(&str, String)],
    ) -> Result<ParsedDiff, GitError> {
        let mut args = vec!["diff"];
        args.extend_from_slice(SAFE_DIFF_FLAGS);
        args.extend_from_slice(&[old_tree, new_tree, "--"]);
        let mut opts = GitRunOpts::read();
        opts.extra_env = extra_env.to_vec();
        let out = self
            .runner
            .run_bounded(repo_root, &args, opts, self.cfg.max_patch_bytes)
            .await?;
        if out.code != 0 && !out.truncated {
            return Err(GitError::Exec(format!(
                "git diff exited {}: {}",
                out.code,
                out.detail()
            )));
        }
        let plugin_roots = self.cfg.plugin_root_refs();
        let empty_conflicts = BTreeSet::new();
        Ok(parse_unified_diff(
            &out.stdout,
            &ParseOptions {
                max_files: self.cfg.max_manifest_files,
                max_bytes: self.cfg.max_patch_bytes,
                include_lines: false,
                plugin_roots: &plugin_roots,
                input_truncated: out.truncated,
                total_files_hint: None,
                base_rev,
                conflicted_paths: &empty_conflicts,
            },
        ))
    }

    pub(crate) async fn read_commit_info(
        &self,
        repo_root: &Path,
        oid: &str,
    ) -> Result<CommitInfo, GitError> {
        // Read raw commit headers so shallow-clone parents are still surfaced.
        let out = self
            .runner
            .run_ok(
                repo_root,
                &["cat-file", "--end-of-options", "commit", oid],
                GitRunOpts::read(),
            )
            .await?;
        let text = out.stdout_str();
        let (header, message) = text.split_once("\n\n").unwrap_or((text.as_str(), ""));
        let mut parents = Vec::new();
        let mut author = None;
        let mut timestamp_ms = None;
        for line in header.lines() {
            if let Some(p) = line.strip_prefix("parent ") {
                let p = p.trim();
                if is_git_oid(p) {
                    parents.push(p.to_string());
                }
            } else if let Some(a) = line.strip_prefix("author ") {
                let (name, ts) = parse_commit_ident(a);
                author = name;
                timestamp_ms = ts;
            }
        }
        let trimmed_msg = message.trim_end_matches('\n');
        let (subject, body) = match trimmed_msg.split_once('\n') {
            Some((s, b)) => (s.trim().to_string(), b.trim().to_string()),
            None => (trimmed_msg.trim().to_string(), String::new()),
        };
        Ok(CommitInfo {
            oid: oid.to_string(),
            parents,
            author,
            timestamp_ms,
            subject,
            body,
        })
    }

    pub(crate) async fn is_ancestor(
        &self,
        repo_root: &Path,
        anc: &str,
        desc: &str,
    ) -> Result<bool, GitError> {
        let out = self
            .runner
            .run(
                repo_root,
                &["merge-base", "--is-ancestor", anc, desc],
                GitRunOpts::read(),
            )
            .await?;
        Ok(out.code == 0)
    }

    async fn detect_stack(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        spec: &RangeSpec<'_>,
        base_oid: &str,
        tip_oid: &str,
    ) -> Result<Option<ChangeStack>, GitError> {
        if base_oid == tip_oid {
            return Ok(None);
        }
        if !self.is_ancestor(repo_root, base_oid, tip_oid).await? {
            if spec.explicit_stack {
                return Err(GitError::InvalidInput(format!(
                    "stack base '{}' is not an ancestor of '{}'",
                    spec.base, spec.head
                )));
            }
            return Ok(None);
        }

        let branches = self.list_local_branches(repo_root).await?;
        let preferred_upstreams: BTreeSet<String> =
            branches.iter().filter_map(|b| b.upstream.clone()).collect();
        let mut by_oid: BTreeMap<String, LocalBranch> = BTreeMap::new();
        for b in &branches {
            match by_oid.get(&b.oid) {
                None => {
                    by_oid.insert(b.oid.clone(), b.clone());
                }
                Some(prev) => {
                    let b_pref = preferred_upstreams.contains(&b.name);
                    let p_pref = preferred_upstreams.contains(&prev.name);
                    if (b_pref && !p_pref) || (b_pref == p_pref && b.name < prev.name) {
                        by_oid.insert(b.oid.clone(), b.clone());
                    }
                }
            }
        }

        let range = format!("{base_oid}..{tip_oid}");
        let rev_out = self
            .runner
            .run_ok(
                repo_root,
                &["rev-list", "--ancestry-path", "--reverse", &range],
                GitRunOpts::read(),
            )
            .await?;
        let mut stops: Vec<(String, String, String)> = Vec::new();
        for line in rev_out.stdout_str().lines() {
            let oid = line.trim();
            if oid.is_empty() || oid == base_oid || oid == tip_oid {
                continue;
            }
            if let Some(br) = by_oid.get(oid) {
                if stops.len() + 1 < MAX_STACK_DEPTH {
                    stops.push((br.name.clone(), br.oid.clone(), br.subject.clone()));
                }
            }
        }

        let tip_subject = match by_oid.get(tip_oid) {
            Some(br) => br.subject.clone(),
            None => self.read_commit_info(repo_root, tip_oid).await?.subject,
        };
        stops.push((spec.head.to_string(), tip_oid.to_string(), tip_subject));

        if stops.len() >= 2 || spec.explicit_stack {
            let mut entries = Vec::with_capacity(stops.len());
            let mut prev_label = spec.base.to_string();
            let mut prev_oid = base_oid.to_string();
            for (idx, (label, oid, subject)) in stops.into_iter().enumerate() {
                let entry_sep = if idx == 0 && spec.use_merge_base {
                    "..."
                } else {
                    ".."
                };
                entries.push(ChangeStackEntry {
                    change_ref: parsed_ref
                        .format_sibling(&format!("{prev_label}{entry_sep}{label}")),
                    title: if subject.is_empty() {
                        label.clone()
                    } else {
                        subject
                    },
                    rev_id: oid.clone(),
                    ordinal: (idx + 1) as u32,
                    state: ChangeState::Pending,
                    label: Some(label.clone()),
                    base_rev: Some(prev_oid),
                    external_url: None,
                    relation: None,
                    added: 0,
                    deleted: 0,
                });
                prev_label = label;
                prev_oid = oid;
            }
            let sep = if spec.use_merge_base { "..." } else { ".." };
            let active_idx = entries.len() - 1;
            return Ok(Some(ChangeStack {
                entries,
                active_idx,
                cumulative: true,
                cumulative_ref: Some(
                    parsed_ref.format_sibling(&format!("{}{sep}{}", spec.base, spec.head)),
                ),
            }));
        }

        // Check local `branch.<name>.merge` tracking chain when viewing a single slice.
        Ok(build_tracking_stack(
            parsed_ref, spec.base, spec.head, &branches,
        ))
    }

    async fn list_local_branches(&self, repo_root: &Path) -> Result<Vec<LocalBranch>, GitError> {
        let out = self
            .runner
            .run_ok(
                repo_root,
                &[
                    "for-each-ref",
                    "--format=%(refname:short)%00%(objectname)%00%(upstream:short)%00%(subject)",
                    "refs/heads",
                ],
                GitRunOpts::read(),
            )
            .await?;
        let mut out_list = Vec::new();
        for line in out.stdout_str().lines() {
            let mut parts = line.split('\0');
            let (Some(name), Some(oid)) = (parts.next(), parts.next()) else {
                continue;
            };
            if name.is_empty() || !is_git_oid(oid) {
                continue;
            }
            let upstream = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
            let subject = parts.next().unwrap_or("").to_string();
            out_list.push(LocalBranch {
                name: name.to_string(),
                oid: oid.to_string(),
                upstream,
                subject,
            });
        }
        Ok(out_list)
    }

    pub async fn snapshot_capture(
        &self,
        req: SnapshotCaptureReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<RevisionMeta, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let label = match req.label.as_deref() {
            Some(raw) => Some(validate_label(raw)?),
            None => None,
        };
        let include_untracked = req.include_untracked.unwrap_or(true);
        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;

        match &parsed_ref.target {
            GitTarget::Patch { .. } => Err(GitError::InvalidInput(
                "cannot capture snapshots of immutable git:patch: targets".into(),
            )),
            GitTarget::Live(scope) => {
                let live = self
                    .collect_live_diff(&repo_root, *scope, include_untracked)
                    .await?;
                let raw_patch = concat_raw_patches(&live.parsed.files);
                let meta = capture_snapshot(
                    &self.runner,
                    CaptureInput {
                        repo_root: &repo_root,
                        canonical_change_ref: &parsed_ref.canonical,
                        scope_label: scope.as_str(),
                        snapshot_hash: &live.parsed.snapshot_hash,
                        base_rev: live.head_rev.as_deref(),
                        head_rev: live.head_rev.as_deref(),
                        label: label.as_deref(),
                        source: CaptureSource::Live {
                            scope: *scope,
                            untracked: &live.untracked_paths,
                        },
                        raw_patch: &raw_patch,
                        cfg: &self.cfg,
                    },
                )
                .await?;
                // Drop any cached live entry sharing this snapshot_hash so later
                // context/blame/blob reads resolve the pinned stored snapshot.
                lock_or_recover(&self.cache).evict_live(&repo_root, &meta.snapshot_hash);
                Ok(meta)
            }
            _ => {
                let (snap, cached) = self.resolve_inner(&repo_root, &parsed_ref, None).await?;
                let raw_patch = concat_raw_patches(&cached.parsed.files);
                capture_snapshot(
                    &self.runner,
                    CaptureInput {
                        repo_root: &repo_root,
                        canonical_change_ref: &parsed_ref.canonical,
                        scope_label: "commit",
                        snapshot_hash: &snap.rev.snapshot_hash,
                        base_rev: snap.rev.base_rev.as_deref(),
                        head_rev: Some(snap.rev.rev_id.as_str()),
                        label: label.as_deref(),
                        source: CaptureSource::Commit {
                            head_oid: &snap.rev.rev_id,
                        },
                        raw_patch: &raw_patch,
                        cfg: &self.cfg,
                    },
                )
                .await
            }
        }
    }
}

struct RangeSpec<'a> {
    base: &'a str,
    head: &'a str,
    use_merge_base: bool,
    explicit_stack: bool,
}

fn source_for_head(head_rev: Option<&str>) -> ContentSource {
    match head_rev {
        Some(h) => ContentSource::Treeish(h.to_string()),
        None => ContentSource::Empty,
    }
}

fn short_oid(oid: &str) -> String {
    oid.chars().take(12).collect()
}

fn parse_commit_ident(raw: &str) -> (Option<String>, Option<i64>) {
    let Some(gt) = raw.rfind('>') else {
        return (Some(raw.trim().to_string()), None);
    };
    let name_part = raw[..gt]
        .rsplit_once('<')
        .map_or(raw[..=gt].trim(), |(n, _)| n.trim());
    let author = (!name_part.is_empty()).then(|| name_part.to_string());
    let ts = raw[gt + 1..]
        .split_ascii_whitespace()
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .map(|s| s.saturating_mul(1_000));
    (author, ts)
}

fn parse_worktree_porcelain(text: &str) -> Vec<WorktreeEntry> {
    let mut out = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for line in text.lines() {
        if line.is_empty() {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(e) = cur.take() {
                out.push(e);
            }
            cur = Some(WorktreeEntry {
                path: PathBuf::from(p),
                branch: None,
                bare: false,
                prunable: false,
            });
        } else if let Some(ref mut e) = cur {
            if let Some(b) = line.strip_prefix("branch ") {
                e.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "bare" {
                e.bare = true;
            } else if line.starts_with("prunable") {
                e.prunable = true;
            }
        }
    }
    if let Some(e) = cur {
        out.push(e);
    }
    out
}

fn build_tracking_stack(
    parsed_ref: &ParsedChangeRef,
    base: &str,
    head: &str,
    branches: &[LocalBranch],
) -> Option<ChangeStack> {
    let by_name: BTreeMap<&str, &LocalBranch> =
        branches.iter().map(|b| (b.name.as_str(), b)).collect();
    let head_br = by_name.get(head)?;
    if head_br.upstream.as_deref() != Some(base) {
        return None;
    }
    let mut seen = BTreeSet::from([base.to_string(), head.to_string()]);
    let mut chain: VecDeque<String> = VecDeque::from([base.to_string(), head.to_string()]);

    let mut cur = base;
    while chain.len() <= MAX_STACK_DEPTH {
        let Some(up) = by_name.get(cur).and_then(|b| b.upstream.as_deref()) else {
            break;
        };
        if !by_name.contains_key(up) || !seen.insert(up.to_string()) {
            break;
        }
        chain.push_front(up.to_string());
        cur = up;
    }

    let mut tail = head.to_string();
    while chain.len() <= MAX_STACK_DEPTH {
        let children: Vec<&LocalBranch> = branches
            .iter()
            .filter(|b| b.upstream.as_deref() == Some(tail.as_str()) && !seen.contains(&b.name))
            .collect();
        if children.len() != 1 {
            break;
        }
        let next = children[0].name.clone();
        seen.insert(next.clone());
        chain.push_back(next.clone());
        tail = next;
    }

    if chain.len() < 3 {
        return None;
    }
    let names: Vec<String> = chain.into_iter().collect();
    let mut entries = Vec::with_capacity(names.len() - 1);
    let mut active_idx = 0;
    for (i, pair) in names.windows(2).enumerate() {
        let (prev, next) = (&pair[0], &pair[1]);
        let prev_br = by_name.get(prev.as_str())?;
        let next_br = by_name.get(next.as_str())?;
        if prev == base && next == head {
            active_idx = i;
        }
        entries.push(ChangeStackEntry {
            change_ref: parsed_ref.format_sibling(&format!("{prev}..{next}")),
            title: if next_br.subject.is_empty() {
                next.clone()
            } else {
                next_br.subject.clone()
            },
            rev_id: next_br.oid.clone(),
            ordinal: (i + 1) as u32,
            state: ChangeState::Pending,
            label: Some(next.clone()),
            base_rev: Some(prev_br.oid.clone()),
            external_url: None,
            relation: None,
            added: 0,
            deleted: 0,
        });
    }
    Some(ChangeStack {
        entries,
        active_idx,
        cumulative: false,
        cumulative_ref: Some(parsed_ref.format_sibling(&format!(
            "{}..{}",
            names[0],
            names[names.len() - 1]
        ))),
    })
}

fn concat_raw_patches(files: &[ParsedFile]) -> Vec<u8> {
    let total: usize = files.iter().map(|f| f.raw_patch.len()).sum();
    let mut out = Vec::with_capacity(total);
    for f in files {
        out.extend_from_slice(&f.raw_patch);
    }
    out
}

fn file_mode_str(meta: &fs::Metadata) -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return "100755";
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    "100644"
}
