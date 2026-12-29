//! Deterministic package archive packing (`imp pkg pack --reproducible`) and streaming-bounded
//! ustar/gzip extraction (`specs/packages.md` §§3.9, 5.4).

use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use impromptu_core::pkg::{
    compute_package_sha256, sha256_hex_bytes, validate_archive_rel_path, BundleFileEntry,
    BundleKind, PackageManifest, PkgError, PkgErrorCode, SealedBundleV2, BUNDLE_MANIFEST_FILE,
    MAX_BUNDLE_ENTRIES, MAX_BUNDLE_FILE_BYTES, MAX_BUNDLE_TOTAL_BYTES, PACKAGE_SCHEMA_VERSION,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Validates a relative POSIX bundle/archive path against traversal, root, drive, and NUL bytes.
pub(crate) fn validate_bundle_rel_path(raw: &str) -> Result<String, String> {
    if raw != raw.trim() {
        return Err(format!("unsafe bundle path '{raw}' has leading/trailing whitespace"));
    }
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') || raw.starts_with('/') {
        return Err(format!("unsafe bundle path '{raw}'"));
    }
    if raw.as_bytes().get(1) == Some(&b':') {
        return Err(format!("unsafe bundle drive-prefixed path '{raw}'"));
    }
    if raw.len() > 255 {
        return Err(format!("bundle path '{raw}' exceeds 255 bytes"));
    }
    let mut parts = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| format!("non-UTF8 path '{raw}'"))?;
                if s.is_empty() || s == "." || s == ".." {
                    return Err(format!("unsafe bundle path component in '{raw}'"));
                }
                parts.push(s);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(format!("path traversal or root component rejected in '{raw}'"));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("empty bundle path '{raw}'"));
    }
    Ok(parts.join("/"))
}

#[derive(Debug, Clone, Default)]
pub struct PackOpts {
    pub out_path: Option<PathBuf>,
    pub target: Option<String>,
    pub include_tests: bool,
    pub reproducible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackReport {
    pub name: String,
    pub version: String,
    pub namespace: String,
    pub target: String,
    pub out_path: PathBuf,
    pub package_sha256: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub created_at_ms: i64,
    pub reproducible: bool,
}

fn is_ignored_dir_or_file(
    name: &str,
    rel: &str,
    include_tests: bool,
    honor_ignores: bool,
) -> bool {
    if rel == BUNDLE_MANIFEST_FILE {
        return true;
    }
    if honor_ignores && matches!(name, ".git" | "target" | "node_modules" | ".DS_Store" | "__pycache__") {
        return true;
    }
    if !include_tests
        && (rel == "tests"
            || rel.starts_with("tests/")
            || rel == "verifiers"
            || rel.starts_with("verifiers/"))
    {
        return true;
    }
    false
}

fn classify_pkg_file_kind(rel: &str) -> &'static str {
    if rel == "package.toml" {
        "manifest"
    } else if rel.starts_with("ui/") {
        "ui"
    } else if rel.starts_with("protocol/") {
        "protocol"
    } else if rel.starts_with("tool/") {
        "tool"
    } else if rel.starts_with("skill/") {
        "skill"
    } else if rel.starts_with("state/") {
        "state"
    } else if rel.starts_with("agent/") {
        "agent"
    } else {
        "asset"
    }
}

/// Collects regular files under `root` in lexicographic order, rejecting symlinks, special files,
/// `read_dir` errors, and any control chars in relative paths (`specs/packages.md` §3.9).
pub fn collect_package_files(
    root: &Path,
    include_tests: bool,
) -> Result<Vec<(String, Vec<u8>, bool)>, PkgError> {
    collect_package_files_inner(root, include_tests, true)
}

/// Strict file collector for sealed / installed package verification: ignores ONLY
/// `imp-bundle.toml` so `.git`, `target`, `node_modules`, `__pycache__`, `.DS_Store` cannot
/// hide unverified files on disk.
pub fn collect_package_files_strict_no_ignores(
    root: &Path,
) -> Result<Vec<(String, Vec<u8>, bool)>, PkgError> {
    collect_package_files_inner(root, true, false)
}

fn collect_package_files_inner(
    root: &Path,
    include_tests: bool,
    honor_ignores: bool,
) -> Result<Vec<(String, Vec<u8>, bool)>, PkgError> {
    let mut files = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                dir.display().to_string(),
                format!("failed to read directory: {e}"),
            )
        })?;
        let mut children = Vec::new();
        for ent in rd {
            let ent = ent.map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    dir.display().to_string(),
                    format!("failed reading directory entry: {e}"),
                )
            })?;
            children.push(ent.path());
        }
        children.sort();
        for child in children {
            let fname = child.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let rel_path = child.strip_prefix(root).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    child.display().to_string(),
                    format!("strip_prefix failed: {e}"),
                )
            })?;
            let rel_raw = rel_path.to_string_lossy();
            if rel_raw.contains('\\') {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    rel_raw.to_string(),
                    "backslash forbidden in package path",
                ));
            }
            if is_ignored_dir_or_file(fname, &rel_raw, include_tests, honor_ignores) {
                continue;
            }
            let meta = fs::symlink_metadata(&child).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    rel_raw.to_string(),
                    format!("failed to stat path: {e}"),
                )
            })?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    rel_raw.to_string(),
                    "symlinks are forbidden inside packages",
                ));
            }
            if ft.is_dir() {
                let _ = validate_archive_rel_path(&rel_raw)?;
                stack.push(child);
                continue;
            }
            if !ft.is_file() {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    rel_raw.to_string(),
                    "special files (FIFO/socket/device) are forbidden inside packages",
                ));
            }
            let clean = validate_archive_rel_path(&rel_raw)?;
            let _ = validate_bundle_rel_path(&clean).map_err(|e| {
                PkgError::at(PkgErrorCode::ArchiveUnsafe, clean.clone(), e)
            })?;
            if files.len() >= MAX_BUNDLE_ENTRIES {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean,
                    format!("package exceeds MAX_BUNDLE_ENTRIES ({MAX_BUNDLE_ENTRIES})"),
                ));
            }
            let data = fs::read(&child).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean.clone(),
                    format!("failed to read file: {e}"),
                )
            })?;
            let len = data.len() as u64;
            if len > MAX_BUNDLE_FILE_BYTES {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean,
                    format!("file size {len} exceeds MAX_BUNDLE_FILE_BYTES ({MAX_BUNDLE_FILE_BYTES})"),
                ));
            }
            total_bytes = total_bytes.checked_add(len).ok_or_else(|| {
                PkgError::at(PkgErrorCode::ArchiveUnsafe, clean.clone(), "package byte size overflow")
            })?;
            if total_bytes > MAX_BUNDLE_TOTAL_BYTES {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean,
                    format!(
                        "total package size {total_bytes} exceeds MAX_BUNDLE_TOTAL_BYTES ({MAX_BUNDLE_TOTAL_BYTES})"
                    ),
                ));
            }
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                (meta.permissions().mode() & 0o111) != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            files.push((clean, data, executable));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// Copies a directory without symlinks or special files, rejecting any `read_dir` errors or
/// control characters in paths.
pub fn copy_dir_strict_no_symlinks(src: &Path, dst: &Path) -> Result<(), PkgError> {
    let collected = collect_package_files(src, true)?;
    fs::create_dir_all(dst).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            dst.display().to_string(),
            format!("failed to create staging directory: {e}"),
        )
    })?;
    for (rel, data, executable) in collected {
        write_staged_file(dst, &rel, &data, executable)?;
    }
    // Also copy imp-bundle.toml if present in source directory.
    let bundle_src = src.join(BUNDLE_MANIFEST_FILE);
    if let Ok(meta) = fs::symlink_metadata(&bundle_src) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                BUNDLE_MANIFEST_FILE,
                "imp-bundle.toml must be a regular file",
            ));
        }
        let data = fs::read(&bundle_src).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                BUNDLE_MANIFEST_FILE,
                format!("failed to read imp-bundle.toml: {e}"),
            )
        })?;
        write_staged_file(dst, BUNDLE_MANIFEST_FILE, &data, false)?;
    }
    Ok(())
}

fn write_staged_file(
    stage_root: &Path,
    rel: &str,
    data: &[u8],
    executable: bool,
) -> Result<(), PkgError> {
    if rel != BUNDLE_MANIFEST_FILE {
        let _ = validate_archive_rel_path(rel)?;
    }
    let dst = stage_root.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                rel,
                format!("failed to create parent directory: {e}"),
            )
        })?;
    }
    fs::write(&dst, data).map_err(|e| {
        PkgError::at(PkgErrorCode::ArchiveUnsafe, rel, format!("failed to write staged file: {e}"))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(&dst, fs::Permissions::from_mode(mode)).map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, rel, format!("failed to chmod staged file: {e}"))
        })?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

/// Builds a sealed `.tar.gz` package archive from an already-validated package directory.
pub fn write_sealed_archive(
    pkg_dir: &Path,
    manifest: &PackageManifest,
    opts: &PackOpts,
) -> Result<PackReport, PkgError> {
    let files_raw = collect_package_files(pkg_dir, opts.include_tests)?;
    let mut entries = Vec::with_capacity(files_raw.len());
    let mut total_bytes: u64 = 0;
    for (path, bytes, executable) in &files_raw {
        let len = bytes.len() as u64;
        total_bytes = total_bytes.saturating_add(len);
        entries.push(BundleFileEntry {
            path: path.clone(),
            kind: classify_pkg_file_kind(path).to_string(),
            sha256: sha256_hex_bytes(bytes),
            bytes: len,
            executable: *executable,
        });
    }
    let package_sha256 = compute_package_sha256(&entries)?;

    let created_at_ms = if let Ok(raw) = std::env::var("SOURCE_DATE_EPOCH") {
        let secs: i64 = raw.trim().parse().map_err(|e| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "SOURCE_DATE_EPOCH",
                format!("invalid SOURCE_DATE_EPOCH '{raw}': {e}"),
            )
        })?;
        secs.saturating_mul(1000)
    } else if opts.reproducible {
        0
    } else {
        super::now_epoch_ms()
    };

    let target = opts
        .target
        .clone()
        .unwrap_or_else(|| "any".to_string());
    let bundle = SealedBundleV2 {
        schema_version: PACKAGE_SCHEMA_VERSION,
        kind: BundleKind::Package,
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        namespace: manifest.namespace.clone(),
        created_at_ms,
        package_sha256: package_sha256.clone(),
        target: target.clone(),
        files: entries,
    };
    let bundle_toml = toml::to_string_pretty(&bundle).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            BUNDLE_MANIFEST_FILE,
            format!("failed to serialize imp-bundle.toml: {e}"),
        )
    })?;

    let out_path = opts
        .out_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{}-{}.tar.gz", manifest.name, manifest.version)));
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            out_path.display().to_string(),
            format!("failed to create output directory: {e}"),
        )
    })?;
    let tmp_path = parent.join(format!(
        ".{}.tmp.{}",
        out_path.file_name().and_then(|s| s.to_str()).unwrap_or("pkg.tar.gz"),
        std::process::id()
    ));

    let mtime_s = (created_at_ms.max(0) / 1000) as u64;
    let res = (|| -> Result<(), PkgError> {
        let f = File::create(&tmp_path).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                tmp_path.display().to_string(),
                format!("failed to create archive temp file: {e}"),
            )
        })?;
        // Reproducible gzip header: mtime = 0, OS = 255 (`specs/packages.md` reproducible pack).
        let mut enc = GzBuilder::new()
            .mtime(0)
            .operating_system(255)
            .write(f, Compression::default());

        let bundle_bytes = bundle_toml.as_bytes();
        let hdr = encode_ustar_header(BUNDLE_MANIFEST_FILE, bundle_bytes.len() as u64, false, mtime_s)?;
        write_ustar_record(&mut enc, &hdr, bundle_bytes)?;

        for (rel, data, executable) in &files_raw {
            let hdr = encode_ustar_header(rel, data.len() as u64, *executable, mtime_s)?;
            write_ustar_record(&mut enc, &hdr, data)?;
        }
        enc.write_all(&[0u8; 1024]).map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, out_path.display().to_string(), format!("tar trailer write failed: {e}"))
        })?;
        let file = enc.finish().map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, out_path.display().to_string(), format!("gzip finish failed: {e}"))
        })?;
        file.sync_all().map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, out_path.display().to_string(), format!("fsync failed: {e}"))
        })?;
        fs::rename(&tmp_path, &out_path).map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, out_path.display().to_string(), format!("rename failed: {e}"))
        })?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res?;

    Ok(PackReport {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        namespace: manifest.namespace.clone(),
        target,
        out_path,
        package_sha256,
        file_count: files_raw.len(),
        total_bytes,
        created_at_ms,
        reproducible: opts.reproducible || std::env::var_os("SOURCE_DATE_EPOCH").is_some(),
    })
}

fn write_ustar_record<W: Write>(w: &mut W, hdr: &[u8; 512], data: &[u8]) -> Result<(), PkgError> {
    w.write_all(hdr).map_err(|e| {
        PkgError::at(PkgErrorCode::ArchiveUnsafe, "tar", format!("tar header write failed: {e}"))
    })?;
    w.write_all(data).map_err(|e| {
        PkgError::at(PkgErrorCode::ArchiveUnsafe, "tar", format!("tar payload write failed: {e}"))
    })?;
    let rem = data.len() % 512;
    if rem != 0 {
        let pad = [0u8; 512];
        w.write_all(&pad[..512 - rem]).map_err(|e| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, "tar", format!("tar pad write failed: {e}"))
        })?;
    }
    Ok(())
}

fn split_ustar_path(path: &str) -> Result<(Vec<u8>, Vec<u8>), PkgError> {
    let bytes = path.as_bytes();
    if bytes.len() <= 100 {
        return Ok((bytes.to_vec(), Vec::new()));
    }
    if bytes.len() > 255 {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            path,
            "archive path exceeds ustar 255-byte limit",
        ));
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'/' && idx > 0 && idx <= 155 && (bytes.len() - idx - 1) <= 100 {
            return Ok((bytes[idx + 1..].to_vec(), bytes[..idx].to_vec()));
        }
    }
    Err(PkgError::at(
        PkgErrorCode::ArchiveUnsafe,
        path,
        "archive path cannot fit POSIX ustar name/prefix split",
    ))
}

fn write_octal(dst: &mut [u8], val: u64) -> Result<(), PkgError> {
    let width = dst.len() - 1;
    let s = format!("{val:0width$o}");
    let sb = s.as_bytes();
    if sb.len() > width {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "tar",
            format!("tar octal field overflow: {val}"),
        ));
    }
    dst[..width].copy_from_slice(sb);
    dst[width] = 0;
    Ok(())
}

fn encode_ustar_header(
    path: &str,
    size: u64,
    executable: bool,
    mtime_s: u64,
) -> Result<[u8; 512], PkgError> {
    let (name_b, prefix_b) = split_ustar_path(path)?;
    let mut hdr = [0u8; 512];
    hdr[..name_b.len()].copy_from_slice(&name_b);
    let mode = if executable { 0o755 } else { 0o644 };
    write_octal(&mut hdr[100..108], mode)?;
    write_octal(&mut hdr[108..116], 0)?;
    write_octal(&mut hdr[116..124], 0)?;
    write_octal(&mut hdr[124..136], size)?;
    write_octal(&mut hdr[136..148], mtime_s)?;
    hdr[148..156].fill(b' ');
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    if !prefix_b.is_empty() {
        hdr[345..345 + prefix_b.len()].copy_from_slice(&prefix_b);
    }
    let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    Ok(hdr)
}

fn cstr_field(bytes: &[u8]) -> Result<&str, PkgError> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end])
        .map_err(|_| PkgError::at(PkgErrorCode::ArchiveUnsafe, "tar", "non-UTF8 tar header field"))
}

fn parse_octal_field(bytes: &[u8]) -> Result<u64, PkgError> {
    let raw = cstr_field(bytes)?.trim_matches(|c: char| c == ' ' || c == '\0');
    if raw.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(raw, 8).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "tar",
            format!("invalid tar octal field '{raw}': {e}"),
        )
    })
}

fn verify_tar_header_checksum(hdr: &[u8; 512]) -> Result<(), PkgError> {
    let expected = parse_octal_field(&hdr[148..156])?;
    let mut sum: u64 = 0;
    for (idx, &b) in hdr.iter().enumerate() {
        sum += if (148..156).contains(&idx) { b' ' as u64 } else { b as u64 };
    }
    if sum != expected {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "tar",
            format!("tar header checksum mismatch (expected {expected}, got {sum})"),
        ));
    }
    Ok(())
}

/// Extracts a `.tar.gz` archive with streaming zip-bomb caps and `c.is_control()` path rejection.
pub fn extract_package_archive(tgz_path: &Path, stage_dir: &Path) -> Result<(), PkgError> {
    let f = File::open(tgz_path).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            tgz_path.display().to_string(),
            format!("failed to open archive: {e}"),
        )
    })?;
    // Cap total decompressed stream bytes (zip-bomb protection while streaming).
    let max_stream_bytes =
        MAX_BUNDLE_TOTAL_BYTES + (MAX_BUNDLE_ENTRIES as u64 + 4) * 1024;
    let mut dec = GzDecoder::new(f).take(max_stream_bytes + 1);
    let mut stream_bytes: u64 = 0;

    fs::create_dir_all(stage_dir).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            stage_dir.display().to_string(),
            format!("failed to create staging dir: {e}"),
        )
    })?;

    let mut total_bytes: u64 = 0;
    let mut entries: usize = 0;
    let mut seen = BTreeSet::new();
    let mut hdr = [0u8; 512];

    loop {
        match dec.read_exact(&mut hdr) {
            Ok(()) => {
                stream_bytes = stream_bytes.saturating_add(512);
                if stream_bytes > max_stream_bytes {
                    return Err(PkgError::at(
                        PkgErrorCode::ArchiveUnsafe,
                        tgz_path.display().to_string(),
                        "compressed archive exceeds decompressed streaming limit (zip-bomb guard)",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    tgz_path.display().to_string(),
                    format!("failed reading archive: {e}"),
                ));
            }
        }
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_header_checksum(&hdr)?;
        entries += 1;
        if entries > MAX_BUNDLE_ENTRIES {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                tgz_path.display().to_string(),
                format!("archive exceeds MAX_BUNDLE_ENTRIES ({MAX_BUNDLE_ENTRIES})"),
            ));
        }

        let typeflag = hdr[156];
        let name = cstr_field(&hdr[..100])?;
        let prefix = cstr_field(&hdr[345..500])?;
        let raw_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let size = parse_octal_field(&hdr[124..136])?;
        let mode = parse_octal_field(&hdr[100..108])?;

        match typeflag {
            b'5' => {
                if size != 0 {
                    return Err(PkgError::at(
                        PkgErrorCode::ArchiveUnsafe,
                        raw_path,
                        format!("unsafe tar directory entry has non-zero size ({size})"),
                    ));
                }
                let trimmed = raw_path.trim_end_matches('/');
                if !trimmed.is_empty() && trimmed != "." {
                    let clean = validate_archive_rel_path(trimmed)?;
                    fs::create_dir_all(stage_dir.join(clean)).map_err(|e| {
                        PkgError::at(
                            PkgErrorCode::ArchiveUnsafe,
                            raw_path,
                            format!("failed to create directory in stage: {e}"),
                        )
                    })?;
                }
                continue;
            }
            b'0' | b'\0' => {}
            other => {
                return Err(PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    raw_path,
                    format!(
                        "unsafe tar entry with disallowed typeflag '{}' (symlinks/hardlinks/special files rejected)",
                        other as char
                    ),
                ));
            }
        }

        let clean = validate_archive_rel_path(&raw_path)?;
        let _ = validate_bundle_rel_path(&clean)
            .map_err(|e| PkgError::at(PkgErrorCode::ArchiveUnsafe, clean.clone(), e))?;
        if !seen.insert(clean.clone()) {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                clean,
                "duplicate archive entry rejected",
            ));
        }
        if size > MAX_BUNDLE_FILE_BYTES {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                clean,
                format!("entry exceeds MAX_BUNDLE_FILE_BYTES ({MAX_BUNDLE_FILE_BYTES})"),
            ));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&t| t <= MAX_BUNDLE_TOTAL_BYTES)
            .ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean.clone(),
                    format!("archive exceeds MAX_BUNDLE_TOTAL_BYTES ({MAX_BUNDLE_TOTAL_BYTES})"),
                )
            })?;

        let mut payload = vec![0u8; size as usize];
        dec.read_exact(&mut payload).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                clean.clone(),
                format!("truncated archive payload: {e}"),
            )
        })?;
        let rem = (size as usize) % 512;
        if rem != 0 {
            let mut pad = [0u8; 512];
            dec.read_exact(&mut pad[..512 - rem]).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    clean.clone(),
                    format!("truncated archive padding: {e}"),
                )
            })?;
        }
        stream_bytes = stream_bytes.saturating_add(size + if rem == 0 { 0 } else { (512 - rem) as u64 });
        if stream_bytes > max_stream_bytes {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                clean,
                "compressed archive exceeds decompressed streaming limit (zip-bomb guard)",
            ));
        }
        write_staged_file(stage_dir, &clean, &payload, (mode & 0o111) != 0)?;
    }
    Ok(())
}
