//! Skill usage, content, and per-agent skill override HTTP endpoints for `store-ui`.

use impromptu_turn::ContextTurnExt;
use crate::api::run_json_for_store;
use crate::multistore::{extract_and_strip_store_id, resolve_target_store};
use crate::server::{parse_req_json, req_str, ApiErr, AppState};
use crate::trace_rpc::rpc_since_seq;
use crate::MAX_SKILL_CONTENT_BYTES;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_core::Context;
use impromptu_skills::{
    add_skill_path, agent_skill_pk, ensure_skill_tables, is_file_skill_source,
    list_agent_skills_versioned, list_skill_paths_json, parse_skill_markdown, remove_skill_path,
    reset_agent_skill_overrides, seed_skill_paths_from_config, set_agent_skill_override,
    set_agent_skill_selection, set_skill_path_enabled, store::Skill,
    validate_and_discover_skill_path, AgentSkill, BundledSkills, SkillSelection,
};
use impromptu_store::{human_caller, validate_identifier, Store};
use impromptu_swarm::{actor_get, strip_agent_prefix, Actor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;

const BUNDLED_UI_SKILL_SOURCE_PREFIX: &str = "bundled:ui/skills/";

struct BundledUiSkill {
    path: &'static str,
    source: &'static str,
    markdown: &'static str,
}

const BUNDLED_UI_SKILLS: &[BundledUiSkill] = &[
    BundledUiSkill {
        path: "ui/skills/create-layout/SKILL.md",
        source: "bundled:ui/skills/create-layout/SKILL.md",
        markdown: include_str!("../skills/create-layout/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/ui-widgets/SKILL.md",
        source: "bundled:ui/skills/ui-widgets/SKILL.md",
        markdown: include_str!("../skills/ui-widgets/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/ui-interactions/SKILL.md",
        source: "bundled:ui/skills/ui-interactions/SKILL.md",
        markdown: include_str!("../skills/ui-interactions/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/web-ui-design/SKILL.md",
        source: "bundled:ui/skills/web-ui-design/SKILL.md",
        markdown: include_str!("../skills/web-ui-design/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/ui-craft/SKILL.md",
        source: "bundled:ui/skills/ui-craft/SKILL.md",
        markdown: include_str!("../skills/ui-craft/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/ui-animations/SKILL.md",
        source: "bundled:ui/skills/ui-animations/SKILL.md",
        markdown: include_str!("../skills/ui-animations/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/ui-construct/SKILL.md",
        source: "bundled:ui/skills/ui-construct/SKILL.md",
        markdown: include_str!("../skills/ui-construct/SKILL.md"),
    },
    BundledUiSkill {
        path: "ui/skills/views/SKILL.md",
        source: "bundled:ui/skills/views/SKILL.md",
        markdown: include_str!("../skills/views/SKILL.md"),
    },
];

pub(crate) fn register_bundled_ui_skills(ctx: &mut Context) {
    let mut ex = ctx
        .plugin_state_get(BundledSkills::KEY)
        .as_ref()
        .and_then(|v| serde_json::from_value::<BundledSkills>(v.clone()).ok())
        .unwrap_or_default();
    for entry in BUNDLED_UI_SKILLS {
        if let Ok(mut skill) = parse_skill_markdown(entry.path, entry.markdown) {
            if !ex.skills.iter().any(|s| s.name == skill.name) {
                // Bundled markdown is compiled in via `include_str!` and may not
                // exist on disk at runtime; clear `path` so `skills` injects the
                // embedded body inline instead of hinting `read_file`.
                skill.path = std::path::PathBuf::new();
                skill.body = Some(entry.markdown.to_string());
                ex.skills.push(skill);
            }
        }
    }
    if let Ok(val) = serde_json::to_value(&ex) {
        ctx.plugin_state_insert(BundledSkills::KEY.to_string(), val);
    }
}

pub(crate) fn seed_bundled_ui_skills(store: &Store) -> Result<(), String> {
    let mut desired_skills = Vec::with_capacity(BUNDLED_UI_SKILLS.len());
    for entry in BUNDLED_UI_SKILLS {
        let parsed = parse_skill_markdown(entry.path, entry.markdown)?;
        desired_skills.push(Skill {
            name: parsed.name.clone(),
            description: parsed.description.clone(),
            source: entry.source.to_string(),
            path: entry.path.to_string(),
            content: Some(entry.markdown.to_string()),
            model_invocable: parsed.is_model_invocable(),
            user_invocable: parsed.is_user_invocable(),
        });
    }
    let caller = impromptu_store::human_caller();
    let existing_rows: std::collections::BTreeMap<String, impromptu_store::VersionedRow<Skill>> =
        store
            .table_query_versioned::<Skill>(impromptu_store::TableQuery::new())?
            .into_iter()
            .map(|r| (r.record.name.clone(), r))
            .collect();
    let mut ops = Vec::new();
    for (name, cur) in &existing_rows {
        if cur.record.source.starts_with(BUNDLED_UI_SKILL_SOURCE_PREFIX)
            && !desired_skills.iter().any(|d| d.name == *name)
        {
            ops.push(impromptu_store::CommitOp::table_delete::<Skill>(
                &caller.principal,
                name.as_str(),
                true,
            ));
        }
    }
    for desired in &desired_skills {
        if let Some(cur) = existing_rows.get(desired.name.as_str()) {
            if !cur.record.source.starts_with(BUNDLED_UI_SKILL_SOURCE_PREFIX) {
                eprintln!(
                    "[ui] skipping bundled skill '{}' because custom skill exists from '{}'",
                    desired.name, cur.record.source
                );
                continue;
            }
            if cur.record.description == desired.description
                && cur.record.source == desired.source
                && cur.record.path == desired.path
                && cur.record.content == desired.content
                && cur.record.model_invocable == desired.model_invocable
                && cur.record.user_invocable == desired.user_invocable
            {
                continue;
            }
        }
        ops.push(impromptu_store::CommitOp::table_put(&caller.principal, desired, true)?);
    }
    if !ops.is_empty() {
        store.commit_as(&caller, &[], &ops).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn require_agent(store: &Store, raw_id: &str) -> Result<(String, Actor), ApiErr> {
    let id = validate_identifier("principal", strip_agent_prefix(raw_id))?;
    let row = actor_get(store, id.as_str())?
        .ok_or_else(|| ApiErr::not_found(format!("agent '{id}' not found")))?;
    Ok((id, row))
}

fn json_rows<T: Serialize>(rows: Vec<T>) -> Result<Vec<Value>, ApiErr> {
    rows.into_iter()
        .map(|r| serde_json::to_value(r).map_err(|e| ApiErr::bad(e.to_string())))
        .collect()
}

fn map_skill_err(e: String) -> ApiErr {
    if e.contains("CAS conflict") {
        ApiErr(StatusCode::CONFLICT, e)
    } else if e.starts_with("invalid ") || e.contains("must not be empty") {
        ApiErr::bad(e)
    } else {
        ApiErr::from(e)
    }
}

pub(crate) async fn handle_get_skill_content(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let agent_id = req_str("agent", q.get("agent").map(String::as_str).unwrap_or(""))?;
    let name = req_str("name", q.get("name").map(String::as_str).unwrap_or(""))?;
    let sid = q.get("store_id").cloned();
    let target_pre = resolve_target_store(&s, sid.as_deref())?;
    let tail_entries =
        rpc_since_seq(&s.plugin_host, &target_pre.store_path, 0, Some(&agent_id), 200, true)
            .await
            .unwrap_or_default();
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let store = &target.store;
        ensure_skill_tables(store)?;
        let (_aid, _) = require_agent(store, &agent_id)?;
        let sk = store.table_get::<Skill>(name.clone())?;
        let ask = store.table_get::<AgentSkill>(agent_skill_pk(&agent_id, &name))?;
        let (
            source,
            file_path,
            description,
            enabled,
            model_invocable,
            user_invocable,
            stored_content,
        ) = if let Some(sk) = sk {
            let fp = if !sk.path.is_empty() { sk.path } else { sk.source.clone() };
            (
                sk.source,
                fp,
                sk.description,
                ask.as_ref().is_none_or(|a| a.enabled),
                sk.model_invocable,
                sk.user_invocable,
                sk.content,
            )
        } else {
            let find = |sv: &Value| {
                sv["available"].as_array()?.iter().find(|e| e["name"] == name).cloned()
            };
            let entry = tail_entries
                .iter()
                .rev()
                .find_map(|e| {
                    find(&e.payload["plugin_state"]["skills"])
                        .or_else(|| find(&e.payload["skills"]))
                })
                .ok_or_else(|| ApiErr::not_found(format!("skill '{name}' not found")))?;
            let src = entry["source"].as_str().unwrap_or("").trim().to_string();
            let fp = entry["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&src)
                .to_string();
            (
                src,
                fp,
                entry["description"].as_str().unwrap_or("").to_string(),
                entry["enabled"].as_bool().unwrap_or(false),
                entry["model_invocable"].as_bool().unwrap_or(true),
                entry["user_invocable"].as_bool().unwrap_or(false),
                None,
            )
        };
        if !is_file_skill_source(&file_path) && stored_content.is_none() {
            return Err(ApiErr::bad(format!("non-file skill source: {source}")));
        }
        let (content, truncated) = read_bounded_skill_file(&file_path, stored_content)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true, "agent": agent_id, "name": name, "source": source,
                "description": description,
                "enabled": enabled,
                "model_invocable": model_invocable,
                "user_invocable": user_invocable,
                "content": content, "truncated": truncated,
            }),
        ))
    })
    .await
}

fn read_bounded_skill_file(
    file_path: &str,
    stored_content: Option<String>,
) -> Result<(String, bool), ApiErr> {
    match std::fs::File::open(file_path) {
        Ok(f) => {
            if !f.metadata().map_err(|e| format!("stat {file_path}: {e}"))?.is_file() {
                return Err(ApiErr::bad(format!("not a file: {file_path}")));
            }
            let mut buf = Vec::with_capacity(MAX_SKILL_CONTENT_BYTES.min(64 * 1024));
            let n = f
                .take(MAX_SKILL_CONTENT_BYTES as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("read {file_path}: {e}"))?;
            let raw = String::from_utf8_lossy(&buf);
            let mut end = raw.len().min(MAX_SKILL_CONTENT_BYTES);
            while !raw.is_char_boundary(end) {
                end -= 1;
            }
            Ok((raw[..end].to_string(), n > MAX_SKILL_CONTENT_BYTES || end < raw.len()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match stored_content {
            Some(c) => Ok((c, false)),
            None => Err(ApiErr(StatusCode::NOT_FOUND, format!("open {file_path}: {e}"))),
        },
        Err(e) => {
            let st = if e.kind() == std::io::ErrorKind::PermissionDenied {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            Err(ApiErr(st, format!("open {file_path}: {e}")))
        }
    }
}

pub(crate) async fn handle_post_agent_skills(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let mut req: Value = parse_req_json(&body, "agent skills")?;
    let sid = extract_and_strip_store_id(&q, &mut req)?;
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        let store = &target.store;
        crate::api::require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let (agent_id, agent_row) = require_agent(store, &raw_id)?;
        if let Some(skill) = req.get("skill").and_then(Value::as_str) {
            let ov = match req.get("override_state") {
                None | Some(Value::Null) => None,
                Some(Value::String(v)) => Some(v.as_str()),
                Some(_) => return Err(ApiErr::bad("override_state must be a string or null")),
            };
            let exp = req.get("expected_version").and_then(Value::as_u64);
            let row = set_agent_skill_override(store, &caller, &agent_id, skill, ov, exp)
                .map_err(map_skill_err)?;
            let rows = list_agent_skills_versioned(store, &agent_id)?;
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "agent": agent_id,
                    "skill": serde_json::to_value(&row).map_err(|e| ApiErr::bad(e.to_string()))?,
                    "agent_skills": json_rows(rows)?,
                }),
            ));
        }
        let sel: SkillSelection = serde_json::from_value(req)
            .map_err(|e| ApiErr::bad(format!("invalid selection JSON: {e}")))?;
        let role = agent_row.primary_role();
        let rows = set_agent_skill_selection(store, &caller, &agent_id, role.as_deref(), &sel)
            .map_err(map_skill_err)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "agent": agent_id,
                "agent_skills": json_rows(rows)?,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_delete_agent_skills(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let sid = q.get("store_id").cloned();
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        let store = &target.store;
        crate::api::require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let (agent_id, _) = require_agent(store, &raw_id)?;
        let rows = reset_agent_skill_overrides(store, &caller, &agent_id)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "agent": agent_id,
                "agent_skills": json_rows(rows)?,
            }),
        ))
    })
    .await
}

#[derive(Deserialize)]
struct SkillPathAddReq {
    #[serde(default)]
    path: String,
    #[serde(default)]
    store_id: Option<String>,
    #[serde(default)]
    store: Option<String>,
}

#[derive(Deserialize, Default)]
struct SkillPathToggleReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    store_id: Option<String>,
    #[serde(default)]
    store: Option<String>,
}

#[derive(Deserialize, Default)]
struct SkillPathDeleteReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    store_id: Option<String>,
    #[serde(default)]
    store: Option<String>,
}

pub(crate) async fn handle_get_skill_paths(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = crate::multistore::extract_store_id_param(&q, None)?;
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        seed_skill_paths_from_config(&target.store, &human_caller(), cfg.config_path.as_deref())?;
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &target.store,
            cfg.config_path.as_deref(),
            &cfg.plugin_roots,
            &cfg.builtin_plugin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/skills/paths): {e}");
        }
        let paths = list_skill_paths_json(&target.store)?;
        Ok((StatusCode::OK, json!({ "ok": true, "skill_paths": paths })))
    })
    .await
}

pub(crate) async fn handle_post_skill_paths(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let req: SkillPathAddReq = parse_req_json(&body, "add skill path")?;
    let raw_path = req_str("path", &req.path)?;
    let sid = req
        .store_id
        .clone()
        .or(req.store.clone())
        .or(crate::multistore::extract_store_id_param(&q, None)?);
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        crate::api::require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let (canon, skills) =
            validate_and_discover_skill_path(&raw_path, cfg.config_path.as_deref())
                .map_err(ApiErr::bad)?;
        let row = add_skill_path(&target.store, &caller, &canon, &skills, "ui")?;
        Ok((StatusCode::OK, json!({ "ok": true, "skill_path": row })))
    })
    .await
}

pub(crate) async fn handle_post_skill_path_toggle(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let req: SkillPathToggleReq = parse_req_json(&body, "toggle skill path")?;
    let target_id = if !req.id.trim().is_empty() {
        req.id.trim().to_string()
    } else {
        req_str("id", &req.path)?
    };
    let sid = req
        .store_id
        .clone()
        .or(req.store.clone())
        .or(crate::multistore::extract_store_id_param(&q, None)?);
    let enabled = req.enabled;
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        crate::api::require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        let row = set_skill_path_enabled(&target.store, &caller, &target_id, enabled)?
            .ok_or_else(|| ApiErr::not_found(format!("skill path '{target_id}' not found")))?;
        Ok((StatusCode::OK, json!({ "ok": true, "skill_path": row })))
    })
    .await
}

pub(crate) async fn handle_delete_skill_path(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = crate::auth::resolve_http_caller(&headers)?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let req: SkillPathDeleteReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        SkillPathDeleteReq::default()
    } else {
        parse_req_json(&body, "delete skill path")?
    };
    let target_id = q
        .get("id")
        .or_else(|| q.get("path"))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let s = if !req.id.trim().is_empty() { req.id.trim() } else { req.path.trim() };
            (!s.is_empty()).then(|| s.to_string())
        })
        .ok_or_else(|| ApiErr::bad("missing skill path id"))?;
    let sid = req
        .store_id
        .clone()
        .or(req.store.clone())
        .or(crate::multistore::extract_store_id_param(&q, None)?);
    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        crate::api::require_ui_roster_admin(cfg, &target.store, untrusted, &caller)?;
        if !remove_skill_path(&target.store, &caller, &target_id)? {
            return Err(ApiErr::not_found(format!("skill path '{target_id}' not found")));
        }
        Ok((StatusCode::OK, json!({ "ok": true, "removed": target_id })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_ui_skills_register_and_seed_idempotently() {
        let mut ctx = Context::default();
        register_bundled_ui_skills(&mut ctx);
        // Calling registration twice must not duplicate skills.
        register_bundled_ui_skills(&mut ctx);

        let bundled: BundledSkills = serde_json::from_value(
            ctx.turn_state()
                .plugin_state
                .get(BundledSkills::KEY)
                .cloned()
                .expect("BundledSkills registered"),
        )
        .expect("valid BundledSkills");
        assert_eq!(bundled.skills.len(), BUNDLED_UI_SKILLS.len());
        for expected in [
            "create-layout",
            "ui-widgets",
            "ui-interactions",
            "web-ui-design",
            "ui-craft",
            "ui-animations",
            "ui-construct",
            "views",
        ] {
            assert!(
                bundled.skills.iter().any(|s| s.name == expected),
                "missing bundled skill {expected}"
            );
        }
        let mut seen_tags = std::collections::HashSet::new();
        for sk in &bundled.skills {
            let name = &sk.name;
            assert!(
                !sk.description.trim().is_empty(),
                "bundled skill '{name}' missing description"
            );
            assert!(
                sk.path.as_os_str().is_empty() || (sk.path.is_absolute() && sk.path.exists()),
                "bundled skill '{name}' has non-existent path '{}'",
                sk.path.display()
            );
            // Matches ui/tests/workspace_3win_test.rs and verifiers/doctor.sh #11i
            // (full raw UTF-8 bytes including YAML frontmatter).
            let body = sk.body.as_deref().unwrap_or("");
            assert!(
                !body.is_empty() && body.len() < 12_000,
                "bundled skill '{name}' body must be non-empty and < 12,000 UTF-8 bytes (got {})",
                body.len()
            );
            for tag in &sk.tags {
                assert!(
                    seen_tags.insert(tag.clone()),
                    "MECE tag collision on '{tag}' in bundled skill '{name}'"
                );
            }
        }

        let store = impromptu_store::in_memory_store();
        ensure_skill_tables(&store).unwrap();
        seed_bundled_ui_skills(&store).unwrap();

        let versions_before: Vec<(&str, u64)> = [
            "create-layout",
            "ui-widgets",
            "ui-interactions",
            "web-ui-design",
            "ui-craft",
            "ui-animations",
            "ui-construct",
            "views",
        ]
                .into_iter()
                .map(|name| {
                    (name, store.table_get_versioned::<Skill>(name).unwrap().unwrap().version)
                })
                .collect();
        seed_bundled_ui_skills(&store).unwrap();
        for (name, v_before) in versions_before {
            let v_after = store.table_get_versioned::<Skill>(name).unwrap().unwrap().version;
            assert_eq!(v_before, v_after, "skill {name} version changed on idempotent re-seed");
        }

        // Same-named custom skill (non-bundled source) must not be overwritten.
        let collision_store = impromptu_store::in_memory_store();
        ensure_skill_tables(&collision_store).unwrap();
        let user = impromptu_store::Caller::new("user");
        collision_store
            .table_put(
                &user,
                &Skill {
                    name: "ui-craft".into(),
                    description: "user override".into(),
                    source: "/tmp/custom/ui-craft/SKILL.md".into(),
                    path: "/tmp/custom/ui-craft/SKILL.md".into(),
                    content: Some("custom body".into()),
                    model_invocable: true,
                    user_invocable: false,
                },
                None,
                true,
            )
            .unwrap();
        seed_bundled_ui_skills(&collision_store).unwrap();
        let preserved = collision_store.table_get::<Skill>("ui-craft").unwrap().unwrap();
        assert_eq!(preserved.source, "/tmp/custom/ui-craft/SKILL.md");
        assert_eq!(preserved.description, "user override");
        assert_eq!(preserved.content.as_deref(), Some("custom body"));
        assert!(collision_store.table_get::<Skill>("web-ui-design").unwrap().is_some());
    }
}
