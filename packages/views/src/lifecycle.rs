//! [`ViewsEngine`]: CAS-versioned View Class, revision, instance (`PerTierLayoutDeltas`), and
//! `view_record` (`<= 5,000` rows/class) CRUD; capability-widening staging & LKG instance pinning;
//! isolated reversible `view_instance_delete`; and 3-phase crash-safe `view_class_delete_plan` +
//! `view_class_delete` + `.trash/` journal recovery (`specs/views.md` §§5–7, 9 M1, 10 `OD-1`–`OD-7`).

mod cleanup;
mod deletion;
mod instances;
mod overlays;
mod projected;
mod triggers;

pub(crate) use projected::{validate_projected_page_class, ProjectedPageValidationInput};

use crate::catalog::{load_projected_page_catalog, PageCatalogContext, ProjectedPageCatalog};
use crate::disk_mirror::{
    check_spec_mirror, confined_file_len, export_rel_dir_for_slug, mirror_rel_path_for_slug,
    move_files_to_trash, purge_confined_files, purge_trash_dir, restore_files_from_trash,
    trash_entry_name, trash_rel_dir_for_slug, write_export_archive, write_spec_mirror,
};
use crate::model::*;
use crate::schema::{
    commit_views_checked, is_view_owned_data_node, VIEWS_NODE_KINDS, VIEWS_OWNED_DATA_NODE_KINDS,
};
use crate::validate::{
    apply_param_migrations, canonical_json_bytes, canonical_spec_sha256, check_view_link_cycles,
    clamp_tainted_manifest, freeze_read_only_snapshot, is_mutating_capability, is_proto_segment,
    is_read_only_view_capability, is_valid_ident, is_valid_plugin_ident,
    validate_and_resolve_param_values, validate_capability_manifest, validate_data_ownership,
    validate_param_migrations, validate_params_schema, validate_placement, validate_record_data,
    validate_rollup_source_query, validate_safe_json_map, validate_slug,
    validate_spec_for_paradigm_with_validator, validate_trigger_budget, Collector,
    SpecValidationInput,
};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::UiManifestValidator;
use impromptu_core::state::{
    host_protected_writes_rules, is_declarative_policy_node_id, is_human_principal,
    is_store_principal, node_has_visibility_marker, node_tag_entries_backend, normalize_tag,
    parse_actor_state_node_id, register_known_node_kinds, Caller, CommitError, CommitOp, Handle,
    Node, NodeQuery, Precondition, ProtectedWritesRules, StoreBackend, StoreBackendExt, StoreRead,
    StoreReadResult, TypedNode, MAX_SNAPSHOT_READS as STORE_MAX_SNAPSHOT_READS, OMITTED_ACTOR,
    PERMISSION_DENIED_PREFIX, STORE_LEASE_PREFIX, STORE_META_NODE_ID,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

static ID_SEQ: AtomicU64 = AtomicU64::new(1);
const TAG_PAGE_SIZE: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewsError {
    Invalid(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    Internal(String),
}

impl fmt::Display for ViewsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m)
            | Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::Conflict(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ViewsError {}

impl From<ViewsError> for String {
    fn from(err: ViewsError) -> Self {
        err.to_string()
    }
}

struct EnumeratedImpact {
    node: Node,
    cls: ViewClassBody,
    live_instance_nodes: Vec<(Node, ViewInstanceBody)>,
    live_impacts: Vec<LiveInstanceImpact>,
    owned_nodes: Vec<Node>,
    revision_nodes: Vec<Node>,
    owned_triggers: Vec<String>,
    summary: OwnedDataSummary,
    cross_app: cleanup::CrossAppEnumeration,
    registered_surfaces: Vec<String>,
    plan_hash: String,
}

pub(super) struct InstanceCloseCtx<'a> {
    pub caller: &'a Caller,
    pub privileged: bool,
    pub inst: &'a ViewInstanceBody,
    pub page_slug: Option<&'a str>,
    pub trigger_ids: &'a [String],
    pub skip_instance_ids: &'a BTreeSet<String>,
    pub skip_overlay_ids: &'a BTreeSet<String>,
    pub defer_links_and_tags: bool,
}

fn map_commit_err(err: CommitError) -> ViewsError {
    match err {
        CommitError::PreconditionFailed(msg) | CommitError::IdempotencyConflict(msg) => {
            ViewsError::Conflict(msg)
        }
        CommitError::PermissionDenied(msg) => ViewsError::Forbidden(msg),
        CommitError::Vetoed { reason, .. } if reason.contains("permission denied") => {
            ViewsError::Forbidden(reason)
        }
        CommitError::Vetoed { func, reason } => {
            ViewsError::Invalid(format!("commit vetoed by '{func}': {reason}"))
        }
        CommitError::Validation(msg) if msg.contains("permission denied") => {
            ViewsError::Forbidden(msg)
        }
        CommitError::Validation(msg) => ViewsError::Invalid(msg),
        CommitError::Backend(msg) if msg.starts_with(PERMISSION_DENIED_PREFIX) => {
            ViewsError::Forbidden(msg)
        }
        CommitError::DepthExceeded { .. } | CommitError::Backend(_) => {
            ViewsError::Internal(err.to_string())
        }
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn fresh_id(prefix: &str, now_ms: i64) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let pid = std::process::id();
    format!("{prefix}{ts:012x}_{pid:x}_{seq:04x}")
}

pub fn class_id_for(origin: ViewOrigin, plugin: Option<&str>, slug: &str) -> String {
    match (origin, plugin) {
        (ViewOrigin::Builtin | ViewOrigin::Plugin, Some(p)) if !p.is_empty() => {
            format!("{p}.{slug}")
        }
        _ => format!("vc_{slug}"),
    }
}

pub fn revision_id_for(class_id: &str, version: u32) -> String {
    let (prefix, raw) = match class_id.strip_prefix("vc_") {
        Some(slug) => ("vrev_", slug),
        None => ("vrev_p_", class_id),
    };
    let clean: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' })
        .collect();
    format!("{prefix}{clean}_{version}")
}

fn is_privileged_caller(caller: &Caller) -> bool {
    is_human_principal(&caller.principal) || is_store_principal(&caller.principal)
}

fn caller_has_admin_role(store: &dyn StoreBackend, caller: &Caller) -> bool {
    if is_store_principal(&caller.principal) {
        return true;
    }
    if !is_human_principal(&caller.principal) {
        return false;
    }
    if matches!(caller.principal.as_str(), "human:owner" | "human:admin") {
        return true;
    }
    store
        .node_get(&caller.principal)
        .ok()
        .flatten()
        .is_some_and(|n| n.tags.iter().any(|t| matches!(t.as_str(), "role:owner" | "role:admin")))
}

fn typed_put_op<T: TypedNode>(
    actor: &str,
    id: String,
    value: &T,
    extra_tags: &[String],
) -> Result<CommitOp, ViewsError> {
    let kind = T::kind().map_err(ViewsError::Invalid)?;
    let body = value.to_body().map_err(ViewsError::Invalid)?;
    let mut tags = vec![kind.as_str().to_string()];
    tags.extend(value.extra_tags());
    tags.extend(extra_tags.iter().cloned());
    Ok(CommitOp::PutNode {
        id: Some(id),
        tags,
        owner: actor.to_string(),
        body,
    })
}

fn put_edge_op(actor: &str, src: &str, dst_node_id: &str, kind: &str) -> CommitOp {
    CommitOp::PutEdge {
        src: src.to_string(),
        dst: Handle::Node(dst_node_id.to_string()),
        kind: Some(kind.to_string()),
        actor: actor.to_string(),
    }
}

fn del_edge_op(actor: &str, src: &str, dst_node_id: &str, kind: &str) -> CommitOp {
    CommitOp::DeleteEdge {
        src: src.to_string(),
        dst: Handle::Node(dst_node_id.to_string()),
        kind: Some(kind.to_string()),
        actor: actor.to_string(),
    }
}

fn emit_event_op(actor: &str, kind: &str, target: &str, payload: Value) -> CommitOp {
    CommitOp::EmitEvent {
        kind: kind.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload,
    }
}

fn class_record_from_node(node: &Node) -> Result<ViewClassRecord, ViewsError> {
    let class = ViewClassBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewClassRecord {
        node_version: node.version,
        owner: node.owner.clone(),
        updated_at_ms: node.updated_at,
        class,
    })
}

fn instance_record_from_node_with_follow(
    node: &Node,
    follows_selection_of: Option<String>,
) -> Result<ViewInstanceRecord, ViewsError> {
    let instance = ViewInstanceBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewInstanceRecord {
        node_version: node.version,
        owner: node.owner.clone(),
        updated_at_ms: node.updated_at,
        instance,
        follows_selection_of,
    })
}

fn record_item_from_node(node: &Node) -> Result<ViewRecordItem, ViewsError> {
    let record = ViewRecordBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewRecordItem {
        node_version: node.version,
        owner: node.owner.clone(),
        record,
    })
}

fn resolve_server_ring(
    origin: ViewOrigin,
    tainted_req: bool,
) -> Result<(ViewTrustRing, ViewBrowserTrust, bool), ViewsError> {
    match origin {
        ViewOrigin::Builtin | ViewOrigin::Plugin => Err(ViewsError::Forbidden(format!(
            "{ERR_VIEW_CLASS_BUILTIN}: permission denied: origin '{}' is reserved for server-discovered plugin manifests and cannot be saved via view_class_save",
            origin.as_str()
        ))),
        ViewOrigin::WorkspaceRepo => {
            let ring = ViewTrustRing::Ring3b;
            Ok((ring, ring.required_browser_trust(), true))
        }
        ViewOrigin::User => {
            let ring = if tainted_req {
                ViewTrustRing::Ring3b
            } else {
                ViewTrustRing::Ring3a
            };
            Ok((ring, ring.required_browser_trust(), tainted_req))
        }
    }
}

fn default_capabilities_for(tainted: bool) -> ViewCapabilityManifest {
    ViewCapabilityManifest {
        capabilities: vec!["ui.read".into(), "state.read".into()],
        reads: None,
        writes: None,
        tainted: tainted.then_some(true),
    }
}

#[derive(Default)]
struct SpecActionProfile {
    has_two_way_actions: bool,
    has_write_actions: bool,
    has_one_way_actions: bool,
    mutating_caps: BTreeSet<String>,
    write_scopes: BTreeSet<String>,
    external_sources: BTreeSet<String>,
}

fn record_command_profile(cmd: &Value, out: &mut SpecActionProfile) {
    match cmd.get("door").and_then(Value::as_str) {
        Some("two-way" | "two_way") => {
            out.has_two_way_actions = true;
            out.has_write_actions = true;
        }
        Some("one-way" | "one_way") => {
            out.has_one_way_actions = true;
            out.has_write_actions = true;
        }
        _ => {}
    }
    if let Some(caps) = cmd.get("capabilities").and_then(Value::as_array) {
        for cap in caps.iter().filter_map(Value::as_str).map(str::trim) {
            if is_mutating_capability(cap) {
                out.mutating_caps.insert(cap.to_string());
            }
        }
    }
}

fn spec_action_profile(spec: &Value) -> SpecActionProfile {
    let mut out = SpecActionProfile::default();
    if let Some(actions) = spec.get("actions").and_then(Value::as_object) {
        for act in actions.values() {
            let door = act.get("door").and_then(Value::as_str);
            let is_write = match door {
                Some("two_way") => {
                    out.has_two_way_actions = true;
                    out.has_write_actions = true;
                    true
                }
                Some("one_way") => {
                    out.has_one_way_actions = true;
                    out.has_write_actions = true;
                    true
                }
                _ => false,
            };
            if let Some(cap) = act.get("capability").and_then(Value::as_str).map(str::trim) {
                if !cap.is_empty()
                    && (is_mutating_capability(cap)
                        || (is_write && !is_read_only_view_capability(cap)))
                {
                    out.mutating_caps.insert(cap.to_string());
                }
            }
        }
    }
    if let Some(cmds) = spec.get("commands").and_then(Value::as_array) {
        for cmd in cmds {
            record_command_profile(cmd, &mut out);
        }
    }
    match spec.get("capabilities") {
        Some(Value::Array(arr)) => {
            for cap in arr.iter().filter_map(Value::as_str).map(str::trim) {
                if is_mutating_capability(cap) {
                    out.mutating_caps.insert(cap.to_string());
                }
            }
        }
        Some(Value::Object(obj)) => {
            if let Some(arr) = obj.get("capabilities").and_then(Value::as_array) {
                for cap in arr.iter().filter_map(Value::as_str).map(str::trim) {
                    if is_mutating_capability(cap) {
                        out.mutating_caps.insert(cap.to_string());
                    }
                }
            }
            if let Some(writes) = obj.get("writes").and_then(Value::as_array) {
                for w in writes.iter().filter_map(Value::as_str).map(str::trim) {
                    if !w.is_empty() {
                        out.write_scopes.insert(w.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    if let Some(sources) = spec.get("sources").and_then(Value::as_object) {
        for src in sources.values() {
            if let Some(rpc) = src.get("rpc").and_then(Value::as_object) {
                if let Some(ep) = rpc.get("endpoint").and_then(Value::as_str).map(str::trim) {
                    if !ep.is_empty() {
                        out.external_sources.insert(format!("rpc:{ep}"));
                    }
                } else if let (Some(p), Some(k), Some(a)) = (
                    rpc.get("plugin").and_then(Value::as_str).map(str::trim),
                    rpc.get("kind").and_then(Value::as_str).map(str::trim),
                    rpc.get("action").and_then(Value::as_str).map(str::trim),
                ) {
                    if !p.is_empty() && !a.is_empty() {
                        out.external_sources.insert(format!("rpc:{p}.{k}.{a}"));
                    }
                }
            }
        }
    }
    out
}

struct WideningInput<'a> {
    declared: &'a ViewCapabilityManifest,
    granted: &'a ViewCapabilityManifest,
    prev_paradigm: Option<ViewParadigm>,
    next_paradigm: ViewParadigm,
    prev_profile: &'a SpecActionProfile,
    next_profile: &'a SpecActionProfile,
}

fn compute_widened_capabilities(input: WideningInput<'_>) -> Vec<String> {
    let granted_set: BTreeSet<&str> = input
        .granted
        .capabilities
        .iter()
        .map(String::as_str)
        .collect();
    let mut widened: BTreeSet<String> = input
        .declared
        .capabilities
        .iter()
        .filter(|c| is_mutating_capability(c) && !granted_set.contains(c.as_str()))
        .cloned()
        .collect();
    let granted_writes: BTreeSet<&str> = input
        .granted
        .writes
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(String::as_str)
        .collect();
    for w in input.declared.writes.as_deref().unwrap_or(&[]) {
        if !granted_writes.contains(w.as_str()) {
            widened.insert(format!("state.write:{w}"));
        }
    }
    for cap in &input.next_profile.mutating_caps {
        if !granted_set.contains(cap.as_str()) && !input.prev_profile.mutating_caps.contains(cap) {
            widened.insert(cap.clone());
        }
    }
    for w in &input.next_profile.write_scopes {
        let scoped = format!("state.write:{w}");
        if !granted_writes.contains(w.as_str())
            && !granted_set.contains(scoped.as_str())
            && !input.prev_profile.write_scopes.contains(w)
        {
            widened.insert(scoped);
        }
    }
    if input.next_paradigm == ViewParadigm::ImpFrameV1
        && input.prev_paradigm != Some(ViewParadigm::ImpFrameV1)
    {
        widened.insert("paradigm:imp.frame@1".into());
    }
    if (input.next_profile.has_two_way_actions && !input.prev_profile.has_two_way_actions)
        || (input.next_profile.has_write_actions
            && !input.prev_profile.has_write_actions
            && !input.next_profile.has_one_way_actions)
    {
        widened.insert("door:two_way".into());
    }
    if input.next_profile.has_one_way_actions && !input.prev_profile.has_one_way_actions {
        widened.insert("door:one_way".into());
    }
    for ext in &input.next_profile.external_sources {
        if !input.prev_profile.external_sources.contains(ext) {
            widened.insert(format!("source:{ext}"));
        }
    }
    widened.into_iter().collect()
}

fn merge_param_migrations(
    prior: Option<&[ParamMigration]>,
    incoming: Option<&[ParamMigration]>,
) -> Option<Vec<ParamMigration>> {
    let mut merged: Vec<ParamMigration> = Vec::new();
    let incoming_pairs: BTreeSet<(u32, u32)> = incoming
        .unwrap_or(&[])
        .iter()
        .map(|m| (m.from_version, m.to_version))
        .collect();
    for m in prior.unwrap_or(&[]) {
        if !incoming_pairs.contains(&(m.from_version, m.to_version)) {
            merged.push(m.clone());
        }
    }
    for m in incoming.unwrap_or(&[]) {
        merged.push(m.clone());
    }
    (!merged.is_empty()).then_some(merged)
}

fn build_staged_widening_diff(
    cls: &ViewClassBody,
    revs: &[ViewRevisionBody],
) -> Option<StagedWideningDiff> {
    let staged_ver = cls.staged_version?;
    let rev = revs.iter().find(|r| r.version == staged_ver && r.staged)?;
    let prev_profile = spec_action_profile(&cls.spec);
    let next_profile = spec_action_profile(&rev.spec);
    let widened = compute_widened_capabilities(WideningInput {
        declared: &rev.capabilities,
        granted: &cls.granted_manifest,
        prev_paradigm: Some(cls.paradigm),
        next_paradigm: rev.paradigm,
        prev_profile: &prev_profile,
        next_profile: &next_profile,
    });
    let added_sources: Vec<String> = next_profile
        .external_sources
        .difference(&prev_profile.external_sources)
        .cloned()
        .collect();
    let confirm = ConfirmSpec {
        title: format!("Approve v{staged_ver} capability widening for '{}'", cls.title),
        summary: format!(
            "v{} -> v{staged_ver} adds: {}",
            cls.lkg_version,
            if widened.is_empty() {
                "staged revision".to_string()
            } else {
                widened.join(", ")
            }
        ),
        blast_radius: format!(
            "Advances live view '{}' from LKG v{} to v{staged_ver} and grants {} new capability item(s) to follow_latest instances.",
            cls.id,
            cls.lkg_version,
            widened.len()
        ),
        confirm_label: format!("Approve v{staged_ver}"),
        cancel_label: Some("Keep LKG".into()),
        tone: Some("danger".into()),
        require_match: None,
    };
    Some(StagedWideningDiff {
        staged_version: staged_ver,
        base_version: cls.lkg_version,
        prev_paradigm: cls.paradigm,
        staged_paradigm: rev.paradigm,
        before_capabilities: cls.granted_manifest.clone(),
        after_capabilities: rev.capabilities.clone(),
        widened_capabilities: widened,
        added_sources,
        summary: rev.summary.clone(),
        created_by: rev.created_by.clone(),
        created_at_ms: rev.created_at_ms,
        confirm,
    })
}

struct ClassValidationInput<'a> {
    origin: ViewOrigin,
    ring: ViewTrustRing,
    base_tainted: bool,
    paradigm: ViewParadigm,
    supported_surfaces: &'a [ViewSurface],
    spec: &'a Value,
    capabilities: &'a ViewCapabilityManifest,
    data_ownership: &'a DataOwnershipSpec,
    params_schema: &'a BTreeMap<String, ViewParamDef>,
    federated_store_badge: Option<bool>,
    ui_validator: Option<&'a dyn UiManifestValidator>,
}

struct ValidatedClassPayload {
    tainted: bool,
    capabilities: ViewCapabilityManifest,
    profile: SpecActionProfile,
    warnings: Vec<ViewDiagnostic>,
}

fn mount_mode_for_surfaces(supported_surfaces: &[ViewSurface]) -> MountMode {
    if supported_surfaces == [ViewSurface::Page] {
        MountMode::Layout
    } else if supported_surfaces == [ViewSurface::Inline] {
        MountMode::Inline
    } else {
        MountMode::Widget
    }
}

fn validate_class_payload(
    input: ClassValidationInput<'_>,
) -> Result<ValidatedClassPayload, ViewsError> {
    let mode = mount_mode_for_surfaces(input.supported_surfaces);
    let base_tainted = input.base_tainted || input.ring == ViewTrustRing::Ring3b;
    let sandboxed = !input.ring.is_first_party();
    let mut col = Collector::default();
    let mut capabilities = input.capabilities.clone();
    let mut tainted = validate_capability_manifest(
        &capabilities,
        "$.capabilities",
        base_tainted,
        sandboxed,
        &mut col,
    );

    let spec_meta = validate_spec_for_paradigm_with_validator(
        &SpecValidationInput {
            paradigm: input.paradigm,
            spec: input.spec,
            path: "$.spec",
            ring: input.ring,
            mode,
            tainted,
        },
        input.ui_validator,
        &mut col,
    );
    if input.paradigm == ViewParadigm::ImpDocV1 && !spec_meta.query_scopes.is_empty() {
        crate::validate::validate_query_read_scopes(
            &capabilities,
            &spec_meta.query_scopes,
            "$.capabilities",
            true,
            &mut col,
        );
    }
    tainted |= spec_meta.tainted;
    if tainted {
        // Re-validate capabilities if the inner spec itself flipped `tainted: true`.
        if !base_tainted {
            let _ = validate_capability_manifest(
                &capabilities,
                "$.capabilities",
                true,
                sandboxed,
                &mut col,
            );
        }
        capabilities = clamp_tainted_manifest(&capabilities, true);
    }

    if input.paradigm == ViewParadigm::ImpFrameV1
        && (input.supported_surfaces.contains(&ViewSurface::Inline)
            || input.supported_surfaces.contains(&ViewSurface::Glance))
    {
        col.err(
            "$.supported_surfaces",
            "unsupported_surface",
            "imp.frame@1 cannot run on 'inline' or 'glance' surfaces",
            None,
        );
    }

    let mut all_stores = validate_data_ownership(
        input.data_ownership,
        "$.data_ownership",
        input.origin,
        tainted,
        &mut col,
    );
    all_stores.extend(spec_meta.store_ids);
    if all_stores.len() > 1 && input.federated_store_badge != Some(true) {
        col.err(
            "$.federated_store_badge",
            "missing_federated_store_badge",
            format!(
                "cross-store ViewClass ({:?}) must set federated_store_badge: true",
                all_stores
            ),
            None,
        );
    }

    // Cross-store single-spec write prohibition (`specs/views.md`).
    if all_stores.len() > 1
        && (spec_meta.has_write_actions
            || capabilities
                .capabilities
                .iter()
                .any(|c| is_mutating_capability(c)))
    {
        col.err(
            "$.capabilities",
            "cross_store_mutation",
            "cross-store ViewClass cannot declare mutating actions or write capabilities",
            None,
        );
    }

    validate_params_schema(input.params_schema, "$.params_schema", &mut col);

    if let Some(summary) = col.first_error_summary() {
        return Err(ViewsError::Invalid(summary));
    }

    let mut profile = spec_action_profile(input.spec);
    profile.has_write_actions |= spec_meta.has_write_actions;
    profile.has_one_way_actions |= spec_meta.has_one_way_actions;
    Ok(ValidatedClassPayload {
        tainted,
        capabilities,
        profile,
        warnings: col.warnings,
    })
}

struct PlanHashInput<'a> {
    class_id: &'a str,
    class_version: u32,
    node_version: u64,
    live_instances: &'a [LiveInstanceImpact],
    owned_node_ids: &'a [String],
    owned_triggers: &'a [String],
    markdown_paths: &'a [String],
    disk_mirror_path: Option<&'a str>,
    cross_app_tags: &'a [StashedTagAttachment],
    sibling_links: &'a [StashedLinkBinding],
    sibling_follows: &'a [StashedFollowEdge],
    overlay_instance_ids: &'a [String],
}

fn compute_plan_hash(input: PlanHashInput<'_>) -> String {
    let canonical = json!({
        "class_id": input.class_id,
        "class_version": input.class_version,
        "node_version": input.node_version,
        "live_instances": input.live_instances.iter().map(|i| {
            json!({
                "id": i.id,
                "owner": i.owner,
                "pinned": i.pinned,
                "lifecycle": i.lifecycle.as_str(),
                "page_slug": i.page_slug,
            })
        }).collect::<Vec<_>>(),
        "owned_node_ids": input.owned_node_ids,
        "owned_triggers": input.owned_triggers,
        "markdown_paths": input.markdown_paths,
        "disk_mirror_path": input.disk_mirror_path,
        "cross_app_tags": input.cross_app_tags,
        "sibling_links": input.sibling_links,
        "sibling_follows": input.sibling_follows,
        "overlay_instance_ids": input.overlay_instance_ids,
    });
    hex::encode(Sha256::digest(canonical_json_bytes(&canonical)))
}

fn registered_surfaces_for_class(
    cls: &ViewClassBody,
    live_instances: &[LiveInstanceImpact],
) -> Vec<String> {
    let mut out = BTreeSet::new();
    out.insert(format!("block:views.{}", cls.slug));
    for inst in live_instances {
        if let Some(ref pslug) = inst.page_slug {
            out.insert(format!("page:{pslug}"));
            if let Some(key) = pslug.strip_prefix("v_") {
                out.insert(format!("slash:/{key}"));
            }
            out.insert(format!("omnibox:{pslug}"));
        }
    }
    out.into_iter().collect()
}

fn should_mirror_class(cfg: &ViewsConfig, cls: &ViewClassBody) -> bool {
    cfg.mirror_user_specs
        && cls.origin == ViewOrigin::User
        && cls.paradigm == ViewParadigm::ImpViewV1
        && cls.ring == ViewTrustRing::Ring3a
        && !cls.tainted
        && matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        )
}

/// Core Store-backed Views registry, validator, disk-mirror coordinator, and 3-phase crash-safe
/// deletion/recovery engine.
pub struct ViewsEngine {
    store: Arc<dyn StoreBackend>,
    record_write_lock: Arc<Mutex<()>>,
    catalog_ctx: PageCatalogContext,
    ui_validator: Option<Arc<dyn UiManifestValidator>>,
    store_mutable_view_tags: bool,
}

impl ViewsEngine {
    pub fn new(store: Arc<dyn StoreBackend>) -> Self {
        Self::with_catalog_context(store, PageCatalogContext::default())
    }

    pub fn with_catalog_context(
        store: Arc<dyn StoreBackend>,
        catalog_ctx: PageCatalogContext,
    ) -> Self {
        let ui_validator = catalog_ctx.ui_validator.clone();
        Self::with_catalog_context_and_validator(store, catalog_ctx, ui_validator)
    }

    pub fn with_catalog_context_and_validator(
        store: Arc<dyn StoreBackend>,
        mut catalog_ctx: PageCatalogContext,
        ui_validator: Option<Arc<dyn UiManifestValidator>>,
    ) -> Self {
        register_known_node_kinds(VIEWS_NODE_KINDS.iter().copied());
        catalog_ctx.ui_validator = ui_validator.clone();
        Self {
            store,
            record_write_lock: Arc::new(Mutex::new(())),
            catalog_ctx,
            ui_validator,
            store_mutable_view_tags: false,
        }
    }

    /// Declares whether the backing Store has registered [`crate::views_protected_writes_rules`]
    /// (`view:` and `view_data_orphaned:` in `store_mutable_tag_prefixes`), allowing `store`
    /// recovery/cleanup to strip human-sourced view tags without aborting mid-batch. Defaults to
    /// `false` (fail-safe tag-entry provenance check).
    pub fn with_store_mutable_view_tags(mut self, enabled: bool) -> Self {
        self.store_mutable_view_tags = enabled;
        self
    }

    pub(crate) fn store_mutable_view_tags(&self) -> bool {
        self.store_mutable_view_tags
    }

    pub fn with_ui_validator(mut self, validator: Arc<dyn UiManifestValidator>) -> Self {
        self.catalog_ctx.ui_validator = Some(Arc::clone(&validator));
        self.ui_validator = Some(validator);
        self
    }

    pub(crate) fn clone_with_validator(&self, validator: Arc<dyn UiManifestValidator>) -> Self {
        let mut catalog_ctx = self.catalog_ctx.clone();
        catalog_ctx.ui_validator = Some(Arc::clone(&validator));
        Self {
            store: Arc::clone(&self.store),
            record_write_lock: Arc::clone(&self.record_write_lock),
            catalog_ctx,
            ui_validator: Some(validator),
            store_mutable_view_tags: self.store_mutable_view_tags,
        }
    }

    pub fn ui_validator(&self) -> Option<&Arc<dyn UiManifestValidator>> {
        self.ui_validator.as_ref()
    }

    pub fn store(&self) -> &Arc<dyn StoreBackend> {
        &self.store
    }

    /// Loads every active node matching `required_tags` and excluding `exclude_tags` without
    /// hitting `StoreRead::Nodes`'s 100-default / 500-max truncation cap. Pass the most selective
    /// tag first in `required_tags` (e.g. `view:class:<id>`).
    fn load_all_nodes_with_tags(
        &self,
        required_tags: &[&str],
        exclude_tags: &[&str],
    ) -> Result<Vec<Node>, ViewsError> {
        let fast = self
            .store
            .node_query(NodeQuery {
                tags: required_tags.iter().map(|t| (*t).to_string()).collect(),
                exclude_tags: exclude_tags.iter().map(|t| (*t).to_string()).collect(),
                limit: Some(MAX_QUERY_LIMIT),
                ..Default::default()
            })
            .map_err(ViewsError::Internal)?;
        if fast.len() < MAX_QUERY_LIMIT || required_tags.is_empty() {
            return Ok(fast);
        }

        let norm_req: Vec<String> = required_tags
            .iter()
            .map(|t| normalize_tag(t).map_err(ViewsError::Invalid))
            .collect::<Result<_, _>>()?;
        let norm_excl: Vec<String> = exclude_tags
            .iter()
            .map(|t| normalize_tag(t).map_err(ViewsError::Invalid))
            .collect::<Result<_, _>>()?;
        let drive_tag = &norm_req[0];

        let mut seen = BTreeSet::new();
        let mut before_ts: Option<i64> = None;
        let mut before_id: Option<String> = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .store
                .tag_entries_page(
                    drive_tag,
                    before_ts,
                    before_id.as_deref(),
                    Some(TAG_PAGE_SIZE),
                )
                .map_err(ViewsError::Internal)?;
            let Some(last) = page.last() else {
                break;
            };
            let next_ts = last.created_at;
            let next_id = last.node_id.clone();
            let exhausted = page.len() < TAG_PAGE_SIZE
                || (before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()));
            before_ts = Some(next_ts);
            before_id = Some(next_id);

            let ids: Vec<String> = page
                .into_iter()
                .map(|e| e.node_id)
                .filter(|id| seen.insert(id.clone()))
                .collect();
            for chunk in ids.chunks(STORE_MAX_SNAPSHOT_READS) {
                let reads = chunk
                    .iter()
                    .map(|id| StoreRead::Node { id: id.clone() })
                    .collect();
                let snap = self.store.read_snapshot(reads).map_err(ViewsError::Internal)?;
                for res in snap.results {
                    if let StoreReadResult::Node(Some(node)) = res {
                        if norm_req.iter().all(|t| node.has_tag(t))
                            && norm_excl.iter().all(|t| !node.has_tag(t))
                        {
                            out.push(node);
                        }
                    }
                }
            }
            if exhausted {
                break;
            }
        }
        Ok(out)
    }

    fn resolve_class_node(&self, class_id_or_slug: &str) -> Result<Option<Node>, ViewsError> {
        let key = class_id_or_slug.trim();
        if key.is_empty() {
            return Err(ViewsError::Invalid("class_id must not be empty".into()));
        }
        if let Some(node) = self.store.node_get(key).map_err(ViewsError::Internal)? {
            if node.has_tag(NODE_KIND_VIEW_CLASS) {
                return Ok(Some(node));
            }
        }
        if !key.starts_with("vc_") && !key.contains('.') {
            let candidate = format!("vc_{key}");
            if let Some(node) = self.store.node_get(&candidate).map_err(ViewsError::Internal)? {
                if node.has_tag(NODE_KIND_VIEW_CLASS) {
                    return Ok(Some(node));
                }
            }
        }
        Ok(None)
    }

    fn load_revisions(&self, class_id: &str) -> Result<Vec<Node>, ViewsError> {
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{class_id}");
        let mut nodes = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_REVISION], &[])?;
        nodes.sort_by_key(|n| {
            n.body
                .get("version")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        });
        Ok(nodes)
    }

    fn load_class_instances(&self, class_id: &str) -> Result<Vec<Node>, ViewsError> {
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{class_id}");
        let mut nodes = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_INSTANCE], &[])?;
        nodes.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(nodes)
    }

    fn load_owned_data_nodes(&self, class_id: &str) -> Result<Vec<Node>, ViewsError> {
        let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{class_id}");
        for kind in VIEWS_OWNED_DATA_NODE_KINDS {
            let rows = self.load_all_nodes_with_tags(&[&class_tag, kind], &[])?;
            for node in rows {
                if is_view_owned_data_node(&node, class_id) {
                    by_id.insert(node.id.clone(), node);
                }
            }
        }
        // Also collect any owned nodes linked via `owned_by_class -> node:<class_id>` that strictly
        // carry one of `VIEWS_OWNED_DATA_NODE_KINDS` (never shared/domain nodes).
        let target = Handle::Node(class_id.to_string()).to_string();
        for edge in self
            .store
            .edge_list_kind(None, Some(&target), Some(EDGE_KIND_OWNED_BY_CLASS))
            .map_err(ViewsError::Internal)?
        {
            if !by_id.contains_key(&edge.src) {
                if let Some(node) = self.store.node_get(&edge.src).map_err(ViewsError::Internal)? {
                    if is_view_owned_data_node(&node, class_id) {
                        by_id.insert(node.id.clone(), node);
                    }
                }
            }
        }
        Ok(by_id.into_values().collect())
    }

    fn load_owned_trigger_ids(&self, owner_node_id: &str) -> Result<Vec<String>, ViewsError> {
        let edges = self
            .store
            .edge_list_kind(Some(owner_node_id), None, Some(EDGE_KIND_OWNS_TRIGGER))
            .map_err(ViewsError::Internal)?;
        let mut ids = BTreeSet::new();
        for edge in edges {
            if let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) {
                if let Some(tnode) = self.store.node_get(&tid).map_err(ViewsError::Internal)? {
                    if tnode.has_tag(NODE_KIND_CRON_TRIGGER) {
                        ids.insert(tid);
                    }
                }
            }
        }
        Ok(ids.into_iter().collect())
    }

    // -----------------------------------------------------------------------
    // View Class CRUD, evolution, fork & LKG revert
    // -----------------------------------------------------------------------

    pub fn class_list(
        &self,
        req: &ViewClassListReq,
    ) -> Result<ViewClassListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let include_trashed = req.include_trashed.unwrap_or(false);
        let nodes = self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_CLASS], &[])?;
        let mut store_ids = BTreeSet::new();
        let mut store_recs = Vec::new();
        for node in &nodes {
            let rec = class_record_from_node(node)?;
            if rec.class.lifecycle != ViewClassLifecycle::Deleted {
                store_ids.insert(rec.class.id.clone());
            }
            store_recs.push(rec);
        }
        let mut records = Vec::new();
        let mut seen_ids = BTreeSet::new();
        for rec in &self.projected_catalog().classes {
            // Deduplicate unmirrored `<ui_dir>/widgets/<slug>.view.json` (`vc_<slug>`) against Store classes.
            if rec.class.id.starts_with("vc_") && store_ids.contains(&rec.class.id) {
                continue;
            }
            if let Some(lc) = req.lifecycle {
                if rec.class.lifecycle != lc {
                    continue;
                }
            }
            if let Some(orig) = req.origin {
                if rec.class.origin != orig {
                    continue;
                }
            }
            seen_ids.insert(rec.class.id.clone());
            records.push(rec.clone());
        }
        for rec in store_recs {
            if seen_ids.contains(&rec.class.id) {
                continue;
            }
            if let Some(lc) = req.lifecycle {
                if rec.class.lifecycle != lc {
                    continue;
                }
            } else if rec.class.lifecycle == ViewClassLifecycle::Deleted
                || (!include_trashed && rec.class.lifecycle == ViewClassLifecycle::Trashed)
            {
                continue;
            }
            if let Some(orig) = req.origin {
                if rec.class.origin != orig {
                    continue;
                }
            }
            records.push(rec);
        }
        records.sort_by(|a, b| a.class.slug.cmp(&b.class.slug).then_with(|| a.class.id.cmp(&b.class.id)));
        let truncated = records.len() > limit;
        if truncated {
            records.truncate(limit);
        }
        Ok(ViewClassListResp { classes: records, truncated })
    }

    pub fn class_get(
        &self,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassGetReq,
    ) -> Result<ViewClassGetResp, ViewsError> {
        let projected_hit = self.find_unshadowed_projected(ui_dir, &req.class_id)?;
        if let Some(projected) = projected_hit {
            let target_ver = req.version.unwrap_or(projected.class.lkg_version);
            if target_ver != projected.class.lkg_version {
                return Err(ViewsError::NotFound(format!(
                    "view_class '{}' revision v{target_ver} not found",
                    projected.class.id
                )));
            }
            let mirror_state = if projected.class.disk_mirror_path.is_some() {
                MirrorSyncState::InSync
            } else {
                MirrorSyncState::Disabled
            };
            let (active_spec, active_spec_sha256, active_version) = (
                projected.class.spec.clone(),
                projected.class.spec_sha256.clone(),
                projected.class.lkg_version,
            );
            return Ok(ViewClassGetResp {
                record: projected,
                active_spec,
                active_spec_sha256,
                active_version,
                mirror_state,
                revisions: Vec::new(),
                staged_diff: None,
            });
        }
        let node = self
            .resolve_class_node(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        let record = class_record_from_node(&node)?;
        let rev_nodes = self.load_revisions(&record.class.id)?;
        let all_revs: Vec<ViewRevisionBody> = rev_nodes
            .iter()
            .map(|n| ViewRevisionBody::from_node(n).map_err(ViewsError::Internal))
            .collect::<Result<_, _>>()?;

        let target_ver = req.version.unwrap_or(record.class.lkg_version);
        let (active_spec, active_spec_sha256, active_version) =
            if target_ver == record.class.lkg_version && req.version.is_none() {
                (
                    record.class.spec.clone(),
                    record.class.spec_sha256.clone(),
                    record.class.lkg_version,
                )
            } else if let Some(rev) = all_revs.iter().find(|r| r.version == target_ver) {
                (rev.spec.clone(), rev.spec_sha256.clone(), rev.version)
            } else if target_ver == record.class.class_version && record.class.staged_version.is_none() {
                (
                    record.class.spec.clone(),
                    record.class.spec_sha256.clone(),
                    record.class.class_version,
                )
            } else {
                return Err(ViewsError::NotFound(format!(
                    "view_class '{}' revision v{target_ver} not found",
                    record.class.id
                )));
            };

        let mirror_state = match ui_dir {
            Some(dir) if should_mirror_class(cfg, &record.class) => {
                check_spec_mirror(dir, &record.class.slug, &record.class.spec_sha256)
                    .map_err(ViewsError::Invalid)?
            }
            _ => MirrorSyncState::Disabled,
        };

        let staged_diff = build_staged_widening_diff(&record.class, &all_revs);

        Ok(ViewClassGetResp {
            record,
            active_spec,
            active_spec_sha256,
            active_version,
            mirror_state,
            revisions: if req.include_revisions.unwrap_or(false) {
                all_revs
            } else {
                Vec::new()
            },
            staged_diff,
        })
    }

    pub fn class_save(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassSaveReq,
    ) -> Result<ViewClassSaveResp, ViewsError> {
        let raw_slug = req.slug.trim();
        if raw_slug.contains('.')
            && self
                .projected_catalog_with_ui_dir(ui_dir)
                .find_class(raw_slug)
                .is_some()
        {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: permission denied: prebuilt view_class '{raw_slug}' is immutable (use view_class_fork to create an editable copy)"
            )));
        }
        validate_slug(&req.slug).map_err(ViewsError::Invalid)?;
        let title = req.title.trim();
        if title.is_empty() {
            return Err(ViewsError::Invalid("empty_field: title must be non-empty".into()));
        }
        let privileged = is_privileged_caller(caller);
        let requested_origin = req.origin.unwrap_or(ViewOrigin::User);
        let plugin = match req.plugin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => {
                if !is_valid_plugin_ident(p) {
                    return Err(ViewsError::Invalid(format!("invalid_identifier: plugin '{p}'")));
                }
                Some(p.to_string())
            }
            None => None,
        };
        if requested_origin.is_compiled_builtin() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: permission denied: origin '{}' is reserved for server-discovered plugin manifests and cannot be saved via view_class_save",
                requested_origin.as_str()
            )));
        }
        if req.paradigm == Some(ViewParadigm::ImpModuleV1) {
            let code = if req.tainted.unwrap_or(false) || requested_origin == ViewOrigin::WorkspaceRepo {
                ERR_TAINT_BLOCKED
            } else {
                ERR_CAPABILITY_DENIED
            };
            return Err(ViewsError::Forbidden(format!(
                "{code}: permission denied: paradigm 'imp.module@1' is strictly reserved for server-discovered compiled Ring 1 (ring1a/ring1b, first-party) plugin manifests (OD-5(A))"
            )));
        }

        let class_id = class_id_for(requested_origin, plugin.as_deref(), &req.slug);
        let mut existing_node = self.store.node_get(&class_id).map_err(ViewsError::Internal)?;
        let mut existing_class = existing_node
            .as_ref()
            .map(|n| ViewClassBody::from_node(n).map_err(ViewsError::Internal))
            .transpose()?;
        // Preserve tombstone audit version for CAS when re-creating a purged `status:deleted` slug
        // (fresh v1 lifecycle without carrying over deleted specs or corrupting prior journals).
        let deleted_recreate_version = if let Some(prev_del) = existing_class
            .as_ref()
            .filter(|c| c.lifecycle == ViewClassLifecycle::Deleted)
        {
            if let Some(jid) = prev_del.deletion_journal_id.as_deref() {
                if let Some(j) = self
                    .store
                    .node_get(jid)
                    .map_err(ViewsError::Internal)?
                    .and_then(|n| ViewDeletionJournalBody::from_node(&n).ok())
                {
                    if j.phase != DeletionJournalPhase::Completed {
                        return Err(ViewsError::Conflict(format!(
                            "view_class '{class_id}' has incomplete deletion journal '{}' ({}); run view_recover before re-creating",
                            j.id,
                            j.phase.as_str()
                        )));
                    }
                }
            }
            let v = existing_node.as_ref().map(|n| n.version);
            existing_class = None;
            existing_node = None;
            v
        } else {
            None
        };
        // Reject overwriting any projected compiled `builtin`/`plugin` class, while allowing
        // `origin = "user"` saves (including `ui_construct` live graduation, which persists
        // `<ui_dir>/widgets/<slug>.view.json` before calling `views/class_save`) to adopt an
        // unmirrored `local:widgets` `vc_<slug>` file into a Store-managed ViewClass.
        if existing_class
            .as_ref()
            .is_none_or(|c| c.lifecycle == ViewClassLifecycle::Deleted)
            && self
                .projected_catalog_with_ui_dir(ui_dir)
                .find_class(&class_id)
                .is_some_and(|p| p.class.origin.is_compiled_builtin())
        {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: permission denied: prebuilt view_class '{class_id}' is immutable (use view_class_fork to create an editable copy)"
            )));
        }

        if let Some(ref prev) = existing_class {
            if prev.origin.is_compiled_builtin() || prev.paradigm == ViewParadigm::ImpModuleV1 {
                return Err(ViewsError::Forbidden(format!(
                    "{ERR_VIEW_CLASS_BUILTIN}: permission denied: compiled '{}' view_class '{class_id}' is immutable",
                    prev.origin.as_str()
                )));
            }
            if matches!(
                prev.lifecycle,
                ViewClassLifecycle::Trashed | ViewClassLifecycle::Deleted
            ) {
                return Err(ViewsError::Conflict(format!(
                    "view_class '{class_id}' is '{}' (restore before saving new revisions)",
                    prev.lifecycle.as_str()
                )));
            }
            if req.origin.is_some() && prev.origin != requested_origin {
                return Err(ViewsError::Invalid(format!(
                    "view_class '{class_id}' origin is immutable ('{}')",
                    prev.origin.as_str()
                )));
            }
            if prev.tainted && req.tainted == Some(false) && !privileged {
                return Err(ViewsError::Forbidden(format!(
                    "{ERR_TAINT_BLOCKED}: permission denied: non-human caller cannot clear tainted on '{class_id}'"
                )));
            }
        }

        let effective_origin = existing_class.as_ref().map_or(requested_origin, |c| c.origin);
        let effective_plugin = existing_class
            .as_ref()
            .and_then(|c| c.plugin.clone())
            .or(plugin);
        let (ring, trust, base_tainted) = if let Some(ref prev) = existing_class {
            let eff_tainted = if prev.ring == ViewTrustRing::Ring3b {
                true
            } else if prev.tainted {
                !(req.tainted == Some(false) && privileged)
            } else {
                req.tainted.unwrap_or(false)
            };
            (prev.ring, prev.trust, eff_tainted)
        } else {
            resolve_server_ring(effective_origin, req.tainted.unwrap_or(false))?
        };

        let paradigm = req
            .paradigm
            .or_else(|| existing_class.as_ref().map(|c| c.paradigm))
            .unwrap_or(ViewParadigm::ImpViewV1);
        let supported_surfaces = match req.supported_surfaces.as_ref() {
            Some(s) if s.is_empty() => {
                return Err(ViewsError::Invalid(
                    "empty_field: supported_surfaces must contain at least 1 surface".into(),
                ));
            }
            Some(s) => {
                let mut dedup = Vec::new();
                for surf in s {
                    if !dedup.contains(surf) {
                        dedup.push(*surf);
                    }
                }
                dedup
            }
            None => existing_class
                .as_ref()
                .map(|c| c.supported_surfaces.clone())
                .unwrap_or_else(|| ViewSurface::default_supported().to_vec()),
        };
        let raw_caps = req
            .capabilities
            .clone()
            .or_else(|| existing_class.as_ref().map(|c| c.capabilities.clone()))
            .unwrap_or_else(|| default_capabilities_for(base_tainted));
        let data_ownership = req
            .data_ownership
            .clone()
            .or_else(|| existing_class.as_ref().map(|c| c.data_ownership.clone()))
            .unwrap_or_default();
        let params_schema = req
            .params_schema
            .clone()
            .or_else(|| existing_class.as_ref().map(|c| c.params_schema.clone()))
            .unwrap_or_default();
        if let Some(ref migs) = req.param_migrations {
            let mut mcol = Collector::default();
            validate_param_migrations(migs, "$.param_migrations", &mut mcol);
            if let Some(summary) = mcol.first_error_summary() {
                return Err(ViewsError::Invalid(summary));
            }
        }
        let validated = validate_class_payload(ClassValidationInput {
            origin: effective_origin,
            ring,
            base_tainted,
            paradigm,
            supported_surfaces: &supported_surfaces,
            spec: &req.spec,
            capabilities: &raw_caps,
            data_ownership: &data_ownership,
            params_schema: &params_schema,
            federated_store_badge: req.federated_store_badge,
            ui_validator: self.ui_validator.as_deref(),
        })?;
        let tainted = validated.tainted;
        let declared_caps = validated.capabilities;

        let description = req
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| existing_class.as_ref().map(|c| c.description.clone()))
            .unwrap_or_else(|| title.to_string());
        let icon = req
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| existing_class.as_ref().map(|c| c.icon.clone()))
            .unwrap_or_else(|| "eye".to_string());
        if !is_valid_ident(&icon) {
            return Err(ViewsError::Invalid(format!("invalid_identifier: icon '{icon}'")));
        }

        let next_version = existing_class
            .as_ref()
            .map_or(1, |c| c.class_version.saturating_add(1));
        let candidate_sha = canonical_spec_sha256(&req.spec);

        let base_granted = existing_class
            .as_ref()
            .map(|c| {
                if tainted {
                    clamp_tainted_manifest(&c.granted_manifest, true)
                } else {
                    let mut g = c.granted_manifest.clone();
                    if privileged {
                        g.tainted = None;
                    }
                    g
                }
            })
            .unwrap_or_else(|| {
                clamp_tainted_manifest(
                    &ViewCapabilityManifest {
                        capabilities: declared_caps
                            .capabilities
                            .iter()
                            .filter(|c| !is_mutating_capability(c))
                            .cloned()
                            .collect(),
                        reads: declared_caps.reads.clone(),
                        writes: None,
                        tainted: tainted.then_some(true),
                    },
                    tainted,
                )
            });

        let prev_profile = existing_class
            .as_ref()
            .map(|c| spec_action_profile(&c.spec))
            .unwrap_or_default();
        let widened = compute_widened_capabilities(WideningInput {
            declared: &declared_caps,
            granted: &base_granted,
            prev_paradigm: existing_class.as_ref().map(|c| c.paradigm),
            next_paradigm: paradigm,
            prev_profile: &prev_profile,
            next_profile: &validated.profile,
        });

        let approve_widening = req.approve_widening.unwrap_or(false);
        if approve_widening && !privileged && !widened.is_empty() {
            return Err(ViewsError::Forbidden(
                "permission denied: capability widening requires human approval".into(),
            ));
        }

        let (staged_for_approval, granted_manifest) = if widened.is_empty() {
            (
                false,
                if tainted {
                    clamp_tainted_manifest(&base_granted, true)
                } else if existing_class.is_none() {
                    declared_caps.clone()
                } else {
                    base_granted
                },
            )
        } else if privileged && (approve_widening || existing_class.is_none()) {
            (false, declared_caps.clone())
        } else if existing_class.is_some() {
            // Hold widening update in `staged_version`; live `lkg_version`/`spec` untouched.
            (true, base_granted)
        } else {
            return Err(ViewsError::Forbidden(format!(
                "permission denied: non-human caller cannot self-grant write/action capabilities ({widened:?}) on new view_class '{class_id}'"
            )));
        };

        let lifecycle = if req.deprecated.unwrap_or(false) {
            ViewClassLifecycle::Deprecated
        } else {
            ViewClassLifecycle::Active
        };
        let default_size_slot = req
            .default_size_slot
            .or_else(|| existing_class.as_ref().map(|c| c.default_size_slot))
            .unwrap_or(SizeSlot::Md);

        let merged_migrations = merge_param_migrations(
            existing_class
                .as_ref()
                .and_then(|c| c.param_migrations.as_deref()),
            req.param_migrations.as_deref(),
        );
        let now_ms = now_unix_ms();
        let mut class_body = if let (true, Some(prev)) = (staged_for_approval, existing_class.as_ref()) {
            ViewClassBody {
                id: class_id.clone(),
                slug: req.slug.clone(),
                title: title.to_string(),
                description,
                icon,
                origin: prev.origin,
                plugin: prev.plugin.clone(),
                paradigm: prev.paradigm,
                class_version: next_version,
                lkg_version: prev.lkg_version,
                prev_version: prev.prev_version,
                staged_version: Some(next_version),
                spec: prev.spec.clone(),
                spec_sha256: prev.spec_sha256.clone(),
                disk_mirror_path: prev.disk_mirror_path.clone(),
                params_schema: prev.params_schema.clone(),
                param_migrations: prev.param_migrations.clone(),
                capabilities: declared_caps.clone(),
                granted_manifest,
                data_ownership: prev.data_ownership.clone(),
                federated_store_badge: req.federated_store_badge.or(prev.federated_store_badge),
                page: None,
                supported_surfaces: prev.supported_surfaces.clone(),
                default_size_slot,
                ring,
                trust,
                tainted,
                lifecycle,
                trash_expires_ms: None,
                deletion_journal_id: None,
                promoted_from: prev.promoted_from.clone(),
            }
        } else {
            let prev_version = existing_class.as_ref().map(|c| c.lkg_version);
            ViewClassBody {
                id: class_id.clone(),
                slug: req.slug.clone(),
                title: title.to_string(),
                description,
                icon,
                origin: effective_origin,
                plugin: effective_plugin,
                paradigm,
                class_version: next_version,
                lkg_version: next_version,
                prev_version,
                staged_version: None,
                spec: req.spec.clone(),
                spec_sha256: candidate_sha.clone(),
                disk_mirror_path: None,
                params_schema: params_schema.clone(),
                param_migrations: merged_migrations.clone(),
                capabilities: declared_caps.clone(),
                granted_manifest,
                data_ownership: data_ownership.clone(),
                federated_store_badge: req.federated_store_badge,
                page: None,
                supported_surfaces,
                default_size_slot,
                ring,
                trust,
                tainted,
                lifecycle,
                trash_expires_ms: None,
                deletion_journal_id: None,
                promoted_from: existing_class.as_ref().and_then(|c| c.promoted_from.clone()),
            }
        };

        if !staged_for_approval && ui_dir.is_some() && should_mirror_class(cfg, &class_body) {
            class_body.disk_mirror_path =
                Some(mirror_rel_path_for_slug(&class_body.slug).map_err(ViewsError::Invalid)?);
        }

        let rev_id = revision_id_for(&class_id, next_version);
        let rev_body = ViewRevisionBody {
            id: rev_id.clone(),
            class_id: class_id.clone(),
            slug: req.slug.clone(),
            version: next_version,
            paradigm,
            spec: req.spec.clone(),
            spec_sha256: candidate_sha,
            params_schema: params_schema.clone(),
            param_migrations: req.param_migrations.clone(),
            capabilities: declared_caps,
            data_ownership,
            staged: staged_for_approval,
            summary: req
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            created_by: caller.principal.clone(),
            created_at_ms: now_ms,
        };

        let mut preconditions = Vec::new();
        let expected_v = req
            .expected_version
            .or_else(|| existing_node.as_ref().map(|n| n.version))
            .or(deleted_recreate_version)
            .unwrap_or(0);
        preconditions.push(Precondition::NodeVersion {
            id: class_id.clone(),
            expected: expected_v,
        });

        let mut ops = Vec::new();
        ops.push(typed_put_op(OMITTED_ACTOR, class_id.clone(), &class_body, &[])?);
        ops.push(typed_put_op(&caller.principal, rev_id.clone(), &rev_body, &[])?);
        ops.push(put_edge_op(
            &caller.principal,
            &rev_id,
            &class_id,
            EDGE_KIND_REVISION_OF,
        ));

        // Evolve existing `follow_latest` instances: migrate cleanly or LKG-pin on breaking params.
        let mut migrated_instance_ids = Vec::new();
        let mut lkg_pinned_instance_ids = Vec::new();
        let mut pinned_versions = BTreeSet::new();
        if let (false, Some(prev)) = (staged_for_approval, existing_class.as_ref()) {
            let migrations = merged_migrations.as_deref().unwrap_or(&[]);
            for inst_node in self.load_class_instances(&class_id)? {
                let mut inst = ViewInstanceBody::from_node(&inst_node).map_err(ViewsError::Internal)?;
                if !inst.lifecycle.is_live() {
                    continue;
                }
                if inst.upgrade_policy == UpgradePolicy::PinVersion {
                    if let Some(pv) = inst.pinned_class_version {
                        pinned_versions.insert(pv);
                    }
                    continue;
                }
                let can_edit = privileged || inst_node.owner == caller.principal;
                let candidate_params = apply_param_migrations(
                    &inst.param_values,
                    migrations,
                    prev.lkg_version,
                    next_version,
                );
                match validate_and_resolve_param_values(&params_schema, &candidate_params) {
                    Ok(resolved) => {
                        if resolved != inst.param_values && can_edit {
                            inst.param_values = resolved;
                            inst.migration_notice = None;
                            preconditions.push(Precondition::NodeVersion {
                                id: inst_node.id.clone(),
                                expected: inst_node.version,
                            });
                            ops.push(typed_put_op(
                                OMITTED_ACTOR,
                                inst_node.id.clone(),
                                &inst,
                                &[],
                            )?);
                            migrated_instance_ids.push(inst_node.id);
                        }
                    }
                    Err(_) => {
                        pinned_versions.insert(prev.lkg_version);
                        if can_edit {
                            inst.upgrade_policy = UpgradePolicy::PinVersion;
                            inst.pinned_class_version = Some(prev.lkg_version);
                            inst.migration_notice = Some(format!(
                                "View updated to v{next_version}: parameter changes needed"
                            ));
                            preconditions.push(Precondition::NodeVersion {
                                id: inst_node.id.clone(),
                                expected: inst_node.version,
                            });
                            ops.push(typed_put_op(
                                OMITTED_ACTOR,
                                inst_node.id.clone(),
                                &inst,
                                &[],
                            )?);
                            lkg_pinned_instance_ids.push(inst_node.id);
                        }
                    }
                }
            }
        }

        // Cap stored revisions to latest `MAX_REVISIONS_PER_CLASS` plus `lkg_version`,
        // `prev_version`, `staged_version`, and any instance-pinned versions (`specs/views.md`).
        let existing_revs = self.load_revisions(&class_id)?;
        if existing_revs.len() + 1 > MAX_REVISIONS_PER_CLASS {
            let mut protected_vers = pinned_versions;
            protected_vers.insert(class_body.lkg_version);
            if let Some(pv) = class_body.prev_version {
                protected_vers.insert(pv);
            }
            if let Some(sv) = class_body.staged_version {
                protected_vers.insert(sv);
            }
            let excess = (existing_revs.len() + 1).saturating_sub(MAX_REVISIONS_PER_CLASS);
            let mut pruned = 0usize;
            for rnode in existing_revs {
                if pruned >= excess {
                    break;
                }
                let rver = rnode
                    .body
                    .get("version")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                if protected_vers.contains(&rver) {
                    continue;
                }
                if !privileged && rnode.owner != caller.principal {
                    continue;
                }
                ops.push(del_edge_op(
                    &caller.principal,
                    &rnode.id,
                    &class_id,
                    EDGE_KIND_REVISION_OF,
                ));
                ops.push(CommitOp::DeleteNode {
                    id: rnode.id,
                    actor: caller.principal.clone(),
                });
                pruned += 1;
            }
        }

        let created = existing_node.is_none();
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_CLASS_SAVED,
            &class_id,
            json!({
                "class_id": class_id,
                "slug": class_body.slug,
                "class_version": class_body.class_version,
                "lkg_version": class_body.lkg_version,
                "staged": staged_for_approval,
                "spec_sha256": class_body.spec_sha256,
                "created": created,
            }),
        ));
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_BLOCK_CATALOG_UPDATED,
            &class_id,
            json!({ "plugin": PLUGIN_NAME, "class_id": class_id, "action": "save" }),
        ));

        commit_views_checked(self.store.as_ref(), caller, &preconditions, ops).map_err(map_commit_err)?;

        // Sync atomic `<ui_dir>/widgets/<slug>.view.json` mirror by `spec_sha256` (`OD-2(A)`).
        if !staged_for_approval {
            if let Some(dir) = ui_dir.filter(|_| should_mirror_class(cfg, &class_body)) {
                write_spec_mirror(
                    dir,
                    &class_body.slug,
                    &class_body.spec,
                    &class_body.spec_sha256,
                )
                .map_err(ViewsError::Invalid)?;
            }
        }

        let saved_node = self
            .store
            .node_get(&class_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved view_class '{class_id}' missing")))?;
        Ok(ViewClassSaveResp {
            record: class_record_from_node(&saved_node)?,
            created,
            staged_for_approval,
            widened_capabilities: widened,
            migrated_instance_ids,
            lkg_pinned_instance_ids,
            warnings: validated.warnings,
        })
    }

    pub fn class_fork(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassForkReq,
    ) -> Result<ViewClassForkResp, ViewsError> {
        validate_slug(&req.new_slug).map_err(ViewsError::Invalid)?;
        let (src_cls, from_projected) = match self.find_unshadowed_projected(ui_dir, &req.source_class_id)? {
            Some(proj) if !proj.class.paradigm.is_declarative() => {
                return Err(ViewsError::Forbidden(format!(
                    "{ERR_CAPABILITY_DENIED}: compiled '{}' view_class '{}' cannot be forked as a user ViewClass until declarative spec support lands",
                    proj.class.paradigm.as_str(),
                    proj.class.id
                )));
            }
            Some(proj) => (proj.class, true),
            None => {
                let n = self.resolve_class_node(&req.source_class_id)?.ok_or_else(|| {
                    ViewsError::NotFound(format!("source view_class '{}' not found", req.source_class_id))
                })?;
                (ViewClassBody::from_node(&n).map_err(ViewsError::Internal)?, false)
            }
        };
        if src_cls.lifecycle == ViewClassLifecycle::Deleted {
            return Err(ViewsError::Conflict(format!("cannot fork deleted view_class '{}'", src_cls.id)));
        }
        let target_id = class_id_for(ViewOrigin::User, None, &req.new_slug);
        if self.store.node_get(&target_id).map_err(ViewsError::Internal)?.is_some()
            || self.projected_catalog_with_ui_dir(ui_dir).find_class(&target_id).is_some()
        {
            return Err(ViewsError::Conflict(format!("view_class '{target_id}' already exists")));
        }

        let (spec, params_schema, mut capabilities, mut data_ownership, paradigm) = match req.source_version {
            Some(sv) if !from_projected => {
                let rev = self
                    .load_revisions(&src_cls.id)?
                    .iter()
                    .filter_map(|n| ViewRevisionBody::from_node(n).ok())
                    .find(|r| r.version == sv)
                    .ok_or_else(|| ViewsError::NotFound(format!("source view_class '{}' revision v{sv} not found", src_cls.id)))?;
                (rev.spec, rev.params_schema, rev.capabilities, rev.data_ownership, rev.paradigm)
            }
            Some(sv) if sv != src_cls.lkg_version => {
                return Err(ViewsError::NotFound(format!("source view_class '{}' revision v{sv} not found", src_cls.id)));
            }
            _ => (
                src_cls.spec.clone(),
                src_cls.params_schema.clone(),
                src_cls.granted_manifest.clone(),
                src_cls.data_ownership.clone(),
                src_cls.paradigm,
            ),
        };
        if from_projected {
            capabilities.capabilities.retain(|c| !matches!(c.as_str(), "agent.spawn" | "shell" | "plugin.action") && !c.ends_with(":*"));
            if src_cls.tainted {
                capabilities = clamp_tainted_manifest(&capabilities, true);
            }
            if capabilities.capabilities.is_empty() {
                capabilities.capabilities.push("ui.read".into());
            }
        }
        // Strip builtin-only `owned_tables` and demote source-owned `markdown_paths` to
        // `shared_reads` so deleting a fork can never trash or purge the source class's files.
        if let Some(ref mut od) = data_ownership.owned_data {
            od.owned_tables = None;
            let store_id = od.store_id.clone();
            if let Some(paths) = od.markdown_paths.take() {
                for mp in paths {
                    let already_shared = data_ownership.shared_reads.iter().any(|sr| {
                        sr.kind == SharedSourceKind::Markdown
                            && sr.path.as_deref() == Some(mp.path.as_str())
                    });
                    if !already_shared {
                        data_ownership.shared_reads.push(SharedSourceRef {
                            kind: SharedSourceKind::Markdown,
                            tags: None,
                            table: None,
                            edge_kind: None,
                            path: Some(mp.path),
                            endpoint: None,
                            store_id: store_id.clone(),
                            description: mp.description,
                        });
                    }
                }
            }
        }

        let forked_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} (Fork)", src_cls.title));
        let forked_desc = req
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| src_cls.description.clone());

        if let Some(ref inst_id) = req.rebind_instance_id {
            let inst_node = self
                .store
                .node_get(inst_id)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
                .ok_or_else(|| ViewsError::NotFound(format!("view_instance '{inst_id}' not found")))?;
            let inst = ViewInstanceBody::from_node(&inst_node).map_err(ViewsError::Internal)?;
            instances::ensure_instance_caller_access(caller, &inst_node, &inst)?;
        }

        let save_resp = self.class_save(
            caller,
            cfg,
            ui_dir,
            &ViewClassSaveReq {
                store: req.store.clone(),
                slug: req.new_slug.clone(),
                title: forked_title,
                description: Some(forked_desc),
                icon: Some(src_cls.icon.clone()),
                origin: Some(ViewOrigin::User),
                plugin: None,
                paradigm: Some(paradigm),
                spec,
                params_schema: Some(params_schema),
                param_migrations: None,
                capabilities: Some(capabilities),
                data_ownership: Some(data_ownership),
                federated_store_badge: src_cls.federated_store_badge,
                supported_surfaces: Some(src_cls.supported_surfaces.clone()),
                default_size_slot: Some(src_cls.default_size_slot),
                tainted: Some(src_cls.tainted),
                deprecated: Some(false),
                approve_widening: Some(is_privileged_caller(caller)),
                summary: Some(format!("Forked from {}", src_cls.id)),
                expected_version: Some(0),
            },
        )?;

        let mut ops = vec![
            put_edge_op(
                &caller.principal,
                &save_resp.record.class.id,
                &src_cls.id,
                EDGE_KIND_DERIVED_FROM,
            ),
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_CLASS_FORKED,
                &save_resp.record.class.id,
                json!({
                    "class_id": save_resp.record.class.id,
                    "source_class_id": src_cls.id,
                    "slug": save_resp.record.class.slug,
                }),
            ),
        ];
        let mut pre = Vec::new();
        let mut rebound_id: Option<String> = None;

        if let Some(ref inst_id) = req.rebind_instance_id {
            let inst_node = self
                .store
                .node_get(inst_id)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
                .ok_or_else(|| ViewsError::NotFound(format!("view_instance '{inst_id}' not found")))?;
            let mut inst = ViewInstanceBody::from_node(&inst_node).map_err(ViewsError::Internal)?;
            let old_class_id = inst.class_id.clone();
            inst.param_values = validate_and_resolve_param_values(
                &save_resp.record.class.params_schema,
                &inst.param_values,
            )
            .map_err(ViewsError::Invalid)?;
            inst.class_id = save_resp.record.class.id.clone();
            inst.upgrade_policy = UpgradePolicy::FollowLatest;
            inst.pinned_class_version = None;
            inst.migration_notice = None;
            inst.detached_snapshot = None;
            pre.push(Precondition::NodeVersion {
                id: inst_node.id.clone(),
                expected: req.rebind_expected_version.unwrap_or(inst_node.version),
            });
            ops.push(typed_put_op(OMITTED_ACTOR, inst_node.id.clone(), &inst, &[])?);
            ops.push(del_edge_op(
                &caller.principal,
                &inst_node.id,
                &old_class_id,
                EDGE_KIND_INSTANCE_OF,
            ));
            ops.push(put_edge_op(
                &caller.principal,
                &inst_node.id,
                &save_resp.record.class.id,
                EDGE_KIND_INSTANCE_OF,
            ));
            rebound_id = Some(inst_node.id);
        }

        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        if rebound_id.is_some() {
            let now_ms = now_unix_ms();
            let _ = self.reconcile_class_triggers(caller, &src_cls.id, now_ms);
            let _ = self.reconcile_class_triggers(caller, &save_resp.record.class.id, now_ms);
        }
        let rebound_instance = match rebound_id {
            Some(iid) => {
                let inode = self
                    .store
                    .node_get(&iid)
                    .map_err(ViewsError::Internal)?
                    .ok_or_else(|| ViewsError::Internal(format!("rebound instance '{iid}' missing")))?;
                Some(self.load_instance_record(&inode)?)
            }
            None => None,
        };
        Ok(ViewClassForkResp {
            record: save_resp.record,
            rebound_instance,
        })
    }

    pub fn class_revert(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassRevertReq,
    ) -> Result<ViewClassRevertResp, ViewsError> {
        if let Some(proj) = self.find_unshadowed_projected(ui_dir, &req.class_id)? {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled {} view_class '{}' cannot be reverted",
                proj.class.origin.as_str(),
                proj.class.id
            )));
        }
        let node = self
            .resolve_class_node(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        let cls = ViewClassBody::from_node(&node).map_err(ViewsError::Internal)?;
        if !matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        ) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is '{}' and cannot be reverted",
                cls.id,
                cls.lifecycle.as_str()
            )));
        }
        let target_ver = match req.target_version {
            Some(v) => v,
            None if cls.staged_version.is_some() => cls.lkg_version,
            None => cls.prev_version.ok_or_else(|| {
                ViewsError::Invalid(format!(
                    "view_class '{}' has no prior LKG revision to revert to",
                    cls.id
                ))
            })?,
        };

        let rev_nodes = self.load_revisions(&cls.id)?;
        let target_rev = rev_nodes
            .iter()
            .filter_map(|n| ViewRevisionBody::from_node(n).ok())
            .find(|r| r.version == target_ver && !r.staged)
            .ok_or_else(|| {
                ViewsError::NotFound(format!(
                    "view_class '{}' verified revision v{target_ver} not found",
                    cls.id
                ))
            })?;

        let privileged = is_privileged_caller(caller);
        let validated = validate_class_payload(ClassValidationInput {
            origin: cls.origin,
            ring: cls.ring,
            base_tainted: cls.tainted,
            paradigm: target_rev.paradigm,
            supported_surfaces: &cls.supported_surfaces,
            spec: &target_rev.spec,
            capabilities: &target_rev.capabilities,
            data_ownership: &target_rev.data_ownership,
            params_schema: &target_rev.params_schema,
            federated_store_badge: cls.federated_store_badge,
            ui_validator: self.ui_validator.as_deref(),
        })?;
        let computed_sha = canonical_spec_sha256(&target_rev.spec);
        if computed_sha != target_rev.spec_sha256 {
            return Err(ViewsError::Invalid(format!(
                "integrity_mismatch: view_class '{}' revision v{target_ver} spec_sha256 does not match spec",
                cls.id
            )));
        }
        let base_granted = if validated.tainted {
            clamp_tainted_manifest(&cls.granted_manifest, true)
        } else {
            cls.granted_manifest.clone()
        };
        let prev_profile = spec_action_profile(&cls.spec);
        let widened = compute_widened_capabilities(WideningInput {
            declared: &validated.capabilities,
            granted: &base_granted,
            prev_paradigm: Some(cls.paradigm),
            next_paradigm: target_rev.paradigm,
            prev_profile: &prev_profile,
            next_profile: &validated.profile,
        });
        if !widened.is_empty() && !privileged {
            return Err(ViewsError::Forbidden(format!(
                "permission denied: reverting view_class '{}' to v{target_ver} widens capabilities ({widened:?}) and requires human approval",
                cls.id
            )));
        }

        let next_ver = cls.class_version.saturating_add(1);
        let effective_caps = validated.capabilities;
        let mut next_cls = cls.clone();
        next_cls.paradigm = target_rev.paradigm;
        next_cls.class_version = next_ver;
        next_cls.prev_version = Some(cls.lkg_version);
        next_cls.lkg_version = next_ver;
        next_cls.staged_version = None;
        next_cls.spec = target_rev.spec.clone();
        next_cls.spec_sha256 = computed_sha;
        next_cls.params_schema = target_rev.params_schema.clone();
        next_cls.param_migrations = target_rev.param_migrations.clone();
        next_cls.capabilities = effective_caps.clone();
        next_cls.granted_manifest = if !widened.is_empty() && privileged {
            effective_caps.clone()
        } else {
            base_granted
        };
        next_cls.tainted = validated.tainted;
        next_cls.data_ownership = target_rev.data_ownership.clone();
        if ui_dir.is_some() && should_mirror_class(cfg, &next_cls) {
            next_cls.disk_mirror_path =
                Some(mirror_rel_path_for_slug(&next_cls.slug).map_err(ViewsError::Invalid)?);
        }

        let rev_id = revision_id_for(&cls.id, next_ver);
        let rev_body = ViewRevisionBody {
            id: rev_id.clone(),
            class_id: cls.id.clone(),
            slug: cls.slug.clone(),
            version: next_ver,
            paradigm: next_cls.paradigm,
            spec: next_cls.spec.clone(),
            spec_sha256: next_cls.spec_sha256.clone(),
            params_schema: next_cls.params_schema.clone(),
            param_migrations: next_cls.param_migrations.clone(),
            capabilities: effective_caps,
            data_ownership: next_cls.data_ownership.clone(),
            staged: false,
            summary: Some(
                req.summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Reverted to v{target_ver}")),
            ),
            created_by: caller.principal.clone(),
            created_at_ms: now_unix_ms(),
        };

        let pre = [Precondition::NodeVersion {
            id: cls.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let ops = vec![
            typed_put_op(OMITTED_ACTOR, cls.id.clone(), &next_cls, &[])?,
            typed_put_op(&caller.principal, rev_id.clone(), &rev_body, &[])?,
            put_edge_op(&caller.principal, &rev_id, &cls.id, EDGE_KIND_REVISION_OF),
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_CLASS_REVERTED,
                &cls.id,
                json!({
                    "class_id": cls.id,
                    "reverted_to_version": target_ver,
                    "new_class_version": next_ver,
                    "spec_sha256": next_cls.spec_sha256,
                }),
            ),
        ];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        if let Some(dir) = ui_dir.filter(|_| should_mirror_class(cfg, &next_cls)) {
            write_spec_mirror(dir, &next_cls.slug, &next_cls.spec, &next_cls.spec_sha256)
                .map_err(ViewsError::Invalid)?;
        }

        let updated = self
            .store
            .node_get(&cls.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("reverted view_class '{}' missing", cls.id)))?;
        Ok(ViewClassRevertResp {
            record: class_record_from_node(&updated)?,
            reverted_to_version: target_ver,
        })
    }

    /// Promotes (or rejects) a held `staged_version` capability-widening revision after explicit
    /// human `<imp-confirm-gate>` approval (`specs/views.md` 6.3, `DoorClass::OneWay`).
    pub fn class_approve_staged(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassApproveStagedReq,
    ) -> Result<ViewClassApproveStagedResp, ViewsError> {
        if req.offline.unwrap_or(false) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_OFFLINE_ONE_WAY}: staged capability widening approval cannot execute while offline"
            )));
        }
        if !is_privileged_caller(caller) {
            return Err(ViewsError::Forbidden(
                "permission denied: staged capability widening approval requires a human caller"
                    .into(),
            ));
        }
        if let Some(proj) = self.find_unshadowed_projected(ui_dir, &req.class_id)? {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled {} view_class '{}' has no staged revisions",
                proj.class.origin.as_str(),
                proj.class.id
            )));
        }
        let node = self
            .resolve_class_node(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        let cls = ViewClassBody::from_node(&node).map_err(ViewsError::Internal)?;
        if !matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        ) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is '{}' and cannot promote staged revisions",
                cls.id,
                cls.lifecycle.as_str()
            )));
        }
        if cls.tainted || cls.ring == ViewTrustRing::Ring3b {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' cannot approve capability widening",
                cls.id
            )));
        }
        let held_ver = cls.staged_version.ok_or_else(|| {
            ViewsError::Conflict(format!(
                "view_class '{}' has no held staged_version to review",
                cls.id
            ))
        })?;
        if held_ver != req.staged_version {
            return Err(ViewsError::Conflict(format!(
                "{ERR_PLAN_STALE}: view_class '{}' staged_version is v{held_ver}, not v{}",
                cls.id, req.staged_version
            )));
        }

        let rev_nodes = self.load_revisions(&cls.id)?;
        let (staged_node, mut staged_rev) = rev_nodes
            .into_iter()
            .filter_map(|n| {
                let r = ViewRevisionBody::from_node(&n).ok()?;
                (r.version == held_ver && r.staged).then_some((n, r))
            })
            .next()
            .ok_or_else(|| {
                ViewsError::NotFound(format!(
                    "view_class '{}' staged revision v{held_ver} not found",
                    cls.id
                ))
            })?;

        let expected_v = req.expected_version.unwrap_or(node.version);
        if req.reject.unwrap_or(false) {
            let mut next_cls = cls.clone();
            next_cls.staged_version = None;
            next_cls.capabilities = cls.granted_manifest.clone();
            let pre = [Precondition::NodeVersion {
                id: cls.id.clone(),
                expected: expected_v,
            }];
            let ops = vec![
                typed_put_op(OMITTED_ACTOR, cls.id.clone(), &next_cls, &[])?,
                emit_event_op(
                    &caller.principal,
                    EVENT_VIEW_CLASS_SAVED,
                    &cls.id,
                    json!({
                        "class_id": cls.id,
                        "slug": cls.slug,
                        "class_version": next_cls.class_version,
                        "lkg_version": next_cls.lkg_version,
                        "staged": false,
                        "rejected_staged_version": held_ver,
                    }),
                ),
            ];
            commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
            let saved = self
                .store
                .node_get(&cls.id)
                .map_err(ViewsError::Internal)?
                .ok_or_else(|| ViewsError::Internal(format!("view_class '{}' missing", cls.id)))?;
            return Ok(ViewClassApproveStagedResp {
                record: class_record_from_node(&saved)?,
                approved: false,
                rejected: true,
                applied_version: cls.lkg_version,
                widened_capabilities: Vec::new(),
                migrated_instance_ids: Vec::new(),
                lkg_pinned_instance_ids: Vec::new(),
            });
        }

        if let Some(ref migs) = staged_rev.param_migrations {
            let mut mcol = Collector::default();
            validate_param_migrations(migs, "$.param_migrations", &mut mcol);
            if let Some(summary) = mcol.first_error_summary() {
                return Err(ViewsError::Invalid(summary));
            }
        }
        let validated = validate_class_payload(ClassValidationInput {
            origin: cls.origin,
            ring: cls.ring,
            base_tainted: cls.tainted,
            paradigm: staged_rev.paradigm,
            supported_surfaces: &cls.supported_surfaces,
            spec: &staged_rev.spec,
            capabilities: &staged_rev.capabilities,
            data_ownership: &staged_rev.data_ownership,
            params_schema: &staged_rev.params_schema,
            federated_store_badge: cls.federated_store_badge,
            ui_validator: self.ui_validator.as_deref(),
        })?;
        if validated.tainted {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_TAINT_BLOCKED}: staged revision v{held_ver} introduces tainted content and cannot widen capabilities"
            )));
        }
        let computed_sha = canonical_spec_sha256(&staged_rev.spec);
        if computed_sha != staged_rev.spec_sha256 {
            return Err(ViewsError::Invalid(format!(
                "integrity_mismatch: staged revision v{held_ver} spec_sha256 mismatch"
            )));
        }
        let prev_profile = spec_action_profile(&cls.spec);
        let widened = compute_widened_capabilities(WideningInput {
            declared: &validated.capabilities,
            granted: &cls.granted_manifest,
            prev_paradigm: Some(cls.paradigm),
            next_paradigm: staged_rev.paradigm,
            prev_profile: &prev_profile,
            next_profile: &validated.profile,
        });
        let merged_migrations = merge_param_migrations(
            cls.param_migrations.as_deref(),
            staged_rev.param_migrations.as_deref(),
        );

        let mut next_cls = cls.clone();
        next_cls.paradigm = staged_rev.paradigm;
        next_cls.prev_version = Some(cls.lkg_version);
        next_cls.lkg_version = held_ver;
        next_cls.staged_version = None;
        next_cls.spec = staged_rev.spec.clone();
        next_cls.spec_sha256 = computed_sha;
        next_cls.params_schema = staged_rev.params_schema.clone();
        next_cls.param_migrations = merged_migrations.clone();
        next_cls.capabilities = validated.capabilities.clone();
        next_cls.granted_manifest = validated.capabilities;
        next_cls.data_ownership = staged_rev.data_ownership.clone();
        if ui_dir.is_some() && should_mirror_class(cfg, &next_cls) {
            next_cls.disk_mirror_path =
                Some(mirror_rel_path_for_slug(&next_cls.slug).map_err(ViewsError::Invalid)?);
        }
        staged_rev.staged = false;

        let mut pre = vec![
            Precondition::NodeVersion {
                id: cls.id.clone(),
                expected: expected_v,
            },
            Precondition::NodeVersion {
                id: staged_node.id.clone(),
                expected: staged_node.version,
            },
        ];
        let mut ops = vec![
            typed_put_op(OMITTED_ACTOR, cls.id.clone(), &next_cls, &[])?,
            typed_put_op(OMITTED_ACTOR, staged_node.id, &staged_rev, &[])?,
        ];

        let mut migrated_instance_ids = Vec::new();
        let mut lkg_pinned_instance_ids = Vec::new();
        let migrations = merged_migrations.as_deref().unwrap_or(&[]);
        for inst_node in self.load_class_instances(&cls.id)? {
            let mut inst = ViewInstanceBody::from_node(&inst_node).map_err(ViewsError::Internal)?;
            if !inst.lifecycle.is_live()
                || inst.detached_snapshot.is_some()
                || inst.upgrade_policy == UpgradePolicy::PinVersion
            {
                continue;
            }
            let candidate =
                apply_param_migrations(&inst.param_values, migrations, cls.lkg_version, held_ver);
            match validate_and_resolve_param_values(&next_cls.params_schema, &candidate) {
                Ok(resolved) => {
                    if resolved != inst.param_values {
                        inst.param_values = resolved;
                        inst.migration_notice = None;
                        pre.push(Precondition::NodeVersion {
                            id: inst_node.id.clone(),
                            expected: inst_node.version,
                        });
                        ops.push(typed_put_op(
                            OMITTED_ACTOR,
                            inst_node.id.clone(),
                            &inst,
                            &[],
                        )?);
                        migrated_instance_ids.push(inst_node.id);
                    }
                }
                Err(_) => {
                    inst.upgrade_policy = UpgradePolicy::PinVersion;
                    inst.pinned_class_version = Some(cls.lkg_version);
                    inst.migration_notice = Some(format!(
                        "View updated to v{held_ver}: parameter changes needed"
                    ));
                    pre.push(Precondition::NodeVersion {
                        id: inst_node.id.clone(),
                        expected: inst_node.version,
                    });
                    ops.push(typed_put_op(
                        OMITTED_ACTOR,
                        inst_node.id.clone(),
                        &inst,
                        &[],
                    )?);
                    lkg_pinned_instance_ids.push(inst_node.id);
                }
            }
        }

        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_CLASS_SAVED,
            &cls.id,
            json!({
                "class_id": cls.id,
                "slug": next_cls.slug,
                "class_version": next_cls.class_version,
                "lkg_version": next_cls.lkg_version,
                "staged": false,
                "approved_staged_version": held_ver,
                "spec_sha256": next_cls.spec_sha256,
            }),
        ));
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_BLOCK_CATALOG_UPDATED,
            &cls.id,
            json!({ "plugin": PLUGIN_NAME, "class_id": cls.id, "action": "approve_staged" }),
        ));

        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        if let Some(dir) = ui_dir.filter(|_| should_mirror_class(cfg, &next_cls)) {
            write_spec_mirror(dir, &next_cls.slug, &next_cls.spec, &next_cls.spec_sha256)
                .map_err(ViewsError::Invalid)?;
        }
        let saved = self
            .store
            .node_get(&cls.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("view_class '{}' missing", cls.id)))?;
        Ok(ViewClassApproveStagedResp {
            record: class_record_from_node(&saved)?,
            approved: true,
            rejected: false,
            applied_version: held_ver,
            widened_capabilities: widened,
            migrated_instance_ids,
            lkg_pinned_instance_ids,
        })
    }
}
