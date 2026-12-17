//! Pure-Rust POSIX ustar + gzip codec (`flate2`) with strict path-traversal and type guards.

use super::plugin_share::{BundleManifest, BUNDLE_MANIFEST_FILE};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path};

pub const MAX_BUNDLE_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_BUNDLE_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_BUNDLE_ENTRIES: usize = 4096;

pub fn validate_bundle_rel_path(raw: &str) -> Result<String, String> {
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


pub fn stage_write_file(
    stage_root: &Path,
    rel: &str,
    data: &[u8],
    executable: bool,
) -> Result<(), String> {
    let clean = validate_bundle_rel_path(rel)?;
    let dst = stage_root.join(&clean);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    std::fs::write(&dst, data).map_err(|e| format!("failed to write {}: {e}", dst.display()))?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod {}: {e}", dst.display()))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}


fn split_ustar_path(path: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let bytes = path.as_bytes();
    if bytes.len() <= 100 {
        return Ok((bytes.to_vec(), Vec::new()));
    }
    if bytes.len() > 255 {
        return Err(format!("archive path '{path}' exceeds ustar 255-byte limit"));
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'/' && idx > 0 && idx <= 155 && (bytes.len() - idx - 1) <= 100 {
            return Ok((bytes[idx + 1..].to_vec(), bytes[..idx].to_vec()));
        }
    }
    Err(format!("archive path '{path}' cannot fit POSIX ustar name/prefix split"))
}

fn write_octal(dst: &mut [u8], val: u64) -> Result<(), String> {
    let width = dst.len() - 1;
    let s = format!("{val:0width$o}");
    let sb = s.as_bytes();
    if sb.len() > width {
        return Err(format!(
            "tar octal field overflow: value {val} ({s}) exceeds {width} octal digits"
        ));
    }
    dst[..width].copy_from_slice(sb);
    dst[width] = 0;
    Ok(())
}

fn encode_ustar_header(path: &str, size: u64, executable: bool, mtime_s: u64) -> Result<[u8; 512], String> {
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

fn write_tar_gz_inner(
    stage_dir: &Path,
    manifest: &BundleManifest,
    tmp_path: &Path,
    out_tgz: &Path,
) -> Result<(), String> {
    let mtime_s = (manifest.created_at_ms.max(0) / 1000) as u64;
    let file = File::create(tmp_path)
        .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;
    let mut enc = GzEncoder::new(file, Compression::default());

    let mut ordered: Vec<(String, bool)> = vec![(BUNDLE_MANIFEST_FILE.to_string(), false)];
    for f in &manifest.files {
        ordered.push((f.path.clone(), f.executable));
    }

    for (rel, executable) in ordered {
        let data = std::fs::read(stage_dir.join(&rel))
            .map_err(|e| format!("failed to read staged file '{rel}': {e}"))?;
        let hdr = encode_ustar_header(&rel, data.len() as u64, executable, mtime_s)?;
        enc.write_all(&hdr).map_err(|e| format!("tar write header failed: {e}"))?;
        enc.write_all(&data).map_err(|e| format!("tar write payload failed: {e}"))?;
        let rem = data.len() % 512;
        if rem != 0 {
            let pad = [0u8; 512];
            enc.write_all(&pad[..512 - rem]).map_err(|e| format!("tar write pad failed: {e}"))?;
        }
    }
    enc.write_all(&[0u8; 1024]).map_err(|e| format!("tar write trailer failed: {e}"))?;
    let f = enc.finish().map_err(|e| format!("gzip finish failed: {e}"))?;
    f.sync_all().map_err(|e| format!("fsync failed: {e}"))?;
    std::fs::rename(tmp_path, out_tgz)
        .map_err(|e| format!("failed to finalize {}: {e}", out_tgz.display()))?;
    Ok(())
}

pub fn write_tar_gz_from_stage(
    stage_dir: &Path,
    manifest: &BundleManifest,
    out_tgz: &Path,
) -> Result<(), String> {
    let parent = out_tgz.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let tmp_path = parent.join(format!(
        ".{}.tmp.{}",
        out_tgz.file_name().and_then(|s| s.to_str()).unwrap_or("bundle"),
        std::process::id()
    ));
    let res = write_tar_gz_inner(stage_dir, manifest, &tmp_path, out_tgz);
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    res
}

fn cstr_field(bytes: &[u8]) -> Result<&str, String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| "non-UTF8 tar header field".to_string())
}

fn parse_octal_field(bytes: &[u8]) -> Result<u64, String> {
    let raw = cstr_field(bytes)?.trim_matches(|c: char| c == ' ' || c == '\0');
    if raw.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(raw, 8).map_err(|e| format!("invalid tar octal field '{raw}': {e}"))
}

fn verify_tar_header_checksum(hdr: &[u8; 512]) -> Result<(), String> {
    let expected = parse_octal_field(&hdr[148..156])?;
    let mut sum: u64 = 0;
    for (idx, &b) in hdr.iter().enumerate() {
        sum += if (148..156).contains(&idx) { b' ' as u64 } else { b as u64 };
    }
    if sum != expected {
        return Err(format!("tar header checksum mismatch (expected {expected}, got {sum})"));
    }
    Ok(())
}

pub fn extract_tar_gz_verified(tgz_path: &Path, stage_dir: &Path) -> Result<(), String> {
    let f = File::open(tgz_path)
        .map_err(|e| format!("failed to open archive {}: {e}", tgz_path.display()))?;
    let mut dec = GzDecoder::new(f);
    std::fs::create_dir_all(stage_dir)
        .map_err(|e| format!("failed to create staging dir {}: {e}", stage_dir.display()))?;

    let mut total_bytes: u64 = 0;
    let mut entries: usize = 0;
    let mut seen = BTreeSet::new();
    let mut hdr = [0u8; 512];

    loop {
        match dec.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("failed reading archive {}: {e}", tgz_path.display())),
        }
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_header_checksum(&hdr)?;
        entries += 1;
        if entries > MAX_BUNDLE_ENTRIES {
            return Err("bundle archive exceeds max entry count (4096)".into());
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
                    return Err(format!(
                        "unsafe tar directory entry '{}' has non-zero size ({size})",
                        raw_path
                    ));
                }
                let trimmed = raw_path.trim_end_matches('/');
                if !trimmed.is_empty() && trimmed != "." {
                    let clean = validate_bundle_rel_path(trimmed)?;
                    std::fs::create_dir_all(stage_dir.join(clean))
                        .map_err(|e| format!("failed to create dir in bundle: {e}"))?;
                }
                continue;
            }
            b'0' | b'\0' => {}
            other => {
                return Err(format!(
                    "unsafe tar entry '{}' with disallowed typeflag '{}' (symlinks/hardlinks/special files rejected)",
                    raw_path, other as char
                ));
            }
        }

        let clean = validate_bundle_rel_path(&raw_path)?;
        if !seen.insert(clean.clone()) {
            return Err(format!("duplicate archive entry '{clean}' rejected"));
        }
        if size > MAX_BUNDLE_FILE_BYTES {
            return Err(format!("bundle entry '{clean}' exceeds max file size (32 MiB)"));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&t| t <= MAX_BUNDLE_TOTAL_BYTES)
            .ok_or_else(|| "bundle archive exceeds max extracted size (128 MiB)".to_string())?;

        let mut payload = vec![0u8; size as usize];
        dec.read_exact(&mut payload)
            .map_err(|e| format!("truncated payload for '{clean}': {e}"))?;
        let rem = (size as usize) % 512;
        if rem != 0 {
            let mut pad = [0u8; 512];
            dec.read_exact(&mut pad[..512 - rem])
                .map_err(|e| format!("truncated padding for '{clean}': {e}"))?;
        }
        stage_write_file(stage_dir, &clean, &payload, (mode & 0o111) != 0)?;
    }
    Ok(())
}


fn check_no_symlink_ancestors(path: &Path) -> Result<(), String> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing bundle write through symlinked destination '{}'",
                    p.display()
                ));
            }
        }
        cur = p.parent().filter(|parent| !parent.as_os_str().is_empty());
    }
    Ok(())
}

pub fn preflight_no_collisions(src: &Path, dst: &Path) -> Result<(), String> {
    check_no_symlink_ancestors(dst)?;
    if let Ok(d_meta) = std::fs::symlink_metadata(dst) {
        if d_meta.file_type().is_symlink() || !d_meta.is_dir() {
            return Err(format!(
                "refusing bundle install: destination '{}' already exists and is not a directory",
                dst.display()
            ));
        }
    }
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
        for ent in rd.flatten() {
            let p = ent.path();
            let meta = std::fs::symlink_metadata(&p)
                .map_err(|e| format!("failed to stat {}: {e}", p.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("symlinks are forbidden in bundles: {}", p.display()));
            }
            let rel = p.strip_prefix(src).map_err(|e| e.to_string())?;
            let target = dst.join(rel);
            if let Ok(t_meta) = std::fs::symlink_metadata(&target) {
                if t_meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing bundle install: destination '{}' is a symlink",
                        target.display()
                    ));
                }
                if meta.is_file() {
                    return Err(format!(
                        "refusing to overwrite existing destination file '{}'",
                        target.display()
                    ));
                }
                if meta.is_dir() && !t_meta.is_dir() {
                    return Err(format!(
                        "refusing bundle install: destination '{}' exists as a non-directory",
                        target.display()
                    ));
                }
            }
            if meta.is_dir() {
                stack.push(p);
            }
        }
    }
    Ok(())
}

pub fn copy_verified_dir_no_symlinks(src: &Path, dst: &Path) -> Result<(), String> {
    check_no_symlink_ancestors(dst)?;
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
        for ent in rd.flatten() {
            let p = ent.path();
            let meta = std::fs::symlink_metadata(&p)
                .map_err(|e| format!("failed to stat {}: {e}", p.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("symlinks are forbidden in bundles: {}", p.display()));
            }
            let rel = p.strip_prefix(src).map_err(|e| e.to_string())?;
            let target = dst.join(rel);
            if meta.is_dir() {
                if let Ok(t_meta) = std::fs::symlink_metadata(&target) {
                    if t_meta.file_type().is_symlink() || !t_meta.is_dir() {
                        return Err(format!(
                            "refusing bundle install over '{}'",
                            target.display()
                        ));
                    }
                }
                std::fs::create_dir_all(&target)
                    .map_err(|e| format!("failed to create {}: {e}", target.display()))?;
                stack.push(p);
            } else if meta.is_file() {
                if let Some(parent) = target.parent() {
                    check_no_symlink_ancestors(parent)?;
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
                }
                if std::fs::symlink_metadata(&target).is_ok() {
                    return Err(format!(
                        "refusing to overwrite existing destination file '{}'",
                        target.display()
                    ));
                }
                std::fs::copy(&p, &target)
                    .map_err(|e| format!("failed to copy to {}: {e}", target.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = meta.permissions().mode() & 0o755;
                    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))
                        .map_err(|e| format!("failed to chmod {}: {e}", target.display()))?;
                }
            }
        }
    }
    Ok(())
}

