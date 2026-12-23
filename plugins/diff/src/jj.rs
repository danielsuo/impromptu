//! Built-in read-only `jj:` `DiffProvider` adapter (`specs/diff-mode.md` §§3, 4.2, 4.4, 11)
//! using PGID-supervised, env-scrubbed `jj` subprocesses with strict option/revset hardening.

use crate::patch::{parse_unified_diff_with_meta, ParseLimits, ParsedChange, UnifiedDiffMeta};
use crate::refs::{validate_jj_locator, validate_rel_path, ChangeRef, ChangeScheme};
use crate::types::{
    ChangeState, ContextLine, ContextLines, DiffProviderCaps, DiffProviderDescribe, DiffSide,
    InterdiffKind, InterdiffMeta, DIFF_SCHEMA_VERSION, MAX_CONTEXT_LINES,
};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const JJ_LOG_TEMPLATE: &str = concat!(
    "change_id ++ \"\\t\" ++ commit_id ++ \"\\t\" ++ ",
    "parents.map(|p| p.commit_id()).join(\",\") ++ \"\\t\" ++ ",
    "author.email() ++ \"\\t\" ++ ",
    "committer.timestamp().format(\"%s\") ++ \"\\t\" ++ ",
    "empty ++ \"\\t\" ++ conflict ++ \"\\t\" ++ immutable ++ \"\\t\" ++ ",
    "description.first_line() ++ \"\\n\""
);

#[derive(Debug, Clone)]
pub struct JjAdapter {
    pub jj_bin: PathBuf,
    pub timeout: Duration,
    pub limits: ParseLimits,
}

impl Default for JjAdapter {
    fn default() -> Self {
        Self {
            jj_bin: PathBuf::from("jj"),
            timeout: Duration::from_millis(crate::types::DEFAULT_COMMAND_TIMEOUT_MS),
            limits: ParseLimits::default(),
        }
    }
}

pub fn jj_provider_caps() -> DiffProviderCaps {
    DiffProviderCaps {
        context: true,
        interdiff: true,
        ignore_whitespace: true,
        ..Default::default()
    }
}

pub fn jj_provider_describe() -> DiffProviderDescribe {
    DiffProviderDescribe {
        id: "jj".into(),
        schemes: vec!["jj".into()],
        display_name: "Jujutsu (read-only)".into(),
        schema_version: DIFF_SCHEMA_VERSION,
        caps: jj_provider_caps(),
    }
}

#[derive(Debug, Clone)]
struct JjCommitMeta {
    change_id: String,
    commit_id: String,
    parents: Vec<String>,
    author: Option<String>,
    timestamp_ms: Option<i64>,
    empty: bool,
    immutable: bool,
    first_line: String,
    description: String,
}

impl JjAdapter {
    pub fn new(jj_bin: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            jj_bin: jj_bin.into(),
            timeout: timeout.max(Duration::from_millis(100)),
            limits: ParseLimits::default(),
        }
    }

    async fn run_jj(&self, repo_root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        validate_repo_dir(repo_root)?;
        let mut cmd = Command::new(&self.jj_bin);
        scrub_std_child_env(&mut cmd, &[]);
        cmd.args(["--no-pager", "--color=never", "--ignore-working-copy"])
            .args(args)
            .current_dir(repo_root)
            .env("LC_ALL", "C");
        match run_command_pgid(cmd, None, self.timeout, None).await {
            Ok(CommandRunOutcome::Exited { code: 0, stdout, .. }) => Ok(stdout),
            Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => {
                let err = String::from_utf8_lossy(&stderr).trim().to_string();
                let detail = if !err.is_empty() {
                    err
                } else {
                    String::from_utf8_lossy(&stdout).trim().to_string()
                };
                Err(format!("jj exited with status {code}: {detail}"))
            }
            Ok(CommandRunOutcome::TimedOut) => {
                Err(format!("jj timed out after {}ms", self.timeout.as_millis()))
            }
            Ok(CommandRunOutcome::Cancelled) => Err("jj command cancelled".into()),
            Err(e) => Err(format!("failed to spawn jj '{}': {e}", self.jj_bin.display())),
        }
    }

    async fn inspect_rev(&self, repo_root: &Path, rev: &str) -> Result<JjCommitMeta, String> {
        validate_jj_locator(rev)?;
        let out = self
            .run_jj(repo_root, &["log", "--no-graph", "--limit=1", "-r", rev, "-T", JJ_LOG_TEMPLATE])
            .await?;
        let text =
            std::str::from_utf8(&out).map_err(|e| format!("jj log output is not UTF-8: {e}"))?;
        let line = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| format!("jj revision '{rev}' resolved to no commits"))?;
        let cols: Vec<&str> = line.splitn(9, '\t').collect();
        if cols.len() < 9 {
            return Err(format!("unexpected jj log format for '{rev}'"));
        }
        let change_id = cols[0].trim().to_string();
        let commit_id = cols[1].trim().to_string();
        if commit_id.is_empty() || commit_id.starts_with('-') {
            return Err(format!("invalid commit_id returned by jj for '{rev}'"));
        }
        let parents: Vec<String> = cols[2]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let author = (!cols[3].trim().is_empty()).then(|| cols[3].trim().to_string());
        let timestamp_ms = cols[4].trim().parse::<i64>().ok().map(|s| s.saturating_mul(1000));
        let empty = cols[5].trim() == "true";
        let _conflict = cols[6].trim() == "true";
        let immutable = cols[7].trim() == "true";
        let first_line = cols[8].trim().to_string();

        let desc_out = self
            .run_jj(
                repo_root,
                &["log", "--no-graph", "--limit=1", "-r", &commit_id, "-T", "description"],
            )
            .await
            .unwrap_or_default();
        let description = String::from_utf8_lossy(&desc_out).trim().to_string();

        Ok(JjCommitMeta {
            change_id,
            commit_id,
            parents,
            author,
            timestamp_ms,
            empty,
            immutable,
            first_line,
            description,
        })
    }

    /// Resolves a `jj:<change_or_range>` reference (plus optional `rev` and `base` interdiff)
    /// without mutating the working copy (`--ignore-working-copy`).
    pub async fn resolve(
        &self,
        repo_root: &Path,
        change_ref: &ChangeRef,
        rev_override: Option<&str>,
        base_override: Option<&str>,
    ) -> Result<ParsedChange, String> {
        if change_ref.scheme != ChangeScheme::Jj {
            return Err(format!("jj adapter cannot resolve '{}'", change_ref.as_str()));
        }
        validate_repo_dir(repo_root)?;
        let _root_check = self.run_jj(repo_root, &["root"]).await?;

        if let Some(from_rev) = base_override.map(str::trim).filter(|s| !s.is_empty()) {
            let to_rev = rev_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&change_ref.locator);
            return self.interdiff(repo_root, change_ref, from_rev, to_rev).await;
        }

        let target = rev_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&change_ref.locator);
        validate_jj_locator(target)?;

        if let Some((from_atom, to_atom)) = target.split_once("::") {
            let from_meta = self.inspect_rev(repo_root, from_atom).await?;
            let to_meta = self.inspect_rev(repo_root, to_atom).await?;
            let from_base =
                from_meta.parents.first().cloned().unwrap_or_else(|| from_meta.commit_id.clone());
            let raw_diff = self
                .run_jj(
                    repo_root,
                    &["diff", "--git", "--context=3", "--from", &from_base, "--to", &to_meta.commit_id],
                )
                .await?;
            let title = if !to_meta.first_line.is_empty() {
                to_meta.first_line.clone()
            } else {
                format!("jj range {target}")
            };
            let state = if to_meta.immutable { ChangeState::Landed } else { ChangeState::Draft };
            let (snap, file_diffs) = parse_unified_diff_with_meta(
                UnifiedDiffMeta {
                    change_ref,
                    provider: "jj",
                    title: &title,
                    description: &to_meta.description,
                    state,
                    mutable: false,
                    rev_id: &to_meta.commit_id,
                    ordinal: 1,
                    base_rev: Some(from_base),
                    parent_revs: to_meta.parents,
                    author: to_meta.author,
                    timestamp_ms: to_meta.timestamp_ms,
                    caps: jj_provider_caps(),
                },
                &raw_diff,
                self.limits,
            )?;
            return Ok(ParsedChange { snapshot: snap, file_diffs, series: Vec::new() });
        }

        let meta = self.inspect_rev(repo_root, target).await?;
        let raw_diff = if meta.empty {
            Vec::new()
        } else {
            self.run_jj(repo_root, &["diff", "--git", "--context=3", "-r", &meta.commit_id]).await?
        };
        let title = if !meta.first_line.is_empty() {
            meta.first_line.clone()
        } else if !meta.change_id.is_empty() {
            format!("Change {}", &meta.change_id[..meta.change_id.len().min(12)])
        } else {
            format!("jj:{target}")
        };
        let state = if meta.immutable { ChangeState::Landed } else { ChangeState::Draft };
        let base_rev = meta.parents.first().cloned();
        let (snap, file_diffs) = parse_unified_diff_with_meta(
            UnifiedDiffMeta {
                change_ref,
                provider: "jj",
                title: &title,
                description: &meta.description,
                state,
                mutable: false,
                rev_id: &meta.commit_id,
                ordinal: 1,
                base_rev,
                parent_revs: meta.parents,
                author: meta.author,
                timestamp_ms: meta.timestamp_ms,
                caps: jj_provider_caps(),
            },
            &raw_diff,
            self.limits,
        )?;
        Ok(ParsedChange { snapshot: snap, file_diffs, series: Vec::new() })
    }

    /// Computes a read-only revision interdiff, reporting `InterdiffKind::Exact` when parent bases
    /// match and `InterdiffKind::Rebased3Way` (via `jj interdiff`) or `FallbackRaw` when bases moved.
    pub async fn interdiff(
        &self,
        repo_root: &Path,
        change_ref: &ChangeRef,
        from_rev: &str,
        to_rev: &str,
    ) -> Result<ParsedChange, String> {
        validate_jj_locator(from_rev)?;
        validate_jj_locator(to_rev)?;
        let from_meta = self.inspect_rev(repo_root, from_rev).await?;
        let to_meta = self.inspect_rev(repo_root, to_rev).await?;
        let base_moved = from_meta.parents != to_meta.parents;

        let (raw_diff, kind) = if !base_moved {
            let out = self
                .run_jj(
                    repo_root,
                    &[
                        "diff",
                        "--git",
                        "--context=3",
                        "--from",
                        &from_meta.commit_id,
                        "--to",
                        &to_meta.commit_id,
                    ],
                )
                .await?;
            (out, InterdiffKind::Exact)
        } else {
            match self
                .run_jj(
                    repo_root,
                    &[
                        "interdiff",
                        "--git",
                        "--context=3",
                        "--from",
                        &from_meta.commit_id,
                        "--to",
                        &to_meta.commit_id,
                    ],
                )
                .await
            {
                Ok(out) => (out, InterdiffKind::Rebased3Way),
                Err(_) => {
                    let out = self
                        .run_jj(
                            repo_root,
                            &[
                                "diff",
                                "--git",
                                "--context=3",
                                "--from",
                                &from_meta.commit_id,
                                "--to",
                                &to_meta.commit_id,
                            ],
                        )
                        .await?;
                    (out, InterdiffKind::FallbackRaw)
                }
            }
        };

        let title = if !to_meta.first_line.is_empty() {
            to_meta.first_line.clone()
        } else {
            format!("Interdiff {from_rev} -> {to_rev}")
        };
        let state = if to_meta.immutable { ChangeState::Landed } else { ChangeState::Draft };
        let (mut snap, file_diffs): (_, BTreeMap<_, _>) = parse_unified_diff_with_meta(
            UnifiedDiffMeta {
                change_ref,
                provider: "jj",
                title: &title,
                description: &to_meta.description,
                state,
                mutable: false,
                rev_id: &to_meta.commit_id,
                ordinal: 2,
                base_rev: to_meta.parents.first().cloned(),
                parent_revs: to_meta.parents,
                author: to_meta.author,
                timestamp_ms: to_meta.timestamp_ms,
                caps: jj_provider_caps(),
            },
            &raw_diff,
            self.limits,
        )?;
        snap.interdiff = Some(InterdiffMeta {
            from_rev: from_meta.commit_id,
            to_rev: to_meta.commit_id,
            kind,
            base_moved,
            from_base_rev: None,
            to_base_rev: None,
            from_snapshot_hash: None,
            to_snapshot_hash: Some(snap.rev.snapshot_hash.clone()),
            note: None,
            range_diff: None,
        });
        Ok(ParsedChange { snapshot: snap, file_diffs, series: Vec::new() })
    }

    /// Reads bounded file context lines `(start, end)` at `rev` using
    /// `jj file show -r <rev> -- <path>`.
    pub async fn context(
        &self,
        repo_root: &Path,
        change_ref: &ChangeRef,
        snapshot_hash: &str,
        rev: &str,
        path: &str,
        span: (DiffSide, u32, u32),
    ) -> Result<ContextLines, String> {
        let (side, start, end) = span;
        validate_jj_locator(rev)?;
        let clean_path = validate_rel_path(path)?;
        if start == 0 || end < start || end.saturating_sub(start) >= MAX_CONTEXT_LINES {
            return Err(format!("invalid context line span {start}..={end}"));
        }
        let target_rev = match side {
            DiffSide::New => rev.to_string(),
            DiffSide::Old => {
                let meta = self.inspect_rev(repo_root, rev).await?;
                meta.parents
                    .into_iter()
                    .next()
                    .ok_or_else(|| format!("jj revision '{rev}' has no parent for old context"))?
            }
        };
        let bytes =
            self.run_jj(repo_root, &["file", "show", "-r", &target_rev, "--", &clean_path]).await?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| format!("file '{clean_path}' at '{target_rev}' is binary"))?;
        let all: Vec<&str> = text.lines().collect();
        let s_idx = (start as usize).saturating_sub(1).min(all.len());
        let e_idx = (end as usize).min(all.len());
        let mut lines = Vec::with_capacity(e_idx.saturating_sub(s_idx));
        for (offset, raw) in all[s_idx..e_idx].iter().enumerate() {
            let (t, truncated, full_bytes) = crate::refs::cap_diff_line(raw);
            lines.push(ContextLine { line: start + offset as u32, text: t, truncated, full_bytes });
        }
        Ok(ContextLines {
            schema_version: DIFF_SCHEMA_VERSION,
            change_ref: change_ref.as_str().to_string(),
            snapshot_hash: snapshot_hash.to_string(),
            path: clean_path,
            side,
            start,
            end,
            total_lines: all.len() as u32,
            lines,
            has_more: e_idx < all.len(),
        })
    }
}

fn validate_repo_dir(repo_root: &Path) -> Result<(), String> {
    let raw = repo_root.to_string_lossy();
    if raw.is_empty() || raw.starts_with('-') || raw.chars().any(char::is_control) {
        return Err(format!("invalid repo_root '{}'", repo_root.display()));
    }
    if !repo_root.is_dir() {
        return Err(format!("repo_root '{}' does not exist or is not a directory", repo_root.display()));
    }
    Ok(())
}
