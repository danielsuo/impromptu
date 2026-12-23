//! Typed Agents CRUD (`/api/agents`, `/api/agents/{id}`) and generic plugin-registered model
//! catalog aggregation (`/api/models/catalog`).
//!
//! Any enabled plugin may contribute selectable models via:
//! 1. `[[objects]]` with `kind = "model"` (backed by a Store `table`, Store `tags`, or a static
//!    descriptor, including runtime `ObjectDescriptor`s published during OOP handshake), or
//! 2. `[[models]]` (`ModelDecl.models`) when `Capability::Models` is allowed.
//!
//! The built-in `models` plugin contributes its active `models` Store table (with TTL and effective
//! health resolution) whenever `models` is enabled, including in standalone embedded binaries.

use crate::api::{pick_live_supervisor_principal, require_ui_roster_admin, run_json_for_store};
use crate::api_settings::resolve_settings_paths;
use crate::api_skills::require_agent;
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{
    extract_and_strip_store_id, extract_store_id_param, resolve_target_store, MountedStore,
};
use crate::server::{blocking, build_json_etag_response, parse_req_json, ApiErr, AppState};
use crate::{resolve_ui_preferred_default_model, ServerConfig};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use impromptu_core::plugin::{
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
    is_valid_plugin_ident, Capability, ObjectDescriptor, PluginSpec,
};
use impromptu_models::{
    extract_context_tiers, extract_effective_bucket_keys, list_active_models,
    model_option_from_json, model_row_to_registered_option, pick_default_model,
    status_means_unavailable, validate_model_id_syntax, RegisteredModelOption, MODEL_OBJECT_KIND,
};
use impromptu_services::plugin_bridge::{
    ensure_plugin_registry_tables, exec_store_table_rpc, PluginRecord, RowFormat,
};
use impromptu_store::rpc::METHOD_STORE_TABLE_QUERY;
use impromptu_store::{
    epoch_now_ms as now_epoch_ms, opt_trimmed, Caller, NodeQuery, Store, TableQuery,
};
use impromptu_swarm::role_pool::normalize_pool_role;
use impromptu_swarm::{
    actor_create_agent, actor_delete_with_report, actor_to_ui_json, actor_update_config,
    agent_list, collect_registered_agent_types, default_ui_order_for_type,
    delete_role_pool_in_store, is_role_pool_suppressed, read_role_pools_snapshot,
    role_pool_resume_warning, role_pools_snapshot_json, set_role_pool_model, set_role_pool_stopped,
    strip_actor_prefix, Actor, AgentCreateSpec, AgentCrudError, AgentTypeId, AgentUpdatePatch,
    RegisteredAgentType, RolePoolConfigError, RolePoolStopReq, RolePoolsSnapshot,
    SupervisorConfig, DEFAULT_AGENT_TYPE_UI_ORDER, TAG_ACTOR, TAG_AGENT, TAG_OFFLINE,
    TAG_PREFIX_ROLE,
};
use impromptu_turn::plugin::ExecPlugins;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path as FsPath;

const MAX_PLUGIN_MODEL_ROWS: usize = 1000;

/// Aggregated, deterministically deduplicated model catalog across all enabled plugins.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct AggregatedModelCatalog {
    pub models: Vec<RegisteredModelOption>,
    pub default_model: Option<String>,
    pub source_plugins: Vec<String>,
    #[serde(skip)]
    pub all_models: Vec<RegisteredModelOption>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAgentReq {
    id: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "default_true")]
    keep_alive: bool,
    #[serde(default)]
    spawn: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateAgentReq {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    keep_alive: Option<bool>,
    #[serde(default)]
    expected_version: Option<u64>,
}

fn map_crud_err(err: AgentCrudError) -> ApiErr {
    match err {
        AgentCrudError::Invalid(m) => ApiErr::bad(m),
        AgentCrudError::Conflict(m) => ApiErr(StatusCode::CONFLICT, m),
        AgentCrudError::NotFound(m) => ApiErr::not_found(m),
        AgentCrudError::Store(m) => ApiErr::from(m),
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    opt_trimmed(v.and_then(Value::as_str))
}

fn parse_bool_param(q: &HashMap<String, String>, key: &str) -> bool {
    q.get(key).is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn is_source_disabled(opt: &RegisteredModelOption, disabled: &BTreeSet<String>) -> bool {
    disabled.contains(&opt.source_plugin)
        || opt.provider.as_deref().is_some_and(|p| disabled.contains(p))
}

struct CatalogEntry {
    option: RegisteredModelOption,
    bare: bool,
}

fn merge_option(
    by_id: &mut BTreeMap<String, CatalogEntry>,
    mut candidate: RegisteredModelOption,
    bare: bool,
    disabled: &BTreeSet<String>,
) {
    // Drop `[[models]]` glob routing patterns (e.g. `prefix-*`) and syntactically invalid IDs so
    // only selectable concrete model IDs enter the catalog or `"default"`/`"auto"` resolution.
    let Ok(clean_id) = validate_model_id_syntax(&candidate.id) else {
        return;
    };
    if is_source_disabled(&candidate, disabled) {
        return;
    }
    candidate.id = clean_id;
    if !candidate.sources.contains(&candidate.source_plugin) {
        candidate.sources.push(candidate.source_plugin.clone());
    }
    candidate.sources.sort();
    candidate.sources.dedup();
    candidate
        .aliases
        .retain(|a| a != &candidate.id && validate_model_id_syntax(a).is_ok());
    candidate.aliases.sort();
    candidate.aliases.dedup();

    let Some(existing) = by_id.get_mut(&candidate.id) else {
        by_id.insert(candidate.id.clone(), CatalogEntry { option: candidate, bare });
        return;
    };
    let mut sources: BTreeSet<String> = existing.option.sources.iter().cloned().collect();
    sources.extend(candidate.sources.iter().cloned());
    let mut aliases: BTreeSet<String> = existing.option.aliases.iter().cloned().collect();
    aliases.extend(candidate.aliases.iter().cloned());

    // Available entries beat unavailable ones, then rich object/table entries beat bare
    // `[[models]]` strings; ties break lexicographically by `source_plugin`.
    let candidate_wins = (!candidate.available, bare, candidate.source_plugin.as_str())
        < (!existing.option.available, existing.bare, existing.option.source_plugin.as_str());
    let fallback = if candidate_wins {
        existing.bare = bare;
        std::mem::replace(&mut existing.option, candidate)
    } else {
        candidate
    };
    if existing.option.label == existing.option.id && fallback.label != fallback.id {
        existing.option.label = fallback.label;
    }
    if existing.option.provider.is_none() {
        existing.option.provider = fallback.provider;
    }
    if existing.option.tier.is_none() {
        existing.option.tier = fallback.tier;
    }
    if existing.option.status.is_none() && (!existing.option.available || fallback.available) {
        existing.option.status = fallback.status;
    }
    for bk in fallback.effective_bucket_keys {
        if !existing.option.effective_bucket_keys.contains(&bk) {
            existing.option.effective_bucket_keys.push(bk);
        }
    }
    if existing.option.context_tiers.is_empty() && !fallback.context_tiers.is_empty() {
        existing.option.context_tiers = fallback.context_tiers;
    }
    if existing.option.surface.is_none() {
        existing.option.surface = fallback.surface;
    }
    if existing.option.bucket_id.is_none() {
        existing.option.bucket_id = fallback.bucket_id;
    }
    if existing.option.max_tokens.is_none() {
        existing.option.max_tokens = fallback.max_tokens;
    }
    if existing.option.max_output_tokens.is_none() {
        existing.option.max_output_tokens = fallback.max_output_tokens;
    }
    if existing.option.cost_shorthand.is_none() {
        existing.option.cost_shorthand = fallback.cost_shorthand;
    }
    if existing.option.in_config.is_none() {
        existing.option.in_config = fallback.in_config;
    }
    if existing.option.source_links.is_empty() && !fallback.source_links.is_empty() {
        existing.option.source_links = fallback.source_links;
    }
    if !existing.option.available || fallback.available {
        if existing.option.no_limit.is_none() {
            existing.option.no_limit = fallback.no_limit;
        }
        if existing.option.cooldown_until.is_none() {
            existing.option.cooldown_until = fallback.cooldown_until;
        }
        if existing.option.last_error.is_none() {
            existing.option.last_error = fallback.last_error;
        }
    }
    existing.option.sources = sources.into_iter().collect();
    existing.option.aliases = aliases.into_iter().collect();
}

fn load_active_plugins_readonly(
    cfg: &ServerConfig,
    store: &Store,
) -> Result<(ExecPlugins, BTreeSet<String>), String> {
    let cfg_path = cfg.config_path.as_deref();
    ensure_plugin_registry_tables(store)?;
    let records = store.table_query_versioned::<PluginRecord>(TableQuery::new())?;
    let mut disabled = crate::plugins::disabled_plugin_names_from_records(&records, cfg_path)?;
    let known: BTreeSet<String> = records.iter().map(|r| r.name.clone()).collect();
    let mut specs: Vec<PluginSpec> =
        crate::plugins::build_exec_plugins_from_records(&records, cfg_path)?.specs().to_vec();

    // Include on-disk plugins not yet seeded into `plugins` without mutating the Store (so reads
    // and `POST /api/agents/{id}/model` never emit extraneous `head_seq` events).
    if !cfg.plugin_roots.is_empty() || !cfg.builtin_plugin_roots.is_empty() || cfg_path.is_some() {
        let report = if cfg.builtin_plugin_roots.is_empty() {
            discover_config_and_root_plugins_tolerant(cfg_path, &cfg.plugin_roots)
        } else {
            discover_config_root_and_builtin_plugins_tolerant(
                cfg_path,
                &cfg.plugin_roots,
                &cfg.builtin_plugin_roots,
            )
        };
        for (spec, cfg_enabled, _source) in report.plugins {
            if known.contains(&spec.name) {
                continue;
            }
            if !cfg_enabled {
                disabled.insert(spec.name);
                continue;
            }
            if !disabled.contains(&spec.name) && !specs.iter().any(|s| s.name == spec.name) {
                specs.push(spec);
            }
        }
    }
    specs.retain(|s| !disabled.contains(&s.name) && is_valid_plugin_ident(&s.name));
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((ExecPlugins::from_specs(specs), disabled))
}

fn project_object_row(
    desc: &ObjectDescriptor,
    obj: &Map<String, Value>,
    fallback_id: Option<&str>,
    now_ms: i64,
) -> Option<RegisteredModelOption> {
    if let (Some(ttl), Some(upd)) = (
        obj.get("ttl_ms").and_then(Value::as_i64),
        obj.get("updated_at").and_then(Value::as_i64),
    ) {
        if upd.saturating_add(ttl.max(0)) <= now_ms {
            return None;
        }
    }
    let mut normalized = obj.clone();
    if let Some(f) = desc.id_field.as_deref() {
        if let Some(v) = non_empty_str(obj.get(f)) {
            // Clear any pre-existing `slug` so it cannot shadow the descriptor's `id_field`.
            normalized.remove("slug");
            normalized.insert("id".into(), Value::String(v));
        }
    } else if !normalized.contains_key("id") && !normalized.contains_key("slug") {
        if let Some(fid) = fallback_id {
            normalized.insert("id".into(), Value::String(fid.to_string()));
        }
    }
    if let Some(f) = desc.title_field.as_deref() {
        if let Some(v) = non_empty_str(obj.get(f)) {
            normalized.insert("display_name".into(), Value::String(v));
        }
    }
    if let Some(f) = desc.subtitle_field.as_deref() {
        if let Some(v) = non_empty_str(obj.get(f)) {
            normalized.insert("provider".into(), Value::String(v));
        }
    }
    let mut opt = model_option_from_json(&Value::Object(normalized), &desc.plugin)?;
    // Pin provenance so external plugin rows/nodes cannot spoof another plugin's `source_plugin`.
    if desc.plugin != impromptu_models::PLUGIN_NAME {
        opt.source_plugin = desc.plugin.clone();
        opt.sources = vec![desc.plugin.clone()];
    }
    Some(opt)
}

fn collect_descriptor_models(
    store: &Store,
    cfg_path: Option<&FsPath>,
    spec: &PluginSpec,
    desc: &ObjectDescriptor,
    now_ms: i64,
) -> Vec<RegisteredModelOption> {
    if let Some(ref tbl) = desc.table {
        if cfg_path.is_some() && !spec.allowed.allows(Capability::Tables) {
            return Vec::new();
        }
        if spec.check_table_access(tbl, false).is_err() {
            return Vec::new();
        }
        let decl = spec.tables.iter().find(|t| t.name == *tbl);
        let access = spec.table_access.iter().find(|a| a.name == *tbl);
        let Ok(res) = exec_store_table_rpc(
            store,
            &spec.name,
            decl,
            access,
            METHOD_STORE_TABLE_QUERY,
            json!({ "table": tbl, "limit": MAX_PLUGIN_MODEL_ROWS }),
            RowFormat::Flat,
        ) else {
            return Vec::new();
        };
        let rows = res
            .as_array()
            .or_else(|| res.get("rows").and_then(Value::as_array))
            .into_iter()
            .flatten();
        return rows
            .take(MAX_PLUGIN_MODEL_ROWS)
            .filter_map(Value::as_object)
            .filter_map(|obj| project_object_row(desc, obj, None, now_ms))
            .collect();
    }
    if !desc.tags.is_empty() {
        let Ok(nodes) = store.node_query(NodeQuery {
            tags: desc.tags.clone(),
            limit: Some(MAX_PLUGIN_MODEL_ROWS),
            ..Default::default()
        }) else {
            return Vec::new();
        };
        return nodes
            .into_iter()
            .filter(|n| !n.deleted)
            .filter_map(|n| {
                let obj = n.body.as_object()?;
                project_object_row(desc, obj, Some(&n.id), now_ms)
            })
            .collect();
    }
    let payload = desc.payload.as_ref().and_then(Value::as_object);
    let id = payload
        .and_then(|p| non_empty_str(p.get("slug")).or_else(|| non_empty_str(p.get("id"))))
        .unwrap_or_else(|| desc.id.trim().to_string());
    if id.is_empty() {
        return Vec::new();
    }
    let label = payload
        .and_then(|p| non_empty_str(p.get("display_name")).or_else(|| non_empty_str(p.get("label"))))
        .or_else(|| opt_trimmed(Some(&desc.title)))
        .unwrap_or_else(|| id.clone());
    let provider = payload
        .and_then(|p| non_empty_str(p.get("provider")).or_else(|| non_empty_str(p.get("backend"))))
        .or_else(|| opt_trimmed(desc.subtitle.as_deref()));
    let tier = payload.and_then(|p| non_empty_str(p.get("tier")));
    let status = payload.and_then(|p| non_empty_str(p.get("status")));
    let explicit_avail = payload.and_then(|p| p.get("available")).and_then(Value::as_bool).unwrap_or(true);
    let available = explicit_avail && !status.as_deref().is_some_and(status_means_unavailable);
    let mut aliases = desc.aliases.clone();
    aliases.retain(|a| !a.trim().is_empty() && a.trim() != id);
    aliases.sort();
    aliases.dedup();
    let surface = payload.and_then(|p| non_empty_str(p.get("surface")));
    let bucket_id = payload.and_then(|p| non_empty_str(p.get("bucket_id")));
    let effective_bucket_keys = extract_effective_bucket_keys(
        payload,
        payload.and_then(|p| p.get("meta").and_then(Value::as_object)),
        provider.as_deref(),
        surface.as_deref(),
        bucket_id.as_deref(),
    );
    let max_tokens = payload.and_then(|p| p.get("max_tokens").and_then(Value::as_i64));
    let context_tiers = extract_context_tiers(
        payload,
        payload.and_then(|p| p.get("meta").and_then(Value::as_object)),
        max_tokens,
    );
    vec![RegisteredModelOption {
        id,
        label,
        source_plugin: desc.plugin.clone(),
        provider,
        tier,
        status,
        available,
        aliases,
        sources: vec![desc.plugin.clone()],
        effective_bucket_keys,
        context_tiers,
        surface,
        bucket_id,
        no_limit: None,
        cooldown_until: None,
        last_error: None,
        max_tokens,
        max_output_tokens: None,
        cost_shorthand: None,
        in_config: None,
        source_links: Vec::new(),
    }]
}

/// Collects the deduplicated catalog of models registered by all currently enabled plugins.
/// Strictly read-only (does not bump `store.head_seq()`).
pub(crate) fn collect_plugin_model_catalog(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &FsPath,
    now_ms: i64,
    runtime_objects: &[ObjectDescriptor],
    include_unavailable: bool,
) -> Result<AggregatedModelCatalog, String> {
    let cfg_path = cfg.config_path.as_deref();
    let (plugins, disabled) = load_active_plugins_readonly(cfg, store)?;
    let mut by_id: BTreeMap<String, CatalogEntry> = BTreeMap::new();
    let mut builtin_default: Option<String> = None;
    let preferred = resolve_ui_preferred_default_model(cfg)?.unwrap_or_default();

    // Built-in `plugins/models` catalog (works even in standalone binaries without on-disk
    // `plugins/models/plugin.toml`), omitted completely when `models` is disabled.
    let models_plugin_enabled = !disabled.contains(impromptu_models::PLUGIN_NAME);
    if models_plugin_enabled {
        let rows = list_active_models(store, now_ms)?;
        if !rows.is_empty() {
            builtin_default = pick_default_model(&rows, &preferred, now_ms);
            for row in &rows {
                if let Some(opt) = model_row_to_registered_option(row, now_ms) {
                    merge_option(&mut by_id, opt, false, &disabled);
                }
            }
        } else if let Some(ref hook) = cfg.model_catalog {
            let cat = (hook.0)(store_path, now_ms)?;
            builtin_default = cat.default_model;
            for raw in &cat.models {
                if let Some(opt) = model_option_from_json(raw, impromptu_models::PLUGIN_NAME) {
                    merge_option(&mut by_id, opt, false, &disabled);
                }
            }
        }
    }

    // Generic `[[objects]]` (`kind = "model"`) from every enabled plugin + runtime OOP objects.
    // Enforce either `allows_omnibox()` or `Capability::Models` so pure model-provider plugins
    // can declare `[[objects]] kind = "model"` without granting unrelated UI/tool capabilities.
    let mut descriptors = plugins.static_object_descriptors(false)?;
    for ro in runtime_objects {
        if !plugins.specs().iter().any(|s| s.name == ro.plugin) {
            continue;
        }
        if !descriptors.iter().any(|d| d.plugin == ro.plugin && d.id == ro.id) {
            descriptors.push(ro.clone());
        }
    }
    descriptors.sort_by(|a, b| (&a.plugin, &a.id).cmp(&(&b.plugin, &b.id)));
    for desc in &descriptors {
        let is_model_kind = desc
            .kind
            .as_deref()
            .is_some_and(|k| k.trim().eq_ignore_ascii_case(MODEL_OBJECT_KIND));
        if !is_model_kind || disabled.contains(&desc.plugin) {
            continue;
        }
        if desc.plugin == impromptu_models::PLUGIN_NAME
            && desc.table.as_deref() == Some("models")
        {
            continue;
        }
        let Some(spec) = plugins.specs().iter().find(|s| s.name == desc.plugin) else {
            continue;
        };
        if cfg_path.is_some() && !spec.allows_omnibox() && !spec.allowed.allows(Capability::Models) {
            continue;
        }
        for opt in collect_descriptor_models(store, cfg_path, spec, desc, now_ms) {
            merge_option(&mut by_id, opt, false, &disabled);
        }
    }

    // Generic `[[models]]` (`ModelDecl.models`) from every enabled plugin.
    for spec in plugins.specs() {
        if disabled.contains(&spec.name) {
            continue;
        }
        if cfg_path.is_some() && !spec.allowed.allows(Capability::Models) {
            continue;
        }
        for decl in &spec.models {
            if !spec.is_model_enabled_by_groups(&decl.name) {
                continue;
            }
            let prov = opt_trimmed(Some(&decl.name));
            for raw in &decl.models {
                let Some(id) = opt_trimmed(Some(raw)) else { continue };
                merge_option(
                    &mut by_id,
                    RegisteredModelOption {
                        label: id.clone(),
                        id,
                        source_plugin: spec.name.clone(),
                        provider: prov.clone(),
                        tier: None,
                        status: None,
                        available: true,
                        aliases: Vec::new(),
                        sources: vec![spec.name.clone()],
                        effective_bucket_keys: Vec::new(),
                        context_tiers: Vec::new(),
                        surface: None,
                        bucket_id: None,
                        no_limit: None,
                        cooldown_until: None,
                        last_error: None,
                        max_tokens: None,
                        max_output_tokens: None,
                        cost_shorthand: None,
                        in_config: None,
                        source_links: Vec::new(),
                    },
                    true,
                    &disabled,
                );
            }
        }
    }

    let mut all_models: Vec<RegisteredModelOption> =
        by_id.into_values().map(|e| e.option).collect();
    all_models.sort_by(|a, b| {
        (
            !a.available,
            a.provider.as_deref().unwrap_or("").to_ascii_lowercase(),
            a.label.to_ascii_lowercase(),
            a.id.to_ascii_lowercase(),
        )
            .cmp(&(
                !b.available,
                b.provider.as_deref().unwrap_or("").to_ascii_lowercase(),
                b.label.to_ascii_lowercase(),
                b.id.to_ascii_lowercase(),
            ))
    });

    let default_model = builtin_default
        .and_then(|d| validate_model_id_syntax(d.trim()).ok())
        .filter(|d| {
            all_models.is_empty()
                || all_models.iter().any(|m| m.available && (m.id == *d || m.aliases.contains(d)))
        })
        .or_else(|| {
            if !preferred.is_empty() {
                all_models
                    .iter()
                    .find(|m| m.available && (m.id == preferred || m.aliases.contains(&preferred)))
                    .map(|m| m.id.clone())
            } else {
                None
            }
        });

    let models: Vec<RegisteredModelOption> = if include_unavailable {
        all_models.clone()
    } else {
        all_models.iter().filter(|m| m.available).cloned().collect()
    };
    let mut source_set = BTreeSet::new();
    for m in &models {
        source_set.insert(m.source_plugin.clone());
        for s in &m.sources {
            source_set.insert(s.clone());
        }
    }
    Ok(AggregatedModelCatalog {
        models,
        default_model,
        source_plugins: source_set.into_iter().collect(),
        all_models,
    })
}

/// Validates and resolves a requested model identifier against the aggregated plugin catalog.
///
/// - Rejects empty/whitespace/malformed/flag-like IDs with `400`.
/// - Resolves `"default"` / `"auto"` to `catalog.default_model` or the first available model.
/// - Preserves `existing_model` when unchanged (so editing an agent's role/metadata succeeds even
///   after its previously configured model's plugin is disabled).
/// - Rejects unavailable/excluded/unsupported catalog entries with `400`.
/// - When at least one plugin registers models, rejects unregistered IDs with `400`.
pub(crate) fn resolve_and_validate_model(
    raw: &str,
    catalog: &AggregatedModelCatalog,
    existing_model: Option<&str>,
) -> Result<String, ApiErr> {
    let clean = validate_model_id_syntax(raw).map_err(ApiErr::bad)?;
    if clean.eq_ignore_ascii_case("default") || clean.eq_ignore_ascii_case("auto") {
        return catalog
            .default_model
            .clone()
            .filter(|d| validate_model_id_syntax(d).is_ok())
            .or_else(|| {
                catalog
                    .all_models
                    .iter()
                    .find(|m| m.available && validate_model_id_syntax(&m.id).is_ok())
                    .map(|m| m.id.clone())
            })
            .ok_or_else(|| ApiErr::bad("no default model configured"));
    }
    if existing_model.is_some_and(|cur| cur == clean) {
        return Ok(clean);
    }
    if let Some(hit) = catalog
        .all_models
        .iter()
        .find(|m| m.id == clean || m.aliases.iter().any(|a| a == &clean))
    {
        if !hit.available {
            let reason = hit.status.as_deref().unwrap_or("unavailable");
            return Err(ApiErr::bad(format!("model '{}' is not available ({reason})", hit.id)));
        }
        return Ok(hit.id.clone());
    }
    if catalog.all_models.is_empty() || catalog.default_model.as_deref() == Some(clean.as_str()) {
        return Ok(clean);
    }
    Err(ApiErr::bad(format!("unknown model '{clean}'")))
}

fn current_actor_model(actor: &Actor) -> Option<String> {
    opt_trimmed(actor.spec.get("model").and_then(Value::as_str))
        .or_else(|| opt_trimmed(actor.meta.get("model").and_then(Value::as_str)))
}

fn registered_agent_types(
    cfg: &ServerConfig,
    rows: &[Actor],
) -> Result<(Vec<String>, Vec<RegisteredAgentType>), ApiErr> {
    let types = collect_registered_agent_types(cfg.config_path.as_deref(), rows)?;
    let roles = types.iter().map(|t| t.id.as_str().to_string()).collect();
    Ok((roles, types))
}

fn actor_ui_order(row: &Actor, order_by_type: &HashMap<&str, i64>) -> i64 {
    let mut best: Option<i64> = None;
    for role in row
        .tags
        .iter()
        .filter_map(|t| t.strip_prefix(TAG_PREFIX_ROLE))
        .chain(row.spec.get("role").and_then(Value::as_str))
    {
        let r = role.trim();
        if r.is_empty() {
            continue;
        }
        let ord = order_by_type
            .get(r)
            .copied()
            .unwrap_or_else(|| default_ui_order_for_type(r));
        best = Some(best.map_or(ord, |cur| cur.min(ord)));
    }
    best.unwrap_or(DEFAULT_AGENT_TYPE_UI_ORDER)
}

pub(crate) fn resolve_supervisor_target(
    cfg: &ServerConfig,
    rows: &[Actor],
    row: Option<&Actor>,
    principal: &str,
    now_ms: i64,
) -> Result<String, ApiErr> {
    let live_parent = row
        .and_then(Actor::parent_actor_id)
        .map(|p| strip_actor_prefix(&p).to_string())
        .filter(|p| {
            p != principal
                && rows.iter().any(|r| {
                    matches!(
                        actor_to_ui_json(r, cfg.stale_after_secs, now_ms),
                        (true, _, ref id, _) if id == p
                    )
                })
        });
    let picked = match live_parent {
        Some(parent) => Some(parent),
        None => pick_live_supervisor_principal(
            rows,
            cfg.stale_after_secs,
            now_ms,
            Some(principal),
            cfg.config_path.as_deref(),
        )?,
    };
    match picked {
        Some(parent) => Ok(format!("supervisor:{parent}")),
        None => Ok(SupervisorConfig::default_control_handle_from_path(
            cfg.config_path.as_deref(),
        )?),
    }
}

pub(crate) fn delete_agent_in_store(
    cfg: &ServerConfig,
    m: &MountedStore,
    caller: &Caller,
    principal: &str,
    row: &Actor,
    require_force_if_active: bool,
    force: bool,
) -> Result<(StatusCode, Value), ApiErr> {
    let store = &m.store;
    let now_ms = now_epoch_ms();
    let (was_online, _, _, _) = actor_to_ui_json(row, cfg.stale_after_secs, now_ms);
    let was_active = was_online && (row.is_turn_active() || row.working_on.is_some());
    if require_force_if_active && was_active && !force {
        return Err(ApiErr(
            StatusCode::CONFLICT,
            format!(
                "agent '{principal}' is currently active; pass force=true to stop and delete it"
            ),
        ));
    }
    let rows = agent_list(store, None, None)?;
    let target = resolve_supervisor_target(cfg, &rows, Some(row), principal, now_ms)?;
    let report = actor_delete_with_report(store, caller, principal)?;
    let pl = json!({
        "principal": principal,
        "was_online": was_online,
        "was_active": was_active,
        "cleaned_edges": report.cleaned_edges,
    });
    let ev = store.emit_event(caller, "agent.delete", &target, Some(pl))?;
    Ok((
        StatusCode::OK,
        json!({
            "ok": true,
            "store_id": m.store_id,
            "principal": principal,
            "action": "delete",
            "deleted": report.deleted,
            "was_online": was_online,
            "was_active": was_active,
            "cleaned_edges": report.cleaned_edges,
            "event": ev,
        }),
    ))
}

/// `GET /api/models/catalog` — returns deduplicated models registered by all enabled plugins
/// with strong/weak ETag (`If-None-Match` -> `304 Not Modified`), `Vary: Accept-Encoding`,
/// `Cache-Control: no-cache`, and optional gzip compression.
pub(crate) async fn handle_get_models_catalog(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&query, None)?;
    let include_unavailable = parse_bool_param(&query, "include_unavailable");
    let full_detail = query.get("detail").is_some_and(|v| v.trim().eq_ignore_ascii_case("full"));
    let runtime_objects = state.plugin_host.object_descriptors();
    let target = resolve_target_store(&state, sid.as_deref())?;
    let cfg = state.cfg.clone();
    let payload_bytes = blocking(move || {
        let mut cat = collect_plugin_model_catalog(
            &cfg,
            &target.store,
            &target.store_path,
            now_epoch_ms(),
            &runtime_objects,
            include_unavailable,
        )?;
        let total_registered = cat.all_models.len();
        if !full_detail {
            for m in &mut cat.models {
                m.source_links.clear();
            }
        }
        let body = json!({
            "store_id": target.store_id,
            "models": cat.models,
            "default_model": cat.default_model,
            "source_plugins": cat.source_plugins,
            "total_registered": total_registered,
        });
        serde_json::to_vec(&body)
            .map(Bytes::from)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    })
    .await?;
    Ok(build_json_etag_response(&method, &headers, payload_bytes, None))
}

/// `GET /api/agents` — lists persisted agent actor records and canonical supported roles.
pub(crate) async fn handle_get_agents(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&query, None)?;
    run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let now_ms = now_epoch_ms();
        let rows = agent_list(&m.store, None, None)?;
        let (roles, agent_types) = registered_agent_types(cfg, &rows)?;
        let order_by_type: HashMap<&str, i64> =
            agent_types.iter().map(|t| (t.id.as_str(), t.ui_order)).collect();
        let mut ranked: Vec<(i64, String, Value)> = rows
            .iter()
            .map(|r| {
                let (_, _, id, val) = actor_to_ui_json(r, cfg.stale_after_secs, now_ms);
                (actor_ui_order(r, &order_by_type), id, val)
            })
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let agents: Vec<Value> = ranked.into_iter().map(|(_, _, v)| v).collect();
        Ok((
            StatusCode::OK,
            json!({
                "store_id": m.store_id,
                "agents": agents,
                "roles": roles,
                "agent_types": agent_types,
            }),
        ))
    })
    .await
}

/// `GET /api/agents/{id}` — inspects a single agent actor record.
pub(crate) async fn handle_get_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&query, None)?;
    run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let (principal, row) = require_agent(&m.store, &id)?;
        let rows = agent_list(&m.store, None, None)?;
        let (roles, agent_types) = registered_agent_types(cfg, &rows)?;
        let (_, _, _, agent) = actor_to_ui_json(&row, cfg.stale_after_secs, now_epoch_ms());
        Ok((
            StatusCode::OK,
            json!({
                "store_id": m.store_id,
                "principal": principal,
                "agent": agent,
                "roles": roles,
                "agent_types": agent_types,
            }),
        ))
    })
    .await
}

/// `POST /api/agents` — creates a new persisted agent actor (optionally requesting supervisor spawn).
pub(crate) async fn handle_post_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let mut raw: Value = parse_req_json(&body, "agent")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let req: CreateAgentReq = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid agent payload: {e}")))?;
    let runtime_objects = state.plugin_host.object_descriptors();
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let role = match req.role.as_deref() {
            Some(r) => AgentTypeId::parse(r).map_err(ApiErr::bad)?,
            None => AgentTypeId::worker(),
        };
        let now_ms = now_epoch_ms();
        let catalog = collect_plugin_model_catalog(
            cfg,
            store,
            &m.store_path,
            now_ms,
            &runtime_objects,
            true,
        )?;
        let model = match req.model.as_deref() {
            Some(raw_model) => Some(resolve_and_validate_model(raw_model, &catalog, None)?),
            None => catalog.default_model.clone(),
        };
        if req.spawn {
            if let Some(cwd_raw) = opt_trimmed(req.cwd.as_deref()) {
                if cwd_raw.starts_with('-') || cwd_raw.contains('\0') {
                    return Err(ApiErr::bad("invalid agent cwd"));
                }
                if !FsPath::new(&cwd_raw).is_dir() {
                    return Err(ApiErr::bad(format!(
                        "agent cwd '{cwd_raw}' is not an existing directory"
                    )));
                }
            }
        }
        let created = actor_create_agent(
            store,
            &caller,
            AgentCreateSpec {
                id: req.id,
                role: role.clone(),
                model: model.clone(),
                display_name: req.display_name,
                description: req.description,
                cwd: req.cwd.clone(),
                host: req.host,
                tags: req.tags,
                keep_alive: req.keep_alive,
            },
        )
        .map_err(map_crud_err)?;
        let principal = created.short_id().to_string();
        let mut spawned = false;
        let mut spawn_event: Option<Value> = None;
        let mut spawn_warning: Option<String> = None;
        if req.spawn {
            let rows = agent_list(store, None, None)?;
            if let Some(parent) = pick_live_supervisor_principal(
                &rows,
                cfg.stale_after_secs,
                now_ms,
                Some(&principal),
                cfg.config_path.as_deref(),
            )? {
                let spawn_tags: Vec<&String> = created
                    .tags
                    .iter()
                    .filter(|t| {
                        let s = t.as_str();
                        !matches!(s, TAG_OFFLINE | TAG_ACTOR | TAG_AGENT)
                            && !s.starts_with(TAG_PREFIX_ROLE)
                    })
                    .collect();
                let mut pl = json!({
                    "principal": principal,
                    "role": role.as_str(),
                    "keep_alive": req.keep_alive,
                    "tags": spawn_tags,
                });
                if let Some(ref mod_name) = model {
                    pl["model"] = json!(mod_name);
                }
                if let Some(cwd_raw) = opt_trimmed(req.cwd.as_deref()) {
                    pl["cwd"] = json!(cwd_raw);
                }
                let ev = store.emit_event(
                    &caller,
                    "agent.spawn",
                    &format!("supervisor:{parent}"),
                    Some(pl),
                )?;
                spawned = true;
                spawn_event = Some(serde_json::to_value(ev).map_err(|e| e.to_string())?);
            } else {
                spawn_warning = Some(format!(
                    "no live supervisor on store '{}'; agent saved offline",
                    m.store_id
                ));
            }
        }
        let (_, _, _, agent) = actor_to_ui_json(&created, cfg.stale_after_secs, now_ms);
        let mut out = json!({
            "ok": true,
            "store_id": m.store_id,
            "principal": principal,
            "agent": agent,
            "spawned": spawned,
        });
        if let Some(ev) = spawn_event {
            out["event"] = ev;
        }
        if let Some(w) = spawn_warning {
            out["warning"] = json!(w);
        }
        Ok((StatusCode::CREATED, out))
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    Ok(resp)
}

/// `PATCH /api/agents/{id}` — atomically updates an agent's role, model, metadata, and custom tags.
pub(crate) async fn handle_patch_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let mut raw: Value = parse_req_json(&body, "agent update")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let req: UpdateAgentReq = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid agent update payload: {e}")))?;
    let runtime_objects = state.plugin_host.object_descriptors();
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let (principal, existing) = require_agent(store, &id)?;
        let role = req.role.as_deref().map(AgentTypeId::parse).transpose().map_err(ApiErr::bad)?;
        let now_ms = now_epoch_ms();
        let model = match req.model.as_deref() {
            Some(raw_model) => {
                let catalog = collect_plugin_model_catalog(
                    cfg,
                    store,
                    &m.store_path,
                    now_ms,
                    &runtime_objects,
                    true,
                )?;
                let cur_model = current_actor_model(&existing);
                Some(resolve_and_validate_model(raw_model, &catalog, cur_model.as_deref())?)
            }
            None => None,
        };
        let updated = actor_update_config(
            store,
            &caller,
            &principal,
            AgentUpdatePatch {
                role,
                model,
                display_name: req.display_name,
                description: req.description,
                cwd: req.cwd,
                host: req.host,
                tags: req.tags,
                keep_alive: req.keep_alive,
                expected_version: req.expected_version,
            },
        )
        .map_err(map_crud_err)?;
        let (_, _, _, agent) = actor_to_ui_json(&updated, cfg.stale_after_secs, now_ms);
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": m.store_id,
                "principal": principal,
                "agent": agent,
            }),
        ))
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    Ok(resp)
}

/// `DELETE /api/agents/{id}` — removes an agent and cleans up dangling edges. Requires `force=true`
/// when the agent is currently online and active (`active_turn` or `working_on`).
pub(crate) async fn handle_delete_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let sid = extract_store_id_param(&query, None)?;
    let force = parse_bool_param(&query, "force");
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        require_ui_roster_admin(cfg, &m.store, untrusted, &caller)?;
        let (principal, row) = require_agent(&m.store, &id)?;
        delete_agent_in_store(cfg, &m, &caller, &principal, &row, true, force)
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    Ok(resp)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRolePoolModelReq {
    model: String,
}

fn map_role_pool_config_err(err: RolePoolConfigError) -> ApiErr {
    match err {
        RolePoolConfigError::Disabled
        | RolePoolConfigError::Standing(_)
        | RolePoolConfigError::ExternalCommandOnly(_) => {
            ApiErr(StatusCode::CONFLICT, err.to_string())
        }
        RolePoolConfigError::UnknownRole(_) => ApiErr::not_found(err.to_string()),
        RolePoolConfigError::NotFound(m) => ApiErr::not_found(m),
        RolePoolConfigError::ReadOnly(m) => ApiErr(StatusCode::FORBIDDEN, m),
        RolePoolConfigError::Invalid(m) => ApiErr::bad(m),
        RolePoolConfigError::Io(m) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RolePoolActionReq {
    reason: Option<String>,
}

fn load_role_pools_snap(
    cfg: &ServerConfig,
    store: &Store,
    protected: &[std::path::PathBuf],
    now_ms: i64,
) -> Result<RolePoolsSnapshot, ApiErr> {
    read_role_pools_snapshot(store, cfg.config_path.as_deref(), protected, None, cfg.stale_after_secs, now_ms)
        .map_err(ApiErr::bad)
}

fn require_pool_config_path(cfg: &ServerConfig) -> Result<&FsPath, ApiErr> {
    cfg.config_path.as_deref().ok_or_else(|| ApiErr::bad("config_path is not configured on this server"))
}

fn emit_pool_config_updated(store: &Store, caller: &Caller, path: &FsPath, sections: &[&str], now_ms: i64) {
    let _ = store.emit_event(
        caller,
        "config.updated",
        "ui",
        Some(json!({ "path": path.to_string_lossy(), "sections": sections, "saved_at_ms": now_ms })),
    );
}

fn emit_pool_member_stops(
    cfg: &ServerConfig,
    store: &Store,
    caller: &Caller,
    principals: &[String],
    reason: &str,
    now_ms: i64,
) -> Result<Vec<Value>, ApiErr> {
    if principals.is_empty() {
        return Ok(Vec::new());
    }
    let rows = agent_list(store, None, None)?;
    principals
        .iter()
        .map(|p| {
            let row = rows.iter().find(|r| r.short_id() == p.as_str());
            let target = resolve_supervisor_target(cfg, &rows, row, p, now_ms)?;
            let ev = store.emit_event(caller, "agent.stop", &target, Some(json!({ "principal": p, "reason": reason })))?;
            Ok(json!(ev))
        })
        .collect()
}

/// `GET /api/roles/pools` — returns all configured non-standing (`scoped` and `oneshot`) pools.
pub(crate) async fn handle_get_role_pools(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&query, None)?;
    run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let protected = resolve_settings_paths(cfg).protected_paths;
        let snap = load_role_pools_snap(cfg, &m.store, &protected, now_epoch_ms())?;
        Ok((StatusCode::OK, role_pools_snapshot_json(&m.store_id, snap)))
    })
    .await
}

/// `POST /api/roles/pools/{role}/model` — validates and atomically persists a pool's default model.
pub(crate) async fn handle_post_role_pool_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(role): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let norm_role = normalize_pool_role(&role).map_err(ApiErr::bad)?;
    let mut raw: Value = parse_req_json(&body, "role pool model")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let req: UpdateRolePoolModelReq = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid role pool model payload: {e}")))?;
    let runtime_objects = state.plugin_host.object_descriptors();
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let cfg_path = require_pool_config_path(cfg)?;
        let now_ms = now_epoch_ms();
        let catalog = collect_plugin_model_catalog(cfg, store, &m.store_path, now_ms, &runtime_objects, true)?;
        let protected = resolve_settings_paths(cfg).protected_paths;
        let model = resolve_and_validate_model(&req.model, &catalog, None)?;
        if is_role_pool_suppressed(store, cfg_path, &norm_role).map_err(map_role_pool_config_err)? {
            return Err(map_role_pool_config_err(RolePoolConfigError::UnknownRole(norm_role)));
        }
        let update = set_role_pool_model(cfg_path, &protected, &norm_role, &model)
            .map_err(map_role_pool_config_err)?;
        let mut sections = Vec::with_capacity(2);
        if update.updated_pool_model || update.updated_legacy_default {
            sections.push("swarm");
        }
        if update.updated_role_model {
            sections.push("roles");
        }
        emit_pool_config_updated(store, &caller, cfg_path, &sections, now_ms);
        let snap = load_role_pools_snap(cfg, store, &protected, now_ms)?;
        let pool = snap.pools.get(&update.role).cloned().ok_or_else(|| {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("updated role pool '{}' missing from reloaded snapshot", update.role))
        })?;
        Ok((StatusCode::OK, json!({
            "ok": true, "store_id": m.store_id, "role": update.role, "model": update.model,
            "updated_role_model": update.updated_role_model, "updated_pool_model": update.updated_pool_model,
            "updated_legacy_default": update.updated_legacy_default, "pool": pool,
            "snapshot": role_pools_snapshot_json(&m.store_id, snap),
        })))
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    state.read_cache.invalidate_catalog();
    Ok(resp)
}

/// `POST /api/roles/pools/{role}/{stop|resume|start}` — idempotently stops or resumes a role pool.
pub(crate) async fn handle_post_role_pool_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((role, action)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let (stopped, canon_action) = match action.as_str() {
        "stop" => (true, "stop"),
        "resume" | "start" => (false, "resume"),
        _ => return Err(ApiErr::not_found("not found")),
    };
    let mut raw: Value = parse_req_json(&body, "role pool action")?;
    let sid = extract_and_strip_store_id(&query, &mut raw)?;
    let req: RolePoolActionReq = serde_json::from_value(raw)
        .map_err(|e| ApiErr::bad(format!("invalid role pool action payload: {e}")))?;
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let norm_role = normalize_pool_role(&role).map_err(ApiErr::bad)?;
        let cfg_path = require_pool_config_path(cfg)?;
        let now_ms = now_epoch_ms();
        let upd = set_role_pool_stopped(store, &caller, RolePoolStopReq {
            config_path: Some(cfg_path), role: &norm_role, stopped, reason: req.reason.as_deref(), now_ms,
        }).map_err(map_role_pool_config_err)?;
        let protected = resolve_settings_paths(cfg).protected_paths;
        let snap = load_role_pools_snap(cfg, store, &protected, now_ms)?;
        let pool = snap.pools.get(&norm_role).cloned().ok_or_else(|| {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("role pool '{norm_role}' missing from reloaded snapshot"))
        })?;
        let stopped_principals = if stopped && !upd.already_in_state {
            pool.active_principals.clone()
        } else {
            Vec::new()
        };
        let stop_reason = upd.reason.as_deref().unwrap_or("role pool stopped");
        let events = emit_pool_member_stops(cfg, store, &caller, &stopped_principals, stop_reason, now_ms)?;
        let warning = (!stopped).then(|| role_pool_resume_warning(&snap, &pool)).flatten();
        let status = if events.is_empty() { StatusCode::OK } else { StatusCode::ACCEPTED };
        let mut out = json!({
            "ok": true, "store_id": m.store_id, "role": norm_role,
            "principal": format!("pool:{norm_role}"), "action": canon_action,
            "deleted": false, "ephemeral": true, "stopped": pool.stopped,
            "already_in_state": upd.already_in_state, "paused": pool.paused,
            "paused_by_external_override": snap.paused_by_external_override,
            "stopped_principals": stopped_principals, "events": events, "pool": pool,
        });
        if let Some(r) = pool.pause_reason.as_deref() { out["pause_reason"] = json!(r); }
        if let Some(w) = warning { out["warning"] = json!(w); }
        out["snapshot"] = role_pools_snapshot_json(&m.store_id, snap);
        Ok((status, out))
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    Ok(resp)
}

/// `DELETE /api/roles/pools/{role}` — removes an ephemeral pool definition (`force=true` if active).
pub(crate) async fn handle_delete_role_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(role): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let sid = extract_store_id_param(&query, None)?;
    let force = parse_bool_param(&query, "force");
    let resp = run_json_for_store(&state, sid.as_deref(), move |cfg, m| {
        let store = &m.store;
        require_ui_roster_admin(cfg, store, untrusted, &caller)?;
        let norm_role = normalize_pool_role(&role).map_err(ApiErr::bad)?;
        let cfg_path = require_pool_config_path(cfg)?;
        let protected = resolve_settings_paths(cfg).protected_paths;
        let now_ms = now_epoch_ms();
        let before = load_role_pools_snap(cfg, store, &protected, now_ms)?;
        if !before.config_writable && cfg_path.exists() {
            return Err(ApiErr(StatusCode::FORBIDDEN, before.config_writable_reason.unwrap_or_else(|| "config file is not writable".into())));
        }
        let active = before.pools.get(&norm_role).map(|p| p.active_principals.clone()).unwrap_or_default();
        if !active.is_empty() && !force {
            return Err(ApiErr(StatusCode::CONFLICT, format!(
                "role pool '{norm_role}' has {} active instance(s); pass force=true to stop and delete it",
                active.len()
            )));
        }
        let upd = delete_role_pool_in_store(store, cfg_path, &protected, &norm_role)
            .map_err(map_role_pool_config_err)?;
        let mut sections = Vec::with_capacity(2);
        if upd.removed_deploy { sections.push("deploy"); }
        if upd.removed_pool || upd.disabled_dispatch { sections.push("swarm"); }
        emit_pool_config_updated(store, &caller, cfg_path, &sections, now_ms);
        let reason = format!("role pool '{norm_role}' deleted");
        let events = emit_pool_member_stops(cfg, store, &caller, &active, &reason, now_ms)?;
        let snap = load_role_pools_snap(cfg, store, &protected, now_ms)?;
        let was_active = !active.is_empty();
        Ok((StatusCode::OK, json!({
            "ok": true, "store_id": m.store_id, "role": norm_role,
            "principal": format!("pool:{norm_role}"), "action": "delete",
            "deleted": true, "was_active": was_active, "was_online": was_active,
            "stopped_principals": active, "events": events,
            "snapshot": role_pools_snapshot_json(&m.store_id, snap),
        })))
    })
    .await?;
    state.read_cache.invalidate_observatory(None);
    state.read_cache.invalidate_catalog();
    Ok(resp)
}
