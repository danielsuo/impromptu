//! Honest `diff_provider/interdiff` (`exact`, `rebased_3way`, `patch_delta`,
//! and `fallback_raw`) over Git snapshots, commits, and sidecar patches.

use crate::contract::{
    change_key_for, ChangeSnapshot, ChangeState, DiffProviderCaps, GitError, InterdiffKind,
    InterdiffMeta, InterdiffReq, RevisionMeta, PROVIDER_ID, SCHEMA_VERSION,
};
use crate::diff::{
    normalize_patch_for_delta, parse_unified_diff, ParseOptions, ParsedDiff, ParsedFile,
};
use crate::exec::GitRunOpts;
use crate::patch_bundle::read_file_capped;
use crate::provider::{CachedSnapshot, ContentSource, DiffOrigin, GitEngine};
use crate::snapshot::{list_snapshots, SnapshotStorage, StoredSnapshot};
use crate::validate::{
    is_git_oid, parse_change_ref, validate_rel_path, validate_rev_spec, GitTarget,
};
use impromptu_core::lock_or_recover;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const MAX_RANGE_DIFF_BYTES: usize = 256 * 1024;

enum InterdiffEndpoint {
    Commit {
        rev_id: String,
        commit_oid: String,
        base_rev: Option<String>,
        snapshot_hash: Option<String>,
    },
    Sidecar {
        rev_id: String,
        base_rev: Option<String>,
        snapshot_hash: String,
        patch_bytes: Vec<u8>,
    },
}

enum MergeTreeResult {
    Clean(ParsedDiff),
    Conflict,
    Unsupported,
}

struct InterdiffOutcome {
    meta: InterdiffMeta,
    parsed: ParsedDiff,
    old_source: ContentSource,
    new_source: ContentSource,
    origin: DiffOrigin,
}

impl GitEngine {
    pub async fn interdiff(
        &self,
        req: InterdiffReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<ChangeSnapshot, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        if matches!(parsed_ref.target, GitTarget::Patch { .. }) {
            return Err(GitError::InvalidInput(
                "interdiff is not supported for immutable git:patch: targets".into(),
            ));
        }
        let from_rev = validate_rev_spec("from_rev", &req.from_rev)?;
        let to_rev = validate_rev_spec("to_rev", &req.to_rev)?;
        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;

        let stored =
            list_snapshots(&self.runner, &repo_root, &parsed_ref.canonical, &self.cfg).await?;
        let revisions: Vec<RevisionMeta> = stored.iter().map(|s| s.meta.clone()).collect();
        let empty_tree = self.runner.empty_tree_oid(&repo_root).await?;

        let ep_from = self
            .resolve_interdiff_endpoint(&repo_root, &from_rev, &stored, empty_tree)
            .await?;
        let ep_to = self
            .resolve_interdiff_endpoint(&repo_root, &to_rev, &stored, empty_tree)
            .await?;

        let outcome = self
            .compute_interdiff(&repo_root, ep_from, ep_to, empty_tree)
            .await?;

        let rev = RevisionMeta {
            rev_id: format!("{}..{}", outcome.meta.from_rev, outcome.meta.to_rev),
            ordinal: revisions.last().map_or(0, |r| r.ordinal),
            snapshot_hash: outcome.parsed.snapshot_hash.clone(),
            base_rev: outcome.meta.to_base_rev.clone(),
            parent_revs: outcome.meta.from_base_rev.iter().cloned().collect(),
            author: None,
            timestamp_ms: None,
            label: Some(format!(
                "{} -> {}",
                outcome.meta.from_rev, outcome.meta.to_rev
            )),
            provider_meta: Some(json!({
                "interdiff_kind": outcome.meta.kind,
                "base_moved": outcome.meta.base_moved,
            })),
        };
        let mut caps = DiffProviderCaps::git_default();
        let has_source = !matches!(outcome.old_source, ContentSource::Unavailable(_))
            || !matches!(outcome.new_source, ContentSource::Unavailable(_));
        if !has_source {
            caps.context = false;
            caps.blame = false;
            caps.blobs = false;
        }
        let snapshot = ChangeSnapshot {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical.clone(),
            change_key: change_key_for(PROVIDER_ID, &parsed_ref.canonical),
            provider: PROVIDER_ID.to_string(),
            title: format!(
                "Interdiff {} -> {}",
                outcome.meta.from_rev, outcome.meta.to_rev
            ),
            description: outcome.meta.note.clone().unwrap_or_default(),
            state: ChangeState::Pending,
            mutable: false,
            rev,
            revisions,
            interdiff: Some(outcome.meta),
            stack: None,
            stats: outcome.parsed.stats,
            files: outcome
                .parsed
                .files
                .iter()
                .map(|f| f.meta.clone())
                .collect(),
            media: Vec::new(),
            caps,
            external_url: None,
            truncated: outcome.parsed.truncated.clone(),
        };
        lock_or_recover(&self.cache).insert(CachedSnapshot {
            repo_root,
            snapshot_hash: snapshot.rev.snapshot_hash.clone(),
            change_refs: BTreeSet::from([parsed_ref.canonical]),
            old_source: outcome.old_source,
            new_source: outcome.new_source,
            origin: outcome.origin,
            parsed: outcome.parsed,
        });
        Ok(snapshot)
    }

    async fn resolve_interdiff_endpoint(
        &self,
        repo_root: &Path,
        rev: &str,
        stored: &[StoredSnapshot],
        empty_tree: &str,
    ) -> Result<InterdiffEndpoint, GitError> {
        if let Some(snap) = stored.iter().find(|s| s.meta.rev_id == rev) {
            let base_rev = Some(
                snap.meta
                    .base_rev
                    .clone()
                    .unwrap_or_else(|| empty_tree.to_string()),
            );
            return match &snap.storage {
                SnapshotStorage::GitRef { commit_oid, .. } => Ok(InterdiffEndpoint::Commit {
                    rev_id: snap.meta.rev_id.clone(),
                    commit_oid: commit_oid.clone(),
                    base_rev,
                    snapshot_hash: Some(snap.meta.snapshot_hash.clone()),
                }),
                SnapshotStorage::Sidecar { patch_path, .. } => {
                    let (patch_bytes, _) = read_file_capped(patch_path, self.cfg.max_patch_bytes)?;
                    Ok(InterdiffEndpoint::Sidecar {
                        rev_id: snap.meta.rev_id.clone(),
                        base_rev,
                        snapshot_hash: snap.meta.snapshot_hash.clone(),
                        patch_bytes,
                    })
                }
            };
        }
        let oid = self.runner.resolve_commit(repo_root, rev).await?;
        let info = self.read_commit_info(repo_root, &oid).await?;
        let base_rev = Some(
            info.parents
                .first()
                .cloned()
                .unwrap_or_else(|| empty_tree.to_string()),
        );
        Ok(InterdiffEndpoint::Commit {
            rev_id: rev.to_string(),
            commit_oid: info.oid,
            base_rev,
            snapshot_hash: None,
        })
    }

    async fn compute_interdiff(
        &self,
        repo_root: &Path,
        from: InterdiffEndpoint,
        to: InterdiffEndpoint,
        empty_tree: &str,
    ) -> Result<InterdiffOutcome, GitError> {
        if let (
            InterdiffEndpoint::Commit {
                rev_id: r1,
                commit_oid: c1,
                base_rev: b1,
                snapshot_hash: h1,
            },
            InterdiffEndpoint::Commit {
                rev_id: r2,
                commit_oid: c2,
                base_rev: b2,
                snapshot_hash: h2,
            },
        ) = (&from, &to)
        {
            let b1_ok = self
                .base_exists(repo_root, b1.as_deref(), empty_tree)
                .await?;
            let b2_ok = self
                .base_exists(repo_root, b2.as_deref(), empty_tree)
                .await?;

            if b1.is_some() && b1 == b2 && b1_ok {
                let parsed = self.diff_trees(repo_root, c1, c2, Some(c1), &[]).await?;
                return Ok(InterdiffOutcome {
                    meta: InterdiffMeta {
                        from_rev: r1.clone(),
                        to_rev: r2.clone(),
                        kind: InterdiffKind::Exact,
                        base_moved: false,
                        from_base_rev: b1.clone(),
                        to_base_rev: b2.clone(),
                        from_snapshot_hash: h1.clone(),
                        to_snapshot_hash: h2.clone(),
                        note: None,
                        range_diff: None,
                    },
                    parsed,
                    old_source: ContentSource::Treeish(c1.clone()),
                    new_source: ContentSource::Treeish(c2.clone()),
                    origin: DiffOrigin::Trees {
                        old: c1.clone(),
                        new: c2.clone(),
                    },
                });
            }

            let base_moved = b1 != b2 || b1.is_none() || b2.is_none();
            if !b1_ok || !b2_ok {
                let parsed = self.diff_trees(repo_root, c1, c2, Some(c1), &[]).await?;
                return Ok(InterdiffOutcome {
                    meta: InterdiffMeta {
                        from_rev: r1.clone(),
                        to_rev: r2.clone(),
                        kind: InterdiffKind::FallbackRaw,
                        base_moved,
                        from_base_rev: b1.clone(),
                        to_base_rev: b2.clone(),
                        from_snapshot_hash: h1.clone(),
                        to_snapshot_hash: h2.clone(),
                        note: Some(
                            "base object unavailable; showing raw diff including any base drift"
                                .to_string(),
                        ),
                        range_diff: None,
                    },
                    parsed,
                    old_source: ContentSource::Treeish(c1.clone()),
                    new_source: ContentSource::Treeish(c2.clone()),
                    origin: DiffOrigin::Trees {
                        old: c1.clone(),
                        new: c2.clone(),
                    },
                });
            }

            let b1_str = b1.as_deref().expect("checked b1_ok");
            let b2_str = b2.as_deref().expect("checked b2_ok");
            let (bare_dir, bare_env) = self
                .create_isolated_bare_repo(repo_root, empty_tree)
                .await?;
            match self
                .try_merge_tree_3way(bare_dir.path(), &bare_env, b1_str, b2_str, c1, c2)
                .await?
            {
                MergeTreeResult::Clean(parsed) => {
                    return Ok(InterdiffOutcome {
                        meta: InterdiffMeta {
                            from_rev: r1.clone(),
                            to_rev: r2.clone(),
                            kind: InterdiffKind::Rebased3Way,
                            base_moved: true,
                            from_base_rev: b1.clone(),
                            to_base_rev: b2.clone(),
                            from_snapshot_hash: h1.clone(),
                            to_snapshot_hash: h2.clone(),
                            note: None,
                            range_diff: None,
                        },
                        parsed,
                        old_source: ContentSource::Unavailable(
                            "synthetic 3-way rebased base tree is ephemeral".to_string(),
                        ),
                        new_source: ContentSource::Treeish(c2.clone()),
                        origin: DiffOrigin::Static,
                    });
                }
                other @ (MergeTreeResult::Conflict | MergeTreeResult::Unsupported) => {
                    let is_conflict = matches!(other, MergeTreeResult::Conflict);
                    let range_diff = self
                        .try_range_diff(bare_dir.path(), &bare_env, b1_str, c1, b2_str, c2)
                        .await;
                    if !is_conflict && range_diff.is_none() {
                        let parsed = self.diff_trees(repo_root, c1, c2, Some(c1), &[]).await?;
                        return Ok(InterdiffOutcome {
                            meta: InterdiffMeta {
                                from_rev: r1.clone(),
                                to_rev: r2.clone(),
                                kind: InterdiffKind::FallbackRaw,
                                base_moved: true,
                                from_base_rev: b1.clone(),
                                to_base_rev: b2.clone(),
                                from_snapshot_hash: h1.clone(),
                                to_snapshot_hash: h2.clone(),
                                note: Some(
                                    "3-way merge-tree and range-diff unavailable; showing raw diff"
                                        .to_string(),
                                ),
                                range_diff: None,
                            },
                            parsed,
                            old_source: ContentSource::Treeish(c1.clone()),
                            new_source: ContentSource::Treeish(c2.clone()),
                            origin: DiffOrigin::Trees {
                                old: c1.clone(),
                                new: c2.clone(),
                            },
                        });
                    }
                    let p1 = self
                        .diff_trees(repo_root, b1_str, c1, Some(b1_str), &[])
                        .await?;
                    let p2 = self
                        .diff_trees(repo_root, b2_str, c2, Some(b2_str), &[])
                        .await?;
                    let parsed = self
                        .compute_patch_delta(&p1.files, &p2.files, Some(b2_str))
                        .await?;
                    let note = if is_conflict {
                        "3-way rebase conflicted; showing patch-delta approximation"
                    } else {
                        "3-way merge-tree unavailable; showing patch-delta approximation"
                    };
                    return Ok(InterdiffOutcome {
                        meta: InterdiffMeta {
                            from_rev: r1.clone(),
                            to_rev: r2.clone(),
                            kind: InterdiffKind::PatchDelta,
                            base_moved: true,
                            from_base_rev: b1.clone(),
                            to_base_rev: b2.clone(),
                            from_snapshot_hash: h1.clone(),
                            to_snapshot_hash: h2.clone(),
                            note: Some(note.to_string()),
                            range_diff,
                        },
                        parsed,
                        old_source: ContentSource::Unavailable(
                            "patch-delta interdiff has no direct source tree".to_string(),
                        ),
                        new_source: ContentSource::Unavailable(
                            "patch-delta interdiff has no direct source tree".to_string(),
                        ),
                        origin: DiffOrigin::Static,
                    });
                }
            }
        }

        // At least one endpoint is a read-only sidecar patch snapshot.
        let (r1, b1, h1, f1) = self
            .endpoint_patch_files(repo_root, from, empty_tree)
            .await?;
        let (r2, b2, h2, f2) = self.endpoint_patch_files(repo_root, to, empty_tree).await?;
        let base_moved = b1 != b2 || b1.is_none() || b2.is_none();
        let parsed = self.compute_patch_delta(&f1, &f2, b2.as_deref()).await?;
        Ok(InterdiffOutcome {
            meta: InterdiffMeta {
                from_rev: r1,
                to_rev: r2,
                kind: InterdiffKind::PatchDelta,
                base_moved,
                from_base_rev: b1,
                to_base_rev: b2,
                from_snapshot_hash: h1,
                to_snapshot_hash: h2,
                note: Some("sidecar patch snapshot; showing patch-delta approximation".to_string()),
                range_diff: None,
            },
            parsed,
            old_source: ContentSource::Unavailable(
                "patch-delta interdiff has no direct source tree".to_string(),
            ),
            new_source: ContentSource::Unavailable(
                "patch-delta interdiff has no direct source tree".to_string(),
            ),
            origin: DiffOrigin::Static,
        })
    }

    async fn base_exists(
        &self,
        repo_root: &Path,
        base: Option<&str>,
        empty_tree: &str,
    ) -> Result<bool, GitError> {
        let Some(b) = base else {
            return Ok(false);
        };
        if b == empty_tree {
            return Ok(true);
        }
        self.runner.has_treeish(repo_root, b).await
    }

    /// Initializes an ephemeral bare Git directory borrowing `repo_root`'s object
    /// database via `objects/info/alternates` with zero repo/global/system config
    /// or attributes. This keeps synthetic `merge-tree --write-tree` objects out
    /// of `repo_root` and prevents untrusted `merge.*.driver` or `diff.*.textconv`
    /// (which `git range-diff`'s internal `git log` otherwise executes) from running.
    async fn create_isolated_bare_repo(
        &self,
        repo_root: &Path,
        empty_tree: &str,
    ) -> Result<(tempfile::TempDir, Vec<(&'static str, String)>), GitError> {
        let bare = tempfile::tempdir()
            .map_err(|e| GitError::Io(format!("failed to create temp bare git dir: {e}")))?;
        let objects_dir = self
            .runner
            .git_path(repo_root, &["--git-path", "objects"])
            .await?;
        let objects_str = objects_dir.to_string_lossy();
        if objects_str.contains('\n') || objects_str.contains('\r') || objects_str.contains('\0') {
            return Err(GitError::InvalidInput(
                "repository objects path contains control characters".into(),
            ));
        }

        let mut init_args = vec!["init", "-q", "--bare"];
        if empty_tree.len() == 64 {
            init_args.push("--object-format=sha256");
        }
        init_args.push(".");
        let mut init_opts = GitRunOpts::write();
        init_opts.extra_env = vec![
            ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
            ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()),
            ("GIT_ATTR_NOSYSTEM", "1".to_string()),
        ];
        self.runner
            .run_ok(bare.path(), &init_args, init_opts)
            .await?;

        let info_dir = bare.path().join("objects").join("info");
        fs::create_dir_all(&info_dir)
            .map_err(|e| GitError::Io(format!("failed to create temp alternates dir: {e}")))?;
        fs::write(info_dir.join("alternates"), format!("{objects_str}\n"))
            .map_err(|e| GitError::Io(format!("failed to write temp alternates: {e}")))?;

        if let Ok(shallow) = self
            .runner
            .git_path(repo_root, &["--git-path", "shallow"])
            .await
        {
            if shallow.is_file() {
                let _ = fs::copy(&shallow, bare.path().join("shallow"));
            }
        }

        let env = vec![
            ("GIT_DIR", bare.path().to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
            ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()),
            ("GIT_ATTR_NOSYSTEM", "1".to_string()),
        ];
        Ok((bare, env))
    }

    async fn try_merge_tree_3way(
        &self,
        bare_dir: &Path,
        bare_env: &[(&str, String)],
        b1: &str,
        b2: &str,
        c1: &str,
        c2: &str,
    ) -> Result<MergeTreeResult, GitError> {
        let merge_base_flag = format!("--merge-base={b1}");
        let mut opts = GitRunOpts::read();
        opts.extra_env = bare_env.to_vec();
        let out = self
            .runner
            .run(
                bare_dir,
                &["merge-tree", "--write-tree", &merge_base_flag, b2, c1],
                opts,
            )
            .await?;
        if out.code == 0 {
            let stdout = out.stdout_str();
            let first_line = stdout.lines().next().unwrap_or("").trim();
            if is_git_oid(first_line) {
                let parsed = self
                    .diff_trees(bare_dir, first_line, c2, Some(b2), bare_env)
                    .await?;
                return Ok(MergeTreeResult::Clean(parsed));
            }
            return Ok(MergeTreeResult::Unsupported);
        }
        if out.code == 1 {
            return Ok(MergeTreeResult::Conflict);
        }
        Ok(MergeTreeResult::Unsupported)
    }

    async fn try_range_diff(
        &self,
        bare_dir: &Path,
        bare_env: &[(&str, String)],
        b1: &str,
        c1: &str,
        b2: &str,
        c2: &str,
    ) -> Option<String> {
        let r1 = format!("{b1}..{c1}");
        let r2 = format!("{b2}..{c2}");
        let mut opts = GitRunOpts::read();
        opts.extra_env = bare_env.to_vec();
        let out = self
            .runner
            .run_bounded(
                bare_dir,
                &[
                    "range-diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    &r1,
                    &r2,
                ],
                opts,
                MAX_RANGE_DIFF_BYTES,
            )
            .await
            .ok()?;
        if out.code != 0 && !out.truncated {
            return None;
        }
        Some(out.stdout_str())
    }

    async fn endpoint_patch_files(
        &self,
        repo_root: &Path,
        ep: InterdiffEndpoint,
        empty_tree: &str,
    ) -> Result<(String, Option<String>, Option<String>, Vec<ParsedFile>), GitError> {
        match ep {
            InterdiffEndpoint::Commit {
                rev_id,
                commit_oid,
                base_rev,
                snapshot_hash,
            } => {
                let base = base_rev.as_deref().unwrap_or(empty_tree);
                let eff_base = if self.base_exists(repo_root, Some(base), empty_tree).await? {
                    base
                } else {
                    empty_tree
                };
                let pd = self
                    .diff_trees(repo_root, eff_base, &commit_oid, base_rev.as_deref(), &[])
                    .await?;
                Ok((rev_id, base_rev, snapshot_hash, pd.files))
            }
            InterdiffEndpoint::Sidecar {
                rev_id,
                base_rev,
                snapshot_hash,
                patch_bytes,
            } => {
                let plugin_roots = self.cfg.plugin_root_refs();
                let empty_conflicts = BTreeSet::new();
                let pd = parse_unified_diff(
                    &patch_bytes,
                    &ParseOptions {
                        max_files: self.cfg.max_manifest_files,
                        max_bytes: self.cfg.max_patch_bytes,
                        include_lines: false,
                        plugin_roots: &plugin_roots,
                        input_truncated: false,
                        total_files_hint: None,
                        base_rev: base_rev.as_deref(),
                        conflicted_paths: &empty_conflicts,
                    },
                );
                Ok((rev_id, base_rev, Some(snapshot_hash), pd.files))
            }
        }
    }

    async fn compute_patch_delta(
        &self,
        old_files: &[ParsedFile],
        new_files: &[ParsedFile],
        base_rev: Option<&str>,
    ) -> Result<ParsedDiff, GitError> {
        let tmp = tempfile::tempdir()
            .map_err(|e| GitError::Io(format!("failed to create patch-delta dir: {e}")))?;
        let old_dir = tmp.path().join("a");
        let new_dir = tmp.path().join("b");
        fs::create_dir_all(&old_dir).map_err(|e| GitError::Io(e.to_string()))?;
        fs::create_dir_all(&new_dir).map_err(|e| GitError::Io(e.to_string()))?;
        write_normalized_patches(&old_dir, old_files)?;
        write_normalized_patches(&new_dir, new_files)?;

        let args = [
            "diff",
            "--no-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--full-index",
            "--no-renames",
            "--no-prefix",
            "--",
            "a",
            "b",
        ];
        let out = self
            .runner
            .run_bounded(
                tmp.path(),
                &args,
                GitRunOpts::read(),
                self.cfg.max_patch_bytes,
            )
            .await?;
        // `git diff --no-index` returns 0 (identical) or 1 (differences found).
        if !matches!(out.code, 0 | 1) && !out.truncated {
            return Err(GitError::Exec(format!(
                "git diff --no-index exited {}: {}",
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
}

fn write_normalized_patches(root: &Path, files: &[ParsedFile]) -> Result<(), GitError> {
    for f in files {
        let rel = validate_rel_path(&f.meta.path)?;
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| GitError::Io(e.to_string()))?;
        }
        let norm = normalize_patch_for_delta(&f.raw_patch, f.is_binary);
        fs::write(&dest, norm).map_err(|e| GitError::Io(e.to_string()))?;
    }
    Ok(())
}
