//! Built-in `patch:` unified diff, `git format-patch` series, and `blob:<sha256>` parser with
//! bounded intra-line word/token highlights and large-diff caps (`specs/diff-mode.md` §§4.3, 6.1).

use crate::refs::{
    cap_diff_line, classify_file_category, compute_hunk_id, compute_snapshot_hash,
    compute_snapshot_stats, is_safe_inline_image_path, language_for_path, mime_for_path,
    sha256_hex, validate_rel_path, validate_sha256_hex, ChangeRef,
};
use crate::types::{
    BinaryDiffMeta, ChangeSnapshot, ChangeStack, ChangeStackEntry, ChangeState, DiffHunk, DiffLine,
    DiffLineKind, DiffProviderCaps, DiffProviderDescribe, DiffSpan, FileCategory, FileDiff,
    FileDiffMeta, FileStatus, RevisionMeta, TruncationInfo, DIFF_SCHEMA_VERSION,
    FILE_COLLAPSE_BYTES, FILE_COLLAPSE_CHANGED_LINES, ID_PREFIX_BLOB, MAX_INLINE_BLOB_BYTES,
    MAX_INTRALINE_CHARS, MAX_MANIFEST_BYTES, MAX_MANIFEST_FILES, MIN_INTRALINE_SIMILARITY,
    TAG_BLOB_REF,
};
use impromptu_core::state::{StoreBackend, StoreBackendExt, StoreFileAction, StoreFileResult};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Configurable limits for unified diff indexing (defaults to canonical spec constants; overridable
/// in unit tests to verify 10k-file / 50 MiB truncation deterministically without huge buffers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLimits {
    pub max_files: usize,
    pub max_bytes: u64,
    pub file_collapse_bytes: u64,
    pub file_collapse_changed_lines: u32,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_files: MAX_MANIFEST_FILES,
            max_bytes: MAX_MANIFEST_BYTES,
            file_collapse_bytes: FILE_COLLAPSE_BYTES,
            file_collapse_changed_lines: FILE_COLLAPSE_CHANGED_LINES,
        }
    }
}

/// Complete parsed snapshot with per-file [`FileDiff`] bodies ready for lazy retrieval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChange {
    pub snapshot: ChangeSnapshot,
    pub file_diffs: BTreeMap<String, FileDiff>,
    /// Individual commits when parsed from a multi-commit `git format-patch` series.
    pub series: Vec<(ChangeSnapshot, BTreeMap<String, FileDiff>)>,
}

/// Metadata extracted from a single `git format-patch` email header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormatPatchHeader {
    pub commit_id: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    pub patch_text: String,
}

pub fn patch_provider_caps() -> DiffProviderCaps {
    DiffProviderCaps {
        patch_bundles: true,
        ignore_whitespace: true,
        stack: true,
        ..Default::default()
    }
}

pub fn patch_provider_describe() -> DiffProviderDescribe {
    DiffProviderDescribe {
        id: "patch".into(),
        schemes: vec!["patch".into()],
        display_name: "Patch Bundle".into(),
        schema_version: DIFF_SCHEMA_VERSION,
        caps: patch_provider_caps(),
    }
}

/// Loads raw patch bytes from Store for a `patch:blob:<sha256>` or `patch:<sha256_or_node_id>`
/// locator, verifying content SHA-256 and `<= MAX_INLINE_BLOB_BYTES` fail-closed.
pub fn load_patch_bytes_from_store(
    store: &dyn StoreBackend,
    locator: &str,
) -> Result<(Vec<u8>, Option<String>), String> {
    if let Some(hex_id) = locator.strip_prefix(ID_PREFIX_BLOB) {
        let bytes = read_verified_blob(store, hex_id)?;
        return Ok((bytes, None));
    }
    if locator.len() == 64 && locator.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        if let Ok(bytes) = read_verified_blob(store, locator) {
            return Ok((bytes, None));
        }
    }
    let Some(node) = store.node_get(locator)? else {
        return Err(format!("patch '{locator}' not found in Store"));
    };
    if node.deleted {
        return Err(format!("patch '{locator}' was deleted"));
    }
    let title = node
        .body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(inline) = node.body.get("patch").and_then(Value::as_str) {
        return Ok((inline.as_bytes().to_vec(), title));
    }
    if let Some(blob_ref) = node
        .body
        .get("blob_ref")
        .or_else(|| node.body.get("patch_blob"))
        .and_then(Value::as_str)
    {
        let hex_id = blob_ref.strip_prefix(ID_PREFIX_BLOB).unwrap_or(blob_ref);
        let bytes = read_verified_blob(store, hex_id)?;
        return Ok((bytes, title));
    }
    Err(format!("patch node '{locator}' has neither 'patch' nor 'blob_ref'"))
}

pub fn read_verified_blob(store: &dyn StoreBackend, raw_sha256: &str) -> Result<Vec<u8>, String> {
    let sha = validate_sha256_hex(raw_sha256)?;
    let node_id = format!("{ID_PREFIX_BLOB}{sha}");
    let rel_path = format!("blobs/{sha}");
    if let Some(node) = store.node_get(&node_id)? {
        if node.deleted {
            return Err(format!("blob '{node_id}' was deleted"));
        }
        if !node.tags.iter().any(|t| t == TAG_BLOB_REF) {
            return Err(format!("node '{node_id}' is missing required '{TAG_BLOB_REF}' tag"));
        }
        if let Some(p) = node.body.get("path").and_then(Value::as_str) {
            if p != rel_path {
                return Err(format!(
                    "blob pointer path mismatch for '{node_id}': expected '{rel_path}', got '{p}'"
                ));
            }
        }
        if let Some(sz) = node.body.get("size_bytes").and_then(Value::as_u64) {
            if sz > MAX_INLINE_BLOB_BYTES {
                return Err(format!(
                    "blob '{node_id}' size {sz} exceeds max inline blob size {MAX_INLINE_BLOB_BYTES}"
                ));
            }
        }
    }
    match store.checked_file_action(&rel_path, StoreFileAction::Read)? {
        StoreFileResult::Bytes { data: Some(bytes) } => {
            if (bytes.len() as u64) > MAX_INLINE_BLOB_BYTES {
                return Err(format!(
                    "blob '{node_id}' size {} exceeds max inline blob size {MAX_INLINE_BLOB_BYTES}",
                    bytes.len()
                ));
            }
            let actual = sha256_hex(&bytes);
            if actual != sha {
                return Err(format!(
                    "blob '{node_id}' integrity mismatch: expected {sha}, got {actual}"
                ));
            }
            Ok(bytes)
        }
        StoreFileResult::Bytes { data: None } => Err(format!("blob '{node_id}' not found")),
        other => Err(format!("unexpected blob read result for '{node_id}': {other:?}")),
    }
}

/// Parses a `patch:` unified diff or multi-commit `git format-patch` series into a canonical
/// immutable [`ParsedChange`].
pub fn parse_patch_change(
    change_ref: &ChangeRef,
    raw_bytes: &[u8],
    explicit_title: Option<&str>,
    limits: ParseLimits,
) -> Result<ParsedChange, String> {
    let series_headers = split_format_patch_series(raw_bytes);
    if series_headers.len() > 1 {
        let mut stack_entries = Vec::with_capacity(series_headers.len());
        let mut series = Vec::with_capacity(series_headers.len());
        let mut combined_patch = String::new();
        for (idx, hdr) in series_headers.iter().enumerate() {
            let ordinal = (idx + 1) as u32;
            let entry_title = hdr
                .subject
                .clone()
                .unwrap_or_else(|| format!("Patch {ordinal}/{}", series_headers.len()));
            let entry_rev = hdr
                .commit_id
                .as_deref()
                .map(|c| c[..c.len().min(12)].to_string())
                .unwrap_or_else(|| format!("p{ordinal}"));
            let entry_ref_str = format!("patch:{}-p{ordinal}", sanitize_patch_stem(&change_ref.locator));
            let entry_ref = ChangeRef::parse(&entry_ref_str).unwrap_or_else(|_| change_ref.clone());
            let parsed = parse_unified_diff_with_meta(
                UnifiedDiffMeta {
                    change_ref: &entry_ref,
                    provider: "patch",
                    title: &entry_title,
                    description: &hdr.body,
                    state: ChangeState::Draft,
                    mutable: false,
                    rev_id: &entry_rev,
                    ordinal,
                    base_rev: None,
                    parent_revs: Vec::new(),
                    author: hdr.author.clone(),
                    timestamp_ms: None,
                    caps: patch_provider_caps(),
                },
                hdr.patch_text.as_bytes(),
                limits,
            )?;
            stack_entries.push(ChangeStackEntry {
                change_ref: parsed.0.change_ref.clone(),
                title: entry_title,
                rev_id: entry_rev,
                ordinal,
                state: ChangeState::Draft,
                label: Some(format!("{ordinal}/{}", series_headers.len())),
                base_rev: None,
                external_url: None,
                relation: None,
                added: parsed.0.stats.added,
                deleted: parsed.0.stats.deleted,
            });
            combined_patch.push_str(&hdr.patch_text);
            if !combined_patch.ends_with('\n') {
                combined_patch.push('\n');
            }
            series.push(parsed);
        }
        let first_hdr = &series_headers[0];
        let series_title = explicit_title
            .map(str::to_string)
            .or_else(|| first_hdr.subject.clone())
            .unwrap_or_else(|| format!("Patch series ({} commits)", series_headers.len()));
        let series_desc = series_headers
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let subj = h.subject.as_deref().unwrap_or("patch");
                format!("{}. {subj}", i + 1)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let (mut snap, files) = parse_unified_diff_with_meta(
            UnifiedDiffMeta {
                change_ref,
                provider: "patch",
                title: &series_title,
                description: &series_desc,
                state: ChangeState::Draft,
                mutable: false,
                rev_id: "series",
                ordinal: 1,
                base_rev: None,
                parent_revs: Vec::new(),
                author: first_hdr.author.clone(),
                timestamp_ms: None,
                caps: patch_provider_caps(),
            },
            combined_patch.as_bytes(),
            limits,
        )?;
        snap.revisions = series.iter().map(|(s, _)| s.rev.clone()).collect();
        snap.stack = Some(ChangeStack {
            entries: stack_entries,
            active_idx: 0,
            cumulative: true,
            cumulative_ref: Some(change_ref.as_str().to_string()),
        });
        return Ok(ParsedChange { snapshot: snap, file_diffs: files, series });
    }

    if let Some(hdr) = series_headers.into_iter().next() {
        let title = explicit_title
            .map(str::to_string)
            .or(hdr.subject)
            .unwrap_or_else(|| format!("Patch {}", short_locator(&change_ref.locator)));
        let rev_id = hdr
            .commit_id
            .as_deref()
            .map(|c| c[..c.len().min(12)].to_string())
            .unwrap_or_else(|| "r1".into());
        let (snap, files) = parse_unified_diff_with_meta(
            UnifiedDiffMeta {
                change_ref,
                provider: "patch",
                title: &title,
                description: &hdr.body,
                state: ChangeState::Draft,
                mutable: false,
                rev_id: &rev_id,
                ordinal: 1,
                base_rev: None,
                parent_revs: Vec::new(),
                author: hdr.author,
                timestamp_ms: None,
                caps: patch_provider_caps(),
            },
            hdr.patch_text.as_bytes(),
            limits,
        )?;
        return Ok(ParsedChange { snapshot: snap, file_diffs: files, series: Vec::new() });
    }

    let title = explicit_title
        .map(str::to_string)
        .unwrap_or_else(|| format!("Patch {}", short_locator(&change_ref.locator)));
    let (snap, files) = parse_unified_diff_with_meta(
        UnifiedDiffMeta {
            change_ref,
            provider: "patch",
            title: &title,
            description: "",
            state: ChangeState::Draft,
            mutable: false,
            rev_id: "r1",
            ordinal: 1,
            base_rev: None,
            parent_revs: Vec::new(),
            author: None,
            timestamp_ms: None,
            caps: patch_provider_caps(),
        },
        raw_bytes,
        limits,
    )?;
    Ok(ParsedChange { snapshot: snap, file_diffs: files, series: Vec::new() })
}

fn sanitize_patch_stem(locator: &str) -> String {
    let stripped = locator.strip_prefix(ID_PREFIX_BLOB).unwrap_or(locator);
    let short = &stripped[..stripped.len().min(24)];
    short
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '-' })
        .collect()
}

fn short_locator(locator: &str) -> String {
    let s = locator.strip_prefix(ID_PREFIX_BLOB).unwrap_or(locator);
    s[..s.len().min(12)].to_string()
}

/// Splits a `git format-patch` mbox stream into individual commits. Returns empty when `raw_bytes`
/// is a plain unified diff rather than `format-patch` output.
pub fn split_format_patch_series(raw_bytes: &[u8]) -> Vec<FormatPatchHeader> {
    let text = String::from_utf8_lossy(raw_bytes);
    let mut starts = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if is_mbox_from_separator(trimmed) {
            starts.push(offset);
        }
        offset += line.len();
    }
    if starts.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(starts.len());
    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(text.len());
        if let Some(parsed) = parse_single_format_patch(&text[start..end]) {
            out.push(parsed);
        }
    }
    out
}

fn is_mbox_from_separator(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("From ") else {
        return false;
    };
    let Some((hash, tail)) = rest.split_once(' ') else {
        return false;
    };
    (hash.len() == 40 || hash.len() == 64)
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && !tail.trim().is_empty()
}

fn parse_single_format_patch(chunk: &str) -> Option<FormatPatchHeader> {
    let mut lines = chunk.lines().peekable();
    let first = lines.next()?;
    let commit_id = first
        .strip_prefix("From ")
        .and_then(|r| r.split_once(' '))
        .map(|(h, _)| h.to_ascii_lowercase());

    let mut hdr = FormatPatchHeader { commit_id, ..Default::default() };
    let mut current_field: Option<&str> = None;
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if current_field == Some("subject") {
                if let Some(ref mut s) = hdr.subject {
                    s.push(' ');
                    s.push_str(line.trim());
                }
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("From:") {
            hdr.author = Some(v.trim().to_string());
            current_field = Some("from");
        } else if let Some(v) = line.strip_prefix("Date:") {
            hdr.date = Some(v.trim().to_string());
            current_field = Some("date");
        } else if let Some(v) = line.strip_prefix("Subject:") {
            hdr.subject = Some(strip_patch_subject_prefix(v.trim()));
            current_field = Some("subject");
        } else {
            current_field = None;
        }
    }

    let mut body_lines = Vec::new();
    let mut patch_lines = Vec::new();
    let mut in_patch = false;
    let mut past_stat_sep = false;
    for line in lines {
        if !in_patch && line.starts_with("diff --git ") {
            in_patch = true;
            patch_lines.push(line);
            continue;
        }
        if in_patch {
            // Strip trailing `-- \n<git-version>` signature footer.
            if line == "-- " {
                break;
            }
            patch_lines.push(line);
        } else if line == "---" {
            past_stat_sep = true;
        } else if !past_stat_sep {
            body_lines.push(line);
        }
    }
    hdr.body = body_lines.join("\n").trim().to_string();
    hdr.patch_text = if patch_lines.is_empty() {
        String::new()
    } else {
        let mut s = patch_lines.join("\n");
        s.push('\n');
        s
    };
    Some(hdr)
}

fn strip_patch_subject_prefix(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((tag, after)) = rest.split_once(']') {
            if tag.to_ascii_uppercase().starts_with("PATCH") {
                s = after.trim();
            }
        }
    }
    s.to_string()
}

pub struct UnifiedDiffMeta<'a> {
    pub change_ref: &'a ChangeRef,
    pub provider: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub state: ChangeState,
    pub mutable: bool,
    pub rev_id: &'a str,
    pub ordinal: u32,
    pub base_rev: Option<String>,
    pub parent_revs: Vec<String>,
    pub author: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub caps: DiffProviderCaps,
}

#[derive(Default)]
struct RawFileSection {
    old_path: Option<String>,
    new_path: Option<String>,
    status: Option<FileStatus>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    is_binary: bool,
    raw_bytes: u64,
    hunks: Vec<DiffHunk>,
    header_samples: Vec<String>,
    raw_digest: Vec<u8>,
}

/// Parses a Git or classic unified diff byte stream into a canonical [`ChangeSnapshot`] and per-file
/// [`FileDiff`] map, enforcing strict path validation, 4,096-byte line caps, 256 KiB / 1,500-line
/// auto-collapse metadata, and 10,000-file / 50 MiB manifest truncation receipts.
pub fn parse_unified_diff_with_meta(
    meta: UnifiedDiffMeta<'_>,
    raw_bytes: &[u8],
    limits: ParseLimits,
) -> Result<(ChangeSnapshot, BTreeMap<String, FileDiff>), String> {
    let byte_truncated = (raw_bytes.len() as u64) > limits.max_bytes;
    let bounded_slice = if byte_truncated {
        let cap = usize::try_from(limits.max_bytes).unwrap_or(raw_bytes.len());
        // Stop at the last newline at or before `cap` so we do not cut mid-line.
        let cut = raw_bytes[..cap]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(cap, |idx| idx + 1);
        &raw_bytes[..cut]
    } else {
        raw_bytes
    };

    let mut lines: Vec<(&str, usize)> = Vec::new();
    let mut offset = 0usize;
    while offset < bounded_slice.len() {
        let next_nl = bounded_slice[offset..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bounded_slice.len(), |i| offset + i + 1);
        let raw_line = &bounded_slice[offset..next_nl];
        if raw_line.contains(&0) {
            return Err("unified diff contains forbidden NUL byte".into());
        }
        let body = raw_line
            .strip_suffix(b"\n")
            .unwrap_or(raw_line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        let line_str = std::str::from_utf8(body)
            .map_err(|e| format!("unified diff contains invalid UTF-8 at byte {offset}: {e}"))?;
        lines.push((line_str, raw_line.len()));
        offset = next_nl;
    }

    let mut sections: Vec<RawFileSection> = Vec::new();
    let mut omitted_files = 0usize;
    let mut indexed_bytes = 0u64;
    let mut idx = 0usize;

    while idx < lines.len() {
        let (line, byte_len) = lines[idx];
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let (old_p, new_p) = parse_git_diff_header(rest)?;
            if sections.len() >= limits.max_files {
                omitted_files += 1;
                idx += 1;
                while idx < lines.len() && !lines[idx].0.starts_with("diff --git ") {
                    idx += 1;
                }
                continue;
            }
            let mut sec = RawFileSection {
                old_path: Some(old_p),
                new_path: Some(new_p),
                raw_bytes: byte_len as u64,
                ..Default::default()
            };
            append_digest_line(&mut sec.raw_digest, line);
            indexed_bytes = indexed_bytes.saturating_add(byte_len as u64);
            idx += 1;
            idx = parse_section_body(&lines, idx, true, &mut sec, &mut indexed_bytes)?;
            sections.push(sec);
        } else if line.starts_with("--- ")
            && lines.get(idx + 1).is_some_and(|(next, _)| next.starts_with("+++ "))
        {
            let old_p = parse_classic_header_path(&line[4..])?;
            let (plus_line, plus_len) = lines[idx + 1];
            let new_p = parse_classic_header_path(&plus_line[4..])?;
            if old_p.is_none() && new_p.is_none() {
                return Err("unified diff file header has both old and new paths as /dev/null".into());
            }
            if sections.len() >= limits.max_files {
                omitted_files += 1;
                idx += 2;
                while idx < lines.len()
                    && !lines[idx].0.starts_with("diff --git ")
                    && !(lines[idx].0.starts_with("--- ")
                        && lines.get(idx + 1).is_some_and(|(n, _)| n.starts_with("+++ ")))
                {
                    idx += 1;
                }
                continue;
            }
            let status = match (&old_p, &new_p) {
                (None, Some(_)) => Some(FileStatus::Added),
                (Some(_), None) => Some(FileStatus::Deleted),
                _ => None,
            };
            let mut sec = RawFileSection {
                old_path: old_p,
                new_path: new_p,
                status,
                raw_bytes: (byte_len + plus_len) as u64,
                ..Default::default()
            };
            append_digest_line(&mut sec.raw_digest, line);
            append_digest_line(&mut sec.raw_digest, plus_line);
            indexed_bytes = indexed_bytes.saturating_add((byte_len + plus_len) as u64);
            idx += 2;
            idx = parse_section_body(&lines, idx, false, &mut sec, &mut indexed_bytes)?;
            sections.push(sec);
        } else {
            idx += 1;
        }
    }

    let mut file_metas: Vec<FileDiffMeta> = Vec::with_capacity(sections.len());
    let mut built_files: Vec<(FileDiffMeta, Vec<DiffHunk>, bool)> =
        Vec::with_capacity(sections.len());

    for sec in sections {
        let (path, old_path, status) = finalize_section_paths(&sec)?;
        let sample_refs: Vec<&str> = sec.header_samples.iter().map(String::as_str).collect();
        let category = classify_file_category(&path, sec.is_binary, &sample_refs);
        let mut added = 0u32;
        let mut deleted = 0u32;
        let mut hunk_ids = Vec::with_capacity(sec.hunks.len());
        for h in &sec.hunks {
            hunk_ids.push(h.hunk_id.clone());
            for dl in &h.lines {
                match dl.kind {
                    DiffLineKind::Add => added = added.saturating_add(1),
                    DiffLineKind::Del => deleted = deleted.saturating_add(1),
                    DiffLineKind::Context => {}
                }
            }
        }
        let is_file_only = hunk_ids.is_empty();
        let file_hash = sha256_hex(&sec.raw_digest);
        let changed = added.saturating_add(deleted);
        let collapsed_reason = if status == FileStatus::Conflicted {
            None
        } else if sec.raw_bytes > limits.file_collapse_bytes {
            Some("oversized_bytes".into())
        } else if changed > limits.file_collapse_changed_lines {
            Some("oversized_lines".into())
        } else if category == FileCategory::Generated {
            Some("generated".into())
        } else if category == FileCategory::Lockfile {
            Some("lockfile".into())
        } else if category == FileCategory::Vendored {
            Some("vendored".into())
        } else {
            None
        };

        let fm = FileDiffMeta {
            path,
            old_path,
            status,
            category,
            added,
            deleted,
            hunk_ids,
            file_hash,
            size_bytes: sec.raw_bytes,
            is_file_only,
            collapsed_reason,
            old_mode: sec.old_mode,
            new_mode: sec.new_mode,
            external_url: None,
        };
        file_metas.push(fm.clone());
        built_files.push((fm, sec.hunks, sec.is_binary));
    }

    let stats = compute_snapshot_stats(&file_metas);
    // Never auto-collapse generated files when `orphan_dist_only == true` (`specs/diff-mode.md`).
    if stats.orphan_dist_only {
        for fm in &mut file_metas {
            if fm.collapsed_reason.as_deref() == Some("generated") {
                fm.collapsed_reason = None;
            }
        }
        for (fm, _, _) in &mut built_files {
            if fm.collapsed_reason.as_deref() == Some("generated") {
                fm.collapsed_reason = None;
            }
        }
    }

    let snapshot_hash = compute_snapshot_hash(&file_metas, raw_bytes);
    let truncated = if byte_truncated || omitted_files > 0 {
        let reason = if byte_truncated && omitted_files > 0 {
            "max_bytes_and_files_exceeded"
        } else if byte_truncated {
            "max_bytes_exceeded"
        } else {
            "max_files_exceeded"
        };
        Some(TruncationInfo {
            reason: reason.into(),
            max_files: limits.max_files,
            max_bytes: limits.max_bytes,
            indexed_files: file_metas.len(),
            indexed_bytes,
            total_files: (omitted_files > 0)
                .then(|| file_metas.len().saturating_add(omitted_files)),
            omitted_files: (omitted_files > 0).then_some(omitted_files),
        })
    } else {
        None
    };

    let mut file_diffs = BTreeMap::new();
    for (fm, hunks, is_binary) in built_files {
        let binary = if is_binary || matches!(fm.category, FileCategory::Binary | FileCategory::Image)
        {
            Some(BinaryDiffMeta {
                mime_type: mime_for_path(&fm.path, true),
                old_size_bytes: None,
                new_size_bytes: None,
                old_sha256: None,
                new_sha256: None,
                old_blob_ref: None,
                new_blob_ref: None,
                safe_inline_image: is_safe_inline_image_path(&fm.path),
            })
        } else {
            None
        };
        let language = if binary.is_none() { language_for_path(&fm.path) } else { None };
        let key = fm.path.clone();
        file_diffs.insert(
            key,
            FileDiff {
                schema_version: DIFF_SCHEMA_VERSION,
                change_ref: meta.change_ref.as_str().to_string(),
                snapshot_hash: snapshot_hash.clone(),
                file: fm,
                hunks,
                next_cursor: None,
                has_more: false,
                language,
                binary,
            },
        );
    }

    let rev = RevisionMeta {
        rev_id: meta.rev_id.to_string(),
        ordinal: meta.ordinal,
        snapshot_hash,
        base_rev: meta.base_rev,
        parent_revs: meta.parent_revs,
        author: meta.author,
        timestamp_ms: meta.timestamp_ms,
        label: None,
        provider_meta: None,
    };

    let snapshot = ChangeSnapshot {
        schema_version: DIFF_SCHEMA_VERSION,
        change_ref: meta.change_ref.as_str().to_string(),
        change_key: meta.change_ref.change_key(),
        provider: meta.provider.to_string(),
        title: meta.title.to_string(),
        description: meta.description.to_string(),
        state: meta.state,
        mutable: meta.mutable && !meta.state.is_terminal(),
        revisions: vec![rev.clone()],
        rev,
        interdiff: None,
        stack: None,
        stats,
        files: file_metas,
        media: Vec::new(),
        caps: meta.caps,
        external_url: None,
        truncated,
    };

    Ok((snapshot, file_diffs))
}

fn append_digest_line(buf: &mut Vec<u8>, line: &str) {
    buf.extend_from_slice(line.as_bytes());
    buf.push(b'\n');
}

fn parse_section_body(
    lines: &[(&str, usize)],
    mut idx: usize,
    git_mode: bool,
    sec: &mut RawFileSection,
    indexed_bytes: &mut u64,
) -> Result<usize, String> {
    while idx < lines.len() {
        let (line, byte_len) = lines[idx];
        if line.starts_with("diff --git ") {
            break;
        }
        if !git_mode
            && line.starts_with("--- ")
            && lines.get(idx + 1).is_some_and(|(n, _)| n.starts_with("+++ "))
        {
            break;
        }

        if line.starts_with("@@ ") {
            let hunk_path = sec
                .new_path
                .as_deref()
                .or(sec.old_path.as_deref())
                .ok_or_else(|| "hunk encountered without file path".to_string())?
                .to_string();
            let (hunk, next_idx, hunk_bytes, samples, has_conflict) =
                parse_hunk(lines, idx, &hunk_path, &mut sec.raw_digest)?;
            sec.raw_bytes = sec.raw_bytes.saturating_add(hunk_bytes);
            *indexed_bytes = indexed_bytes.saturating_add(hunk_bytes);
            for s in samples {
                if sec.header_samples.len() < 8 {
                    sec.header_samples.push(s);
                }
            }
            if has_conflict {
                sec.status = Some(FileStatus::Conflicted);
            }
            sec.hunks.push(hunk);
            idx = next_idx;
            continue;
        }

        sec.raw_bytes = sec.raw_bytes.saturating_add(byte_len as u64);
        *indexed_bytes = indexed_bytes.saturating_add(byte_len as u64);
        append_digest_line(&mut sec.raw_digest, line);

        if let Some(m) = line.strip_prefix("new file mode ") {
            sec.status = Some(FileStatus::Added);
            sec.new_mode = Some(m.trim().to_string());
        } else if let Some(m) = line.strip_prefix("deleted file mode ") {
            sec.status = Some(FileStatus::Deleted);
            sec.old_mode = Some(m.trim().to_string());
        } else if let Some(m) = line.strip_prefix("old mode ") {
            sec.old_mode = Some(m.trim().to_string());
        } else if let Some(m) = line.strip_prefix("new mode ") {
            sec.new_mode = Some(m.trim().to_string());
        } else if let Some(p) = line.strip_prefix("rename from ") {
            sec.status = Some(FileStatus::Renamed);
            sec.old_path = Some(validate_rel_path(&unquote_diff_path(p.trim())?)?);
        } else if let Some(p) = line.strip_prefix("rename to ") {
            sec.status = Some(FileStatus::Renamed);
            sec.new_path = Some(validate_rel_path(&unquote_diff_path(p.trim())?)?);
        } else if let Some(p) = line.strip_prefix("copy from ") {
            sec.status = Some(FileStatus::Copied);
            sec.old_path = Some(validate_rel_path(&unquote_diff_path(p.trim())?)?);
        } else if let Some(p) = line.strip_prefix("copy to ") {
            sec.status = Some(FileStatus::Copied);
            sec.new_path = Some(validate_rel_path(&unquote_diff_path(p.trim())?)?);
        } else if line == "GIT binary patch"
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        {
            sec.is_binary = true;
        } else if let Some(rest) = line.strip_prefix("--- ") {
            if let Some(p) = parse_classic_header_path(rest)? {
                sec.old_path = Some(p);
            } else if sec.status.is_none() {
                sec.status = Some(FileStatus::Added);
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            if let Some(p) = parse_classic_header_path(rest)? {
                sec.new_path = Some(p);
            } else if sec.status.is_none() {
                sec.status = Some(FileStatus::Deleted);
            }
        }
        idx += 1;
    }
    Ok(idx)
}

fn finalize_section_paths(
    sec: &RawFileSection,
) -> Result<(String, Option<String>, FileStatus), String> {
    let status = match sec.status {
        Some(s) => s,
        None if sec.hunks.is_empty()
            && !sec.is_binary
            && sec.old_mode.is_some()
            && sec.new_mode.is_some()
            && sec.old_mode != sec.new_mode =>
        {
            FileStatus::ModeOnly
        }
        None => FileStatus::Modified,
    };
    let path = match status {
        FileStatus::Deleted => sec
            .old_path
            .clone()
            .or_else(|| sec.new_path.clone())
            .ok_or_else(|| "deleted file missing path".to_string())?,
        _ => sec
            .new_path
            .clone()
            .or_else(|| sec.old_path.clone())
            .ok_or_else(|| "diff file missing path".to_string())?,
    };
    let old_path = match status {
        FileStatus::Renamed | FileStatus::Copied => {
            sec.old_path.clone().filter(|op| op != &path)
        }
        _ => None,
    };
    Ok((path, old_path, status))
}

fn parse_git_diff_header(rest: &str) -> Result<(String, String), String> {
    let trimmed = rest.trim();
    if trimmed.starts_with('"') {
        let (first, rem) = take_quoted_token(trimmed)?;
        let rem = rem.trim_start();
        let (second, _) = if rem.starts_with('"') {
            take_quoted_token(rem)?
        } else {
            (rem.to_string(), "")
        };
        let old_p = validate_rel_path(strip_ab_prefix(&first, "a/"))?;
        let new_p = validate_rel_path(strip_ab_prefix(&second, "b/"))?;
        return Ok((old_p, new_p));
    }
    // Support paths containing spaces when both sides carry standard `a/<p> b/<p>` prefixes.
    if let Some(after_a) = trimmed.strip_prefix("a/") {
        let mut split_candidates = Vec::new();
        for (pos, _) in after_a.match_indices(" b/") {
            split_candidates.push(pos);
        }
        if split_candidates.len() == 1 {
            let pos = split_candidates[0];
            let old_p = validate_rel_path(&after_a[..pos])?;
            let new_p = validate_rel_path(&after_a[pos + 3..])?;
            return Ok((old_p, new_p));
        }
        for &pos in &split_candidates {
            if after_a[..pos] == after_a[pos + 3..] {
                let p = validate_rel_path(&after_a[..pos])?;
                return Ok((p.clone(), p));
            }
        }
        if let Some(&pos) = split_candidates.first() {
            let old_p = validate_rel_path(&after_a[..pos])?;
            let new_p = validate_rel_path(&after_a[pos + 3..])?;
            return Ok((old_p, new_p));
        }
    }
    let (a, b) = trimmed
        .split_once(' ')
        .ok_or_else(|| format!("malformed 'diff --git' header: '{rest}'"))?;
    let old_p = validate_rel_path(strip_ab_prefix(a, "a/"))?;
    let new_p = validate_rel_path(strip_ab_prefix(b.trim_start(), "b/"))?;
    Ok((old_p, new_p))
}

fn parse_classic_header_path(rest: &str) -> Result<Option<String>, String> {
    let before_tab = rest.split('\t').next().unwrap_or(rest).trim();
    let unquoted = unquote_diff_path(before_tab)?;
    if unquoted == "/dev/null" || unquoted == "dev/null" {
        return Ok(None);
    }
    let stripped = unquoted
        .strip_prefix("a/")
        .or_else(|| unquoted.strip_prefix("b/"))
        .unwrap_or(&unquoted);
    Ok(Some(validate_rel_path(stripped)?))
}

fn strip_ab_prefix<'a>(s: &'a str, prefix: &str) -> &'a str {
    s.strip_prefix(prefix).unwrap_or(s)
}

fn unquote_diff_path(raw: &str) -> Result<String, String> {
    if raw.starts_with('"') {
        let (val, _) = take_quoted_token(raw)?;
        Ok(val)
    } else {
        Ok(raw.to_string())
    }
}

fn take_quoted_token(raw: &str) -> Result<(String, &str), String> {
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'"') {
        return Err(format!("expected quoted path in '{raw}'"));
    }
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let s = String::from_utf8(out)
                    .map_err(|e| format!("invalid UTF-8 in quoted diff path: {e}"))?;
                return Ok((s, &raw[i + 1..]));
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    return Err("unterminated escape in quoted diff path".into());
                }
                match bytes[i] {
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'0'..=b'7' => {
                        let mut val = (bytes[i] - b'0') as u32;
                        for _ in 0..2 {
                            if i + 1 < bytes.len() && matches!(bytes[i + 1], b'0'..=b'7') {
                                i += 1;
                                val = (val * 8) + (bytes[i] - b'0') as u32;
                            } else {
                                break;
                            }
                        }
                        let byte = u8::try_from(val)
                            .map_err(|_| "octal escape out of range in quoted diff path")?;
                        out.push(byte);
                    }
                    other => out.push(other),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    Err("unterminated quoted diff path".into())
}

fn parse_hunk_header(line: &str) -> Result<(u32, u32, u32, u32, Option<String>), String> {
    let rest = line
        .strip_prefix("@@ -")
        .ok_or_else(|| format!("malformed hunk header: '{line}'"))?;
    let (ranges, tail) = rest
        .split_once(" @@")
        .ok_or_else(|| format!("malformed hunk header: '{line}'"))?;
    let (old_spec, new_spec) = ranges
        .split_once(" +")
        .ok_or_else(|| format!("malformed hunk ranges in '{line}'"))?;
    let (old_start, old_count) = parse_range_pair(old_spec)?;
    let (new_start, new_count) = parse_range_pair(new_spec)?;
    let header_symbol = {
        let sym = tail.trim();
        (!sym.is_empty()).then(|| sym.chars().take(160).collect())
    };
    Ok((old_start, old_count, new_start, new_count, header_symbol))
}

fn parse_range_pair(spec: &str) -> Result<(u32, u32), String> {
    if let Some((start, count)) = spec.split_once(',') {
        let s = start.parse::<u32>().map_err(|_| format!("invalid hunk start '{start}'"))?;
        let c = count.parse::<u32>().map_err(|_| format!("invalid hunk count '{count}'"))?;
        Ok((s, c))
    } else {
        let s = spec.parse::<u32>().map_err(|_| format!("invalid hunk line '{spec}'"))?;
        Ok((s, 1))
    }
}

fn parse_hunk<'a>(
    lines: &[(&'a str, usize)],
    start_idx: usize,
    path: &str,
    raw_digest: &mut Vec<u8>,
) -> Result<(DiffHunk, usize, u64, Vec<String>, bool), String> {
    let (hdr_line, hdr_bytes) = lines[start_idx];
    let (old_start, old_count, new_start, new_count, header_symbol) = parse_hunk_header(hdr_line)?;
    append_digest_line(raw_digest, hdr_line);

    let mut total_bytes = hdr_bytes as u64;
    let mut idx = start_idx + 1;
    let mut old_ln = old_start;
    let mut new_ln = new_start;
    let mut raw_body: Vec<(u8, &'a str)> = Vec::new();
    let mut diff_lines: Vec<DiffLine> = Vec::new();
    let mut del_lines: Vec<&'a str> = Vec::new();
    let mut add_lines: Vec<&'a str> = Vec::new();
    let mut leading_ctx: Vec<&'a str> = Vec::new();
    let mut trailing_ctx: Vec<&'a str> = Vec::new();
    let mut seen_change = false;
    let mut changed_lines = 0u32;
    let mut samples = Vec::new();
    let mut has_conflict = false;

    while idx < lines.len() {
        let (line, byte_len) = lines[idx];
        if line.starts_with("diff --git ") || line.starts_with("@@ ") {
            break;
        }
        if (line.starts_with("--- ")
            && lines.get(idx + 1).is_some_and(|(n, _)| n.starts_with("+++ ")))
            && (old_ln >= old_start.saturating_add(old_count)
                && new_ln >= new_start.saturating_add(new_count))
        {
            break;
        }
        if line.starts_with("\\ ") {
            total_bytes = total_bytes.saturating_add(byte_len as u64);
            append_digest_line(raw_digest, line);
            idx += 1;
            continue;
        }
        let first = line.as_bytes().first().copied();
        match first {
            Some(b' ') | None => {
                let body = if line.is_empty() { "" } else { &line[1..] };
                total_bytes = total_bytes.saturating_add(byte_len as u64);
                append_digest_line(raw_digest, line);
                raw_body.push((b' ', body));
                if !seen_change && leading_ctx.len() < 3 {
                    leading_ctx.push(body);
                }
                trailing_ctx.push(body);
                if trailing_ctx.len() > 3 {
                    trailing_ctx.remove(0);
                }
                if new_ln <= 8 && samples.len() < 8 {
                    samples.push(body.to_string());
                }
                let (text, truncated, full_bytes) = cap_diff_line(body);
                diff_lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    text,
                    spans: Vec::new(),
                    truncated,
                    full_bytes,
                });
                old_ln = old_ln.saturating_add(1);
                new_ln = new_ln.saturating_add(1);
            }
            Some(b'-') => {
                let body = &line[1..];
                total_bytes = total_bytes.saturating_add(byte_len as u64);
                append_digest_line(raw_digest, line);
                raw_body.push((b'-', body));
                seen_change = true;
                trailing_ctx.clear();
                del_lines.push(body);
                changed_lines = changed_lines.saturating_add(1);
                let (text, truncated, full_bytes) = cap_diff_line(body);
                diff_lines.push(DiffLine {
                    kind: DiffLineKind::Del,
                    old_line: Some(old_ln),
                    new_line: None,
                    text,
                    spans: Vec::new(),
                    truncated,
                    full_bytes,
                });
                old_ln = old_ln.saturating_add(1);
            }
            Some(b'+') => {
                let body = &line[1..];
                total_bytes = total_bytes.saturating_add(byte_len as u64);
                append_digest_line(raw_digest, line);
                raw_body.push((b'+', body));
                seen_change = true;
                trailing_ctx.clear();
                add_lines.push(body);
                changed_lines = changed_lines.saturating_add(1);
                if new_ln <= 8 && samples.len() < 8 {
                    samples.push(body.to_string());
                }
                if body.starts_with("<<<<<<< ")
                    || body == "======="
                    || body.starts_with(">>>>>>> ")
                {
                    has_conflict = true;
                }
                let (text, truncated, full_bytes) = cap_diff_line(body);
                diff_lines.push(DiffLine {
                    kind: DiffLineKind::Add,
                    old_line: None,
                    new_line: Some(new_ln),
                    text,
                    spans: Vec::new(),
                    truncated,
                    full_bytes,
                });
                new_ln = new_ln.saturating_add(1);
            }
            _ => break,
        }
        idx += 1;
    }

    annotate_intraline_spans(&mut diff_lines);

    let hunk_id =
        compute_hunk_id(path, old_start, old_count, new_start, new_count, &raw_body);
    let mut content_sha = Sha256::new();
    for (prefix, body) in &raw_body {
        if matches!(*prefix, b'+' | b'-') {
            content_sha.update([*prefix]);
            content_sha.update(body.trim_end().as_bytes());
            content_sha.update(b"\n");
        }
    }
    let content_hash = hex::encode(content_sha.finalize());
    let context_before_hash = hash_context_slice(&leading_ctx);
    let context_after_hash = hash_context_slice(&trailing_ctx);
    let whitespace_only = is_whitespace_only_change(&del_lines, &add_lines);

    Ok((
        DiffHunk {
            hunk_id,
            old_start,
            old_count,
            new_start,
            new_count,
            header_symbol,
            content_hash,
            context_before_hash,
            context_after_hash,
            changed_lines,
            whitespace_only,
            lines: diff_lines,
        },
        idx,
        total_bytes,
        samples,
        has_conflict,
    ))
}

fn hash_context_slice(lines: &[&str]) -> String {
    let mut h = Sha256::new();
    for l in lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

fn is_whitespace_only_change(dels: &[&str], adds: &[&str]) -> bool {
    if dels.is_empty() && adds.is_empty() {
        return false;
    }
    let norm = |xs: &[&str]| -> Vec<String> {
        xs.iter()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .collect()
    };
    norm(dels) == norm(adds)
}

/// Annotates paired contiguous `del` + `add` runs with bounded word/token intra-line spans
/// (`specs/diff-mode.md` §6.1: skipped above 2,000 chars or below 0.25 token similarity).
pub fn annotate_intraline_spans(lines: &mut [DiffLine]) {
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].kind != DiffLineKind::Del {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Del {
            i += 1;
        }
        let del_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Add {
            i += 1;
        }
        let add_end = i;
        let pair_count = (del_end - del_start).min(add_end - add_start);
        if pair_count == 0 || (del_end - del_start) != (add_end - add_start) {
            continue;
        }
        for k in 0..pair_count {
            let di = del_start + k;
            let ai = add_start + k;
            if lines[di].truncated || lines[ai].truncated {
                continue;
            }
            let (del_spans, add_spans) = compute_intraline_pair(&lines[di].text, &lines[ai].text);
            lines[di].spans = del_spans;
            lines[ai].spans = add_spans;
        }
    }
}

/// Computes bounded intra-line changed spans (UTF-8 byte offsets) between `old` and `new`.
pub fn compute_intraline_pair(old: &str, new: &str) -> (Vec<DiffSpan>, Vec<DiffSpan>) {
    if old == new || old.is_empty() || new.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if old.chars().count() > MAX_INTRALINE_CHARS || new.chars().count() > MAX_INTRALINE_CHARS {
        return (Vec::new(), Vec::new());
    }
    let old_toks = tokenize_intraline(old);
    let new_toks = tokenize_intraline(new);
    if old_toks.is_empty() || new_toks.is_empty() {
        return (Vec::new(), Vec::new());
    }

    // Trim shared prefix and suffix tokens first.
    let mut pre = 0usize;
    while pre < old_toks.len() && pre < new_toks.len() && old_toks[pre].0 == new_toks[pre].0 {
        pre += 1;
    }
    let mut old_suf = old_toks.len();
    let mut new_suf = new_toks.len();
    while old_suf > pre && new_suf > pre && old_toks[old_suf - 1].0 == new_toks[new_suf - 1].0 {
        old_suf -= 1;
        new_suf -= 1;
    }

    let old_mid = &old_toks[pre..old_suf];
    let new_mid = &new_toks[pre..new_suf];
    let mut shared_count = pre + (old_toks.len() - old_suf);

    // Bounded LCS over the middle token slice (<= 96 tokens per side) for multi-edit lines.
    let (del_spans, add_spans) =
        if !old_mid.is_empty() && !new_mid.is_empty() && old_mid.len() <= 96 && new_mid.len() <= 96
        {
            let m = old_mid.len();
            let n = new_mid.len();
            let mut dp = vec![0u16; (m + 1) * (n + 1)];
            let idx = |r: usize, c: usize| r * (n + 1) + c;
            for r in (0..m).rev() {
                for c in (0..n).rev() {
                    dp[idx(r, c)] = if old_mid[r].0 == new_mid[c].0 {
                        dp[idx(r + 1, c + 1)] + 1
                    } else {
                        dp[idx(r + 1, c)].max(dp[idx(r, c + 1)])
                    };
                }
            }
            shared_count += dp[0] as usize;
            let mut old_keep = vec![false; m];
            let mut new_keep = vec![false; n];
            let (mut r, mut c) = (0usize, 0usize);
            while r < m && c < n {
                if old_mid[r].0 == new_mid[c].0 {
                    old_keep[r] = true;
                    new_keep[c] = true;
                    r += 1;
                    c += 1;
                } else if dp[idx(r + 1, c)] >= dp[idx(r, c + 1)] {
                    r += 1;
                } else {
                    c += 1;
                }
            }
            (coalesce_unkept_spans(old_mid, &old_keep), coalesce_unkept_spans(new_mid, &new_keep))
        } else {
            (bounds_span(old_mid), bounds_span(new_mid))
        };

    let total_toks = old_toks.len() + new_toks.len();
    let similarity = (2.0 * shared_count as f64) / (total_toks as f64);
    if similarity < MIN_INTRALINE_SIMILARITY {
        return (Vec::new(), Vec::new());
    }
    (del_spans, add_spans)
}

fn tokenize_intraline(s: &str) -> Vec<(&str, usize, usize)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Word,
        Space,
        Punct,
    }
    let classify = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else if c.is_whitespace() {
            Class::Space
        } else {
            Class::Punct
        }
    };
    let mut out = Vec::new();
    let mut cur: Option<(Class, usize)> = None;
    for (idx, ch) in s.char_indices() {
        let cl = classify(ch);
        match cur {
            None => cur = Some((cl, idx)),
            Some((prev, start)) if prev == cl && prev != Class::Punct => {
                let _ = start;
            }
            Some((_, start)) => {
                out.push((&s[start..idx], start, idx));
                cur = Some((cl, idx));
            }
        }
    }
    if let Some((_, start)) = cur {
        out.push((&s[start..], start, s.len()));
    }
    out
}

fn coalesce_unkept_spans(toks: &[(&str, usize, usize)], keep: &[bool]) -> Vec<DiffSpan> {
    let mut spans: Vec<DiffSpan> = Vec::new();
    for (i, &(_, start, end)) in toks.iter().enumerate() {
        if keep[i] || start >= end {
            continue;
        }
        let (s, e) = (start as u32, end as u32);
        if let Some(last) = spans.last_mut() {
            if last.end == s {
                last.end = e;
                continue;
            }
        }
        spans.push(DiffSpan { start: s, end: e });
    }
    spans
}

fn bounds_span(toks: &[(&str, usize, usize)]) -> Vec<DiffSpan> {
    match (toks.first(), toks.last()) {
        (Some(&(_, start, _)), Some(&(_, _, end))) if start < end => {
            vec![DiffSpan { start: start as u32, end: end as u32 }]
        }
        _ => Vec::new(),
    }
}

/// Paginates and optionally filters whitespace-only hunks from a cached [`FileDiff`].
pub fn slice_file_diff(
    src: &FileDiff,
    ignore_whitespace: bool,
    cursor: Option<&str>,
    limit: Option<usize>,
) -> Result<FileDiff, String> {
    let start = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            raw.parse::<usize>().map_err(|_| format!("invalid file_diff cursor '{raw}'"))?
        }
        None => 0,
    };
    let filtered: Vec<DiffHunk> = src
        .hunks
        .iter()
        .filter(|h| !ignore_whitespace || !h.whitespace_only)
        .cloned()
        .collect();
    if start >= filtered.len() {
        return Ok(FileDiff {
            hunks: Vec::new(),
            next_cursor: None,
            has_more: false,
            ..src.clone()
        });
    }
    let page_len = limit.unwrap_or(filtered.len()).max(1);
    let end = start.saturating_add(page_len).min(filtered.len());
    let has_more = end < filtered.len();
    Ok(FileDiff {
        hunks: filtered[start..end].to_vec(),
        next_cursor: has_more.then(|| end.to_string()),
        has_more,
        ..src.clone()
    })
}
