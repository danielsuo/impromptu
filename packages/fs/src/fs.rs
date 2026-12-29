//! Path-jailed filesystem (`read_file`, `edit_file`) and `.gitignore`-aware search (`glob`, `grep`)
//! tools.

use crate::backend::{
    EditFileRequest, GlobRequest, GrepRequest, LocalFsBackend, ReadFileRequest, ReadOperations,
};
pub(crate) use crate::contract::{
    EditArgs, GlobArgs, GrepArgs, ReadArgs, TOOL_EDIT_FILE, TOOL_GLOB, TOOL_GREP, TOOL_READ_FILE,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use globset::{Glob, GlobMatcher};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{sinks::UTF8, BinaryDetection, SearcherBuilder};
use ignore::WalkBuilder;
use impromptu_core::err_if;
use impromptu_core::tool::{
    ceil_char_boundary, floor_char_boundary, line_spans, SpillPolicy, SpillRef, SpillSink,
};
use impromptu_core::agent::{Part, ToolCall};
use impromptu_core::tool::{DoorClass, FuncToolExt, OutputTurnExt};
use impromptu_core::{Func, Output, RefFut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_TOOL_OUTPUT_BYTES: usize = 12 * 1024;
const MAX_TOOL_OUTPUT_LINES: usize = 2_000;
const MAX_MEDIA_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEARCH_COLLECT_BYTES: usize = 8 * 1024 * 1024;
const SPILL_NOTICE_RESERVE: usize = 420;
const SPILL_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const SPILL_MAX_FILES: usize = 256;
pub(crate) const SKIP_DIRS: &[&str] = &["target", "node_modules", "__pycache__", ".git"];
const MEDIA_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "pdf", "mp3", "wav", "ogg", "flac",
    "mp4", "webm",
];

static FS_SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn io_err(ctx: &str, e: std::io::Error) -> String {
    format!("{ctx}: {e}")
}

/// Pure capability relative-path resolution against optional `working_dir` (zero jail refusal).
/// Path/symlink jailing and credential blocks are enforced exclusively by [`crate::SafeFs`].
pub(crate) fn resolve_unjailed_path(working_dir: Option<&Path>, raw: &str) -> Result<PathBuf, String> {
    err_if(raw.trim().is_empty(), "file_path must not be empty")?;
    let expanded = if raw == "~" {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        match std::env::var_os("HOME") {
            Some(h) => PathBuf::from(h).join(rest),
            None => PathBuf::from(raw),
        }
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        Ok(impromptu_core::pkg::runtime::fold_lexical_path(&expanded))
    } else if let Some(wd) = working_dir {
        Ok(impromptu_core::pkg::runtime::fold_lexical_path(&wd.join(expanded)))
    } else {
        Ok(expanded)
    }
}

fn truncate_chars_with_ellipsis(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((b, _)) => (format!("{}...", &text[..b]), true),
        None => (text.into(), false),
    }
}

pub fn default_spill_dir() -> PathBuf {
    default_tool_output_spill_dir()
}

pub fn sniff_media_mime(b: &[u8]) -> Option<&'static str> {
    use infer::MatcherType::{Audio, Image, Video};
    let t = infer::get(b)?;
    (matches!(t.matcher_type(), Image | Audio | Video) || t.mime_type() == "application/pdf")
        .then_some(t.mime_type())
}

pub(crate) fn check_mime(mime: &str, star: bool) -> Result<(), String> {
    let ok = |x: &str| {
        !x.is_empty()
            && x.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b) || (star && b == b'*'))
    };
    let err = format!("invalid MIME type '{mime}'");
    let (k, s) = mime.trim().split_once('/').ok_or_else(|| err.clone())?;
    err_if(!ok(k) || s.contains('/') || !ok(s), err)
}

pub fn inline_data_from_bytes(mime: impl Into<String>, bytes: &[u8]) -> Result<Part, String> {
    let m = mime.into();
    check_mime(&m, false)?;
    err_if(bytes.is_empty(), "inline data must not be empty")?;
    Ok(Part::InlineData { mime_type: m, data_base64: B64.encode(bytes) })
}

static SPILLED_PATHS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
    std::sync::LazyLock::new(Default::default);

pub fn register_spill_path(path: &Path) {
    let key = canon(path);
    let mut set = crate::lock_or_recover(&SPILLED_PATHS);
    if set.len() >= 1024 {
        set.clear();
    }
    set.insert(key);
}

fn is_live_spill_pid(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("output-") else { return false };
    let Some(pid_str) = rest.split('-').next() else { return false };
    let Ok(pid) = pid_str.parse::<u32>() else { return false };
    if pid == std::process::id() {
        return true;
    }
    #[cfg(unix)]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(crate) fn verified_spill_file(path: &Path, spill_dir: Option<&Path>) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if !name.starts_with("output-") || !name.ends_with(".txt") {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    let expected_dir = spill_dir.map(PathBuf::from).unwrap_or_else(default_spill_dir);
    verify_private_dir(&expected_dir).ok()?;
    let cp = std::fs::canonicalize(path).ok()?;
    let cd = std::fs::canonicalize(&expected_dir).ok()?;
    if cp.parent() != Some(cd.as_path()) {
        return None;
    }
    let registered = crate::lock_or_recover(&SPILLED_PATHS).contains(&cp);
    (registered || is_live_spill_pid(name)).then_some(cp)
}

pub(crate) fn read_file_sync(
    working_dir: Option<&Path>,
    _spill_dir: Option<&Path>,
    a: ReadArgs,
) -> Result<Output, String> {
    let path = resolve_unjailed_path(working_dir, &a.file_path)?;
    let meta = std::fs::metadata(&path).map_err(|e| io_err(&a.file_path, e))?;
    err_if(!meta.is_file(), format!("Path '{}' is not a regular file", a.file_path))?;
    let mut head = [0u8; 64];
    let n = std::fs::File::open(&path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| io_err(&a.file_path, e))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    err_if(
        n == 0 && MEDIA_EXTS.contains(&ext.as_str()),
        format!("Media file '{}' is empty", a.file_path),
    )?;
    if let Some(mime) = sniff_media_mime(&head[..n]) {
        err_if(
            meta.len() > MAX_MEDIA_BYTES as u64,
            format!("Media '{}' exceeds {MAX_MEDIA_BYTES} bytes", a.file_path),
        )?;
        let bytes = std::fs::read(&path).map_err(|e| io_err(&a.file_path, e))?;
        let cap = format!("[attached {mime} from '{}' ({} bytes)]", a.file_path, bytes.len());
        let part = serde_json::to_value(inline_data_from_bytes(mime, &bytes)?)
            .map_err(|e| e.to_string())?;
        return Ok(Output::text(cap).with_parts(vec![part]));
    }
    format_text_lines(&a.file_path, &path, a.offset, a.limit)
}

fn format_text_lines(
    raw_name: &str,
    path: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<Output, String> {
    let content = std::fs::read_to_string(path).map_err(|e| io_err(raw_name, e))?;
    Ok(format_text_content(&content, offset, limit))
}

pub(crate) fn format_text_content(
    content: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Output {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Output::text("(empty file)");
    }
    let start = offset.unwrap_or(1).max(1) as usize;
    if start > lines.len() {
        return Output::text(format!("(offset {start} > {} lines)", lines.len()));
    }
    let req_limit = limit.unwrap_or(500).max(1) as usize;
    let eff_limit = req_limit.min(MAX_TOOL_OUTPUT_LINES);
    let end = lines.len().min(start - 1 + eff_limit);
    let cut_l = req_limit > MAX_TOOL_OUTPUT_LINES && end < lines.len();
    let (mut out, mut shown, mut cut_b) = (String::new(), start - 1, false);
    for (i, line) in lines[start - 1..end].iter().enumerate() {
        let (ln, cut) = truncate_chars_with_ellipsis(line, 2_000);
        let row = format!("{:>6}\t{ln}{}\n", start + i, if cut { " [line truncated]" } else { "" });
        if !out.is_empty() && out.len() + row.len() > MAX_TOOL_OUTPUT_BYTES - 200 {
            cut_b = true;
            break;
        }
        out.push_str(&row);
        shown = start + i;
    }
    if start > 1 || shown < lines.len() || cut_b || cut_l {
        out.push_str(&format!("[showing lines {start}..{shown}, total_lines={}", lines.len()));
        if shown < lines.len() {
            out.push_str(&format!(", next_offset={}", shown + 1));
        }
        out.push(']');
        if cut_b {
            out.push_str(&format!(" [truncated by byte limit: {MAX_TOOL_OUTPUT_BYTES}]"));
        }
        if cut_l {
            out.push_str(&format!(" [truncated by line limit: {MAX_TOOL_OUTPUT_LINES}]"));
        }
        out.push('\n');
    }
    Output::text(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditMode {
    Create,
    Replace,
}

pub(crate) fn check_edit_preconditions(a: &EditArgs) -> Result<(), String> {
    let old = a.old_string.as_deref().filter(|s| !s.is_empty());
    match (a.mode, old) {
        (Some(EditMode::Create), _) if a.old_string.is_some() || a.replace_all => {
            Err("mode='create' forbids old_string/replace_all".into())
        }
        (Some(EditMode::Replace), None) => Err("mode='replace' requires old_string".into()),
        _ => Ok(()),
    }
}

pub(crate) fn edit_file_sync(working_dir: Option<&Path>, a: EditArgs) -> Result<String, String> {
    let p = resolve_unjailed_path(working_dir, &a.file_path)?;
    check_edit_preconditions(&a)?;
    let old = a.old_string.as_deref().filter(|s| !s.is_empty());
    let (msg, body) = match (a.mode, p.exists(), old) {
        (Some(EditMode::Create), true, _) | (None, true, None) => {
            return Err(format!("'{}' already exists; pass old_string", a.file_path));
        }
        (Some(EditMode::Create), false, _) | (None, false, None) => {
            if let Some(par) = p.parent().filter(|q| !q.as_os_str().is_empty()) {
                std::fs::create_dir_all(par).map_err(|e| io_err("mkdir", e))?;
            }
            (format!("Created {}", a.file_path), a.new_string)
        }
        (Some(EditMode::Replace), _, None) => return Err("mode='replace' requires old_string".into()),
        (_, _, Some(old)) => {
            let cur = std::fs::read_to_string(&p).map_err(|e| io_err(&a.file_path, e))?;
            let n = cur.matches(old).count();
            err_if(n == 0, format!("old_string not found in '{}'", a.file_path))?;
            err_if(!a.replace_all && n > 1, format!("old_string matched {n} times"))?;
            let next = if a.replace_all {
                cur.replace(old, &a.new_string)
            } else {
                cur.replacen(old, &a.new_string, 1)
            };
            (format!("Updated {} ({n} replacement(s))", a.file_path), next)
        }
    };
    std::fs::write(&p, body).map_err(|e| io_err(&a.file_path, e))?;
    Ok(msg)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SearchScopePolicy {
    pub blocked_roots: Vec<String>,
    pub blocked_markers: Vec<String>,
    pub max_top_level_subdirs: usize,
}
impl Default for SearchScopePolicy {
    fn default() -> Self {
        Self { blocked_roots: vec![], blocked_markers: vec![], max_top_level_subdirs: 150 }
    }
}

pub(crate) fn compile_glob(p: &str) -> Result<GlobMatcher, String> {
    let t = p.trim();
    err_if(t.is_empty(), "glob pattern must not be empty")?;
    let g = Glob::new(t.strip_prefix("./").unwrap_or(t));
    g.map(|g| g.compile_matcher()).map_err(|e| format!("Invalid glob '{p}': {e}"))
}

pub(crate) fn guard_scope_boundary(target: &Path, pol: &SearchScopePolicy, tool: &str) -> Result<(), String> {
    let norm = canon(target);
    let s = norm.to_string_lossy();
    let sys = norm == Path::new("/") || norm.components().count() <= 2;
    let home = std::env::var_os("HOME").map(PathBuf::from).is_some_and(|h| norm == canon(&h));
    let blk_r = pol.blocked_roots.iter().any(|b| {
        let t = b.trim().trim_end_matches('/');
        !t.is_empty() && if t.starts_with('/') { s == t } else { norm.ends_with(t) }
    });
    let blk_m =
        pol.blocked_markers.iter().any(|m| !m.trim().is_empty() && norm.join(m.trim()).exists());
    err_if(sys || home || blk_r || blk_m, format!("{tool} refused broad recursive scan of '{s}'"))
}

pub(crate) fn guard_scope(target: &Path, pol: &SearchScopePolicy, tool: &str) -> Result<(), String> {
    guard_scope_boundary(target, pol, tool)?;
    let norm = canon(target);
    let s = norm.to_string_lossy();
    let cap = pol.max_top_level_subdirs;
    let wide = cap > 0
        && norm.is_dir()
        && std::fs::read_dir(&norm).ok().is_some_and(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.file_type().is_ok_and(|t| t.is_dir())
                        && e.file_name()
                            .to_str()
                            .is_some_and(|x| !x.starts_with('.') && !SKIP_DIRS.contains(&x))
                })
                .nth(cap - 1)
                .is_some()
        });
    err_if(wide, format!("{tool} refused broad recursive scan of '{s}'"))
}

enum Mode {
    Glob(GlobMatcher),
    Grep(grep_regex::RegexMatcher, Option<GlobMatcher>),
}

pub(crate) enum WalkMode {
    Glob(GlobArgs),
    Grep(GrepArgs),
}

pub(crate) fn walk_sync(
    working_dir: Option<&Path>,
    walk_policy: Option<&crate::policy::SafeFs>,
    path: Option<String>,
    lim: usize,
    secs: u64,
    walk_mode: WalkMode,
) -> Result<String, String> {
    let mode = match walk_mode {
        WalkMode::Glob(a) => Mode::Glob(compile_glob(&a.pattern)?),
        WalkMode::Grep(a) => {
            let re = RegexMatcherBuilder::new()
                .case_insensitive(a.case_insensitive)
                .build(&a.pattern)
                .map_err(|e| format!("Invalid regex: {e}"))?;
            let flt = a.glob.as_deref().map(compile_glob).transpose()?;
            Mode::Grep(re, flt)
        }
    };
    let raw = path.as_deref().unwrap_or(".");
    let base = resolve_unjailed_path(working_dir, raw)?;
    err_if(!base.exists(), format!("Path '{raw}' does not exist"))?;
    let cr = working_dir.map(canon);
    let entry_policy = walk_policy.cloned();
    let mut wb = WalkBuilder::new(&base);
    if walk_policy.is_none() {
        wb.hidden(false);
    }
    wb.standard_filters(walk_policy.is_some())
        .git_ignore(true)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(move |e| {
            if e.depth() == 0 {
                return true;
            }
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            if is_dir && e.file_name().to_str().is_some_and(|n| SKIP_DIRS.contains(&n)) {
                return false;
            }
            entry_policy
                .as_ref()
                .is_none_or(|pol| pol.allows_walk_entry(e.path(), false))
        });
    let dl = Instant::now() + Duration::from_secs(secs.clamp(1, 30));
    let (mut hits, mut bytes, mut visited, mut note) = (Vec::new(), 0usize, 0usize, None);
    let mut push = |row: String| {
        if hits.len() >= lim {
            note = Some("truncated");
            return false;
        }
        if !hits.is_empty() && bytes + row.len() + 1 > MAX_SEARCH_COLLECT_BYTES {
            note = Some("byte_limit");
            return false;
        }
        bytes += row.len() + 1;
        hits.push(row);
        true
    };
    let mut sb = SearcherBuilder::new();
    let mut sr = sb.binary_detection(BinaryDetection::quit(0)).line_number(true).build();
    for entry in wb.build().flatten() {
        visited += 1;
        if visited > 250_000 {
            note = Some("scan_limit");
            break;
        }
        if visited % 128 == 0 && Instant::now() >= dl {
            note = Some("deadline");
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let p = entry.path();
        if walk_policy.is_some_and(|pol| !pol.allows_walk_entry(p, true)) {
            continue;
        }
        let sub = cr.as_deref().and_then(|x| p.strip_prefix(x).ok());
        let mut rel = sub
            .or_else(|| p.strip_prefix(&base).ok())
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() {
            rel = p.file_name().unwrap_or_default().to_string_lossy().into();
        }
        match &mode {
            Mode::Glob(gm) => {
                if gm.is_match(&rel) && !push(rel) {
                    break;
                }
            }
            Mode::Grep(re, flt) => {
                let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if flt.as_ref().is_some_and(|fg| !fg.is_match(&rel) && !fg.is_match(n)) {
                    continue;
                }
                let mut stop = false;
                let _ = sr.search_path(
                    re,
                    p,
                    UTF8(|ln, txt| {
                        let (t, _) =
                            truncate_chars_with_ellipsis(txt.trim_end_matches(['\r', '\n']), 300);
                        stop = !push(format!("{rel}:{ln}:{t}"));
                        Ok(!stop)
                    }),
                );
                if stop {
                    break;
                }
            }
        }
    }
    if hits.is_empty() {
        return Ok(note.map_or("(no matches)", |_| "(no matches before scan limit)").into());
    }
    let mut out = hits.join("\n");
    if let Some(n) = note {
        out.push_str(&format!("\n... [{n} at {} results]", hits.len()));
    }
    Ok(out)
}

#[cfg(unix)]
fn current_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .ok()
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .and_then(|h| std::fs::metadata(h).ok())
        })
        .map(|m| m.uid())
        .unwrap_or(0)
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn default_tool_output_spill_dir() -> PathBuf {
    let base = std::env::var_os("SWARM_TMP_ROOT")
        .and_then(|v| {
            let s = v.to_string_lossy();
            let t = s.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(format!("impromptu-{}", current_uid())));
    base.join("tool-outputs")
}

fn verify_private_dir(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("spill dir stat {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("spill dir '{}' is not a regular directory", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = current_uid();
        if meta.uid() != uid {
            return Err(format!("spill dir '{}' is not owned by uid {uid}", dir.display()));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(format!(
                "spill dir '{}' has group/other permissions ({:#o})",
                dir.display(),
                meta.mode() & 0o777
            ));
        }
    }
    Ok(())
}

fn ensure_private_spill_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(_) => verify_private_dir(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                    let _ = std::fs::create_dir_all(parent);
                }
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(dir) {
                    Ok(()) => {}
                    Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(ce) => return Err(format!("spill dir create {}: {ce}", dir.display())),
                }
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(dir)
                .map_err(|ce| format!("spill dir create {}: {ce}", dir.display()))?;
            verify_private_dir(dir)
        }
        Err(e) => Err(format!("spill dir stat {}: {e}", dir.display())),
    }
}

fn prune_spill_dir(dir: &Path, max_age: Duration, max_files: usize) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut kept = Vec::new();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if max_age > Duration::ZERO && now.duration_since(mtime).is_ok_and(|age| age > max_age) {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
            continue;
        }
        kept.push((mtime, path));
    }
    if kept.len() > max_files {
        kept.sort_by_key(|(mtime, _)| *mtime);
        let drop_n = kept.len() - max_files;
        for (_, path) in kept.into_iter().take(drop_n) {
            if std::fs::remove_file(path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn write_private_spill_file(
    dir: &Path,
    file_prefix: &str,
    seq: &AtomicU64,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    for _ in 0..32 {
        let n = seq.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{file_prefix}-{pid}-{ts}-{n}.txt"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                f.write_all(bytes).map_err(|e| format!("spill write: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("spill create: {e}")),
        }
    }
    Err("spill create: exceeded unique filename attempts".into())
}

#[derive(Debug, Clone)]
pub struct FsSpillSink {
    pub dir: PathBuf,
    pub policy: SpillPolicy,
}

impl FsSpillSink {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            policy: SpillPolicy {
                file_prefix: "output-fs".to_string(),
                max_age_secs: SPILL_MAX_AGE.as_secs(),
                max_files: SPILL_MAX_FILES.saturating_sub(1),
                ..SpillPolicy::default()
            },
        }
    }

    pub fn spill_sync(&self, bytes: &[u8]) -> Result<SpillRef, String> {
        ensure_private_spill_dir(&self.dir)?;
        let _ = prune_spill_dir(
            &self.dir,
            Duration::from_secs(self.policy.max_age_secs),
            self.policy.max_files,
        );
        let prefix = if self.policy.file_prefix.trim().is_empty() {
            "output-fs"
        } else {
            self.policy.file_prefix.as_str()
        };
        let path = write_private_spill_file(&self.dir, prefix, &FS_SPILL_SEQ, bytes)?;
        register_spill_path(&path);
        Ok(SpillRef { locator: path.display().to_string(), bytes: bytes.len() })
    }
}

impl SpillSink for FsSpillSink {
    fn spill<'a>(
        &'a self,
        _label: &'a str,
        bytes: &'a [u8],
    ) -> RefFut<'a, Result<SpillRef, String>> {
        Box::pin(async move { self.spill_sync(bytes) })
    }

    fn prune<'a>(&'a self) -> RefFut<'a, Result<usize, String>> {
        Box::pin(async move {
            Ok(prune_spill_dir(
                &self.dir,
                Duration::from_secs(self.policy.max_age_secs),
                self.policy.max_files,
            ))
        })
    }
}

fn spill_fs_output(dir: &Path, full: &str) -> Result<PathBuf, String> {
    FsSpillSink::new(dir.to_path_buf())
        .spill_sync(full.as_bytes())
        .map(|r| PathBuf::from(r.locator))
}

pub(crate) fn truncate_head_tail_with_spill(output: &str, spill_dir: Option<&Path>) -> String {
    let spans = line_spans(output);
    if output.len() <= MAX_TOOL_OUTPUT_BYTES && spans.len() <= MAX_TOOL_OUTPUT_LINES {
        return output.into();
    }
    let default_dir;
    let dir = match spill_dir {
        Some(d) => d,
        None => {
            default_dir = default_spill_dir();
            &default_dir
        }
    };
    let spill = spill_fs_output(dir, output);
    let format_clause = |offset: usize| match &spill {
        Ok(p) => {
            let s = p.display();
            format!(
                "full output saved to: {s} — inspect with read_file(file_path=\"{s}\", offset={offset}, limit=500)"
            )
        }
        Err(e) => format!("spill failed: {e}"),
    };
    let total_lines = spans.len();
    let total_bytes = output.len();
    let clause_reserve = format_clause(total_lines + 1).len() + 200;
    let dyn_reserve = SPILL_NOTICE_RESERVE.max(clause_reserve);
    let reserve = if MAX_TOOL_OUTPUT_BYTES > dyn_reserve + 64 { dyn_reserve } else { 0 };
    let budget = MAX_TOOL_OUTPUT_BYTES - reserve;
    let head_max_lines = MAX_TOOL_OUTPUT_LINES / 2;
    let tail_max_lines = MAX_TOOL_OUTPUT_LINES - head_max_lines;
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;

    let (mut head_end, mut head_kept) = (0usize, 0usize);
    for &(s, e) in &spans {
        if head_kept >= head_max_lines || head_end + (e - s) > head_budget {
            break;
        }
        head_end = e;
        head_kept += 1;
    }
    let (mut tail_start, mut tail_kept) = (output.len(), 0usize);
    for &(s, _) in spans[head_kept..].iter().rev() {
        if tail_kept >= tail_max_lines || output.len() - s > tail_budget {
            break;
        }
        tail_start = s;
        tail_kept += 1;
    }

    if head_kept > 0 && tail_kept > 0 && head_kept + tail_kept < spans.len() {
        let head_slice = &output[..head_end];
        let tail_slice = &output[tail_start..];
        let t_start = spans.len() - tail_kept + 1;
        let omitted_lines = spans.len() - head_kept - tail_kept;
        let omitted_bytes = tail_start.saturating_sub(head_end);
        let clause = format_clause(head_kept + 1);
        let sep = if head_slice.ends_with('\n') { "\n" } else { "\n\n" };
        return format!(
            "{head_slice}{sep}... [head+tail truncated: showing lines 1..={head_kept} and {t_start}..={total_lines} of {total_lines} ({omitted_lines} lines / {omitted_bytes} bytes omitted; {clause})]\n\n{tail_slice}"
        );
    }

    let head_cut = floor_char_boundary(output, head_budget);
    let tail_cut = ceil_char_boundary(output, output.len().saturating_sub(tail_budget).max(head_cut));
    let head_slice = &output[..head_cut];
    let tail_slice = &output[tail_cut..];
    let omitted_bytes = tail_cut.saturating_sub(head_cut);
    let clause = format_clause(1);
    format!(
        "{head_slice}\n\n... [head+tail truncated: partial head ({} bytes) + tail ({} bytes) of {total_bytes} bytes, {omitted_bytes} bytes omitted, total_lines={total_lines}; {clause}]\n\n{tail_slice}",
        head_slice.len(),
        tail_slice.len()
    )
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

pub fn read_file_tool_in(r: Option<PathBuf>) -> Func {
    read_file_tool_with_spill(r, None)
}

pub fn read_file_tool_with_spill(r: Option<PathBuf>, spill_dir: Option<PathBuf>) -> Func {
    read_file_tool_with_backend(r, spill_dir, None)
}

async fn check_backend_refusal(
    backend: &Option<Arc<dyn ReadOperations>>,
    name: &str,
    args: &impl Serialize,
) -> Result<(), String> {
    if let Some(b) = backend {
        let call = ToolCall {
            id: String::new(),
            name: name.into(),
            args: serde_json::to_value(args).map_err(|e| e.to_string())?,
            signature: None,
        };
        b.would_refuse(&call).await.into_result()?;
    }
    Ok(())
}

fn ctx_trusted_path(inp: &impromptu_core::Input, key: &str) -> Option<PathBuf> {
    use impromptu_core::tool::ContextToolExt as _;
    inp.ctx
        .as_ref()?
        .trusted()
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Returns a `Spawn`-provisioned workspace root (`trusted["workspace_cwd"]`), set strictly when
/// `workspace_create` provisioned an isolated worktree/clone from a jail-contained source.
pub(crate) fn ctx_workspace_cwd(inp: &impromptu_core::Input) -> Option<PathBuf> {
    ctx_trusted_path(inp, "workspace_cwd")
}

/// Returns a caller-specified per-child working directory (`trusted["spawn_cwd"]`), which shifts
/// relative-path resolution only and NEVER replaces or widens parent `SafeFs::jail_roots`.
pub(crate) fn ctx_spawn_cwd(inp: &impromptu_core::Input) -> Option<PathBuf> {
    ctx_trusted_path(inp, "spawn_cwd")
}

pub(crate) fn ctx_effective_cwd(inp: &impromptu_core::Input) -> Option<PathBuf> {
    ctx_spawn_cwd(inp).or_else(|| ctx_workspace_cwd(inp))
}

pub(crate) fn read_file_tool_with_backend(
    r: Option<PathBuf>,
    spill_dir: Option<PathBuf>,
    backend: Option<Arc<dyn ReadOperations>>,
) -> Func {
    let d = "Read a workspace file (text or inline media).";
    Func::tool_typed(TOOL_READ_FILE, d, move |a: ReadArgs, inp| {
        let r = ctx_effective_cwd(&inp).or_else(|| r.clone());
        let (spill_dir, backend) = (spill_dir.clone(), backend.clone());
        async move {
            let resolved_path = resolve_unjailed_path(r.as_deref(), &a.file_path)?;
            check_backend_refusal(&backend, TOOL_READ_FILE, &a).await?;
            let req = ReadFileRequest {
                file_path: a.file_path,
                resolved_path,
                offset: a.offset,
                limit: a.limit,
                root_dir: r,
                spill_dir: spill_dir.clone(),
            };
            match backend {
                Some(b) => {
                    let mut out = b.read_file(req).await?;
                    if let serde_json::Value::String(txt) = &out.value {
                        out.value = serde_json::Value::String(truncate_head_tail_with_spill(
                            txt,
                            spill_dir.as_deref(),
                        ));
                    }
                    Ok(out)
                }
                None => LocalFsBackend.read_file(req).await,
            }
        }
    })
    .with_door(DoorClass::Read)
}

pub fn edit_file_tool_in(r: Option<PathBuf>) -> Func {
    edit_file_tool_with_backend(r, None)
}

pub(crate) fn edit_file_tool_with_backend(
    r: Option<PathBuf>,
    backend: Option<Arc<dyn ReadOperations>>,
) -> Func {
    let d = "Create or edit a workspace file.";
    Func::tool_typed(TOOL_EDIT_FILE, d, move |a: EditArgs, inp| {
        let r = ctx_effective_cwd(&inp).or_else(|| r.clone());
        let backend = backend.clone();
        async move {
            let resolved_path = resolve_unjailed_path(r.as_deref(), &a.file_path)?;
            check_edit_preconditions(&a)?;
            check_backend_refusal(&backend, TOOL_EDIT_FILE, &a).await?;
            let req = EditFileRequest {
                file_path: a.file_path,
                resolved_path,
                mode: a.mode,
                old_string: a.old_string,
                new_string: a.new_string,
                replace_all: a.replace_all,
                root_dir: r,
            };
            let msg = match backend {
                Some(b) => b.edit_file(req).await?,
                None => LocalFsBackend.edit_file(req).await?,
            };
            Ok(Output::text(msg))
        }
    })
    .with_door(DoorClass::TwoWay)
}

pub(crate) fn search_tools(
    c: crate::Fs,
    explicit_walk_policy: Option<crate::policy::SafeFs>,
) -> [Func; 2] {
    let c2 = c.clone();
    let wp1 = explicit_walk_policy.clone();
    let wp2 = explicit_walk_policy;
    let glob = Func::tool_typed(
        TOOL_GLOB,
        "Bounded .gitignore-aware file glob.",
        move |a: GlobArgs, inp| {
            let eff_cwd = ctx_effective_cwd(&inp);
            let mut c = c.clone();
            if let Some(ref wd) = eff_cwd {
                c.root_dir = Some(wd.clone());
            }
            let t = crate::ctx_timeout(&inp);
            let walk_policy = wp1
                .clone()
                .or_else(|| {
                    inp.ctx.as_ref().and_then(|ctx| {
                        ctx.extensions.get::<crate::policy::SafeFs>().map(|p| (*p).clone())
                    })
                })
                .map(|p| p.for_input(&inp));
            async move {
                let _ = compile_glob(&a.pattern)?;
                let raw = a.path.as_deref().unwrap_or(".");
                let resolved_base = resolve_unjailed_path(c.root_dir.as_deref(), raw)?;
                check_backend_refusal(&c.backend, TOOL_GLOB, &a).await?;
                let lim = a.limit.unwrap_or(200).clamp(1, 1000);
                let req = GlobRequest {
                    pattern: a.pattern,
                    path: a.path,
                    resolved_base,
                    limit: lim,
                    timeout_secs: t,
                    root_dir: c.root_dir.clone(),
                    search_scope: c.search_scope.clone(),
                    walk_policy,
                };
                let raw_out = match &c.backend {
                    Some(b) => b.glob(req).await?,
                    None => LocalFsBackend.glob(req).await?,
                };
                Ok(Output::text(truncate_head_tail_with_spill(&raw_out, c.spill_dir.as_deref())))
            }
        },
    )
    .with_door(DoorClass::Read);
    let grep = Func::tool_typed(
        TOOL_GREP,
        "Bounded .gitignore-aware regex grep.",
        move |a: GrepArgs, inp| {
            let eff_cwd = ctx_effective_cwd(&inp);
            let mut c = c2.clone();
            if let Some(ref wd) = eff_cwd {
                c.root_dir = Some(wd.clone());
            }
            let t = crate::ctx_timeout(&inp);
            let walk_policy = wp2
                .clone()
                .or_else(|| {
                    inp.ctx.as_ref().and_then(|ctx| {
                        ctx.extensions.get::<crate::policy::SafeFs>().map(|p| (*p).clone())
                    })
                })
                .map(|p| p.for_input(&inp));
            async move {
                err_if(a.pattern.is_empty(), "grep pattern must not be empty")?;
                if let Some(ref g) = a.glob {
                    let _ = compile_glob(g)?;
                }
                let _ = RegexMatcherBuilder::new()
                    .case_insensitive(a.case_insensitive)
                    .build(&a.pattern)
                    .map_err(|e| format!("Invalid regex: {e}"))?;
                let raw = a.path.as_deref().unwrap_or(".");
                let resolved_base = resolve_unjailed_path(c.root_dir.as_deref(), raw)?;
                check_backend_refusal(&c.backend, TOOL_GREP, &a).await?;
                let lim = a.limit.unwrap_or(100).clamp(1, 500);
                let req = GrepRequest {
                    pattern: a.pattern,
                    path: a.path,
                    resolved_base,
                    glob: a.glob,
                    case_insensitive: a.case_insensitive,
                    limit: lim,
                    timeout_secs: t,
                    root_dir: c.root_dir.clone(),
                    search_scope: c.search_scope.clone(),
                    walk_policy,
                };
                let raw_out = match &c.backend {
                    Some(b) => b.grep(req).await?,
                    None => LocalFsBackend.grep(req).await?,
                };
                Ok(Output::text(truncate_head_tail_with_spill(&raw_out, c.spill_dir.as_deref())))
            }
        },
    )
    .with_door(DoorClass::Read);
    [glob, grep]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fs_spill_sink_writes_private_file_and_prunes_overflow() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sink = FsSpillSink::new(tmp.path().join("spill"));
        sink.policy.max_files = 1;
        let dyn_sink: &dyn SpillSink = &sink;
        let r1 = dyn_sink.spill("fs", b"alpha").await.unwrap();
        let r2 = dyn_sink.spill("fs", b"beta").await.unwrap();
        assert_eq!(r1.bytes, 5);
        assert!(Path::new(&r2.locator).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&r2.locator).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(dyn_sink.prune().await.unwrap(), 1);
        assert_eq!(std::fs::read_dir(&sink.dir).unwrap().count(), 1);
    }
}
