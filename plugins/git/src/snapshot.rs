//! Non-mutating local snapshot capture, listing, retention pruning, and
//! read-only sidecar fallback (`specs/diff-mode.md` §5.2).

use crate::config::GitConfig;
use crate::contract::{
    change_key_hash, DiffScope, GitError, RevisionMeta, PROVIDER_ID, SCHEMA_VERSION,
};
use crate::diff::sha256_hex;
use crate::exec::{GitRunOpts, GitRunner};
use crate::validate::{is_git_oid, now_epoch_ms, validate_snapshot_hash};
use impromptu_core::config::write_file_atomic_mode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const SNAPSHOT_REF_ROOT: &str = "refs/impromptu/snapshots";
const ADD_CHUNK_SIZE: usize = 128;
const MS_PER_DAY: i64 = 86_400_000;

#[derive(Debug, Clone)]
pub enum SnapshotStorage {
    GitRef {
        ref_name: String,
        commit_oid: String,
    },
    Sidecar {
        meta_path: PathBuf,
        patch_path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct StoredSnapshot {
    pub meta: RevisionMeta,
    pub storage: SnapshotStorage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SidecarSnapshotMeta {
    schema_version: u32,
    repo_id: String,
    change_ref: String,
    rev_id: String,
    ordinal: u32,
    snapshot_hash: String,
    base_rev: Option<String>,
    head_rev: Option<String>,
    scope: String,
    label: Option<String>,
    timestamp_ms: i64,
}

/// Source tree captured into a temporary `GIT_INDEX_FILE`.
pub enum CaptureSource<'a> {
    Live {
        scope: DiffScope,
        untracked: &'a [String],
    },
    Commit {
        head_oid: &'a str,
    },
}

/// Inputs for [`capture_snapshot`].
pub struct CaptureInput<'a> {
    pub repo_root: &'a Path,
    pub canonical_change_ref: &'a str,
    pub scope_label: &'a str,
    pub snapshot_hash: &'a str,
    pub base_rev: Option<&'a str>,
    pub head_rev: Option<&'a str>,
    pub label: Option<&'a str>,
    pub source: CaptureSource<'a>,
    pub raw_patch: &'a [u8],
    pub cfg: &'a GitConfig,
}

pub fn snapshot_ref_prefix(canonical_change_ref: &str) -> String {
    let key_hash = change_key_hash(canonical_change_ref);
    format!("{SNAPSHOT_REF_ROOT}/{PROVIDER_ID}/{key_hash}")
}

fn repo_id_for(common_dir: &Path) -> String {
    sha256_hex(common_dir.to_string_lossy().as_bytes())
}

pub fn sidecar_dir_for(state_dir: &Path, canonical_change_ref: &str, common_dir: &Path) -> PathBuf {
    let key_hash = change_key_hash(canonical_change_ref);
    let rid = repo_id_for(common_dir);
    state_dir
        .join("git")
        .join("snapshots")
        .join(PROVIDER_ID)
        .join(key_hash)
        .join(&rid[..16])
}

/// Lists all stored snapshots (Git refs and read-only sidecars) ordered by `ordinal`.
pub async fn list_snapshots(
    runner: &GitRunner,
    repo_root: &Path,
    canonical_change_ref: &str,
    cfg: &GitConfig,
) -> Result<Vec<StoredSnapshot>, GitError> {
    let mut by_ordinal: BTreeMap<u32, StoredSnapshot> = BTreeMap::new();

    if let Ok(common_dir) = runner.git_path(repo_root, &["--git-common-dir"]).await {
        let dir = sidecar_dir_for(
            &cfg.effective_state_dir(),
            canonical_change_ref,
            &common_dir,
        );
        let expected_rid = repo_id_for(&common_dir);
        for snap in list_sidecar_snapshots(&dir, &expected_rid) {
            by_ordinal.insert(snap.meta.ordinal, snap);
        }
    }

    let prefix = snapshot_ref_prefix(canonical_change_ref);
    let out = runner
        .run(
            repo_root,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(committerdate:unix)%00%(authorname)%00%(contents)%00%01",
                &prefix,
            ],
            GitRunOpts::read(),
        )
        .await?;
    if out.code == 0 && !out.stdout.is_empty() {
        let text = out.stdout_str();
        for record in text.split('\x01') {
            let trimmed = record.trim_start_matches('\n');
            if trimmed.is_empty() {
                continue;
            }
            if let Some(snap) = parse_ref_snapshot_record(trimmed, &prefix) {
                by_ordinal.insert(snap.meta.ordinal, snap);
            }
        }
    }

    Ok(by_ordinal.into_values().collect())
}

fn parse_ordinal_suffix(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('r')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&n| n > 0)
}

fn parse_ref_snapshot_record(record: &str, prefix: &str) -> Option<StoredSnapshot> {
    let mut parts = record.split('\0');
    let ref_name = parts.next()?.trim();
    let commit_oid = parts.next()?.trim();
    let unix_secs = parts.next()?.trim().parse::<i64>().ok();
    let author = parts.next()?.trim();
    let contents = parts.next().unwrap_or("");

    let suffix = ref_name.strip_prefix(prefix)?.strip_prefix('/')?;
    let ordinal = parse_ordinal_suffix(suffix)?;
    if !is_git_oid(commit_oid) {
        return None;
    }

    let mut trailers: BTreeMap<&str, &str> = BTreeMap::new();
    for line in contents.lines() {
        if let Some((k, v)) = line.split_once(": ") {
            if k.starts_with("Impromptu-") {
                trailers.insert(k.trim(), v.trim());
            }
        }
    }

    let snapshot_hash = match trailers
        .get("Impromptu-Snapshot-Hash")
        .filter(|s| !s.is_empty())
    {
        Some(s) => validate_snapshot_hash(s).ok()?.to_string(),
        None => format!("git:{commit_oid}"),
    };
    let base_rev = match trailers.get("Impromptu-Base-Rev").filter(|s| !s.is_empty()) {
        Some(s) if is_git_oid(s) => Some((*s).to_string()),
        Some(_) => return None,
        None => None,
    };
    let head_rev = match trailers.get("Impromptu-Head-Rev").filter(|s| !s.is_empty()) {
        Some(s) if is_git_oid(s) => Some((*s).to_string()),
        Some(_) => return None,
        None => None,
    };
    let scope = trailers
        .get("Impromptu-Scope")
        .filter(|s| !s.is_empty())
        .map(|s| (*s).to_string());
    let label = trailers
        .get("Impromptu-Label")
        .filter(|s| !s.is_empty())
        .map(|s| (*s).to_string());
    let timestamp_ms = trailers
        .get("Impromptu-Created-Ms")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| unix_secs.map(|s| s.saturating_mul(1_000)));

    let meta = RevisionMeta {
        rev_id: format!("r{ordinal}"),
        ordinal,
        snapshot_hash,
        base_rev: base_rev.clone(),
        parent_revs: base_rev.into_iter().collect(),
        author: (!author.is_empty()).then(|| author.to_string()),
        timestamp_ms,
        label,
        provider_meta: Some(json!({
            "storage": "git_ref",
            "ref": ref_name,
            "commit": commit_oid,
            "head_rev": head_rev,
            "scope": scope,
        })),
    };

    Some(StoredSnapshot {
        meta,
        storage: SnapshotStorage::GitRef {
            ref_name: ref_name.to_string(),
            commit_oid: commit_oid.to_string(),
        },
    })
}

fn list_sidecar_snapshots(dir: &Path, expected_repo_id: &str) -> Vec<StoredSnapshot> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let meta_path = entry.path();
        let Some(fname) = meta_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = fname.strip_suffix(".json") else {
            continue;
        };
        let Some(ordinal) = parse_ordinal_suffix(stem) else {
            continue;
        };
        let patch_path = dir.join(format!("{stem}.patch"));
        if !patch_path.is_file() {
            continue;
        }
        let Ok(raw) = fs::read(&meta_path) else {
            continue;
        };
        let Ok(rec) = serde_json::from_slice::<SidecarSnapshotMeta>(&raw) else {
            continue;
        };
        if rec.schema_version != SCHEMA_VERSION
            || rec.repo_id != expected_repo_id
            || rec.ordinal != ordinal
            || rec.rev_id != format!("r{ordinal}")
            || validate_snapshot_hash(&rec.snapshot_hash).is_err()
            || rec.base_rev.as_deref().is_some_and(|b| !is_git_oid(b))
            || rec.head_rev.as_deref().is_some_and(|h| !is_git_oid(h))
        {
            continue;
        }
        let meta = RevisionMeta {
            rev_id: rec.rev_id,
            ordinal: rec.ordinal,
            snapshot_hash: rec.snapshot_hash,
            base_rev: rec.base_rev.clone(),
            parent_revs: rec.base_rev.into_iter().collect(),
            author: None,
            timestamp_ms: Some(rec.timestamp_ms),
            label: rec.label,
            provider_meta: Some(json!({
                "storage": "sidecar",
                "head_rev": rec.head_rev,
                "scope": rec.scope,
            })),
        };
        out.push(StoredSnapshot {
            meta,
            storage: SnapshotStorage::Sidecar {
                meta_path,
                patch_path,
            },
        });
    }
    out
}

/// Captures an isolated snapshot (idempotent when `snapshot_hash` matches the
/// latest revision), falling back to `<state_dir>/git/snapshots/` on read-only repos.
pub async fn capture_snapshot(
    runner: &GitRunner,
    input: CaptureInput<'_>,
) -> Result<RevisionMeta, GitError> {
    let existing = list_snapshots(
        runner,
        input.repo_root,
        input.canonical_change_ref,
        input.cfg,
    )
    .await?;
    if let Some(latest) = existing.last() {
        if latest.meta.snapshot_hash == input.snapshot_hash {
            return Ok(latest.meta.clone());
        }
    }

    let next_ordinal = existing
        .last()
        .map_or(1, |s| s.meta.ordinal.saturating_add(1));
    let now_ms = now_epoch_ms();
    let git_dir = runner.git_path(input.repo_root, &["--git-dir"]).await?;
    let common_dir = runner
        .git_path(input.repo_root, &["--git-common-dir"])
        .await?;
    let objects_dir = runner
        .git_path(input.repo_root, &["--git-path", "objects"])
        .await?;
    let refs_dir = runner
        .git_path(input.repo_root, &["--git-path", "refs"])
        .await?;

    let force_sidecar = [&git_dir, &common_dir, &objects_dir, &refs_dir]
        .iter()
        .any(|d| is_path_readonly(d));

    let created = if force_sidecar {
        write_sidecar_snapshot(&input, &common_dir, next_ordinal, now_ms)?
    } else {
        match write_git_ref_snapshot(runner, &input, next_ordinal, now_ms).await {
            Ok(snap) => snap,
            Err(err) if is_readonly_git_error(&err) => {
                write_sidecar_snapshot(&input, &common_dir, next_ordinal, now_ms)?
            }
            Err(err) => return Err(err),
        }
    };

    let mut all = existing;
    all.push(created.clone());
    prune_snapshots(runner, input.repo_root, &all, input.cfg, now_ms).await;
    Ok(created.meta)
}

async fn write_git_ref_snapshot(
    runner: &GitRunner,
    input: &CaptureInput<'_>,
    ordinal: u32,
    now_ms: i64,
) -> Result<StoredSnapshot, GitError> {
    let tmp_dir = tempfile::tempdir()
        .map_err(|e| GitError::Io(format!("failed to create temp index dir: {e}")))?;
    let tmp_index = tmp_dir.path().join("index");
    let tmp_index_str = tmp_index.to_string_lossy().into_owned();

    let mut effective_base = input.base_rev.map(str::to_string);
    let real_index = runner
        .git_path(input.repo_root, &["--git-path", "index"])
        .await?;

    match &input.source {
        CaptureSource::Commit { head_oid } => {
            let mut opts = GitRunOpts::write();
            opts.extra_env
                .push(("GIT_INDEX_FILE", tmp_index_str.clone()));
            runner
                .run_ok(input.repo_root, &["read-tree", head_oid], opts)
                .await?;
        }
        CaptureSource::Live { scope, untracked } => {
            let real_index_meta = fs::metadata(&real_index).ok().filter(|m| m.is_file());
            let has_real_index = real_index_meta.is_some();
            let real_index_mtime = real_index_meta.and_then(|m| m.modified().ok());
            if has_real_index {
                fs::copy(&real_index, &tmp_index)
                    .map_err(|e| GitError::Io(format!("failed to copy index to temp file: {e}")))?;
                ensure_writable_file(&tmp_index);
                if let Some(mtime) = real_index_mtime {
                    restore_index_mtime(&tmp_index, mtime)?;
                }
            }
            if *scope == DiffScope::Unstaged {
                // Pin the staged index tree as base when it differs from HEAD's tree.
                let mut opts = GitRunOpts::write();
                opts.extra_env
                    .push(("GIT_INDEX_FILE", tmp_index_str.clone()));
                let idx_tree = runner
                    .run_ok(input.repo_root, &["write-tree"], opts)
                    .await?
                    .stdout_str()
                    .trim()
                    .to_string();
                let matches_head = match input.head_rev {
                    Some(h) => head_tree_equals(runner, input.repo_root, h, &idx_tree).await,
                    None => false,
                };
                if !matches_head && is_git_oid(&idx_tree) {
                    effective_base = Some(idx_tree);
                }
            }
            if matches!(scope, DiffScope::Worktree | DiffScope::Unstaged) {
                if has_real_index {
                    // Re-apply the real index mtime before `add -u` (in case
                    // `write-tree` rewrote the temp index for a dirty cache-tree)
                    // so Git's racy-git check still re-hashes same-second,
                    // same-size edits instead of trusting stale stat entries.
                    if let Some(mtime) = real_index_mtime {
                        restore_index_mtime(&tmp_index, mtime)?;
                    }
                    let mut opts = GitRunOpts::write();
                    opts.extra_env
                        .push(("GIT_INDEX_FILE", tmp_index_str.clone()));
                    runner.run_ok(input.repo_root, &["add", "-u"], opts).await?;
                }
                for chunk in untracked.chunks(ADD_CHUNK_SIZE) {
                    let mut args = Vec::with_capacity(chunk.len() + 2);
                    args.push("add");
                    args.push("--");
                    for p in chunk {
                        args.push(p.as_str());
                    }
                    let mut opts = GitRunOpts::write();
                    opts.extra_env
                        .push(("GIT_INDEX_FILE", tmp_index_str.clone()));
                    runner.run_ok(input.repo_root, &args, opts).await?;
                }
            }
        }
    }

    let mut wt_opts = GitRunOpts::write();
    wt_opts.extra_env.push(("GIT_INDEX_FILE", tmp_index_str));
    let tree_oid = runner
        .run_ok(input.repo_root, &["write-tree"], wt_opts)
        .await?
        .stdout_str()
        .trim()
        .to_string();
    if !is_git_oid(&tree_oid) {
        return Err(GitError::Exec(format!(
            "git write-tree returned invalid oid '{tree_oid}'"
        )));
    }

    let parent_commit = match effective_base.as_deref() {
        Some(b) => runner.try_resolve_commit(input.repo_root, b).await?,
        None => None,
    };

    let msg = format_snapshot_message(ordinal, input, effective_base.as_deref(), now_ms);
    let mut ct_args = vec!["commit-tree", "--no-gpg-sign", tree_oid.as_str()];
    if let Some(ref p) = parent_commit {
        ct_args.push("-p");
        ct_args.push(p.as_str());
    }
    let git_date = format!("{} +0000", now_ms.div_euclid(1_000));
    let mut ct_opts = GitRunOpts::write();
    ct_opts.stdin = Some(msg.as_bytes());
    ct_opts.extra_env = vec![
        ("GIT_AUTHOR_NAME", "Impromptu".to_string()),
        ("GIT_AUTHOR_EMAIL", "impromptu@localhost".to_string()),
        ("GIT_COMMITTER_NAME", "Impromptu".to_string()),
        ("GIT_COMMITTER_EMAIL", "impromptu@localhost".to_string()),
        ("GIT_AUTHOR_DATE", git_date.clone()),
        ("GIT_COMMITTER_DATE", git_date),
    ];
    let commit_oid = runner
        .run_ok(input.repo_root, &ct_args, ct_opts)
        .await?
        .stdout_str()
        .trim()
        .to_string();
    if !is_git_oid(&commit_oid) {
        return Err(GitError::Exec(format!(
            "git commit-tree returned invalid oid '{commit_oid}'"
        )));
    }

    let ref_name = format!(
        "{}/r{ordinal}",
        snapshot_ref_prefix(input.canonical_change_ref)
    );
    let zero = runner.zero_oid(input.repo_root).await?;
    runner
        .run_ok(
            input.repo_root,
            &["update-ref", &ref_name, &commit_oid, zero],
            GitRunOpts::write(),
        )
        .await?;

    let meta = RevisionMeta {
        rev_id: format!("r{ordinal}"),
        ordinal,
        snapshot_hash: input.snapshot_hash.to_string(),
        base_rev: effective_base.clone(),
        parent_revs: effective_base.into_iter().collect(),
        author: Some("Impromptu".to_string()),
        timestamp_ms: Some(now_ms),
        label: input.label.filter(|s| !s.is_empty()).map(str::to_string),
        provider_meta: Some(json!({
            "storage": "git_ref",
            "ref": ref_name,
            "commit": commit_oid,
            "head_rev": input.head_rev,
            "scope": input.scope_label,
        })),
    };
    Ok(StoredSnapshot {
        meta,
        storage: SnapshotStorage::GitRef {
            ref_name,
            commit_oid,
        },
    })
}

async fn head_tree_equals(runner: &GitRunner, repo: &Path, head: &str, tree_oid: &str) -> bool {
    let spec = format!("{head}^{{tree}}");
    runner
        .run(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &spec,
            ],
            GitRunOpts::read(),
        )
        .await
        .is_ok_and(|o| o.code == 0 && o.stdout_str().trim() == tree_oid)
}

fn format_snapshot_message(
    ordinal: u32,
    input: &CaptureInput<'_>,
    base_rev: Option<&str>,
    now_ms: i64,
) -> String {
    let mut msg = format!(
        "impromptu snapshot r{ordinal}\n\n\
         Impromptu-Change-Ref: {}\n\
         Impromptu-Scope: {}\n\
         Impromptu-Snapshot-Hash: {}\n\
         Impromptu-Created-Ms: {now_ms}\n",
        input.canonical_change_ref, input.scope_label, input.snapshot_hash
    );
    if let Some(b) = base_rev.filter(|s| !s.is_empty()) {
        msg.push_str(&format!("Impromptu-Base-Rev: {b}\n"));
    }
    if let Some(h) = input.head_rev.filter(|s| !s.is_empty()) {
        msg.push_str(&format!("Impromptu-Head-Rev: {h}\n"));
    }
    if let Some(l) = input.label.filter(|s| !s.is_empty()) {
        msg.push_str(&format!("Impromptu-Label: {l}\n"));
    }
    msg
}

fn write_sidecar_snapshot(
    input: &CaptureInput<'_>,
    common_dir: &Path,
    ordinal: u32,
    now_ms: i64,
) -> Result<StoredSnapshot, GitError> {
    let dir = sidecar_dir_for(
        &input.cfg.effective_state_dir(),
        input.canonical_change_ref,
        common_dir,
    );
    let rev_id = format!("r{ordinal}");
    let patch_path = dir.join(format!("{rev_id}.patch"));
    let meta_path = dir.join(format!("{rev_id}.json"));
    let label = input.label.filter(|s| !s.is_empty()).map(str::to_string);
    let rec = SidecarSnapshotMeta {
        schema_version: SCHEMA_VERSION,
        repo_id: repo_id_for(common_dir),
        change_ref: input.canonical_change_ref.to_string(),
        rev_id: rev_id.clone(),
        ordinal,
        snapshot_hash: input.snapshot_hash.to_string(),
        base_rev: input.base_rev.map(str::to_string),
        head_rev: input.head_rev.map(str::to_string),
        scope: input.scope_label.to_string(),
        label: label.clone(),
        timestamp_ms: now_ms,
    };
    let meta_bytes = serde_json::to_vec_pretty(&rec)
        .map_err(|e| GitError::Io(format!("failed to serialize sidecar snapshot: {e}")))?;

    write_file_atomic_mode(&patch_path, input.raw_patch, true).map_err(GitError::Io)?;
    write_file_atomic_mode(&meta_path, &meta_bytes, true).map_err(GitError::Io)?;

    let meta = RevisionMeta {
        rev_id,
        ordinal,
        snapshot_hash: input.snapshot_hash.to_string(),
        base_rev: rec.base_rev.clone(),
        parent_revs: rec.base_rev.into_iter().collect(),
        author: None,
        timestamp_ms: Some(now_ms),
        label,
        provider_meta: Some(json!({
            "storage": "sidecar",
            "head_rev": input.head_rev,
            "scope": input.scope_label,
        })),
    };
    Ok(StoredSnapshot {
        meta,
        storage: SnapshotStorage::Sidecar {
            meta_path,
            patch_path,
        },
    })
}

async fn prune_snapshots(
    runner: &GitRunner,
    repo_root: &Path,
    ordered: &[StoredSnapshot],
    cfg: &GitConfig,
    now_ms: i64,
) {
    if ordered.len() <= 1 {
        return;
    }
    let keep_max = cfg.snapshots.max_snapshots_per_change.max(1);
    let cutoff_ms = (cfg.snapshots.retention_days > 0).then(|| {
        now_ms.saturating_sub(i64::from(cfg.snapshots.retention_days).saturating_mul(MS_PER_DAY))
    });

    let last_idx = ordered.len() - 1;
    let mut survivors: Vec<usize> = Vec::with_capacity(ordered.len());
    let mut to_delete: Vec<usize> = Vec::new();

    for (idx, snap) in ordered.iter().enumerate() {
        if idx == last_idx {
            survivors.push(idx);
            continue;
        }
        let expired =
            cutoff_ms.is_some_and(|cut| snap.meta.timestamp_ms.is_some_and(|ts| ts < cut));
        if expired {
            to_delete.push(idx);
        } else {
            survivors.push(idx);
        }
    }
    if survivors.len() > keep_max {
        let excess = survivors.len() - keep_max;
        to_delete.extend_from_slice(&survivors[..excess]);
    }

    for idx in to_delete {
        match &ordered[idx].storage {
            SnapshotStorage::GitRef {
                ref_name,
                commit_oid,
            } => {
                let _ = runner
                    .run(
                        repo_root,
                        &["update-ref", "-d", ref_name, commit_oid],
                        GitRunOpts::write(),
                    )
                    .await;
            }
            SnapshotStorage::Sidecar {
                meta_path,
                patch_path,
            } => {
                let _ = fs::remove_file(meta_path);
                let _ = fs::remove_file(patch_path);
            }
        }
    }
}

fn is_path_readonly(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.permissions().readonly()
}

fn ensure_writable_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn restore_index_mtime(path: &Path, mtime: SystemTime) -> Result<(), GitError> {
    let file = fs::File::options()
        .write(true)
        .open(path)
        .map_err(|e| GitError::Io(format!("failed to open temp index for mtime sync: {e}")))?;
    file.set_modified(mtime)
        .map_err(|e| GitError::Io(format!("failed to preserve temp index mtime: {e}")))
}

fn is_readonly_git_error(err: &GitError) -> bool {
    let GitError::Exec(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    if lower.contains("reference already exists") || lower.contains("but expected") {
        return false;
    }
    [
        "permission denied",
        "read-only file system",
        "insufficient permission",
        "operation not permitted",
        "unable to create temporary file",
        "unable to create directory",
        "unable to write loose object",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}
