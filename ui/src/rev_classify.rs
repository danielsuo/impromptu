use super::*;

// ---------------------------------------------------------------------------
// Pure StoreEvent & silent-op classification
// ---------------------------------------------------------------------------

fn is_diff_node_id(id: &str) -> bool {
    ["dsnap:", "drev:", "dcmt-", "dtour:", "dprog:", "diff:review:"]
        .iter()
        .any(|p| id.starts_with(p))
}

fn is_view_node_id(id: &str) -> bool {
    ["view:", "vc_", "vi_", "vrev_", "vrec_", "vann_", "vsf_", "vrol_", "vdj_", "mvp_page:"]
        .iter()
        .any(|p| id.starts_with(p))
}

pub(super) fn strip_node_prefix(raw: &str) -> &str {
    raw.strip_prefix("node:").unwrap_or(raw)
}

pub(super) fn canonicalize_overlay_domain(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if let Some(ch) = t.strip_prefix("feed:") {
        return feed_domain(ch);
    }
    if let Some(r) = t.strip_prefix("thread:") {
        return thread_domain(r);
    }
    t.to_string()
}

pub(super) fn overlay_domains_for_read_scope(scope_key: &str) -> Vec<String> {
    let s = scope_key.trim();
    if s.is_empty() {
        return vec![CoreDomain::Channels.as_str().to_string()];
    }
    if let Some(root) = s.strip_prefix("thread:") {
        let mut out = vec![CoreDomain::Channels.as_str().to_string()];
        if !root.trim().is_empty() {
            out.push(thread_domain(root));
        }
        return out;
    }
    if let Some(ch) = s.strip_prefix("channel:") {
        return vec![CoreDomain::Channels.as_str().to_string(), feed_domain(ch)];
    }
    if s == "inbox" || s.starts_with("inbox:") {
        return vec![CoreDomain::Inbox.as_str().to_string()];
    }
    if s == "waiting" || s.starts_with(WAITING_TAG_PREFIX) {
        return vec![CoreDomain::Waiting.as_str().to_string()];
    }
    if s == "tasks" || s.starts_with("tasks:") {
        return vec![CoreDomain::Tasks.as_str().to_string()];
    }
    if s == "settings" || s.starts_with("settings:") || s == "prefs" || s.starts_with("prefs:") {
        return vec![CoreDomain::Settings.as_str().to_string()];
    }
    vec![CoreDomain::Channels.as_str().to_string(), feed_domain(s)]
}

pub(super) fn snapshot_read_markers(store: &Store) -> HashMap<String, (String, String, u64)> {
    let spec = TableSpec::from(&impromptu_swarm::UiReadMarker::SCHEMA);
    let req = StoreRead::TableQuery {
        table: TABLE_UI_READ_MARKERS.to_string(),
        query: TableQuery::new(),
    };
    let Ok(Some(StoreReadResult::TableRows(rows))) = store.try_read_table_spec(&spec, req) else {
        return HashMap::new();
    };
    decode_read_marker_rows(rows)
}

pub(super) fn snapshot_read_markers_backend(
    inner: &dyn StoreBackend,
) -> HashMap<String, (String, String, u64)> {
    let spec = TableSpec::from(&impromptu_swarm::UiReadMarker::SCHEMA);
    let req = StoreRead::TableQuery {
        table: TABLE_UI_READ_MARKERS.to_string(),
        query: TableQuery::new(),
    };
    let Ok(Some(StoreReadResult::TableRows(rows))) = inner.try_read_table_spec(&spec, req) else {
        return HashMap::new();
    };
    decode_read_marker_rows(rows)
}

fn decode_read_marker_rows(
    rows: Vec<impromptu_store::RowData>,
) -> HashMap<String, (String, String, u64)> {
    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let Some(pk) = row.columns.get("id").and_then(sql_val_as_str) else {
            continue;
        };
        if let Some((principal, scope)) = parse_read_marker_row_pk(pk) {
            let seq = match row.columns.get("last_read_seq") {
                Some(SqlVal::Int(n)) => (*n).max(0) as u64,
                _ => 0,
            };
            let stamp = row.version.unwrap_or(0).wrapping_mul(0x9e37_79b1_85eb_ca87) ^ seq;
            out.insert(pk.to_string(), (principal, scope, stamp));
        }
    }
    out
}

pub(crate) type SilentTableReadFn<'a> =
    dyn Fn(&TableSpec, StoreRead) -> Result<Option<StoreReadResult>, String> + 'a;

/// Non-DDL row fingerprint for silent-write tables (`models`, `quota_*`/`usage_*`, `skills`/`*_skills`)
/// used exclusively on out-of-process slow-path reconciliation and post-silent-commit latch updates.
fn hash_silent_table_rows(
    read_fn: &SilentTableReadFn<'_>,
    schema: &TableSchema,
    file_backed: bool,
    extra_cols: &[(&str, ColType)],
) -> u64 {
    use std::hash::{Hash, Hasher};
    const ROW_CAP: usize = 16_384;
    let spec = if file_backed {
        let mut columns = Vec::with_capacity(1 + extra_cols.len());
        columns.push(ColSpec::new(schema.primary_key, ColType::Text));
        for &(name, ty) in extra_cols {
            if name != schema.primary_key {
                columns.push(ColSpec::nullable(name, ty));
            }
        }
        TableSpec {
            name: schema.name.to_string(),
            primary_key: schema.primary_key.to_string(),
            columns,
            indexes: Vec::new(),
            versioned: schema.versioned,
        }
    } else {
        TableSpec::from(schema)
    };
    let req = StoreRead::TableQuery {
        table: schema.name.to_string(),
        query: TableQuery::new().order_by(impromptu_store::OrderBy::desc(schema.primary_key)).limit(ROW_CAP),
    };
    let Ok(Some(StoreReadResult::TableRows(rows))) = read_fn(&spec, req) else {
        return 0;
    };
    let hash_sql = |v: Option<&SqlVal>, h: &mut std::collections::hash_map::DefaultHasher| match v {
        None | Some(SqlVal::Null) => 0u8.hash(h),
        Some(SqlVal::Bool(b)) => (1u8, *b).hash(h),
        Some(SqlVal::Int(i)) => (2u8, *i).hash(h),
        Some(SqlVal::Real(f)) => (3u8, f.to_bits()).hash(h),
        Some(SqlVal::Text(s)) => (4u8, s.as_str()).hash(h),
        Some(SqlVal::Blob(b)) => (5u8, b.as_slice()).hash(h),
        Some(SqlVal::Json(j)) => (6u8, j.to_string()).hash(h),
    };
    let hash_row = |r: &impromptu_store::RowData, h: &mut std::collections::hash_map::DefaultHasher| {
        hash_sql(r.columns.get(schema.primary_key), h);
        (r.version.unwrap_or(0), r.updated_at.unwrap_or(0)).hash(h);
        for &(col, _) in extra_cols {
            hash_sql(r.columns.get(col), h);
        }
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (1u8, schema.name, rows.len()).hash(&mut h);
    let saturated = rows.len() >= ROW_CAP;
    for r in &rows {
        hash_row(r, &mut h);
    }
    if saturated {
        // Also hash the oldest PK row so tail-pruning above `ROW_CAP` still rotates the digest.
        let tail_req = StoreRead::TableQuery {
            table: schema.name.to_string(),
            query: TableQuery::new().order_by(impromptu_store::OrderBy::asc(schema.primary_key)).limit(1),
        };
        if let Ok(Some(StoreReadResult::TableRows(tail))) = read_fn(&spec, tail_req) {
            for r in &tail {
                hash_row(r, &mut h);
            }
        }
    }
    h.finish().max(1)
}

fn combine_table_hashes(tag: &[u8], parts: &[u64]) -> u64 {
    if parts.iter().all(|&p| p == 0) {
        return 0;
    }
    small_hash(tag, |h| {
        for &p in parts {
            h.update(p.to_le_bytes());
        }
    })
    .max(1)
}

fn plugins_digest_via(
    read_fn: &SilentTableReadFn<'_>,
) -> Option<(bool, u64)> {
    use std::hash::{Hash, Hasher};
    let spec = TableSpec::from(&PluginRecord::SCHEMA);
    let req = StoreRead::TableQuery {
        table: PluginRecord::SCHEMA.name.to_string(),
        query: TableQuery::new(),
    };
    let res = read_fn(&spec, req).ok()?;
    let Some(StoreReadResult::TableRows(rows)) = res else {
        return Some((false, 0));
    };
    let base = crate::plugins::hash_plugin_table_rows(&rows);
    let mut versions: Vec<(&str, u64, i64)> = rows
        .iter()
        .map(|r| {
            let name = r.columns.get("name").and_then(sql_val_as_str).unwrap_or("");
            (name, r.version.unwrap_or(0), r.updated_at.unwrap_or(0))
        })
        .collect();
    versions.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    base.hash(&mut h);
    versions.hash(&mut h);
    Some((true, h.finish()))
}

fn snapshot_silent_with(
    read_fn: &SilentTableReadFn<'_>,
    file_backed: bool,
    mask: u8,
) -> SilentTableDigests {
    const SNAP_COLS: &[(&str, ColType)] = &[
        ("ts_ms", ColType::Int),
        ("remaining_fraction", ColType::Real),
        ("remaining_units", ColType::Real),
        ("limit_units", ColType::Real),
        ("reset_at_ms", ColType::Int),
        ("local_mine", ColType::Real),
        ("account_mine", ColType::Real),
        ("pool_total", ColType::Real),
        ("errors_429", ColType::Int),
        ("latency_p50_ms", ColType::Int),
        ("payload", ColType::Json),
    ];
    let plugins = if mask & SILENT_MASK_PLUGINS != 0 {
        plugins_digest_via(read_fn)
    } else {
        None
    };
    let models = if mask & SILENT_MASK_MODELS != 0 {
        hash_silent_table_rows(read_fn, &impromptu_models::Model::SCHEMA, file_backed, &[])
    } else {
        0
    };
    let quota = if mask & SILENT_MASK_QUOTA != 0 {
        let qparts: [u64; 6] = [
            (&impromptu_telemetry::QuotaProfileRecord::SCHEMA, &[][..]),
            (&impromptu_telemetry::QuotaSnapshotRecord::SCHEMA, SNAP_COLS),
            (&impromptu_telemetry::UsageEventRecord::SCHEMA, &[][..]),
            (&impromptu_telemetry::UsageRollup1mRecord::SCHEMA, &[][..]),
            (&impromptu_telemetry::UsageRollup1hRecord::SCHEMA, &[][..]),
            (&impromptu_telemetry::UsageRollup1dRecord::SCHEMA, &[][..]),
        ]
        .map(|(sc, cols)| hash_silent_table_rows(read_fn, sc, file_backed, cols));
        combine_table_hashes(b"imp-silent-quota-v1\0", &qparts)
    } else {
        0
    };
    let skills = if mask & SILENT_MASK_SKILLS != 0 {
    let sparts: [u64; 4] = [
            &impromptu_skills::store::Skill::SCHEMA,
            &impromptu_skills::store::RoleSkill::SCHEMA,
            &impromptu_skills::store::AgentSkill::SCHEMA,
            &impromptu_skills::store::SkillPath::SCHEMA,
        ]
        .map(|sc| hash_silent_table_rows(read_fn, sc, file_backed, &[]));
        combine_table_hashes(b"imp-silent-skills-v1\0", &sparts)
    } else {
        0
    };
    SilentTableDigests {
        plugins,
        models,
        quota,
        skills,
    }
}

const SILENT_MASK_ALL_TABLES: u8 =
    SILENT_MASK_PLUGINS | SILENT_MASK_MODELS | SILENT_MASK_QUOTA | SILENT_MASK_SKILLS;

pub(super) fn snapshot_silent_digests(store: &Store, file_backed: bool) -> SilentTableDigests {
    snapshot_silent_with(
        &|spec, req| store.try_read_table_spec(spec, req),
        file_backed,
        SILENT_MASK_ALL_TABLES,
    )
}

pub(super) fn snapshot_silent_digests_partial(
    inner: &dyn StoreBackend,
    file_backed: bool,
    mask: u8,
) -> SilentTableDigests {
    snapshot_silent_with(
        &|spec, req| inner.try_read_table_spec(spec, req),
        file_backed,
        mask,
    )
}

pub(super) fn apply_silent_digests_partial(
    dst: &mut SilentTableDigests,
    src: SilentTableDigests,
    mask: u8,
) {
    if mask & SILENT_MASK_PLUGINS != 0 {
        dst.plugins = src.plugins;
    }
    if mask & SILENT_MASK_MODELS != 0 {
        dst.models = src.models;
    }
    if mask & SILENT_MASK_QUOTA != 0 {
        dst.quota = src.quota;
    }
    if mask & SILENT_MASK_SKILLS != 0 {
        dst.skills = src.skills;
    }
}

pub(super) fn diff_silent_digests(
    prev: &SilentTableDigests,
    next: &SilentTableDigests,
    bumps: &mut PendingBumps,
) {
    if next.plugins != prev.plugins {
        bumps.add_config_bundle();
        bumps.add_core(CoreDomain::Channels);
    }
    if next.models != prev.models {
        bumps.add_core(CoreDomain::Models);
    }
    if next.quota != prev.quota {
        bumps.add_core(CoreDomain::Quota);
    }
    if next.skills != prev.skills {
        bumps.add_config_bundle();
        bumps.add_core(CoreDomain::Agents);
    }
}

pub(super) fn silent_tracked_mask(ops: &[CommitOp]) -> u8 {
    let mut mask = 0u8;
    for op in ops {
        // Refresh baseline digests on both silent AND non-silent commits to these tables so a
        // subsequent out-of-process `reconcile_store_sync` never double-bumps an already-applied
        // non-silent in-process table write.
        let table = match op {
            CommitOp::TablePut { table, .. }
            | CommitOp::TablePatch { table, .. }
            | CommitOp::TableDelete { table, .. } => table.as_str(),
            _ => continue,
        };
        let t = table.trim();
        if t.eq_ignore_ascii_case(TABLE_UI_READ_MARKERS) {
            mask |= SILENT_MASK_READ_MARKERS;
        } else if t.eq_ignore_ascii_case(PluginRecord::SCHEMA.name) {
            mask |= SILENT_MASK_PLUGINS;
        } else if t.eq_ignore_ascii_case("models") {
            mask |= SILENT_MASK_MODELS;
        } else if t.eq_ignore_ascii_case("quota_profiles")
            || t.eq_ignore_ascii_case("quota_snapshots")
            || t.eq_ignore_ascii_case("usage_events")
            || t.eq_ignore_ascii_case("usage_rollup_1m")
            || t.eq_ignore_ascii_case("usage_rollup_1h")
            || t.eq_ignore_ascii_case("usage_rollup_1d")
        {
            mask |= SILENT_MASK_QUOTA;
        } else if t.eq_ignore_ascii_case("skills")
            || t.eq_ignore_ascii_case("role_skills")
            || t.eq_ignore_ascii_case("agent_skills")
            || t.eq_ignore_ascii_case("skill_paths")
        {
            mask |= SILENT_MASK_SKILLS;
        }
    }
    mask
}

pub(super) fn diff_read_markers(
    prev: &HashMap<String, (String, String, u64)>,
    next: &HashMap<String, (String, String, u64)>,
    bumps: &mut PendingBumps,
) {
    for (pk, (principal, scope, ver)) in next {
        let changed = prev.get(pk).is_none_or(|(_, _, pv)| *pv != *ver);
        if changed {
            for dom in overlay_domains_for_read_scope(scope) {
                bumps.add_viewer(principal, dom);
            }
        }
    }
    for (pk, (principal, scope, _)) in prev {
        if !next.contains_key(pk) {
            for dom in overlay_domains_for_read_scope(scope) {
                bumps.add_viewer(principal, dom);
            }
        }
    }
}

pub(super) fn sql_val_as_str(v: &impromptu_store::SqlVal) -> Option<&str> {
    match v {
        impromptu_store::SqlVal::Text(s) => Some(s.as_str()),
        _ => None,
    }
}

pub(super) fn classify_silent_ops(
    st: &mut ClassifierState,
    caller: &str,
    ops: &[CommitOp],
    bumps: &mut PendingBumps,
) {
    for op in ops {
        let (table, pk_str, actor, values, silent) = match op {
            CommitOp::TablePut {
                table,
                pk,
                values,
                actor,
                silent,
            }
            | CommitOp::TablePatch {
                table,
                pk,
                fields: values,
                actor,
                silent,
            } => (table.as_str(), sql_val_as_str(pk), actor.as_str(), Some(values), *silent),
            CommitOp::TableDelete {
                table,
                pk,
                actor,
                silent,
            } => (table.as_str(), sql_val_as_str(pk), actor.as_str(), None, *silent),
            _ => continue,
        };
        if !silent {
            continue;
        }
        let tl = table.trim().to_ascii_lowercase();
        if tl == TABLE_UI_READ_MARKERS {
            let parsed = pk_str.and_then(parse_read_marker_row_pk);
            let principal = parsed
                .as_ref()
                .map(|(p, _)| p.as_str())
                .or_else(|| values.and_then(|m| m.get("principal")).and_then(sql_val_as_str))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(if !actor.is_empty() { actor } else { caller });
            let scope = parsed
                .as_ref()
                .map(|(_, s)| s.as_str())
                .or_else(|| values.and_then(|m| m.get("scope_key")).and_then(sql_val_as_str))
                .unwrap_or("");
            for dom in overlay_domains_for_read_scope(scope) {
                bumps.add_viewer(principal, dom);
            }
            if let Some(pk) = pk_str {
                if values.is_some() {
                    let next_ver = st
                        .last_read_markers
                        .get(pk)
                        .map_or(1, |(_, _, v)| v.saturating_add(1));
                    st.last_read_markers.insert(
                        pk.to_string(),
                        (principal.to_string(), scope.to_string(), next_ver),
                    );
                } else {
                    st.last_read_markers.remove(pk);
                }
            }
            continue;
        }
        if let Some(vdoms) = classify_viewer_table_op(
            &tl,
            pk_str.unwrap_or(""),
            values.and_then(|m| m.get("principal")).and_then(sql_val_as_str),
            values
                .and_then(|m| m.get("channel").or_else(|| m.get("scope_key")))
                .and_then(sql_val_as_str),
            values
                .and_then(|m| m.get("thread_id").or_else(|| m.get("thread_root_id")))
                .and_then(sql_val_as_str),
            if !actor.is_empty() { actor } else { caller },
        ) {
            for dom in vdoms.1 {
                bumps.add_viewer(&vdoms.0, dom);
            }
            continue;
        }
        // Route silent table commits through the exact same table->domain mapping as loud events
        // (`models`, `quota_*`/`usage_*`/`usage_rollup_*`, `skills`/`*_skills`, `plugins`, etc.);
        // silent internal tables (`task_dispatch_entries`, `watcher_cursors`, `usage_source_cursors`)
        // still bump 0 UI read domains.
        classify_non_viewer_table_op(st, &tl, pk_str.unwrap_or(""), bumps);
    }
}

pub(super) fn classify_viewer_table_op(
    table_lower: &str,
    pk: &str,
    val_principal: Option<&str>,
    val_scope: Option<&str>,
    val_thread: Option<&str>,
    fallback_actor: &str,
) -> Option<(String, Vec<String>)> {
    let resolve_principal = || -> Option<String> {
        if let Some((p, _)) = parse_read_marker_row_pk(pk) {
            return Some(p);
        }
        if let Some(p) = val_principal.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(p.to_string());
        }
        let fb = fallback_actor.trim();
        if is_actor_principal(fb) {
            return Some(fb.to_string());
        }
        None
    };
    let resolve_scope = || -> String {
        if let Some((_, s)) = parse_read_marker_row_pk(pk) {
            return s;
        }
        val_scope.map(str::trim).unwrap_or("").to_string()
    };
    match table_lower {
        "ui_read_markers" => {
            let p = resolve_principal()?;
            Some((p, overlay_domains_for_read_scope(&resolve_scope())))
        }
        "ui_channel_mutes" | "ui_mutes" | "ui_channel_pins" | "ui_pins" => {
            let p = resolve_principal()?;
            let mut doms = vec![CoreDomain::Channels.as_str().to_string()];
            if let Some(t) = val_thread.map(str::trim).filter(|s| !s.is_empty()) {
                doms.push(thread_domain(t));
            }
            let sc = resolve_scope();
            if let Some(t) = sc.strip_prefix("thread:") {
                doms.push(thread_domain(t));
            } else if !sc.is_empty() {
                doms.push(feed_domain(&sc));
            }
            Some((p, doms))
        }
        "ui_inbox_state" | "ui_inbox_saved" | "ui_inbox_dismissed" => {
            let p = resolve_principal()?;
            Some((p, vec![CoreDomain::Inbox.as_str().to_string()]))
        }
        "ui_user_prefs" | "ui_preferences" | "ui_prefs" => {
            let p = resolve_principal()?;
            Some((
                p,
                vec![
                    CoreDomain::Settings.as_str().to_string(),
                    CoreDomain::Shell.as_str().to_string(),
                ],
            ))
        }
        "ui_viewer_overlays" => {
            let p = resolve_principal()?;
            let sc = resolve_scope();
            let dom = if sc.is_empty() {
                CoreDomain::Shell.as_str().to_string()
            } else {
                canonicalize_overlay_domain(&sc)
            };
            Some((p, vec![dom]))
        }
        _ => None,
    }
}

/// Parses `state:<human|agent>:<id>:<key>` into `("<human|agent>:<id>", "<key>")`.
pub(super) fn parse_actor_state_node_id(id: &str) -> Option<(String, &str)> {
    let rest = id.strip_prefix("state:")?;
    let (kind, after_kind) = rest.split_once(':')?;
    if !matches!(kind, "human" | "agent") {
        return None;
    }
    let (actor_id, key) = after_kind.split_once(':')?;
    if actor_id.is_empty() || key.is_empty() {
        return None;
    }
    Some((format!("{kind}:{actor_id}"), key))
}

/// Classifies a viewer-local `state:<actor>:<key>` overlay write into `(principal, domains)`.
pub(super) fn classify_viewer_state_node(
    id: &str,
    body: Option<&Value>,
) -> Option<(String, Vec<String>)> {
    let (principal, key) = parse_actor_state_node_id(id)?;
    let kl = key.to_ascii_lowercase();
    let body_ch = body
        .and_then(|b| b.get("channel"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let body_thread = body
        .and_then(|b| b.get("thread_root_id").or_else(|| b.get("thread_id")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let extract_suffix = |prefixes: &[&str]| -> Option<String> {
        for pfx in prefixes {
            if kl == *pfx {
                return Some(String::new());
            }
            if let Some(rest) = key.get(pfx.len()..) {
                if kl.starts_with(pfx)
                    && (rest.starts_with('.') || rest.starts_with(':'))
                {
                    return Some(rest[1..].to_string());
                }
            }
        }
        None
    };

    // 1. Read-marks
    if let Some(sfx) = extract_suffix(&[
        "ui.read_marker",
        "ui.read_markers",
        "ui.read_mark",
        "ui.read_marks",
        "ui.read",
        "swarm.read_marker",
        "swarm.read_markers",
        "swarm.read_mark",
        "workbench.read_marker",
        "workbench.read_markers",
    ]) {
        let mut doms = if !sfx.is_empty() {
            overlay_domains_for_read_scope(&sfx)
        } else if let Some(ch) = body_ch {
            vec![CoreDomain::Channels.as_str().to_string(), feed_domain(ch)]
        } else {
            vec![CoreDomain::Channels.as_str().to_string()]
        };
        if let Some(t) = body_thread {
            doms.push(thread_domain(t));
        }
        return Some((principal, doms));
    }

    // 2. Channel/thread mutes & pins
    if let Some(sfx) = extract_suffix(&[
        "ui.mute",
        "ui.mutes",
        "ui.channel_mute",
        "ui.channel_mutes",
        "swarm.mute",
        "swarm.mutes",
        "workbench.mute",
        "workbench.mutes",
        "ui.pin",
        "ui.pins",
        "ui.channel_pin",
        "ui.channel_pins",
        "swarm.pin",
        "swarm.pins",
        "workbench.pin",
        "workbench.pins",
    ]) {
        let mut doms = vec![CoreDomain::Channels.as_str().to_string()];
        if let Some(ch) = body_ch {
            doms.push(feed_domain(ch));
        } else if let Some(t) = sfx.strip_prefix("thread:") {
            doms.push(thread_domain(t));
        } else if !sfx.is_empty() {
            doms.push(feed_domain(&sfx));
        }
        if let Some(t) = body_thread {
            doms.push(thread_domain(t));
        }
        return Some((principal, doms));
    }

    // 3. Saved / dismissed / snoozed viewer-local inbox state
    if extract_suffix(&[
        "ui.inbox",
        "ui.inbox_saved",
        "ui.inbox_dismissed",
        "inbox.saved",
        "inbox.dismissed",
        "inbox.snoozed",
        "inbox.muted",
        "workbench.inbox",
    ])
    .is_some()
    {
        let mut doms = vec![CoreDomain::Inbox.as_str().to_string()];
        if body
            .and_then(|b| b.get("waiting"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            doms.push(CoreDomain::Waiting.as_str().to_string());
        }
        return Some((principal, doms));
    }

    // 4. Viewer-local task pins / saved views
    if extract_suffix(&["ui.tasks", "tasks.saved", "tasks.pins", "tasks.prefs"]).is_some() {
        return Some((principal, vec![CoreDomain::Tasks.as_str().to_string()]));
    }

    // 4b. Viewer-local Chief of Staff Brief watermark / snooze / dismiss state
    if extract_suffix(&["swarm.brief"]).is_some() {
        let target = if principal == impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL {
            body.and_then(|b| b.get("viewer_principal"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|vp| !vp.is_empty() && impromptu_store::is_human_principal(vp))
                .map_or(principal, str::to_string)
        } else {
            principal
        };
        return Some((target, vec!["brief".to_string()]));
    }

    // 5. Per-user preferences
    if extract_suffix(&[
        "ui.prefs",
        "ui.pref",
        "ui.preferences",
        "ui.settings",
        "prefs",
        "preferences",
        "user.prefs",
        "user.preferences",
        "workbench.prefs",
        "workbench.preferences",
    ])
    .is_some()
    {
        return Some((
            principal,
            vec![
                CoreDomain::Settings.as_str().to_string(),
                CoreDomain::Shell.as_str().to_string(),
            ],
        ));
    }

    None
}

pub(super) fn is_dispatch_ledger_state_id(id: &str) -> bool {
    if id == STATE_TASK_DISPATCH_STATE {
        return true;
    }
    let Some(rest) = id.strip_prefix("state:") else {
        return false;
    };
    rest == STATE_TASK_DISPATCH_STATE
        || rest.ends_with(&format!(":{STATE_TASK_DISPATCH_STATE}"))
}

pub(super) fn is_dispatch_pause_state_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("state:") else {
        return false;
    };
    rest == STATE_TASK_DISPATCH_PAUSE
        || rest.ends_with(&format!(":{STATE_TASK_DISPATCH_PAUSE}"))
}

pub(super) fn is_pure_noise_node_id(id: &str) -> bool {
    id.starts_with("lock-")
        || id.starts_with("trace:")
        || id.starts_with("trace-")
        || id.starts_with("heartbeat:")
        || id.starts_with("heartbeat-")
        || id.starts_with("telemetry:")
        || id.starts_with("presence:")
        || id.starts_with("wm:")
        || id.starts_with("session:")
        || is_dispatch_ledger_state_id(id)
}

pub(super) fn event_node_id(ev: &StoreEvent) -> &str {
    ev.payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(strip_node_prefix)
        .unwrap_or_else(|| strip_node_prefix(ev.target.as_str()))
}

pub(super) fn payload_tags<'a>(payload: &'a Value, field: &str) -> Vec<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

pub(super) fn has_tag_ci(tags: &[&str], want: &str) -> bool {
    tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

pub(super) fn has_tag_prefix_ci(tags: &[&str], prefix: &str) -> bool {
    tags.iter().any(|t| {
        let tr = t.trim();
        tr.len() >= prefix.len() && tr[..prefix.len()].eq_ignore_ascii_case(prefix)
    })
}

pub(super) fn are_all_pure_noise_tags(tags: &[&str]) -> bool {
    !tags.is_empty()
        && tags.iter().all(|t| {
            let tr = t.trim();
            PURE_NOISE_TAGS.iter().any(|n| tr.eq_ignore_ascii_case(n))
        })
}

pub(super) fn extract_event_visibility(ev: &StoreEvent, tags: &[&str]) -> DeltaVisibility {
    let mut vis = DeltaVisibility::Public;
    let mut apply = |v: &str| {
        if v.eq_ignore_ascii_case("private") || v.eq_ignore_ascii_case("self") {
            let owner = ev
                .payload
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ev.actor.trim());
            if !owner.is_empty() {
                vis = DeltaVisibility::Private(owner.to_string());
            } else {
                vis = DeltaVisibility::OwnerOnly;
            }
        } else if (v.eq_ignore_ascii_case("owner_only") || v.eq_ignore_ascii_case("owner-only"))
            && matches!(vis, DeltaVisibility::Public)
        {
            vis = DeltaVisibility::OwnerOnly;
        }
    };
    for t in tags {
        let tt = t.trim();
        if tt.len() > 11 && tt[..11].eq_ignore_ascii_case("visibility:") {
            apply(tt[11..].trim());
        }
    }
    if let Some(v) = ev.payload.get("visibility").and_then(Value::as_str) {
        apply(v.trim());
    }
    if let Some(v) = ev
        .payload
        .get("body")
        .and_then(|b| b.get("visibility"))
        .and_then(Value::as_str)
    {
        apply(v.trim());
    }
    vis
}

pub(super) fn hash_agent_value(h: &mut Sha256, val: &Value, depth: usize) {
    match val {
        Value::Null => h.update(b"N"),
        Value::Bool(b) => h.update([b'B', u8::from(*b)]),
        Value::Number(n) => {
            h.update(b"D");
            let s = n.to_string();
            h.update((s.len() as u32).to_le_bytes());
            h.update(s.as_bytes());
        }
        Value::String(s) => {
            h.update(b"S");
            h.update((s.len() as u32).to_le_bytes());
            h.update(s.as_bytes());
        }
        Value::Array(arr) => {
            h.update(b"A");
            h.update((arr.len() as u32).to_le_bytes());
            for v in arr {
                hash_agent_value(h, v, depth + 1);
            }
        }
        Value::Object(map) => {
            h.update(b"O");
            // `serde_json::Map` preserves order unless sorted; collect sorted non-volatile keys.
            let mut keys: Vec<(&str, &Value)> = map
                .iter()
                .filter(|(k, _)| {
                    depth >= 2
                        || !AGENT_HEARTBEAT_ONLY_KEYS
                            .iter()
                            .any(|hk| k.eq_ignore_ascii_case(hk))
                })
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            keys.sort_by_key(|(k, _)| *k);
            h.update((keys.len() as u32).to_le_bytes());
            for (k, v) in keys {
                h.update((k.len() as u32).to_le_bytes());
                h.update(k.as_bytes());
                hash_agent_value(h, v, depth + 1);
            }
        }
    }
}

pub(super) fn extract_agent_heartbeat_ms(body: Option<&Value>) -> Option<i64> {
    let b = body?;
    for key in [
        "heartbeat_ms",
        "last_seen_ms",
        "last_heartbeat_ms",
        "updated_at_ms",
        "last_seen",
        "heartbeat_at_ms",
    ] {
        if let Some(ts) = b.get(key).and_then(Value::as_i64) {
            return Some(ts);
        }
    }
    None
}

pub(super) fn extract_agent_active_refs(body: Option<&Value>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(b) = body else {
        return out;
    };
    let mut push_val = |v: Option<&Value>| {
        if let Some(s) = v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(strip_node_prefix(s).to_string());
        }
    };
    push_val(b.get("working_on"));
    if let Some(meta) = b.get("meta") {
        for key in [
            META_ACTIVE_THREAD,
            META_ACTIVE_NODE,
            META_FORK_ORIGIN_THREAD,
            META_ORIGIN_THREAD_ID,
            "fork_origin_node",
        ] {
            push_val(meta.get(key));
        }
        if let Some(arr) = meta.get(META_ACTIVE_NODES).and_then(Value::as_array) {
            for v in arr {
                push_val(Some(v));
            }
        }
    }
    out
}

pub(super) fn build_agent_track<S: AsRef<str>>(
    id: &str,
    tags: &[S],
    body: Option<&Value>,
    fallback_updated_ms: i64,
    order: u64,
) -> AgentTrackEntry {
    let mut norm_tags: Vec<String> = tags
        .iter()
        .map(|t| t.as_ref().trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty() && !matches!(t.as_str(), "heartbeat" | "agent_heartbeat"))
        .collect();
    norm_tags.sort();
    norm_tags.dedup();
    let mut h = Sha256::new();
    h.update(b"imp-agent-status-v1\0");
    h.update((norm_tags.len() as u32).to_le_bytes());
    for t in &norm_tags {
        h.update((t.len() as u32).to_le_bytes());
        h.update(t.as_bytes());
    }
    if let Some(b) = body {
        hash_agent_value(&mut h, b, 0);
    } else {
        h.update(b"OMITTED");
    }
    let digest_bytes = h.finalize();
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&digest_bytes[..8]);
    let offline = norm_tags
        .iter()
        .any(|t| t == TAG_OFFLINE || t == "retired" || t.starts_with("retired:"))
        || body.and_then(|b| b.get("offline")).and_then(Value::as_bool) == Some(true);
    let ephemeral = impromptu_swarm::is_task_dispatch_worker_id(id)
        || norm_tags
            .iter()
            .any(|t| t == "ephemeral" || t.starts_with("ephemeral_for:"))
        || body
            .and_then(|b| b.get("meta"))
            .and_then(|m| m.get("ephemeral"))
            .and_then(Value::as_bool)
            == Some(true);
    let hb = if offline {
        None
    } else {
        extract_agent_heartbeat_ms(body)
            .filter(|&ts| ts > 0)
            .or_else(|| (fallback_updated_ms > 0).then_some(fallback_updated_ms))
    };
    AgentTrackEntry {
        status_digest: u64::from_le_bytes(arr),
        active_refs: extract_agent_active_refs(body),
        last_heartbeat_ms: hb,
        ephemeral,
        marked_stale: false,
        marked_retired: false,
        order,
    }
}

pub(super) fn small_hash(tag: &[u8], f: impl FnOnce(&mut Sha256)) -> u64 {
    let mut h = Sha256::new();
    h.update(tag);
    f(&mut h);
    let d = h.finalize();
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&d[..8]);
    u64::from_le_bytes(arr)
}

pub(super) fn hash_opt_json(h: &mut Sha256, v: Option<&Value>) {
    match v {
        None | Some(Value::Null) => h.update(b"\0"),
        Some(val) => {
            let s = val.to_string();
            h.update((s.len() as u32).to_le_bytes());
            h.update(s.as_bytes());
        }
    }
}

pub(super) fn build_task_track<S: AsRef<str>>(
    tags: &[S],
    body: Option<&Value>,
    order: u64,
) -> TaskTrackEntry {
    let mut owner_tags = Vec::new();
    let mut review_tags = Vec::new();
    let mut ask_tags = Vec::new();
    let mut has_waiting = false;
    let mut has_attention = false;
    let mut in_review_or_blocked = false;
    let mut is_proposal_or_review = false;

    for raw in tags {
        let tl = raw.as_ref().trim().to_ascii_lowercase();
        if tl.starts_with(WAITING_TAG_PREFIX) {
            has_waiting = true;
            ask_tags.push(tl);
        } else if tl.starts_with("owner:") || tl.starts_with("assignee:") {
            owner_tags.push(tl);
        } else if tl == TAG_REVIEW
            || tl.starts_with("review:")
            || tl.starts_with("reviewer:")
            || tl == "status:in_review"
            || tl == "status:review"
            || tl == "status:approved"
            || tl == "status:changes_requested"
        {
            if matches!(tl.as_str(), "status:in_review" | "status:review") {
                in_review_or_blocked = true;
            }
            if tl == TAG_REVIEW {
                is_proposal_or_review = true;
            }
            review_tags.push(tl);
        } else if tl == TAG_TASK_PROPOSAL {
            is_proposal_or_review = true;
        } else if tl.starts_with("attention:")
            || tl == INBOX_NODE_KIND
            || tl == "ask"
            || tl.starts_with("ask:")
            || tl == "needs_decision"
            || tl == "needs_input"
            || tl == "status:needs_input"
            || tl == "status:waiting"
            || tl == "status:blocked"
        {
            has_attention = true;
            if matches!(
                tl.as_str(),
                "status:needs_input" | "status:waiting" | "status:blocked"
            ) {
                in_review_or_blocked = true;
            }
            ask_tags.push(tl);
        }
    }
    owner_tags.sort();
    review_tags.sort();
    ask_tags.sort();

    let body_status = body
        .and_then(|b| b.get("status"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        body_status.as_str(),
        "in_review" | "review" | "blocked" | "needs_input" | "waiting"
    ) {
        in_review_or_blocked = true;
    }

    let owner_hash = small_hash(b"own\0", |h| {
        for t in &owner_tags {
            h.update(t.as_bytes());
            h.update(b"\0");
        }
        if let Some(b) = body {
            hash_opt_json(h, b.get("owner"));
            hash_opt_json(h, b.get("assignee"));
        }
    });
    let review_hash = small_hash(b"rev\0", |h| {
        for t in &review_tags {
            h.update(t.as_bytes());
            h.update(b"\0");
        }
        if matches!(
            body_status.as_str(),
            "in_review" | "review" | "approved" | "changes_requested"
        ) {
            h.update(body_status.as_bytes());
        }
        if let Some(b) = body {
            hash_opt_json(h, b.get("reviewers"));
            hash_opt_json(h, b.get("reviews"));
            hash_opt_json(h, b.get("verdict"));
            hash_opt_json(h, b.get("review_state"));
            hash_opt_json(h, b.get("required_approvals"));
        }
    });
    let body_has_ask = body.is_some_and(|b| {
        b.get("ask").is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
            || b.get("needs_decision")
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
            || b.get("question")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            || b.get("waiting_on")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
    });
    let ask_hash = small_hash(b"ask\0", |h| {
        for t in &ask_tags {
            h.update(t.as_bytes());
            h.update(b"\0");
        }
        if matches!(body_status.as_str(), "blocked" | "needs_input" | "waiting") {
            h.update(body_status.as_bytes());
        }
        if let Some(b) = body {
            hash_opt_json(h, b.get("ask"));
            hash_opt_json(h, b.get("needs_decision"));
            hash_opt_json(h, b.get("question"));
            hash_opt_json(h, b.get("waiting_on"));
            hash_opt_json(h, b.get("attention"));
        }
    });
    let empty_owner = small_hash(b"own\0", |h| {
        hash_opt_json(h, None);
        hash_opt_json(h, None);
    });
    let empty_review = small_hash(b"rev\0", |h| {
        for _ in 0..5 {
            hash_opt_json(h, None);
        }
    });
    let has_inbox_presence = has_waiting
        || has_attention
        || in_review_or_blocked
        || is_proposal_or_review
        || body_has_ask
        || review_hash != empty_review;
    let _ = empty_owner;
    TaskTrackEntry {
        owner_hash,
        review_hash,
        ask_hash,
        has_waiting: has_waiting || body_has_ask,
        has_inbox_presence,
        order,
    }
}

pub(super) fn empty_task_track() -> TaskTrackEntry {
    let empty: [&str; 0] = [];
    let empty_body = Value::Object(serde_json::Map::new());
    build_task_track(&empty, Some(&empty_body), 0)
}

pub(super) fn insert_bounded<V>(
    map: &mut HashMap<String, V>,
    cap: usize,
    key: String,
    val: V,
    order_of: fn(&V) -> u64,
) {
    if !map.contains_key(&key) && map.len() >= cap {
        if let Some(victim) = map
            .iter()
            .min_by_key(|(_, v)| order_of(v))
            .map(|(k, _)| k.clone())
        {
            map.remove(&victim);
        }
    }
    map.insert(key, val);
}

pub(super) fn text_has_at_mention(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'@' || i + 1 >= bytes.len() {
            continue;
        }
        let prev_ok = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || matches!(bytes[i - 1], b'_' | b'.' | b'-' | b'+'));
        let next = bytes[i + 1];
        if prev_ok && (next.is_ascii_alphabetic() || next == b'_') {
            return true;
        }
    }
    false
}

pub(super) fn message_has_mention_or_ask(tags: &[&str], body: Option<&Value>) -> bool {
    if has_tag_prefix_ci(tags, WAITING_TAG_PREFIX)
        || has_tag_prefix_ci(tags, "mention:")
        || has_tag_prefix_ci(tags, "mentions:")
        || has_tag_prefix_ci(tags, "attention:")
        || has_tag_prefix_ci(tags, "ask:")
        || has_tag_ci(tags, "ask")
        || has_tag_ci(tags, "question")
        || has_tag_ci(tags, "needs_decision")
        || has_tag_ci(tags, "needs_input")
        || has_tag_ci(tags, INBOX_NODE_KIND)
    {
        return true;
    }
    let Some(b) = body else {
        return false;
    };
    if b.get("mentions")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
        || b.get("agents_to_notify")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        || b.get("waiting_on")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        || b.get("ask").is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        || b.get("needs_decision")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
    {
        return true;
    }
    for key in ["text", "body", "content", "markdown", "message"] {
        if let Some(txt) = b.get(key).and_then(Value::as_str) {
            if text_has_at_mention(txt) {
                return true;
            }
        }
    }
    false
}

pub(super) fn extract_message_channels(tags: &[&str], body: Option<&Value>) -> (BTreeSet<String>, bool) {
    let mut out = BTreeSet::new();
    for t in tags {
        let tl = t.trim().to_ascii_lowercase();
        if let Some(ch) = tl.strip_prefix("channel:") {
            let norm = normalize_requested_channel(ch);
            if !norm.is_empty() {
                out.insert(norm);
            }
        }
    }
    if out.is_empty() {
        if let Some(ch) = body.and_then(|b| b.get("channel")).and_then(Value::as_str) {
            let norm = normalize_requested_channel(ch);
            if !norm.is_empty() {
                out.insert(norm);
            }
        }
    }
    if out.is_empty() {
        out.insert(MAIN_CHANNEL.to_string());
        (out, false)
    } else {
        (out, true)
    }
}

pub(super) fn extract_message_reply_target(body: Option<&Value>) -> Option<String> {
    let b = body?;
    for key in [
        "thread_root_id",
        "thread_id",
        "threadId",
        "replies_to",
        "replyTo",
        "parent_id",
        "parentId",
    ] {
        if let Some(r) = b
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(strip_node_prefix(r).to_string());
        }
    }
    None
}

pub(super) fn resolve_channel_id_from_node(id: &str, tags: &[&str], body: Option<&Value>) -> Option<String> {
    if let Some(cid) = body
        .and_then(|b| b.get("id").or_else(|| b.get("channel")).or_else(|| b.get("name")))
        .and_then(Value::as_str)
    {
        let norm = normalize_requested_channel(cid);
        if !norm.is_empty() {
            return Some(norm);
        }
    }
    for t in tags {
        let tl = t.trim().to_ascii_lowercase();
        if let Some(ch) = tl.strip_prefix("channel:") {
            let norm = normalize_requested_channel(ch);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    for pfx in ["channel:user:", "channel:plugin:", "channel:", "user_channel:", "plugin_channel:"] {
        if let Some(rest) = id.strip_prefix(pfx) {
            let norm = normalize_requested_channel(rest);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    None
}

pub(super) fn bump_message_ref(st: &ClassifierState, node_id: &str, bumps: &mut PendingBumps) {
    if let Some(msg) = st.messages.get(node_id) {
        for ch in &msg.channels {
            bumps.add_feed(ch);
            if ch != MAIN_CHANNEL && !st.is_registered_channel(ch) {
                bumps.add_feed(MAIN_CHANNEL);
            }
        }
        if let Some(ref root) = msg.reply_root {
            bumps.add_thread(root);
        }
    }
}

pub(super) fn is_flywheel_state_id(id: &str) -> bool {
    if id.starts_with("flywheel_binding:")
        || id.starts_with("flywheel_health_snapshot:")
        || id.starts_with("flywheel:")
        || id.starts_with("flywheel_")
    {
        return true;
    }
    let Some(rest) = id.strip_prefix("state:") else {
        return false;
    };
    if is_dispatch_ledger_state_id(id) {
        return false;
    }
    let key = rest.rsplit(':').next().unwrap_or(rest);
    rest.starts_with("flywheel")
        || rest.contains(":flywheel")
        || key.starts_with("flywheel.")
        || key.contains("flywheel")
        || key.contains("merge_train")
        || key.contains("promote_train")
        || is_dispatch_pause_state_id(id)
}

pub(super) fn is_tasks_state_id(id: &str) -> bool {
    if id == TASKS_DAG_EPOCH_NODE_ID || id.starts_with("flywheel_binding:") {
        return true;
    }
    let Some(rest) = id.strip_prefix("state:") else {
        return false;
    };
    if is_dispatch_ledger_state_id(id) || is_dispatch_pause_state_id(id) {
        return false;
    }
    let key = rest.rsplit(':').next().unwrap_or(rest);
    rest.starts_with("tasks")
        || rest.contains(":tasks")
        || key.starts_with("tasks.")
        || key.contains("merge_train")
        || key.contains("promote_train")
        || rest.starts_with("flywheel:")
        || key.starts_with("flywheel.")
}

pub(super) fn classify_event_into(st: &mut ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    // Scope any payload visibility strictly to the single event being classified so consecutive
    // events in a multi-op batch never cross-leak or suppress each other's `DomainRevDelta`.
    bumps.set_event_vis(DeltaVisibility::Public);
    classify_event_inner(st, ev, bumps);
    bumps.set_event_vis(DeltaVisibility::Public);
}

fn classify_event_inner(st: &mut ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    let kind = ev.kind.as_str();

    // 1. Table mutations
    if kind == StoreEventKind::TablePut.as_str()
        || kind == StoreEventKind::TablePatch.as_str()
        || kind == StoreEventKind::TableDeleted.as_str()
    {
        classify_table_event(st, ev, bumps);
        return;
    }

    // 2. Edge mutations
    if kind == StoreEventKind::EdgePut.as_str() || kind == StoreEventKind::EdgeDeleted.as_str() {
        classify_edge_event(st, ev, kind == StoreEventKind::EdgeDeleted.as_str(), bumps);
        return;
    }

    // 3. Node mutations
    if kind == StoreEventKind::NodePut.as_str()
        || kind == StoreEventKind::NodeTagsAdded.as_str()
        || kind == StoreEventKind::NodeTagsRemoved.as_str()
    {
        classify_node_upsert_event(st, ev, bumps);
        return;
    }

    if kind == StoreEventKind::NodeDeleted.as_str() {
        bumps.set_event_vis(extract_event_visibility(ev, &[]));
        classify_node_delete_event(st, ev, bumps);
        return;
    }

    // 4. Custom emitted events
    bumps.set_event_vis(extract_event_visibility(ev, &[]));
    classify_custom_event(st, ev, bumps);
}

fn is_noise_table(tl: &str) -> bool {
    tl == TABLE_TASK_DISPATCH_ENTRIES
        || matches!(
            tl,
            "watcher_cursors"
                | "usage_cursors"
                | "usage_source_cursors"
                | "op_status"
                | "commit_dedupe"
                | "trace_events"
                | "trace_spans"
                | "traces"
                | "heartbeats"
                | "agent_heartbeats"
                | "dispatch_ledger"
        )
}

pub(super) fn classify_non_viewer_table_op(
    st: &ClassifierState,
    tl: &str,
    pk: &str,
    bumps: &mut PendingBumps,
) {
    if tl.is_empty() || is_noise_table(tl) {
        return;
    }
    match tl {
        "config" | "plugins" | "skills" | "skill_paths" | "role_skills" | "agent_skills"
        | "tool_grants" | "elevations" | "watched_paths" => {
            bumps.add_config_bundle();
            if tl == "plugins" {
                bumps.add_core(CoreDomain::Channels);
            }
            if matches!(tl, "skills" | "skill_paths" | "agent_skills" | "role_skills") {
                bumps.add_core(CoreDomain::Agents);
            }
            if matches!(tl, "tool_grants" | "elevations") {
                bumps.add_core(CoreDomain::Agents);
                bumps.add_core(CoreDomain::Waiting);
                bumps.add_core(CoreDomain::Inbox);
                bumps.add_core(CoreDomain::Tasks);
            }
        }
        "channel_acls" => {
            bumps.add_config_bundle();
            bumps.add_core(CoreDomain::Channels);
            bumps.add_core(CoreDomain::Inbox);
        }
        "models" | "catalog" => {
            bumps.add_core(CoreDomain::Models);
        }
        "model_providers" => {
            bumps.add_core(CoreDomain::Models);
            bumps.add_core(CoreDomain::Settings);
        }
        "quota_profiles"
        | "quota_snapshots"
        | "usage"
        | "usage_events"
        | "usage_rollup_1m"
        | "usage_rollup_1h"
        | "usage_rollup_1d" => {
            bumps.add_core(CoreDomain::Quota);
        }
        "ui_blobs" | "ui_blobs_b64" => {
            bumps.add_core(CoreDomain::Attachments);
        }
        "agents" => {
            bumps.add_core(CoreDomain::Agents);
        }
        t if t.eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) => {
            if let Some((msg_id, _, _)) = parse_reaction_row_pk(pk) {
                if st.messages.contains_key(&msg_id) {
                    bump_message_ref(st, &msg_id, bumps);
                } else {
                    bumps.add_thread(&msg_id);
                    bumps.add_feed(MAIN_CHANNEL);
                    for ch in &st.registered_plugin_channels {
                        bumps.add_feed(ch);
                    }
                    for ch in &st.registered_user_channels {
                        bumps.add_feed(ch);
                    }
                }
            }
        }
        "reaction_catalog" => {
            bumps.add_core(CoreDomain::Channels);
        }
        "tag_catalog" | "tags" => {
            bumps.add_core(CoreDomain::Tags);
        }
        "flywheel_triage" | "flywheel_state" | "flywheel_bindings" => {
            bumps.add_core(CoreDomain::Flywheel);
            bumps.add_core(CoreDomain::Tasks);
        }
        _ if tl.starts_with("plugin_") => {
            if let Some(rest) = tl.strip_prefix("plugin_") {
                let (plug, scope) = rest.split_once('_').unwrap_or((rest, "table"));
                bumps.add_plugin_scope(plug, scope);
            }
        }
        _ => {}
    }
}

pub(super) fn classify_table_event(st: &ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    let tl = ev
        .payload
        .get("table")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if tl.is_empty() || is_noise_table(&tl) {
        return;
    }
    let pk = ev.payload.get("pk").and_then(Value::as_str).unwrap_or("");
    let vals = ev.payload.get("values");
    if let Some((principal, vdoms)) = classify_viewer_table_op(
        &tl,
        pk,
        vals.and_then(|v| v.get("principal")).and_then(Value::as_str),
        vals.and_then(|v| v.get("channel").or_else(|| v.get("scope_key")))
            .and_then(Value::as_str),
        vals.and_then(|v| v.get("thread_id").or_else(|| v.get("thread_root_id")))
            .and_then(Value::as_str),
        ev.actor.as_str(),
    ) {
        for dom in vdoms {
            bumps.add_viewer(&principal, dom);
        }
        return;
    }
    classify_non_viewer_table_op(st, &tl, pk, bumps);
}

pub(super) fn classify_edge_event(
    st: &mut ClassifierState,
    ev: &StoreEvent,
    is_delete: bool,
    bumps: &mut PendingBumps,
) {
    let src = ev
        .payload
        .get("src")
        .and_then(Value::as_str)
        .map(strip_node_prefix)
        .unwrap_or("");
    let dst = ev
        .payload
        .get("dst")
        .and_then(Value::as_str)
        .map(strip_node_prefix)
        .unwrap_or("");
    let edge_kind = ev
        .payload
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if ALL_REPLY_EDGE_KINDS.contains(&edge_kind) {
        if is_diff_node_id(src) || is_diff_node_id(dst) {
            bumps.add_core(CoreDomain::Diff);
        }
        if !dst.is_empty() {
            let root = st
                .messages
                .get(dst)
                .and_then(|m| m.reply_root.clone())
                .unwrap_or_else(|| dst.to_string());
            bumps.add_thread(&root);
            if root != dst {
                bumps.add_thread(dst);
            }
            // Keep parent channel feed fresh (`reply_count` / `reply_summaries` on root `r`).
            bump_message_ref(st, &root, bumps);
            if !src.is_empty() {
                if let Some(src_msg) = st.messages.get_mut(src) {
                    if is_delete {
                        // Deleting a reply edge can promote `src` back into a channel root.
                        let chs = src_msg.channels.clone();
                        src_msg.reply_root = None;
                        for ch in chs {
                            bumps.add_feed(&ch);
                        }
                    } else {
                        src_msg.reply_root = Some(root);
                    }
                } else if !is_delete {
                    let order = st.next_order();
                    insert_bounded(
                        &mut st.messages,
                        MAX_TRACKED_MESSAGES,
                        src.to_string(),
                        MsgTrackEntry {
                            channels: BTreeSet::new(),
                            explicit_channel: false,
                            reply_root: Some(root),
                            has_waiting: false,
                            order,
                        },
                        |m| m.order,
                    );
                }
            }
        }
        return;
    }

    if FORK_EDGE_KINDS.contains(&edge_kind) {
        bumps.add_core(CoreDomain::Threads);
        if !src.is_empty() {
            bumps.add_thread(src);
            bump_message_ref(st, src, bumps);
        }
        if !dst.is_empty() {
            bumps.add_thread(dst);
            bump_message_ref(st, dst, bumps);
        }
        return;
    }

    if edge_kind == EDGE_KIND_WORKING_ON {
        if !dst.is_empty() {
            if st.tasks.contains_key(dst) || dst.starts_with("task") {
                bumps.add_core(CoreDomain::Tasks);
            }
            bump_message_ref(st, dst, bumps);
        }
        return;
    }

    if is_diff_node_id(src) || is_diff_node_id(dst) {
        bumps.add_core(CoreDomain::Diff);
    }
    if is_view_node_id(src)
        || is_view_node_id(dst)
        || matches!(
            edge_kind,
            "instance_of"
                | "revision_of"
                | "owned_by_class"
                | "placed_in"
                | "follows_selection"
                | "owns_trigger"
                | "annotates"
        )
    {
        bumps.add_core(CoreDomain::Views);
    }
    if TASK_EDGE_KINDS.contains(&edge_kind)
        || st.tasks.contains_key(src)
        || st.tasks.contains_key(dst)
    {
        bumps.add_core(CoreDomain::Tasks);
        if matches!(edge_kind, "inbox_for" | "reviews" | "assigned_to") {
            bumps.add_core(CoreDomain::Inbox);
        }
        if matches!(edge_kind, "blocks" | "blocked_by" | "depends_on") {
            bumps.add_core(CoreDomain::Flywheel);
        }
        return;
    }

    // Ignore internal heartbeat/trace/lock edges; handle attachment/message edges if touching a post.
    if is_pure_noise_node_id(src) || is_pure_noise_node_id(dst) {
        return;
    }
    if !src.is_empty() {
        bump_message_ref(st, src, bumps);
    }
    if !dst.is_empty() {
        bump_message_ref(st, dst, bumps);
    }
    if src.starts_with("blob:") || dst.starts_with("blob:") || edge_kind == "attached_to" {
        let actor = ev.actor.trim();
        if !actor.is_empty() && actor != "store" {
            bumps.add_viewer(actor, CoreDomain::Attachments.as_str());
        } else {
            bumps.add_core(CoreDomain::Attachments);
        }
    }
}

pub(super) fn classify_node_upsert_event(st: &mut ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    let kind = ev.kind.as_str();
    let is_put = kind == StoreEventKind::NodePut.as_str();
    let is_tag_mut = !is_put;
    let id = event_node_id(ev);
    let tags = payload_tags(&ev.payload, "tags");
    let delta = if is_tag_mut {
        payload_tags(&ev.payload, "delta")
    } else {
        Vec::new()
    };
    let body_omitted = ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true);
    let body = if is_put && !body_omitted {
        ev.payload.get("body")
    } else {
        None
    };

    bumps.set_event_vis(extract_event_visibility(ev, &tags));

    let has_either = |want: &str| has_tag_ci(&tags, want) || has_tag_ci(&delta, want);
    let has_prefix_either =
        |pfx: &str| has_tag_prefix_ci(&tags, pfx) || has_tag_prefix_ci(&delta, pfx);

    // 1. Viewer-local overlay `state:<actor>:<key>` nodes -> bump ONLY viewer overlay, 0 global.
    if id.starts_with("state:") {
        if let Some((principal, vdoms)) = classify_viewer_state_node(id, body) {
            for dom in vdoms {
                bumps.add_viewer(&principal, dom);
            }
            return;
        }
    }

    // 2. Dispatch ledger & pure noise nodes (unless carrying an explicit task/inbox/wait/message tag).
    let has_domain_tag = has_either(TAG_TASK)
        || has_either(TAG_GOAL)
        || has_either(TAG_TASK_PROPOSAL)
        || has_either(TAG_REVIEW)
        || has_either(INBOX_NODE_KIND)
        || has_either(MESSAGE_TAG)
        || has_either("post")
        || has_either(TAG_PLUGIN_CHANNEL)
        || has_either(TAG_USER_CHANNEL)
        || has_prefix_either(WAITING_TAG_PREFIX);

    if is_dispatch_ledger_state_id(id) && !has_domain_tag {
        return;
    }
    if (is_pure_noise_node_id(id) || are_all_pure_noise_tags(&tags)) && !has_domain_tag {
        return;
    }

    // 3. Explicit `plugin:<name>:<scope>` state/node writes.
    if let Some(rest) = id.strip_prefix("plugin:") {
        if let Some((plug, scope)) = rest.split_once(':') {
            let clean_scope = scope.split(':').next().unwrap_or(scope);
            bumps.add_plugin_scope(plug, clean_scope);
            return;
        }
    }

    // 4. Scoped `state:*` nodes: ignore internal cursors/ledgers unless tied to a UI read domain.
    if id.starts_with("state:") && !has_domain_tag {
        if has_either(TAG_SWARM_WAKE) || id.contains("swarm.attention.wake.") {
            // Per-message delivery wake updates message activity badges on that message's channel.
            if let Some((_, msg_id)) = id.rsplit_once("swarm.attention.wake.") {
                bump_message_ref(st, msg_id, bumps);
            }
            return;
        }
        let fly = is_flywheel_state_id(id);
        let tsk = is_tasks_state_id(id);
        if fly {
            bumps.add_core(CoreDomain::Flywheel);
        }
        if tsk {
            bumps.add_core(CoreDomain::Tasks);
        }
        if let Some(rest) = id.strip_prefix("state:") {
            let key = rest.rsplit(':').next().unwrap_or(rest);
            if key.starts_with("config.") || key.starts_with("settings.") || key.starts_with("plugins.")
            {
                bumps.add_config_bundle();
            } else if key.starts_with("models.") {
                bumps.add_core(CoreDomain::Models);
            } else if key.starts_with("shell_registry_rev") || key == "shell.registry" {
                bumps.add_core(CoreDomain::Shell);
            }
        }
        return;
    }

    // 5. Blob / attachment nodes -> owner-scoped `viewer:<owner>:attachments` when owner is
    //    present so one viewer's upload invalidates their own `/api/attachments/recent` without
    //    busting other viewers' ETags; falls back to global `attachments` when owner is absent.
    if (id.starts_with("blob:") || has_either("blob_ref") || has_either("attachment"))
        && !has_domain_tag
    {
        let blob_owner = ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|o| !o.is_empty() && *o != "store")
            .or_else(|| Some(ev.actor.trim()).filter(|a| !a.is_empty() && *a != "store"));
        if let Some(own) = blob_owner {
            bumps.add_viewer(own, CoreDomain::Attachments.as_str());
        } else {
            bumps.add_core(CoreDomain::Attachments);
        }
        bumps.blob_fs_sync = true;
        return;
    }

    // 6. Agent actor nodes -> bump `agents` ONLY on semantic status transitions, NEVER on
    //    timestamp-only heartbeats.
    let is_agent_node = !has_domain_tag
        && (id.starts_with("agent:")
            || has_either(TAG_AGENT)
            || (has_either(TAG_ACTOR) && !id.starts_with("human:")));
    if is_agent_node {
        bumps.agents_touched = true;
        let order = st.next_order();
        if is_tag_mut || body_omitted {
            let mut next = build_agent_track(id, &tags, None, ev.created_at, order);
            let prev_refs = st
                .agents
                .get(id)
                .map(|a| {
                    if let Some(hb) = a.last_heartbeat_ms {
                        next.last_heartbeat_ms.get_or_insert(hb);
                    }
                    a.active_refs.clone()
                })
                .unwrap_or_default();
            insert_bounded(&mut st.agents, MAX_TRACKED_AGENTS, id.to_string(), next, |a| a.order);
            bumps.add_core(CoreDomain::Agents);
            if st.watched_stalled_actors.contains(id) {
                bumps.stalled_actor = true;
            }
            for r in prev_refs {
                bump_message_ref(st, &r, bumps);
            }
            return;
        }
        let mut next = build_agent_track(id, &tags, body, ev.created_at, order);
        if let (Some(ss), Some(hb)) = (st.stale_after_secs.filter(|&s| s > 0), next.last_heartbeat_ms) {
            let now_ms = epoch_now_ms();
            next.marked_stale = agent_stale_at_ms(hb, ss).is_some_and(|at| now_ms >= at);
            next.marked_retired = next.ephemeral
                && agent_ephemeral_retire_at_ms(hb, ss).is_some_and(|at| now_ms >= at);
        }
        let (changed, changed_refs) = match st.agents.get_mut(id) {
            Some(prev) => {
                if prev.status_digest == next.status_digest
                    && prev.marked_stale == next.marked_stale
                    && prev.marked_retired == next.marked_retired
                {
                    // Pure timestamp-only heartbeat: refresh liveness horizon & order, bump ZERO domains.
                    if next.last_heartbeat_ms.is_some() {
                        prev.last_heartbeat_ms = next.last_heartbeat_ms;
                    }
                    prev.order = order;
                    (false, Vec::new())
                } else {
                    let mut refs: Vec<String> =
                        prev.active_refs.symmetric_difference(&next.active_refs).cloned().collect();
                    refs.extend(next.active_refs.iter().cloned());
                    *prev = next;
                    (true, refs)
                }
            }
            None => {
                let refs: Vec<String> = next.active_refs.iter().cloned().collect();
                insert_bounded(
                    &mut st.agents,
                    MAX_TRACKED_AGENTS,
                    id.to_string(),
                    next,
                    |a| a.order,
                );
                (true, refs)
            }
        };
        if changed {
            bumps.add_core(CoreDomain::Agents);
            if st.watched_stalled_actors.contains(id) {
                bumps.stalled_actor = true;
            }
            for r in changed_refs {
                bump_message_ref(st, &r, bumps);
            }
        }
        return;
    }

    // 7. Channel registry nodes (`plugin_channel`, `user_channel`).
    if has_either(TAG_PLUGIN_CHANNEL) || has_either(TAG_USER_CHANNEL) {
        let is_plugin_ch = has_either(TAG_PLUGIN_CHANNEL);
        bumps.add_core(CoreDomain::Channels);
        bumps.add_core(CoreDomain::Shell);
        bumps.channel_registry = true;
        bumps.add_feed(MAIN_CHANNEL);
        if let Some(cid) = resolve_channel_id_from_node(id, &tags, body) {
            if is_plugin_ch {
                st.registered_plugin_channels.insert(cid.clone());
            } else {
                st.registered_user_channels.insert(cid.clone());
            }
            st.channel_nodes.insert(id.to_string(), cid.clone());
            bumps.add_feed(&cid);
        }
        if is_plugin_ch {
            bumps.add_core(CoreDomain::Plugins);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }

    // 8. Standalone `inbox` items (approvals, decisions, input requests, digests).
    let is_task_like = has_either(TAG_TASK)
        || has_either(TAG_GOAL)
        || has_either(TAG_TASK_PROPOSAL)
        || has_either(TAG_REVIEW)
        || id == TASKS_DAG_EPOCH_NODE_ID
        || st.tasks.contains_key(id);
    if (has_either(INBOX_NODE_KIND) || id.starts_with("inbox:") || id.starts_with("inbox-"))
        && !is_task_like
    {
        bumps.add_core(CoreDomain::Inbox);
        bumps.add_core(CoreDomain::Tasks);
        if has_prefix_either(WAITING_TAG_PREFIX)
            || body
                .and_then(|b| b.get("waiting_on"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        {
            bumps.add_core(CoreDomain::Waiting);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }

    // 9. Task / goal / proposal / review commits -> `tasks` (+ `inbox`/`waiting` on ownership,
    //    review, ask, or waiting transitions).
    if is_task_like {
        bumps.add_core(CoreDomain::Tasks);
        bumps.add_core(CoreDomain::Flywheel);
        bumps.add_core(CoreDomain::Tags);
        let order = st.next_order();
        let next = build_task_track(&tags, body, order);
        let baseline = empty_task_track();
        let prev = st.tasks.get(id).unwrap_or(&baseline);
        let owner_changed = prev.owner_hash != next.owner_hash;
        let review_changed = prev.review_hash != next.review_hash;
        let ask_changed = prev.ask_hash != next.ask_hash;
        let wait_touched = prev.has_waiting || next.has_waiting || has_prefix_either(WAITING_TAG_PREFIX);
        let inbox_touched = prev.has_inbox_presence
            || next.has_inbox_presence
            || owner_changed
            || review_changed
            || ask_changed
            || (is_tag_mut
                && (has_prefix_either("owner:")
                    || has_prefix_either("assignee:")
                    || has_prefix_either("review")
                    || has_prefix_either("attention:")
                    || has_prefix_either("ask")))
            || body_omitted;
        if inbox_touched {
            bumps.add_core(CoreDomain::Inbox);
        }
        if wait_touched || owner_changed || review_changed || ask_changed || body_omitted {
            bumps.add_core(CoreDomain::Waiting);
        }
        if id != TASKS_DAG_EPOCH_NODE_ID {
            if is_tag_mut {
                // Preserve prior body-derived hashes on tag-only mutations if already tracked.
                if let Some(existing) = st.tasks.get_mut(id) {
                    existing.has_waiting = next.has_waiting;
                    existing.has_inbox_presence |= next.has_inbox_presence;
                    existing.order = order;
                } else {
                    insert_bounded(&mut st.tasks, MAX_TRACKED_TASKS, id.to_string(), next, |t| t.order);
                }
            } else {
                insert_bounded(&mut st.tasks, MAX_TRACKED_TASKS, id.to_string(), next, |t| t.order);
            }
        }
        return;
    }

    // 10. Flywheel nodes (bindings, health snapshots, triage, friction/idea).
    if is_flywheel_state_id(id)
        || has_either("flywheel_binding")
        || has_either("flywheel_health_snapshot")
        || has_either("flywheel_triage")
        || has_prefix_either("flywheel:")
    {
        bumps.add_core(CoreDomain::Flywheel);
        if id.starts_with("flywheel_binding:") || has_either("flywheel_binding") {
            bumps.add_core(CoreDomain::Tasks);
        }
        if has_prefix_either(WAITING_TAG_PREFIX) {
            bumps.add_core(CoreDomain::Waiting);
            bumps.add_core(CoreDomain::Inbox);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }

    // 11. Diff review & ViewSpec / MVP page nodes.
    if has_either(impromptu_swarm::BRANCH_TAG) {
        bumps.add_core(CoreDomain::Threads);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if is_diff_node_id(id)
        || has_prefix_either("diff:")
        || [
            "diff_snapshot",
            "diff_review",
            "diff_comment",
            "diff_tour",
            "diff_progress",
        ]
        .iter()
        .any(|t| has_either(t))
    {
        bumps.add_core(CoreDomain::Diff);
        if has_prefix_either(WAITING_TAG_PREFIX) {
            bumps.add_core(CoreDomain::Waiting);
            bumps.add_core(CoreDomain::Inbox);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if is_view_node_id(id)
        || has_prefix_either("view:")
        || has_prefix_either("view_data_orphaned:")
        || [
            "view_class",
            "view_revision",
            "view_instance",
            "view_record",
            "view_annotation",
            "view_saved_filter",
            "view_rollup",
            "view_deletion_journal",
            "mvp_page",
        ]
        .iter()
        .any(|t| has_either(t))
    {
        bumps.add_core(CoreDomain::Views);
        if has_either("mvp_page") || id.starts_with("mvp_page:") {
            bumps.add_core(CoreDomain::Shell);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }

    // 12. Config / settings / plugin / model nodes.
    if has_either("config") || has_either("settings") || has_either("plugin") || id.starts_with("config:") {
        bumps.add_config_bundle();
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if has_either("model") || id.starts_with("model:") {
        bumps.add_core(CoreDomain::Models);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if has_either(impromptu_swarm::BRIEF_NOTE_NODE_KIND) {
        bumps.add_plugin_scope("swarm", "brief");
        bumps.add_core(CoreDomain::Tags);
        return;
    }

    // 13. Channel `c` message / post commits -> `feed:c` + `channels` (+ `inbox`/`waiting` on
    //     mentions/asks, + `thread:r` if reply).
    let has_non_post = tags.iter().any(|t| {
        let tr = t.trim();
        NON_POST_NODE_TAGS
            .iter()
            .any(|np| tr.eq_ignore_ascii_case(np))
    });
    let is_message = (!has_non_post && (has_either(MESSAGE_TAG) || has_either("post")))
        || has_prefix_either("channel:")
        || st.messages.contains_key(id);
    if is_message {
        let (chs, explicit) = extract_message_channels(&tags, body);
        let prev = st.messages.get(id).cloned();
        bumps.add_core(CoreDomain::Channels);
        for ch in &chs {
            bumps.add_feed(ch);
            // `GET /api/feed` (`channel=main`) includes posts whose `channel:<ch>` is not a
            // separately registered plugin or user channel.
            if ch != MAIN_CHANNEL && !st.is_registered_channel(ch) {
                bumps.add_feed(MAIN_CHANNEL);
            }
        }
        if let Some(ref p) = prev {
            for old_ch in &p.channels {
                if !chs.contains(old_ch) {
                    bumps.add_feed(old_ch);
                }
            }
            if let Some(ref root) = p.reply_root {
                bumps.add_thread(root);
            }
        }
        let body_reply = extract_message_reply_target(body).filter(|r| r != id);
        let effective_root = prev
            .as_ref()
            .and_then(|p| p.reply_root.clone())
            .or(body_reply);
        if let Some(ref root) = effective_root {
            bumps.add_thread(root);
        }
        // Editing a root message also updates `GET /api/feed?thread_root_id=<id>`.
        if prev.is_some() {
            bumps.add_thread(id);
        }
        let has_wait = has_prefix_either(WAITING_TAG_PREFIX)
            || body
                .and_then(|b| b.get("waiting_on"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
        let had_wait = prev.as_ref().is_some_and(|p| p.has_waiting);
        let mention_or_ask = has_wait || had_wait || message_has_mention_or_ask(&tags, body);
        if mention_or_ask {
            bumps.add_core(CoreDomain::Inbox);
            bumps.add_core(CoreDomain::Waiting);
        }
        if !tags.is_empty() || !delta.is_empty() {
            bumps.add_core(CoreDomain::Tags);
        }
        let order = st.next_order();
        insert_bounded(
            &mut st.messages,
            MAX_TRACKED_MESSAGES,
            id.to_string(),
            MsgTrackEntry {
                channels: chs,
                explicit_channel: explicit,
                reply_root: effective_root,
                has_waiting: has_wait,
                order,
            },
            |m| m.order,
        );
        return;
    }

    // 14. Generic waiting tag mutation on any other node (feedback, artifact, note).
    if has_prefix_either(WAITING_TAG_PREFIX) {
        bumps.add_core(CoreDomain::Waiting);
        bumps.add_core(CoreDomain::Inbox);
    }
    if !tags.is_empty() || !delta.is_empty() {
        bumps.add_core(CoreDomain::Tags);
    }
}

pub(super) fn classify_node_delete_event(st: &mut ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    let id = event_node_id(ev);
    if id.is_empty() {
        return;
    }
    if id.starts_with("state:") {
        if let Some((principal, vdoms)) = classify_viewer_state_node(id, None) {
            for dom in vdoms {
                bumps.add_viewer(&principal, dom);
            }
            return;
        }
        if is_dispatch_ledger_state_id(id) {
            return;
        }
        if is_flywheel_state_id(id) {
            bumps.add_core(CoreDomain::Flywheel);
        }
        if is_tasks_state_id(id) {
            bumps.add_core(CoreDomain::Tasks);
        }
        return;
    }
    if is_pure_noise_node_id(id) {
        return;
    }
    if id.starts_with("blob:") {
        bumps.add_core(CoreDomain::Attachments);
        return;
    }
    if st.agents.remove(id).is_some() || id.starts_with("agent:") {
        bumps.agents_touched = true;
        bumps.add_core(CoreDomain::Agents);
        if st.watched_stalled_actors.contains(id) {
            bumps.stalled_actor = true;
        }
        return;
    }
    if let Some(cid) = st.channel_nodes.remove(id) {
        st.registered_plugin_channels.remove(&cid);
        st.registered_user_channels.remove(&cid);
        bumps.channel_registry = true;
        bumps.add_core(CoreDomain::Channels);
        bumps.add_core(CoreDomain::Shell);
        bumps.add_feed(&cid);
        bumps.add_feed(MAIN_CHANNEL);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if id.starts_with("channel:") || id.starts_with("user_channel:") || id.starts_with("plugin_channel:")
    {
        if let Some(cid) = resolve_channel_id_from_node(id, &[], None) {
            st.registered_plugin_channels.remove(&cid);
            st.registered_user_channels.remove(&cid);
            bumps.add_feed(&cid);
        }
        bumps.channel_registry = true;
        bumps.add_core(CoreDomain::Channels);
        bumps.add_core(CoreDomain::Shell);
        bumps.add_feed(MAIN_CHANNEL);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if let Some(prev) = st.tasks.remove(id) {
        bumps.add_core(CoreDomain::Tasks);
        bumps.add_core(CoreDomain::Flywheel);
        bumps.add_core(CoreDomain::Tags);
        if prev.has_inbox_presence {
            bumps.add_core(CoreDomain::Inbox);
        }
        if prev.has_waiting {
            bumps.add_core(CoreDomain::Waiting);
        }
        return;
    }
    if let Some(msg) = st.messages.remove(id) {
        bumps.add_core(CoreDomain::Channels);
        for ch in &msg.channels {
            bumps.add_feed(ch);
            if ch != MAIN_CHANNEL && (!msg.explicit_channel || !st.is_registered_channel(ch)) {
                bumps.add_feed(MAIN_CHANNEL);
            }
        }
        if let Some(ref root) = msg.reply_root {
            bumps.add_thread(root);
        }
        bumps.add_thread(id);
        if msg.has_waiting {
            bumps.add_core(CoreDomain::Waiting);
            bumps.add_core(CoreDomain::Inbox);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if id.starts_with("inbox:") || id.starts_with("inbox-") {
        bumps.add_core(CoreDomain::Inbox);
        bumps.add_core(CoreDomain::Tasks);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if is_diff_node_id(id) {
        bumps.add_core(CoreDomain::Diff);
        bumps.add_core(CoreDomain::Waiting);
        bumps.add_core(CoreDomain::Inbox);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if is_view_node_id(id) {
        bumps.add_core(CoreDomain::Views);
        if id.starts_with("mvp_page:") {
            bumps.add_core(CoreDomain::Shell);
        }
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    if is_flywheel_state_id(id) {
        bumps.add_core(CoreDomain::Flywheel);
        bumps.add_core(CoreDomain::Tasks);
        bumps.add_core(CoreDomain::Tags);
        return;
    }
    // Untracked pre-seed node deleted: bump core content domains that may have rendered it.
    for cd in [
        CoreDomain::Tasks,
        CoreDomain::Inbox,
        CoreDomain::Waiting,
        CoreDomain::Channels,
        CoreDomain::Threads,
        CoreDomain::Views,
        CoreDomain::Diff,
        CoreDomain::Tags,
    ] {
        bumps.add_core(cd);
    }
    bumps.add_feed(MAIN_CHANNEL);
    for ch in &st.registered_plugin_channels {
        bumps.add_feed(ch);
    }
    for ch in &st.registered_user_channels {
        bumps.add_feed(ch);
    }
}

pub(super) fn classify_custom_event(st: &mut ClassifierState, ev: &StoreEvent, bumps: &mut PendingBumps) {
    let kind = ev.kind.as_str();
    // High-rate trace, heartbeat, wake-delivery, and task-dispatch noise -> zero UI read domains.
    if kind == EVENT_WAKE_DELIVER
        || kind == "trace_delta"
        || kind.starts_with("trace.")
        || kind.starts_with("heartbeat")
        || kind == "agent.heartbeat"
        || kind.starts_with("swarm.dispatch")
        || kind.starts_with("task_dispatch.")
    {
        // Flywheel telemetry trace events bump only `flywheel`, never core UI read domains.
        if kind.starts_with("trace.flywheel_") {
            bumps.add_core(CoreDomain::Flywheel);
        }
        return;
    }
    if kind == QUOTA_UPDATED_EVENT || kind == "usage.synced" {
        bumps.add_core(CoreDomain::Quota);
        return;
    }
    if kind == PLUGIN_STATUS_EVENT_KIND {
        // Deduplicate repeated status pings; bump `plugins` only on a real state transition.
        let name = ev
            .payload
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let state = ev
            .payload
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !name.is_empty() && !state.is_empty() {
            let changed = st
                .plugin_runtime_states
                .get(name)
                .is_none_or(|prev| prev != state);
            if changed {
                st.plugin_runtime_states
                    .insert(name.to_string(), state.to_string());
                bumps.add_core(CoreDomain::Plugins);
            }
        }
        return;
    }
    if matches!(
        kind,
        "config.updated"
            | "settings.updated"
            | "plugins.updated"
            | "plugins.reloaded"
            | "plugin.toggled"
            | "plugin.installed"
            | "plugin.removed"
            | "skills.updated"
            | "skills.reloaded"
    ) {
        bumps.add_config_bundle();
        return;
    }
    if matches!(kind, "models.updated" | "models.refreshed" | "catalog.updated") {
        bumps.add_core(CoreDomain::Models);
        return;
    }
    if kind.starts_with("wait.") || kind.starts_with("waiting.") {
        bumps.add_core(CoreDomain::Waiting);
        bumps.add_core(CoreDomain::Inbox);
        bumps.add_core(CoreDomain::Tasks);
        let tgt = strip_node_prefix(ev.target.as_str());
        if !tgt.is_empty() {
            bump_message_ref(st, tgt, bumps);
        }
        return;
    }
    if kind.starts_with("inbox.") {
        bumps.add_core(CoreDomain::Inbox);
        bumps.add_core(CoreDomain::Tasks);
        return;
    }
    if kind.starts_with("task.") || kind.starts_with("tasks.") || kind.starts_with("proposal.") {
        bumps.add_core(CoreDomain::Tasks);
        bumps.add_core(CoreDomain::Flywheel);
        if kind.contains("review") || kind.contains("assign") || kind.contains("ask") || kind.contains("decide") {
            bumps.add_core(CoreDomain::Inbox);
            bumps.add_core(CoreDomain::Waiting);
        }
        return;
    }
    if kind.starts_with("flywheel.") || kind.starts_with("triage.") {
        bumps.add_core(CoreDomain::Flywheel);
        if kind == crate::flywheel_index::EVENT_BATCH_PEELED || kind.starts_with("triage.") {
            bumps.add_core(CoreDomain::Tasks);
        }
        return;
    }
    if kind.starts_with("agent.") && kind != "agent.heartbeat" {
        bumps.add_core(CoreDomain::Agents);
        return;
    }
    if kind.starts_with("view.") || kind.starts_with("views.") {
        bumps.add_core(CoreDomain::Views);
        if kind.contains("page") {
            bumps.add_core(CoreDomain::Shell);
        }
        return;
    }
    if kind.starts_with("diff.") {
        bumps.add_core(CoreDomain::Diff);
        return;
    }
    if kind == "plugin.domain_rev" {
        let plug = ev.payload.get("plugin").and_then(Value::as_str).unwrap_or("");
        let scope = ev.payload.get("scope").and_then(Value::as_str).unwrap_or("default");
        bumps.add_plugin_scope(plug, scope);
    }
}

