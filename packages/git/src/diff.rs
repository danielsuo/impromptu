//! Pure unified-diff parser, deterministic hashing, file classification,
//! `orphan_dist_only` / collapse policy, bounded intra-line spans, MIME sniffing,
//! and `git blame --porcelain` parsing.

use crate::contract::{
    BlameSpan, DiffHunk, DiffLine, DiffLineKind, DiffSpan, FileCategory, FileDiffMeta, FileStatus,
    SnapshotStats, TruncationInfo, COLLAPSE_FILE_BYTES, COLLAPSE_FILE_CHANGED_LINES,
    MAX_DIFF_LINE_BYTES, MAX_INTRALINE_CHARS, MIN_INTRALINE_SIMILARITY,
};
use crate::validate::{is_git_oid, truncate_utf8};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const BINARY_SNIFF_BYTES: usize = 8_000;
const MAX_INTRALINE_TOKENS: usize = 256;
const ALLOWED_UI_DIST_FILES: &[&str] = &[
    "asset_manifest.json",
    "boot.css",
    "boot.js",
    "shell.html",
    "shell_boot.js",
    "theme.css",
    "custom-elements.json",
    "llms.txt",
];

/// Parsed file diff preserving raw patch bytes for deterministic hashing and
/// `patch_delta` interdiffs.
#[derive(Debug, Clone)]
pub struct ParsedFile {
    pub meta: FileDiffMeta,
    pub hunks: Vec<DiffHunk>,
    pub raw_patch: Vec<u8>,
    pub is_binary: bool,
}

/// Complete parsed diff with canonical sorted files, stats, and `snapshot_hash`.
#[derive(Debug, Clone)]
pub struct ParsedDiff {
    pub files: Vec<ParsedFile>,
    pub stats: SnapshotStats,
    pub snapshot_hash: String,
    pub truncated: Option<TruncationInfo>,
    pub indexed_bytes: u64,
}

/// Options controlling unified diff parsing and large-diff caps.
#[derive(Debug, Clone)]
pub struct ParseOptions<'a> {
    pub max_files: usize,
    pub max_bytes: usize,
    pub include_lines: bool,
    pub plugin_roots: &'a [&'a str],
    pub input_truncated: bool,
    pub total_files_hint: Option<u32>,
    pub base_rev: Option<&'a str>,
    pub conflicted_paths: &'a BTreeSet<String>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Returns `true` when `mime` is a safe inline raster image (never SVG/HTML).
pub fn is_safe_inline_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Returns `true` when `bytes` looks binary (contains NUL in the first 8,000 bytes).
pub fn looks_binary(bytes: &[u8]) -> bool {
    let end = bytes.len().min(BINARY_SNIFF_BYTES);
    bytes[..end].contains(&0)
}

fn sniff_raster_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    None
}

/// Determines `(mime_type, safe_inline_image)` from optional content bytes and path.
/// When `bytes` is provided, raster image MIME types require matching magic bytes
/// so spoofed extensions are never marked `safe_inline_image = true`.
pub fn detect_mime(path: &str, bytes: Option<&[u8]>) -> (String, bool) {
    if let Some(data) = bytes {
        if let Some(img) = sniff_raster_mime(data) {
            return (img.to_string(), true);
        }
        if data.starts_with(b"%PDF-") {
            return ("application/pdf".to_string(), false);
        }
        if data.starts_with(b"\0asm") {
            return ("application/wasm".to_string(), false);
        }
        if data.starts_with(&[0x1f, 0x8b]) {
            return ("application/gzip".to_string(), false);
        }
        if data.starts_with(b"PK\x03\x04") {
            return ("application/zip".to_string(), false);
        }
    }
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" if bytes.is_none() => "image/png",
        "jpg" | "jpeg" if bytes.is_none() => "image/jpeg",
        "gif" if bytes.is_none() => "image/gif",
        "webp" if bytes.is_none() => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "ico" => "image/x-icon",
        _ => match bytes {
            Some(data) if !looks_binary(data) && std::str::from_utf8(data).is_ok() => "text/plain",
            _ => "application/octet-stream",
        },
    };
    let safe = bytes.is_some() && is_safe_inline_image(mime);
    (mime.to_string(), safe)
}

/// Maps a repository-relative path to an optional syntax-highlighting language hint.
pub fn detect_language(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    let lang = match ext.as_deref() {
        Some("rs") => "rust",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("jsx") => "jsx",
        Some("py" | "pyi") => "python",
        Some("go") => "go",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hh") => "cpp",
        Some("lean") => "lean",
        Some("java") => "java",
        Some("kt" | "kts") => "kotlin",
        Some("swift") => "swift",
        Some("sh" | "bash" | "zsh") => "bash",
        Some("css") => "css",
        Some("html" | "htm") => "html",
        Some("svg" | "xml") => "xml",
        Some("json" | "json5" | "jsonc") => "json",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("md" | "markdown" | "mdx") => "markdown",
        Some("sql") => "sql",
        Some("bzl" | "bazel") => "starlark",
        Some("proto") => "protobuf",
        Some("diff" | "patch") => "diff",
        _ => match name {
            "BUILD" | "BUILD.bazel" | "WORKSPACE" | "MODULE.bazel" => "starlark",
            "Makefile" => "makefile",
            "Dockerfile" => "dockerfile",
            _ => return None,
        },
    };
    Some(lang.to_string())
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('\\')
        && !seg.chars().any(char::is_control)
}

fn ui_root_tail_segments<'a>(rel_path: &'a str, plugin_roots: &[&str]) -> Option<Vec<&'a str>> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\0')
        || rel_path.contains('\\')
    {
        return None;
    }
    let segs: Vec<&str> = rel_path.split('/').collect();
    if segs
        .iter()
        .any(|s| !is_safe_segment(s) || matches!(*s, "node_modules" | "target"))
    {
        return None;
    }
    if segs.len() >= 3 && segs[0] == "clients" && segs[1] == "web" {
        return Some(segs[2..].to_vec());
    }
    for prefix in plugin_roots {
        if prefix.is_empty() || !prefix.split('/').all(is_safe_segment) {
            continue;
        }
        let Some(after) = rel_path
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix('/'))
        else {
            continue;
        };
        let (plugin, rest) = after.split_once('/')?;
        if !is_safe_segment(plugin) || plugin.starts_with('.') {
            return None;
        }
        let ui_rest = rest.strip_prefix("ui/")?;
        let tail: Vec<&str> = ui_rest.split('/').collect();
        return (!tail.is_empty()).then_some(tail);
    }
    None
}

/// Returns `true` when `rel_path` matches generated frontend `dist/` outputs
/// (`clients/web/dist/**`, `clients/web/*/dist/**`, `<plugin_root>/*/ui/dist/**`, and
/// `asset_manifest.json`), aligned with `specs/diff-mode.md` §6.1.
pub fn is_generated_frontend_output(rel_path: &str, plugin_roots: &[&str]) -> bool {
    let Some(after_ui) = ui_root_tail_segments(rel_path, plugin_roots) else {
        return false;
    };
    let Some((&file_name, dirs)) = after_ui.split_last() else {
        return false;
    };
    if dirs
        .iter()
        .any(|d| matches!(*d, "tests" | "__tests__" | "src" | "scripts" | "tools"))
    {
        return false;
    }
    let dist_count = dirs.iter().filter(|d| **d == "dist").count();
    if dist_count > 1 {
        return false;
    }
    if file_name == "asset_manifest.json" {
        return true;
    }
    if rel_path
        .strip_prefix("clients/web/dist/")
        .is_some_and(|name| ALLOWED_UI_DIST_FILES.contains(&name))
    {
        return true;
    }
    if dist_count != 1 {
        return false;
    }
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && matches!(ext.to_ascii_lowercase().as_str(), "js" | "css" | "map")
}

fn is_frontend_test_segments(segments: &[&str]) -> bool {
    if segments.iter().any(|s| matches!(*s, "tests" | "__tests__")) {
        return true;
    }
    let Some(name) = segments.last() else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    [".ts", ".tsx", ".mts", ".js", ".mjs"].iter().any(|ext| {
        lower
            .strip_suffix(ext)
            .is_some_and(|stem| stem.ends_with(".test") || stem.ends_with(".spec"))
    })
}

fn is_hand_authored_ui_source(rel_path: &str, plugin_roots: &[&str]) -> bool {
    if is_generated_frontend_output(rel_path, plugin_roots) || rel_path.starts_with("clients/web/src/") {
        return false;
    }
    let Some(after_ui) = ui_root_tail_segments(rel_path, plugin_roots) else {
        return false;
    };
    if is_frontend_test_segments(&after_ui) {
        return false;
    }
    let Some((&file_name, dirs)) = after_ui.split_last() else {
        return false;
    };
    if dirs
        .iter()
        .any(|d| matches!(*d, "dist" | "scripts" | "tools"))
    {
        return false;
    }
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "ts" | "tsx" | "mts" | "js" | "mjs" | "css" | "html" | "svg" | "webmanifest"
        )
}

fn is_special_mode(mode: Option<&str>) -> bool {
    mode.is_some_and(|m| !matches!(m, "100644" | "100755"))
}

fn line_has_generated_marker(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("code generated by")
        || lower.contains("@generated")
        || lower.contains("automatically generated")
        || (lower.contains("do not edit") && lower.contains("generated"))
}

/// Classifies a repository-relative path into its canonical [`FileCategory`].
pub fn classify_file(
    path: &str,
    is_binary: bool,
    has_generated_header: bool,
    plugin_roots: &[&str],
) -> FileCategory {
    let segs: Vec<&str> = path.split('/').collect();
    let name = segs.last().copied().unwrap_or(path);
    let dirs = &segs[..segs.len().saturating_sub(1)];
    let lower_name = name.to_ascii_lowercase();
    let ext = lower_name
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or_default();

    if matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return FileCategory::Image;
    }
    if is_binary {
        return FileCategory::Binary;
    }
    if matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "Pipfile.lock"
            | "poetry.lock"
            | "uv.lock"
            | "Gemfile.lock"
            | "composer.lock"
            | "go.sum"
            | "flake.lock"
            | "mix.lock"
            | "pubspec.lock"
            | "Podfile.lock"
            | "lake-manifest.json"
    ) {
        return FileCategory::Lockfile;
    }
    if dirs
        .iter()
        .any(|d| matches!(*d, "vendor" | "vendored" | "third_party" | "node_modules"))
    {
        return FileCategory::Vendored;
    }
    if is_generated_frontend_output(path, plugin_roots)
        || has_generated_header
        || [
            ".pb.go",
            ".pb.cc",
            ".pb.h",
            ".pb.rs",
            ".pb.ts",
            "_pb2.py",
            "_pb2.pyi",
            ".generated.ts",
            ".generated.js",
            ".generated.rs",
            ".gen.go",
            ".gen.rs",
            ".min.js",
            ".min.css",
        ]
        .iter()
        .any(|suf| lower_name.ends_with(suf))
    {
        return FileCategory::Generated;
    }
    if is_test_path(dirs, name, &lower_name) {
        return FileCategory::Test;
    }
    if name != "CMakeLists.txt"
        && (matches!(
            ext,
            "md" | "markdown" | "mdx" | "rst" | "adoc" | "asciidoc" | "txt"
        ) || matches!(
            name,
            "README" | "LICENSE" | "CHANGELOG" | "CONTRIBUTING" | "AUTHORS" | "NOTICE" | "COPYING"
        ))
    {
        return FileCategory::Doc;
    }
    if matches!(
        ext,
        "toml"
            | "yaml"
            | "yml"
            | "json"
            | "json5"
            | "jsonc"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "bzl"
            | "bazel"
            | "nix"
            | "xml"
            | "properties"
    ) || matches!(
        name,
        "BUILD"
            | "BUILD.bazel"
            | "WORKSPACE"
            | "MODULE.bazel"
            | "Makefile"
            | "CMakeLists.txt"
            | "Dockerfile"
            | "Justfile"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".git-blame-ignore-revs"
            | ".editorconfig"
    ) {
        return FileCategory::Config;
    }
    FileCategory::Source
}

fn is_test_path(dirs: &[&str], name: &str, lower_name: &str) -> bool {
    if dirs
        .iter()
        .any(|d| matches!(*d, "test" | "tests" | "__tests__" | "testdata"))
    {
        return true;
    }
    if lower_name == "tests.rs"
        || name.ends_with("Test.java")
        || name.ends_with("Test.kt")
        || name.ends_with("Tests.swift")
    {
        return true;
    }
    if let Some((stem, _ext)) = lower_name.rsplit_once('.') {
        return stem.ends_with("_test")
            || stem.starts_with("test_")
            || stem.ends_with(".test")
            || stem.ends_with(".spec");
    }
    false
}

/// Parses a unified `--git` diff into a canonicalized [`ParsedDiff`].
pub fn parse_unified_diff(raw: &[u8], opts: &ParseOptions<'_>) -> ParsedDiff {
    let mut byte_truncated = opts.input_truncated;
    let slice = if raw.len() > opts.max_bytes {
        byte_truncated = true;
        &raw[..opts.max_bytes]
    } else {
        raw
    };

    let mut files: Vec<ParsedFile> = Vec::new();
    let mut cur: Option<FileBuilder> = None;
    let mut file_truncated = false;
    let mut extra_file_headers: u32 = 0;

    let mut pos = 0;
    while pos < slice.len() {
        let nl = slice[pos..].iter().position(|&b| b == b'\n');
        let (line_end, next_pos, complete) = match nl {
            Some(off) => (pos + off, pos + off + 1, true),
            None => (slice.len(), slice.len(), !byte_truncated),
        };
        let raw_line = &slice[pos..line_end];
        let raw_with_nl = &slice[pos..next_pos];
        pos = next_pos;

        if !complete {
            break;
        }

        if file_truncated {
            if raw_line.starts_with(b"diff --git ")
                || raw_line.starts_with(b"diff --cc ")
                || raw_line.starts_with(b"diff --combined ")
                || raw_line.starts_with(b"* Unmerged path ")
            {
                extra_file_headers = extra_file_headers.saturating_add(1);
            }
            continue;
        }

        if let Some(ref mut fb) = cur {
            if fb.consume_hunk_line(raw_line, raw_with_nl, opts.include_lines) {
                continue;
            }
        }

        if let Some(rest) = raw_line.strip_prefix(b"diff --git ") {
            if let Some(done) = cur.take() {
                files.push(done.finish(opts));
            }
            if files.len() >= opts.max_files {
                file_truncated = true;
                extra_file_headers = 1;
                continue;
            }
            let (old_p, new_p) = parse_diff_git_header(rest);
            let mut fb = FileBuilder::new(old_p, new_p);
            fb.raw_patch.extend_from_slice(raw_with_nl);
            cur = Some(fb);
            continue;
        }

        if let Some(rest) = raw_line
            .strip_prefix(b"diff --cc ")
            .or_else(|| raw_line.strip_prefix(b"diff --combined "))
        {
            if let Some(done) = cur.take() {
                files.push(done.finish(opts));
            }
            if files.len() >= opts.max_files {
                file_truncated = true;
                extra_file_headers = 1;
                continue;
            }
            let p = decode_git_path(rest);
            let mut fb = FileBuilder::new(p.clone(), p);
            fb.status_hint = Some(FileStatus::Conflicted);
            fb.raw_patch.extend_from_slice(raw_with_nl);
            cur = Some(fb);
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix(b"* Unmerged path ") {
            if let Some(done) = cur.take() {
                files.push(done.finish(opts));
            }
            if files.len() >= opts.max_files {
                file_truncated = true;
                extra_file_headers = 1;
                continue;
            }
            let p = decode_git_path(rest);
            let mut fb = FileBuilder::new(p.clone(), p);
            fb.status_hint = Some(FileStatus::Conflicted);
            fb.raw_patch.extend_from_slice(raw_with_nl);
            cur = Some(fb);
            continue;
        }

        if let Some(ref mut fb) = cur {
            fb.consume_header_line(raw_line, raw_with_nl, opts.include_lines);
        }
    }

    if let Some(mut done) = cur.take() {
        if byte_truncated {
            // Drop an incomplete trailing hunk cut off by the byte cap so we
            // never emit partial hunks with mismatched line counts.
            if done.active_hunk.as_ref().is_some_and(|h| !h.is_complete()) {
                done.active_hunk = None;
                done.raw_patch.truncate(done.active_hunk_raw_start);
            }
        }
        files.push(done.finish(opts));
    }

    let truncation_reason = if byte_truncated {
        Some("max_patch_bytes")
    } else if file_truncated {
        Some("max_manifest_files")
    } else {
        None
    };
    let total_hint = opts.total_files_hint.or_else(|| {
        file_truncated.then_some((files.len() as u32).saturating_add(extra_file_headers))
    });

    finalize_parsed_diff(
        files,
        slice.len() as u64,
        truncation_reason.map(str::to_string),
        total_hint,
        opts,
    )
}

/// Finalizes a collection of [`ParsedFile`] entries (e.g. after merging untracked
/// or conflicted files): deduplicates/sorts, computes `SnapshotStats`,
/// `orphan_dist_only`, `collapsed_reason`, and canonical `snapshot_hash`.
pub fn finalize_parsed_diff(
    mut files: Vec<ParsedFile>,
    indexed_bytes: u64,
    mut truncation_reason: Option<String>,
    total_files_hint: Option<u32>,
    opts: &ParseOptions<'_>,
) -> ParsedDiff {
    let mut seen: BTreeSet<String> = files.iter().map(|f| f.meta.path.clone()).collect();
    for conflicted in opts.conflicted_paths {
        if !seen.insert(conflicted.clone()) {
            continue;
        }
        if files.len() >= opts.max_files {
            truncation_reason.get_or_insert_with(|| "max_manifest_files".to_string());
            break;
        }
        let raw = format!("* Unmerged path {conflicted}\n").into_bytes();
        let category = classify_file(conflicted, false, false, opts.plugin_roots);
        let file_hash =
            compute_file_hash(conflicted, None, FileStatus::Conflicted, None, None, &raw);
        files.push(ParsedFile {
            meta: FileDiffMeta {
                path: conflicted.clone(),
                old_path: None,
                status: FileStatus::Conflicted,
                category,
                added: 0,
                deleted: 0,
                hunk_ids: Vec::new(),
                file_hash,
                size_bytes: 0,
                is_file_only: true,
                collapsed_reason: None,
                old_mode: None,
                new_mode: None,
                external_url: None,
            },
            hunks: Vec::new(),
            raw_patch: raw,
            is_binary: false,
        });
    }

    for f in &mut files {
        if opts.conflicted_paths.contains(&f.meta.path) && f.meta.status != FileStatus::Conflicted {
            f.meta.status = FileStatus::Conflicted;
            f.meta.file_hash = compute_file_hash(
                &f.meta.path,
                f.meta.old_path.as_deref(),
                f.meta.status,
                f.meta.old_mode.as_deref(),
                f.meta.new_mode.as_deref(),
                &f.raw_patch,
            );
        }
    }

    files.sort_by(|a, b| {
        a.meta
            .path
            .cmp(&b.meta.path)
            .then_with(|| a.meta.old_path.cmp(&b.meta.old_path))
    });

    if files.len() > opts.max_files {
        files.truncate(opts.max_files);
        truncation_reason.get_or_insert_with(|| "max_manifest_files".to_string());
    }

    let mut stats = SnapshotStats {
        files: files.len() as u32,
        ..SnapshotStats::default()
    };
    let mut has_generated_dist = false;
    let mut has_ui_source = false;

    for f in &files {
        let m = &f.meta;
        let changed = m.added.saturating_add(m.deleted);
        stats.hunks = stats.hunks.saturating_add(m.hunk_ids.len() as u32);
        if m.is_file_only {
            stats.file_only = stats.file_only.saturating_add(1);
        }
        stats.added = stats.added.saturating_add(m.added);
        stats.deleted = stats.deleted.saturating_add(m.deleted);
        if m.category == FileCategory::Generated {
            stats.generated_lines = stats.generated_lines.saturating_add(changed);
        }
        let special =
            is_special_mode(m.old_mode.as_deref()) || is_special_mode(m.new_mode.as_deref());
        if !f.is_binary
            && !special
            && m.old_path.is_none()
            && is_generated_frontend_output(&m.path, opts.plugin_roots)
        {
            has_generated_dist = true;
        } else if !f.is_binary
            && !special
            && changed > 0
            && is_hand_authored_ui_source(&m.path, opts.plugin_roots)
        {
            has_ui_source = true;
        }
    }
    stats.orphan_dist_only = has_generated_dist && !has_ui_source;

    for f in &mut files {
        f.meta.collapsed_reason = compute_collapsed_reason(&f.meta, stats.orphan_dist_only);
    }

    let truncated = truncation_reason.map(|reason| {
        let total = total_files_hint.map(|n| n as usize);
        let indexed_files = files.len();
        let omitted_files =
            total.and_then(|t| t.checked_sub(indexed_files)).filter(|&n| n > 0);
        TruncationInfo {
            reason,
            max_files: opts.max_files,
            max_bytes: opts.max_bytes as u64,
            indexed_files,
            indexed_bytes,
            total_files: total,
            omitted_files,
        }
    });

    let snapshot_hash = compute_snapshot_hash(opts.base_rev, &files, truncated.is_some());
    ParsedDiff {
        files,
        stats,
        snapshot_hash,
        truncated,
        indexed_bytes,
    }
}

fn compute_collapsed_reason(meta: &FileDiffMeta, orphan_dist_only: bool) -> Option<String> {
    if orphan_dist_only || meta.status == FileStatus::Conflicted {
        return None;
    }
    match meta.category {
        FileCategory::Generated => return Some("generated".to_string()),
        FileCategory::Lockfile => return Some("lockfile".to_string()),
        FileCategory::Vendored => return Some("vendored".to_string()),
        _ => {}
    }
    if meta.added.saturating_add(meta.deleted) > COLLAPSE_FILE_CHANGED_LINES {
        return Some("large_line_count".to_string());
    }
    if meta.size_bytes > COLLAPSE_FILE_BYTES {
        return Some("large_file_bytes".to_string());
    }
    None
}

pub fn compute_file_hash(
    path: &str,
    old_path: Option<&str>,
    status: FileStatus,
    old_mode: Option<&str>,
    new_mode: Option<&str>,
    raw_patch: &[u8],
) -> String {
    let mut h = Sha256::new();
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(old_path.unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(status.as_str().as_bytes());
    h.update(b"\0");
    h.update(old_mode.unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(new_mode.unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(raw_patch);
    hex::encode(h.finalize())
}

/// Computes `sha256:<64hex>` over `base_rev`, canonical sorted paths, modes,
/// statuses, and raw patch bytes.
pub fn compute_snapshot_hash(
    base_rev: Option<&str>,
    files: &[ParsedFile],
    truncated: bool,
) -> String {
    let mut h = Sha256::new();
    h.update(b"impromptu-diff-snapshot-v1\0");
    h.update(base_rev.unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(if truncated { b"1\0" } else { b"0\0" });
    for f in files {
        let m = &f.meta;
        h.update(m.path.as_bytes());
        h.update(b"\0");
        h.update(m.old_path.as_deref().unwrap_or("").as_bytes());
        h.update(b"\0");
        h.update(m.status.as_str().as_bytes());
        h.update(b"\0");
        h.update(m.old_mode.as_deref().unwrap_or("").as_bytes());
        h.update(b"\0");
        h.update(m.new_mode.as_deref().unwrap_or("").as_bytes());
        h.update(b"\0");
        h.update((f.raw_patch.len() as u64).to_le_bytes());
        h.update(&f.raw_patch);
        h.update(b"\0");
    }
    format!("sha256:{}", hex::encode(h.finalize()))
}

/// Synthesizes a [`ParsedFile`] for a non-ignored untracked file without
/// touching `.git/index` or spawning a per-file `git` process.
pub fn build_untracked_file(
    rel_posix: &str,
    mode: &str,
    bytes: &[u8],
    size_bytes: u64,
    include_lines: bool,
    plugin_roots: &[&str],
) -> ParsedFile {
    let is_binary = mode != "120000" && looks_binary(bytes);
    let mut raw_patch = Vec::new();
    raw_patch.extend_from_slice(
        format!("diff --git a/{rel_posix} b/{rel_posix}\nnew file mode {mode}\n").as_bytes(),
    );

    if is_binary {
        let digest = sha256_hex(bytes);
        raw_patch.extend_from_slice(
            format!(
                "index 0000000..{}\nBinary files /dev/null and b/{rel_posix} differ\n",
                &digest[..16]
            )
            .as_bytes(),
        );
        let category = classify_file(rel_posix, true, false, plugin_roots);
        let file_hash = compute_file_hash(
            rel_posix,
            None,
            FileStatus::Added,
            None,
            Some(mode),
            &raw_patch,
        );
        return ParsedFile {
            meta: FileDiffMeta {
                path: rel_posix.to_string(),
                old_path: None,
                status: FileStatus::Added,
                category,
                added: 0,
                deleted: 0,
                hunk_ids: Vec::new(),
                file_hash,
                size_bytes,
                is_file_only: true,
                collapsed_reason: None,
                old_mode: None,
                new_mode: Some(mode.to_string()),
                external_url: None,
            },
            hunks: Vec::new(),
            raw_patch,
            is_binary: true,
        };
    }

    if bytes.is_empty() {
        let category = classify_file(rel_posix, false, false, plugin_roots);
        let file_hash = compute_file_hash(
            rel_posix,
            None,
            FileStatus::Added,
            None,
            Some(mode),
            &raw_patch,
        );
        return ParsedFile {
            meta: FileDiffMeta {
                path: rel_posix.to_string(),
                old_path: None,
                status: FileStatus::Added,
                category,
                added: 0,
                deleted: 0,
                hunk_ids: Vec::new(),
                file_hash,
                size_bytes: 0,
                is_file_only: true,
                collapsed_reason: None,
                old_mode: None,
                new_mode: Some(mode.to_string()),
                external_url: None,
            },
            hunks: Vec::new(),
            raw_patch,
            is_binary: false,
        };
    }

    let ends_with_nl = bytes.ends_with(b"\n");
    let body_slice = if ends_with_nl {
        &bytes[..bytes.len() - 1]
    } else {
        bytes
    };
    let line_slices: Vec<&[u8]> = body_slice.split(|&b| b == b'\n').collect();
    let count = line_slices.len() as u32;
    let span_hdr = if count == 1 {
        "@@ -0,0 +1 @@\n".to_string()
    } else {
        format!("@@ -0,0 +1,{count} @@\n")
    };
    raw_patch.extend_from_slice(format!("--- /dev/null\n+++ b/{rel_posix}\n{span_hdr}").as_bytes());

    let mut hb = HunkBuilder::new(0, 0, 1, count, None);
    let mut has_generated_header = false;
    for (idx, line) in line_slices.iter().enumerate() {
        if idx < 8 {
            let sample = String::from_utf8_lossy(&line[..line.len().min(512)]);
            if line_has_generated_marker(&sample) {
                has_generated_header = true;
            }
        }
        let mut raw_line = Vec::with_capacity(line.len() + 2);
        raw_line.push(b'+');
        raw_line.extend_from_slice(line);
        raw_line.push(b'\n');
        raw_patch.extend_from_slice(&raw_line);
        hb.push_line(b'+', line, &raw_line, include_lines);
    }
    if !ends_with_nl {
        let marker = b"\\ No newline at end of file\n";
        raw_patch.extend_from_slice(marker);
        hb.raw_body.extend_from_slice(marker);
    }
    let hunk = hb.finish(rel_posix, include_lines);
    let hunk_ids = vec![hunk.hunk_id.clone()];
    let category = classify_file(rel_posix, false, has_generated_header, plugin_roots);
    let file_hash = compute_file_hash(
        rel_posix,
        None,
        FileStatus::Added,
        None,
        Some(mode),
        &raw_patch,
    );
    ParsedFile {
        meta: FileDiffMeta {
            path: rel_posix.to_string(),
            old_path: None,
            status: FileStatus::Added,
            category,
            added: count,
            deleted: 0,
            hunk_ids,
            file_hash,
            size_bytes,
            is_file_only: false,
            collapsed_reason: None,
            old_mode: None,
            new_mode: Some(mode.to_string()),
            external_url: None,
        },
        hunks: if include_lines {
            vec![hunk]
        } else {
            Vec::new()
        },
        raw_patch,
        is_binary: false,
    }
}

/// Strips volatile `diff --git` and (for text patches) `index <oid>..<oid>`
/// lines from a per-file patch so `patch_delta` interdiffs focus on substantive
/// changes while preserving binary blob OID differences.
pub fn normalize_patch_for_delta(raw_patch: &[u8], is_binary: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw_patch.len());
    for line in raw_patch.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") || (!is_binary && line.starts_with(b"index ")) {
            continue;
        }
        out.extend_from_slice(line);
    }
    out
}

/// Formats a single raw line into `(text, truncated, full_bytes)` capped at 4,096 bytes.
pub fn format_bounded_line(payload: &[u8]) -> (String, bool, Option<u64>) {
    if payload.len() <= MAX_DIFF_LINE_BYTES {
        return (String::from_utf8_lossy(payload).into_owned(), false, None);
    }
    let mut end = MAX_DIFF_LINE_BYTES;
    if let Err(err) = std::str::from_utf8(&payload[..end]) {
        if err.error_len().is_none() {
            end = err.valid_up_to();
        }
    }
    let lossy = String::from_utf8_lossy(&payload[..end]).into_owned();
    let (trimmed, _) = truncate_utf8(lossy, MAX_DIFF_LINE_BYTES);
    (trimmed, true, Some(payload.len() as u64))
}

struct FileBuilder {
    old_path: String,
    new_path: String,
    status_hint: Option<FileStatus>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    is_binary: bool,
    has_generated_header: bool,
    in_binary_patch: bool,
    seen_hunk: bool,
    added: u64,
    deleted: u64,
    hunk_ids: Vec<String>,
    hunks: Vec<DiffHunk>,
    active_hunk: Option<HunkBuilder>,
    active_hunk_raw_start: usize,
    raw_patch: Vec<u8>,
}

impl FileBuilder {
    fn new(old_path: String, new_path: String) -> Self {
        Self {
            old_path,
            new_path,
            status_hint: None,
            old_mode: None,
            new_mode: None,
            is_binary: false,
            has_generated_header: false,
            in_binary_patch: false,
            seen_hunk: false,
            added: 0,
            deleted: 0,
            hunk_ids: Vec::new(),
            hunks: Vec::new(),
            active_hunk: None,
            active_hunk_raw_start: 0,
            raw_patch: Vec::new(),
        }
    }

    fn effective_path(&self) -> &str {
        if self.new_path.is_empty() {
            &self.old_path
        } else {
            &self.new_path
        }
    }

    fn flush_hunk(&mut self, include_lines: bool) {
        if let Some(hb) = self.active_hunk.take() {
            self.added = self.added.saturating_add(u64::from(hb.added));
            self.deleted = self.deleted.saturating_add(u64::from(hb.deleted));
            let path = self.effective_path().to_string();
            let hunk = hb.finish(&path, include_lines);
            self.hunk_ids.push(hunk.hunk_id.clone());
            if include_lines {
                self.hunks.push(hunk);
            }
        }
    }

    fn consume_hunk_line(
        &mut self,
        raw_line: &[u8],
        raw_with_nl: &[u8],
        include_lines: bool,
    ) -> bool {
        let Some(ref mut hb) = self.active_hunk else {
            return false;
        };
        if raw_line.starts_with(b"\\ ") {
            hb.raw_body.extend_from_slice(raw_with_nl);
            self.raw_patch.extend_from_slice(raw_with_nl);
            return true;
        }
        if hb.is_complete() {
            self.flush_hunk(include_lines);
            return false;
        }
        let (prefix, payload) = match raw_line.first().copied() {
            Some(b'+') if hb.new_rem > 0 => (b'+', &raw_line[1..]),
            Some(b'-') if hb.old_rem > 0 => (b'-', &raw_line[1..]),
            Some(b' ') if hb.old_rem > 0 && hb.new_rem > 0 => (b' ', &raw_line[1..]),
            None if hb.old_rem > 0 && hb.new_rem > 0 => (b' ', &[][..]),
            _ => {
                self.flush_hunk(include_lines);
                return false;
            }
        };
        if matches!(prefix, b'+' | b' ') && hb.cur_new <= 8 {
            let sample = String::from_utf8_lossy(&payload[..payload.len().min(512)]);
            if line_has_generated_marker(&sample) {
                self.has_generated_header = true;
            }
        }
        hb.push_line(prefix, payload, raw_with_nl, include_lines);
        self.raw_patch.extend_from_slice(raw_with_nl);
        true
    }

    fn consume_header_line(&mut self, raw_line: &[u8], raw_with_nl: &[u8], include_lines: bool) {
        if let Some(parsed) = parse_hunk_header(raw_line) {
            self.flush_hunk(include_lines);
            self.seen_hunk = true;
            self.in_binary_patch = false;
            self.active_hunk_raw_start = self.raw_patch.len();
            self.raw_patch.extend_from_slice(raw_with_nl);
            self.active_hunk = Some(HunkBuilder::new(
                parsed.0, parsed.1, parsed.2, parsed.3, parsed.4,
            ));
            return;
        }
        if self.seen_hunk {
            // Trailing non-hunk lines after a completed hunk (e.g. format-patch
            // signature or `base-commit:`) do not belong to the file patch.
            return;
        }
        if self.in_binary_patch {
            self.raw_patch.extend_from_slice(raw_with_nl);
            return;
        }
        if let Some(rest) = raw_line.strip_prefix(b"old mode ") {
            self.old_mode = Some(trim_ascii(rest));
        } else if let Some(rest) = raw_line.strip_prefix(b"new mode ") {
            self.new_mode = Some(trim_ascii(rest));
        } else if let Some(rest) = raw_line.strip_prefix(b"new file mode ") {
            self.new_mode = Some(trim_ascii(rest));
            self.status_hint = Some(FileStatus::Added);
        } else if let Some(rest) = raw_line.strip_prefix(b"deleted file mode ") {
            self.old_mode = Some(trim_ascii(rest));
            self.status_hint = Some(FileStatus::Deleted);
        } else if let Some(rest) = raw_line.strip_prefix(b"rename from ") {
            self.old_path = decode_git_path(rest);
            self.status_hint = Some(FileStatus::Renamed);
        } else if let Some(rest) = raw_line.strip_prefix(b"rename to ") {
            self.new_path = decode_git_path(rest);
            self.status_hint = Some(FileStatus::Renamed);
        } else if let Some(rest) = raw_line.strip_prefix(b"copy from ") {
            self.old_path = decode_git_path(rest);
            self.status_hint = Some(FileStatus::Copied);
        } else if let Some(rest) = raw_line.strip_prefix(b"copy to ") {
            self.new_path = decode_git_path(rest);
            self.status_hint = Some(FileStatus::Copied);
        } else if let Some(rest) = raw_line.strip_prefix(b"index ") {
            let text = trim_ascii(rest);
            if let Some((_oids, mode)) = text.split_once(' ') {
                let m = mode.trim().to_string();
                if self.old_mode.is_none() {
                    self.old_mode = Some(m.clone());
                }
                if self.new_mode.is_none() {
                    self.new_mode = Some(m);
                }
            }
        } else if let Some(rest) = raw_line.strip_prefix(b"--- ") {
            let p = decode_git_path(strip_trailing_tab(rest));
            if p == "/dev/null" {
                self.status_hint.get_or_insert(FileStatus::Added);
            } else if let Some(stripped) = p.strip_prefix("a/") {
                self.old_path = stripped.to_string();
            }
        } else if let Some(rest) = raw_line.strip_prefix(b"+++ ") {
            let p = decode_git_path(strip_trailing_tab(rest));
            if p == "/dev/null" {
                self.status_hint.get_or_insert(FileStatus::Deleted);
            } else if let Some(stripped) = p.strip_prefix("b/") {
                self.new_path = stripped.to_string();
            }
        } else if raw_line.starts_with(b"Binary files ") && raw_line.ends_with(b" differ") {
            self.is_binary = true;
        } else if raw_line == b"GIT binary patch" {
            self.is_binary = true;
            self.in_binary_patch = true;
        } else if !(raw_line.starts_with(b"similarity index ")
            || raw_line.starts_with(b"dissimilarity index ")
            || raw_line.starts_with(b"mode "))
        {
            return;
        }
        self.raw_patch.extend_from_slice(raw_with_nl);
    }

    fn finish(mut self, opts: &ParseOptions<'_>) -> ParsedFile {
        self.flush_hunk(opts.include_lines);
        let path = self.effective_path().to_string();
        let status = if let Some(st) = self.status_hint {
            st
        } else if self.old_mode.is_some()
            && self.new_mode.is_some()
            && self.old_mode != self.new_mode
            && !self.is_binary
            && self.hunk_ids.is_empty()
        {
            FileStatus::ModeOnly
        } else {
            FileStatus::Modified
        };
        let old_path = (matches!(status, FileStatus::Renamed | FileStatus::Copied)
            && self.old_path != path)
            .then_some(self.old_path);
        let category = classify_file(
            &path,
            self.is_binary,
            self.has_generated_header,
            opts.plugin_roots,
        );
        let file_hash = compute_file_hash(
            &path,
            old_path.as_deref(),
            status,
            self.old_mode.as_deref(),
            self.new_mode.as_deref(),
            &self.raw_patch,
        );
        let is_file_only = self.hunk_ids.is_empty();
        let size_bytes = self.raw_patch.len() as u64;
        ParsedFile {
            meta: FileDiffMeta {
                path,
                old_path,
                status,
                category,
                added: self.added.min(u64::from(u32::MAX)) as u32,
                deleted: self.deleted.min(u64::from(u32::MAX)) as u32,
                hunk_ids: self.hunk_ids,
                file_hash,
                size_bytes,
                is_file_only,
                collapsed_reason: None,
                old_mode: self.old_mode,
                new_mode: self.new_mode,
                external_url: None,
            },
            hunks: self.hunks,
            raw_patch: self.raw_patch,
            is_binary: self.is_binary,
        }
    }
}

struct HunkBuilder {
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    old_rem: u32,
    new_rem: u32,
    cur_old: u32,
    cur_new: u32,
    header_symbol: Option<String>,
    added: u32,
    deleted: u32,
    seen_change: bool,
    raw_body: Vec<u8>,
    content_hasher: Sha256,
    ctx_before_hasher: Sha256,
    ctx_after_buf: Vec<u8>,
    del_tokens_hasher: Sha256,
    add_tokens_hasher: Sha256,
    lines: Vec<DiffLine>,
}

impl HunkBuilder {
    fn new(
        old_start: u32,
        old_count: u32,
        new_start: u32,
        new_count: u32,
        header_symbol: Option<String>,
    ) -> Self {
        Self {
            old_start,
            old_count,
            new_start,
            new_count,
            old_rem: old_count,
            new_rem: new_count,
            cur_old: old_start,
            cur_new: new_start,
            header_symbol,
            added: 0,
            deleted: 0,
            seen_change: false,
            raw_body: Vec::new(),
            content_hasher: Sha256::new(),
            ctx_before_hasher: Sha256::new(),
            ctx_after_buf: Vec::new(),
            del_tokens_hasher: Sha256::new(),
            add_tokens_hasher: Sha256::new(),
            lines: Vec::new(),
        }
    }

    fn is_complete(&self) -> bool {
        self.old_rem == 0 && self.new_rem == 0
    }

    fn push_line(&mut self, prefix: u8, payload: &[u8], raw_with_nl: &[u8], include_lines: bool) {
        self.raw_body.extend_from_slice(raw_with_nl);
        let norm = payload.strip_suffix(b"\r").unwrap_or(payload);
        let (kind, old_line, new_line) = match prefix {
            b' ' => {
                let ol = self.cur_old;
                let nl = self.cur_new;
                self.cur_old = self.cur_old.saturating_add(1);
                self.cur_new = self.cur_new.saturating_add(1);
                self.old_rem = self.old_rem.saturating_sub(1);
                self.new_rem = self.new_rem.saturating_sub(1);
                if !self.seen_change {
                    self.ctx_before_hasher.update(norm);
                    self.ctx_before_hasher.update(b"\n");
                } else {
                    self.ctx_after_buf.extend_from_slice(norm);
                    self.ctx_after_buf.push(b'\n');
                }
                // Include context tokens on both sides so moving a line across
                // unchanged context is never misclassified as whitespace-only.
                feed_ws_tokens(&mut self.del_tokens_hasher, norm);
                feed_ws_tokens(&mut self.add_tokens_hasher, norm);
                (DiffLineKind::Context, Some(ol), Some(nl))
            }
            b'-' => {
                let ol = self.cur_old;
                self.cur_old = self.cur_old.saturating_add(1);
                self.old_rem = self.old_rem.saturating_sub(1);
                self.deleted = self.deleted.saturating_add(1);
                self.seen_change = true;
                self.ctx_after_buf.clear();
                self.content_hasher.update(b"-");
                self.content_hasher.update(norm);
                self.content_hasher.update(b"\n");
                feed_ws_tokens(&mut self.del_tokens_hasher, norm);
                (DiffLineKind::Del, Some(ol), None)
            }
            _ => {
                let nl = self.cur_new;
                self.cur_new = self.cur_new.saturating_add(1);
                self.new_rem = self.new_rem.saturating_sub(1);
                self.added = self.added.saturating_add(1);
                self.seen_change = true;
                self.ctx_after_buf.clear();
                self.content_hasher.update(b"+");
                self.content_hasher.update(norm);
                self.content_hasher.update(b"\n");
                feed_ws_tokens(&mut self.add_tokens_hasher, norm);
                (DiffLineKind::Add, None, Some(nl))
            }
        };
        if include_lines {
            let (text, truncated, full_bytes) = format_bounded_line(payload);
            self.lines.push(DiffLine {
                kind,
                old_line,
                new_line,
                text,
                spans: Vec::new(),
                truncated,
                full_bytes,
            });
        }
    }

    fn finish(mut self, path: &str, include_lines: bool) -> DiffHunk {
        if include_lines {
            annotate_intraline_spans(&mut self.lines);
        }
        let mut id_hasher = Sha256::new();
        id_hasher.update(path.as_bytes());
        id_hasher.update(b"\0");
        id_hasher.update(
            format!(
                "{},{}:{},{}",
                self.old_start, self.old_count, self.new_start, self.new_count
            )
            .as_bytes(),
        );
        id_hasher.update(b"\0");
        id_hasher.update(&self.raw_body);
        let id_hex = hex::encode(id_hasher.finalize());
        let hunk_id = format!("h:{}", &id_hex[..16]);

        let changed_lines = self.added.saturating_add(self.deleted);
        let whitespace_only = changed_lines > 0
            && self.del_tokens_hasher.finalize() == self.add_tokens_hasher.finalize();

        DiffHunk {
            hunk_id,
            old_start: self.old_start,
            old_count: self.old_count,
            new_start: self.new_start,
            new_count: self.new_count,
            header_symbol: self.header_symbol,
            content_hash: hex::encode(self.content_hasher.finalize()),
            context_before_hash: hex::encode(self.ctx_before_hasher.finalize()),
            context_after_hash: sha256_hex(&self.ctx_after_buf),
            changed_lines,
            whitespace_only,
            lines: self.lines,
        }
    }
}

fn feed_ws_tokens(hasher: &mut Sha256, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    for tok in text.split_whitespace() {
        hasher.update((tok.len() as u64).to_le_bytes());
        hasher.update(tok.as_bytes());
    }
}

fn parse_hunk_header(line: &[u8]) -> Option<(u32, u32, u32, u32, Option<String>)> {
    if !line.starts_with(b"@@ -") {
        return None;
    }
    let text = String::from_utf8_lossy(line);
    let rest = text.strip_prefix("@@ -")?;
    let (ranges, after) = rest.split_once(" @@")?;
    let (old_part, new_raw) = ranges.split_once(" +")?;
    let (old_start, old_count) = parse_hunk_span(old_part)?;
    let (new_start, new_count) = parse_hunk_span(new_raw)?;
    let sym = after.trim();
    let header_symbol = (!sym.is_empty()).then(|| sym.to_string());
    Some((old_start, old_count, new_start, new_count, header_symbol))
}

fn parse_hunk_span(part: &str) -> Option<(u32, u32)> {
    match part.split_once(',') {
        Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
        None => Some((part.parse().ok()?, 1)),
    }
}

fn trim_ascii(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

fn strip_trailing_tab(bytes: &[u8]) -> &[u8] {
    let s = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    s.strip_suffix(b"\t").unwrap_or(s)
}

fn strip_ab_prefix(path: &str) -> &str {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
}

fn parse_diff_git_header(rest: &[u8]) -> (String, String) {
    let rest = rest.strip_suffix(b"\r").unwrap_or(rest);
    if rest.starts_with(b"\"") {
        if let Some((first, rem)) = split_c_quoted(rest) {
            let second = decode_git_path(rem.strip_prefix(b" ").unwrap_or(rem));
            return (
                strip_ab_prefix(&first).to_string(),
                strip_ab_prefix(&second).to_string(),
            );
        }
    }
    let text = String::from_utf8_lossy(rest);
    for (left_pref, sep) in [("a/", " b/"), ("a/", " a/"), ("b/", " b/")] {
        if let Some(after) = text.strip_prefix(left_pref) {
            // Prefer the symmetric split when a filename contains the separator.
            if let Some((mid, _)) = after
                .match_indices(sep)
                .find(|&(idx, _)| after[..idx] == after[idx + sep.len()..])
            {
                let p = after[..mid].to_string();
                return (p.clone(), p);
            }
            if let Some((old_p, new_p)) = after.split_once(sep) {
                return (old_p.to_string(), new_p.to_string());
            }
        }
    }
    let fallback = text.trim().to_string();
    (fallback.clone(), fallback)
}

fn split_c_quoted(bytes: &[u8]) -> Option<(String, &[u8])> {
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((String::from_utf8_lossy(&out).into_owned(), &bytes[i + 1..]));
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                d @ b'0'..=b'3' if i + 2 < bytes.len() => {
                    let d1 = bytes[i + 1];
                    let d2 = bytes[i + 2];
                    if (b'0'..=b'7').contains(&d1) && (b'0'..=b'7').contains(&d2) {
                        out.push(((d - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0'));
                        i += 2;
                    } else {
                        out.push(d);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(b);
        }
        i += 1;
    }
    None
}

fn decode_git_path(bytes: &[u8]) -> String {
    let s = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    if s.starts_with(b"\"") {
        if let Some((decoded, _)) = split_c_quoted(s) {
            return decoded;
        }
    }
    String::from_utf8_lossy(s).into_owned()
}

fn annotate_intraline_spans(lines: &mut [DiffLine]) {
    let mut i = 0;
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
        let del_len = del_end - del_start;
        if del_len == 0 || del_len != add_end - add_start {
            continue;
        }
        for k in 0..del_len {
            let di = del_start + k;
            let ai = add_start + k;
            if lines[di].truncated || lines[ai].truncated {
                continue;
            }
            if let Some((ds, as_)) = compute_intraline_pair(&lines[di].text, &lines[ai].text) {
                lines[di].spans = ds;
                lines[ai].spans = as_;
            }
        }
    }
}

fn tokenize_line(text: &str) -> Vec<(usize, usize, &str)> {
    let mut tokens = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let mut end = start + ch.len_utf8();
        if ch.is_alphanumeric() || ch == '_' {
            while let Some(&(idx, c)) = iter.peek() {
                if c.is_alphanumeric() || c == '_' {
                    end = idx + c.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
        } else if ch.is_whitespace() {
            while let Some(&(idx, c)) = iter.peek() {
                if c.is_whitespace() {
                    end = idx + c.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
        }
        tokens.push((start, end, &text[start..end]));
    }
    tokens
}

fn compute_intraline_pair(old: &str, new: &str) -> Option<(Vec<DiffSpan>, Vec<DiffSpan>)> {
    if old.is_empty()
        || new.is_empty()
        || old.chars().count() > MAX_INTRALINE_CHARS
        || new.chars().count() > MAX_INTRALINE_CHARS
    {
        return None;
    }
    let a = tokenize_line(old);
    let b = tokenize_line(new);
    if a.len() > MAX_INTRALINE_TOKENS || b.len() > MAX_INTRALINE_TOKENS {
        return None;
    }
    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u16; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i].2 == b[j].2 {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let lcs = usize::from(dp[0]);
    if lcs == 0 {
        return None;
    }
    let similarity = (2.0 * lcs as f64) / ((n + m) as f64);
    if similarity < MIN_INTRALINE_SIMILARITY {
        return None;
    }

    let mut del_spans = Vec::new();
    let mut add_spans = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i].2 == b[j].2 {
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            push_merged_span(&mut del_spans, a[i].0, a[i].1);
            i += 1;
        } else {
            push_merged_span(&mut add_spans, b[j].0, b[j].1);
            j += 1;
        }
    }
    while i < n {
        push_merged_span(&mut del_spans, a[i].0, a[i].1);
        i += 1;
    }
    while j < m {
        push_merged_span(&mut add_spans, b[j].0, b[j].1);
        j += 1;
    }
    Some((del_spans, add_spans))
}

fn push_merged_span(spans: &mut Vec<DiffSpan>, start: usize, end: usize) {
    let s = start as u32;
    let e = end as u32;
    if let Some(last) = spans.last_mut() {
        if last.end == s {
            last.end = e;
            return;
        }
    }
    spans.push(DiffSpan { start: s, end: e });
}

#[derive(Default, Clone)]
struct BlameMeta {
    author: String,
    author_time_ms: i64,
    summary: String,
}

/// Parses `git blame --porcelain` output into coalesced [`BlameSpan`] entries.
pub fn parse_blame_porcelain(raw: &[u8]) -> Vec<BlameSpan> {
    let text = String::from_utf8_lossy(raw);
    let mut meta_by_commit: BTreeMap<String, BlameMeta> = BTreeMap::new();
    let mut spans: Vec<BlameSpan> = Vec::new();
    let mut current: Option<(String, u32)> = None;

    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            if let Some((commit, final_line)) = current.take() {
                let meta = meta_by_commit.get(&commit).cloned().unwrap_or_default();
                if let Some(last) = spans.last_mut() {
                    if last.commit == commit && last.end + 1 == final_line {
                        last.end = final_line;
                        continue;
                    }
                }
                spans.push(BlameSpan {
                    start: final_line,
                    end: final_line,
                    commit,
                    author: meta.author,
                    author_time_ms: meta.author_time_ms,
                    summary: meta.summary,
                });
            }
            continue;
        }
        if current.is_none() {
            let mut parts = line.split_ascii_whitespace();
            if let (Some(oid), Some(_orig), Some(fin)) = (parts.next(), parts.next(), parts.next())
            {
                if is_git_oid(oid) {
                    if let Ok(final_line) = fin.parse::<u32>() {
                        current = Some((oid.to_string(), final_line));
                    }
                }
            }
            continue;
        }
        if let Some((ref commit, _)) = current {
            let entry = meta_by_commit.entry(commit.clone()).or_default();
            if let Some(author) = line.strip_prefix("author ") {
                entry.author = author.to_string();
            } else if let Some(secs) = line.strip_prefix("author-time ") {
                if let Ok(ts) = secs.trim().parse::<i64>() {
                    entry.author_time_ms = ts.saturating_mul(1_000);
                }
            } else if let Some(summary) = line.strip_prefix("summary ") {
                entry.summary = summary.to_string();
            }
        }
    }
    spans
}

/// Applies parsed unified hunks onto `base_lines` (1-indexed) to synthesize
/// `DiffSide::New` context lines for a `PatchBundle` with a local `base_rev`.
pub fn apply_hunks_to_lines(base_lines: &[String], hunks: &[DiffHunk]) -> Vec<String> {
    let mut out = Vec::new();
    let mut base_idx = 0usize;
    for hunk in hunks {
        let target = if hunk.old_count == 0 {
            hunk.old_start as usize
        } else {
            hunk.old_start.saturating_sub(1) as usize
        }
        .min(base_lines.len());
        while base_idx < target {
            out.push(base_lines[base_idx].clone());
            base_idx += 1;
        }
        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Context => {
                    if base_idx < base_lines.len() {
                        out.push(base_lines[base_idx].clone());
                        base_idx += 1;
                    } else {
                        out.push(line.text.clone());
                    }
                }
                DiffLineKind::Del => {
                    if base_idx < base_lines.len() {
                        base_idx += 1;
                    }
                }
                DiffLineKind::Add => out.push(line.text.clone()),
            }
        }
    }
    while base_idx < base_lines.len() {
        out.push(base_lines[base_idx].clone());
        base_idx += 1;
    }
    out
}

/// Splits file bytes into lines (excluding a single trailing newline terminator).
pub fn split_file_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    body.split(|&b| b == b'\n').collect()
}
