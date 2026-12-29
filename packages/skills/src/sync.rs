//! Session prefix freezing, `turn.start` delta coalescing, pinned-skill rendering, and hints.

use crate::contract::{
    validate_confined_relative_path, validate_pinned_skills, PinnedSkillConfig,
    MAX_PINNED_SKILLS_TOTAL_BYTES, MAX_PINNED_SKILL_BYTES, PINNED_SKILLS_TOTAL_TRUNCATED_MARKER,
    PINNED_SKILL_TRUNCATED_MARKER,
};
use crate::discovery::{canon_or_self, read_bounded_utf8_file, resolve_confined_relative_file};
use crate::markdown::{
    append_body_segment, compact, format_overlay_paths, parse_skill_markdown_with_body,
    SkillOverlayMode,
};
use crate::{
    render_skills_prompt, src_str, trunc, LoadedSkill, Skill, SkillGuardState, SkillTurnUsage,
    SkillsState,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// Maximum frontmatter overhead read ahead of a pinned skill's `16 KiB` body cap.
const MAX_PINNED_SKILL_FRONTMATTER_SLACK: usize = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderedPinnedSkills {
    pub block: String,
    pub names: Vec<String>,
    pub digest: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsSyncState {
    pub frozen_index: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub frozen_pinned: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_pinned_names: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub frozen_pinned_digest: String,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub frozen_pinned_truncated: bool,
    #[serde(default, skip_serializing_if = "crate::is_zero_u64")]
    pub pinned_refresh_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compaction_generation: Option<u64>,
    pub frozen_allowed_patterns: Vec<String>,
    pub frozen_enforce_allowed: bool,
    pub last_sent_selection_digest: String,
    pub last_sent_skills: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub catalog_digest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_good_catalog: Vec<LoadedSkill>,
    #[serde(default, skip_serializing_if = "crate::is_zero_u64")]
    pub reload_generation: u64,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reload_error: Option<String>,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub pending_bust_cache: bool,
    /// Per-session fingerprints of `<skill_hint>` injections/path-hints already surfaced to the
    /// model (`skill_name -> fingerprint`), preventing repeated prompt/tail-note re-injections on
    /// turns 2..N until cache bust or compaction.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sent_turn_hints: BTreeMap<String, String>,
}

impl SkillsSyncState {
    pub const KEY: &'static str = "skills.sync";

    pub fn system_block(&self) -> Option<String> {
        let idx = self.frozen_index.trim();
        let pin = self.frozen_pinned.trim();
        match (!idx.is_empty(), !pin.is_empty()) {
            (true, true) => Some(format!("{idx}\n\n{pin}")),
            (true, false) => Some(idx.to_string()),
            (false, true) => Some(pin.to_string()),
            (false, false) => None,
        }
    }

    pub(crate) fn apply_pinned(&mut self, pinned: &RenderedPinnedSkills) {
        self.frozen_pinned = pinned.block.trim().to_string();
        self.frozen_pinned_names = pinned.names.clone();
        self.frozen_pinned_digest = pinned.digest.clone();
        self.frozen_pinned_truncated = pinned.truncated;
    }

    pub(crate) fn clear_pinned(&mut self) {
        self.frozen_pinned.clear();
        self.frozen_pinned_names.clear();
        self.frozen_pinned_digest.clear();
        self.frozen_pinned_truncated = false;
    }
}

fn escape_pinned_skill_close_tag(body: &str) -> String {
    const NEEDLE: &[u8] = b"</pinned_skill";
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut last = 0;
    let mut i = 0;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            out.push_str(&body[last..i]);
            out.push_str("&lt;/");
            out.push_str(&body[i + 2..i + NEEDLE.len()]);
            i += NEEDLE.len();
            last = i;
        } else {
            i += 1;
        }
    }
    if last == 0 {
        return body.to_string();
    }
    out.push_str(&body[last..]);
    out
}

fn truncate_utf8_at(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Validates, resolves, and renders configured `pinned_skills` (`{ path, roles }`) for `role`
/// against confined `roots`, enforcing `<= 16` entries, `<= 16 KiB` (`4k` tok) per skill, and
/// `<= 32 KiB` (`8k` tok) total with explicit truncation markers (separate from `Knowledge` K4 KB).
pub fn render_pinned_skills_block(
    entries: &[PinnedSkillConfig],
    role: Option<&str>,
    roots: &[PathBuf],
) -> Result<Option<RenderedPinnedSkills>, String> {
    render_pinned_skills_block_with_overlays(entries, role, roots, &BTreeMap::new())
}

pub(crate) struct CatalogPinnedSource {
    pub base_path: PathBuf,
    pub overlay_paths: Vec<PathBuf>,
}

pub(crate) fn render_pinned_skills_block_with_overlays(
    entries: &[PinnedSkillConfig],
    role: Option<&str>,
    roots: &[PathBuf],
    catalog_sources: &BTreeMap<String, CatalogPinnedSource>,
) -> Result<Option<RenderedPinnedSkills>, String> {
    validate_pinned_skills(entries)?;

    let mut resolved = Vec::new();
    let mut seen_canon = HashSet::new();
    let read_cap = MAX_PINNED_SKILL_BYTES.saturating_add(MAX_PINNED_SKILL_FRONTMATTER_SLACK);
    for entry in entries {
        if !entry.matches_role(role) {
            continue;
        }
        let rel = validate_confined_relative_path("pinned_skills path", &entry.path, true)?;
        let mut root_matches: Vec<(PathBuf, Skill, String, bool)> = Vec::new();
        let mut seen_root_cand = HashSet::new();
        for root in roots {
            if let Some(cand) = resolve_confined_relative_file(
                "pinned_skills path",
                &rel,
                std::slice::from_ref(root),
                true,
            )? {
                if seen_root_cand.insert(cand.clone()) {
                    let (raw, clipped) = read_bounded_utf8_file(&cand, read_cap)?;
                    let (cand_skill, cand_body) = parse_skill_markdown_with_body(&cand, &raw)?;
                    root_matches.push((cand, cand_skill, cand_body, clipped));
                }
            }
        }
        if root_matches.is_empty() {
            return Err(format!(
                "invalid pinned_skills path '{rel}': file not found in allowed skill roots"
            ));
        }
        let (canon, skill, mut raw_body, mut file_clipped) = if let Some(base_idx) = root_matches
            .iter()
            .position(|(_, sk, _, _)| sk.mode == SkillOverlayMode::Replace)
        {
            root_matches.remove(base_idx)
        } else {
            let (first_canon, first_skill, _, _) = &root_matches[0];
            if let Some(cat_base) = catalog_sources
                .get(&first_skill.name)
                .map(|src| &src.base_path)
                .filter(|p| !p.as_os_str().is_empty() && p.is_file())
            {
                let base_canon = canon_or_self(cat_base);
                let (base_raw, base_clipped) = read_bounded_utf8_file(&base_canon, read_cap)?;
                let (base_skill, base_body) = parse_skill_markdown_with_body(&base_canon, &base_raw)?;
                if base_skill.mode == SkillOverlayMode::Append {
                    return Err(format!(
                        "{}: pinned skill '{}' uses mode: append without a base skill",
                        first_canon.display(),
                        first_skill.name
                    ));
                }
                (base_canon, base_skill, base_body, base_clipped)
            } else {
                return Err(format!(
                    "{}: pinned skill '{}' uses mode: append without a base skill",
                    first_canon.display(),
                    first_skill.name
                ));
            }
        };
        if !seen_canon.insert(canon.clone()) {
            continue;
        }

        let mut seen_ov = HashSet::new();
        seen_ov.insert(canon.clone());
        let mut attached_overlays: Vec<PathBuf> = Vec::new();
        // Authoritative bottom-to-top catalog overlays come first so multi-layer stacks
        // (`base -> org -> workspace`) preserve exact discovery order even when `confined_roots`
        // lists `workspace` before base roots.
        if let Some(cat_src) = catalog_sources.get(&skill.name) {
            for ov_path in &cat_src.overlay_paths {
                let ov_canon = canon_or_self(ov_path);
                if seen_ov.insert(ov_canon) {
                    let (ov_raw, ov_clipped) = read_bounded_utf8_file(ov_path, read_cap)?;
                    let (_, ov_body) = parse_skill_markdown_with_body(ov_path, &ov_raw)?;
                    attached_overlays.push(ov_path.clone());
                    file_clipped |= ov_clipped;
                    append_body_segment(&mut raw_body, &ov_body);
                }
            }
        }
        for (cand, ov_skill, ov_body, ov_clipped) in root_matches {
            if ov_skill.mode == SkillOverlayMode::Append
                && ov_skill.name == skill.name
                && seen_ov.insert(cand.clone())
            {
                attached_overlays.push(cand);
                file_clipped |= ov_clipped;
                append_body_segment(&mut raw_body, &ov_body);
            }
        }

        let body = escape_pinned_skill_close_tag(&raw_body);
        let over_per_skill = body.len() > MAX_PINNED_SKILL_BYTES || file_clipped;
        let capped_body = if over_per_skill {
            let body_budget =
                MAX_PINNED_SKILL_BYTES.saturating_sub(PINNED_SKILL_TRUNCATED_MARKER.len());
            format!(
                "{}{PINNED_SKILL_TRUNCATED_MARKER}",
                truncate_utf8_at(&body, body_budget)
            )
        } else {
            body
        };
        resolved.push((
            skill.name,
            rel,
            attached_overlays,
            capped_body,
            over_per_skill,
        ));
    }

    if resolved.is_empty() {
        return Ok(None);
    }

    let mut out = String::from("### Pinned Skills\n");
    let mut names = Vec::with_capacity(resolved.len());
    let mut truncated = false;
    let total_marker_nl = format!("{PINNED_SKILLS_TOTAL_TRUNCATED_MARKER}\n");
    let total_count = resolved.len();

    for (idx, (name, rel, attached_overlays, body, per_skill_trunc)) in
        resolved.into_iter().enumerate()
    {
        let has_more = idx + 1 < total_count;
        let ov_attr = format_overlay_paths(&attached_overlays)
            .map(|joined| format!(" overlays=\"{}\"", xml_attr_escape(&joined)))
            .unwrap_or_default();
        let open = format!(
            "<pinned_skill name=\"{}\" path=\"{}\"{ov_attr}>\n",
            xml_attr_escape(&name),
            xml_attr_escape(&rel)
        );
        let close = "\n</pinned_skill>\n";
        let full_len = open.len() + body.len() + close.len();
        let reserve = if has_more { total_marker_nl.len() } else { 0 };

        if out.len() + full_len + reserve <= MAX_PINNED_SKILLS_TOTAL_BYTES {
            out.push_str(&open);
            out.push_str(&body);
            out.push_str(close);
            names.push(name);
            truncated |= per_skill_trunc;
            continue;
        }

        truncated = true;
        let remaining = MAX_PINNED_SKILLS_TOTAL_BYTES.saturating_sub(out.len());
        let partial_overhead = open.len() + PINNED_SKILLS_TOTAL_TRUNCATED_MARKER.len() + close.len();
        if remaining > partial_overhead {
            let slice = truncate_utf8_at(&body, remaining - partial_overhead);
            out.push_str(&open);
            out.push_str(slice);
            out.push_str(PINNED_SKILLS_TOTAL_TRUNCATED_MARKER);
            out.push_str(close);
            names.push(name);
        } else if remaining >= total_marker_nl.len() {
            out.push_str(&total_marker_nl);
        } else if remaining >= PINNED_SKILLS_TOTAL_TRUNCATED_MARKER.len() {
            out.push_str(PINNED_SKILLS_TOTAL_TRUNCATED_MARKER);
        }
        break;
    }

    let trimmed = out.trim_end().to_string();
    debug_assert!(trimmed.len() <= MAX_PINNED_SKILLS_TOTAL_BYTES);
    let digest = raw_content_digest(&trimmed);
    Ok(Some(RenderedPinnedSkills {
        block: trimmed,
        names,
        digest,
        truncated,
    }))
}

pub(crate) struct BuildStateOut {
    pub st: SkillsState,
    pub sync: Option<SkillsSyncState>,
    pub sync_dirty: bool,
    pub tail_note: Option<String>,
    pub guards: SkillGuardState,
}

pub(crate) fn path_opt(s: &Skill) -> Option<String> {
    (!s.path.as_os_str().is_empty()).then(|| s.path.display().to_string())
}

pub(crate) fn uncovered_tools(skills: &[&LoadedSkill], frozen: &[String]) -> Vec<String> {
    // Match ToolPolicy::active_skills + allows_tool_patterns: empty allowlist enforces nothing.
    if frozen.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in skills.iter().flat_map(|ls| &ls.skill.allowed_tools) {
        let covered = impromptu_core::tool::allows_tool_patterns(frozen, t);
        if !covered && !out.contains(t) {
            out.push(t.clone());
        }
    }
    out
}

pub(crate) fn selection_digest(skills: &BTreeMap<String, Option<String>>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, path) in skills {
        for &b in name
            .as_bytes()
            .iter()
            .chain(&[0xff])
            .chain(path.as_deref().unwrap_or("").as_bytes())
            .chain(&[0xfe])
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

pub(crate) fn raw_content_digest(raw: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in raw.as_bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub(crate) fn catalog_content_digest(skills: &[LoadedSkill]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut sorted: Vec<&LoadedSkill> = skills.iter().collect();
    sorted.sort_by(|a, b| a.skill.name.cmp(&b.skill.name));
    for ls in sorted {
        let s = &ls.skill;
        let path_s = path_opt(s);
        let flags = [
            u8::from(s.disable_model_invocation),
            u8::from(s.user_invoked),
        ];
        for slice in [
            s.name.as_bytes(),
            path_s.as_deref().unwrap_or("").as_bytes(),
            ls.content_hash.as_deref().unwrap_or("").as_bytes(),
            s.description.as_bytes(),
            s.body.as_deref().unwrap_or("").as_bytes(),
            &flags,
        ] {
            for &b in slice {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
            h = (h ^ 0xff).wrapping_mul(0x0100_0000_01b3);
        }
        for ov in &s.overlay_paths {
            for &b in ov.to_string_lossy().as_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
            h = (h ^ 0xfc).wrapping_mul(0x0100_0000_01b3);
        }
        for t in s
            .tags
            .iter()
            .chain(s.allowed_tools.iter())
            .chain(s.deny_tools.iter())
            .chain(s.deny_arg_patterns.iter())
            .chain(s.roles.iter())
            .chain(s.paths.iter())
            .chain(s.tasks.iter())
            .chain(s.verifiers.iter())
            .chain(s.require_verifiers_for.iter())
        {
            for &b in t.as_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
            h = (h ^ 0xfd).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

fn content_hash_map(skills: &[LoadedSkill]) -> BTreeMap<String, String> {
    skills
        .iter()
        .map(|ls| {
            (
                ls.skill.name.clone(),
                catalog_content_digest(std::slice::from_ref(ls)),
            )
        })
        .collect()
}

/// Concise directive appended inside `<skills_delta reloaded="...">` so agents re-read updated
/// `SKILL.md` files from disk instead of relying on an earlier in-context copy.
pub const RELOADED_SKILLS_REREAD_CUE: &str =
    "Reloaded skills changed on disk; re-read each reloaded SKILL.md from disk before acting instead of relying on an earlier in-context copy.";

/// Returns `true` when `user_input` begins with the explicit `/skills reload --bust-cache`
/// slash command (case-insensitive `/skills reload`, flag tokens immediately following `reload`).
pub fn parse_skills_reload_bust_cache(user_input: &str) -> bool {
    let mut toks = user_input.split_whitespace();
    if !toks
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("/skills"))
    {
        return false;
    }
    if !toks
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("reload"))
    {
        return false;
    }
    for tok in toks {
        if tok == "--bust-cache" {
            return true;
        }
        if !tok.starts_with('-') {
            break;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReloadedSkillDelta {
    pub name: String,
    pub path: Option<String>,
    pub overlay_paths: Vec<String>,
    pub updated_description: Option<String>,
}

impl ReloadedSkillDelta {
    fn format_attr_entry(&self) -> String {
        let mut details = Vec::new();
        if let Some(path) = self.path.as_deref() {
            details.push(format!("path: {path}"));
        }
        if !self.overlay_paths.is_empty() {
            details.push(format!("overlays: [{}]", self.overlay_paths.join(", ")));
        }
        if let Some(desc) = self.updated_description.as_deref() {
            details.push(format!("description: {desc}"));
        }
        if details.is_empty() {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, details.join("; "))
        }
    }
}

pub(crate) struct StateSyncInput<'a> {
    pub existing_sync: Option<SkillsSyncState>,
    pub st: SkillsState,
    pub full_catalog: &'a [LoadedSkill],
    pub active: &'a [LoadedSkill],
    pub hints: Vec<String>,
    pub newly_sent_hints: BTreeMap<String, String>,
    pub lock_session: bool,
    pub bust_cache: bool,
    pub rollback_error: Option<String>,
}

fn collect_allowed_patterns(active: &[LoadedSkill], injected_skills: &[String]) -> Vec<String> {
    let mut patterns = Vec::new();
    for p in active
        .iter()
        .filter(|ls| ls.skill.is_model_invocable() || injected_skills.contains(&ls.skill.name))
        .flat_map(|ls| &ls.skill.allowed_tools)
    {
        if !patterns.contains(p) {
            patterns.push(p.clone());
        }
    }
    patterns
}

fn collect_reloaded_deltas(
    prev_catalog: &[LoadedSkill],
    prev_sent: &BTreeMap<String, Option<String>>,
    active: &[LoadedSkill],
    current_map: &BTreeMap<String, Option<String>>,
) -> Vec<ReloadedSkillDelta> {
    let prev_hashes = content_hash_map(prev_catalog);
    let prev_descs: BTreeMap<&str, String> = prev_catalog
        .iter()
        .map(|ls| (ls.skill.name.as_str(), compact(&ls.skill.description)))
        .collect();
    let curr_by_name: BTreeMap<&str, &LoadedSkill> = active
        .iter()
        .map(|ls| (ls.skill.name.as_str(), ls))
        .collect();
    let mut out = Vec::new();
    for (name, ls) in curr_by_name {
        if prev_sent.get(name) != current_map.get(name) {
            continue;
        }
        let curr_hash = catalog_content_digest(std::slice::from_ref(ls));
        if prev_hashes.get(name) == Some(&curr_hash) {
            continue;
        }
        let curr_desc = compact(&ls.skill.description);
        let updated_description = (!curr_desc.is_empty()
            && prev_descs.get(name).map(String::as_str) != Some(curr_desc.as_str()))
        .then_some(curr_desc);
        let overlay_paths: Vec<String> = ls
            .skill
            .overlay_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        out.push(ReloadedSkillDelta {
            name: name.to_string(),
            path: path_opt(&ls.skill),
            overlay_paths,
            updated_description,
        });
    }
    out
}

pub(crate) fn build_skills_delta_note(
    prev: &BTreeMap<String, Option<String>>,
    curr: &BTreeMap<String, Option<String>>,
    locked_tools: &[String],
) -> Option<String> {
    build_skills_delta_note_with_reloaded(prev, curr, locked_tools, &[], &BTreeMap::new())
}

fn build_skills_delta_note_with_reloaded(
    prev: &BTreeMap<String, Option<String>>,
    curr: &BTreeMap<String, Option<String>>,
    locked_tools: &[String],
    reloaded: &[ReloadedSkillDelta],
    active_overlays: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let enabled: Vec<String> = curr
        .iter()
        .filter(|(k, v)| prev.get(*k) != Some(*v))
        .map(|(k, p)| {
            let mut details = Vec::new();
            if let Some(path) = p.as_deref() {
                details.push(format!("path: {path}"));
            }
            if let Some(ovs) = active_overlays.get(k).filter(|v| !v.is_empty()) {
                details.push(format!("overlays: [{}]", ovs.join(", ")));
            }
            if details.is_empty() {
                k.clone()
            } else {
                format!("{k} ({})", details.join("; "))
            }
        })
        .collect();
    let disabled: Vec<String> = prev
        .keys()
        .filter(|k| !curr.contains_key(*k))
        .cloned()
        .collect();
    let mut attrs = Vec::new();
    if !enabled.is_empty() {
        attrs.push(format!(
            "enabled=\"{}\"",
            xml_attr_escape(&enabled.join(", "))
        ));
    }
    if !disabled.is_empty() {
        attrs.push(format!(
            "disabled=\"{}\"",
            xml_attr_escape(&disabled.join(", "))
        ));
    }
    if !reloaded.is_empty() {
        let formatted: Vec<String> = reloaded
            .iter()
            .map(ReloadedSkillDelta::format_attr_entry)
            .collect();
        attrs.push(format!(
            "reloaded=\"{}\"",
            xml_attr_escape(&formatted.join(", "))
        ));
    }
    if !locked_tools.is_empty() {
        attrs.push(format!(
            "locked_tools=\"{}\"",
            xml_attr_escape(&locked_tools.join(", "))
        ));
    }
    if attrs.is_empty() {
        return None;
    }
    let mut body_notes = Vec::new();
    if !reloaded.is_empty() {
        body_notes.push(RELOADED_SKILLS_REREAD_CUE);
    }
    if !locked_tools.is_empty() {
        body_notes.push(
            "Tool allowlist is locked at turn 1 under enforce_allowed_tools; locked tools require a new session or skills/reload with bust_cache=true.",
        );
    }
    if body_notes.is_empty() {
        Some(format!("<skills_delta {}/>", attrs.join(" ")))
    } else {
        Some(format!(
            "<skills_delta {}>{}</skills_delta>",
            attrs.join(" "),
            body_notes.join(" ")
        ))
    }
}

pub(crate) fn build_state_sync(inp: StateSyncInput<'_>) -> BuildStateOut {
    let StateSyncInput {
        existing_sync,
        mut st,
        full_catalog,
        active,
        hints,
        newly_sent_hints,
        lock_session,
        bust_cache,
        rollback_error,
    } = inp;
    let current_map: BTreeMap<String, Option<String>> = active
        .iter()
        .map(|ls| (ls.skill.name.clone(), path_opt(&ls.skill)))
        .collect();
    let active_overlays: BTreeMap<String, Vec<String>> = active
        .iter()
        .filter(|ls| !ls.skill.overlay_paths.is_empty())
        .map(|ls| {
            (
                ls.skill.name.clone(),
                ls.skill
                    .overlay_paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
            )
        })
        .collect();
    let current_digest = selection_digest(&current_map);
    let current_content_digest = catalog_content_digest(full_catalog);
    let (sync, sync_dirty, delta) = match existing_sync {
        Some(mut sync) => {
            if let Some(err) = rollback_error {
                // Roll back cleanly to last-known-good catalog and keep frozen prefix/tools intact.
                st.allowed_patterns = sync.frozen_allowed_patterns.clone();
                st.enforce_allowed = sync.frozen_enforce_allowed;
                let gen = sync.reload_generation.max(1);
                let was_pending = sync.pending_bust_cache;
                if bust_cache {
                    sync.pending_bust_cache = true;
                }
                let err_changed =
                    !sync.rolled_back || sync.last_reload_error.as_deref() != Some(err.as_str());
                sync.rolled_back = true;
                sync.last_reload_error = Some(err.clone());
                st.reload_generation = gen;
                st.rolled_back = true;
                st.reload_error = Some(err.clone());
                let note = err_changed.then(|| {
                    format!(
                        "<skills_reload_error rolled_back=\"true\" generation=\"{gen}\">Kept last-known-good skills catalog after validation error: {}</skills_reload_error>",
                        xml_attr_escape(&err)
                    )
                });
                let hints_changed = !newly_sent_hints.is_empty();
                sync.sent_turn_hints.extend(newly_sent_hints);
                let dirty =
                    err_changed || (sync.pending_bust_cache != was_pending) || hints_changed;
                (Some(sync), dirty, note)
            } else if bust_cache {
                // Explicit opt-in cache bust: refresh frozen <available_skills> index and
                // allowed_patterns in place without requiring a process restart.
                st.allowed_patterns = collect_allowed_patterns(active, &st.injected_skills);
                let content_dirty = !sync.catalog_digest.is_empty()
                    && current_content_digest != sync.catalog_digest;
                let reloaded = if content_dirty {
                    collect_reloaded_deltas(
                        &sync.last_good_catalog,
                        &sync.last_sent_skills,
                        active,
                        &current_map,
                    )
                } else {
                    Vec::new()
                };
                let delta = (!reloaded.is_empty())
                    .then(|| {
                        build_skills_delta_note_with_reloaded(
                            &current_map,
                            &current_map,
                            &[],
                            &reloaded,
                            &active_overlays,
                        )
                    })
                    .flatten();
                let active_skills: Vec<Skill> = active.iter().map(|ls| ls.skill.clone()).collect();
                sync.frozen_index = render_skills_prompt(&active_skills).trim().to_string();
                sync.frozen_allowed_patterns = st.allowed_patterns.clone();
                sync.frozen_enforce_allowed = st.enforce_allowed;
                sync.reload_generation = sync.reload_generation.max(1).saturating_add(1);
                sync.last_sent_selection_digest = current_digest;
                sync.last_sent_skills = current_map;
                sync.catalog_digest = current_content_digest;
                sync.last_good_catalog = full_catalog.to_vec();
                sync.pending_bust_cache = false;
                sync.rolled_back = false;
                sync.last_reload_error = None;
                sync.sent_turn_hints = newly_sent_hints;
                st.reload_generation = sync.reload_generation;
                st.rolled_back = false;
                st.reload_error = None;
                (Some(sync), true, delta)
            } else {
                // Default zero-prefix-bust path: keep turn-1 prefix & tool schemas frozen across turns 2..N.
                st.allowed_patterns = sync.frozen_allowed_patterns.clone();
                st.enforce_allowed = sync.frozen_enforce_allowed;
                let selection_dirty = current_digest != sync.last_sent_selection_digest;
                let content_dirty = !sync.catalog_digest.is_empty()
                    && current_content_digest != sync.catalog_digest;
                let recovered = sync.rolled_back;
                let needs_seed = (sync.last_good_catalog.is_empty() && !full_catalog.is_empty())
                    || sync.catalog_digest.is_empty();
                let dirty = selection_dirty || content_dirty || recovered;
                let reloaded = if content_dirty {
                    collect_reloaded_deltas(
                        &sync.last_good_catalog,
                        &sync.last_sent_skills,
                        active,
                        &current_map,
                    )
                } else {
                    Vec::new()
                };
                let locked = if (selection_dirty || !reloaded.is_empty())
                    && sync.frozen_enforce_allowed
                {
                    let changed_skills: Vec<&LoadedSkill> = active
                        .iter()
                        .filter(|ls| {
                            sync.last_sent_skills.get(&ls.skill.name) != Some(&path_opt(&ls.skill))
                                || reloaded.iter().any(|r| r.name == ls.skill.name)
                        })
                        .collect();
                    uncovered_tools(&changed_skills, &sync.frozen_allowed_patterns)
                } else {
                    Vec::new()
                };
                let delta = if selection_dirty || !reloaded.is_empty() {
                    build_skills_delta_note_with_reloaded(
                        &sync.last_sent_skills,
                        &current_map,
                        &locked,
                        &reloaded,
                        &active_overlays,
                    )
                } else {
                    None
                };
                if content_dirty || selection_dirty {
                    sync.reload_generation = sync.reload_generation.max(1).saturating_add(1);
                } else if sync.reload_generation == 0 {
                    sync.reload_generation = 1;
                }
                let hints_dirty = !newly_sent_hints.is_empty();
                let sync_dirty = dirty || needs_seed || hints_dirty;
                if hints_dirty {
                    sync.sent_turn_hints.extend(newly_sent_hints);
                }
                if dirty || needs_seed {
                    sync.last_sent_selection_digest = current_digest;
                    sync.last_sent_skills = current_map;
                    sync.catalog_digest = current_content_digest;
                    sync.last_good_catalog = full_catalog.to_vec();
                    sync.rolled_back = false;
                    sync.last_reload_error = None;
                }
                st.reload_generation = sync.reload_generation;
                st.rolled_back = false;
                st.reload_error = None;
                (Some(sync), sync_dirty, delta)
            }
        }
        None => {
            st.allowed_patterns = collect_allowed_patterns(active, &st.injected_skills);
            st.reload_generation = 1;
            let sync = lock_session.then(|| {
                let active_skills: Vec<Skill> = active.iter().map(|ls| ls.skill.clone()).collect();
                SkillsSyncState {
                    frozen_index: render_skills_prompt(&active_skills).trim().to_string(),
                    frozen_allowed_patterns: st.allowed_patterns.clone(),
                    frozen_enforce_allowed: st.enforce_allowed,
                    last_sent_selection_digest: current_digest,
                    last_sent_skills: current_map,
                    catalog_digest: current_content_digest,
                    last_good_catalog: full_catalog.to_vec(),
                    reload_generation: 1,
                    rolled_back: false,
                    last_reload_error: None,
                    sent_turn_hints: newly_sent_hints,
                    ..Default::default()
                }
            });
            (sync, lock_session, None)
        }
    };
    let tail_parts: Vec<String> = delta.into_iter().chain(hints).collect();
    BuildStateOut {
        st,
        sync,
        sync_dirty,
        tail_note: (!tail_parts.is_empty()).then(|| tail_parts.join("\n")),
        guards: SkillGuardState::default(),
    }
}

fn skill_hint_fingerprint(
    kind: &str,
    ls: &LoadedSkill,
    path: Option<&str>,
    lock_note: &str,
    body: Option<&str>,
) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8], sep: u8| {
        for &b in bytes {
            *h = (*h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        *h = (*h ^ u64::from(sep)).wrapping_mul(0x0100_0000_01b3);
    };
    feed(&mut h, kind.as_bytes(), 0xff);
    feed(&mut h, path.unwrap_or("").as_bytes(), 0xfe);
    feed(&mut h, ls.content_hash.as_deref().unwrap_or("").as_bytes(), 0xfd);
    feed(&mut h, lock_note.as_bytes(), 0xfc);
    feed(&mut h, body.unwrap_or("").as_bytes(), 0xfb);
    for ov in &ls.skill.overlay_paths {
        feed(&mut h, ov.to_string_lossy().as_bytes(), 0xfa);
    }
    format!("{h:016x}")
}

pub(crate) fn build_skill_hints(
    matched: &[(&LoadedSkill, &'static str, String)],
    frozen_tools: Option<&[String]>,
    already_sent: Option<&BTreeMap<String, String>>,
) -> (Vec<String>, Vec<SkillTurnUsage>, BTreeMap<String, String>) {
    let (mut hints, mut usage, mut newly_sent) = (
        Vec::with_capacity(matched.len()),
        Vec::with_capacity(matched.len()),
        BTreeMap::new(),
    );
    for (ls, trigger, matched_tok) in matched {
        let s = &ls.skill;
        let p_opt = path_opt(s);
        let locked = if ls.origin == "decision" {
            Vec::new()
        } else {
            frozen_tools.map_or_else(Vec::new, |ft| uncovered_tools(&[ls], ft))
        };
        let lock_note = if locked.is_empty() {
            String::new()
        } else {
            format!(
                " Note: tools [{}] stay locked until a new session.",
                locked.join(", ")
            )
        };
        let is_explicit_user = trigger.starts_with("user_");
        let mode = if let Some(ref p) = p_opt {
            let fp = skill_hint_fingerprint("hinted", ls, Some(p), &lock_note, None);
            let same_turn_or_prior = newly_sent.get(&s.name) == Some(&fp)
                || already_sent.and_then(|m| m.get(&s.name)) == Some(&fp);
            if !is_explicit_user && same_turn_or_prior {
                "deduped"
            } else {
                if let Some(ov_joined) = format_overlay_paths(&s.overlay_paths) {
                    hints.push(format!(
                        "<skill_hint name=\"{}\" trigger=\"{trigger}\" path=\"{}\" overlays=\"{}\">Use read_file to read instructions and each overlay SKILL.md on demand.{lock_note}</skill_hint>",
                        xml_attr_escape(&s.name),
                        xml_attr_escape(p),
                        xml_attr_escape(&ov_joined)
                    ));
                } else {
                    hints.push(format!(
                        "<skill_hint name=\"{}\" trigger=\"{trigger}\" path=\"{}\">Use read_file to read instructions on demand.{lock_note}</skill_hint>",
                        xml_attr_escape(&s.name),
                        xml_attr_escape(p)
                    ));
                }
                newly_sent.insert(s.name.clone(), fp);
                "hinted"
            }
        } else if let Some(b) = s.body.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            let body = if b.chars().count() > 16_000 {
                format!("{}...\n[truncated]", trunc(b, 16_000))
            } else {
                b.into()
            };
            let fp = skill_hint_fingerprint("injected", ls, None, &lock_note, Some(&body));
            let same_turn_or_prior = newly_sent.get(&s.name) == Some(&fp)
                || already_sent.and_then(|m| m.get(&s.name)) == Some(&fp);
            if !is_explicit_user && same_turn_or_prior {
                "deduped"
            } else {
                hints.push(format!(
                    "<skill_hint name=\"{}\" trigger=\"{trigger}\">\n{body}{lock_note}\n</skill_hint>",
                    xml_attr_escape(&s.name)
                ));
                newly_sent.insert(s.name.clone(), fp);
                "injected"
            }
        } else {
            "matched"
        };
        usage.push(SkillTurnUsage {
            name: s.name.clone(),
            origin: ls.origin.clone(),
            source: src_str(s),
            path: p_opt,
            via: ls.via.clone(),
            mode: mode.into(),
            trigger: (*trigger).into(),
            matched: Some(matched_tok.clone()),
        });
    }
    (hints, usage, newly_sent)
}

fn xml_attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
