//! Per-file `DiffProvider` read operations (`file_diff`, `context`, `blame`,
//! `blob`) and `format-patch` export/parse handlers.

use crate::contract::{
    BinaryDiffMeta, BlameReq, BlameSpan, BlobRef, BlobReq, ContextLine, ContextLines, ContextReq,
    DiffHunk, DiffScope, DiffSide, FileDiff, FileDiffReq, FileStatus, FormatPatchExportReq,
    FormatPatchExportResp, FormatPatchParseReq, FormatPatchParseResp, GitError,
    DEFAULT_FILE_DIFF_HUNK_LIMIT, MAX_BLAME_LINES, MAX_CONTEXT_LINES, MAX_FILE_DIFF_HUNK_LIMIT,
    SCHEMA_VERSION,
};
use crate::diff::{
    apply_hunks_to_lines, detect_language, detect_mime, format_bounded_line, looks_binary,
    parse_blame_porcelain, parse_unified_diff, sha256_hex, split_file_lines, ParseOptions,
    ParsedFile,
};
use crate::exec::{GitRunOpts, SAFE_DIFF_FLAGS};
use crate::patch_bundle::{
    build_patch_series_snapshot, read_file_capped, split_format_patch_series, BuildPatchSeriesInput,
};
use crate::provider::{CachedSnapshot, ContentSource, DiffOrigin, GitEngine};
use crate::snapshot::list_snapshots;
use crate::validate::{
    ensure_confined_path, is_outside_or_git, is_within_any, normalize_lexical, parse_change_ref,
    path_to_posix, resolve_candidate_root, validate_rel_path, validate_rev_spec,
    validate_snapshot_hash, GitTarget, ParsedChangeRef,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use impromptu_core::lock_or_recover;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_CONTEXT_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_OVERSIZED_GIT_HASH_BYTES: u64 = 16 * 1024 * 1024;
const MAX_OVERSIZED_DISK_HASH_BYTES: u64 = 64 * 1024 * 1024;
const BLOB_SNIFF_BYTES: usize = 8 * 1024;

impl GitEngine {
    async fn load_cached_snapshot(
        &self,
        repo_root: &Path,
        parsed_ref: &ParsedChangeRef,
        snapshot_hash: &str,
    ) -> Result<CachedSnapshot, GitError> {
        if let Some(hit) =
            lock_or_recover(&self.cache).get(repo_root, &parsed_ref.canonical, snapshot_hash)
        {
            return Ok(hit);
        }
        if !matches!(parsed_ref.target, GitTarget::Patch { .. }) {
            let stored =
                list_snapshots(&self.runner, repo_root, &parsed_ref.canonical, &self.cfg).await?;
            if let Some(found) = stored
                .iter()
                .find(|s| s.meta.snapshot_hash == snapshot_hash)
            {
                let revisions = stored.iter().map(|s| s.meta.clone()).collect();
                let (_snap, cached) = self
                    .resolve_stored_snapshot(repo_root, parsed_ref, found, revisions)
                    .await?;
                lock_or_recover(&self.cache).insert(cached.clone());
                return Ok(cached);
            }
        }
        let (snap, cached) = self.resolve_inner(repo_root, parsed_ref, None).await?;
        if snap.rev.snapshot_hash != snapshot_hash {
            return Err(GitError::StaleSnapshot {
                expected: snapshot_hash.to_string(),
                actual: snap.rev.snapshot_hash,
            });
        }
        lock_or_recover(&self.cache).insert(cached.clone());
        Ok(cached)
    }

    pub async fn file_diff(
        &self,
        req: FileDiffReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<FileDiff, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let snapshot_hash = validate_snapshot_hash(&req.snapshot_hash)?;
        let rel = validate_rel_path(&req.path)?;
        let rel_posix = path_to_posix(&rel);
        let offset = match req.cursor.as_deref() {
            Some(c) => c
                .parse::<usize>()
                .map_err(|_| GitError::InvalidInput(format!("invalid cursor '{c}'")))?,
            None => 0,
        };
        let limit = match req.limit {
            Some(0) => return Err(GitError::InvalidInput("limit must be >= 1".into())),
            Some(n) => n.min(MAX_FILE_DIFF_HUNK_LIMIT),
            None => DEFAULT_FILE_DIFF_HUNK_LIMIT,
        };

        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;
        ensure_confined_path(&repo_root, &rel, false)?;

        let cached = self
            .load_cached_snapshot(&repo_root, &parsed_ref, snapshot_hash)
            .await?;
        let entry = cached
            .parsed
            .files
            .iter()
            .find(|f| f.meta.path == rel_posix)
            .ok_or_else(|| {
                GitError::NotFound(format!("path '{rel_posix}' not present in snapshot"))
            })?;

        let ignore_ws = req.ignore_whitespace.unwrap_or(false);
        let all_hunks = if ignore_ws {
            self.load_file_hunks_ignore_ws(&repo_root, &cached, entry)
                .await?
        } else {
            self.hydrate_file_hunks(entry)
        };

        let total = all_hunks.len();
        let start = offset.min(total);
        let end = start.saturating_add(limit).min(total);
        let page = all_hunks[start..end].to_vec();
        let has_more = end < total;
        let next_cursor = has_more.then(|| end.to_string());

        let binary = if entry.is_binary {
            Some(
                self.build_binary_meta(&repo_root, &cached, entry, &rel, &rel_posix)
                    .await,
            )
        } else {
            None
        };

        Ok(FileDiff {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical,
            snapshot_hash: snapshot_hash.to_string(),
            file: entry.meta.clone(),
            hunks: page,
            next_cursor,
            has_more,
            language: if entry.is_binary {
                None
            } else {
                detect_language(&rel_posix)
            },
            binary,
        })
    }

    fn hydrate_file_hunks(&self, entry: &ParsedFile) -> Vec<DiffHunk> {
        if !entry.hunks.is_empty() || entry.meta.hunk_ids.is_empty() {
            return entry.hunks.clone();
        }
        let plugin_roots = self.cfg.plugin_root_refs();
        let empty_conflicts = BTreeSet::new();
        let pd = parse_unified_diff(
            &entry.raw_patch,
            &ParseOptions {
                max_files: 1,
                max_bytes: entry.raw_patch.len().max(1),
                include_lines: true,
                plugin_roots: &plugin_roots,
                input_truncated: false,
                total_files_hint: None,
                base_rev: None,
                conflicted_paths: &empty_conflicts,
            },
        );
        pd.files
            .into_iter()
            .next()
            .map_or_else(Vec::new, |f| f.hunks)
    }

    async fn load_file_hunks_ignore_ws(
        &self,
        repo_root: &Path,
        cached: &CachedSnapshot,
        entry: &ParsedFile,
    ) -> Result<Vec<DiffHunk>, GitError> {
        if entry.is_binary || entry.meta.status == FileStatus::Conflicted {
            return Ok(Vec::new());
        }
        let mut args = vec!["diff", "-w"];
        args.extend_from_slice(SAFE_DIFF_FLAGS);
        match &cached.origin {
            DiffOrigin::Trees { old, new } => {
                args.push(old.as_str());
                args.push(new.as_str());
            }
            DiffOrigin::Live { scope, base_tree } => {
                if matches!(scope, DiffScope::Worktree | DiffScope::Unstaged)
                    && entry.meta.status == FileStatus::Added
                    && !self.is_tracked_in_index(repo_root, &entry.meta.path).await
                {
                    return Ok(self
                        .hydrate_file_hunks(entry)
                        .into_iter()
                        .filter(|h| !h.whitespace_only)
                        .collect());
                }
                match scope {
                    DiffScope::Worktree => args.push(base_tree.as_str()),
                    DiffScope::Staged => {
                        args.push("--cached");
                        args.push(base_tree.as_str());
                    }
                    DiffScope::Unstaged => {}
                }
            }
            DiffOrigin::Static => {
                return Ok(self
                    .hydrate_file_hunks(entry)
                    .into_iter()
                    .filter(|h| !h.whitespace_only)
                    .collect());
            }
        }
        args.push("--");
        if let Some(ref old_p) = entry.meta.old_path {
            if validate_rel_path(old_p).is_ok() {
                args.push(old_p.as_str());
            }
        }
        args.push(entry.meta.path.as_str());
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
                "git diff -w exited {}: {}",
                out.code,
                out.detail()
            )));
        }
        let plugin_roots = self.cfg.plugin_root_refs();
        let empty_conflicts = BTreeSet::new();
        let pd = parse_unified_diff(
            &out.stdout,
            &ParseOptions {
                max_files: 4,
                max_bytes: self.cfg.max_patch_bytes,
                include_lines: true,
                plugin_roots: &plugin_roots,
                input_truncated: out.truncated,
                total_files_hint: None,
                base_rev: None,
                conflicted_paths: &empty_conflicts,
            },
        );
        Ok(pd
            .files
            .into_iter()
            .find(|f| f.meta.path == entry.meta.path)
            .map_or_else(Vec::new, |f| f.hunks))
    }

    async fn build_binary_meta(
        &self,
        repo_root: &Path,
        cached: &CachedSnapshot,
        entry: &ParsedFile,
        rel: &Path,
        rel_posix: &str,
    ) -> BinaryDiffMeta {
        let old_rel_str = entry.meta.old_path.as_deref().unwrap_or(rel_posix);
        let old_blob = match validate_rel_path(old_rel_str) {
            Ok(or) => self
                .read_blob_from_source(
                    repo_root,
                    &cached.old_source,
                    &or,
                    old_rel_str,
                    DiffSide::Old,
                    false,
                )
                .await
                .ok(),
            Err(_) => None,
        };
        let new_blob = self
            .read_blob_from_source(
                repo_root,
                &cached.new_source,
                rel,
                rel_posix,
                DiffSide::New,
                false,
            )
            .await
            .ok();
        let (mime_type, safe_inline_image) = new_blob
            .as_ref()
            .or(old_blob.as_ref())
            .map(|b| (b.mime_type.clone(), b.safe_inline_image))
            .unwrap_or_else(|| detect_mime(rel_posix, None));
        BinaryDiffMeta {
            mime_type,
            old_size_bytes: old_blob.as_ref().map(|b| b.size_bytes),
            new_size_bytes: new_blob.as_ref().map(|b| b.size_bytes),
            old_blob_ref: old_blob.as_ref().and_then(|b| b.blob_ref.clone()),
            new_blob_ref: new_blob.as_ref().and_then(|b| b.blob_ref.clone()),
            old_sha256: old_blob.and_then(|b| b.sha256),
            new_sha256: new_blob.and_then(|b| b.sha256),
            safe_inline_image,
        }
    }

    pub async fn context(
        &self,
        req: ContextReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<ContextLines, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let snapshot_hash = validate_snapshot_hash(&req.snapshot_hash)?;
        let rel = validate_rel_path(&req.path)?;
        let rel_posix = path_to_posix(&rel);
        validate_line_range(req.start, req.end, MAX_CONTEXT_LINES, "context")?;

        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;
        ensure_confined_path(&repo_root, &rel, false)?;

        let cached = self
            .load_cached_snapshot(&repo_root, &parsed_ref, snapshot_hash)
            .await?;
        let source = match req.side {
            DiffSide::Old => &cached.old_source,
            DiffSide::New => &cached.new_source,
        };

        let all_lines: Vec<String> = match source {
            ContentSource::PatchedBase { base_rev } => {
                let entry = cached
                    .parsed
                    .files
                    .iter()
                    .find(|f| f.meta.path == rel_posix);
                let base_path = entry
                    .and_then(|e| e.meta.old_path.as_deref())
                    .unwrap_or(&rel_posix);
                let base_rel = validate_rel_path(base_path)?;
                let base_lines = if entry.is_some_and(|e| e.meta.status == FileStatus::Added) {
                    Vec::new()
                } else {
                    let raw = self
                        .read_text_bytes(
                            &repo_root,
                            &ContentSource::Treeish(base_rev.clone()),
                            &base_rel,
                            base_path,
                        )
                        .await?;
                    split_file_lines(&raw)
                        .into_iter()
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .collect()
                };
                match entry {
                    Some(e) => {
                        let hunks = self.hydrate_file_hunks(e);
                        apply_hunks_to_lines(&base_lines, &hunks)
                    }
                    None => base_lines,
                }
            }
            other => {
                let raw = self
                    .read_text_bytes(&repo_root, other, &rel, &rel_posix)
                    .await?;
                split_file_lines(&raw)
                    .into_iter()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .collect()
            }
        };

        let total_lines = all_lines.len() as u32;
        let mut lines = Vec::new();
        let actual_end = if total_lines == 0 || req.start > total_lines {
            req.start.saturating_sub(1)
        } else {
            let stop = req.end.min(total_lines);
            for ln in req.start..=stop {
                let (text, truncated, full_bytes) =
                    format_bounded_line(all_lines[(ln - 1) as usize].as_bytes());
                lines.push(ContextLine {
                    line: ln,
                    text,
                    truncated,
                    full_bytes,
                });
            }
            stop
        };

        let has_more = actual_end < total_lines;
        Ok(ContextLines {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical,
            snapshot_hash: snapshot_hash.to_string(),
            path: rel_posix,
            side: req.side,
            start: req.start,
            end: actual_end,
            total_lines,
            lines,
            has_more,
        })
    }

    async fn read_text_bytes(
        &self,
        repo_root: &Path,
        source: &ContentSource,
        rel: &Path,
        rel_posix: &str,
    ) -> Result<Vec<u8>, GitError> {
        let bytes = match source {
            ContentSource::Empty => {
                return Err(GitError::NotFound(format!(
                    "path '{rel_posix}' does not exist in empty base tree"
                )));
            }
            ContentSource::Unavailable(msg) => return Err(GitError::NotFound(msg.clone())),
            ContentSource::PatchedBase { .. } => unreachable!("handled by caller"),
            ContentSource::Worktree => {
                let canon = ensure_confined_path(repo_root, rel, true)?;
                let meta = fs::metadata(&canon)
                    .map_err(|e| GitError::Io(format!("cannot stat '{rel_posix}': {e}")))?;
                if !meta.is_file() {
                    return Err(GitError::InvalidInput(format!(
                        "path '{rel_posix}' is not a regular file"
                    )));
                }
                let (b, trunc) = read_file_capped(&canon, MAX_CONTEXT_FILE_BYTES)?;
                if trunc {
                    return Err(GitError::InvalidInput(format!(
                        "file '{rel_posix}' exceeds {MAX_CONTEXT_FILE_BYTES} byte context cap"
                    )));
                }
                b
            }
            ContentSource::Treeish(oid) => {
                self.check_git_symlink_confined(repo_root, Some(oid), rel, rel_posix)
                    .await?;
                let spec = format!("{oid}:{rel_posix}");
                self.read_git_object_bytes(repo_root, &spec, rel_posix, MAX_CONTEXT_FILE_BYTES)
                    .await?
            }
            ContentSource::Index => {
                self.check_git_symlink_confined(repo_root, None, rel, rel_posix)
                    .await?;
                let spec = format!(":{rel_posix}");
                self.read_git_object_bytes(repo_root, &spec, rel_posix, MAX_CONTEXT_FILE_BYTES)
                    .await?
            }
        };
        if looks_binary(&bytes) {
            return Err(GitError::InvalidInput(format!(
                "cannot expand text context for binary file '{rel_posix}'"
            )));
        }
        Ok(bytes)
    }

    async fn read_git_object_bytes(
        &self,
        repo_root: &Path,
        spec: &str,
        rel_posix: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, GitError> {
        let size = self.git_object_size(repo_root, spec, rel_posix).await?;
        if size > max_bytes as u64 {
            return Err(GitError::InvalidInput(format!(
                "file '{rel_posix}' ({size} bytes) exceeds {max_bytes} byte cap"
            )));
        }
        let out = self
            .runner
            .run_bounded(
                repo_root,
                &["cat-file", "--end-of-options", "blob", spec],
                GitRunOpts::read(),
                max_bytes,
            )
            .await?;
        if out.code != 0 || out.truncated {
            return Err(GitError::NotFound(format!(
                "cannot read '{rel_posix}': {}",
                out.detail()
            )));
        }
        Ok(out.stdout)
    }

    async fn git_object_size(
        &self,
        repo_root: &Path,
        spec: &str,
        rel_posix: &str,
    ) -> Result<u64, GitError> {
        let out = self
            .runner
            .run(
                repo_root,
                &["cat-file", "-s", "--end-of-options", spec],
                GitRunOpts::read(),
            )
            .await?;
        if out.code != 0 {
            return Err(GitError::NotFound(format!(
                "path '{rel_posix}' not found in git object database"
            )));
        }
        out.stdout_str()
            .trim()
            .parse::<u64>()
            .map_err(|e| GitError::Exec(format!("invalid object size for '{rel_posix}': {e}")))
    }

    async fn check_git_symlink_confined(
        &self,
        repo_root: &Path,
        treeish: Option<&str>,
        rel: &Path,
        rel_posix: &str,
    ) -> Result<(), GitError> {
        let mode_is_symlink = match treeish {
            Some(oid) => self
                .runner
                .run(
                    repo_root,
                    &["ls-tree", oid, "--", rel_posix],
                    GitRunOpts::read(),
                )
                .await
                .is_ok_and(|o| o.code == 0 && o.stdout.starts_with(b"120000 ")),
            None => self
                .runner
                .run(
                    repo_root,
                    &["ls-files", "-s", "--", rel_posix],
                    GitRunOpts::read(),
                )
                .await
                .is_ok_and(|o| o.code == 0 && o.stdout.starts_with(b"120000 ")),
        };
        if !mode_is_symlink {
            return Ok(());
        }
        let spec = match treeish {
            Some(oid) => format!("{oid}:{rel_posix}"),
            None => format!(":{rel_posix}"),
        };
        let out = self
            .runner
            .run_bounded(
                repo_root,
                &["cat-file", "--end-of-options", "blob", &spec],
                GitRunOpts::read(),
                4096,
            )
            .await?;
        if out.code != 0 {
            return Ok(());
        }
        let target = PathBuf::from(out.stdout_str());
        let parent = repo_root
            .join(rel)
            .parent()
            .unwrap_or(repo_root)
            .to_path_buf();
        let resolved = if target.is_absolute() {
            normalize_lexical(&target)
        } else {
            normalize_lexical(&parent.join(target))
        };
        if is_outside_or_git(repo_root, &resolved) {
            return Err(GitError::Forbidden(format!(
                "path '{rel_posix}' is a symlink escaping repository root"
            )));
        }
        Ok(())
    }

    async fn is_tracked_in_index(&self, repo_root: &Path, rel_posix: &str) -> bool {
        self.runner
            .run(
                repo_root,
                &["ls-files", "--error-unmatch", "--", rel_posix],
                GitRunOpts::read(),
            )
            .await
            .is_ok_and(|o| o.code == 0)
    }

    pub async fn blame(
        &self,
        req: BlameReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<Vec<BlameSpan>, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let snapshot_hash = validate_snapshot_hash(&req.snapshot_hash)?;
        let rel = validate_rel_path(&req.path)?;
        let rel_posix = path_to_posix(&rel);
        validate_line_range(req.start, req.end, MAX_BLAME_LINES, "blame")?;

        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;
        ensure_confined_path(&repo_root, &rel, false)?;

        let cached = self
            .load_cached_snapshot(&repo_root, &parsed_ref, snapshot_hash)
            .await?;
        let source = match req.side {
            DiffSide::Old => &cached.old_source,
            DiffSide::New => &cached.new_source,
        };

        let ignore_revs_rel = Path::new(".git-blame-ignore-revs");
        let use_ignore_revs = repo_root.join(ignore_revs_rel).symlink_metadata().is_ok()
            && ensure_confined_path(&repo_root, ignore_revs_rel, true).is_ok_and(|p| p.is_file());
        let range_arg = format!("{},{}", req.start, req.end);

        match source {
            ContentSource::Empty => Err(GitError::NotFound(format!(
                "path '{rel_posix}' does not exist in empty base tree"
            ))),
            ContentSource::Unavailable(msg) => Err(GitError::NotFound(msg.clone())),
            ContentSource::PatchedBase { .. } => Err(GitError::NotFound(
                "blame is unavailable for patch bundles".into(),
            )),
            ContentSource::Treeish(oid) => {
                self.check_git_symlink_confined(&repo_root, Some(oid), &rel, &rel_posix)
                    .await?;
                let mut args = vec!["blame", "--porcelain", "--no-textconv", "-L", &range_arg];
                if use_ignore_revs {
                    args.push("--ignore-revs-file=.git-blame-ignore-revs");
                }
                args.extend_from_slice(&[oid.as_str(), "--", rel_posix.as_str()]);
                let out = self
                    .runner
                    .run_ok(&repo_root, &args, GitRunOpts::read())
                    .await?;
                Ok(parse_blame_porcelain(&out.stdout))
            }
            ContentSource::Worktree => {
                let canon = ensure_confined_path(&repo_root, &rel, true)?;
                let meta = fs::metadata(&canon)
                    .map_err(|e| GitError::Io(format!("cannot stat '{rel_posix}': {e}")))?;
                if !meta.is_file() {
                    return Err(GitError::InvalidInput(format!(
                        "path '{rel_posix}' is not a regular file"
                    )));
                }
                let has_head = self
                    .runner
                    .try_resolve_commit(&repo_root, "HEAD")
                    .await?
                    .is_some();
                if !has_head || !self.is_tracked_in_index(&repo_root, &rel_posix).await {
                    let (bytes, _) = read_file_capped(&canon, MAX_CONTEXT_FILE_BYTES)?;
                    return self
                        .uncommitted_blame_span(&repo_root, &bytes, req.start, req.end)
                        .await;
                }
                let mut args = vec!["blame", "--porcelain", "--no-textconv", "-L", &range_arg];
                if use_ignore_revs {
                    args.push("--ignore-revs-file=.git-blame-ignore-revs");
                }
                args.extend_from_slice(&["--", rel_posix.as_str()]);
                let out = self
                    .runner
                    .run_ok(&repo_root, &args, GitRunOpts::read())
                    .await?;
                Ok(parse_blame_porcelain(&out.stdout))
            }
            ContentSource::Index => {
                let bytes = self
                    .read_text_bytes(&repo_root, &ContentSource::Index, &rel, &rel_posix)
                    .await?;
                let has_head = self
                    .runner
                    .try_resolve_commit(&repo_root, "HEAD")
                    .await?
                    .is_some();
                if !has_head {
                    return self
                        .uncommitted_blame_span(&repo_root, &bytes, req.start, req.end)
                        .await;
                }
                let mut args = vec![
                    "blame",
                    "--porcelain",
                    "--no-textconv",
                    "--contents",
                    "-",
                    "-L",
                    &range_arg,
                ];
                if use_ignore_revs {
                    args.push("--ignore-revs-file=.git-blame-ignore-revs");
                }
                args.extend_from_slice(&["--", rel_posix.as_str()]);
                let mut opts = GitRunOpts::read();
                opts.stdin = Some(&bytes);
                let out = self.runner.run_ok(&repo_root, &args, opts).await?;
                Ok(parse_blame_porcelain(&out.stdout))
            }
        }
    }

    async fn uncommitted_blame_span(
        &self,
        repo_root: &Path,
        bytes: &[u8],
        start: u32,
        end: u32,
    ) -> Result<Vec<BlameSpan>, GitError> {
        let total = split_file_lines(bytes).len() as u32;
        if total == 0 || start > total {
            return Ok(Vec::new());
        }
        let zero = self.runner.zero_oid(repo_root).await?;
        Ok(vec![BlameSpan {
            start,
            end: end.min(total),
            commit: zero.to_string(),
            author: "Not Committed Yet".to_string(),
            author_time_ms: 0,
            summary: "Not Committed Yet".to_string(),
        }])
    }

    pub async fn blob(
        &self,
        req: BlobReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<BlobRef, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let snapshot_hash = validate_snapshot_hash(&req.snapshot_hash)?;
        let rel = validate_rel_path(&req.path)?;
        let rel_posix = path_to_posix(&rel);

        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;
        ensure_confined_path(&repo_root, &rel, false)?;

        let cached = self
            .load_cached_snapshot(&repo_root, &parsed_ref, snapshot_hash)
            .await?;
        let source = match req.side {
            DiffSide::Old => &cached.old_source,
            DiffSide::New => &cached.new_source,
        };
        self.read_blob_from_source(&repo_root, source, &rel, &rel_posix, req.side, true)
            .await
    }

    async fn read_blob_from_source(
        &self,
        repo_root: &Path,
        source: &ContentSource,
        rel: &Path,
        rel_posix: &str,
        side: DiffSide,
        include_payload: bool,
    ) -> Result<BlobRef, GitError> {
        let max_blob = self.cfg.max_blob_bytes;
        match source {
            ContentSource::Empty => Err(GitError::NotFound(format!(
                "path '{rel_posix}' does not exist in empty base tree"
            ))),
            ContentSource::Unavailable(msg) => Err(GitError::NotFound(msg.clone())),
            ContentSource::PatchedBase { .. } => Err(GitError::NotFound(
                "new-side blob is unavailable for unified patch bundles".into(),
            )),
            ContentSource::Worktree => {
                let canon = ensure_confined_path(repo_root, rel, true)?;
                let meta = fs::metadata(&canon)
                    .map_err(|e| GitError::Io(format!("cannot stat '{rel_posix}': {e}")))?;
                if !meta.is_file() {
                    return Err(GitError::InvalidInput(format!(
                        "path '{rel_posix}' is not a regular file"
                    )));
                }
                let size_bytes = meta.len();
                if size_bytes <= max_blob as u64 {
                    let (bytes, trunc) = read_file_capped(&canon, max_blob)?;
                    if !trunc {
                        return Ok(build_inline_blob_ref(
                            rel_posix,
                            side,
                            &bytes,
                            include_payload,
                        ));
                    }
                }
                let (head, _) = read_file_capped(&canon, BLOB_SNIFF_BYTES)?;
                let (mime_type, safe_inline_image) = detect_mime(rel_posix, Some(&head));
                let sha256 = if size_bytes <= MAX_OVERSIZED_DISK_HASH_BYTES {
                    stream_file_sha256(&canon).ok()
                } else {
                    None
                };
                Ok(BlobRef {
                    schema_version: SCHEMA_VERSION,
                    path: rel_posix.to_string(),
                    side,
                    blob_ref: None,
                    sha256,
                    mime_type,
                    size_bytes,
                    safe_inline_image,
                    is_binary: looks_binary(&head) || safe_inline_image,
                    oversized: true,
                    data_base64: None,
                })
            }
            ContentSource::Treeish(oid) => {
                self.check_git_symlink_confined(repo_root, Some(oid), rel, rel_posix)
                    .await?;
                let spec = format!("{oid}:{rel_posix}");
                self.read_git_blob_ref(repo_root, &spec, rel_posix, side, include_payload)
                    .await
            }
            ContentSource::Index => {
                self.check_git_symlink_confined(repo_root, None, rel, rel_posix)
                    .await?;
                let spec = format!(":{rel_posix}");
                self.read_git_blob_ref(repo_root, &spec, rel_posix, side, include_payload)
                    .await
            }
        }
    }

    async fn read_git_blob_ref(
        &self,
        repo_root: &Path,
        spec: &str,
        rel_posix: &str,
        side: DiffSide,
        include_payload: bool,
    ) -> Result<BlobRef, GitError> {
        let max_blob = self.cfg.max_blob_bytes;
        let size_bytes = self.git_object_size(repo_root, spec, rel_posix).await?;
        if size_bytes <= max_blob as u64 {
            let bytes = self
                .read_git_object_bytes(repo_root, spec, rel_posix, max_blob)
                .await?;
            return Ok(build_inline_blob_ref(
                rel_posix,
                side,
                &bytes,
                include_payload,
            ));
        }
        let (head, sha256) = if size_bytes <= MAX_OVERSIZED_GIT_HASH_BYTES {
            let out = self
                .runner
                .run_bounded(
                    repo_root,
                    &["cat-file", "--end-of-options", "blob", spec],
                    GitRunOpts::read(),
                    MAX_OVERSIZED_GIT_HASH_BYTES as usize,
                )
                .await?;
            if out.code != 0 && !out.truncated {
                return Err(GitError::NotFound(format!(
                    "cannot read blob '{rel_posix}': {}",
                    out.detail()
                )));
            }
            let digest = (!out.truncated && out.code == 0).then(|| sha256_hex(&out.stdout));
            let sniff_len = out.stdout.len().min(BLOB_SNIFF_BYTES);
            (out.stdout[..sniff_len].to_vec(), digest)
        } else {
            let out = self
                .runner
                .run_bounded(
                    repo_root,
                    &["cat-file", "--end-of-options", "blob", spec],
                    GitRunOpts::read(),
                    BLOB_SNIFF_BYTES,
                )
                .await?;
            if out.code != 0 && !out.truncated {
                return Err(GitError::NotFound(format!(
                    "cannot read blob '{rel_posix}': {}",
                    out.detail()
                )));
            }
            (out.stdout, None)
        };
        let (mime_type, safe_inline_image) = detect_mime(rel_posix, Some(&head));
        Ok(BlobRef {
            schema_version: SCHEMA_VERSION,
            path: rel_posix.to_string(),
            side,
            blob_ref: None,
            sha256,
            mime_type,
            size_bytes,
            safe_inline_image,
            is_binary: looks_binary(&head) || safe_inline_image,
            oversized: true,
            data_base64: None,
        })
    }

    pub async fn format_patch_export(
        &self,
        req: FormatPatchExportReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<FormatPatchExportResp, GitError> {
        let parsed_ref = parse_change_ref(&req.change_ref)?;
        let repo_root = self
            .resolve_repo_for_ref(&parsed_ref, req.repo_root.as_deref(), runtime_cwd)
            .await?;

        let (rev_args, base_rev): (Vec<String>, Option<String>) = match &parsed_ref.target {
            GitTarget::Head => {
                let oid = self.runner.resolve_commit(&repo_root, "HEAD").await?;
                let info = self.read_commit_info(&repo_root, &oid).await?;
                (vec!["-1".into(), oid], info.parents.into_iter().next())
            }
            GitTarget::Commit(r) => {
                let oid = self.runner.resolve_commit(&repo_root, r).await?;
                let info = self.read_commit_info(&repo_root, &oid).await?;
                (vec!["-1".into(), oid], info.parents.into_iter().next())
            }
            GitTarget::TwoDot { base, head }
            | GitTarget::Stack {
                base,
                tip: head,
                merge_base: false,
            } => {
                let b = self.runner.resolve_commit(&repo_root, base).await?;
                let h = self.runner.resolve_commit(&repo_root, head).await?;
                let base_opt = self
                    .is_ancestor(&repo_root, &b, &h)
                    .await?
                    .then_some(b.clone());
                (vec![format!("{b}..{h}")], base_opt)
            }
            GitTarget::ThreeDot { base, head }
            | GitTarget::Stack {
                base,
                tip: head,
                merge_base: true,
            } => {
                let b = self.runner.resolve_commit(&repo_root, base).await?;
                let h = self.runner.resolve_commit(&repo_root, head).await?;
                let mb = self
                    .runner
                    .run_ok(&repo_root, &["merge-base", &b, &h], GitRunOpts::read())
                    .await?
                    .stdout_str()
                    .trim()
                    .to_string();
                (vec![format!("{mb}..{h}")], Some(mb))
            }
            GitTarget::Live(_) | GitTarget::Patch { .. } => {
                return Err(GitError::InvalidInput(
                    "format_patch_export requires a commit, @head, range, or stack change_ref"
                        .into(),
                ));
            }
        };

        let mut args = vec![
            "format-patch",
            "--stdout",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-signature",
            "--full-index",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        let base_flag = match base_rev.as_deref() {
            Some(b) if self.runner.has_treeish(&repo_root, b).await? => Some(format!("--base={b}")),
            _ => None,
        };
        if let Some(ref bf) = base_flag {
            args.push(bf.as_str());
        }
        for a in &rev_args {
            args.push(a.as_str());
        }
        let out = self
            .runner
            .run_bounded(
                &repo_root,
                &args,
                GitRunOpts::read(),
                self.cfg.max_patch_bytes,
            )
            .await?;
        if out.truncated {
            return Err(GitError::InvalidInput(format!(
                "format-patch output exceeds max_patch_bytes ({})",
                self.cfg.max_patch_bytes
            )));
        }
        if out.code != 0 {
            return Err(GitError::Exec(format!(
                "git format-patch exited {}: {}",
                out.code,
                out.detail()
            )));
        }
        let patch_count = if out.stdout.is_empty() {
            0
        } else {
            split_format_patch_series(&out.stdout)?.len() as u32
        };
        Ok(FormatPatchExportResp {
            schema_version: SCHEMA_VERSION,
            change_ref: parsed_ref.canonical,
            patch_count,
            mbox: out.stdout_str(),
            base_rev,
        })
    }

    pub async fn format_patch_parse(
        &self,
        req: FormatPatchParseReq,
        runtime_cwd: Option<&Path>,
    ) -> Result<FormatPatchParseResp, GitError> {
        if req.mbox.len() > self.cfg.max_patch_bytes {
            return Err(GitError::InvalidInput(format!(
                "mbox exceeds max_patch_bytes ({})",
                self.cfg.max_patch_bytes
            )));
        }
        if let Some(ref b) = req.base_rev {
            validate_rev_spec("base_rev", b)?;
        }
        let (base_ref, active_ref, active_index) = match req.change_ref.as_deref() {
            Some(raw) => {
                let p = parse_change_ref(raw)?;
                match &p.target {
                    GitTarget::Patch {
                        rel_display,
                        patch_index,
                        ..
                    } => (
                        p.format_sibling(&format!("patch:{rel_display}")),
                        p.canonical.clone(),
                        *patch_index,
                    ),
                    _ => (p.canonical.clone(), p.canonical.clone(), None),
                }
            }
            None => {
                let digest = sha256_hex(req.mbox.as_bytes());
                let r = format!("git:patch:inline-{}", &digest[..16]);
                (r.clone(), r, None)
            }
        };

        let detected_base = req.base_rev.clone().or_else(|| {
            split_format_patch_series(req.mbox.as_bytes())
                .ok()
                .and_then(|ps| ps.into_iter().find_map(|p| p.base_commit))
        });
        let fallback_cwd = self.default_cwd();
        let eff_cwd = runtime_cwd.or(fallback_cwd.as_deref());
        let checked_repo =
            if req.repo_root.is_some() || (detected_base.is_some() && eff_cwd.is_some()) {
                match resolve_candidate_root(req.repo_root.as_deref(), eff_cwd, &self.cfg) {
                    Ok(cand) => match self.runner.repo_toplevel(&cand.candidate).await {
                        Ok(top) => {
                            if (cand.explicit_allowed_roots || cand.explicit_request)
                                && !is_within_any(&top, &cand.allowed_roots)
                            {
                                if req.repo_root.is_some() {
                                    return Err(GitError::Forbidden(format!(
                                        "repository root '{}' is outside allowed roots",
                                        top.display()
                                    )));
                                }
                                None
                            } else {
                                Some(top)
                            }
                        }
                        Err(e) if req.repo_root.is_some() => return Err(e),
                        Err(_) => None,
                    },
                    Err(e) if req.repo_root.is_some() => return Err(e),
                    Err(_) => None,
                }
            } else {
                None
            };
        let has_local_base = match (detected_base.as_deref(), checked_repo.as_deref()) {
            (Some(b), Some(top)) => self.runner.has_treeish(top, b).await.unwrap_or(false),
            _ => false,
        };

        let loaded = build_patch_series_snapshot(BuildPatchSeriesInput {
            raw: req.mbox.as_bytes(),
            base_change_ref: &base_ref,
            active_change_ref: &active_ref,
            active_index,
            explicit_base_rev: req.base_rev,
            has_local_base,
            title_override: None,
            description_override: None,
            media: Vec::new(),
            input_truncated: false,
            cfg: &self.cfg,
        })?;
        if let Some(top) = checked_repo {
            let (old_source, new_source) = match (has_local_base, loaded.base_rev.clone()) {
                (true, Some(b)) => (
                    ContentSource::Treeish(b.clone()),
                    ContentSource::PatchedBase { base_rev: b },
                ),
                _ => {
                    let msg =
                        "context unavailable in patch bundle without local base_rev".to_string();
                    (
                        ContentSource::Unavailable(msg.clone()),
                        ContentSource::Unavailable(msg),
                    )
                }
            };
            lock_or_recover(&self.cache).insert(CachedSnapshot {
                repo_root: top,
                snapshot_hash: loaded.snapshot.rev.snapshot_hash.clone(),
                change_refs: BTreeSet::from([active_ref]),
                old_source,
                new_source,
                origin: DiffOrigin::Static,
                parsed: loaded.parsed,
            });
        }
        Ok(FormatPatchParseResp {
            schema_version: SCHEMA_VERSION,
            patches: loaded.patches,
            snapshot: loaded.snapshot,
        })
    }
}

fn validate_line_range(start: u32, end: u32, max_lines: u32, label: &str) -> Result<(), GitError> {
    if start == 0 {
        return Err(GitError::InvalidInput(format!(
            "{label} start line must be >= 1"
        )));
    }
    if end < start {
        return Err(GitError::InvalidInput(format!(
            "{label} end line ({end}) must be >= start line ({start})"
        )));
    }
    let count = end - start + 1;
    if count > max_lines {
        return Err(GitError::InvalidInput(format!(
            "{label} range ({count} lines) exceeds maximum of {max_lines} lines"
        )));
    }
    Ok(())
}

fn build_inline_blob_ref(
    rel_posix: &str,
    side: DiffSide,
    bytes: &[u8],
    include_payload: bool,
) -> BlobRef {
    let sha256 = sha256_hex(bytes);
    let (mime_type, safe_inline_image) = detect_mime(rel_posix, Some(bytes));
    BlobRef {
        schema_version: SCHEMA_VERSION,
        path: rel_posix.to_string(),
        side,
        blob_ref: Some(format!("blob:{sha256}")),
        sha256: Some(sha256),
        mime_type,
        size_bytes: bytes.len() as u64,
        safe_inline_image,
        is_binary: looks_binary(bytes) || safe_inline_image,
        oversized: false,
        data_base64: include_payload.then(|| BASE64.encode(bytes)),
    }
}

fn stream_file_sha256(path: &Path) -> Result<String, std::io::Error> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
