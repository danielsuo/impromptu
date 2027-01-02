//! Store `skill_paths` CRUD, config seeding, and active-plugin skill synchronization.

use crate::store::{
    build_file_skill_record, canonical_skill_description, ensure_skill_tables,
    ensure_skill_tables_only, has_different_live_file, skill_matches_or_is_overlay,
    truncate_stored_skill_content, Skill, SkillPath,
};
use crate::{
    canon_or_self, configured_skill_paths, load_skills, DynamicSkillPaths, Skill as ParsedSkill,
};
use impromptu_core::state::{
    Caller, CommitOp, Filter, OrderBy, StoreBackend, StoreBackendExt, TableQuery, VersionedRow,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn upsert_discovered_skills(
    store: &dyn StoreBackend,
    caller: &Caller,
    skills: &[ParsedSkill],
) -> Result<(), String> {
    ensure_skill_tables_only(store)?;
    let existing: BTreeMap<String, Skill> = store
        .table_list::<Skill>()?
        .into_iter()
        .map(|s| (s.name.clone(), s))
        .collect();
    let mut ops = Vec::new();
    let mut seen_names = BTreeSet::new();
    for s in skills {
        if !seen_names.insert(s.name.as_str()) {
            continue;
        }
        let rec = build_file_skill_record(s);
        if existing
            .get(&s.name)
            .is_some_and(|cur| skill_matches_or_is_overlay(cur, &rec))
        {
            continue;
        }
        ops.push(CommitOp::table_put(&caller.principal, &rec, false)?);
    }
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct PluginSkillBundle {
    pub plugin_name: String,
    pub skill_paths: Vec<std::path::PathBuf>,
    pub inline_skills: Vec<ParsedSkill>,
}

struct DesiredPluginSkills<'a> {
    paths: BTreeMap<String, (String, Vec<ParsedSkill>)>,
    inline: BTreeMap<String, (String, &'a ParsedSkill)>,
}

fn collect_plugin_desired<'a>(active_bundles: &'a [PluginSkillBundle]) -> DesiredPluginSkills<'a> {
    let mut paths: BTreeMap<String, (String, Vec<ParsedSkill>)> = BTreeMap::new();
    let mut inline: BTreeMap<String, (String, &'a ParsedSkill)> = BTreeMap::new();
    for bundle in active_bundles {
        let src = format!("plugin:{}", bundle.plugin_name);
        for p in &bundle.skill_paths {
            let p_canon = canon_or_self(p);
            let p_str = p_canon.display().to_string();
            paths
                .entry(p_str)
                .or_insert_with(|| (src.clone(), load_skills(&p_canon)));
        }
        for s in &bundle.inline_skills {
            if s.path.as_os_str().is_empty() && !s.name.trim().is_empty() {
                inline.entry(s.name.clone()).or_insert((src.clone(), s));
            }
        }
    }
    DesiredPluginSkills { paths, inline }
}

fn prune_stale_plugin_paths(
    store: &dyn StoreBackend,
    caller: &Caller,
    existing_paths: &BTreeMap<String, VersionedRow<SkillPath>>,
    desired_paths: &BTreeMap<String, (String, Vec<ParsedSkill>)>,
) -> Result<(), String> {
    let mut removed_paths = Vec::new();
    let mut path_ops = Vec::new();
    for (id, cur) in existing_paths {
        if cur.source.starts_with("plugin:") && !desired_paths.contains_key(id) {
            path_ops.push(CommitOp::table_delete::<SkillPath>(
                &caller.principal,
                id.as_str(),
                false,
            ));
            removed_paths.push(cur.path.clone());
        }
    }
    if !path_ops.is_empty() {
        store.commit_as(caller, &[], &path_ops)?;
    }
    for rp in &removed_paths {
        prune_skills_for_removed_path(store, caller, rp)?;
    }
    Ok(())
}

fn sync_plugin_skill_rows(
    caller: &Caller,
    existing_skills: &BTreeMap<String, VersionedRow<Skill>>,
    enabled_discovered: Vec<&ParsedSkill>,
    desired_inline: &BTreeMap<String, (String, &ParsedSkill)>,
    upsert_ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let mut discovered_names = BTreeSet::new();
    for s in enabled_discovered {
        if !discovered_names.insert(s.name.as_str()) {
            continue;
        }
        let rec = build_file_skill_record(s);
        if let Some(cur) = existing_skills.get(&s.name) {
            if has_different_live_file(&cur.record, &rec.path)
                || skill_matches_or_is_overlay(&cur.record, &rec)
            {
                continue;
            }
        }
        upsert_ops.push(CommitOp::table_put(&caller.principal, &rec, false)?);
    }
    for (name, cur) in existing_skills {
        if cur.source.starts_with("plugin:")
            && cur.path.is_empty()
            && !desired_inline.contains_key(name)
            && !discovered_names.contains(name.as_str())
        {
            upsert_ops.push(CommitOp::table_delete::<Skill>(
                &caller.principal,
                name.as_str(),
                false,
            ));
        }
    }
    for (name, (src, s)) in desired_inline {
        if discovered_names.contains(name.as_str()) {
            continue;
        }
        let content = s
            .body
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| truncate_stored_skill_content(b.to_string()));
        let rec = Skill {
            name: name.clone(),
            description: canonical_skill_description(&s.description),
            source: src.clone(),
            path: String::new(),
            content,
            model_invocable: s.is_model_invocable(),
            user_invocable: s.is_user_invocable(),
        };
        match existing_skills.get(name) {
            Some(cur)
                if cur.path.is_empty()
                    && (cur.source.starts_with("plugin:") || cur.source == "inline") =>
            {
                if cur.record != rec {
                    upsert_ops.push(CommitOp::table_put(&caller.principal, &rec, false)?);
                }
            }
            None => {
                upsert_ops.push(CommitOp::table_put(&caller.principal, &rec, false)?);
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// Synchronize Store `skill_paths` and `skills` rows contributed by active plugins
/// (`source = "plugin:<name>"`), pruning stale entries when plugins are disabled or removed.
/// User (`source = "ui"`) and config (`source = "config"`) skill paths are never hijacked or pruned.
pub fn sync_plugin_skills(
    store: &dyn StoreBackend,
    caller: &Caller,
    active_bundles: &[PluginSkillBundle],
) -> Result<(), String> {
    ensure_skill_tables(store)?;
    let existing_paths: BTreeMap<String, VersionedRow<SkillPath>> = store
        .table_query_versioned::<SkillPath>(TableQuery::new())?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let DesiredPluginSkills {
        paths: desired_paths,
        inline: desired_inline,
    } = collect_plugin_desired(active_bundles);
    prune_stale_plugin_paths(store, caller, &existing_paths, &desired_paths)?;

    let mut upsert_ops = Vec::new();
    let mut enabled_discovered: Vec<&ParsedSkill> = Vec::new();
    for (p_str, (src, discovered)) in &desired_paths {
        match existing_paths.get(p_str) {
            Some(cur) if !cur.source.starts_with("plugin:") => {
                if cur.enabled && !cur.removed {
                    enabled_discovered.extend(discovered.iter());
                }
            }
            Some(cur) => {
                let next_enabled = if cur.removed { true } else { cur.enabled };
                let next = SkillPath {
                    id: p_str.clone(),
                    path: p_str.clone(),
                    enabled: next_enabled,
                    removed: false,
                    source: src.clone(),
                    skills_count: discovered.len() as i64,
                    manifest_error: None,
                };
                if cur.record != next {
                    upsert_ops.push(CommitOp::table_put(&caller.principal, &next, false)?);
                }
                if next_enabled {
                    enabled_discovered.extend(discovered.iter());
                }
            }
            None => {
                let rec = SkillPath {
                    id: p_str.clone(),
                    path: p_str.clone(),
                    enabled: true,
                    removed: false,
                    source: src.clone(),
                    skills_count: discovered.len() as i64,
                    manifest_error: None,
                };
                upsert_ops.push(CommitOp::table_put(&caller.principal, &rec, false)?);
                enabled_discovered.extend(discovered.iter());
            }
        }
    }

    let existing_skills: BTreeMap<String, VersionedRow<Skill>> = store
        .table_query_versioned::<Skill>(TableQuery::new())?
        .into_iter()
        .map(|r| (r.name.clone(), r))
        .collect();
    sync_plugin_skill_rows(
        caller,
        &existing_skills,
        enabled_discovered,
        &desired_inline,
        &mut upsert_ops,
    )?;
    if !upsert_ops.is_empty() {
        store.commit_as(caller, &[], &upsert_ops)?;
    }
    Ok(())
}

fn prune_skills_for_removed_path(
    store: &dyn StoreBackend,
    caller: &Caller,
    removed_path: &str,
) -> Result<(), String> {
    let active_paths = store.table_query::<SkillPath>(
        TableQuery::where_eq("enabled", true).filter(Filter::eq("removed", false)),
    )?;
    let mut still_active = BTreeMap::new();
    for sp in active_paths {
        for s in load_skills(Path::new(&sp.path)) {
            still_active.entry(s.name.clone()).or_insert(s);
        }
    }
    let rm = Path::new(removed_path);
    let rm_canon = canon_or_self(rm);
    for cur in store.table_list::<Skill>()? {
        if cur.path.is_empty() {
            continue;
        }
        let cur_path = Path::new(&cur.path);
        if !cur_path.starts_with(rm) && !canon_or_self(cur_path).starts_with(&rm_canon) {
            continue;
        }
        if let Some(replacement) = still_active.get(&cur.name) {
            upsert_discovered_skills(store, caller, std::slice::from_ref(replacement))?;
        } else {
            store.table_delete::<Skill>(caller, cur.name.as_str(), None, false)?;
        }
    }
    Ok(())
}

pub fn list_skill_paths(store: &dyn StoreBackend) -> Result<Vec<VersionedRow<SkillPath>>, String> {
    ensure_skill_tables(store)?;
    store.table_query_versioned::<SkillPath>(
        TableQuery::where_eq("removed", false).order_by(OrderBy::asc("id")),
    )
}

pub fn list_skill_paths_json(store: &dyn StoreBackend) -> Result<Value, String> {
    let rows = list_skill_paths(store)?
        .into_iter()
        .map(|v| serde_json::to_value(&v).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(rows))
}

pub fn read_dynamic_skill_paths(store: &dyn StoreBackend) -> Result<DynamicSkillPaths, String> {
    let mut out = DynamicSkillPaths::default();
    for sp in store.try_table_query::<SkillPath>(TableQuery::new())? {
        if sp.enabled && !sp.removed {
            out.paths.push(sp.path);
        } else {
            out.disabled_paths.push(sp.path);
        }
    }
    Ok(out)
}

pub fn seed_skill_paths_from_config(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    ensure_skill_tables_only(store)?;
    let cfg_paths = configured_skill_paths(cfg_path)?;
    if cfg_paths.is_empty() {
        return Ok(());
    }
    let existing: BTreeMap<String, VersionedRow<SkillPath>> = store
        .table_query_versioned::<SkillPath>(TableQuery::new())?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let isolated = crate::isolation::is_skills_isolated(false);
    for p in cfg_paths {
        if isolated && crate::isolation::is_host_global_config_path(&p) {
            continue;
        }
        let p_str = p.display().to_string();
        if existing.contains_key(&p_str) {
            continue;
        }
        let discovered = load_skills(&p);
        let rec = SkillPath {
            id: p_str.clone(),
            path: p_str,
            enabled: true,
            removed: false,
            source: "config".into(),
            skills_count: discovered.len() as i64,
            manifest_error: None,
        };
        store.table_put(caller, &rec, Some(0), false)?;
        upsert_discovered_skills(store, caller, &discovered)?;
    }
    Ok(())
}

pub fn add_skill_path(
    store: &dyn StoreBackend,
    caller: &Caller,
    path: &Path,
    skills: &[ParsedSkill],
    source: &str,
) -> Result<VersionedRow<SkillPath>, String> {
    ensure_skill_tables(store)?;
    let p_str = path.display().to_string();
    let existing = store.table_get_versioned::<SkillPath>(p_str.as_str())?;
    let (expected_ver, effective_source) = match existing.as_ref() {
        Some(cur) => (
            cur.version,
            if cur.source == "config" {
                "config"
            } else {
                source
            },
        ),
        None => (0, source),
    };
    let rec = SkillPath {
        id: p_str.clone(),
        path: p_str,
        enabled: true,
        removed: false,
        source: effective_source.into(),
        skills_count: skills.len() as i64,
        manifest_error: None,
    };
    let updated = store.table_put(caller, &rec, Some(expected_ver), false)?;
    upsert_discovered_skills(store, caller, skills)?;
    Ok(updated)
}

pub fn set_skill_path_enabled(
    store: &dyn StoreBackend,
    caller: &Caller,
    id: &str,
    enabled: Option<bool>,
) -> Result<Option<VersionedRow<SkillPath>>, String> {
    ensure_skill_tables(store)?;
    let Some(cur) = store.table_get_versioned::<SkillPath>(id)? else {
        return Ok(None);
    };
    if cur.removed {
        return Ok(None);
    }
    let next_enabled = enabled.unwrap_or(!cur.enabled);
    let mut next = cur.record.clone();
    next.enabled = next_enabled;
    let discovered = if next_enabled {
        load_skills(Path::new(&next.path))
    } else {
        Vec::new()
    };
    if next_enabled {
        next.skills_count = discovered.len() as i64;
    }
    let updated = store.table_put(caller, &next, Some(cur.version), false)?;
    if next_enabled {
        upsert_discovered_skills(store, caller, &discovered)?;
    } else {
        prune_skills_for_removed_path(store, caller, &next.path)?;
    }
    Ok(Some(updated))
}

pub fn remove_skill_path(store: &dyn StoreBackend, caller: &Caller, id: &str) -> Result<bool, String> {
    ensure_skill_tables(store)?;
    let Some(cur) = store.table_get_versioned::<SkillPath>(id)? else {
        return Ok(false);
    };
    if cur.removed {
        return Ok(false);
    }
    let path_str = cur.path.clone();
    if cur.source == "ui" {
        store.table_delete::<SkillPath>(caller, id, Some(cur.version), false)?;
    } else {
        let mut next = cur.record.clone();
        next.removed = true;
        next.enabled = false;
        store.table_put(caller, &next, Some(cur.version), false)?;
    }
    prune_skills_for_removed_path(store, caller, &path_str)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_plugin_skills_registers_and_prunes_on_disable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        impromptu_store::seed_store_owner_path(tmp.path().join("store.db"), "human:owner").unwrap();
        let store = impromptu_store::open_store_path(tmp.path().join("store.db")).expect("open");
        let caller = impromptu_core::state::human_caller();

        let user_dir = tmp.path().join("user_skills/user-sk");
        let plug_dir = tmp.path().join("plug_a_skills/plug-a-sk");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&plug_dir).unwrap();
        std::fs::write(
            user_dir.join("SKILL.md"),
            "---\nname: user-sk\ndescription: User skill\n---\nUser body\n",
        )
        .unwrap();
        std::fs::write(
            plug_dir.join("SKILL.md"),
            "---\nname: plug-a-sk\ndescription: Plugin A skill\n---\nPlugin body\n",
        )
        .unwrap();

        let user_root = user_dir.parent().unwrap();
        let user_loaded = load_skills(user_root);
        add_skill_path(&store, &caller, user_root, &user_loaded, "ui").unwrap();

        let bundles = vec![PluginSkillBundle {
            plugin_name: "plug_a".into(),
            skill_paths: vec![plug_dir.join("SKILL.md")],
            inline_skills: vec![ParsedSkill {
                name: "plug-a-inline".into(),
                description: "Inline plugin skill".into(),
                body: Some("Inline body".into()),
                ..Default::default()
            }],
        }];
        sync_plugin_skills(&store, &caller, &bundles).unwrap();

        let paths = list_skill_paths(&store).unwrap();
        assert!(paths.iter().any(|p| p.source == "ui"));
        assert!(paths.iter().any(|p| p.source == "plugin:plug_a"));
        let names: Vec<String> = store
            .table_list::<Skill>()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"user-sk".to_string()));
        assert!(names.contains(&"plug-a-sk".to_string()));
        assert!(names.contains(&"plug-a-inline".to_string()));

        // Disabling plug_a (empty active bundles) prunes plugin paths & skills, preserving user skills.
        sync_plugin_skills(&store, &caller, &[]).unwrap();
        let paths_after = list_skill_paths(&store).unwrap();
        assert!(paths_after.iter().any(|p| p.source == "ui"));
        assert!(!paths_after.iter().any(|p| p.source == "plugin:plug_a"));
        let names_after: Vec<String> = store
            .table_list::<Skill>()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names_after.contains(&"user-sk".to_string()));
        assert!(!names_after.contains(&"plug-a-sk".to_string()));
        assert!(!names_after.contains(&"plug-a-inline".to_string()));
    }
}
