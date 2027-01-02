//! One-shot migration of legacy `skills:*` nodes and per-agent skill blobs into Store ORM tables.

use crate::store::{
    agent_skill_pk, ensure_skill_tables_only, is_file_skill_source, read_bounded_skill_content,
    AgentSkill, Skill,
};
use crate::{SkillSelection, SkillsState};
use impromptu_core::state::{
    compute_commit_request_hash, inspect_sovereign_roster,
    redact_uri_passwords_in_text, Caller, CommitError, CommitOp, Node, NodeQuery, StoreBackend,
    StoreBackendExt, STORE_PRINCIPAL,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

const LEGACY_SKILLS_NODE_PREFIX: &str = "skills:";
const LEGACY_SKILLS_NODE_TAG: &str = "skills";
const STORE_CALLER_PROBE_OP_ID: &str = "skills.legacy_migration.probe";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySkillSelectionBody {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    enabled: Option<Vec<String>>,
    #[serde(default)]
    disabled: Vec<String>,
}

struct LegacySkillsNode {
    id: String,
    agent: String,
    selection: SkillSelection,
}

/// Parses a genuine legacy `skills:<agent>` selection node written before the `agent_skills` ORM
/// table existed. Rejects non-`skills:*` nodes (including entity or user nodes carrying the bare
/// `"skills"` topic tag), nodes carrying any tag other than `"skills"`, and bodies outside the
/// legacy `{agent?, enabled?, disabled?}` schema (requiring `enabled` or `disabled` to be present).
fn parse_legacy_skills_node(node: Node) -> Option<LegacySkillsNode> {
    if node.deleted {
        return None;
    }
    let id_agent = node
        .id
        .strip_prefix(LEGACY_SKILLS_NODE_PREFIX)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if !node.tags.iter().all(|t| t == LEGACY_SKILLS_NODE_TAG) {
        return None;
    }
    let obj = node.body.as_object()?;
    if !obj.contains_key("enabled") && !obj.contains_key("disabled") {
        return None;
    }
    let parsed: LegacySkillSelectionBody = serde_json::from_value(node.body).ok()?;
    let agent = parsed
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id_agent)
        .to_string();
    Some(LegacySkillsNode {
        id: node.id,
        agent,
        selection: SkillSelection {
            enabled: parsed.enabled,
            disabled: parsed.disabled,
        },
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegacyAgentSkills {
    pub agent: String,
    pub state: SkillsState,
}

pub fn migrate_legacy_agent_skills<L, C>(
    store: &dyn StoreBackend,
    load_legacy: L,
    mut clear_legacy: C,
) -> Result<(), String>
where
    L: FnOnce(&dyn StoreBackend) -> Result<Vec<LegacyAgentSkills>, String>,
    C: FnMut(&dyn StoreBackend, &str) -> Result<(), String>,
{
    ensure_skill_tables_only(store)?;
    let legacy_rows = load_legacy(store)?;
    migrate_legacy_skills_state(store, &legacy_rows, |agent| clear_legacy(store, agent))
}

fn collect_legacy_agent_entries(
    legacy_agent_rows: &[LegacyAgentSkills],
    existing_skills: &BTreeMap<String, Skill>,
    existing_agent_skills: &BTreeMap<String, AgentSkill>,
    skill_inserts: &mut BTreeMap<String, Skill>,
    agent_skill_upserts: &mut BTreeMap<String, AgentSkill>,
) -> Vec<String> {
    let mut migrated_agents = Vec::with_capacity(legacy_agent_rows.len());
    for entry in legacy_agent_rows {
        let ag_id = entry.agent.trim();
        if ag_id.is_empty() {
            continue;
        }
        migrated_agents.push(ag_id.to_string());
        for e in &entry.state.available {
            let path = e.path.clone().unwrap_or_else(|| {
                if is_file_skill_source(&e.source) {
                    e.source.clone()
                } else {
                    String::new()
                }
            });
            if !existing_skills.contains_key(&e.name) && !skill_inserts.contains_key(&e.name) {
                skill_inserts.insert(
                    e.name.clone(),
                    Skill {
                        name: e.name.clone(),
                        description: e.description.clone(),
                        source: e.source.clone(),
                        content: read_bounded_skill_content(&path),
                        path,
                        model_invocable: e.model_invocable,
                        user_invocable: e.user_invocable,
                    },
                );
            }
            let pk = agent_skill_pk(ag_id, &e.name);
            if !existing_agent_skills.contains_key(&pk) && !agent_skill_upserts.contains_key(&pk) {
                agent_skill_upserts.insert(
                    pk.clone(),
                    AgentSkill {
                        id: pk,
                        agent: ag_id.to_string(),
                        skill: e.name.clone(),
                        enabled: e.enabled,
                        override_state: None,
                    },
                );
            }
        }
    }
    migrated_agents
}

fn collect_legacy_node_ops(
    legacy_nodes: Vec<LegacySkillsNode>,
    existing_agent_skills: &BTreeMap<String, AgentSkill>,
    agent_skill_upserts: &mut BTreeMap<String, AgentSkill>,
    ops: &mut Vec<CommitOp>,
    actor: &str,
) {
    for node in legacy_nodes {
        let aid = node.agent;
        let sel = node.selection;
        let mut known: BTreeSet<String> = existing_agent_skills
            .values()
            .chain(agent_skill_upserts.values())
            .filter(|r| r.agent == aid)
            .map(|r| r.skill.clone())
            .collect();
        if let Some(ref en) = sel.enabled {
            known.extend(en.iter().cloned());
        }
        known.extend(sel.disabled.iter().cloned());
        for skill in known {
            let ov = if sel.disabled.iter().any(|d| d == &skill) {
                Some("disabled".to_string())
            } else if sel
                .enabled
                .as_ref()
                .is_some_and(|en| en.iter().any(|e| e == &skill))
            {
                Some("enabled".to_string())
            } else if sel.enabled.is_some() {
                Some("disabled".to_string())
            } else {
                None
            };
            if let Some(ov_s) = ov {
                let pk = agent_skill_pk(&aid, &skill);
                let cur = agent_skill_upserts
                    .get(&pk)
                    .or_else(|| existing_agent_skills.get(&pk))
                    .cloned();
                let next = match cur {
                    Some(mut r) => {
                        if r.override_state.is_none() {
                            r.override_state = Some(ov_s);
                        }
                        r
                    }
                    None => AgentSkill {
                        id: pk.clone(),
                        agent: aid.clone(),
                        skill,
                        enabled: ov_s != "disabled",
                        override_state: Some(ov_s),
                    },
                };
                agent_skill_upserts.insert(pk, next);
            }
        }
        ops.push(CommitOp::DeleteNode {
            id: node.id,
            actor: actor.into(),
        });
    }
}

pub(crate) fn migrate_legacy_skills_state(
    store: &dyn StoreBackend,
    legacy_agent_rows: &[LegacyAgentSkills],
    mut clear_agent: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let legacy_nodes: Vec<LegacySkillsNode> = store
        .node_query(NodeQuery {
            limit: Some(500),
            ..Default::default()
        })?
        .into_iter()
        .filter_map(parse_legacy_skills_node)
        .collect();
    if legacy_nodes.is_empty() && legacy_agent_rows.is_empty() {
        return Ok(());
    }

    let roster = inspect_sovereign_roster(store).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let (migrator, actor_owned): (Caller, String) = if let Some(sole) = roster.sole_active_owner() {
        (Caller::from_external(sole)?, sole.to_string())
    } else {
        if store.is_remote_rpc() {
            return Ok(());
        }
        let store_caller = Caller::store();
        // Principal-bound scoped backends delegate `is_remote_rpc()` to their inner backend and
        // enforce caller authorization on caller-scoped ops (not on un-deduped `commit`).
        let req_hash = compute_commit_request_hash(&[], &[], None);
        match store.lookup_commit_dedupe(
            &store_caller.principal,
            STORE_CALLER_PROBE_OP_ID,
            &req_hash,
        ) {
            Ok(_) => (store_caller, STORE_PRINCIPAL.to_string()),
            Err(CommitError::PermissionDenied(_)) => return Ok(()),
            Err(e) => return Err(redact_uri_passwords_in_text(&e.to_string())),
        }
    };
    let actor = actor_owned.as_str();

    let existing_skills: BTreeMap<String, Skill> = store
        .table_list::<Skill>()?
        .into_iter()
        .map(|s| (s.name.clone(), s))
        .collect();
    let existing_agent_skills: BTreeMap<String, AgentSkill> = store
        .table_list::<AgentSkill>()?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();

    let mut skill_inserts: BTreeMap<String, Skill> = BTreeMap::new();
    let mut agent_skill_upserts: BTreeMap<String, AgentSkill> = BTreeMap::new();
    let mut ops = Vec::new();

    let migrated_agents = collect_legacy_agent_entries(
        legacy_agent_rows,
        &existing_skills,
        &existing_agent_skills,
        &mut skill_inserts,
        &mut agent_skill_upserts,
    );
    collect_legacy_node_ops(
        legacy_nodes,
        &existing_agent_skills,
        &mut agent_skill_upserts,
        &mut ops,
        actor,
    );

    for rec in skill_inserts.values() {
        ops.push(CommitOp::table_put(actor, rec, true)?);
    }
    for rec in agent_skill_upserts.values() {
        ops.push(CommitOp::table_put(actor, rec, true)?);
    }
    if !ops.is_empty() {
        store.commit_as(&migrator, &[], &ops)?;
    }
    for ag_id in migrated_agents {
        clear_agent(&ag_id)?;
    }
    Ok(())
}
