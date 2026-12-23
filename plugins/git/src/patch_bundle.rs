//! `git format-patch` mbox series parser and confined `PatchBundle` directory
//! loader (`specs/diff-mode.md` §5.1, `specs/flywheel-publish.md` §5).

use crate::config::GitConfig;
use crate::contract::{
    change_key_for, ChangeSnapshot, ChangeStack, ChangeStackEntry, ChangeState, DiffProviderCaps,
    GitError, MediaReceiptRef, ParsedFormatPatch, RevisionMeta, PROVIDER_ID, SCHEMA_VERSION,
};
use crate::diff::{detect_mime, parse_unified_diff, sha256_hex, ParseOptions, ParsedDiff};
use crate::validate::{ensure_confined_path, is_git_oid, validate_rel_path, validate_rev_spec};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;

const MAX_MEDIA_ENTRIES: usize = 64;
const MAX_MEDIA_HASH_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MANIFEST_JSON_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RawFormatPatch {
    pub index: u32,
    pub commit: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub subject: String,
    pub body: String,
    pub base_commit: Option<String>,
    pub diff_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct PatchBundleManifest {
    base_rev: Option<String>,
    title: Option<String>,
    summary: Option<String>,
}

/// Loaded immutable patch snapshot plus its parsed file diffs and optional `base_rev`.
#[derive(Debug, Clone)]
pub struct LoadedPatchSnapshot {
    pub snapshot: ChangeSnapshot,
    pub parsed: ParsedDiff,
    pub patches: Vec<ParsedFormatPatch>,
    pub base_rev: Option<String>,
}

/// Splits a `git format-patch` mbox stream (or single plain unified diff) into
/// ordered [`RawFormatPatch`] entries.
pub fn split_format_patch_series(raw: &[u8]) -> Result<Vec<RawFormatPatch>, GitError> {
    if raw.is_empty() {
        return Err(GitError::InvalidInput("patch input is empty".into()));
    }
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let end = raw[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(raw.len(), |off| pos + off + 1);
        let line = &raw[pos..end];
        if is_mbox_from_line(line) {
            starts.push(pos);
        }
        pos = end;
    }

    if starts.is_empty() {
        chunks.push(raw);
    } else {
        for (i, &s) in starts.iter().enumerate() {
            let e = starts.get(i + 1).copied().unwrap_or(raw.len());
            chunks.push(&raw[s..e]);
        }
    }

    let mut out = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.into_iter().enumerate() {
        out.push(parse_single_format_patch((idx + 1) as u32, chunk));
    }
    Ok(out)
}

fn is_mbox_from_line(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"From ") else {
        return false;
    };
    let text = String::from_utf8_lossy(rest);
    let mut parts = text.split_ascii_whitespace();
    let Some(oid) = parts.next() else {
        return false;
    };
    is_git_oid(oid) && text.contains("Mon Sep 17 00:00:00 2001")
}

fn parse_single_format_patch(index: u32, chunk: &[u8]) -> RawFormatPatch {
    let mut commit = None;
    let mut author = None;
    let mut date = None;
    let mut subject_lines: Vec<String> = Vec::new();
    let mut body_lines: Vec<String> = Vec::new();
    let mut base_commit = None;

    let mut in_headers = is_mbox_from_line(chunk.split(|&b| b == b'\n').next().unwrap_or(&[]));
    let mut in_subject = false;
    let mut in_body = false;
    let mut diff_start: Option<usize> = None;

    let mut pos = 0;
    while pos < chunk.len() {
        let nl = chunk[pos..].iter().position(|&b| b == b'\n');
        let line_end = nl.map_or(chunk.len(), |off| pos + off);
        let next_pos = nl.map_or(chunk.len(), |off| pos + off + 1);
        let raw_line = &chunk[pos..line_end];
        let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);

        if diff_start.is_none() && raw_line.starts_with(b"diff --git ") {
            diff_start = Some(pos);
            in_headers = false;
            in_body = false;
        }

        if diff_start.is_some() {
            if let Some(rest) = raw_line.strip_prefix(b"base-commit: ") {
                let cand = String::from_utf8_lossy(rest).trim().to_string();
                if is_git_oid(&cand) {
                    base_commit = Some(cand);
                }
            }
            pos = next_pos;
            continue;
        }

        let text = String::from_utf8_lossy(raw_line);
        if in_headers {
            if pos == 0 && is_mbox_from_line(raw_line) {
                commit = text.split_ascii_whitespace().nth(1).map(str::to_string);
            } else if text.is_empty() {
                in_headers = false;
                in_subject = false;
                in_body = true;
            } else if in_subject && (text.starts_with(' ') || text.starts_with('\t')) {
                subject_lines.push(text.trim().to_string());
            } else if let Some(v) = text.strip_prefix("From: ") {
                in_subject = false;
                author = Some(v.trim().to_string());
            } else if let Some(v) = text.strip_prefix("Date: ") {
                in_subject = false;
                date = Some(v.trim().to_string());
            } else if let Some(v) = text.strip_prefix("Subject: ") {
                in_subject = true;
                subject_lines.push(v.trim().to_string());
            } else {
                in_subject = false;
            }
        } else if in_body {
            if text == "---" {
                in_body = false;
            } else {
                body_lines.push(text.into_owned());
            }
        } else if let Some(rest) = text.strip_prefix("base-commit: ") {
            let cand = rest.trim();
            if is_git_oid(cand) {
                base_commit = Some(cand.to_string());
            }
        }
        pos = next_pos;
    }

    let raw_subject = subject_lines.join(" ");
    let subject = strip_patch_prefix(&raw_subject);
    let subject = if subject.is_empty() {
        format!("Patch {index}")
    } else {
        subject
    };
    let body = body_lines.join("\n").trim().to_string();
    let diff_bytes = diff_start.map(|s| chunk[s..].to_vec()).unwrap_or_default();

    RawFormatPatch {
        index,
        commit,
        author,
        date,
        subject,
        body,
        base_commit,
        diff_bytes,
    }
}

fn strip_patch_prefix(subject: &str) -> String {
    let trimmed = subject.trim();
    if let Some(rest) = trimmed.strip_prefix("[PATCH") {
        if let Some((_, after)) = rest.split_once(']') {
            return after.trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Parameters for building a [`LoadedPatchSnapshot`] from raw mbox/diff bytes.
pub struct BuildPatchSeriesInput<'a> {
    pub raw: &'a [u8],
    pub base_change_ref: &'a str,
    pub active_change_ref: &'a str,
    pub active_index: Option<usize>,
    pub explicit_base_rev: Option<String>,
    pub has_local_base: bool,
    pub title_override: Option<String>,
    pub description_override: Option<String>,
    pub media: Vec<MediaReceiptRef>,
    pub input_truncated: bool,
    pub cfg: &'a GitConfig,
}

pub fn build_patch_series_snapshot(
    input: BuildPatchSeriesInput<'_>,
) -> Result<LoadedPatchSnapshot, GitError> {
    let raw_patches = split_format_patch_series(input.raw)?;
    let selected_idx = match input.active_index {
        Some(one_based) => {
            if one_based == 0 || one_based > raw_patches.len() {
                return Err(GitError::NotFound(format!(
                    "patch index {one_based} out of range (1..={})",
                    raw_patches.len()
                )));
            }
            one_based - 1
        }
        None => 0,
    };

    let series_base = input
        .explicit_base_rev
        .or_else(|| raw_patches.iter().find_map(|p| p.base_commit.clone()));
    if let Some(ref b) = series_base {
        validate_rev_spec("base_rev", b)?;
    }

    let plugin_roots = input.cfg.plugin_root_refs();
    let empty_conflicts = BTreeSet::new();
    let mut parsed_summaries = Vec::with_capacity(raw_patches.len());
    let mut active_parsed: Option<ParsedDiff> = None;

    for (i, rp) in raw_patches.iter().enumerate() {
        let is_active = i == selected_idx;
        let opts = ParseOptions {
            max_files: input.cfg.max_manifest_files,
            max_bytes: input.cfg.max_patch_bytes,
            include_lines: is_active,
            plugin_roots: &plugin_roots,
            input_truncated: is_active && input.input_truncated,
            total_files_hint: None,
            base_rev: series_base.as_deref(),
            conflicted_paths: &empty_conflicts,
        };
        let pd = parse_unified_diff(&rp.diff_bytes, &opts);
        parsed_summaries.push(ParsedFormatPatch {
            index: rp.index,
            commit: rp.commit.clone(),
            author: rp.author.clone(),
            date: rp.date.clone(),
            subject: rp.subject.clone(),
            body: rp.body.clone(),
            base_commit: rp.base_commit.clone(),
            files: pd.files.iter().map(|f| f.meta.clone()).collect(),
        });
        if is_active {
            active_parsed = Some(pd);
        }
    }

    let active_raw = &raw_patches[selected_idx];
    let parsed = active_parsed.expect("selected_idx verified in bounds");
    let stack = (raw_patches.len() > 1).then(|| {
        let entries = raw_patches
            .iter()
            .map(|rp| ChangeStackEntry {
                change_ref: format!("{}#{}", input.base_change_ref, rp.index),
                title: rp.subject.clone(),
                rev_id: rp
                    .commit
                    .clone()
                    .unwrap_or_else(|| format!("p{}", rp.index)),
                ordinal: rp.index,
                state: ChangeState::Pending,
                label: Some(format!("{}/{}", rp.index, raw_patches.len())),
                base_rev: if rp.index == 1 {
                    series_base.clone()
                } else {
                    raw_patches
                        .get((rp.index - 2) as usize)
                        .and_then(|prev| prev.commit.clone())
                },
                external_url: None,
                relation: None,
                added: 0,
                deleted: 0,
            })
            .collect();
        ChangeStack {
            entries,
            active_idx: selected_idx,
            cumulative: false,
            cumulative_ref: None,
        }
    });

    let rev_id = active_raw
        .commit
        .clone()
        .unwrap_or_else(|| format!("p{}", active_raw.index));
    let rev = RevisionMeta {
        rev_id,
        ordinal: active_raw.index,
        snapshot_hash: parsed.snapshot_hash.clone(),
        base_rev: series_base.clone(),
        parent_revs: series_base.iter().cloned().collect(),
        author: active_raw.author.clone(),
        timestamp_ms: None,
        label: Some(active_raw.subject.clone()),
        provider_meta: None,
    };

    let snapshot = ChangeSnapshot {
        schema_version: SCHEMA_VERSION,
        change_ref: input.active_change_ref.to_string(),
        change_key: change_key_for(PROVIDER_ID, input.active_change_ref),
        provider: PROVIDER_ID.to_string(),
        title: input
            .title_override
            .unwrap_or_else(|| active_raw.subject.clone()),
        description: input
            .description_override
            .unwrap_or_else(|| active_raw.body.clone()),
        state: ChangeState::Pending,
        mutable: false,
        rev: rev.clone(),
        revisions: vec![rev],
        interdiff: None,
        stack,
        stats: parsed.stats,
        files: parsed.files.iter().map(|f| f.meta.clone()).collect(),
        media: input.media,
        caps: DiffProviderCaps::for_patch_bundle(input.has_local_base),
        external_url: None,
        truncated: parsed.truncated.clone(),
    };

    Ok(LoadedPatchSnapshot {
        snapshot,
        parsed,
        patches: parsed_summaries,
        base_rev: series_base,
    })
}

/// Raw files read from a confined `git:patch:<rel_path>` file or `PatchBundle` directory.
pub struct DiskPatchInput {
    pub raw: Vec<u8>,
    pub truncated: bool,
    pub base_rev: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub media: Vec<MediaReceiptRef>,
}

pub fn read_confined_patch_input(
    repo_root: &Path,
    rel_path: &Path,
    rel_display: &str,
    cfg: &GitConfig,
) -> Result<DiskPatchInput, GitError> {
    let target = ensure_confined_path(repo_root, rel_path, true)?;
    let meta = fs::metadata(&target)
        .map_err(|e| GitError::Io(format!("cannot stat '{rel_display}': {e}")))?;

    if meta.is_file() {
        let (raw, truncated) = read_file_capped(&target, cfg.max_patch_bytes)?;
        return Ok(DiskPatchInput {
            raw,
            truncated,
            base_rev: None,
            title: None,
            summary: None,
            media: Vec::new(),
        });
    }
    if !meta.is_dir() {
        return Err(GitError::InvalidInput(format!(
            "patch target '{rel_display}' is neither a file nor a directory"
        )));
    }

    let patch_rel = rel_path.join("patch.diff");
    let patch_file = ensure_confined_path(repo_root, &patch_rel, true)?;
    if !fs::metadata(&patch_file)
        .map_err(|e| GitError::Io(format!("cannot stat '{rel_display}/patch.diff': {e}")))?
        .is_file()
    {
        return Err(GitError::InvalidInput(format!(
            "'{rel_display}/patch.diff' is not a regular file"
        )));
    }
    let (raw, truncated) = read_file_capped(&patch_file, cfg.max_patch_bytes)?;

    let mut manifest = PatchBundleManifest::default();
    let manifest_rel = rel_path.join("manifest.json");
    if repo_root.join(&manifest_rel).symlink_metadata().is_ok() {
        let manifest_file = ensure_confined_path(repo_root, &manifest_rel, true)?;
        if !fs::metadata(&manifest_file)
            .map_err(|e| GitError::Io(format!("cannot stat '{rel_display}/manifest.json': {e}")))?
            .is_file()
        {
            return Err(GitError::InvalidInput(format!(
                "'{rel_display}/manifest.json' is not a regular file"
            )));
        }
        let (mbytes, mtrunc) = read_file_capped(&manifest_file, MAX_MANIFEST_JSON_BYTES as usize)?;
        if mtrunc {
            return Err(GitError::InvalidInput(
                "PatchBundle manifest.json exceeds 1 MiB".into(),
            ));
        }
        manifest = serde_json::from_slice(&mbytes).map_err(|e| {
            GitError::InvalidInput(format!("invalid PatchBundle manifest.json: {e}"))
        })?;
        if let Some(ref b) = manifest.base_rev {
            validate_rev_spec("manifest.base_rev", b)?;
        }
    }

    let media = read_bundle_media(repo_root, rel_path, rel_display, cfg.max_blob_bytes)?;
    Ok(DiskPatchInput {
        raw,
        truncated,
        base_rev: manifest.base_rev,
        title: manifest.title,
        summary: manifest.summary,
        media,
    })
}

fn read_bundle_media(
    repo_root: &Path,
    bundle_rel: &Path,
    rel_display: &str,
    max_blob_bytes: usize,
) -> Result<Vec<MediaReceiptRef>, GitError> {
    let media_rel = bundle_rel.join("media");
    if repo_root.join(&media_rel).symlink_metadata().is_err() {
        return Ok(Vec::new());
    }
    let media_dir = ensure_confined_path(repo_root, &media_rel, true)?;
    if !media_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in
        fs::read_dir(&media_dir).map_err(|e| GitError::Io(format!("cannot read media dir: {e}")))?
    {
        let entry = entry.map_err(|e| GitError::Io(format!("cannot read media entry: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if validate_rel_path(&name).is_ok() {
            names.push(name);
        }
    }
    names.sort();
    names.truncate(MAX_MEDIA_ENTRIES);

    let mut out = Vec::new();
    for name in names {
        let item_rel = media_rel.join(&name);
        let item_path = ensure_confined_path(repo_root, &item_rel, true)?;
        let meta = fs::metadata(&item_path)
            .map_err(|e| GitError::Io(format!("cannot stat media '{name}': {e}")))?;
        if !meta.is_file() || meta.len() > MAX_MEDIA_HASH_BYTES {
            continue;
        }
        let (bytes, _) = read_file_capped(&item_path, MAX_MEDIA_HASH_BYTES as usize)?;
        let sha256 = sha256_hex(&bytes);
        let (mime_type, safe_inline_image) = detect_mime(&name, Some(&bytes));
        let blob_ref = (bytes.len() <= max_blob_bytes).then(|| format!("blob:{sha256}"));
        out.push(MediaReceiptRef {
            label: name.clone(),
            blob_ref,
            mime_type,
            path: Some(format!("{rel_display}/media/{name}")),
            sha256: Some(sha256),
            size_bytes: Some(meta.len()),
            safe_inline_image,
        });
    }
    Ok(out)
}

pub fn read_file_capped(path: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool), GitError> {
    let file = fs::File::open(path)
        .map_err(|e| GitError::Io(format!("cannot open '{}': {e}", path.display())))?;
    let mut buf = Vec::new();
    let cap = (max_bytes as u64).saturating_add(1);
    file.take(cap)
        .read_to_end(&mut buf)
        .map_err(|e| GitError::Io(format!("cannot read '{}': {e}", path.display())))?;
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
        Ok((buf, true))
    } else {
        Ok((buf, false))
    }
}
