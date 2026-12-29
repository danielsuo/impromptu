//! Skill filesystem discovery, `AGENTS.md` lookup, and workspace-aware catalog loading.

use crate::contract::{
    normalize_channel_key, role_id_eq, validate_channel_prompt_files,
    validate_confined_relative_path, MAX_CHANNEL_PROMPT_FILE_BYTES, MAX_CHANNEL_PROMPT_FILES,
    MAX_CHANNEL_PROMPT_TOTAL_BYTES,
};
use crate::guards::{match_skill_for_context, TurnMatchContext};
use crate::handlers::{
    BundledSkills, ChannelPromptFiles, DynamicSkillPaths, RoleSkillBindings, Skills, SkillsConfig,
};
use crate::isolation;
use crate::markdown::{
    compose_skill_overlay, is_skill_md, parse_skill_markdown, read_skill_md, src_str, LoadedSkill,
    Skill, SkillOverlayMode,
};
use crate::sync;
use crate::watch;
use crate::local_io::{
    asset_allowed, canonical_root_check, discover_assets_from_paths, has_ext_ci, load_config_json,
    resolve_path, resolve_path_with_roots, try_load_config_section, DiscoveredAsset,
};
use impromptu_core::pkg::runtime::config_path;
use impromptu_core::tool::{ContextToolExt, LexicalPathGuard, PathGuard};
use impromptu_core::Context;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

const SKIP_SKILL_SUBDIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    "evals",
    "testdata",
    "references",
    "assets",
    "scripts",
];

fn check_skill_dir(dir: &Path, root: &Path) -> Result<PathBuf, String> {
    if dir != root {
        if let Some(name) = dir.file_name().and_then(|s| s.to_str()) {
            if SKIP_SKILL_SUBDIRS.contains(&name) {
                return Err(format!("skipped non-skill directory '{}'", dir.display()));
            }
        }
    }
    Ok(dir.to_path_buf())
}

pub(crate) fn discover_skill_assets(
    target: &Path,
    roots: &[(&str, &Path)],
) -> Vec<DiscoveredAsset> {
    discover_assets_from_paths(
        &[target.to_string_lossy().into_owned()],
        None,
        roots,
        "skills",
        &check_skill_dir,
        &is_skill_md,
    )
    .unwrap_or_default()
}

fn combine_content_hashes(base: Option<&str>, overlay: Option<&str>) -> Option<String> {
    match (base, overlay) {
        (Some(b), Some(o)) => Some(sync::raw_content_digest(&format!("{b}\n{o}"))),
        (Some(b), None) => Some(b.to_string()),
        (None, Some(o)) => Some(o.to_string()),
        (None, None) => None,
    }
}

fn overlay_already_attached(base: &Skill, overlay_path: &Path) -> bool {
    if overlay_path.as_os_str().is_empty() {
        return false;
    }
    let canon = canon_or_self(overlay_path);
    base.overlay_paths
        .iter()
        .any(|existing| canon_or_self(existing) == canon)
}

fn merge_loaded_overlay(base: &mut LoadedSkill, incoming: LoadedSkill) {
    if overlay_already_attached(&base.skill, &incoming.skill.path) {
        return;
    }
    let incoming_hash = incoming.content_hash;
    compose_skill_overlay(&mut base.skill, incoming.skill);
    base.content_hash =
        combine_content_hashes(base.content_hash.as_deref(), incoming_hash.as_deref());
}

fn orphan_append_error(skill: &Skill) -> String {
    format!(
        "{}: skill '{}' declares mode: append but no base skill '{}' exists in lower layers",
        src_str(skill),
        skill.name,
        skill.name
    )
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Applies `incoming` onto `by` in bottom-to-top precedence order:
/// - [`SkillOverlayMode::Replace`] replaces any existing entry of the same name.
/// - [`SkillOverlayMode::Append`] composes additively onto the existing base entry (idempotent on
///   canonical overlay path), or records a validation error when `strict_md` is true and no base
///   entry exists.
pub(crate) fn compose_loaded_skill(
    by: &mut BTreeMap<String, LoadedSkill>,
    incoming: LoadedSkill,
    strict_md: bool,
    md_errors: &mut Vec<String>,
) {
    if incoming.skill.name.is_empty() {
        return;
    }
    match incoming.skill.mode {
        SkillOverlayMode::Replace => {
            // Re-scanning the exact same canonical base file (e.g. a directory listed in
            // `paths` that is also scanned as `<workspace>/skills`) must not wipe overlays
            // already composed on top of it.
            if let Some(existing) = by.get(&incoming.skill.name) {
                if same_canonical_path(&existing.skill.path, &incoming.skill.path) {
                    return;
                }
            }
            by.insert(incoming.skill.name.clone(), incoming);
        }
        SkillOverlayMode::Append => {
            if let Some(base) = by.get_mut(&incoming.skill.name) {
                merge_loaded_overlay(base, incoming);
            } else if strict_md {
                md_errors.push(orphan_append_error(&incoming.skill));
            }
        }
    }
}

fn compose_ordered_skills(
    raw: Vec<LoadedSkill>,
    strict_md: bool,
) -> Result<Vec<LoadedSkill>, Vec<String>> {
    let mut out: Vec<LoadedSkill> = Vec::new();
    let mut idx_by_name: HashMap<String, usize> = HashMap::new();
    let mut errs: Vec<String> = Vec::new();
    for incoming in raw {
        if incoming.skill.name.is_empty() {
            continue;
        }
        match incoming.skill.mode {
            SkillOverlayMode::Replace => {
                if let Some(&idx) = idx_by_name.get(&incoming.skill.name) {
                    if !same_canonical_path(&out[idx].skill.path, &incoming.skill.path) {
                        out[idx] = incoming;
                    }
                } else {
                    let idx = out.len();
                    idx_by_name.insert(incoming.skill.name.clone(), idx);
                    out.push(incoming);
                }
            }
            SkillOverlayMode::Append => {
                if let Some(&idx) = idx_by_name.get(&incoming.skill.name) {
                    merge_loaded_overlay(&mut out[idx], incoming);
                } else if strict_md {
                    errs.push(orphan_append_error(&incoming.skill));
                }
            }
        }
    }
    if errs.is_empty() {
        Ok(out)
    } else {
        Err(errs)
    }
}

pub(crate) fn load_raw_skills_with_origin_checked(
    target: &Path,
    roots: &[(&str, &Path)],
    origin: &str,
) -> Result<Vec<LoadedSkill>, Vec<String>> {
    let via = Some(target.display().to_string());
    if target.is_file() && has_ext_ci(target, &["md"]) {
        let raw = std::fs::read_to_string(target)
            .map_err(|e| vec![format!("{}: read failed: {e}", target.display())])?;
        let skill = watch::validate_skill_markdown(target, &raw).map_err(|e| vec![e])?;
        return Ok(vec![LoadedSkill {
            skill,
            origin: origin.into(),
            via,
            content_hash: Some(sync::raw_content_digest(&raw)),
        }]);
    }
    let discovered = discover_assets_from_paths(
        &[target.to_string_lossy().into_owned()],
        None,
        roots,
        "skills",
        &check_skill_dir,
        &is_skill_md,
    )
    .map_err(|e| vec![e])?;
    let mut out = Vec::new();
    let mut errs = Vec::new();
    for asset in discovered {
        let raw = match std::fs::read_to_string(&asset.path) {
            Ok(s) => s,
            Err(e) => {
                errs.push(format!("{}: read failed: {e}", asset.path.display()));
                continue;
            }
        };
        match watch::validate_skill_markdown(&asset.path, &raw) {
            Ok(skill) => {
                if !asset_allowed(
                    &asset.include_only,
                    &asset.exclude,
                    &skill.name,
                    &asset.path,
                ) {
                    continue;
                }
                out.push(LoadedSkill {
                    skill,
                    origin: origin.into(),
                    via: via.clone(),
                    content_hash: Some(sync::raw_content_digest(&raw)),
                });
            }
            Err(e) => errs.push(e),
        }
    }
    if errs.is_empty() {
        Ok(out)
    } else {
        Err(errs)
    }
}

pub(crate) fn load_skills_with_origin_checked(
    target: &Path,
    roots: &[(&str, &Path)],
    origin: &str,
) -> Result<Vec<LoadedSkill>, Vec<String>> {
    let raw = load_raw_skills_with_origin_checked(target, roots, origin)?;
    compose_ordered_skills(raw, true)
}

fn load_raw_skills_with_origin(
    target: &Path,
    roots: &[(&str, &Path)],
    origin: &str,
) -> Vec<LoadedSkill> {
    let via = Some(target.display().to_string());
    if target.is_file() && has_ext_ci(target, &["md"]) {
        return read_skill_md(target)
            .map(|skill| LoadedSkill {
                skill,
                origin: origin.into(),
                via,
                content_hash: None,
            })
            .into_iter()
            .collect();
    }
    let Ok(discovered) = discover_assets_from_paths(
        &[target.to_string_lossy().into_owned()],
        None,
        roots,
        "skills",
        &check_skill_dir,
        &is_skill_md,
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for asset in discovered {
        let Some(skill) = read_skill_md(&asset.path) else {
            continue;
        };
        if !asset_allowed(
            &asset.include_only,
            &asset.exclude,
            &skill.name,
            &asset.path,
        ) {
            continue;
        }
        out.push(LoadedSkill {
            skill,
            origin: origin.into(),
            via: via.clone(),
            content_hash: None,
        });
    }
    out
}

fn load_skills_with_origin(
    target: &Path,
    roots: &[(&str, &Path)],
    origin: &str,
) -> Vec<LoadedSkill> {
    let raw = load_raw_skills_with_origin(target, roots, origin);
    compose_ordered_skills(raw, false).unwrap_or_default()
}

pub fn load_skills_with_roots(target: &Path, roots: &[(&str, &Path)]) -> Vec<Skill> {
    load_skills_with_origin(target, roots, "")
        .into_iter()
        .map(|ls| ls.skill)
        .collect()
}

pub fn load_skills(target: &Path) -> Vec<Skill> {
    load_skills_with_roots(target, &[])
}

fn match_skill_for_input(s: &Skill, user_input: &str) -> Option<(&'static str, String)> {
    match_skill_for_context(
        s,
        "skill",
        &TurnMatchContext {
            user_input: user_input.to_string(),
            ..Default::default()
        },
    )
}

pub(crate) fn match_turn_skills_for_context<'a>(
    skills: &'a [LoadedSkill],
    ctx: &TurnMatchContext,
) -> Vec<(&'a LoadedSkill, &'static str, String)> {
    skills
        .iter()
        .filter_map(|ls| {
            match_skill_for_context(&ls.skill, &ls.origin, ctx).map(|(t, m)| (ls, t, m))
        })
        .collect()
}

pub fn match_turn_skills<'a>(skills: &'a [Skill], user_input: &str) -> Vec<&'a Skill> {
    skills
        .iter()
        .filter(|s| match_skill_for_input(s, user_input).is_some())
        .collect()
}

fn update_commonmark_fence(line: &str, active_fence: &mut Option<(char, usize)>) -> bool {
    if line.starts_with('\t') {
        return false;
    }
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return false;
    }
    let trimmed = &line[leading..];
    let Some(first) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') else {
        return false;
    };
    let run_len = trimmed.bytes().take_while(|&b| b == first as u8).count();
    if run_len < 3 {
        return false;
    }
    let rest = &trimmed[run_len..];
    if let Some((open_ch, open_len)) = *active_fence {
        if first == open_ch && run_len >= open_len && rest.bytes().all(|b| b == b' ' || b == b'\t')
        {
            *active_fence = None;
            return true;
        }
        return false;
    }
    if first == '`' && rest.contains('`') {
        return false;
    }
    *active_fence = Some((first, run_len));
    true
}

fn atx_heading(line: &str) -> Option<(u8, &str)> {
    if line.starts_with('\t') {
        return None;
    }
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    if leading > 3 {
        return None;
    }
    let trimmed = &line[leading..];
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=3).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = after.trim();
    let trimmed_hashes = text.trim_end_matches('#');
    if trimmed_hashes.is_empty() || trimmed_hashes.ends_with([' ', '\t']) {
        text = trimmed_hashes.trim_end();
    }
    Some((hashes as u8, text))
}

fn strip_section_number(s: &str) -> &str {
    let t = s.trim_start();
    let first = t.split_whitespace().next().unwrap_or("");
    let body = first.trim_end_matches(['.', ')', ':']);
    let is_num = !body.is_empty()
        && body.as_bytes()[0].is_ascii_digit()
        && body
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_alphabetic() || b == b'.');
    if is_num && first.len() < t.len() {
        t[first.len()..].trim_start()
    } else {
        t
    }
}

fn role_token_matches(raw_tok: &str, under: &str, hyphen: &str, spaced: &str) -> bool {
    let tok = raw_tok
        .trim()
        .trim_matches(['`', '"', '\''])
        .trim_start_matches('@');
    let tok = tok.strip_prefix("role:").unwrap_or(tok).trim();
    if tok.is_empty() {
        return false;
    }
    let low = tok.to_ascii_lowercase();
    if low == "*" || low == "all" || low == under || low == hyphen || low == spaced {
        return true;
    }
    let base = low.trim_end_matches(|c: char| c.is_ascii_digit());
    base.len() < low.len() && !base.is_empty() && (base == under || base == hyphen)
}

fn parens_or_list_matches(spec: &str, under: &str, hyphen: &str, spaced: &str) -> bool {
    if spec.contains('`') {
        let mut rem = spec;
        while let Some(start) = rem.find('`') {
            let after = &rem[start + 1..];
            let Some(end) = after.find('`') else {
                break;
            };
            if role_token_matches(&after[..end], under, hyphen, spaced) {
                return true;
            }
            rem = &after[end + 1..];
        }
        return false;
    }
    spec.split([',', '/', '|'])
        .any(|part| role_token_matches(part, under, hyphen, spaced))
}

/// Returns `Some(matches_active_role)` when an H2 heading denotes a role-specific section.
fn match_h2_role_heading(
    text: &str,
    under: &str,
    hyphen: &str,
    spaced: &str,
    allow_bare_suffix: bool,
) -> Option<bool> {
    let unnumbered = strip_section_number(text);
    if let Some((_, after)) = unnumbered.split_once(" Role (") {
        let inside = after.split(')').next().unwrap_or(after);
        return Some(parens_or_list_matches(inside, under, hyphen, spaced));
    }
    let low = unnumbered.to_ascii_lowercase();
    for pfx in ["role:", "role - ", "role – ", "role — "] {
        if low.starts_with(pfx) {
            return Some(parens_or_list_matches(
                &unnumbered[pfx.len()..],
                under,
                hyphen,
                spaced,
            ));
        }
    }
    if allow_bare_suffix {
        if let Some(title) = unnumbered.strip_suffix(" Role") {
            let words: Vec<&str> = title.split_whitespace().collect();
            let valid = (1..=3).contains(&words.len())
                && words.iter().all(|w| {
                    !matches!(
                        w.to_ascii_lowercase().as_str(),
                        "the" | "a" | "an" | "of" | "in" | "for" | "and" | "or"
                    ) && w
                        .bytes()
                        .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
                });
            if valid {
                return Some(role_token_matches(title, under, hyphen, spaced));
            }
        }
    }
    None
}

fn is_roles_container_heading(text: &str) -> bool {
    matches!(
        strip_section_number(text).to_ascii_lowercase().as_str(),
        "roles" | "role guidance" | "agent roles"
    )
}

fn match_h3_role_subheading(text: &str, under: &str, hyphen: &str, spaced: &str) -> Option<bool> {
    let unnumbered = strip_section_number(text);
    if let Some((_, after)) = unnumbered.split_once('(') {
        if let Some((inside, _)) = after.split_once(')') {
            return Some(parens_or_list_matches(inside, under, hyphen, spaced));
        }
    }
    let low = unnumbered.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("role:") {
        return Some(parens_or_list_matches(rest, under, hyphen, spaced));
    }
    None
}

/// Slices role-specific sections in `agents_md` for a narrow (`shell_access = false`) `role`,
/// preserving all shared sections and `role`'s own section while ignoring headings inside
/// CommonMark backtick/tilde code fences and indented code blocks.
pub fn scope_agents_md_to_role(agents_md: &str, role: &str) -> String {
    let trimmed = role.trim();
    if trimmed.is_empty() || agents_md.is_empty() {
        return agents_md.to_string();
    }
    let under = trimmed.to_ascii_lowercase().replace('-', "_");
    let hyphen = under.replace('_', "-");
    let spaced = under.replace('_', " ");

    let mut fence: Option<(char, usize)> = None;
    let mut candidate_role_h2 = 0usize;
    for line in agents_md.lines() {
        if !update_commonmark_fence(line, &mut fence) && fence.is_none() {
            if let Some((2, text)) = atx_heading(line) {
                if match_h2_role_heading(text, &under, &hyphen, &spaced, true).is_some() {
                    candidate_role_h2 += 1;
                }
            }
        }
    }
    let allow_bare = candidate_role_h2 >= 2;

    let mut out = String::with_capacity(agents_md.len());
    let mut fence: Option<(char, usize)> = None;
    let mut keep = true;
    let mut in_roles_container = false;
    for line in agents_md.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if !update_commonmark_fence(bare, &mut fence) && fence.is_none() {
            match atx_heading(bare) {
                Some((1, text)) => {
                    in_roles_container = is_roles_container_heading(text);
                    keep = true;
                }
                Some((2, text)) => {
                    in_roles_container = is_roles_container_heading(text);
                    keep = match_h2_role_heading(text, &under, &hyphen, &spaced, allow_bare)
                        .unwrap_or(true);
                }
                Some((3, text)) if in_roles_container => {
                    if let Some(own) = match_h3_role_subheading(text, &under, &hyphen, &spaced) {
                        keep = own;
                    }
                }
                _ => {}
            }
        }
        if keep {
            out.push_str(line);
        }
    }
    out
}

/// Reads up to `max_bytes` of valid UTF-8 from `path` without allocating past `max_bytes + 1`.
/// Returns `(content, was_truncated_at_max_bytes)`.
pub(crate) fn read_bounded_utf8_file(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("failed to open '{}': {e}", path.display()))?;
    let cap = max_bytes.saturating_add(1);
    let mut buf = Vec::new();
    file.take(cap as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    if buf.len() <= max_bytes {
        let s = String::from_utf8(buf)
            .map_err(|e| format!("'{}' is not valid UTF-8: {e}", path.display()))?;
        return Ok((s, false));
    }
    buf.truncate(max_bytes);
    match std::str::from_utf8(&buf) {
        Ok(s) => Ok((s.to_string(), true)),
        Err(e) if e.error_len().is_none() => {
            buf.truncate(e.valid_up_to());
            let s = String::from_utf8(buf)
                .map_err(|err| format!("'{}' is not valid UTF-8: {err}", path.display()))?;
            Ok((s, true))
        }
        Err(e) => Err(format!("'{}' is not valid UTF-8: {e}", path.display())),
    }
}

/// Resolves a confined relative path (`pinned_skills` or channel `prompt_files`) against
/// `roots`, inspecting every path segment via `symlink_metadata` to reject `..`, absolute paths,
/// symlink escapes, broken symlinks, non-regular files, and credential files.
/// Returns `Ok(None)` only when the path is cleanly absent across all roots.
pub fn resolve_confined_relative_file(
    ctx: &str,
    raw: &str,
    roots: &[PathBuf],
    require_skill_md: bool,
) -> Result<Option<PathBuf>, String> {
    let norm = validate_confined_relative_path(ctx, raw, require_skill_md)?;
    let mut seen_roots = HashSet::new();
    for root in roots {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        if !seen_roots.insert(canon_root.clone()) {
            continue;
        }
        let mut cur = canon_root.clone();
        let mut missing = false;
        for seg in norm.split('/') {
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let target = std::fs::canonicalize(&cur).map_err(|_| {
                            format!(
                                "invalid {ctx} '{raw}': broken or unreadable symlink under '{}'",
                                canon_root.display()
                            )
                        })?;
                        if !target.starts_with(&canon_root) {
                            return Err(format!(
                                "invalid {ctx} '{raw}': symlink escapes allowed root '{}'",
                                canon_root.display()
                            ));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    missing = true;
                    break;
                }
                Err(e) => {
                    return Err(format!(
                        "invalid {ctx} '{raw}': cannot inspect '{}': {e}",
                        cur.display()
                    ));
                }
            }
        }
        if missing {
            continue;
        }
        let canon_file = std::fs::canonicalize(&cur)
            .map_err(|e| format!("invalid {ctx} '{raw}': cannot canonicalize '{}': {e}", cur.display()))?;
        if !canon_file.starts_with(&canon_root) {
            return Err(format!(
                "invalid {ctx} '{raw}': path escapes allowed root '{}'",
                canon_root.display()
            ));
        }
        let meta = std::fs::metadata(&canon_file)
            .map_err(|e| format!("invalid {ctx} '{raw}': cannot stat '{}': {e}", canon_file.display()))?;
        if !meta.is_file() {
            return Err(format!(
                "invalid {ctx} '{raw}': '{}' is not a regular file",
                canon_file.display()
            ));
        }
        LexicalPathGuard
            .check_credential_path(&norm, &canon_file, Some(&canon_root))
            .map_err(|e| format!("invalid {ctx} '{raw}': {e}"))?;
        return Ok(Some(canon_file));
    }
    Ok(None)
}

/// Resolves and verifies a single relative `pinned_skills` `SKILL.md` path against `roots`.
pub fn resolve_pinned_skill_path(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    resolve_confined_relative_file("pinned_skills path", raw, roots, true)?.ok_or_else(|| {
        format!("invalid pinned_skills path '{raw}': file not found in allowed skill roots")
    })
}

fn seed_seen_source_paths(
    existing: &str,
    cwd: &Path,
    prompt_roots: &[PathBuf],
    seen_paths: &mut HashSet<PathBuf>,
) {
    for line in existing.lines() {
        if let Some(src) = line
            .strip_prefix("source: ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = Path::new(src);
            if p.is_absolute() {
                if let Ok(canon) = std::fs::canonicalize(p) {
                    seen_paths.insert(canon);
                }
                continue;
            }
            for base in cwd.ancestors().chain(prompt_roots.iter().map(PathBuf::as_path)) {
                let cand = base.join(p);
                if cand.is_file() {
                    if let Ok(canon) = std::fs::canonicalize(&cand) {
                        seen_paths.insert(canon);
                    }
                }
            }
        }
    }
}

fn find_repo_root_for(dir: &Path, markers: Option<&str>) -> Option<PathBuf> {
    for anc in dir.ancestors() {
        let has_m = markers.is_some_and(|m| {
            m.split(',')
                .any(|s| !s.trim().is_empty() && anc.join(s.trim()).exists())
        });
        if anc.join(".git").exists()
            || anc.join(".hg").exists()
            || anc.join(".jj").exists()
            || has_m
        {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn format_repo_relative_source(p: &Path, anchor_dir: &Path, repo_root: Option<&Path>) -> String {
    if let Some(root) = repo_root {
        if let Ok(rel) = p.strip_prefix(root) {
            return rel.display().to_string();
        }
    }
    if let Ok(rel) = p.strip_prefix(anchor_dir) {
        return rel.display().to_string();
    }
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Discovers user/workspace `AGENTS.md` + `instructions.md` sections and optional channel
/// `prompt_files` (`<= 16`), deduplicating by canonical path and content, and applying fence-safe
/// role-section slicing when `narrow_role` is `Some` (`shell_access = false`).
pub(crate) fn discover_prompt_sections(
    home: Option<&Path>,
    cwd: &Path,
    existing: &str,
    narrow_role: Option<&str>,
    channel_prompt_files: &[String],
    prompt_roots: &[PathBuf],
) -> Result<Vec<String>, String> {
    let (mut sp, mut sc, mut out) = (HashSet::new(), HashSet::new(), Vec::new());
    seed_seen_source_paths(existing, cwd, prompt_roots, &mut sp);

    let slice_for_role = |raw: &str| -> String {
        match narrow_role {
            Some(role) => scope_agents_md_to_role(raw, role),
            None => raw.to_string(),
        }
    };

    let mut push = |p: PathBuf, label: Option<String>| {
        if !p.is_file() {
            return;
        }
        let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if !sp.insert(canon) {
            return;
        }
        let Some(raw) = std::fs::read_to_string(&p)
            .ok()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let sliced = slice_for_role(raw.trim());
        let t = sliced.trim();
        if !t.is_empty() && sc.insert(t.to_string()) && !existing.contains(t) {
            let src = label.unwrap_or_else(|| p.display().to_string());
            out.push(format!("source: {src}\n{t}"));
        }
    };
    if let Some(h) = home.filter(|p| !p.as_os_str().is_empty()) {
        push(h.join(".config/impromptu/agents.md"), None);
        push(h.join(".config/impromptu/instructions.md"), None);
    }
    let markers = std::env::var("IMP_WORKSPACE_MARKERS").ok();
    for (i, anc) in cwd.ancestors().enumerate() {
        let cand = anc.join("AGENTS.md");
        if cand.is_file() {
            let repo_root = find_repo_root_for(anc, markers.as_deref());
            let label = format_repo_relative_source(&cand, anc, repo_root.as_deref());
            push(cand, Some(label));
            break;
        }
        let has_m = markers.as_deref().is_some_and(|m| {
            m.split(',')
                .any(|s| !s.trim().is_empty() && anc.join(s.trim()).exists())
        });
        if i > 0
            && (anc.join(".git").exists()
                || anc.join(".hg").exists()
                || anc.join(".jj").exists()
                || has_m)
        {
            break;
        }
    }

    if !channel_prompt_files.is_empty() {
        let validated =
            validate_channel_prompt_files("channel prompt_files", channel_prompt_files)?;
        let fallback_roots;
        let roots = if prompt_roots.is_empty() {
            fallback_roots = vec![cwd.to_path_buf()];
            &fallback_roots[..]
        } else {
            prompt_roots
        };
        let mut total_bytes = 0usize;
        for rel in validated {
            let Some(canon) =
                resolve_confined_relative_file("channel prompt_files", &rel, roots, false)?
            else {
                eprintln!("[skills] channel prompt_file '{rel}' not found; skipping");
                continue;
            };
            if !sp.insert(canon.clone()) {
                continue;
            }
            let remaining = MAX_CHANNEL_PROMPT_TOTAL_BYTES.saturating_sub(total_bytes);
            if remaining == 0 {
                break;
            }
            let per_file_cap = MAX_CHANNEL_PROMPT_FILE_BYTES.min(remaining);
            let (raw, clipped) = read_bounded_utf8_file(&canon, per_file_cap)?;
            if raw.trim().is_empty() {
                continue;
            }
            total_bytes = total_bytes.saturating_add(raw.len());
            let mut body = slice_for_role(raw.trim()).trim().to_string();
            if body.is_empty() {
                continue;
            }
            if clipped {
                body.push_str("\n...[truncated channel prompt_file]");
            }
            if sc.insert(body.clone()) && !existing.contains(&body) {
                out.push(format!("source: {rel}\n{body}"));
            }
        }
    }
    Ok(out)
}

pub fn discover_agents_md_sections_from(
    home: Option<&Path>,
    cwd: &Path,
    existing: &str,
) -> Vec<String> {
    discover_prompt_sections(home, cwd, existing, None, &[], &[]).unwrap_or_default()
}

pub(crate) struct ResolvedRoleSettings {
    pub shell_access: bool,
    pub channel: Option<String>,
    pub skill_paths: Vec<PathBuf>,
    pub enforce_allowed_tools: bool,
}

impl Default for ResolvedRoleSettings {
    fn default() -> Self {
        Self {
            shell_access: true,
            channel: None,
            skill_paths: Vec::new(),
            enforce_allowed_tools: false,
        }
    }
}

const MAX_AGENT_EXTENDS_DEPTH: usize = 8;

#[derive(Clone, Copy)]
struct RoleSettingsCtx<'a> {
    agents: &'a BTreeMap<String, Value>,
    roles: &'a BTreeMap<String, Value>,
    root_dir: Option<&'a Path>,
    cfg_path: &'a Path,
    isolated: bool,
    roots: &'a [(&'a str, &'a Path)],
}

struct LocatedRoleAgent {
    id: String,
    table: Option<Map<String, Value>>,
    base_dir: Option<PathBuf>,
    confine_root: Option<PathBuf>,
    discovered_bundle: Option<PathBuf>,
    is_legacy_role: bool,
}

fn is_safe_agent_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 64
        && seg.as_bytes()[0].is_ascii_alphabetic()
        && seg.as_bytes()[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn resolve_agent_path(
    raw: &str,
    base_dir: Option<&Path>,
    confine_root: Option<&Path>,
    roots: &[(&str, &Path)],
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!(
            "invalid path '{trimmed}': must be non-empty without NUL bytes"
        ));
    }
    if let Some(root) = confine_root {
        let p = Path::new(trimmed);
        if p.is_absolute() || trimmed.starts_with('~') {
            return Err(format!(
                "path '{trimmed}' escapes confined bundle root '{}': absolute and '~' paths are not allowed",
                root.display()
            ));
        }
        if p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err(format!(
                "path '{trimmed}' escapes confined bundle root '{}': parent traversal is not allowed",
                root.display()
            ));
        }
        let full = base_dir.unwrap_or(root).join(p);
        if std::fs::symlink_metadata(&full).is_ok() {
            canonical_root_check(&full, root).map_err(|e| {
                format!(
                    "path '{trimmed}' escapes confined bundle root '{}': {e}",
                    root.display()
                )
            })?;
        }
        return Ok(full);
    }
    let expanded =
        resolve_path_with_roots(trimmed, roots).ok_or_else(|| format!("invalid path '{trimmed}'"))?;
    if expanded.is_relative() {
        Ok(match base_dir {
            Some(base) => base.join(expanded),
            None => expanded,
        })
    } else {
        Ok(expanded)
    }
}

fn locate_role_agent(ctx: RoleSettingsCtx<'_>, id: &str) -> Result<Option<LocatedRoleAgent>, String> {
    let exact_role = ctx
        .roles
        .get_key_value(id)
        .or_else(|| ctx.roles.iter().find(|(k, _)| k.eq_ignore_ascii_case(id)));
    let root_agent = ctx.agents.get_key_value(id).or_else(|| {
        if exact_role.is_some() {
            None
        } else {
            ctx.agents.iter().find(|(k, _)| role_id_eq(k, id))
        }
    });
    let root_table = match root_agent {
        Some((k, v)) => Some((
            k.clone(),
            v.as_object().cloned().ok_or_else(|| {
                format!(
                    "invalid [agents.{k}] in {}: expected table",
                    ctx.cfg_path.display()
                )
            })?,
        )),
        None => None,
    };

    let mut discovered_bundle = None;
    let mut local_table = None;
    let mut local_base = None;
    let mut local_confine = None;
    if let Some((parent_id, leaf)) = id.rsplit_once('/') {
        if is_safe_agent_segment(leaf) {
            if let Some(parent) = locate_role_agent(ctx, parent_id)? {
                let parent_bundle = match parent
                    .table
                    .as_ref()
                    .and_then(|t| t.get("bundle"))
                    .and_then(Value::as_str)
                {
                    Some(b) if !parent.is_legacy_role => Some(resolve_agent_path(
                        b,
                        parent.base_dir.as_deref(),
                        parent.confine_root.as_deref(),
                        ctx.roots,
                    )?),
                    _ => parent.discovered_bundle.clone(),
                };
                if let Some(pdir) = parent_bundle.filter(|d| d.is_dir()) {
                    let nested_root = pdir.join("agents");
                    let child_dir = nested_root.join(leaf);
                    if std::fs::symlink_metadata(&child_dir).is_ok() {
                        canonical_root_check(&nested_root, &pdir)?;
                        let canon = canonical_root_check(&child_dir, &nested_root)?;
                        if canon.is_dir() {
                            discovered_bundle = Some(child_dir);
                            local_confine = Some(pdir.clone());
                        }
                    }
                    let pcfg_path = pdir.join("config.toml");
                    if pcfg_path.is_file() {
                        let pcfg = load_config_json(&pcfg_path)?;
                        if let Some(raw_child) = pcfg.get("agents").and_then(|a| a.get(leaf)) {
                            let obj = raw_child.as_object().cloned().ok_or_else(|| {
                                format!(
                                    "invalid [agents.{leaf}] in {}: expected table",
                                    pcfg_path.display()
                                )
                            })?;
                            local_table = Some(obj);
                            local_base = Some(pdir.clone());
                            local_confine = Some(pdir);
                        }
                    }
                }
            }
        }
    }

    if let Some((matched_id, tbl)) = root_table {
        return Ok(Some(LocatedRoleAgent {
            id: matched_id,
            table: Some(tbl),
            base_dir: ctx.root_dir.map(Path::to_path_buf),
            confine_root: None,
            discovered_bundle,
            is_legacy_role: false,
        }));
    }
    if local_table.is_some() || discovered_bundle.is_some() {
        return Ok(Some(LocatedRoleAgent {
            id: id.to_string(),
            table: local_table,
            base_dir: local_base.or_else(|| discovered_bundle.clone()),
            confine_root: local_confine,
            discovered_bundle,
            is_legacy_role: false,
        }));
    }
    if let Some((matched_name, entry)) =
        exact_role.or_else(|| ctx.roles.iter().find(|(r, _)| role_id_eq(r, id)))
    {
        let obj = entry.as_object().cloned().ok_or_else(|| {
            format!(
                "invalid [roles.{matched_name}] in {}: expected table",
                ctx.cfg_path.display()
            )
        })?;
        return Ok(Some(LocatedRoleAgent {
            id: matched_name.clone(),
            table: Some(obj),
            base_dir: ctx.root_dir.map(Path::to_path_buf),
            confine_root: None,
            discovered_bundle: None,
            is_legacy_role: true,
        }));
    }
    Ok(None)
}

fn collect_role_agent_order(
    ctx: RoleSettingsCtx<'_>,
    cur: &str,
    visiting: &mut Vec<String>,
    visited: &mut BTreeSet<String>,
    out: &mut Vec<LocatedRoleAgent>,
) -> Result<(), String> {
    let Some(entry) = locate_role_agent(ctx, cur)? else {
        return Err(format!(
            "unknown base agent type '{cur}' referenced from {}",
            ctx.cfg_path.display()
        ));
    };
    let key = entry.id.clone();
    if let Some(pos) = visiting.iter().position(|x| x == &key) {
        let cycle = visiting[pos..]
            .iter()
            .chain(std::iter::once(&key))
            .cloned()
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!(
            "agent extends cycle in {}: {cycle}",
            ctx.cfg_path.display()
        ));
    }
    if visiting.len() > MAX_AGENT_EXTENDS_DEPTH {
        return Err(format!(
            "agent extends chain for '{key}' in {} exceeds max depth {MAX_AGENT_EXTENDS_DEPTH}",
            ctx.cfg_path.display()
        ));
    }
    if visited.contains(&key) {
        return Ok(());
    }
    visiting.push(key.clone());
    if !entry.is_legacy_role {
        if let Some(ext) = entry
            .table
            .as_ref()
            .and_then(|t| t.get("extends"))
            .filter(|v| !v.is_null())
        {
            let parents: Vec<&str> = match ext {
                Value::String(s) => vec![s.as_str()],
                Value::Array(arr) => arr
                    .iter()
                    .map(|v| {
                        v.as_str().ok_or_else(|| {
                            format!(
                                "invalid [agents.{key}].extends in {}: expected string entries",
                                ctx.cfg_path.display()
                            )
                        })
                    })
                    .collect::<Result<_, _>>()?,
                other => {
                    return Err(format!(
                        "invalid [agents.{key}].extends in {}: expected string or array, got {other}",
                        ctx.cfg_path.display()
                    ));
                }
            };
            for parent in parents {
                collect_role_agent_order(ctx, parent.trim(), visiting, visited, out)?;
            }
        }
    }
    visiting.pop();
    visited.insert(key);
    out.push(entry);
    Ok(())
}

fn apply_role_settings_layer(
    ctx: RoleSettingsCtx<'_>,
    entry: &Map<String, Value>,
    label: &str,
    base_dir: Option<&Path>,
    confine_root: Option<&Path>,
    out: &mut ResolvedRoleSettings,
) -> Result<(), String> {
    match entry.get("shell_access") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => out.shell_access = *b,
        Some(other) => {
            return Err(format!(
                "invalid {label}.shell_access: expected boolean, got {other}"
            ));
        }
    }
    match entry.get("channel") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            out.channel =
                Some(normalize_channel_key(s).map_err(|e| format!("invalid {label}.channel: {e}"))?);
        }
        Some(other) => {
            return Err(format!(
                "invalid {label}.channel: expected string, got {other}"
            ));
        }
    }
    if let Some(sk) = entry.get("skills") {
        let not_global = |path: &Path| !ctx.isolated || !isolation::is_host_global_config_path(path);
        if let Some(b) = sk.get("enforce_allowed_tools").and_then(Value::as_bool) {
            out.enforce_allowed_tools = b;
        }
        if let Some(arr) = sk.as_array().or_else(|| sk.get("paths").and_then(Value::as_array)) {
            let mut next_paths = Vec::new();
            for raw in arr.iter().filter_map(Value::as_str) {
                if raw.trim().is_empty() {
                    continue;
                }
                if ctx.isolated && isolation::is_host_global_config_path(Path::new(raw)) {
                    continue;
                }
                let q = if confine_root.is_some() {
                    resolve_agent_path(raw, base_dir, confine_root, ctx.roots)
                        .map_err(|e| format!("invalid {label}.skills: {e}"))?
                } else {
                    let Some(q) = resolve_path_with_roots(raw, ctx.roots) else {
                        continue;
                    };
                    if !q.exists() && q.is_relative() {
                        base_dir
                            .map(|d| d.join(&q))
                            .filter(|x| x.exists())
                            .unwrap_or(q)
                    } else {
                        q
                    }
                };
                if not_global(&q) {
                    next_paths.push(q);
                }
            }
            out.skill_paths = next_paths;
        }
    }
    Ok(())
}

fn apply_agent_bundle_dir(
    ctx: RoleSettingsCtx<'_>,
    dir: &Path,
    confine_root: Option<&Path>,
    out: &mut ResolvedRoleSettings,
    bundle_skill_dirs: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let cfg_file = dir.join("config.toml");
    if cfg_file.is_file() {
        let raw = load_config_json(&cfg_file)?;
        let obj = raw.as_object().ok_or_else(|| {
            format!("invalid bundle config '{}': expected table", cfg_file.display())
        })?;
        apply_role_settings_layer(
            ctx,
            obj,
            &cfg_file.display().to_string(),
            Some(dir),
            confine_root,
            out,
        )?;
    }
    let skills_dir = dir.join("skills");
    if std::fs::symlink_metadata(&skills_dir).is_ok() {
        let canon = canonical_root_check(&skills_dir, dir)?;
        if canon.is_dir()
            && (!ctx.isolated || !isolation::is_host_global_config_path(&skills_dir))
            && !bundle_skill_dirs.contains(&skills_dir)
        {
            bundle_skill_dirs.push(skills_dir);
        }
    }
    Ok(())
}

pub(crate) fn resolve_role_settings(
    cfg: Option<&Path>,
    role: Option<&str>,
    shell_access_override: Option<bool>,
    isolated: bool,
    roots: &[(&str, &Path)],
) -> Result<ResolvedRoleSettings, String> {
    let mut out = ResolvedRoleSettings::default();
    if let (Some(p), Some(rk)) = (
        cfg.filter(|p| p.exists()),
        role.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let agents: BTreeMap<String, Value> = try_load_config_section(p, "agents")?;
        let roles: BTreeMap<String, Value> = try_load_config_section(p, "roles")?;
        if !agents.is_empty() {
            for raw_key in roles.keys() {
                let folded = raw_key.trim().to_ascii_lowercase();
                if agents.contains_key(&folded) {
                    return Err(format!(
                        "conflicting agent definition in {}: both [roles.{raw_key}] and [agents.{folded}] are defined; remove legacy [roles.{raw_key}]",
                        p.display()
                    ));
                }
            }
        }
        let ctx = RoleSettingsCtx {
            agents: &agents,
            roles: &roles,
            root_dir: p.parent().filter(|d| !d.as_os_str().is_empty()),
            cfg_path: p,
            isolated,
            roots,
        };
        if let Some(target) = locate_role_agent(ctx, rk)? {
            let mut visiting = Vec::new();
            let mut visited = BTreeSet::new();
            let mut order = Vec::new();
            if target.is_legacy_role {
                order.push(target);
            } else {
                collect_role_agent_order(ctx, &target.id, &mut visiting, &mut visited, &mut order)?;
            }
            let is_non_imp = order.last().is_some_and(|e| {
                !e.is_legacy_role
                    && e.table
                        .as_ref()
                        .and_then(|t| t.get("runtime"))
                        .and_then(Value::as_str)
                        .is_some_and(|r| r != "imp")
            });
            if !is_non_imp {
                let mut bundle_skill_dirs = Vec::new();
                for entry in &order {
                    if entry.is_legacy_role {
                        if let Some(ref tbl) = entry.table {
                            apply_role_settings_layer(
                                ctx,
                                tbl,
                                &format!("[roles.{}]", entry.id),
                                entry.base_dir.as_deref(),
                                None,
                                &mut out,
                            )?;
                        }
                        continue;
                    }
                    let explicit_bundle = match entry
                        .table
                        .as_ref()
                        .and_then(|t| t.get("bundle"))
                        .filter(|v| !v.is_null())
                    {
                        Some(v) => {
                            let s = v.as_str().ok_or_else(|| {
                                format!(
                                    "invalid [agents.{}].bundle in {}: expected string",
                                    entry.id,
                                    p.display()
                                )
                            })?;
                            let d = resolve_agent_path(
                                s,
                                entry.base_dir.as_deref(),
                                entry.confine_root.as_deref(),
                                roots,
                            )?;
                            if !d.is_dir() {
                                return Err(format!(
                                    "agent type '{}' bundle directory '{}' does not exist",
                                    entry.id,
                                    d.display()
                                ));
                            }
                            Some(d)
                        }
                        None => None,
                    };
                    if let Some(ref disc) = entry.discovered_bundle {
                        if explicit_bundle.as_ref() != Some(disc) && disc.is_dir() {
                            apply_agent_bundle_dir(
                                ctx,
                                disc,
                                entry.confine_root.as_deref(),
                                &mut out,
                                &mut bundle_skill_dirs,
                            )?;
                        }
                    }
                    if let Some(ref bdir) = explicit_bundle {
                        apply_agent_bundle_dir(
                            ctx,
                            bdir,
                            entry.confine_root.as_deref(),
                            &mut out,
                            &mut bundle_skill_dirs,
                        )?;
                    }
                    if let Some(raw_layers) = entry
                        .table
                        .as_ref()
                        .and_then(|t| t.get("layers"))
                        .filter(|v| !v.is_null())
                    {
                        let arr = raw_layers.as_array().ok_or_else(|| {
                            format!(
                                "invalid [agents.{}].layers in {}: expected array",
                                entry.id,
                                p.display()
                            )
                        })?;
                        for (i, item) in arr.iter().enumerate() {
                            let s = item.as_str().ok_or_else(|| {
                                format!(
                                    "invalid [agents.{}].layers[{i}] in {}: expected string",
                                    entry.id,
                                    p.display()
                                )
                            })?;
                            let d = resolve_agent_path(
                                s,
                                entry.base_dir.as_deref(),
                                entry.confine_root.as_deref(),
                                roots,
                            )?;
                            if !d.is_dir() {
                                return Err(format!(
                                    "agent type '{}' layer directory '{}' does not exist",
                                    entry.id,
                                    d.display()
                                ));
                            }
                            apply_agent_bundle_dir(
                                ctx,
                                &d,
                                entry.confine_root.as_deref(),
                                &mut out,
                                &mut bundle_skill_dirs,
                            )?;
                        }
                    }
                    if let Some(cfg_val) = entry
                        .table
                        .as_ref()
                        .and_then(|t| t.get("config"))
                        .filter(|v| !v.is_null())
                    {
                        let cfg_obj = cfg_val.as_object().ok_or_else(|| {
                            format!(
                                "invalid [agents.{}.config] in {}: expected table",
                                entry.id,
                                p.display()
                            )
                        })?;
                        apply_role_settings_layer(
                            ctx,
                            cfg_obj,
                            &format!("[agents.{}.config]", entry.id),
                            entry.base_dir.as_deref(),
                            entry.confine_root.as_deref(),
                            &mut out,
                        )?;
                    }
                }
                for dir in bundle_skill_dirs {
                    if !out.skill_paths.contains(&dir) {
                        out.skill_paths.push(dir);
                    }
                }
            }
        }
    }
    if let Some(ov) = shell_access_override {
        out.shell_access = ov;
    }
    Ok(out)
}

/// Resolves validated `prompt_files` (`<= 16`) for `channel` from `[channels.<ch>].prompt_files`,
/// `[skills].channel_prompt_files`, explicit overrides, and Store `channel:<ch>` node state.
pub(crate) fn collect_channel_prompt_files(
    cfg: Option<&Path>,
    channel: &str,
    skills_cfg_map: &BTreeMap<String, Vec<String>>,
    override_map: &BTreeMap<String, Vec<String>>,
    store_prompts: Option<&ChannelPromptFiles>,
) -> Result<Vec<String>, String> {
    let norm_ch = normalize_channel_key(channel)?;
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let mut extend_checked = |ctx: &str, items: &[String]| -> Result<(), String> {
        let validated = validate_channel_prompt_files(ctx, items)?;
        for rel in validated {
            if seen.insert(rel.clone()) {
                merged.push(rel);
                if merged.len() > MAX_CHANNEL_PROMPT_FILES {
                    return Err(format!(
                        "invalid channel '{norm_ch}' prompt_files: cannot exceed {MAX_CHANNEL_PROMPT_FILES} files (got {})",
                        merged.len()
                    ));
                }
            }
        }
        Ok(())
    };

    if let Some(p) = cfg.filter(|p| p.exists()) {
        let channels: BTreeMap<String, Value> = try_load_config_section(p, "channels")?;
        for (raw_key, val) in &channels {
            if normalize_channel_key(raw_key).ok().as_deref() != Some(norm_ch.as_str()) {
                continue;
            }
            match val.get("prompt_files") {
                None | Some(Value::Null) => {}
                Some(Value::Array(arr)) => {
                    let mut list = Vec::with_capacity(arr.len());
                    for (idx, item) in arr.iter().enumerate() {
                        let Some(s) = item.as_str() else {
                            return Err(format!(
                                "invalid [channels.{norm_ch}].prompt_files[{idx}]: expected string"
                            ));
                        };
                        list.push(s.to_string());
                    }
                    extend_checked(&format!("[channels.{norm_ch}].prompt_files"), &list)?;
                }
                Some(other) => {
                    return Err(format!(
                        "invalid [channels.{norm_ch}].prompt_files: expected string array, got {other}"
                    ));
                }
            }
        }
    }

    for (label, map) in [
        ("skills config 'channel_prompt_files'", skills_cfg_map),
        ("skills config 'channel_prompt_files'", override_map),
    ] {
        for (raw_key, list) in map {
            if normalize_channel_key(raw_key).ok().as_deref() == Some(norm_ch.as_str()) {
                extend_checked(&format!("{label}.{norm_ch}"), list)?;
            }
        }
    }

    if let Some(sp) = store_prompts {
        let matches = sp
            .channel
            .as_deref()
            .and_then(|c| normalize_channel_key(c).ok())
            .is_some_and(|c| c == norm_ch);
        if matches && !sp.prompt_files.is_empty() {
            extend_checked(
                &format!("store channel '{norm_ch}' prompt_files"),
                &sp.prompt_files,
            )?;
        }
    }

    Ok(merged)
}

#[cfg(feature = "store")]
pub(crate) fn configured_skill_paths(cfg: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let Some(p) = cfg.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let c: SkillsConfig = try_load_config_section(p, "skills")?;
    let isolated = isolation::is_skills_isolated(c.no_global_skills);
    let cfg_dir = p.parent();
    let mut out = Vec::new();
    for raw in &c.paths {
        if isolated && isolation::is_host_global_config_path(Path::new(raw)) {
            continue;
        }
        let Some(mut resolved) = resolve_path(raw) else {
            continue;
        };
        if !resolved.exists() && resolved.is_relative() {
            if let Some(dir) = cfg_dir {
                let joined = dir.join(&resolved);
                if joined.exists() {
                    resolved = joined;
                }
            }
        }
        if isolated && isolation::is_host_global_config_path(&resolved) {
            continue;
        }
        if resolved.exists() {
            out.push(std::fs::canonicalize(&resolved).unwrap_or(resolved));
        }
    }
    Ok(out)
}

pub fn validate_and_discover_skill_path(
    raw_path: &str,
    cfg: Option<&Path>,
) -> Result<(PathBuf, Vec<Skill>), String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("skill path must be a non-empty valid path".into());
    }
    let mut candidate =
        resolve_path(trimmed).ok_or_else(|| format!("invalid skill path '{trimmed}'"))?;
    if !candidate.exists() && candidate.is_relative() {
        if let Some(dir) = cfg.and_then(Path::parent) {
            let joined = dir.join(&candidate);
            if joined.exists() {
                candidate = joined;
            }
        }
    }
    let canon = std::fs::canonicalize(&candidate).map_err(|e| {
        format!(
            "skill path '{}' is not accessible: {e}",
            candidate.display()
        )
    })?;
    if canon.is_file() && canon.extension().is_some_and(|e| e == "md") {
        let raw = std::fs::read_to_string(&canon)
            .map_err(|e| format!("failed to read '{}': {e}", canon.display()))?;
        let skill = watch::validate_skill_markdown(&canon, &raw)?;
        return Ok((canon, vec![skill]));
    }
    let loaded = load_raw_skills_with_origin_checked(&canon, &[], "validate")
        .map_err(|errs| errs.join("; "))?;
    let skills: Vec<Skill> = loaded.into_iter().map(|ls| ls.skill).collect();
    if skills.is_empty() {
        return Err(format!("no valid SKILL.md found at '{}'", canon.display()));
    }
    Ok((canon, skills))
}

pub(crate) fn canon_or_self(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn load_dir_skills(
    dir: &Path,
    refs: &[(&str, &Path)],
    origin: &str,
    strict_md: bool,
    md_errors: &mut Vec<String>,
) -> Vec<LoadedSkill> {
    if strict_md {
        match load_raw_skills_with_origin_checked(dir, refs, origin) {
            Ok(v) => v,
            Err(errs) => {
                md_errors.extend(errs);
                Vec::new()
            }
        }
    } else {
        load_raw_skills_with_origin(dir, refs, origin)
    }
}

fn apply_non_isolated_global_overrides(
    by: &mut BTreeMap<String, LoadedSkill>,
    ws_for_verifiers: Option<&Path>,
    strict_md: bool,
    md_errors: &mut Vec<String>,
) {
    let Some(wv) = ws_for_verifiers else {
        return;
    };
    let has_global = by
        .values()
        .any(|ls| isolation::is_host_global_config_path(&ls.skill.path));
    if !has_global {
        return;
    }
    for d in [wv.join(".agents/skills"), wv.join("skills")] {
        for ls in load_raw_skills_with_origin(&d, &[], "workspace") {
            if by
                .get(&ls.skill.name)
                .is_some_and(|e| isolation::is_host_global_config_path(&e.skill.path))
            {
                compose_loaded_skill(by, ls, strict_md, md_errors);
            }
        }
    }
}

struct TaggedSkillPaths {
    shared_paths: Vec<(&'static str, PathBuf)>,
    role_paths: Vec<PathBuf>,
    bundled_paths: Vec<PathBuf>,
    shell_access: bool,
    role_enforce_allowed: bool,
}

struct NarrowCatalogInputs<'a> {
    refs: &'a [(&'a str, &'a Path)],
    role_paths: &'a [PathBuf],
    shared_paths: &'a [(&'static str, PathBuf)],
    bundled_paths: &'a [PathBuf],
    ex_skills: Vec<Skill>,
    ws: Option<&'a Path>,
    role_bindings: &'a RoleSkillBindings,
    isolated: bool,
    strict_md: bool,
}

fn load_role_bound_store_skills(
    bindings: &RoleSkillBindings,
    by: &mut BTreeMap<String, LoadedSkill>,
    isolated: bool,
    strict_md: bool,
    md_errors: &mut Vec<String>,
) {
    let bound_set: HashSet<&str> = bindings.enabled_skills.iter().map(String::as_str).collect();
    for skill in &bindings.store_skills {
        if skill.name.is_empty()
            || !bound_set.contains(skill.name.as_str())
            || by.contains_key(&skill.name)
        {
            continue;
        }
        if !skill.path.as_os_str().is_empty() {
            if isolated && isolation::is_host_global_config_path(&skill.path) {
                continue;
            }
            if skill.path.is_file() {
                for ls in load_dir_skills(&skill.path, &[], "role_skills", strict_md, md_errors) {
                    if ls.skill.name == skill.name {
                        by.entry(ls.skill.name.clone()).or_insert(ls);
                    }
                }
                if by.contains_key(&skill.name) {
                    continue;
                }
            }
        }
        if let Some(raw) = skill.body.as_deref().filter(|s| s.trim_start().starts_with("---")) {
            if let Ok(mut parsed) = parse_skill_markdown(&skill.path, raw) {
                parsed.name = skill.name.clone();
                by.insert(
                    skill.name.clone(),
                    LoadedSkill {
                        via: (!skill.path.as_os_str().is_empty())
                            .then(|| skill.path.display().to_string()),
                        skill: parsed,
                        origin: "role_skills".into(),
                        content_hash: Some(sync::raw_content_digest(raw)),
                    },
                );
                continue;
            }
        }
        by.insert(
            skill.name.clone(),
            LoadedSkill {
                via: (!skill.path.as_os_str().is_empty())
                    .then(|| skill.path.display().to_string()),
                skill: skill.clone(),
                origin: "role_skills".into(),
                content_hash: None,
            },
        );
    }
}

impl Skills {
    /// Computes ordered confinement roots for relative `pinned_skills` and channel `prompt_files`.
    pub(crate) fn confined_roots(
        &self,
        cfg: Option<&Path>,
        c: &SkillsConfig,
        cwd: Option<&Path>,
        isolated: bool,
    ) -> Vec<PathBuf> {
        let refs: Vec<_> = self
            .roots
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_path()))
            .collect();
        let not_global = |p: &Path| !isolated || !isolation::is_host_global_config_path(p);
        let explicit_ws = self
            .workspace
            .clone()
            .or_else(|| c.workspace.as_deref().and_then(|r| resolve_path_with_roots(r, &refs)));
        let mut out = Vec::new();
        if let Some(ws) = explicit_ws {
            out.push(ws);
        } else {
            let active_cwd = cwd.or(self.cwd.as_deref());
            if let Some(dir) = active_cwd {
                out.push(dir.to_path_buf());
            }
            if let Some(det) = isolation::detect_workspace_root(active_cwd) {
                out.push(det);
            }
            if let Some(cfg_dir) = cfg.and_then(Path::parent).filter(|d| not_global(d)) {
                out.push(cfg_dir.to_path_buf());
            }
        }
        for (_, root) in &self.roots {
            if not_global(root) {
                out.push(root.clone());
            }
        }
        out
    }

    fn collect_tagged_paths(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        c: &SkillsConfig,
        ex: &BundledSkills,
        dyn_paths: &DynamicSkillPaths,
        isolated: bool,
    ) -> Result<TaggedSkillPaths, String> {
        let refs: Vec<_> = self
            .roots
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_path()))
            .collect();
        let res = |r: &str| resolve_path_with_roots(r, &refs);
        let not_global = |p: &Path| !isolated || !isolation::is_host_global_config_path(p);
        let role_settings =
            resolve_role_settings(cfg, role, self.shell_access, isolated, &refs)?;

        let is_override = !self.paths.is_empty();
        let (raw, base_origin) = if is_override {
            (&self.paths, "override")
        } else {
            (&c.paths, "config")
        };
        let disabled: HashSet<PathBuf> = if is_override {
            HashSet::new()
        } else {
            dyn_paths
                .disabled_paths
                .iter()
                .map(|s| canon_or_self(Path::new(s)))
                .collect()
        };
        let mut shared_paths: Vec<(&'static str, PathBuf)> = raw
            .iter()
            .filter(|r| !isolated || !isolation::is_host_global_config_path(Path::new(r)))
            .filter_map(|r| res(r))
            .filter(|p| not_global(p) && !disabled.contains(&canon_or_self(p)))
            .map(|p| (base_origin, p))
            .collect();
        if shared_paths.is_empty()
            && (is_override || (dyn_paths.paths.is_empty() && dyn_paths.disabled_paths.is_empty()))
        {
            shared_paths.extend(
                self.fallback_paths
                    .iter()
                    .filter(|p| not_global(p))
                    .cloned()
                    .map(|p| ("fallback", p)),
            );
        }
        if !is_override {
            let mut seen_dyn: HashSet<PathBuf> =
                shared_paths.iter().map(|(_, p)| canon_or_self(p)).collect();
            for r in &dyn_paths.paths {
                if isolated && isolation::is_host_global_config_path(Path::new(r)) {
                    continue;
                }
                let Some(p) = res(r) else { continue };
                if !not_global(&p) {
                    continue;
                }
                let cp = canon_or_self(&p);
                if !disabled.contains(&cp) && seen_dyn.insert(cp) {
                    shared_paths.push(("store", p));
                }
            }
        }
        let bundled_paths = ex
            .paths
            .iter()
            .map(|p| res(&p.to_string_lossy()).unwrap_or_else(|| p.clone()))
            .filter(|p| not_global(p))
            .collect();
        Ok(TaggedSkillPaths {
            shared_paths,
            role_paths: role_settings.skill_paths,
            bundled_paths,
            shell_access: role_settings.shell_access,
            role_enforce_allowed: role_settings.enforce_allowed_tools,
        })
    }

    fn load_narrow_role_catalog(
        inp: NarrowCatalogInputs<'_>,
        md_errors: &mut Vec<String>,
    ) -> Option<BTreeMap<String, LoadedSkill>> {
        if inp.role_paths.is_empty() && inp.role_bindings.enabled_skills.is_empty() {
            return None;
        }
        let mut by = BTreeMap::new();
        for p in inp.role_paths {
            for ls in load_dir_skills(p, inp.refs, "role", inp.strict_md, md_errors) {
                compose_loaded_skill(&mut by, ls, inp.strict_md, md_errors);
            }
        }
        load_role_bound_store_skills(
            inp.role_bindings,
            &mut by,
            inp.isolated,
            inp.strict_md,
            md_errors,
        );
        let unresolved: HashSet<&str> = inp
            .role_bindings
            .enabled_skills
            .iter()
            .map(String::as_str)
            .filter(|name| !name.is_empty() && !by.contains_key(*name))
            .collect();
        if !unresolved.is_empty() {
            // Do not propagate parse errors from unrelated unbound skills in shared directories;
            // walk bottom-to-top so bound skills compose any stack-layer `mode: append` overlays.
            let mut ignored_errs = Vec::new();
            for skill in inp.ex_skills {
                if unresolved.contains(skill.name.as_str()) {
                    let ls = LoadedSkill {
                        via: (!skill.path.as_os_str().is_empty())
                            .then(|| skill.path.display().to_string()),
                        skill,
                        origin: "role_skills".into(),
                        content_hash: None,
                    };
                    compose_loaded_skill(&mut by, ls, false, &mut ignored_errs);
                }
            }
            for p in inp
                .bundled_paths
                .iter()
                .chain(inp.shared_paths.iter().map(|(_, p)| p))
            {
                for mut ls in load_dir_skills(p, inp.refs, "role_skills", false, &mut ignored_errs) {
                    if unresolved.contains(ls.skill.name.as_str()) {
                        ls.origin = "role_skills".into();
                        compose_loaded_skill(&mut by, ls, false, &mut ignored_errs);
                    }
                }
            }
            for d in inp
                .ws
                .iter()
                .flat_map(|w| [w.join(".agents/skills"), w.join("skills")])
            {
                for mut ls in load_dir_skills(&d, &[], "role_skills", false, &mut ignored_errs) {
                    if unresolved.contains(ls.skill.name.as_str()) {
                        ls.origin = "role_skills".into();
                        compose_loaded_skill(&mut by, ls, false, &mut ignored_errs);
                    }
                }
            }
        }
        (!by.is_empty() || !md_errors.is_empty()).then_some(by)
    }

    fn load_catalog_internal(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        ex: BundledSkills,
        dyn_paths: DynamicSkillPaths,
        role_bindings: &RoleSkillBindings,
        strict_md: bool,
    ) -> Result<Option<(Vec<LoadedSkill>, bool, bool)>, String> {
        let c: SkillsConfig = cfg
            .map(|p| try_load_config_section(p, "skills"))
            .transpose()?
            .unwrap_or_default();
        let isolated = isolation::is_skills_isolated(self.no_global_skills || c.no_global_skills);
        let refs: Vec<_> = self
            .roots
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_path()))
            .collect();
        let res = |r: &str| resolve_path_with_roots(r, &refs);
        let TaggedSkillPaths {
            shared_paths,
            role_paths,
            bundled_paths,
            shell_access,
            role_enforce_allowed: role_enf,
        } = self.collect_tagged_paths(cfg, role, &c, &ex, &dyn_paths, isolated)?;
        let explicit_ws = self
            .workspace
            .clone()
            .or_else(|| c.workspace.as_deref().and_then(res));
        let detected_ws = isolation::detect_workspace_root(self.cwd.as_deref());
        let ws = if self.paths.is_empty() && isolated {
            explicit_ws.clone().or_else(|| detected_ws.clone())
        } else {
            explicit_ws.clone()
        };
        let ws_for_verifiers = explicit_ws.or(detected_ws);

        let mut md_errors = Vec::new();
        let mut by = if !shell_access {
            // Narrow (`shell_access = false`) roles drop the entire shared global skill catalog
            // and load strictly `[agents.<id>.config.skills]` (or legacy `[roles.<r>.skills]`)
            // and `role_skills` bindings.
            let narrow_ws = ws.as_deref().or(ws_for_verifiers.as_deref());
            let Some(map) = Self::load_narrow_role_catalog(
                NarrowCatalogInputs {
                    refs: &refs,
                    role_paths: &role_paths,
                    shared_paths: &shared_paths,
                    bundled_paths: &bundled_paths,
                    ex_skills: ex.skills,
                    ws: narrow_ws,
                    role_bindings,
                    isolated,
                    strict_md,
                },
                &mut md_errors,
            ) else {
                return Ok(None);
            };
            map
        } else {
            if shared_paths.is_empty()
                && role_paths.is_empty()
                && bundled_paths.is_empty()
                && ws.is_none()
                && ex.skills.is_empty()
            {
                return Ok(None);
            }
            let mut by = BTreeMap::new();
            // Bottom-to-top precedence (matching `[[stack]]` & `SkillCatalogWatch`):
            // inline bundled -> bundled plugin paths -> role paths -> configured/store paths -> workspace.
            // Within each list, later entries have higher precedence (`mode: replace` shadows;
            // `mode: append` composes additively onto the existing base skill).
            for skill in ex.skills {
                if !skill.name.is_empty() {
                    let ls = LoadedSkill {
                        via: (!skill.path.as_os_str().is_empty())
                            .then(|| skill.path.display().to_string()),
                        skill,
                        origin: "bundled".into(),
                        content_hash: None,
                    };
                    compose_loaded_skill(&mut by, ls, strict_md, &mut md_errors);
                }
            }
            let ordered = bundled_paths
                .iter()
                .map(|p| ("bundled", p))
                .chain(role_paths.iter().map(|p| ("role", p)))
                .chain(shared_paths.iter().map(|(orig, p)| (*orig, p)));
            for (orig, p) in ordered {
                for ls in load_dir_skills(p, &refs, orig, strict_md, &mut md_errors) {
                    compose_loaded_skill(&mut by, ls, strict_md, &mut md_errors);
                }
            }
            for d in ws
                .iter()
                .flat_map(|w| [w.join(".agents/skills"), w.join("skills")])
            {
                for ls in load_dir_skills(&d, &[], "workspace", strict_md, &mut md_errors) {
                    compose_loaded_skill(&mut by, ls, strict_md, &mut md_errors);
                }
            }
            // In non-isolated sessions without explicit `[skills].workspace`, only override skills
            // loaded from host-global user config directories so repo `skills/` never leaks into
            // unrelated workspace-free sessions.
            if !isolated && ws.is_none() && self.paths.is_empty() {
                apply_non_isolated_global_overrides(
                    &mut by,
                    ws_for_verifiers.as_deref(),
                    strict_md,
                    &mut md_errors,
                );
            }
            by
        };

        if !md_errors.is_empty() {
            return Err(md_errors.join("; "));
        }
        for ls in by.values_mut() {
            isolation::sanitize_verifiers_for_workspace(
                &mut ls.skill.verifiers,
                ws_for_verifiers.as_deref(),
                isolated,
            );
        }
        let enf = self
            .enforce_allowed_tools
            .unwrap_or(c.enforce_allowed_tools || role_enf);
        Ok(Some((by.into_values().collect(), enf, shell_access)))
    }

    pub(crate) fn load_catalog(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        ex: BundledSkills,
        dyn_paths: DynamicSkillPaths,
        role_bindings: &RoleSkillBindings,
    ) -> Result<Option<(Vec<LoadedSkill>, bool, bool)>, String> {
        self.load_catalog_internal(cfg, role, ex, dyn_paths, role_bindings, false)
    }

    pub(crate) fn load_catalog_checked(
        &self,
        cfg: Option<&Path>,
        role: Option<&str>,
        ex: BundledSkills,
        dyn_paths: DynamicSkillPaths,
        role_bindings: &RoleSkillBindings,
    ) -> Result<Option<(Vec<LoadedSkill>, bool, bool)>, String> {
        self.load_catalog_internal(cfg, role, ex, dyn_paths, role_bindings, true)
    }

    pub fn discover(&self, ctx: &Context) -> Result<Vec<Skill>, String> {
        let cur = crate::handlers::ctx_turn_state_snapshot(ctx);
        let ex = crate::handlers::read_plugin_state(&cur, BundledSkills::KEY)?;
        let dyn_paths = crate::handlers::read_plugin_state(&cur, DynamicSkillPaths::KEY)?;
        let role_bindings = crate::handlers::read_plugin_state(&cur, RoleSkillBindings::KEY)?;
        let tr = ctx.trusted();
        let role = tr.get("role").and_then(Value::as_str);
        Ok(self
            .load_catalog(config_path(&tr).as_deref(), role, ex, dyn_paths, &role_bindings)?
            .map_or(vec![], |(c, _, _)| c.into_iter().map(|ls| ls.skill).collect()))
    }
}
