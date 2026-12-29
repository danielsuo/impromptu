//! Typed Store ORM tables (`skills`, `role_skills`, `agent_skills`, `skill_paths`) and queries.

use crate::contract::{normalize_channel_key, role_id_eq, validate_channel_prompt_files};
use crate::markdown::{append_body_segment, compact, parse_skill_markdown_with_body};
use crate::store_migration::migrate_legacy_skills_state;
use crate::{ChannelPromptFiles, RoleSkillBindings, SkillEntry, SkillSelection, SkillsState};
use impromptu_core::state::{
    Caller, CommitOp, Filter, OrderBy, StoreBackend, StoreBackendExt, TableQuery, VersionedRow,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

pub use crate::store_migration::{migrate_legacy_agent_skills, LegacyAgentSkills};
pub use crate::store_paths::{
    add_skill_path, list_skill_paths, list_skill_paths_json, read_dynamic_skill_paths,
    remove_skill_path, seed_skill_paths_from_config, set_skill_path_enabled, sync_plugin_skills,
    PluginSkillBundle,
};

const MAX_STORED_SKILL_CONTENT_BYTES: usize = 64 * 1024;
const ROLE_SKILL_IN_CHUNK: usize = 250;
const SKILL_READ_PARALLEL_THRESHOLD: usize = 4;
const SKILL_READ_MAX_THREADS: usize = 8;

store_table! {
    #[derive(Serialize, Deserialize)]
    pub struct Skill {
        table: "skills",
        pk: name,
        versioned: true,
        columns: {
            name: Text,
            description: Text,
            source: Text,
            path: Text,
            #[serde(skip_serializing)]
            content: Option<Text>,
            model_invocable: Bool,
            user_invocable: Bool,
        },
    }
}

store_table! {
    #[derive(Serialize, Deserialize)]
    pub struct RoleSkill {
        table: "role_skills",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            role: Text,
            skill: Text,
            enabled: Bool,
        },
        indexes: [
            idx_role_skills_role(role, skill),
        ],
    }
}

store_table! {
    #[derive(Serialize, Deserialize)]
    pub struct AgentSkill {
        table: "agent_skills",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            agent: Text,
            skill: Text,
            enabled: Bool,
            override_state: Option<Text>,
        },
        indexes: [
            idx_agent_skills_agent(agent, skill),
        ],
    }
}

store_table! {
    #[derive(Serialize, Deserialize)]
    pub struct SkillPath {
        table: "skill_paths",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            path: Text,
            enabled: Bool,
            removed: Bool,
            source: Text,
            skills_count: Int,
            manifest_error: Option<Text>,
        },
        indexes: [
            idx_skill_paths_enabled(enabled, removed),
        ],
    }
}

pub(crate) fn role_skill_pk(role: &str, skill: &str) -> String {
    format!("{role}/{skill}")
}

pub fn agent_skill_pk(agent: &str, skill: &str) -> String {
    format!("{agent}/{skill}")
}

pub fn is_file_skill_source(src: &str) -> bool {
    let s = src.trim();
    !s.is_empty() && !matches!(s, "inline" | "override") && !s.starts_with("override (")
}

pub(crate) fn canonical_skill_path_str(raw: &str) -> String {
    if !is_file_skill_source(raw) {
        return String::new();
    }
    crate::canon_or_self(Path::new(raw.trim()))
        .display()
        .to_string()
}

pub(crate) fn canonical_skill_description(raw: &str) -> String {
    compact(raw)
}

pub(crate) fn truncate_stored_skill_content(mut content: String) -> String {
    if content.len() > MAX_STORED_SKILL_CONTENT_BYTES {
        let mut end = MAX_STORED_SKILL_CONTENT_BYTES;
        while end > 0 && !content.is_char_boundary(end) {
            end -= 1;
        }
        content.truncate(end);
    }
    content
}

pub(crate) fn has_different_live_file(prev: &Skill, incoming_canon_path: &str) -> bool {
    if !is_file_skill_source(&prev.path) {
        return false;
    }
    let prev_canon = canonical_skill_path_str(&prev.path);
    if prev_canon.is_empty() || prev_canon == incoming_canon_path {
        return false;
    }
    Path::new(&prev_canon).is_file()
}

fn description_is_overlay_compatible(cur_desc: &str, base_desc: &str) -> bool {
    if cur_desc == base_desc {
        return true;
    }
    if base_desc.is_empty() {
        return !cur_desc.is_empty();
    }
    if cur_desc.starts_with(base_desc) {
        return true;
    }
    let prefix = crate::trunc(base_desc, 157);
    !prefix.is_empty() && cur_desc.starts_with(prefix) && cur_desc.ends_with("...")
}

fn content_is_overlay_superset(cur_content: Option<&str>, base_content: Option<&str>) -> bool {
    let (Some(cur_c), Some(base_c)) = (cur_content, base_content) else {
        return false;
    };
    let base_t = base_c.trim_end();
    if base_t.is_empty() {
        return false;
    }
    if let Some(rest) = cur_c.strip_prefix(base_t) {
        if let Some(after_sep) = rest.strip_prefix("\n\n") {
            return !after_sep.is_empty() || cur_c.len() + 4 > MAX_STORED_SKILL_CONTENT_BYTES;
        }
        if rest.is_empty() || rest == "\n" {
            return cur_c.len() + 2 > MAX_STORED_SKILL_CONTENT_BYTES;
        }
    }
    false
}

/// Returns `true` when `cur` already equals `base` or represents a `mode: append` overlay
/// composed on top of the exact unchanged `base` file (`base.content` still matches `cur`'s
/// base prefix byte-for-byte). Any edit to `base`'s YAML frontmatter or body changes
/// `base.content` and returns `false` so genuine edits still update once.
pub(crate) fn skill_matches_or_is_overlay(cur: &Skill, base: &Skill) -> bool {
    if cur == base {
        return true;
    }
    if cur.name != base.name
        || cur.path != base.path
        || cur.source != base.source
        || cur.model_invocable != base.model_invocable
        || cur.user_invocable != base.user_invocable
        || base.path.is_empty()
        || base.content.is_none()
    {
        return false;
    }
    if !description_is_overlay_compatible(&cur.description, &base.description) {
        return false;
    }
    cur.content == base.content
        || content_is_overlay_superset(cur.content.as_deref(), base.content.as_deref())
}

pub(crate) fn build_file_skill_record(s: &crate::Skill) -> Skill {
    let raw_path = if s.path.as_os_str().is_empty() {
        String::new()
    } else {
        s.path.display().to_string()
    };
    let path = canonical_skill_path_str(&raw_path);
    let source = if path.is_empty() {
        crate::src_str(s)
    } else {
        path.clone()
    };
    let content = read_bounded_skill_content(&path);
    Skill {
        name: s.name.clone(),
        description: canonical_skill_description(&s.description),
        source,
        path,
        content,
        model_invocable: s.is_model_invocable(),
        user_invocable: s.is_user_invocable(),
    }
}

pub(crate) fn read_bounded_skill_content(path: &str) -> Option<String> {
    if !is_file_skill_source(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() as usize > MAX_STORED_SKILL_CONTENT_BYTES {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(MAX_STORED_SKILL_CONTENT_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_STORED_SKILL_CONTENT_BYTES)
        .then(|| String::from_utf8_lossy(&buf).into_owned())
}

fn read_bounded_skill_contents(paths: &[String]) -> BTreeMap<String, Option<String>> {
    if paths.len() <= SKILL_READ_PARALLEL_THRESHOLD {
        return paths
            .iter()
            .map(|p| (p.clone(), read_bounded_skill_content(p)))
            .collect();
    }
    let workers = paths.len().min(SKILL_READ_MAX_THREADS);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out = BTreeMap::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let next = &next;
                scope.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(path) = paths.get(idx) else {
                            break;
                        };
                        local.push((path.clone(), read_bounded_skill_content(path)));
                    }
                    local
                })
            })
            .collect();
        for h in handles {
            if let Ok(items) = h.join() {
                out.extend(items);
            }
        }
    });
    out
}

fn skill_metadata_matches(
    prev: &Skill,
    desc: &str,
    source: &str,
    path: &str,
    entry: &SkillEntry,
) -> bool {
    prev.path == path
        && prev.description == desc
        && prev.source == source
        && prev.model_invocable == entry.model_invocable
        && prev.user_invocable == entry.user_invocable
}

pub(crate) fn ensure_skill_tables_only(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_record_table::<Skill>()?;
    store.ensure_record_table::<RoleSkill>()?;
    store.ensure_record_table::<AgentSkill>()?;
    store.ensure_record_table::<SkillPath>()
}

pub fn ensure_skill_tables(store: &dyn StoreBackend) -> Result<(), String> {
    ensure_skill_tables_only(store)?;
    migrate_legacy_skills_state(store, &[], |_| Ok(()))
}

pub fn read_agent_skill_selection(
    store: &dyn StoreBackend,
    agent: &str,
    role: Option<&str>,
) -> Result<SkillSelection, String> {
    let mut role_enabled: BTreeMap<String, bool> = BTreeMap::new();
    if let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) {
        for row in store.try_table_query::<RoleSkill>(TableQuery::new().filter(Filter::eq("role", r)))? {
            role_enabled.insert(row.skill, row.enabled);
        }
    }
    let mut overrides: BTreeMap<String, Option<String>> = BTreeMap::new();
    for row in store.try_table_query::<AgentSkill>(TableQuery::new().filter(Filter::eq("agent", agent)))? {
        overrides.insert(row.skill, row.override_state);
    }
    let mut names: BTreeSet<String> = role_enabled.keys().cloned().collect();
    names.extend(overrides.keys().cloned());
    let mut disabled = Vec::new();
    for name in names {
        match overrides.get(&name).and_then(|o| o.as_deref()) {
            Some("disabled") => disabled.push(name),
            Some("enabled") => {}
            _ => {
                if role_enabled.get(&name) == Some(&false) {
                    disabled.push(name);
                }
            }
        }
    }
    Ok(SkillSelection {
        enabled: None,
        disabled,
    })
}

/// Reads explicit `role_skills` bindings (and matching `skills` table rows) for `role` so narrow
/// (`shell_access = false`) roles load strictly their role-bound skills without global catalog leak.
pub fn read_role_skill_bindings(
    store: &dyn StoreBackend,
    role: Option<&str>,
) -> Result<RoleSkillBindings, String> {
    let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(RoleSkillBindings::default());
    };
    let mut rows =
        store.try_table_query::<RoleSkill>(TableQuery::new().filter(Filter::eq("role", r)))?;
    if rows.is_empty() && (r.contains(['-', '_']) || r.bytes().any(|b| b.is_ascii_uppercase())) {
        rows = store
            .try_table_query::<RoleSkill>(TableQuery::new())?
            .into_iter()
            .filter(|row| role_id_eq(&row.role, r))
            .collect();
    }
    let mut enabled_set = BTreeSet::new();
    let mut disabled_set = BTreeSet::new();
    for row in rows {
        let name = row.skill.trim().to_string();
        if name.is_empty() {
            continue;
        }
        if row.enabled {
            disabled_set.remove(&name);
            enabled_set.insert(name);
        } else {
            enabled_set.remove(&name);
            disabled_set.insert(name);
        }
    }
    let enabled_skills: Vec<String> = enabled_set.into_iter().collect();
    let mut by_name: BTreeMap<String, Skill> = BTreeMap::new();
    for chunk in enabled_skills.chunks(ROLE_SKILL_IN_CHUNK) {
        for sk in store.try_table_query::<Skill>(
            TableQuery::new().filter(Filter::is_in("name", chunk.iter().map(String::as_str))),
        )? {
            by_name.entry(sk.name.clone()).or_insert(sk);
        }
    }
    let mut store_skills = Vec::with_capacity(by_name.len());
    for name in &enabled_skills {
        if let Some(sk) = by_name.remove(name) {
            store_skills.push(crate::Skill {
                name: sk.name,
                path: if is_file_skill_source(&sk.path) {
                    PathBuf::from(sk.path)
                } else {
                    PathBuf::new()
                },
                description: sk.description,
                disable_model_invocation: !sk.model_invocable,
                user_invoked: sk.user_invocable && !sk.model_invocable,
                body: sk.content,
                ..Default::default()
            });
        }
    }
    Ok(RoleSkillBindings {
        enabled_skills,
        disabled_skills: disabled_set.into_iter().collect(),
        store_skills,
    })
}

/// Reads and path-validates `body.prompt_files` (`<= 16` confined relative files) from the active
/// Store `channel:<channel>` node.
pub fn read_channel_prompt_files(
    store: &dyn StoreBackend,
    channel: Option<&str>,
) -> Result<ChannelPromptFiles, String> {
    let Some(raw_ch) = channel.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ChannelPromptFiles::default());
    };
    let norm = normalize_channel_key(raw_ch)?;
    let node_id = format!("channel:{norm}");
    let Some(node) = store.node_get(&node_id)?.filter(|n| !n.deleted) else {
        return Ok(ChannelPromptFiles {
            channel: Some(norm),
            prompt_files: Vec::new(),
        });
    };
    let prompt_files = match node.body.get("prompt_files") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut raw = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let Some(s) = item.as_str() else {
                    return Err(format!(
                        "invalid store node '{node_id}' prompt_files[{idx}]: expected string"
                    ));
                };
                raw.push(s.to_string());
            }
            validate_channel_prompt_files(&format!("store node '{node_id}' prompt_files"), &raw)?
        }
        Some(other) => {
            return Err(format!(
                "invalid store node '{node_id}' prompt_files: expected string array, got {other}"
            ));
        }
    };
    Ok(ChannelPromptFiles {
        channel: Some(norm),
        prompt_files,
    })
}

pub fn sync_skills_state_to_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    agent: &str,
    role: Option<&str>,
    state: &SkillsState,
) -> Result<(), String> {
    sync_skills_state_to_store_inner(
        store,
        caller,
        agent,
        role,
        state,
        state.reload_generation > 1,
    )
}

pub(crate) fn sync_skills_state_to_store_inner(
    store: &dyn StoreBackend,
    caller: &Caller,
    agent: &str,
    role: Option<&str>,
    state: &SkillsState,
    force_reread: bool,
) -> Result<(), String> {
    ensure_skill_tables_only(store)?;
    let existing_skills: BTreeMap<String, Skill> = store
        .table_list::<Skill>()?
        .into_iter()
        .map(|r| (r.name.clone(), r))
        .collect();
    let norm_role = role.map(str::trim).filter(|s| !s.is_empty());
    let existing_role: BTreeMap<String, RoleSkill> = match norm_role {
        Some(r) => store
            .table_filter::<RoleSkill>(Filter::eq("role", r))?
            .into_iter()
            .map(|x| (x.id.clone(), x))
            .collect(),
        None => BTreeMap::new(),
    };
    let existing_agent: BTreeMap<String, AgentSkill> = store
        .table_filter::<AgentSkill>(Filter::eq("agent", agent))?
        .into_iter()
        .map(|x| (x.id.clone(), x))
        .collect();

    let resolved_paths: Vec<String> = state
        .available
        .iter()
        .map(|entry| {
            let raw = entry.path.as_deref().unwrap_or_else(|| {
                if is_file_skill_source(&entry.source) {
                    entry.source.as_str()
                } else {
                    ""
                }
            });
            canonical_skill_path_str(raw)
        })
        .collect();
    let canonical_descs: Vec<String> = state
        .available
        .iter()
        .map(|entry| canonical_skill_description(&entry.description))
        .collect();
    let canonical_sources: Vec<String> = state
        .available
        .iter()
        .zip(&resolved_paths)
        .map(|(entry, path)| {
            if !path.is_empty() {
                path.clone()
            } else {
                entry.source.clone()
            }
        })
        .collect();

    // Reuse cached `Skill.content` when metadata is unchanged and no explicit reload occurred,
    // avoiding sequential reads of the entire skill catalog on every agent boot.
    let mut to_read_set = BTreeSet::new();
    for (((entry, path), desc), src) in state
        .available
        .iter()
        .zip(&resolved_paths)
        .zip(&canonical_descs)
        .zip(&canonical_sources)
    {
        if !is_file_skill_source(path) {
            continue;
        }
        let prev = existing_skills.get(&entry.name);
        if prev.is_some_and(|p| has_different_live_file(p, path)) {
            continue;
        }
        let overlays = state.overlay_paths.get(&entry.name);
        let has_overlays = overlays.is_some_and(|v| !v.is_empty());
        let cached_ok = !force_reread
            && !has_overlays
            && prev.is_some_and(|p| {
                p.content.is_some() && skill_metadata_matches(p, desc, src, path, entry)
            });
        if !cached_ok {
            to_read_set.insert(path.clone());
            if let Some(ovs) = overlays {
                for ov in ovs {
                    if is_file_skill_source(ov) {
                        to_read_set.insert(ov.clone());
                    }
                }
            }
        }
    }
    let to_read: Vec<String> = to_read_set.into_iter().collect();
    let fresh_contents = read_bounded_skill_contents(&to_read);

    let mut ops = Vec::new();
    let mut seen_names = BTreeSet::new();
    for (((entry, path), desc), src) in state
        .available
        .iter()
        .zip(resolved_paths)
        .zip(canonical_descs)
        .zip(canonical_sources)
    {
        if !seen_names.insert(entry.name.clone()) {
            continue;
        }
        let prev_skill = existing_skills.get(&entry.name);
        let preserve_existing_skill = prev_skill.is_some_and(|p| {
            has_different_live_file(p, &path)
                || (path.is_empty()
                    && entry.source == "inline"
                    && p.source.starts_with("bundled:")
                    && canonical_skill_description(&p.description) == desc
                    && p.model_invocable == entry.model_invocable
                    && p.user_invocable == entry.user_invocable)
        });
        if !preserve_existing_skill {
            let mut content = match fresh_contents.get(&path) {
                Some(fresh) => fresh.clone(),
                None => prev_skill.and_then(|s| {
                    (canonical_skill_path_str(&s.path) == path)
                        .then(|| s.content.clone())
                        .flatten()
                }),
            };
            if let (Some(base_raw), Some(ovs)) =
                (content.as_mut(), state.overlay_paths.get(&entry.name))
            {
                for ov_path in ovs {
                    if let Some(ov_raw) = fresh_contents.get(ov_path).and_then(Clone::clone) {
                        let ov_body = parse_skill_markdown_with_body(ov_path, &ov_raw)
                            .map(|(_, body)| body)
                            .unwrap_or(ov_raw);
                        append_body_segment(base_raw, &ov_body);
                    }
                }
                *base_raw = truncate_stored_skill_content(std::mem::take(base_raw));
            }
            let effective_source = if path.is_empty()
                && src == "inline"
                && prev_skill.is_some_and(|p| p.path.is_empty() && p.source.starts_with("plugin:"))
            {
                prev_skill.map_or(src, |p| p.source.clone())
            } else {
                src
            };
            let sk_rec = Skill {
                name: entry.name.clone(),
                description: desc,
                source: effective_source,
                path,
                content,
                model_invocable: entry.model_invocable,
                user_invocable: entry.user_invocable,
            };
            if prev_skill != Some(&sk_rec) {
                ops.push(CommitOp::table_put(&caller.principal, &sk_rec, true)?);
            }
        }

        if let Some(r) = norm_role {
            let rpk = role_skill_pk(r, &entry.name);
            if !existing_role.contains_key(&rpk) {
                let rrec = RoleSkill {
                    id: rpk,
                    role: r.to_string(),
                    skill: entry.name.clone(),
                    enabled: true,
                };
                ops.push(CommitOp::table_put(&caller.principal, &rrec, true)?);
            }
        }

        let apk = agent_skill_pk(agent, &entry.name);
        let prev = existing_agent.get(&apk);
        let arec = AgentSkill {
            id: apk,
            agent: agent.to_string(),
            skill: entry.name.clone(),
            enabled: entry.enabled,
            override_state: prev.and_then(|p| p.override_state.clone()),
        };
        if prev != Some(&arec) {
            ops.push(CommitOp::table_put(&caller.principal, &arec, true)?);
        }
    }

    for (apk, old) in &existing_agent {
        if !seen_names.contains(&old.skill) && old.override_state.is_none() {
            ops.push(CommitOp::table_delete::<AgentSkill>(
                &caller.principal,
                apk.as_str(),
                true,
            ));
        }
    }

    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops)?;
    }
    Ok(())
}

fn normalize_override_state(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("enabled") => Ok(Some("enabled".into())),
        Some("disabled") => Ok(Some("disabled".into())),
        Some(other) => Err(format!(
            "invalid override_state '{other}': expected 'enabled', 'disabled', or null"
        )),
    }
}

pub fn set_agent_skill_override(
    store: &dyn StoreBackend,
    caller: &Caller,
    agent: &str,
    skill: &str,
    override_state: Option<&str>,
    expected_version: Option<u64>,
) -> Result<VersionedRow<AgentSkill>, String> {
    let skill = skill.trim();
    if skill.is_empty() {
        return Err("skill must not be empty".into());
    }
    let ov = normalize_override_state(override_state)?;
    ensure_skill_tables(store)?;
    let pk = agent_skill_pk(agent, skill);
    let existing = store.table_get::<AgentSkill>(pk.clone())?;
    let rec = AgentSkill {
        id: pk,
        agent: agent.to_string(),
        skill: skill.to_string(),
        enabled: existing
            .as_ref()
            .map_or_else(|| ov.as_deref() != Some("disabled"), |r| r.enabled),
        override_state: ov,
    };
    store.table_put(caller, &rec, expected_version, false)
}

pub fn set_agent_skill_selection(
    store: &dyn StoreBackend,
    caller: &Caller,
    agent: &str,
    role: Option<&str>,
    selection: &SkillSelection,
) -> Result<Vec<VersionedRow<AgentSkill>>, String> {
    ensure_skill_tables(store)?;
    let mut role_disabled = BTreeSet::new();
    if let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) {
        for row in store.table_filter::<RoleSkill>(Filter::eq("role", r))? {
            if !row.enabled {
                role_disabled.insert(row.skill);
            }
        }
    }
    let existing: BTreeMap<String, AgentSkill> = store
        .table_filter::<AgentSkill>(Filter::eq("agent", agent))?
        .into_iter()
        .map(|r| (r.skill.clone(), r))
        .collect();
    let mut names: BTreeSet<String> = existing.keys().cloned().collect();
    if selection.enabled.is_none() {
        names.extend(role_disabled.iter().cloned());
    }
    if let Some(ref en) = selection.enabled {
        names.extend(en.iter().cloned());
    }
    names.extend(selection.disabled.iter().cloned());

    let mut ops = Vec::new();
    for name in names {
        let ov = if selection.disabled.iter().any(|d| d == &name) {
            Some("disabled".to_string())
        } else if let Some(ref en) = selection.enabled {
            Some(
                if en.iter().any(|e| e == &name) {
                    "enabled"
                } else {
                    "disabled"
                }
                .to_string(),
            )
        } else if role_disabled.contains(&name) {
            Some("enabled".to_string())
        } else {
            None
        };
        let prev = existing.get(&name);
        let next = AgentSkill {
            id: agent_skill_pk(agent, &name),
            agent: agent.to_string(),
            skill: name,
            enabled: prev.map_or_else(|| ov.as_deref() != Some("disabled"), |r| r.enabled),
            override_state: ov,
        };
        if prev != Some(&next) {
            ops.push(CommitOp::table_put(&caller.principal, &next, false)?);
        }
    }
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops)?;
    }
    list_agent_skills_versioned(store, agent)
}

pub fn reset_agent_skill_overrides(
    store: &dyn StoreBackend,
    caller: &Caller,
    agent: &str,
) -> Result<Vec<VersionedRow<AgentSkill>>, String> {
    ensure_skill_tables(store)?;
    let catalog: BTreeSet<String> = store
        .table_list::<Skill>()?
        .into_iter()
        .map(|s| s.name)
        .collect();
    let rows = store.table_filter::<AgentSkill>(Filter::eq("agent", agent))?;
    let mut ops = Vec::new();
    for mut row in rows {
        if row.override_state.is_none() {
            continue;
        }
        if catalog.contains(&row.skill) {
            row.override_state = None;
            ops.push(CommitOp::table_put(&caller.principal, &row, false)?);
        } else {
            ops.push(CommitOp::table_delete::<AgentSkill>(
                &caller.principal,
                row.id,
                false,
            ));
        }
    }
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops)?;
    }
    list_agent_skills_versioned(store, agent)
}

pub fn set_role_skill_enabled(
    store: &dyn StoreBackend,
    caller: &Caller,
    role: &str,
    skill: &str,
    enabled: bool,
) -> Result<VersionedRow<RoleSkill>, String> {
    ensure_skill_tables(store)?;
    let rec = RoleSkill {
        id: role_skill_pk(role, skill),
        role: role.to_string(),
        skill: skill.to_string(),
        enabled,
    };
    store.table_put(caller, &rec, None, false)
}

pub fn list_agent_skills_versioned(
    store: &dyn StoreBackend,
    agent: &str,
) -> Result<Vec<VersionedRow<AgentSkill>>, String> {
    ensure_skill_tables(store)?;
    store.table_query_versioned::<AgentSkill>(
        TableQuery::where_eq("agent", agent).order_by(OrderBy::asc("skill")),
    )
}

pub fn read_agent_skills_state(
    store: &dyn StoreBackend,
    agent: &str,
    role: Option<&str>,
) -> Result<Option<SkillsState>, String> {
    ensure_skill_tables(store)?;
    let agent_rows = store.table_query::<AgentSkill>(
        TableQuery::where_eq("agent", agent).order_by(OrderBy::asc("skill")),
    )?;
    if agent_rows.is_empty() {
        return Ok(None);
    }
    let skills: BTreeMap<String, Skill> = store
        .table_list::<Skill>()?
        .into_iter()
        .map(|s| (s.name.clone(), s))
        .collect();
    let selection = read_agent_skill_selection(store, agent, role)?;

    let mut available = Vec::with_capacity(agent_rows.len());
    let mut invocable = Vec::new();
    let mut loaded_count = 0;
    for row in agent_rows {
        let meta = skills.get(&row.skill);
        if row.enabled {
            loaded_count += 1;
            if meta.is_none_or(|m| m.model_invocable) {
                invocable.push(row.skill.clone());
            }
        }
        available.push(SkillEntry {
            name: row.skill,
            description: meta.map_or_else(String::new, |m| m.description.clone()),
            source: meta.map_or_else(String::new, |m| m.source.clone()),
            path: meta.and_then(|m| (!m.path.is_empty()).then(|| m.path.clone())),
            enabled: row.enabled,
            model_invocable: meta.is_none_or(|m| m.model_invocable),
            user_invocable: meta.is_some_and(|m| m.user_invocable),
        });
    }
    Ok(Some(SkillsState {
        loaded_count,
        invocable,
        available,
        selection,
        ..Default::default()
    }))
}

pub fn list_skills_snapshot_json(store: &dyn StoreBackend) -> Result<(Value, Value, Value), String> {
    let to_arr = |vals: Vec<Value>| Value::Array(vals);
    let skills = store
        .table_query_versioned::<Skill>(TableQuery::new().order_by(OrderBy::asc("name")))?
        .into_iter()
        .map(|v| serde_json::to_value(&v).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let role_skills = store
        .table_query_versioned::<RoleSkill>(TableQuery::new().order_by(OrderBy::asc("id")))?
        .into_iter()
        .map(|v| serde_json::to_value(&v).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let agent_skills = store
        .table_query_versioned::<AgentSkill>(TableQuery::new().order_by(OrderBy::asc("id")))?
        .into_iter()
        .map(|v| serde_json::to_value(&v).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((to_arr(skills), to_arr(role_skills), to_arr(agent_skills)))
}
