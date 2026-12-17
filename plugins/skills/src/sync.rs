//! Session prefix freezing, `turn.start` delta coalescing, pinned-skill rendering, and hints.

use crate::contract::{
    validate_confined_relative_path, validate_pinned_skills, PinnedSkillConfig,
    MAX_PINNED_SKILLS_TOTAL_BYTES, MAX_PINNED_SKILL_BYTES, PINNED_SKILLS_TOTAL_TRUNCATED_MARKER,
    PINNED_SKILL_TRUNCATED_MARKER,
};
use crate::discovery::{read_bounded_utf8_file, resolve_pinned_skill_path};
use crate::markdown::parse_skill_markdown_with_body;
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
    validate_pinned_skills(entries)?;

    let mut resolved = Vec::new();
    let mut seen_canon = HashSet::new();
    let read_cap = MAX_PINNED_SKILL_BYTES.saturating_add(MAX_PINNED_SKILL_FRONTMATTER_SLACK);
    for entry in entries {
        if !entry.matches_role(role) {
            continue;
        }
        let rel = validate_confined_relative_path("pinned_skills path", &entry.path, true)?;
        let canon = resolve_pinned_skill_path(&rel, roots)?;
        if !seen_canon.insert(canon.clone()) {
            continue;
        }
        let (raw, file_clipped) = read_bounded_utf8_file(&canon, read_cap)?;
        let (skill, raw_body) = parse_skill_markdown_with_body(&canon, &raw)?;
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
        resolved.push((skill.name, rel, capped_body, over_per_skill));
    }

    if resolved.is_empty() {
        return Ok(None);
    }

    let mut out = String::from("### Pinned Skills\n");
    let mut names = Vec::with_capacity(resolved.len());
    let mut truncated = false;
    let total_marker_nl = format!("{PINNED_SKILLS_TOTAL_TRUNCATED_MARKER}\n");
    let total_count = resolved.len();

    for (idx, (name, rel, body, per_skill_trunc)) in resolved.into_iter().enumerate() {
        let has_more = idx + 1 < total_count;
        let open = format!(
            "<pinned_skill name=\"{}\" path=\"{}\">\n",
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
        let covered = impromptu_host::allows_tool_patterns(frozen, t);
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

pub(crate) fn build_skills_delta_note(
    prev: &BTreeMap<String, Option<String>>,
    curr: &BTreeMap<String, Option<String>>,
    locked_tools: &[String],
) -> Option<String> {
    build_skills_delta_note_with_reloaded(prev, curr, locked_tools, &[])
}

fn build_skills_delta_note_with_reloaded(
    prev: &BTreeMap<String, Option<String>>,
    curr: &BTreeMap<String, Option<String>>,
    locked_tools: &[String],
    reloaded: &[String],
) -> Option<String> {
    let enabled: Vec<String> = curr
        .iter()
        .filter(|(k, v)| prev.get(*k) != Some(*v))
        .map(|(k, p)| {
            p.as_deref()
                .map_or_else(|| k.clone(), |path| format!("{k} (path: {path})"))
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
        attrs.push(format!(
            "reloaded=\"{}\"",
            xml_attr_escape(&reloaded.join(", "))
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
    if locked_tools.is_empty() {
        Some(format!("<skills_delta {}/>", attrs.join(" ")))
    } else {
        Some(format!(
            "<skills_delta {}>Tool allowlist is locked at turn 1 under enforce_allowed_tools; locked tools require a new session.</skills_delta>",
            attrs.join(" ")
        ))
    }
}

pub(crate) fn build_state_sync(
    existing_sync: Option<SkillsSyncState>,
    mut st: SkillsState,
    full_catalog: &[LoadedSkill],
    active: &[LoadedSkill],
    hints: Vec<String>,
    lock_session: bool,
    rollback_error: Option<String>,
) -> BuildStateOut {
    let current_map: BTreeMap<String, Option<String>> = active
        .iter()
        .map(|ls| (ls.skill.name.clone(), path_opt(&ls.skill)))
        .collect();
    let current_digest = selection_digest(&current_map);
    let current_content_digest = catalog_content_digest(full_catalog);
    let (sync, sync_dirty, delta) = match existing_sync {
        Some(mut sync) => {
            // Keep session prefix & tool schemas frozen across turns 2..N.
            st.allowed_patterns = sync.frozen_allowed_patterns.clone();
            st.enforce_allowed = sync.frozen_enforce_allowed;
            if let Some(err) = rollback_error {
                let gen = sync.reload_generation.max(1);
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
                (Some(sync), err_changed, note)
            } else {
                let selection_dirty = current_digest != sync.last_sent_selection_digest;
                let content_dirty = !sync.catalog_digest.is_empty()
                    && current_content_digest != sync.catalog_digest;
                let recovered = sync.rolled_back;
                let needs_seed = (sync.last_good_catalog.is_empty() && !full_catalog.is_empty())
                    || sync.catalog_digest.is_empty();
                let dirty = selection_dirty || content_dirty || recovered;
                let locked = if selection_dirty && sync.frozen_enforce_allowed {
                    let newly_enabled: Vec<&LoadedSkill> = active
                        .iter()
                        .filter(|ls| {
                            sync.last_sent_skills.get(&ls.skill.name) != Some(&path_opt(&ls.skill))
                        })
                        .collect();
                    uncovered_tools(&newly_enabled, &sync.frozen_allowed_patterns)
                } else {
                    Vec::new()
                };
                let reloaded: Vec<String> = if content_dirty {
                    let prev_hashes = content_hash_map(&sync.last_good_catalog);
                    let curr_hashes = content_hash_map(active);
                    curr_hashes
                        .iter()
                        .filter(|(k, v)| {
                            sync.last_sent_skills.get(*k) == current_map.get(*k)
                                && prev_hashes.get(*k) != Some(*v)
                        })
                        .map(|(k, _)| {
                            current_map
                                .get(k)
                                .and_then(|p| p.as_deref())
                                .map_or_else(|| k.clone(), |p| format!("{k} (path: {p})"))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let delta = if selection_dirty || !reloaded.is_empty() {
                    build_skills_delta_note_with_reloaded(
                        &sync.last_sent_skills,
                        &current_map,
                        &locked,
                        &reloaded,
                    )
                } else {
                    None
                };
                if content_dirty || selection_dirty {
                    sync.reload_generation = sync.reload_generation.max(1).saturating_add(1);
                } else if sync.reload_generation == 0 {
                    sync.reload_generation = 1;
                }
                let sync_dirty = dirty || needs_seed;
                if sync_dirty {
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
            for p in active
                .iter()
                .filter(|ls| {
                    ls.skill.is_model_invocable() || st.injected_skills.contains(&ls.skill.name)
                })
                .flat_map(|ls| &ls.skill.allowed_tools)
            {
                if !st.allowed_patterns.contains(p) {
                    st.allowed_patterns.push(p.clone());
                }
            }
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

pub(crate) fn build_skill_hints(
    matched: &[(&LoadedSkill, &'static str, String)],
    frozen_tools: Option<&[String]>,
) -> (Vec<String>, Vec<SkillTurnUsage>) {
    let (mut hints, mut usage) = (
        Vec::with_capacity(matched.len()),
        Vec::with_capacity(matched.len()),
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
        let mode = if let Some(ref p) = p_opt {
            hints.push(format!(
                "<skill_hint name=\"{}\" trigger=\"{trigger}\" path=\"{}\">Use read_file to read instructions on demand.{lock_note}</skill_hint>",
                xml_attr_escape(&s.name),
                xml_attr_escape(p)
            ));
            "hinted"
        } else if let Some(b) = s.body.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            let body = if b.chars().count() > 16_000 {
                format!("{}...\n[truncated]", trunc(b, 16_000))
            } else {
                b.into()
            };
            hints.push(format!(
                "<skill_hint name=\"{}\" trigger=\"{trigger}\">\n{body}{lock_note}\n</skill_hint>",
                xml_attr_escape(&s.name)
            ));
            "injected"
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
    (hints, usage)
}

fn xml_attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
